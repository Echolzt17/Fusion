use super::*;
use std::fs;
use walkdir::WalkDir;

pub(super) fn excluded(path: &Path, app: &Path) -> bool {
    scan::excluded(path, &[])
        || under(path, app)
        || scan::omit(path)
        || path.ancestors().any(|p| {
            p.file_name()
                .is_some_and(|s| s.eq_ignore_ascii_case("FusionWorkbenchPreview"))
        })
}

pub(super) fn roots(data: &Catalog, app: &Path) -> Vec<PathBuf> {
    let mut paths: Vec<_> = data
        .projects
        .values()
        .flat_map(|p| &p.origins)
        .map(|o| &o.path)
        .chain(data.candidates.values().map(|c| &c.origin.path))
        .chain(&data.review.roots)
        .filter(|p| {
            p.parent().is_some() && !excluded(p, app) && disk::checked_path(p, false).is_err()
        })
        .cloned()
        .collect();
    paths.sort_by_key(|p| p.components().count());
    let mut out: Vec<PathBuf> = vec![];
    for path in paths {
        if !out.iter().any(|root| under(&path, root)) {
            out.push(path);
        }
    }
    out
}

#[derive(Default)]
struct Events {
    paths: BTreeSet<PathBuf>,
    lost: bool,
    at: Option<Instant>,
}

pub(super) struct Watch {
    queue: Arc<Mutex<Events>>,
    #[cfg(windows)]
    _watch: notify::RecommendedWatcher,
    roots: Vec<PathBuf>,
    checked: Instant,
}

impl Watch {
    pub(super) fn drain(&mut self) -> (bool, Vec<PathBuf>) {
        if self.checked.elapsed() >= Duration::from_secs(8) {
            self.checked = Instant::now();
            if self
                .roots
                .iter()
                .any(|root| disk::checked_path(root, true).is_err())
            {
                return (true, vec![]);
            }
        }
        let Ok(mut e) = self.queue.lock() else {
            return (true, vec![]);
        };
        if e.at
            .is_some_and(|t| t.elapsed() < Duration::from_millis(450))
        {
            return (false, vec![]);
        }
        let event = std::mem::take(&mut *e);
        (event.lost, event.paths.into_iter().collect())
    }
}

#[cfg(windows)]
pub(super) fn watch(roots: &[PathBuf], issues: &mut Vec<String>) -> Option<Watch> {
    use notify::{Config, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
    let queue = Arc::new(Mutex::new(Events::default()));
    let target = queue.clone();
    let watcher = RecommendedWatcher::new(
        move |result: notify::Result<notify::Event>| {
            let Ok(mut e) = target.lock() else { return };
            let Ok(event) = result else {
                e.lost = true;
                return;
            };
            if matches!(event.kind, EventKind::Access(_)) {
                return;
            }
            if event.need_rescan() || event.paths.is_empty() {
                e.lost = true;
            }
            for p in event.paths {
                if e.paths.len() >= 2048 {
                    e.lost = true;
                    break;
                }
                e.paths.insert(p);
            }
            e.at = Some(Instant::now());
        },
        Config::default().with_follow_symlinks(false),
    );
    let Ok(mut watcher) = watcher else {
        issues.push("无法开启监听，可手动筛选".into());
        return None;
    };
    let mut active = vec![];
    for root in roots {
        if disk::is_local_volume(root)
            && disk::checked_path(root, true).is_ok()
            && watcher.watch(root, RecursiveMode::Recursive).is_ok()
        {
            active.push(root.clone());
        } else {
            issues.push(format!("无法监听 {}", root.display()));
        }
    }
    (!active.is_empty()).then(|| Watch {
        queue,
        _watch: watcher,
        roots: active,
        checked: Instant::now(),
    })
}

#[cfg(not(windows))]
pub(super) fn watch(_: &[PathBuf], _: &mut Vec<String>) -> Option<Watch> {
    None
}

fn stable(path: &Path) -> bool {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // Fail without taking a write lock while an encoder still has write access.
        options.share_mode(1 | 4);
    }
    options.open(path).is_ok()
}

