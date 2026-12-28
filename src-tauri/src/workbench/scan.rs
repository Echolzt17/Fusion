use super::{disk, model::*};
use chrono::{DateTime, Local, NaiveDate};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
    time::SystemTime,
};
use walkdir::WalkDir;

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Checkpoint {
    pub frontier: Vec<PathBuf>,
    pub exclusions: Vec<PathBuf>,
    pub checked: u64,
    pub classified: u64,
    pub skipped: u64,
    pub current_root: String,
}

impl Checkpoint {
    pub fn new(mut roots: Vec<PathBuf>, exclusions: Vec<PathBuf>) -> Self {
        roots.sort_by_key(|path| path.components().count());
        let mut frontier = Vec::new();
        for path in roots {
            if !frontier
                .iter()
                .any(|parent: &PathBuf| disk::under(&path, parent))
            {
                frontier.push(path);
            }
        }
        frontier.reverse();
        Self {
            frontier,
            exclusions,
            checked: 0,
            classified: 0,
            skipped: 0,
            current_root: String::new(),
        }
    }
}

pub struct Detected {
    pub name: String,
    pub origin: Origin,
    pub created: Option<NaiveDate>,
    pub latest_edit: Option<NaiveDate>,
    pub evidence: String,
    pub confident: bool,
    pub from_directory: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Editor,
    Draft,
    Design,
    Video,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Group {
    Engineering,
    Output,
    Material,
}

struct Marker {
    path: PathBuf,
    kind: Kind,
    modified: Option<SystemTime>,
    size: u64,
    name: String,
}

fn name(path: &Path) -> String {
    path.file_name()
        .and_then(OsStr::to_str)
        .unwrap_or("")
        .to_owned()
}

fn group(path: &Path) -> Option<Group> {
    let name = name(path).to_lowercase();
    if [
        "工程",
        "工程文件",
        "剪辑工程",
        "编辑工程",
        "ae工程",
        "pr工程",
        "project",
        "projects",
        "project files",
        "edit",
    ]
    .contains(&name.as_str())
    {
        Some(Group::Engineering)
    } else if [
        "输出",
        "导出",
        "成片",
        "样片",
        "交付",
        "终版",
        "output",
        "outputs",
        "render",
        "renders",
        "export",
        "exports",
        "deliverables",
    ]
    .contains(&name.as_str())
    {
        Some(Group::Output)
    } else if [
        "素材",
        "原素材",
        "配音",
        "音频",
        "字幕",
        "assets",
        "audio",
        "footage",
        "media",
        "source",
    ]
    .contains(&name.as_str())
    {
        Some(Group::Material)
    } else {
        None
    }
}

pub(super) fn omit(path: &Path) -> bool {
    let name = name(path).to_lowercase();
    let parts = [
        "$recycle.bin",
        "system volume information",
        "windows",
        "windowsapps",
        "winsxs",
        "program files",
        "program files (x86)",
        "programdata",
        "appdata",
        ".git",
        ".svn",
        ".ssh",
        ".gnupg",
        ".aws",
        ".azure",
        ".kube",
        ".codex",
        ".claude",
        ".cache",
        "cockpit",
        "cockpit-tools",
        "personalcodexpool",
        "node_modules",
        "temp",
        "tmp",
        "cache",
        "caches",
        "缓存",
        "临时文件",
        "auto-save",
        "autosave",
        "auto save",
        "自动保存",
        "adobe premiere pro auto-save",
        "adobe premiere pro video previews",
        "adobe premiere pro audio previews",
        "media cache",
        "media cache files",
        "proxy",
        "proxies",
        "代理素材",
        "rendercache",
        "cacheclip",
        ".fusion-workbench-archive",
    ];
    let names = name
        .split_once(" (")
        .map_or(name.as_str(), |(base, _)| base);
    let archive = names.chars().take(4).all(|c| c.is_ascii_digit())
        && names.contains('年')
        && names.contains('月')
        && (names.ends_with("工作汇总") || names.ends_with("样片整理"));
    parts.contains(&name.as_str()) || name.starts_with(".fusion-workbench-") || archive
}

pub(super) fn excluded(path: &Path, exclusions: &[PathBuf]) -> bool {
    path.components().any(|component| {
        let component = component.as_os_str().to_string_lossy().to_lowercase();
        [
            ".ssh",
            ".gnupg",
            ".aws",
            ".azure",
            ".kube",
            ".codex",
            ".claude",
            "cockpit",
            "cockpit-tools",
            "personalcodexpool",
            "system volume information",
            "$recycle.bin",
        ]
        .contains(&component.as_str())
    }) || exclusions.iter().any(|root| disk::under(path, root))
}

fn file_kind(path: &Path) -> Option<Kind> {
    let filename = name(path).to_lowercase();
    if filename.starts_with("cache_")
        || filename.starts_with("proxy_")
        || filename.ends_with(".tmp")
    {
        return None;
    }
    if [
        "draft_content.json",
        "draft_info.json",
        "draft_meta_info.json",
    ]
    .contains(&filename.as_str())
    {
        return Some(Kind::Draft);
    }
    let ext = path.extension().and_then(OsStr::to_str)?.to_lowercase();
    // .ts also denotes TypeScript. The user may still explicitly attach MPEG-TS.
    if [
        "prproj", "aep", "aepx", "drp", "kdenlive", "veg", "edl", "fcpxml",
    ]
    .contains(&ext.as_str())
    {
        Some(Kind::Editor)
    } else if ["blend", "c4d", "psd", "kra", "hip"].contains(&ext.as_str()) {
        Some(Kind::Design)
    } else if ext != "ts" && disk::is_video(path) {
        Some(Kind::Video)
    } else {
        None
    }
}

fn marker(path: &Path) -> Option<Marker> {
    let kind = file_kind(path)?;
    let metadata = fs::symlink_metadata(path).ok()?;
    if disk::unsafe_entry(&metadata) || !metadata.is_file() {
        return None;
    }
    Some(Marker {
        name: name(path),
        path: path.to_path_buf(),
        kind,
        modified: metadata.modified().ok(),
        size: metadata.len(),
    })
}

fn date(time: SystemTime) -> NaiveDate {
    DateTime::<Local>::from(time).date_naive()
}

fn normalized(value: &str) -> String {
    value
        .to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric())
        .collect()
}

