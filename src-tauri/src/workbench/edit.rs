use super::*;

#[derive(Deserialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Edit {
    SetRoots {
        paths: Vec<PathBuf>,
    },
    SetDestination {
        path: PathBuf,
    },
    SaveCategory {
        id: Option<String>,
        name: String,
        color: String,
        position: usize,
    },
    SaveProject {
        id: Option<String>,
        name: String,
        category_id: String,
        created: Option<String>,
        month: Option<String>,
        path: Option<PathBuf>,
        details: Details,
    },
    MoveProjects {
        ids: Vec<String>,
        category_id: String,
        remember: bool,
    },
    RemoveProject {
        id: String,
    },
    MergeProject {
        from_id: String,
        to_id: String,
    },
    SplitProject {
        id: String,
        name: String,
        work_ids: Vec<String>,
    },
    ResolveCandidate {
        id: String,
        choice: String,
        category_id: Option<String>,
        project_id: Option<String>,
        period: Option<String>,
    },
    SaveWork {
        project_id: String,
        id: Option<String>,
        name: String,
        duration_seconds: Option<u32>,
        month: Option<String>,
        details: Details,
    },
    SetFinalVideo {
        project_id: String,
        work_id: String,
        video_id: String,
    },
    RemoveVideo {
        project_id: String,
        work_id: String,
        video_id: String,
    },
    RemoveWork {
        project_id: String,
        work_id: String,
    },
    CombineWorks {
        project_id: String,
        from_id: String,
        to_id: String,
    },
    SaveRework {
        project_id: String,
        change_id: Option<String>,
        rework_id: Option<String>,
        date: String,
        notes: String,
        work_id: Option<String>,
        video_id: Option<String>,
    },
    DismissChange {
        id: String,
    },
    RemoveRework {
        id: String,
    },
}

#[tauri::command]
pub async fn workbench_edit(a: State<'_, Host>, edit: Edit) -> Result<Option<String>> {
    let guard = a.updates.enter_work()?;
    let (bench, store) = (a.workbench.clone(), a.store.clone());
    blocking(move || {
        let _guard = guard;
        if let Edit::SetRoots { paths } = edit {
            let mut job = bench.scan.lock().map_err(|_| "扫描状态无法读取")?;
            if job.control.is_some() {
                return Err("请先暂停或停止当前扫描".into());
            }
            if paths.len() > 32 || paths.iter().any(|path| !disk::valid_absolute(path)) {
                return Err("扫描范围无效，最多可选择 32 个位置".into());
            }
            let mut keys = BTreeSet::new();
            let paths: Vec<_> = paths
                .into_iter()
                .filter(|path| keys.insert(disk::path_key(path)))
                .collect();
            let changed = bench.read(&store, |data| Ok(data.roots != paths))?;
            if changed {
                bench.edit(&store, |data| {
                    data.roots = paths;
                    data.checkpoint = None;
                    Ok(())
                })?;
                job.status = ScanStatus::default();
            }
            return Ok(None);
        }
        let discover = matches!(edit, Edit::SaveProject { path: Some(_), .. } | Edit::ResolveCandidate { .. });
        let result = bench.edit(&store, |data| apply_edit(data, edit))?;
        if discover {
            bench.review.request();
        }
        Ok(result)
    })
    .await
}

