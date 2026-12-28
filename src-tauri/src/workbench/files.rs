use super::{disk, Host};
use crate::{blocking, Result};
use chrono::Local;
use rusqlite::{
    params, params_from_iter, types::Value, Connection, OptionalExtension, Transaction,
};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant, UNIX_EPOCH},
};
use tauri::{AppHandle, State};
use tauri_plugin_opener::OpenerExt;

#[cfg(windows)]
mod live;

const PAGE: usize = 100;
const MAX_ROOTS: usize = 32;

#[derive(Default)]
pub(super) struct FileIndex(Mutex<Runtime>);

#[derive(Default)]
struct Runtime {
    pause: Option<Arc<AtomicBool>>,
    error: Option<String>,
    live: Option<Arc<AtomicBool>>,
    warning: Option<String>,
}

impl Runtime {
    fn stop_live(&mut self) {
        if let Some(token) = self.live.take() {
            token.store(true, Ordering::SeqCst);
        }
        self.warning = None;
    }
}

impl FileIndex {
    pub(super) fn pause(&self) {
        if let Ok(mut runtime) = self.0.lock() {
            runtime.stop_live();
            if let Some(pause) = &runtime.pause {
                pause.store(true, Ordering::SeqCst);
            }
        }
    }
}

#[derive(Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct IndexState {
    // None inherits the previous project scope until the user saves or starts.
    roots: Option<Vec<PathBuf>>,
    generation: i64,
    published: Option<i64>,
    building: bool,
    count: u64,
    skipped: u64,
    unavailable: u64,
    staged: u64,
    checked: u64,
    excluded: u64,
    errors: u64,
    current_root: String,
    last_scan: Option<i64>,
    #[serde(default)]
    automatic: bool,
    #[serde(default)]
    manually_paused: bool,
    #[serde(default)]
    revision: u64,
    #[serde(default)]
    last_change: Option<i64>,
    #[serde(default)]
    volumes: Vec<PathBuf>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct IndexStatus {
    roots: Vec<PathBuf>,
    phase: &'static str,
    generation: Option<i64>,
    count: u64,
    staged: u64,
    checked: u64,
    excluded: u64,
    errors: u64,
    skipped: u64,
    unavailable: u64,
    current_root: String,
    last_scan: Option<i64>,
    error: Option<String>,
    automatic: bool,
    resume_on_open: bool,
    watching: bool,
    revision: u64,
    last_change: Option<i64>,
    warning: Option<String>,
}

impl IndexState {
    fn status(self, inherited: Vec<PathBuf>, runtime: &Runtime) -> IndexStatus {
        let phase = if let Some(pause) = &runtime.pause {
            if pause.load(Ordering::SeqCst) {
                "pausing"
            } else {
                "running"
            }
        } else if runtime.error.is_some() {
            "failed"
        } else if self.building {
            "paused"
        } else if self.published.is_some() {
            "ready"
        } else {
            "idle"
        };
        IndexStatus {
            roots: self.roots.unwrap_or(inherited),
            phase,
            generation: self.published,
            count: self.count,
            staged: self.staged,
            checked: self.checked,
            excluded: self.excluded,
            errors: self.errors,
            skipped: self.skipped,
            unavailable: self.unavailable,
            current_root: self.current_root,
            last_scan: self.last_scan,
            error: runtime.error.clone(),
            automatic: self.automatic,
            resume_on_open: self.automatic && phase == "paused" && !self.manually_paused,
            watching: runtime.live.is_some(),
            revision: self.revision,
            last_change: self.last_change,
            warning: runtime.warning.clone(),
        }
    }
}

fn db_error(_: rusqlite::Error) -> String {
    "无法读写本地文件索引，请检查磁盘空间和访问权限".into()
}

fn cache_path(directory: &Path) -> PathBuf {
    directory.join("workbench-files.sqlite")
}