fn stem(path: &Path) -> String {
    path.file_stem()
        .and_then(OsStr::to_str)
        .unwrap_or("")
        .to_owned()
}

fn fingerprint(files: &mut [Marker]) -> (String, Option<NaiveDate>) {
    files.sort_by(|a, b| a.path.cmp(&b.path));
    let mut hash = Sha256::new();
    let mut latest = None;
    for file in files {
        let modified = file.modified.map(disk::stamp).unwrap_or(0);
        // Use the leaf name so that renaming/moving an intact project doesn't
        // create a rework notification just from changing its absolute path.
        hash.update((file.name.len() as u64).to_le_bytes());
        hash.update(file.name.as_bytes());
        hash.update(modified.to_le_bytes());
        hash.update(file.size.to_le_bytes());
        latest = latest.max(file.modified);
    }
    (format!("{:x}", hash.finalize()), latest.map(date))
}

fn origin(path: &Path, fingerprint: String) -> Origin {
    let key = disk::identity(path).unwrap_or_else(|| disk::path_key(path));
    Origin {
        path: path.to_path_buf(),
        key,
        fingerprint,
    }
}

fn process_entry(path: &Path, exclusions: &[PathBuf]) -> bool {
    !omit(path)
        && !excluded(path, exclusions)
        && fs::symlink_metadata(path).is_ok_and(|metadata| !disk::unsafe_entry(&metadata))
}