pub(super) fn apply_edit(data: &mut Catalog, edit: Edit) -> Result<Option<String>> {
    match edit {
        Edit::SetRoots { .. } => Err("请使用扫描范围入口".into()),
        Edit::SetDestination { path } => {
            disk::checked_path(&path, true)?;
            data.destination = Some(path);
            Ok(None)
        }
        Edit::SaveCategory {
            id: existing,
            name,
            color,
            position,
        } => {
            let name = title(&name)?;
            if !color.starts_with('#')
                || color.len() != 7
                || !color[1..].bytes().all(|c| c.is_ascii_hexdigit())
            {
                return Err("请选择有效的分类颜色".into());
            }
            if data.categories.iter().any(|c| {
                c.name.to_lowercase() == name.to_lowercase() && Some(&c.id) != existing.as_ref()
            }) {
                return Err("已有同名分类".into());
            }
            let category_id = if let Some(existing) = existing {
                let index = data
                    .categories
                    .iter()
                    .position(|c| c.id == existing)
                    .ok_or("分类已不存在")?;
                data.categories.remove(index);
                existing
            } else {
                if data.categories.len() >= 40 {
                    return Err("最多可保存 40 个分类".into());
                }
                id()
            };
            data.categories.insert(
                position.min(data.categories.len()),
                Category {
                    id: category_id.clone(),
                    name,
                    color,
                },
            );
            Ok(Some(category_id))
        }
        Edit::SaveProject {
            id: existing,
            name,
            category_id,
            created,
            month: period,
            path,
            mut details,
        } => {
            data.category(&category_id)?;
            let name = title(&name)?;
            details.sanitize()?;
            let created = created.as_deref().map(parse_date).transpose()?;
            let period = period
                .map(valid_month)
                .transpose()?
                .or_else(|| created.map(month));
            let origin = path
                .map(|path| -> Result<Origin> {
                    disk::checked_path(&path, true)?;
                    let key = disk::identity(&path).unwrap_or_else(|| disk::path_key(&path));
                    if data
                        .projects
                        .values()
                        .filter(|p| Some(&p.id) != existing.as_ref())
                        .any(|p| {
                            p.origins.iter().any(|o| {
                                o.key == key || disk::path_key(&o.path) == disk::path_key(&path)
                            })
                        })
                    {
                        return Err("此目录已关联其他项目，可使用合并操作".into());
                    }
                    Ok(Origin {
                        path,
                        key,
                        fingerprint: String::new(),
                    })
                })
                .transpose()?;
            if let Some(origin) = &origin {
                // An explicit re-link supersedes an earlier deletion/ignore.
                data.ignored.remove(&disk::path_key(&origin.path));
                data.ignored.remove(&origin.key);
            }
            let mut new = Project::new(name.clone(), category_id.clone(), created, period.clone());
            let old = if let Some(existing) = existing {
                project(data, &existing)?
            } else {
                &mut new
            };
            old.name = name;
            old.category_id = category_id;
            old.created = created;
            old.month = period;
            old.details = details;
            if let Some(origin) = origin {
                let updated = old.origins.iter_mut().find(|o| {
                    o.key == origin.key || disk::path_key(&o.path) == disk::path_key(&origin.path)
                });
                if let Some(updated) = updated {
                    updated.path = origin.path;
                } else {
                    old.origins.insert(0, origin);
                }
            }
            let result = old.id.clone();
            if new.id == result {
                data.projects.insert(result.clone(), new);
            }
            let origins = &data.projects[&result].origins;
            data.candidates.retain(|_, c| {
                !origins.iter().any(|o| {
                    o.key == c.origin.key
                        || disk::path_key(&o.path) == disk::path_key(&c.origin.path)
                })
            });
            Ok(Some(result))
        }
        Edit::MoveProjects {
            ids,
            category_id,
            remember,
        } => {
            data.category(&category_id)?;
            for id in &ids {
                if !data.projects.contains_key(id) {
                    return Err("项目已不存在".into());
                }
            }
            let mut parents = BTreeSet::new();
            for id in ids {
                let p = project(data, &id)?;
                p.category_id = category_id.clone();
                if remember {
                    for origin in &p.origins {
                        if let Some(path) = origin.path.parent().filter(|p| p.parent().is_some()) {
                            parents.insert(disk::path_key(path));
                        }
                    }
                }
            }
            for parent in parents {
                data.category_rules.insert(parent, category_id.clone());
            }
            Ok(None)
        }
        Edit::RemoveProject { id } => {
            let old = data.projects.remove(&id).ok_or("项目已不存在")?;
            data.review.remove_project(&old);
            for origin in old.origins {
                let path = disk::path_key(&origin.path);
                data.candidates.retain(|_, c| {
                    c.origin.key != origin.key && disk::path_key(&c.origin.path) != path
                });
                data.ignored.insert(path);
                data.ignored.insert(origin.key);
            }
            data.changes.retain(|_, c| c.project_id != id);
            data.reworks.retain(|record| record.project_id != id);
            Ok(None)
        }
        Edit::MergeProject { from_id, to_id } => {
            if from_id == to_id {
                return Err("请选择另一个项目".into());
            }
            if !data.projects.contains_key(&to_id) {
                return Err("目标项目已不存在".into());
            }
            let from = data.projects.remove(&from_id).ok_or("原项目已不存在")?;
            let target = project(data, &to_id)?;
            let mut replacements = Vec::new();
            for mut work in from.works {
                // An exact content match across versions is safe to consolidate.
                let existing = target.works.iter_mut().find(|w| {
                    w.videos
                        .iter()
                        .any(|v| work.videos.iter().any(|source| v.hash == source.hash))
                });
                if let Some(existing) = existing {
                    let mut videos = Vec::new();
                    for video in work.videos {
                        let replacement = if let Some(old) =
                            existing.videos.iter().find(|old| old.hash == video.hash)
                        {
                            old.id.clone()
                        } else {
                            let next = video.id.clone();
                            existing.videos.push(video.clone());
                            next
                        };
                        videos.push((video.id, replacement));
                    }
                    replacements.push((work.id, existing.id.clone(), videos));
                } else {
                    if work.month_override.is_none() && from.month != target.month {
                        work.month_override = from.month.clone();
                    }
                    target.works.push(work);
                }
            }
            target.origins.extend(from.origins);
            if target.details.notes.is_empty() {
                target.details.notes = from.details.notes;
            }
            for credit in from.details.credits {
                if !target
                    .details
                    .credits
                    .iter()
                    .any(|c| c.role == credit.role && c.person == credit.person)
                {
                    target.details.credits.push(credit);
                }
            }
            for rework in &mut data.reworks {
                if rework.project_id == from_id {
                    rework.project_id = to_id.clone();
                    if let Some((_, work, video_map)) = replacements
                        .iter()
                        .find(|(from, _, _)| Some(from) == rework.work_id.as_ref())
                    {
                        rework.work_id = Some(work.clone());
                        if let Some((_, new)) = video_map
                            .iter()
                            .find(|(from, _)| Some(from) == rework.video_id.as_ref())
                        {
                            rework.video_id = Some(new.clone());
                        }
                    }
                }
            }
            data.changes.retain(|_, c| c.project_id != from_id);
            Ok(Some(to_id))
        }
        Edit::SplitProject {
            id: source_id,
            name,
            work_ids,
        } => {
            let name = title(&name)?;
            let old = project(data, &source_id)?;
            if work_ids.is_empty()
                || work_ids
                    .iter()
                    .any(|id| !old.works.iter().any(|work| work.id == *id))
            {
                return Err("请选择要拆出的作品".into());
            }
            let mut split = Project::new(
                name,
                old.category_id.clone(),
                old.created,
                old.month.clone(),
            );
            split.details = old.details.clone();
            old.works.retain(|work| {
                if work_ids.contains(&work.id) {
                    split.works.push(work.clone());
                    false
                } else {
                    true
                }
            });
            for record in &mut data.reworks {
                if record.project_id == source_id
                    && record
                        .work_id
                        .as_ref()
                        .is_some_and(|id| work_ids.contains(id))
                {
                    record.project_id = split.id.clone();
                }
            }
            let id = split.id.clone();
            data.projects.insert(id.clone(), split);
            Ok(Some(id))
        }
        Edit::ResolveCandidate {
            id: candidate_id,
            choice,
            category_id,
            project_id,
            period,
        } => {
            let candidate = data
                .candidates
                .get(&candidate_id)
                .ok_or("扫描发现已处理")?
                .clone();
            let result = match choice.as_str() {
                "ignore" => {
                    data.ignored.insert(candidate.origin.key);
                    data.ignored.insert(disk::path_key(&candidate.origin.path));
                    None
                }
                "attach" => {
                    let project_id = project_id.ok_or("请选择已有项目")?;
                    project(data, &project_id)?.origins.push(candidate.origin);
                    Some(project_id)
                }
                "accept" => {
                    let category_id = category_id.unwrap_or(candidate.category_id);
                    data.category(&category_id)?;
                    let period = period
                        .map(valid_month)
                        .transpose()?
                        .or_else(|| candidate.created.map(month));
                    if period.is_none() {
                        return Err("创建日期未知，请指定统计月份".into());
                    }
                    let mut p =
                        Project::new(candidate.name, category_id, candidate.created, period);
                    p.origins.push(candidate.origin);
                    let id = p.id.clone();
                    data.projects.insert(id.clone(), p);
                    Some(id)
                }
                _ => return Err("处理方式无效".into()),
            };
            data.candidates.remove(&candidate_id);
            Ok(result)
        }
        Edit::SaveWork {
            project_id,
            id: existing,
            name,
            duration_seconds,
            month,
            mut details,
        } => {
            let name = title(&name)?;
            details.sanitize()?;
            let month = month.map(valid_month).transpose()?;
            let p = project(data, &project_id)?;
            let mut new = Work::new(name.clone());
            let work = if let Some(existing) = existing {
                get_work(p, &existing)?
            } else {
                &mut new
            };
            work.name = name;
            work.duration_override_seconds = duration_seconds;
            work.month_override = month;
            work.details = details;
            let id = work.id.clone();
            if id == new.id {
                p.works.push(new);
            }
            Ok(Some(id))
        }
        Edit::SetFinalVideo {
            project_id,
            work_id,
            video_id,
        } => {
            let work = get_work(project(data, &project_id)?, &work_id)?;
            if !work.videos.iter().any(|v| v.id == video_id) {
                return Err("样片版本已不存在".into());
            }
            work.final_video_id = Some(video_id);
            Ok(None)
        }
        Edit::RemoveVideo {
            project_id,
            work_id,
            video_id,
        } => {
            let work = get_work(project(data, &project_id)?, &work_id)?;
            work.videos.retain(|v| v.id != video_id);
            if work.final_video_id.as_ref() == Some(&video_id) {
                work.final_video_id = work.videos.last().map(|v| v.id.clone());
            }
            for record in &mut data.reworks {
                if record.video_id.as_ref() == Some(&video_id) {
                    record.video_id = None;
                }
            }
            Ok(None)
        }
        Edit::RemoveWork {
            project_id,
            work_id,
        } => {
            project(data, &project_id)?
                .works
                .retain(|w| w.id != work_id);
            for record in &mut data.reworks {
                if record.work_id.as_ref() == Some(&work_id) {
                    record.work_id = None;
                    record.video_id = None;
                }
            }
            Ok(None)
        }
        Edit::CombineWorks {
            project_id,
            from_id,
            to_id,
        } => {
            if from_id == to_id {
                return Err("请选择另一个作品".into());
            }
            let p = project(data, &project_id)?;
            get_work(p, &to_id)?;
            let from_index = p
                .works
                .iter()
                .position(|w| w.id == from_id)
                .ok_or("原作品已不存在")?;
            let original = p.works.remove(from_index);
            let target = get_work(p, &to_id)?;
            target.videos.extend(original.videos);
            if target.final_video_id.is_none() {
                target.final_video_id = original.final_video_id;
            }
            for entry in &mut data.reworks {
                if entry.project_id == project_id && entry.work_id.as_ref() == Some(&from_id) {
                    entry.work_id = Some(to_id.clone());
                }
            }
            Ok(Some(to_id))
        }
        Edit::SaveRework {
            project_id,
            change_id,
            rework_id,
            date,
            notes,
            work_id,
            video_id,
        } => {
            let date = parse_date(&date)?;
            let p = project(data, &project_id)?;
            if let Some(work_id) = &work_id {
                let work = get_work(p, work_id)?;
                if video_id
                    .as_ref()
                    .is_some_and(|id| !work.videos.iter().any(|v| &v.id == id))
                {
                    return Err("所选样片版本已不存在".into());
                }
            } else if video_id.is_some() {
                return Err("请先选择关联作品".into());
            }
            if let Some(c) = &change_id {
                if data
                    .changes
                    .get(c)
                    .is_none_or(|c| c.project_id != project_id)
                {
                    return Err("该项目改动已经处理".into());
                }
            }
            let rework = Rework {
                id: rework_id.clone().unwrap_or_else(id),
                project_id,
                date,
                notes: text(&notes, 3000),
                work_id,
                video_id,
            };
            let id = rework.id.clone();
            if rework_id.is_some() {
                let previous = data
                    .reworks
                    .iter_mut()
                    .find(|r| r.id == id && r.project_id == rework.project_id)
                    .ok_or("返工记录已不存在")?;
                *previous = rework;
            } else {
                data.reworks.push(rework);
            }
            if let Some(change_id) = change_id {
                data.changes.remove(&change_id);
            }
            Ok(Some(id))
        }
        Edit::DismissChange { id } => {
            data.changes.remove(&id);
            Ok(None)
        }
        Edit::RemoveRework { id } => {
            data.reworks.retain(|r| r.id != id);
            Ok(None)
        }
    }
}