fn database(directory: &Path) -> Result<Connection> {
    disk::checked_path(directory, true)?;
    let path = cache_path(directory);
    for name in [
        "workbench-files.sqlite",
        "workbench-files.sqlite-wal",
        "workbench-files.sqlite-shm",
        "workbench-files.sqlite-journal",
    ] {
        match fs::symlink_metadata(directory.join(name)) {
            Ok(m) if disk::unsafe_entry(&m) || !m.is_file() => {
                return Err("本地文件索引路径不可用".into())
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err("无法检查本地文件索引路径".into()),
        }
    }
    let mut db = Connection::open(path).map_err(db_error)?;
    db.busy_timeout(Duration::from_secs(3)).map_err(db_error)?;
    let version = |connection: &Connection| {
        connection
            .pragma_query_value(None, "user_version", |r| r.get::<_, i32>(0))
            .map_err(db_error)
    };
    match version(&db)? {
        1 => {}
        0 => {
            // Take the writer lock before initializing, since status and a first
            // query may both open the cache. An unknown file is never repurposed.
            let tx = db
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .map_err(db_error)?;
            if version(&tx)? == 0 {
                let existing: i64 = tx
                    .query_row("SELECT count(*) FROM sqlite_schema", [], |r| r.get(0))
                    .map_err(db_error)?;
                if existing != 0 {
                    return Err("本地文件索引格式无法识别".into());
                }
                tx.execute_batch("
                    CREATE TABLE settings (id INTEGER PRIMARY KEY CHECK(id = 1), content TEXT NOT NULL);
                    CREATE TABLE pending (id INTEGER PRIMARY KEY, path TEXT NOT NULL, root TEXT NOT NULL);
                    CREATE TABLE entries (
                        generation INTEGER NOT NULL, path TEXT NOT NULL, name TEXT NOT NULL,
                        name_key TEXT NOT NULL, path_key TEXT NOT NULL, extension TEXT NOT NULL,
                        folder INTEGER NOT NULL, size INTEGER NOT NULL, modified INTEGER,
                        PRIMARY KEY(generation, path)
                    ) WITHOUT ROWID;
                    CREATE INDEX entries_by_name ON entries(generation, name_key, path);
                    CREATE INDEX entries_by_extension ON entries(generation, extension, name_key, path);
                    PRAGMA user_version = 1;
                ").map_err(db_error)?;
                write_state(&tx, &IndexState::default())?;
            } else if version(&tx)? != 1 {
                return Err("本地文件索引来自更新版本".into());
            }
            tx.commit().map_err(db_error)?;
        }
        _ => return Err("本地文件索引来自更新版本".into()),
    }
    let mode: String = db
        .pragma_query_value(None, "journal_mode", |r| r.get(0))
        .map_err(db_error)?;
    if mode != "wal" {
        db.pragma_update(None, "journal_mode", "WAL")
            .map_err(db_error)?;
    }
    Ok(db)
}

fn read_state(db: &Connection) -> Result<IndexState> {
    let settings: String = db
        .query_row("SELECT content FROM settings WHERE id = 1", [], |r| {
            r.get(0)
        })
        .map_err(db_error)?;
    serde_json::from_str(&settings).map_err(|_| "本地文件索引状态无法读取".into())
}

fn write_state(db: &Connection, state: &IndexState) -> Result<()> {
    let json = serde_json::to_string(state).map_err(|_| "无法保存文件索引状态")?;
    db.execute("INSERT OR REPLACE INTO settings VALUES (1, ?)", [json])
        .map_err(db_error)?;
    Ok(())
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub(crate) enum IndexAction {
    SetRoots {
        roots: Vec<PathBuf>,
    },
    Start {
        roots: Option<Vec<PathBuf>>,
        automatic: Option<bool>,
    },
    Activate,
    DisableAuto,
    Pause,
    Resume,
    Clear,
}

fn normalized_roots(mut roots: Vec<PathBuf>) -> Result<Vec<PathBuf>> {
    if roots.len() > MAX_ROOTS || roots.iter().any(|path| !disk::valid_absolute(path)) {
        return Err("请选择有效的本机扫描范围，最多 32 个位置".into());
    }
    #[cfg(windows)]
    if roots.iter().any(|path| {
        use std::path::{Component, Prefix};
        !matches!(path.components().next(), Some(Component::Prefix(p))
            if matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
    }) {
        return Err("请选择本机磁盘或文件夹".into());
    }
    roots.sort_by_key(|path| path.components().count());
    let mut unique: Vec<PathBuf> = Vec::new();
    for root in roots {
        if !unique.iter().any(|parent| disk::under(&root, parent)) {
            unique.push(root);
        }
    }
    Ok(unique)
}

fn excluded(path: &Path, app_directory: &Path) -> bool {
    disk::under(path, app_directory)
        || path.components().any(|part| {
            let name = part.as_os_str().to_string_lossy();
            [
                ".codex",
                ".claude",
                ".ssh",
                ".gnupg",
                ".aws",
                ".azure",
                ".kube",
                "Cockpit",
                "Cockpit-Tools",
                "PersonalCodexPool",
                "FusionWorkbenchPreview",
                "$Recycle.Bin",
                "System Volume Information",
            ]
            .iter()
            .any(|item| name.eq_ignore_ascii_case(item))
        })
}

fn begin(
    db: &mut Connection,
    saved: Vec<PathBuf>,
    scan_roots: Vec<PathBuf>,
    automatic: bool,
) -> Result<()> {
    let tx = db
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(db_error)?;
    let mut state = read_state(&tx)?;
    if state.roots.as_ref() != Some(&saved) {
        // Results from an earlier location must not leak into a newly selected scope.
        state = IndexState {
            generation: state.generation,
            ..IndexState::default()
        };
    }
    state.automatic = automatic;
    state.manually_paused = false;
    state.volumes = scan_roots.clone();
    state.generation = state
        .generation
        .checked_add(1)
        .ok_or("文件索引版本超出范围")?;
    state.roots = Some(saved);
    state.building = true;
    state.staged = 0;
    state.checked = 0;
    state.excluded = 0;
    state.errors = 0;
    state.current_root.clear();
    tx.execute("DELETE FROM pending", []).map_err(db_error)?;
    tx.execute(
        "DELETE FROM entries WHERE generation IS NOT ?",
        [state.published],
    )
    .map_err(db_error)?;
    for root in &scan_roots {
        let path = root.to_str().ok_or("文件夹名称无法编码")?;
        tx.execute(
            "INSERT INTO pending(path, root) VALUES (?, ?)",
            [path, path],
        )
        .map_err(db_error)?;
    }
    write_state(&tx, &state)?;
    tx.commit().map_err(db_error)
}

// Only a user's explicit pause should survive the next automatic activation.
// Shutdown just interrupts the worker, leaving the pending frontier resumable.
fn set_manual_pause(db: &mut Connection, paused: bool) -> Result<()> {
    let tx = db
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(db_error)?;
    let mut state = read_state(&tx)?;
    if state.automatic && state.building && state.manually_paused != paused {
        state.manually_paused = paused;
        write_state(&tx, &state)?;
    }
    tx.commit().map_err(db_error)
}

fn clear(db: &mut Connection, roots: Option<Vec<PathBuf>>) -> Result<()> {
    // Clear only the disposable search cache. The selected scope may be
    // retained for a later explicit scan.
    db.pragma_update(None, "secure_delete", "ON")
        .map_err(db_error)?;
    let tx = db
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(db_error)?;
    let old = read_state(&tx)?;
    tx.execute("DELETE FROM pending", []).map_err(db_error)?;
    tx.execute("DELETE FROM entries", []).map_err(db_error)?;
    write_state(
        &tx,
        &IndexState {
            generation: old.generation,
            roots,
            ..IndexState::default()
        },
    )?;
    tx.commit().map_err(db_error)?;
    let _ = db.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)");
    Ok(())
}

fn inherited_scope(host: &Host) -> Result<Vec<PathBuf>> {
    host.workbench
        .read(&host.store, |data| Ok(data.roots.clone()))
}

#[tauri::command]
pub(crate) async fn workbench_files_status(host: State<'_, Host>) -> Result<IndexStatus> {
    let host = host.inner().clone();
    blocking(move || {
        let db = database(&host.directory)?;
        let runtime = host
            .workbench
            .files
            .0
            .lock()
            .map_err(|_| "文件索引状态不可用")?;
        let state = read_state(&db)?;
        let inherited = if state.roots.is_none() {
            inherited_scope(&host)?
        } else {
            Vec::new()
        };
        Ok(state.status(inherited, &runtime))
    })
    .await
}

#[tauri::command]
pub(crate) async fn workbench_files_action(
    host: State<'_, Host>,
    action: IndexAction,
) -> Result<()> {
    let guard = host.updates.enter_work()?;
    let host = host.inner().clone();
    blocking(move || {
        let mut runtime = host
            .workbench
            .files
            .0
            .lock()
            .map_err(|_| "文件索引状态不可用")?;
        if matches!(action, IndexAction::Pause) {
            if let Some(flag) = &runtime.pause {
                flag.store(true, Ordering::SeqCst);
                set_manual_pause(&mut database(&host.directory)?, true)?;
            }
            return Ok(());
        }
        if matches!(action, IndexAction::Activate)
            && (runtime.pause.is_some() || runtime.live.is_some())
        {
            return Ok(());
        }
        if runtime.pause.is_some() {
            return Err("请先暂停文件索引".into());
        }
        if host.close.lock().map_err(|_| "退出状态异常")?.exit_app
            || host.updates.installing.load(Ordering::SeqCst)
        {
            return Err("Fusion 正在退出或更新，稍后再试".into());
        }
        let mut db = database(&host.directory)?;
        let state = read_state(&db)?;
        match action {
            IndexAction::SetRoots { roots } => {
                let roots = normalized_roots(roots)?;
                if roots.iter().any(|path| excluded(path, &host.directory)) {
                    return Err("所选范围包含受保护的目录".into());
                }
                if state.roots.as_ref() != Some(&roots) {
                    runtime.stop_live();
                    clear(&mut db, Some(roots))?;
                    runtime.error = None;
                }
                return Ok(());
            }
            IndexAction::Clear => {
                runtime.stop_live();
                clear(&mut db, state.roots)?;
                runtime.error = None;
                return Ok(());
            }
            IndexAction::DisableAuto => {
                runtime.stop_live();
                let tx = db
                    .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                    .map_err(db_error)?;
                let mut state = read_state(&tx)?;
                state.automatic = false;
                write_state(&tx, &state)?;
                return tx.commit().map_err(db_error);
            }
            IndexAction::Start { roots, automatic } => {
                let saved = match roots.or(state.roots) {
                    Some(saved) => normalized_roots(saved)?,
                    None => normalized_roots(inherited_scope(&host)?)?,
                };
                if saved.iter().any(|root| excluded(root, &host.directory)) {
                    return Err("所选范围包含受保护的目录".into());
                }
                let scan_roots = if saved.is_empty() {
                    disk::roots()
                } else {
                    saved.clone()
                };
                if scan_roots.is_empty()
                    || !scan_roots.iter().any(|root| {
                        disk::is_local_volume(root) && disk::checked_path(root, true).is_ok()
                    })
                {
                    return Err("未找到可访问的本地磁盘或文件夹".into());
                }
                runtime.stop_live();
                begin(
                    &mut db,
                    saved,
                    scan_roots,
                    automatic.unwrap_or(state.automatic),
                )?;
            }
            IndexAction::Activate => {
                if !state.automatic
                    || state.manually_paused
                    || runtime.error.is_some()
                    || (!state.building && state.published.is_none())
                    || state.volumes.is_empty()
                {
                    return Ok(());
                }
                // Reconcile changes made while Fusion was closed, once per session.
                if state.volumes.iter().any(|root| {
                    !disk::is_local_volume(root) || disk::checked_path(root, true).is_err()
                }) {
                    runtime.warning =
                        Some("部分索引位置已断开，已保留上次结果。连接后请更新索引".into());
                    return Ok(());
                }
                if !state.building {
                    begin(
                        &mut db,
                        state.roots.unwrap_or_default(),
                        state.volumes,
                        true,
                    )?;
                }
            }
            IndexAction::Resume if state.building => set_manual_pause(&mut db, false)?,
            IndexAction::Resume => return Err("没有可继续的文件索引".into()),
            IndexAction::Pause => unreachable!(),
        }
        let job = read_state(&db)?;
        let flag = Arc::new(AtomicBool::new(false));
        runtime.error = None;
        runtime.warning = None;
        runtime.pause = Some(flag.clone());
        drop(runtime);
        let worker = host.clone();
        if std::thread::Builder::new()
            .name("workbench-files".into())
            .spawn(move || {
                let _priority = disk::LowPriority::new();
                // Subscribe before enumeration so edits during the scan are queued too.
                #[cfg(windows)]
                let monitor = job.automatic.then(|| {
                    live::Monitor::start(&job.volumes, &worker.directory, job.checked > 0)
                });
                let result = database(&worker.directory)
                    .and_then(|mut db| build_index(&mut db, &worker.directory, &flag));
                let Ok(mut runtime) = worker.workbench.files.0.lock() else {
                    return;
                };
                runtime.error = result.err();
                runtime.pause = None;
                if runtime.error.is_some() || flag.load(Ordering::SeqCst) {
                    return;
                }
                #[cfg(windows)]
                if let Some(monitor) = monitor {
                    match monitor {
                        Ok(monitor) => {
                            runtime.live = Some(flag.clone());
                            drop(runtime);
                            drop(guard);
                            monitor.run(&worker, &flag, job.generation);
                        }
                        Err(message) => runtime.warning = Some(message),
                    }
                }
            })
            .is_err()
        {
            if let Ok(mut runtime) = host.workbench.files.0.lock() {
                runtime.pause = None;
            }
            return Err("无法启动文件索引任务".into());
        }
        Ok(())
    })
    .await
}

enum Visit {
    Complete,
    Paused,
}

fn record_entry(
    tx: &Transaction<'_>,
    generation: i64,
    path: &Path,
    metadata: &fs::Metadata,
) -> Result<u64> {
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or("文件名无法编码")?;
    let full_path = path.to_str().ok_or("文件路径无法编码")?;
    let folder = metadata.is_dir();
    let extension = if folder {
        ""
    } else {
        path.extension().and_then(|e| e.to_str()).unwrap_or("")
    };
    let modified = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .and_then(|time| i64::try_from(time.as_secs()).ok());
    tx.prepare_cached(
        "INSERT INTO entries VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)
        ON CONFLICT(generation, path) DO NOTHING",
    )
    .map_err(db_error)?
    .execute(params![
        generation,
        full_path,
        name,
        name.to_lowercase(),
        disk::path_key(path),
        extension.to_lowercase(),
        folder,
        if folder {
            0
        } else {
            metadata.len().min(i64::MAX as u64)
        },
        modified
    ])
    .map(|n| n as u64)
    .map_err(db_error)
}

fn index_directory(
    tx: &Transaction<'_>,
    path: &Path,
    root: &str,
    app_directory: &Path,
    state: &mut IndexState,
    pause: &AtomicBool,
) -> Result<Visit> {
    if excluded(path, app_directory) {
        state.excluded += 1;
        return Ok(Visit::Complete);
    }
    if !disk::is_local_volume(Path::new(root)) {
        state.errors += 1;
        return Ok(Visit::Complete);
    }
    // Recheck saved directory frontiers after pause or restart.
    let entries = match disk::checked_path(path, true)
        .and_then(|_| fs::read_dir(path).map_err(|_| "目录不可访问".into()))
    {
        Ok(entries) => entries,
        Err(_) => {
            state.errors += 1;
            return Ok(Visit::Complete);
        }
    };
    state.checked += 1;
    let mut queue = tx
        .prepare_cached("INSERT INTO pending(path, root) VALUES (?, ?)")
        .map_err(db_error)?;
    for entry in entries {
        if pause.load(Ordering::SeqCst) {
            return Ok(Visit::Paused);
        }
        let Ok(entry) = entry else {
            state.errors += 1;
            continue;
        };
        let path = entry.path();
        if excluded(&path, app_directory) {
            state.excluded += 1;
            continue;
        }
        let Ok(metadata) = entry.metadata() else {
            state.errors += 1;
            continue;
        };
        let folder = metadata.is_dir();
        if disk::unsafe_entry(&metadata) || (!folder && !metadata.is_file()) {
            state.excluded += 1;
            continue;
        }
        let Some(full_path) = path.to_str() else {
            state.excluded += 1;
            continue;
        };
        state.staged += record_entry(tx, state.generation, &path, &metadata)?;
        if folder {
            queue.execute([full_path, root]).map_err(db_error)?;
        }
    }
    Ok(Visit::Complete)
}

fn build_index(db: &mut Connection, app_directory: &Path, pause: &AtomicBool) -> Result<()> {
    while !pause.load(Ordering::SeqCst) {
        let tx = db.transaction().map_err(db_error)?;
        let mut state = read_state(&tx)?;
        let started = Instant::now();
        for _ in 0..32 {
            if pause.load(Ordering::SeqCst) {
                return Ok(()); // Roll back this batch and keep its frontier.
            }
            let next = tx
                .query_row(
                    "SELECT id, path, root FROM pending ORDER BY id LIMIT 1",
                    [],
                    |r| {
                        Ok((
                            r.get::<_, i64>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                        ))
                    },
                )
                .optional()
                .map_err(db_error)?;
            let Some((id, path, root)) = next else {
                // If none of the scope was readable, keep the last useful
                // snapshot and leave a visible error instead of publishing 0.
                if state.checked == 0 && (state.errors > 0 || state.excluded > 0) {
                    return Err("扫描范围暂不可访问，请连接磁盘或调整范围后重试".into());
                }
                state.building = false;
                state.published = Some(state.generation);
                state.count = state.staged;
                state.skipped = state.excluded;
                state.unavailable = state.errors;
                state.last_scan = Some(Local::now().timestamp());
                state.last_change = None;
                state.revision = 0;
                state.current_root.clear();
                tx.execute(
                    "DELETE FROM entries WHERE generation <> ?",
                    [state.generation],
                )
                .map_err(db_error)?;
                write_state(&tx, &state)?;
                return tx.commit().map_err(db_error);
            };
            state.current_root = root.clone();
            if matches!(
                index_directory(
                    &tx,
                    Path::new(&path),
                    &root,
                    app_directory,
                    &mut state,
                    pause
                )?,
                Visit::Paused
            ) {
                return Ok(());
            }
            tx.execute("DELETE FROM pending WHERE id = ?", [id])
                .map_err(db_error)?;
            if started.elapsed() >= Duration::from_millis(350) {
                break;
            }
        }
        write_state(&tx, &state)?;
        tx.commit().map_err(db_error)?;
    }
    Ok(())
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct FileQuery {
    text: String,
    match_path: bool,
    extension: String,
    kind: FileKind,
    sort: FileSort,
    page: u32,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
enum FileKind {
    #[default]
    All,
    Files,
    Folders,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
enum FileSort {
    #[default]
    Name,
    Modified,
    Size,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct FileMatch {
    path: String,
    name: String,
    extension: String,
    folder: bool,
    size: u64,
    modified: Option<i64>,
}

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct FilePage {
    generation: Option<i64>,
    total: u64,
    page: u32,
    page_size: usize,
    items: Vec<FileMatch>,
}

fn search(db: &mut Connection, query: FileQuery) -> Result<FilePage> {
    if query.text.chars().count() > 2048 || query.extension.chars().count() > 32 {
        return Err("搜索词或扩展名过长".into());
    }
    let tx = db.transaction().map_err(db_error)?;
    let state = read_state(&tx)?;
    let Some(generation) = state.published else {
        return Ok(FilePage {
            page_size: PAGE,
            ..FilePage::default()
        });
    };
    let mut where_clause = String::from("generation = ?");
    let mut values = vec![Value::Integer(generation)];
    // Explorer's "Copy as path" wraps the entire path, including spaces, in quotes.
    let text = query.text.trim();
    let quoted = text.strip_prefix('"').and_then(|s| s.strip_suffix('"'));
    let terms = match quoted {
        Some(path) => vec![path],
        None => text.split_whitespace().collect::<Vec<_>>(),
    };
    if terms.len() > 128 {
        return Err("搜索关键词过多".into());
    }
    for term in terms {
        if term == "*" || term == "*.*" {
            continue;
        }
        if let Some(ext) = term
            .strip_prefix("*.")
            .filter(|s| !s.is_empty() && !s.contains(['.', '*', '/', '\\']))
        {
            where_clause.push_str(" AND extension = ?");
            values.push(ext.to_lowercase().into());
        } else if query.match_path || text.contains(['/', '\\']) {
            where_clause.push_str(" AND instr(path_key, ?) > 0");
            values.push(disk::path_key(Path::new(term)).into());
        } else {
            where_clause.push_str(" AND instr(name_key, ?) > 0");
            values.push(term.to_lowercase().into());
        }
    }
    let extension = query.extension.trim().trim_start_matches('.');
    if !extension.is_empty() {
        where_clause.push_str(" AND extension = ?");
        values.push(extension.to_lowercase().into());
    }
    match query.kind {
        FileKind::All => {}
        FileKind::Files => where_clause.push_str(" AND folder = 0"),
        FileKind::Folders => where_clause.push_str(" AND folder = 1"),
    }
    let total: u64 = if values.len() == 1 && matches!(query.kind, FileKind::All) {
        state.count
    } else {
        tx.query_row(
            &format!("SELECT count(*) FROM entries WHERE {where_clause}"),
            params_from_iter(&values),
            |r| r.get(0),
        )
        .map_err(db_error)?
    };
    let page = u64::from(query.page).min(total.saturating_sub(1) / PAGE as u64) as u32;
    let sort = match query.sort {
        FileSort::Name => "name_key, path",
        FileSort::Modified => "modified DESC, name_key, path",
        FileSort::Size => "size DESC, name_key, path",
    };
    let mut stmt = tx
        .prepare(&format!(
            "SELECT path, name, extension, folder, size, modified
        FROM entries WHERE {where_clause} ORDER BY {sort} LIMIT {PAGE} OFFSET ?"
        ))
        .map_err(db_error)?;
    values.push((i64::from(page) * PAGE as i64).into());
    let items = stmt
        .query_map(params_from_iter(values), |row| {
            Ok(FileMatch {
                path: row.get(0)?,
                name: row.get(1)?,
                extension: row.get(2)?,
                folder: row.get(3)?,
                size: row.get(4)?,
                modified: row.get(5)?,
            })
        })
        .map_err(db_error)?
        .collect::<rusqlite::Result<_>>()
        .map_err(db_error)?;
    Ok(FilePage {
        generation: Some(generation),
        total,
        page,
        page_size: PAGE,
        items,
    })
}

#[tauri::command]
pub(crate) async fn workbench_files_search(
    host: State<'_, Host>,
    query: FileQuery,
) -> Result<FilePage> {
    let dir = host.directory.clone();
    blocking(move || search(&mut database(&dir)?, query)).await
}

#[tauri::command]
pub(crate) async fn workbench_files_reveal(
    host: State<'_, Host>,
    app: AppHandle,
    generation: i64,
    path: String,
) -> Result<()> {
    let directory = host.directory.clone();
    let path = blocking(move || {
        let db = database(&directory)?;
        if read_state(&db)?.published != Some(generation) {
            return Err("文件索引已更新，请重新搜索".into());
        }
        let folder = db
            .query_row(
                "SELECT folder FROM entries WHERE generation = ? AND path = ?",
                params![generation, path],
                |r| r.get::<_, bool>(0),
            )
            .optional()
            .map_err(db_error)?
            .ok_or("索引中没有该文件")?;
        let path = PathBuf::from(path);
        if !disk::is_local_volume(&path) {
            return Err("文件所在磁盘暂不可用，请更新索引".into());
        }
        disk::checked_path(&path, folder).map_err(|_| "文件已移动或不可访问，请更新索引")?;
        Ok(path)
    })
    .await?;
    app.opener()
        .reveal_item_in_dir(path)
        .map_err(|_| "无法在资源管理器中定位文件".into())
}

#[cfg(test)]
mod tests;
