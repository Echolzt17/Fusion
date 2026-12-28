mod disk;
mod export;
pub(crate) mod files;
mod model;
pub(crate) mod review;
mod scan;
#[cfg(test)]
mod tests;

use crate::{blocking, updates::Updates, CloseIntent, Result};
use chrono::{Datelike, Local};
use model::*;
use pool_core::storage::Store;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicU8, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
use tauri::{AppHandle, State, WebviewWindow};
use tauri_plugin_opener::OpenerExt;

#[derive(Clone)]
pub(crate) struct Host {
    pub(crate) workbench: Arc<Workbench>,
    store: Arc<Store>,
    pub(crate) updates: Arc<Updates>,
    pub(crate) close: Arc<Mutex<CloseIntent>>,
    directory: PathBuf,
}

impl Host {
    pub(crate) fn new(
        store: Arc<Store>,
        updates: Arc<Updates>,
        close: Arc<Mutex<CloseIntent>>,
        directory: PathBuf,
    ) -> Self {
        Self {
            workbench: Arc::new(Workbench::default()),
            store,
            updates,
            close,
            directory,
        }
    }
}

#[derive(Default)]
pub struct Workbench {
    data: Mutex<Option<Catalog>>,
    scan: Mutex<ScanJob>,
    export: Mutex<ExportJob>,
    dialog_open: AtomicBool,
    files: files::FileIndex,
    review: review::Runtime,
}

impl Workbench {
    fn read<T>(&self, store: &Store, f: impl FnOnce(&Catalog) -> Result<T>) -> Result<T> {
        let mut slot = self.data.lock().map_err(|_| "工作台数据锁异常")?;
        if slot.is_none() {
            *slot = Some(load(store)?);
        }
        f(slot.as_ref().ok_or("工作台资料未加载")?)
    }

    fn edit<T>(&self, store: &Store, f: impl FnOnce(&mut Catalog) -> Result<T>) -> Result<T> {
        let mut slot = self.data.lock().map_err(|_| "工作台数据锁异常")?;
        if slot.is_none() {
            *slot = Some(load(store)?);
        }
        let data = slot.as_mut().ok_or("工作台资料未加载")?;
        let result = f(data).and_then(|value| {
            data.revision = data.revision.saturating_add(1);
            let payload = serde_json::to_string(data).map_err(|_| "无法编码工作台资料")?;
            store.set(KEY, &payload)?;
            Ok(value)
        });
        if result.is_err() {
            *slot = None;
        }
        result
    }

    pub fn pause_for_shutdown(&self) {
        self.files.pause();
        self.review.stop();
        if let Ok(job) = self.scan.lock() {
            if let Some(cancel) = &job.control {
                let _ = cancel.compare_exchange(RUN, PAUSE, Ordering::SeqCst, Ordering::SeqCst);
            }
        }
        if let Ok(job) = self.export.lock() {
            if let Some(cancel) = &job.cancel {
                cancel.store(true, Ordering::SeqCst);
            }
        }
    }
}

fn load(store: &Store) -> Result<Catalog> {
    let Some(payload) = store.get(KEY)? else {
        return Ok(Catalog::default());
    };
    let value: Catalog =
        serde_json::from_str(&payload).map_err(|_| "工作台资料无法读取，原数据已保留")?;
    if value.version != 1 {
        return Err("工作台资料来自其他版本，原数据已保留".into());
    }
    Ok(value)
}

#[derive(Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScanStatus {
    pub phase: &'static str,
    pub checked: u64,
    pub classified: u64,
    pub skipped: u64,
    pub current_root: String,
    pub started_at: Option<i64>,
    pub error: Option<String>,
}

impl ScanStatus {
    fn from_checkpoint(
        phase: &'static str,
        point: &scan::Checkpoint,
        started_at: Option<i64>,
    ) -> Self {
        Self {
            phase,
            checked: point.checked,
            classified: point.classified,
            skipped: point.skipped,
            current_root: point.current_root.clone(),
            started_at,
            error: None,
        }
    }
}