fn visit_group(
    path: &Path,
    group: Group,
    exclusions: &[PathBuf],
    still_running: &impl Fn() -> bool,
) -> Vec<Marker> {
    if group == Group::Material {
        return Vec::new();
    }
    WalkDir::new(path)
        .max_depth(2)
        .follow_root_links(false)
        .follow_links(false)
        .into_iter()
        .filter_entry(|e| process_entry(e.path(), exclusions))
        .take_while(|_| still_running())
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_type().is_file())
        .filter_map(|entry| marker(entry.path()))
        .filter(|file| {
            if group == Group::Engineering {
                file.kind != Kind::Video
            } else {
                file.kind == Kind::Video
            }
        })
        .take(300)
        .collect()
}

pub fn visit(
    path: &Path,
    exclusions: &[PathBuf],
    still_running: &impl Fn() -> bool,
) -> (Vec<PathBuf>, Vec<Detected>, bool) {
    let Ok(metadata) = fs::symlink_metadata(path) else {
        return (Vec::new(), Vec::new(), true);
    };
    if disk::unsafe_entry(&metadata)
        || !metadata.is_dir()
        || excluded(path, exclusions)
        || omit(path)
    {
        return (Vec::new(), Vec::new(), false);
    }
    let folder_name = name(path);
    let mut children = Vec::new();
    let mut grouped = Vec::new();
    let mut files = Vec::new();
    let mut failed = false;
    for entry in WalkDir::new(path)
        .min_depth(1)
        .max_depth(1)
        .follow_root_links(false)
        .follow_links(false)
    {
        if !still_running() {
            break;
        }
        let entry = match entry {
            Ok(entry) => entry,
            Err(_) => {
                failed = true;
                continue;
            }
        };
        let child = entry.path();
        if !process_entry(child, exclusions) {
            continue;
        }
        if entry.file_type().is_dir() {
            if let Some(group) = group(child) {
                grouped.push((child.to_path_buf(), group));
            } else {
                children.push(child.to_path_buf());
            }
        } else if entry.file_type().is_file() {
            if let Some(marker) = marker(child) {
                files.push(marker);
            }
        }
    }
    if folder_name.is_empty() {
        children.extend(grouped.into_iter().map(|(path, _)| path));
        let detected = files
            .into_iter()
            .filter(|f| f.kind == Kind::Editor)
            .map(|mut file| {
                let created = fs::symlink_metadata(&file.path)
                    .ok()
                    .and_then(|v| v.created().ok())
                    .map(date);
                let name = stem(&file.path);
                let path = file.path.clone();
                let (fingerprint, latest_edit) = fingerprint(std::slice::from_mut(&mut file));
                Detected {
                    name,
                    origin: origin(&path, fingerprint),
                    created,
                    latest_edit,
                    evidence: "磁盘根目录里的独立工程".into(),
                    confident: created.is_some(),
                    from_directory: false,
                }
            })
            .collect();
        return (children, detected, failed);
    }
    let direct_editors = files.iter().filter(|f| f.kind == Kind::Editor).count();
    let draft_content = files
        .iter()
        .any(|m| m.kind == Kind::Draft && !m.name.eq_ignore_ascii_case("draft_meta_info.json"));
    let has_engineering = grouped.iter().any(|(_, v)| *v == Group::Engineering);
    let has_output = grouped.iter().any(|(_, v)| *v == Group::Output);
    let has_material = grouped.iter().any(|(_, v)| *v == Group::Material);
    for (dir, group) in &grouped {
        files.extend(visit_group(dir, *group, exclusions, still_running));
    }
    let editors: Vec<_> = files.iter().filter(|f| f.kind == Kind::Editor).collect();
    let folder_stem = normalized(&folder_name);
    let matches_folder = !folder_stem.is_empty()
        && editors
            .iter()
            .any(|editor| normalized(&stem(&editor.path)) == folder_stem);
    let video = files.iter().any(|f| f.kind == Kind::Video);
    let design = files.iter().any(|f| f.kind == Kind::Design);
    let structure =
        has_material && has_output && video && (has_engineering || design || matches_folder);
    let direct_project = draft_content
        || (direct_editors == 1 && editors.len() == 1)
        || (direct_editors == 1 && matches_folder && has_material && has_engineering)
        || (has_engineering && editors.len() == 1);
    let ambiguous_parent =
        !children.is_empty() && direct_editors == 0 && !draft_content && !has_material;
    let created = metadata.created().ok().map(date);
    let meaningful = direct_project || structure || !editors.is_empty() || design || video;
    let confident = created.is_some() && !ambiguous_parent && (direct_project || structure);
    if !confident {
        // These directories are normally project contents. If the parent is a
        // container, traverse its project/engineering bucket to find children.
        children.extend(
            grouped
                .into_iter()
                .filter_map(|(path, group)| (group == Group::Engineering).then_some(path)),
        );
    }
    let found = if meaningful {
        let evidence = if draft_content {
            "剪辑草稿标志"
        } else if editors.len() > 1 && !matches_folder {
            "同一目录有多个工程，可能对应不同项目"
        } else if !editors.is_empty() {
            "剪辑工程文件"
        } else if structure {
            "素材和成片目录"
        } else if design {
            "制作文件，需确认是否为独立项目"
        } else {
            "视频文件，需确认是否为独立项目"
        };
        let (fingerprint, latest_edit) = fingerprint(&mut files);
        vec![Detected {
            name: folder_name,
            origin: origin(path, fingerprint),
            created,
            latest_edit,
            evidence: evidence.into(),
            confident,
            from_directory: true,
        }]
    } else {
        Vec::new()
    };
    (children, found, failed)
}