pub(super) fn project<'a>(data: &'a mut Catalog, id: &str) -> Result<&'a mut Project> {
    data.projects
        .get_mut(id)
        .ok_or_else(|| "项目已不存在".into())
}
fn get_work<'a>(p: &'a mut Project, id: &str) -> Result<&'a mut Work> {
    p.works
        .iter_mut()
        .find(|w| w.id == id)
        .ok_or_else(|| "作品已不存在".into())
}
fn valid_month(value: String) -> Result<String> {
    parse_month(&value).map(|_| value)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Attachment {
    project_id: String,
    work_id: Option<String>,
    paths: Vec<PathBuf>,
}

#[tauri::command]
pub async fn workbench_add_videos(
    a: State<'_, Host>,
    attachments: Vec<Attachment>,
) -> Result<usize> {
    if attachments.len() > 100
        || attachments
            .iter()
            .map(|group| group.paths.len())
            .sum::<usize>()
            > 100
    {
        return Err("每批最多添加 100 个视频，请分批选择".into());
    }
    if attachments.is_empty() {
        return Ok(0);
    }
    let guard = a.updates.enter_work()?;
    let (bench, store) = (a.workbench.clone(), a.store.clone());
    blocking(move || {
        let _guard = guard;
        let groups = attachments
            .into_iter()
            .map(|item| {
                let videos = item
                    .paths
                    .into_iter()
                    .map(disk::read_video)
                    .collect::<Result<Vec<_>>>()?;
                Ok((item.project_id, item.work_id, videos))
            })
            .collect::<Result<Vec<_>>>()?;
        // Publish every association in this drop together. A file or target
        // failure leaves all existing associations available for retry.
        bench.edit(&store, |data| {
            let mut count = 0;
            for (project_id, work_id, videos) in groups {
                count += add_videos(project(data, &project_id)?, work_id.as_deref(), videos)?;
            }
            Ok(count)
        })
    })
    .await
}

pub(super) fn add_videos(
    p: &mut Project,
    target_id: Option<&str>,
    videos: Vec<Video>,
) -> Result<usize> {
    if let Some(id) = target_id {
        get_work(p, id)?;
    }
    let mut added = 0;
    for video in videos {
        if let Some(existing) = p
            .works
            .iter_mut()
            .flat_map(|work| &mut work.videos)
            .find(|old| old.hash == video.hash)
        {
            existing.path = video.path;
            existing.modified = video.modified;
            existing.name = video.name;
            existing.duration_seconds = video.duration_seconds.or(existing.duration_seconds);
            existing.width = video.width.or(existing.width);
            existing.height = video.height.or(existing.height);
            continue;
        }
        if let Some(id) = target_id {
            let work = get_work(p, id)?;
            work.final_video_id = Some(video.id.clone());
            work.videos.push(video);
        } else {
            let name = std::path::Path::new(&video.name)
                .file_stem()
                .and_then(|name| name.to_str())
                .unwrap_or(&video.name);
            let mut work = Work::new(name.into());
            work.final_video_id = Some(video.id.clone());
            work.videos.push(video);
            p.works.push(work);
        }
        added += 1;
    }
    Ok(added)
}