#[derive(Default)]
struct ScanJob {
    control: Option<Arc<AtomicU8>>,
    status: ScanStatus,
}

const RUN: u8 = 0;
const PAUSE: u8 = 1;
const STOP: u8 = 2;

#[derive(Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportStatus {
    pub phase: &'static str,
    pub description: String,
    pub done: u64,
    pub total: u64,
    pub result: Option<Export>,
    pub error: Option<String>,
}

#[derive(Default)]
struct ExportJob {
    cancel: Option<Arc<AtomicBool>>,
    status: ExportStatus,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub revision: u64,
    pub scan: ScanStatus,
    pub export: ExportStatus,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    pub revision: u64,
    pub month: String,
    pub roots: Vec<PathBuf>,
    pub destination: Option<PathBuf>,
    pub categories: Vec<Category>,
    pub projects: Vec<Project>,
    pub project_index: Vec<ProjectIndex>,
    pub candidates: Vec<Candidate>,
    pub changes: Vec<Change>,
    pub reworks: Vec<Rework>,
    pub exports: Vec<Export>,
    pub contacts: PersonBook,
    pub last_scan: Option<i64>,
    pub totals: Totals,
    pub by_type: Vec<CategoryTotal>,
    pub year: Vec<MonthTotal>,
    pub trend: Vec<MonthTotal>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectIndex {
    pub id: String,
    pub name: String,
    pub month: Option<String>,
    pub paths: Vec<PathBuf>,
}

fn snapshot(data: &Catalog, period: &str) -> Result<Snapshot> {
    let date = parse_month(period)?;
    let report = MonthReport::new(data, period);
    let mut selected: BTreeSet<_> = report.project_rows.iter().map(|p| &p.id).collect();
    selected.extend(report.work_rows.iter().map(|(p, _)| &p.id));
    selected.extend(report.rework_rows.iter().map(|(p, _)| &p.id));
    let projects = selected
        .into_iter()
        .filter_map(|id| data.projects.get(id))
        .cloned()
        .collect();
    let mut project_index: Vec<_> = data
        .projects
        .values()
        .map(|p| ProjectIndex {
            id: p.id.clone(),
            name: p.name.clone(),
            month: p.month.clone(),
            paths: p.origins.iter().map(|o| o.path.clone()).collect(),
        })
        .collect();
    project_index.sort_by(|a, b| (&a.name, &a.id).cmp(&(&b.name, &b.id)));
    let total_at = |month: String| {
        let totals = MonthReport::new(data, &month).totals;
        MonthTotal { month, totals }
    };
    let year = (1..=12)
        .map(|m| total_at(format!("{:04}-{m:02}", date.year())))
        .collect();
    let trend = (0..6)
        .rev()
        .filter_map(|m| date.checked_sub_months(chrono::Months::new(m)))
        .map(|date| total_at(month(date)))
        .collect();
    let mut candidates: Vec<_> = data
        .candidates
        .values()
        .filter(|c| c.created.is_none_or(|d| month(d) == period))
        .cloned()
        .collect();
    candidates
        .sort_by(|a, b| (b.conflict, b.created, &a.name).cmp(&(a.conflict, a.created, &b.name)));
    Ok(Snapshot {
        revision: data.revision,
        month: period.into(),
        roots: data.roots.clone(),
        destination: data.destination.clone(),
        categories: data.categories.clone(),
        projects,
        project_index,
        candidates,
        changes: data
            .changes
            .values()
            .filter(|c| month(c.date) == period)
            .cloned()
            .collect(),
        reworks: report
            .rework_rows
            .iter()
            .map(|(_, r)| (*r).clone())
            .collect(),
        exports: data
            .exports
            .iter()
            .rev()
            .filter(|record| record.month == period)
            .cloned()
            .collect(),
        contacts: data.book(),
        last_scan: data.last_scan,
        totals: report.totals,
        by_type: report.by_type,
        year,
        trend,
    })
}

#[tauri::command]
pub async fn workbench_snapshot(a: State<'_, Host>, month: String) -> Result<Snapshot> {
    let (bench, store) = (a.workbench.clone(), a.store.clone());
    blocking(move || bench.read(&store, |data| snapshot(data, &month))).await
}

#[tauri::command]
pub async fn workbench_project(a: State<'_, Host>, id: String) -> Result<Project> {
    let (bench, store) = (a.workbench.clone(), a.store.clone());
    blocking(move || {
        bench.read(&store, |data| {
            data.projects
                .get(&id)
                .cloned()
                .ok_or_else(|| "项目已不存在".into())
        })
    })
    .await
}

#[tauri::command]
pub async fn workbench_status(a: State<'_, Host>) -> Result<Status> {
    let (bench, store) = (a.workbench.clone(), a.store.clone());
    blocking(move || {
        let scan = bench
            .scan
            .lock()
            .map_err(|_| "扫描状态无法读取")?
            .status
            .clone();
        let export = bench
            .export
            .lock()
            .map_err(|_| "导出状态无法读取")?
            .status
            .clone();
        bench.read(&store, |data| {
            let scan = if scan.phase.is_empty() {
                data.checkpoint
                    .as_ref()
                    .map(|point| ScanStatus::from_checkpoint("paused", point, None))
                    .unwrap_or(ScanStatus {
                        phase: "idle",
                        ..Default::default()
                    })
            } else {
                scan
            };
            Ok(Status {
                revision: data.revision,
                scan,
                export,
            })
        })
    })
    .await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ScanAction {
    Start,
    Pause,
    Resume,
    Stop,
}

#[tauri::command]
pub async fn workbench_scan(a: State<'_, Host>, action: ScanAction) -> Result<()> {
    let work_guard = a.updates.enter_work()?;
    let (close, updates) = (a.close.clone(), a.updates.clone());
    let (bench, store) = (a.workbench.clone(), a.store.clone());
    let an_app = a.directory.clone();
    blocking(move || {
        let mut job = bench.scan.lock().map_err(|_| "扫描状态无法读取")?;
        match action {
            ScanAction::Pause | ScanAction::Stop => {
                let control = if matches!(action, ScanAction::Pause) {
                    PAUSE
                } else {
                    STOP
                };
                if let Some(flag) = &job.control {
                    flag.store(control, Ordering::SeqCst);
                    job.status.phase = if control == PAUSE {
                        "pausing"
                    } else {
                        "stopping"
                    };
                } else if control == STOP {
                    bench.edit(&store, |data| {
                        data.checkpoint = None;
                        Ok(())
                    })?;
                    job.status.phase = "stopped";
                }
                return Ok(());
            }
            ScanAction::Start | ScanAction::Resume => {
                if close.lock().map_err(|_| "退出状态异常")?.exit_app
                    || updates.installing.load(Ordering::SeqCst)
                {
                    return Err("Fusion 正在退出或更新，稍后再扫描".into());
                }
                if job.control.is_some() {
                    return Err("已有扫描正在运行".into());
                }
            }
        }
        let point = bench.edit(&store, |data| {
            let point = if matches!(action, ScanAction::Resume) {
                data.checkpoint.clone().ok_or("没有可以继续的扫描")?
            } else {
                let roots = if data.roots.is_empty() {
                    disk::roots()
                } else {
                    data.roots.clone()
                };
                if roots.is_empty() {
                    return Err("没有找到可扫描的磁盘".into());
                }
                let mut skipped = 0;
                let roots: Vec<_> = roots
                    .into_iter()
                    .filter(|root| {
                        let ok = disk::checked_path(root, true).is_ok();
                        if !ok {
                            skipped += 1;
                        }
                        ok
                    })
                    .collect();
                if roots.is_empty() {
                    return Err("扫描范围暂不可访问，请连接磁盘或调整范围".into());
                }
                let mut exclusions = vec![an_app];
                // A save location may itself be a shared project root. Only
                // exclude actual workbench outputs instead of the whole drive.
                exclusions.extend(data.exports.iter().map(|archive| archive.path.clone()));
                let mut point = scan::Checkpoint::new(roots, exclusions);
                point.skipped = skipped;
                point
            };
            data.checkpoint = Some(point.clone());
            Ok(point)
        })?;
        let flag = Arc::new(AtomicU8::new(RUN));
        let started = Local::now().timestamp();
        job.status = ScanStatus::from_checkpoint("running", &point, Some(started));
        job.control = Some(flag.clone());
        drop(job);
        std::thread::spawn(move || {
            let _guard = work_guard;
            let _priority = disk::LowPriority::new();
            let (point, result) = scan_loop(&bench, &store, point, &flag, started);
            if result.is_ok() && point.frontier.is_empty() && flag.load(Ordering::SeqCst)==RUN {
                bench.review.request();
            }
            if let Ok(mut job) = bench.scan.lock() {
                let phase = match (
                    &result,
                    flag.load(Ordering::SeqCst),
                    point.frontier.is_empty(),
                ) {
                    (Err(_), _, _) => "failed",
                    (_, STOP, _) => "stopped",
                    (_, _, true) => "finished",
                    _ => "paused",
                };
                job.status = ScanStatus::from_checkpoint(phase, &point, Some(started));
                job.status.error = result.err();
                job.control = None;
            }
        });
        Ok(())
    })
    .await
}

fn scan_loop(
    bench: &Workbench,
    store: &Store,
    mut point: scan::Checkpoint,
    flag: &AtomicU8,
    started: i64,
) -> (scan::Checkpoint, Result<()>) {
    let mut batch = Vec::new();
    let mut since = Instant::now();
    let mut visited = 0usize;
    let result = (|| {
        while flag.load(Ordering::SeqCst) == RUN {
            let Some(path) = point.frontier.pop() else {
                break;
            };
            // Recheck resumed directories to avoid traversing a junction added
            // while the scanner was paused or Fusion was closed.
            if disk::checked_path(&path, true).is_err() {
                point.skipped += 1;
            } else {
                point.current_root = disk::volume_label(&path);
                let (children, found, failed) = scan::visit(&path, &point.exclusions, &|| {
                    flag.load(Ordering::SeqCst) == RUN
                });
                if flag.load(Ordering::SeqCst) != RUN {
                    point.frontier.push(path);
                    break;
                }
                point.checked += 1;
                point.skipped += u64::from(failed);
                point.classified += found.len() as u64;
                batch.extend(found);
                point.frontier.extend(children.into_iter().rev());
            }
            visited += 1;
            if visited >= 200 || since.elapsed() >= Duration::from_secs(2) {
                commit_scan(bench, store, &point, &mut batch, false, false)?;
                if let Ok(mut runtime) = bench.scan.lock() {
                    if flag.load(Ordering::SeqCst) == RUN {
                        runtime.status =
                            ScanStatus::from_checkpoint("running", &point, Some(started));
                    }
                }
                visited = 0;
                since = Instant::now();
                std::thread::yield_now();
            }
        }
        let stopped = flag.load(Ordering::SeqCst) == STOP;
        commit_scan(
            bench,
            store,
            &point,
            &mut batch,
            stopped || point.frontier.is_empty(),
            !stopped && point.frontier.is_empty(),
        )
    })();
    (point, result)
}

fn commit_scan(
    bench: &Workbench,
    store: &Store,
    point: &scan::Checkpoint,
    batch: &mut Vec<scan::Detected>,
    finished: bool,
    success: bool,
) -> Result<()> {
    bench.edit(store, |data| {
        for observed in batch.drain(..) {
            scan::apply(data, observed);
        }
        data.checkpoint = (!finished).then(|| point.clone());
        if success {
            data.last_scan = Some(Local::now().timestamp());
        }
        Ok(())
    })
}

#[tauri::command]
pub async fn workbench_pick(
    a: State<'_, Host>,
    window: WebviewWindow,
    kind: String,
) -> Result<Vec<PathBuf>> {
    if !matches!(kind.as_str(), "scan" | "outputs" | "project" | "destination" | "video") {
        return Err("选择类型无效".into());
    }
    if a.workbench.dialog_open.swap(true, Ordering::SeqCst) {
        return Err("文件选择窗口已打开".into());
    }
    #[cfg(windows)]
    let owner = window.hwnd().ok().map(|hwnd| hwnd.0 as isize).unwrap_or(0);
    #[cfg(not(windows))]
    let owner = {
        let _ = window;
        0
    };
    let bench = a.workbench.clone();
    blocking(move || {
        let result = disk::pick(&kind, owner);
        bench.dialog_open.store(false, Ordering::SeqCst);
        result
    })
    .await
}

#[tauri::command]
pub async fn workbench_open(
    a: State<'_, Host>,
    app: AppHandle,
    kind: String,
    id: String,
) -> Result<()> {
    let (bench, store) = (a.workbench.clone(), a.store.clone());
    let directory = a.directory.clone();
    let (path, reveal) = blocking(move || match kind.as_str() {
        "candidate" => {
            let video = bench.review.preview(&id)?;
            bench.read(&store, |data| {
                if review::allowed(data, &video.path, &directory) && disk::is_video(&video.path) {
                    Ok(())
                } else {
                    Err("候选已超出筛选范围".into())
                }
            })?;
            disk::video_metadata(&video)?;
            Ok((video.path, false))
        }
        "project" => {
            let origins = bench.read(&store, |data| {
                data.projects
                    .get(&id)
                    .map(|p| p.origins.clone())
                    .ok_or_else(|| "项目已不存在".into())
            })?;
            Ok((accessible_project_directory(&origins)?, false))
        }
        "video" => {
            let video = bench.read(&store, |data| Ok(find_video(data, &id)?.clone()))?;
            disk::video_metadata(&video)?;
            Ok((video.path, false))
        }
        "export" => {
            let record = bench.read(&store, |data| {
                Ok(data.exports.iter().find(|r| r.id == id).cloned())
            });
            let record = record?
                .or_else(|| {
                    bench
                        .export
                        .lock()
                        .ok()?
                        .status
                        .result
                        .clone()
                        .filter(|r| r.id == id)
                })
                .ok_or("归档记录已不存在")?;
            let reveal = record.kind == "workbook";
            disk::checked_path(&record.path, !reveal)?;
            Ok((record.path, reveal))
        }
        _ => Err("打开类型无效".into()),
    })
    .await?;
    let opener = app.opener();
    let result = if reveal {
        opener.reveal_item_in_dir(&path)
    } else {
        opener.open_path(path.to_string_lossy().to_string(), None::<&str>)
    };
    result.map_err(|_| "无法打开选中的本机项目".into())
}

fn accessible_project_directory(origins: &[Origin]) -> Result<PathBuf> {
    if origins.is_empty() {
        return Err("没有关联项目目录".into());
    }
    for origin in origins {
        if disk::checked_path(&origin.path, true).is_ok() {
            return Ok(origin.path.clone());
        }
        if disk::checked_path(&origin.path, false).is_ok() {
            if let Some(parent) = origin.path.parent() {
                return Ok(parent.to_path_buf());
            }
        }
    }
    Err("项目路径暂不可访问，请检查磁盘连接或重新关联".into())
}

fn find_video<'a>(data: &'a Catalog, id: &str) -> Result<&'a Video> {
    data.projects
        .values()
        .flat_map(|p| &p.works)
        .flat_map(|w| &w.videos)
        .find(|v| v.id == id)
        .ok_or_else(|| "样片记录已不存在".into())
}

