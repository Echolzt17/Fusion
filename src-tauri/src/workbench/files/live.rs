//! Watch the exact directories selected for this index. Only metadata is read.
use super::*;
use notify::{
    event::{ModifyKind, RenameMode},
    Config, EventKind, RecommendedWatcher, RecursiveMode, Watcher,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::mpsc::{sync_channel, Receiver, RecvTimeoutError},
};

const LIMIT: usize = 4096;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Change {
    Write,
    Added,
    Removed,
}

pub(super) struct Monitor {
    _watcher: RecommendedWatcher,
    events: Receiver<(PathBuf, Change)>,
    overflow: Arc<AtomicBool>,
}

impl Monitor {
    pub(super) fn start(roots: &[PathBuf], app: &Path, reconcile: bool) -> Result<Self> {
        let (send, events) = sync_channel(LIMIT);
        // A resumed scan has no events for directories completed before pause.
        // Publish its saved progress first, then repair the same way as a lost event.
        let overflow = Arc::new(AtomicBool::new(reconcile));
        let lost = overflow.clone();
        let directory = app.to_owned();
        let mut watcher = RecommendedWatcher::new(
            move |event: notify::Result<notify::Event>| {
                let Ok(event) = event else {
                    lost.store(true, Ordering::Release);
                    return;
                };
                if event.need_rescan() {
                    lost.store(true, Ordering::Release);
                    return;
                }
                if matches!(event.kind, EventKind::Access(_)) {
                    return;
                }
                let change = match event.kind {
                    EventKind::Remove(_)
                    | EventKind::Modify(ModifyKind::Name(RenameMode::From)) => Change::Removed,
                    EventKind::Create(_) | EventKind::Modify(ModifyKind::Name(_)) => Change::Added,
                    _ => Change::Write,
                };
                for path in event.paths {
                    if !excluded(&path, &directory) && send.try_send((path, change)).is_err() {
                        lost.store(true, Ordering::Release);
                    }
                }
            },
            Config::default().with_follow_symlinks(false),
        )
        .map_err(|_| "无法启用目录监听，可手动更新索引")?;
        if roots.is_empty() {
            return Err("请重新建立索引以开启自动更新".into());
        }
        for root in roots {
            if excluded(root, app)
                || !disk::is_local_volume(root)
                || disk::checked_path(root, true).is_err()
                || watcher.watch(root, RecursiveMode::Recursive).is_err()
            {
                return Err("部分目录无法监听，连接磁盘后请更新索引".into());
            }
        }
        Ok(Self {
            _watcher: watcher,
            events,
            overflow,
        })
    }

    pub(super) fn run(self, host: &Host, stop: &Arc<AtomicBool>, generation: i64) {
        let outcome = self.consume(host, stop, generation);
        if let Ok(mut runtime) = host.workbench.files.0.lock() {
            if runtime
                .live
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, stop))
            {
                runtime.live = None;
                runtime.warning = outcome.err();
            }
        }
    }

    fn consume(&self, host: &Host, stop: &AtomicBool, generation: i64) -> Result<()> {
        let mut last_repair = None;
        let mut generation = generation;
        while !stop.load(Ordering::Acquire) {
            let mut changes = BTreeMap::new();
            match self.events.recv_timeout(Duration::from_millis(500)) {
                Ok((path, change)) => {
                    changes.insert(path, change);
                    // Coalesce editor saves, renames and bursty copies. Never hold a
                    // database transaction or the shutdown guard during idle time.
                    std::thread::sleep(Duration::from_millis(320));
                    for (path, change) in self.events.try_iter().take(LIMIT) {
                        if change == Change::Write {
                            changes.entry(path).or_insert(change);
                        } else {
                            changes.insert(path, change);
                        }
                    }
                }
                Err(RecvTimeoutError::Timeout) if !self.overflow.load(Ordering::Acquire) => {
                    continue
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    return Err("文件监听已中断，请更新索引".into())
                }
            }
            if stop.load(Ordering::Acquire) {
                break;
            }
            let _guard = host.updates.enter_work()?;
            if stop.load(Ordering::Acquire) {
                break;
            }
            let mut db = database(&host.directory)?;
            if self.overflow.swap(false, Ordering::AcqRel) {
                // A missing event cannot be inferred from the surviving paths.
                // Limit repairs to avoid continuous rescans of a busy volume.
                if last_repair.is_some_and(|at: Instant| at.elapsed() < Duration::from_secs(60)) {
                    return Err("目录变动过于频繁，自动更新已暂停，请稍后更新索引".into());
                }
                let mut runtime = host
                    .workbench
                    .files
                    .0
                    .lock()
                    .map_err(|_| "文件索引状态不可用")?;
                if stop.load(Ordering::Acquire) {
                    break;
                }
                let state = read_state(&db)?;
                if state.published != Some(generation) || state.building || !state.automatic {
                    break;
                }
                begin(
                    &mut db,
                    state.roots.unwrap_or_default(),
                    state.volumes,
                    true,
                )?;
                runtime.pause = runtime.live.clone();
                drop(runtime);
                let result = build_index(&mut db, &host.directory, stop);
                let mut runtime = host
                    .workbench
                    .files
                    .0
                    .lock()
                    .map_err(|_| "文件索引状态不可用")?;
                runtime.pause = None;
                result?;
                generation = read_state(&db)?.generation;
                last_repair = Some(Instant::now());
                continue;
            }
            apply_changes(&mut db, &host.directory, generation, changes, stop)?;
        }
        Ok(())
    }
}