fn output(path: &Path, root: &Path) -> bool {
    let mut raw = false;
    let s = path
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .to_lowercase();
    if ["_proxy", "-proxy", "代理文件"]
        .iter()
        .any(|m| s.contains(m))
    {
        return false;
    }
    for part in path.strip_prefix(root).unwrap_or(path).components() {
        let name = part.as_os_str().to_string_lossy().to_lowercase();
        if [
            "素材",
            "原素材",
            "原始素材",
            "素材库",
            "拍摄素材",
            "footage",
            "raw",
            "media",
            "assets",
            "source",
        ]
        .contains(&name.as_str())
        {
            raw = true;
        }
        if [
            "成片",
            "交付",
            "送审",
            "样片",
            "定稿",
            "导出",
            "输出",
            "final",
            "export",
            "output",
            "deliverable",
        ]
        .iter()
        .any(|m| name.contains(m))
        {
            return true;
        }
    }
    !raw
}

fn inspectable(p: &Path, root: &Path, app: &Path, data: &Catalog) -> bool {
    !excluded(p, app)
        && !p.ancestors().take_while(|a| *a != root).any(scan::omit)
        && !data.exports.iter().any(|export| under(p, &export.path))
}

pub(super) fn scan(
    data: &Catalog,
    app: &Path,
    roots: Vec<PathBuf>,
    changes: Vec<PathBuf>,
    cache: &mut Cache,
    rt: &Runtime,
    issues: &mut Vec<String>,
) -> Result<usize> {
    let mut changed = BTreeMap::new();
    let mut seen = BTreeSet::new();
    let mut unavailable = vec![];
    let mut touched = vec![];
    let stop = || rt.stop.load(Ordering::Acquire);
    let full = changes.is_empty();
    for root in &roots {
        let mut locations = vec![];
        if full {
            locations.push(root.clone());
        } else {
            for path in changes.iter().filter(|p| under(p, root)) {
                if !disk::valid_absolute(path) || !inspectable(path, root, app, data) {
                    continue;
                }
                locations.push(path.clone());
            }
        }
        if locations.is_empty() {
            continue;
        }
        if disk::checked_path(root, true).is_err() {
            unavailable.push(root.clone());
            issues.push(format!("目录暂不可用，已保留记录 · {}", root.display()));
            continue;
        }
        for start in locations {
            touched.push(start.clone());
            if start != *root
                && disk::checked_path(&start, false).is_err()
                && disk::checked_path(&start, true).is_err()
            {
                if start
                    .parent()
                    .is_some_and(|p| disk::checked_path(p, true).is_err())
                {
                    unavailable.push(start);
                }
                continue;
            }
            let walker = WalkDir::new(&start)
                .follow_root_links(false)
                .follow_links(false)
                .into_iter()
                .filter_entry(|e| {
                    inspectable(e.path(), root, app, data)
                        && fs::symlink_metadata(e.path()).is_ok_and(|m| !disk::unsafe_entry(&m))
                });
            for entry in walker {
                if stop() {
                    return Err("已暂停".into());
                }
                let Ok(entry) = entry else {
                    if let Some(p) = entry.err().and_then(|e| e.path().map(Path::to_owned)) {
                        issues.push(format!("没有读取权限或目录暂不可用 · {}", p.display()));
                        unavailable.push(p);
                    }
                    continue;
                };
                let path = entry.path();
                if !entry.file_type().is_file() || !disk::is_video(path) || !output(path, root) {
                    continue;
                }
                // A .ts source file is not an MPEG transport stream.
                if path
                    .extension()
                    .is_some_and(|s| s.eq_ignore_ascii_case("ts"))
                    && disk::media(path).1.is_none()
                {
                    continue;
                }
                let key = path_key(path);
                if !seen.insert(key.clone()) {
                    continue;
                }
                let Ok(meta) = disk::checked_path(path, false) else {
                    issues.push(format!("跳过不可读文件 · {}", path.display()));
                    continue;
                };
                let modified = meta.modified().ok().map(disk::stamp).unwrap_or_default();
                if let Some(old) = cache.get_mut(&key) {
                    if old.video.path.as_os_str() == path.as_os_str()
                        && old.video.size == meta.len()
                        && old.video.modified == modified
                        && modified > 0
                        && !old.video.hash.is_empty()
                        && (full || path != start)
                    {
                        old.offline = false;
                        continue;
                    }
                }
                let video = Video {
                    id: id(),
                    path: path.into(),
                    name: entry.file_name().to_string_lossy().into_owned(),
                    size: meta.len(),
                    modified,
                    hash: String::new(),
                    duration_seconds: None,
                    width: None,
                    height: None,
                };
                changed.insert(key, video);
            }
        }
    }
    // Preserve sample history when an editor overwrites a file in place. Keep
    // only the old metadata, and never present those bytes as still available.
    let history: Vec<_> = cache
        .iter()
        .filter(|(key, c)| {
            !key.starts_with("draft|")
                && !c.video.hash.is_empty()
                && (changed.contains_key(*key)
                    || (!seen.contains(*key)
                        && (full || touched.iter().any(|p| under(&c.video.path, p)))))
                && !unavailable.iter().any(|p| under(&c.video.path, p))
                && classify::is_draft(data, &c.video)
        })
        .map(|(_, c)| {
            let mut old = c.clone();
            old.offline = true;
            old.frames = None;
            (format!("draft|{}", old.video.id), old)
        })
        .collect();
    cache.extend(history);
    cache.retain(|key, c| {
        if key.starts_with("draft|") {
            return true;
        }
        if unavailable.iter().any(|p| under(&c.video.path, p)) {
            c.offline = true;
            return true;
        }
        seen.contains(key) || (!full && !touched.iter().any(|p| under(&c.video.path, p)))
    });
    if changed.is_empty() {
        return Ok(0);
    }
    for (key, v) in &changed {
        cache.insert(
            key.clone(),
            Clip {
                video: v.clone(),
                frames: None,
                offline: false,
            },
        );
    }
    let mut pending = 0;
    {
        let mut s = rt.lock()?;
        s.pending = changed.len();
        s.scanned = cache.len();
        s.rows.retain(|r| {
            cache
                .get(&path_key(&r.video.path))
                .is_some_and(|c| c.video.id == r.video.id)
        });
        s.rows
            .extend(changed.values().map(|v| classify::initial(data, v)));
        s.serial += 1;
    }
    // Check stability once for the entire batch, not once per file.
    std::thread::sleep(Duration::from_millis(400));
    for (key, v) in changed {
        if stop() {
            return Err("已暂停".into());
        }
        let clip = cache.get_mut(&key).unwrap();
        if disk::video_metadata(&v).is_err() || !stable(&v.path) {
            pending += 1;
            continue;
        }
        match disk::read_video_while(v.path.clone(), || !stop()) {
            Ok(mut read) if read.size == v.size && read.modified == v.modified => {
                read.id = v.id;
                clip.video = read;
            }
            _ => {
                issues.push(format!("无法读取或仍在写入 · {}", v.name));
                pending += 1;
            }
        }
        if let Ok(mut s) = rt.state.lock() {
            s.pending = s.pending.saturating_sub(1);
        }
    }
    // A move or a rename under the same project must not duplicate a sample.
    if !cache.keys().any(|k| k.starts_with("draft|")) {
        return Ok(pending);
    }
    let active: BTreeSet<_> = cache
        .values()
        .filter(|c| !c.offline)
        .map(|c| (classify::owner(data, &c.video), c.video.hash.clone()))
        .collect();
    cache.retain(|key, c| {
        !key.starts_with("draft|")
            || !active.contains(&(classify::owner(data, &c.video), c.video.hash.clone()))
    });
    Ok(pending)
}