#[tauri::command]
pub async fn workbench_thumbnail(a: State<'_, Host>, id: String) -> Result<Option<String>> {
    let (bench, store) = (a.workbench.clone(), a.store.clone());
    blocking(move || {
        let video = bench.read(&store, |data| Ok(find_video(data, &id)?.clone()))?;
        if disk::video_metadata(&video).is_err() {
            return Ok(None);
        }
        Ok(disk::thumbnail(&video.path))
    })
    .await
}

#[tauri::command]
pub async fn workbench_export(
    a: State<'_, Host>,
    kind: export::Kind,
    month: String,
    destination: PathBuf,
    remember: bool,
) -> Result<()> {
    parse_month(&month)?;
    let guard = a.updates.enter_work()?;
    let (close, updates) = (a.close.clone(), a.updates.clone());
    let (bench, store) = (a.workbench.clone(), a.store.clone());
    blocking(move || {
        disk::checked_path(&destination, true)?;
        let mut runtime = bench.export.lock().map_err(|_| "导出状态无法读取")?;
        if close.lock().map_err(|_| "退出状态异常")?.exit_app
            || updates.installing.load(Ordering::SeqCst)
        {
            return Err("Fusion 正在退出或更新，稍后再导出".into());
        }
        if runtime.cancel.is_some() {
            return Err("已有导出正在运行".into());
        }
        if remember {
            bench.edit(&store, |data| {
                data.destination = Some(destination.clone());
                Ok(())
            })?;
        }
        let mut data = bench.read(&store, |data| Ok(data.clone()))?;
        bench.review.add_copies(&mut data)?;
        let cancel = Arc::new(AtomicBool::new(false));
        runtime.status = ExportStatus {
            phase: "running",
            description: "正在准备导出".into(),
            ..Default::default()
        };
        runtime.cancel = Some(cancel.clone());
        drop(runtime);
        std::thread::spawn(move || {
            let _guard = guard;
            let result = export::run(
                &data,
                kind,
                &month,
                &destination,
                |description, done, total| {
                    if cancel.load(Ordering::SeqCst) {
                        return Err("导出已取消".into());
                    }
                    let mut runtime = bench.export.lock().map_err(|_| "导出状态无法读取")?;
                    // Limit shared progress writes during long copies.
                    if done == total
                        || done.saturating_sub(runtime.status.done) >= 4 * 1024 * 1024
                        || runtime.status.description != description
                    {
                        runtime.status.description = description.into();
                        runtime.status.done = done;
                        runtime.status.total = total;
                    }
                    Ok(())
                },
            );
            if let Ok(mut runtime) = bench.export.lock() {
                runtime.cancel = None;
                match result {
                    Ok(path) => {
                        let record = Export {
                            id: id(),
                            month,
                            kind: kind.name().into(),
                            at: Local::now().timestamp(),
                            path,
                        };
                        let saved = bench.edit(&store, |data| {
                            data.exports.push(record.clone());
                            Ok(())
                        });
                        runtime.status.phase = "finished";
                        runtime.status.description = "已保存".into();
                        runtime.status.result = Some(record);
                        runtime.status.error = saved
                            .err()
                            .map(|_| "文件已保存，归档历史记录写入失败".into());
                    }
                    Err(error) => {
                        runtime.status.phase = if cancel.load(Ordering::SeqCst) {
                            "cancelled"
                        } else {
                            "failed"
                        };
                        runtime.status.error = Some(error);
                    }
                }
            }
        });
        Ok(())
    })
    .await
}

#[tauri::command]
pub fn workbench_cancel_export(a: State<'_, Host>) -> Result<()> {
    let runtime = a.workbench.export.lock().map_err(|_| "导出状态无法读取")?;
    if let Some(cancel) = &runtime.cancel {
        cancel.store(true, Ordering::SeqCst);
    }
    Ok(())
}

pub mod edit;