pub fn apply(data: &mut Catalog, observed: Detected) {
    let path_key = disk::path_key(&observed.origin.path);
    if data.ignored.contains(&observed.origin.key) || data.ignored.contains(&path_key) {
        return;
    }
    let known = data.projects.values_mut().find_map(|project| {
        let index = project
            .origins
            .iter()
            .position(|o| o.key == observed.origin.key || disk::path_key(&o.path) == path_key)?;
        Some((project, index))
    });
    if let Some((project, index)) = known {
        let previous = &project.origins[index];
        let changed =
            !previous.fingerprint.is_empty() && previous.fingerprint != observed.origin.fingerprint;
        if let Some(date) = observed
            .latest_edit
            .filter(|date| changed && project.month.as_ref().is_some_and(|m| month(*date) > *m))
        {
            let key = format!("{}/{}", project.id, month(date));
            data.changes
                .entry(key.clone())
                .and_modify(|change| change.date = change.date.max(date))
                .or_insert(Change {
                    id: key,
                    project_id: project.id.clone(),
                    date,
                });
        }
        project.origins[index] = observed.origin;
        data.candidates.retain(|_, c| {
            c.origin.key != project.origins[index].key && disk::path_key(&c.origin.path) != path_key
        });
        return;
    }
    let category = data.suggested_category(&observed.origin.path, observed.from_directory);
    let conflict = data.projects.values().any(|p| {
        normalized(&p.name) == normalized(&observed.name)
            || p.origins.iter().any(|o| {
                disk::under(&observed.origin.path, &o.path)
                    || disk::under(&o.path, &observed.origin.path)
            })
    });
    let key = observed.origin.key.clone();
    if observed.confident && !conflict {
        let mut project = Project::new(
            observed.name,
            category,
            observed.created,
            observed.created.map(month),
        );
        project.origins.push(observed.origin);
        data.projects.insert(project.id.clone(), project);
        data.candidates
            .retain(|_, c| c.origin.key != key && disk::path_key(&c.origin.path) != path_key);
    } else {
        data.candidates.retain(|candidate_key, c| {
            candidate_key == &key || disk::path_key(&c.origin.path) != path_key
        });
        data.candidates.insert(
            key.clone(),
            Candidate {
                id: key,
                name: observed.name,
                origin: observed.origin,
                created: observed.created,
                category_id: category,
                evidence: observed.evidence,
                conflict,
            },
        );
    }
}
