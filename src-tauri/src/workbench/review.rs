//! The inbox is disposable. Only an explicit confirmation can write deliveries.
mod classify;
mod confirm;
mod discover;
mod frames;
#[cfg(test)]
mod tests;

use super::*;
use chrono::DateTime;
use disk::{path_key, under};
use std::{collections::BTreeMap, path::Path};

const CACHE: &str = "workbench-video-inbox/v1";

#[derive(Default, Clone, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Book {
    roots: Vec<PathBuf>,
    automatic: bool,
    paused: bool,
    rules: BTreeMap<String, BTreeSet<String>>,
    final_folders: BTreeSet<String>,
    choices: BTreeMap<String, Choice>,
    pub(super) copies: BTreeMap<String, BTreeSet<PathBuf>>,
}

impl Book {
    pub(super) fn remove_project(&mut self, project: &Project) {
        self.rules.retain(|_, owners| {
            owners.remove(&project.id);
            !owners.is_empty()
        });
        self.choices.retain(|_, choice| choice.project != project.id);
        for video in project.works.iter().flat_map(|w| &w.videos) {
            self.copies.remove(&video.id);
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct Choice {
    project: String,
    kind: String,
    work: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Clip {
    video: Video,
    frames: Option<Vec<Vec<u8>>>,
    #[serde(default)]
    offline: bool,
}

type Cache = BTreeMap<String, Clip>;

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Row {
    video: Video,
    project: String,
    group: String,
    work: Option<String>,
    role: &'static str,
    reason: String,
    recommended: bool,
    date: String,
    modified_text: String,
    copies: Vec<PathBuf>,
    candidate: Option<String>,
    offline: bool,
}
#[derive(Clone, Serialize)]
struct Target {
    project: String,
    id: String,
    name: String,
}

#[derive(Default)]
pub(super) struct Runtime {
    state: Mutex<StateData>,
    stop: AtomicBool,
    requested: AtomicBool,
}

#[derive(Default)]
struct StateData {
    serial: u64,
    catalog: Option<u64>,
    last_scan: Option<i64>,
    running: bool,
    loaded: bool,
    cache: Arc<Cache>,
    rows: Vec<Row>,
    targets: Vec<Target>,
    issues: Vec<String>,
    error: Option<String>,
    watcher: Option<discover::Watch>,
    retry: Option<Instant>,
    scanned: usize,
    sampled: usize,
    pending: usize,
}

impl Runtime {
    pub(super) fn stop(&self) {
        self.stop.store(true, Ordering::Release);
        self.requested.store(false, Ordering::Release);
        if let Ok(mut state) = self.state.lock() {
            state.watcher = None;
        }
    }
    // Pass newly found duplicates to an export snapshot only. A new scan must
    // never rewrite the path, duration or timestamps of a signed-off delivery.
    pub(super) fn add_copies(&self, data: &mut Catalog) -> Result<()> {
        let s = self.lock()?;
        for row in &s.rows {
            if row.role != "delivered" {
                continue;
            }
            if let Some(v) = data
                .projects
                .get(&row.project)
                .into_iter()
                .flat_map(|p| &p.works)
                .flat_map(|w| &w.videos)
                .find(|v| v.hash == row.video.hash)
            {
                for path in std::iter::once(&row.video.path).chain(&row.copies) {
                    if path != &v.path {
                        data.review
                            .copies
                            .entry(v.id.clone())
                            .or_default()
                            .insert(path.clone());
                    }
                }
            }
        }
        Ok(())
    }
    fn lock(&self) -> Result<std::sync::MutexGuard<'_, StateData>> {
        self.state.lock().map_err(|_| "无法访问视频筛选状态".into())
    }
    pub(super) fn preview(&self, id: &str) -> Result<Video> {
        self.lock()?
            .rows
            .iter()
            .find(|r| r.video.id == id && !r.offline && !r.video.hash.is_empty())
            .map(|r| r.video.clone())
            .ok_or_else(|| "候选不存在或尚未完成分析".into())
    }
    pub(super) fn request(&self) {
        self.requested.store(true, Ordering::Release);
    }
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub(crate) enum Action {
    Activate,
    Poll {
        since: u64,
    },
    Scan,
    Pause,
    Configure {
        roots: Vec<PathBuf>,
        automatic: bool,
    },
    Forget,
    Confirm {
        items: Vec<confirm::Decision>,
    },
    Reveal {
        id: String,
    },
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Reply {
    serial: u64,
    running: bool,
    revision: u64,
    automatic: bool,
    paused: bool,
    roots: Vec<PathBuf>,
    rules: usize,
    rows: Option<Vec<Row>>,
    targets: Option<Vec<Target>>,
    issues: Vec<String>,
    error: Option<String>,
    results: Vec<confirm::Outcome>,
    scanned: usize,
    sampled: usize,
    pending: usize,
    watching: bool,
}

pub(super) fn allowed(data: &Catalog, path: &Path, app: &Path) -> bool {
    !discover::excluded(path, app)
        && (data.review.roots.iter().any(|root| under(path, root))
            || data
                .projects
                .values()
                .flat_map(|p| &p.origins)
                .map(|o| &o.path)
                .chain(data.candidates.values().map(|c| &c.origin.path))
                .any(|root| under(path, root)))
}

fn launch(host: &Host, full: bool, changes: Vec<PathBuf>) -> Result<()> {
    let rt = &host.workbench.review;
    let mut state = rt.lock()?;
    if state.running {
        rt.request();
        return Ok(());
    }
    if host.close.lock().map_err(|_| "退出状态异常")?.exit_app
        || host.updates.installing.load(Ordering::SeqCst)
    {
        return Err("正在退出或更新".into());
    }
    let guard = host.updates.enter_work()?;
    let data = host.workbench.read(&host.store, |d| Ok(d.clone()))?;
    if data.review.paused && (full || !changes.is_empty()) {
        return Ok(());
    }
    let previous = state.cache.clone();
    let loaded = state.loaded;
    state.running = true;
    state.error = None;
    state.serial += 1;
    state.retry = None;
    state.pending = 0;
    state.catalog = Some(data.revision);
    state.last_scan = data.last_scan;
    rt.stop.store(false, Ordering::Release);
    drop(state);
    let host = host.clone();
    std::thread::spawn(move || {
        let _guard = guard;
        let _priority = disk::LowPriority::new();
        let rt = &host.workbench.review;
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> Result<()> {
            let mut cache = if loaded {
                (*previous).clone()
            } else {
                host.store
                    .get(CACHE)?
                    .and_then(|s| serde_json::from_str::<Cache>(&s).ok())
                    .unwrap_or_default()
            };
            cache.retain(|_, c| allowed(&data, &c.video.path, &host.directory));
            let mut issues = Vec::new();
            let mut pending = 0;
            let inspect = full || !changes.is_empty();
            if inspect {
                let roots = discover::roots(&data, &host.directory);
                if full {
                    let watcher = if data.review.automatic && !roots.is_empty() {
                        discover::watch(&roots, &mut issues)
                    } else {
                        None
                    };
                    let mut s = rt.lock()?;
                    if rt.stop.load(Ordering::Acquire) {
                        return Ok(());
                    }
                    s.watcher = watcher;
                }
                let result = discover::scan(
                    &data,
                    &host.directory,
                    roots,
                    changes,
                    &mut cache,
                    rt,
                    &mut issues,
                )?;
                pending = result;
            }
            if rt.stop.load(Ordering::Acquire) {
                return Ok(());
            }
            let (rows, sampled) = classify::classify(&data, &mut cache, rt, inspect)?;
            let targets = data
                .projects
                .values()
                .flat_map(|p| {
                    p.works.iter().map(move |w| Target {
                        project: p.id.clone(),
                        id: w.id.clone(),
                        name: w.name.clone(),
                    })
                })
                .collect();
            if rt.stop.load(Ordering::Acquire) {
                return Ok(());
            }
            if inspect {
                let payload = serde_json::to_string(&cache).map_err(|_| "无法编码视频候选")?;
                host.store.set(CACHE, &payload)?;
            }
            let mut s = rt.lock()?;
            s.scanned = cache
                .keys()
                .filter(|key| !key.starts_with("draft|"))
                .count();
            s.sampled = sampled;
            s.pending = pending;
            s.loaded = true;
            s.cache = Arc::new(cache);
            s.rows = rows;
            s.targets = targets;
            if inspect {
                s.issues = issues;
            }
            if !data.review.paused
                && (pending > 0 || (data.review.automatic && !s.issues.is_empty()))
            {
                s.retry =
                    Some(Instant::now() + Duration::from_secs(if pending > 0 { 2 } else { 15 }));
            }
            Ok(())
        }))
        .unwrap_or_else(|_| Err("视频筛选中断，可重新筛选".into()));
        if let Ok(mut s) = rt.lock() {
            s.running = false;
            s.serial += 1;
            if let Err(message) = outcome {
                if !rt.stop.load(Ordering::Acquire) {
                    s.error = Some(message);
                }
            }
        }
    });
    Ok(())
}

fn drive(host: &Host, activate: bool) -> Result<()> {
    let rt = &host.workbench.review;
    let mut state = rt.lock()?;
    // A project scan commits periodic checkpoints. Wait for its final catalog
    // instead of re-reading every known video directory at every checkpoint.
    if state.running
        || host
            .workbench
            .scan
            .lock()
            .map_err(|_| "扫描状态异常")?
            .control
            .is_some()
    {
        return Ok(());
    }
    let (rev, automatic, paused, last) = host.workbench.read(&host.store, |d| {
        Ok((d.revision, d.review.automatic, d.review.paused, d.last_scan))
    })?;
    let changed = state.catalog != Some(rev);
    let retry = state.retry.is_some_and(|t| Instant::now() >= t);
    let requested = rt.requested.swap(false, Ordering::AcqRel);
    let mut full = !paused
        && (requested
            || retry
            || (automatic && (activate || changed))
            || (state.loaded && last != state.last_scan));
    let mut changes = vec![];
    if automatic && !paused && !full {
        if let Some(w) = &mut state.watcher {
            (full, changes) = w.drain();
        }
    }
    drop(state);
    if full || changed || !changes.is_empty() {
        launch(host, full, changes)?;
    }
    Ok(())
}

fn process(host: &Host, action: Action) -> Result<Reply> {
    let rt = &host.workbench.review;
    let mut results = vec![];
    let mut since = None;
    match action {
        Action::Poll { since: value } => {
            since = Some(value);
            drive(host, false)?;
        }
        Action::Activate => drive(host, true)?,
        Action::Pause => {
            host.workbench.edit(&host.store, |d| {
                d.review.paused = true;
                Ok(())
            })?;
            rt.stop();
        }
        Action::Configure { roots, automatic } => {
            if roots.len() > 32 {
                return Err("公共导出目录最多 32 个".into());
            }
            let old = host
                .workbench
                .read(&host.store, |d| Ok(d.review.roots.clone()))?;
            for root in &roots {
                if old.contains(root) {
                    continue;
                }
                if root.parent().is_none()
                    || !disk::is_local_volume(root)
                    || discover::excluded(root, &host.directory)
                {
                    return Err(
                        "请选择本机的导出文件夹，不能选择整个磁盘、归档或受保护的位置".into(),
                    );
                }
                disk::checked_path(root, true)?;
            }
            rt.stop();
            host.workbench.edit(&host.store, |d| {
                d.review.roots = roots;
                d.review.automatic = automatic;
                d.review.paused = false;
                Ok(())
            })?;
            rt.request();
            drive(host, false)?;
        }
        Action::Scan => {
            if host.workbench.read(&host.store, |d| Ok(d.review.paused))? {
                host.workbench.edit(&host.store, |d| {
                    d.review.paused = false;
                    Ok(())
                })?;
            }
            rt.request();
            drive(host, false)?;
        }
        Action::Forget => {
            host.workbench.edit(&host.store, |d| {
                d.review.rules.clear();
                d.review.final_folders.clear();
                Ok(())
            })?;
            drive(host, false)?;
        }
        Action::Confirm { items } => {
            results = confirm::submit(host, items)?;
            drive(host, false)?;
        }
        Action::Reveal { .. } => {}
    }
    let s = rt.lock()?;
    let send = since != Some(s.serial);
    host.workbench.read(&host.store, |d| {
        Ok(Reply {
            serial: s.serial,
            running: s.running,
            revision: d.revision,
            automatic: d.review.automatic,
            paused: d.review.paused,
            roots: d.review.roots.clone(),
            rules: d.review.rules.len() + d.review.final_folders.len(),
            rows: send.then(|| s.rows.clone()),
            targets: send.then(|| s.targets.clone()),
            issues: s.issues.iter().take(10).cloned().collect(),
            error: s.error.clone(),
            results,
            scanned: s.scanned,
            sampled: s.sampled,
            pending: s.pending,
            watching: s.watcher.is_some(),
        })
    })
}

#[tauri::command]
pub(crate) async fn workbench_review(
    a: State<'_, Host>,
    app: AppHandle,
    action: Action,
) -> Result<Reply> {
    let host = a.inner().clone();
    let guard = host.updates.enter_work()?;
    blocking(move || {
        let _guard = guard;
        if let Action::Reveal { id } = &action {
            let v = host
                .workbench
                .review
                .lock()?
                .rows
                .iter()
                .find(|r| &r.video.id == id)
                .map(|r| r.video.clone())
                .ok_or("候选已变化")?;
            host.workbench.read(&host.store, |d| {
                if allowed(d, &v.path, &host.directory) {
                    Ok(())
                } else {
                    Err("超出当前范围".into())
                }
            })?;
            disk::video_metadata(&v)?;
            app.opener()
                .reveal_item_in_dir(v.path)
                .map_err(|_| "暂时无法定位该视频")?;
        }
        process(&host, action)
    })
    .await
}