// Check ancestors in order, including the selected root. Missing children may
// be removed from the cache. A missing volume or unreadable parent is different.
fn inspect(root: &Path, path: &Path) -> Result<Option<fs::Metadata>> {
    if !disk::is_local_volume(root) || disk::checked_path(root, true).is_err() {
        return Err("文件所在目录已断开，请重新连接后更新索引".into());
    }
    for part in path
        .ancestors()
        .take_while(|p| *p != root)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
    {
        match fs::symlink_metadata(part) {
            Ok(m) if disk::unsafe_entry(&m) => return Ok(None),
            Ok(m) if part == path => return Ok(Some(m)),
            Ok(m) if !m.is_dir() => return Ok(None),
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err("部分变动暂时无法读取，请更新索引".into()),
        }
    }
    Ok(None)
}

pub(super) fn apply_changes(
    db: &mut Connection,
    app: &Path,
    generation: i64,
    changes: BTreeMap<PathBuf, Change>,
    stop: &AtomicBool,
) -> Result<()> {
    let tx = db
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(db_error)?;
    let mut state = read_state(&tx)?;
    if state.published != Some(generation) || state.building || !state.automatic {
        return Ok(());
    }
    let before = tx.total_changes();
    let mut covered = BTreeSet::new();
    for (path, change) in changes {
        if stop.load(Ordering::Acquire) {
            return Ok(());
        }
        if !disk::valid_absolute(&path)
            || excluded(&path, app)
            || path.to_str().is_none()
            || path
                .ancestors()
                .skip(1)
                .any(|ancestor| covered.contains(ancestor))
        {
            continue;
        }
        let Some(root) = state.volumes.iter().find(|root| path.starts_with(root)) else {
            continue;
        };
        if root == &path {
            if change == Change::Removed {
                return Err("索引目录已移动或断开，请检查范围后更新索引".into());
            }
            continue;
        }
        // On Windows the old spelling still resolves after a case-only rename.
        let metadata = if change == Change::Removed {
            None
        } else {
            inspect(root, &path)?
        };
        let key = path.to_str().unwrap();
        let known_dir = tx
            .query_row(
                "SELECT folder FROM entries WHERE generation=? AND path=?",
                params![generation, key],
                |r| r.get::<_, bool>(0),
            )
            .optional()
            .map_err(db_error)?
            == Some(true);
        let folder = metadata.as_ref().is_some_and(|m| m.is_dir());
        // Directory last-write events are also emitted for child writes.
        // Re-enumerate only when a directory was actually added or moved.
        let subtree = change != Change::Write || !folder || !known_dir;
        let mut removed = tx
            .execute(
                "DELETE FROM entries WHERE generation=? AND path=?",
                params![generation, key],
            )
            .map_err(db_error)?;
        if subtree && (known_dir || folder || metadata.is_none()) {
            covered.insert(path.clone());
            // The two bounds select the literal trailing backslash and all
            // descendants, without treating SQL wildcards in names specially.
            removed += tx
                .execute(
                    "DELETE FROM entries WHERE generation=? AND path>=? AND path<?",
                    params![generation, format!("{key}\\"), format!("{key}]")],
                )
                .map_err(db_error)?;
        }
        state.count = state.count.saturating_sub(removed as u64);
        let Some(metadata) = metadata else {
            continue;
        };
        if !folder && !metadata.is_file() {
            continue;
        }
        state.count += record_entry(&tx, generation, &path, &metadata)?;
        if folder && subtree {
            let mut dirs = vec![path];
            while let Some(dir) = dirs.pop() {
                if stop.load(Ordering::Acquire) {
                    return Ok(());
                }
                disk::checked_path(&dir, true)?;
                let entries = fs::read_dir(&dir).map_err(|_| "新增目录暂时不可访问，请更新索引")?;
                for entry in entries {
                    if stop.load(Ordering::Acquire) {
                        return Ok(());
                    }
                    let Ok(entry) = entry else {
                        state.unavailable += 1;
                        continue;
                    };
                    let path = entry.path();
                    if excluded(&path, app) || path.to_str().is_none() {
                        continue;
                    }
                    let Ok(m) = entry.metadata() else {
                        state.unavailable += 1;
                        continue;
                    };
                    if disk::unsafe_entry(&m) || (!m.is_dir() && !m.is_file()) {
                        continue;
                    }
                    state.count += record_entry(&tx, generation, &path, &m)?;
                    if m.is_dir() {
                        dirs.push(path);
                    }
                }
            }
        }
    }
    if tx.total_changes() != before && !stop.load(Ordering::Acquire) {
        state.revision = state.revision.saturating_add(1);
        state.last_change = Some(Local::now().timestamp());
        write_state(&tx, &state)?;
        tx.commit().map_err(db_error)?;
    }
    Ok(())
}
