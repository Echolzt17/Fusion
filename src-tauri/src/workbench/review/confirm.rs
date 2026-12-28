use super::*;

#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Decision {
    pub(super) id: String,
    pub(super) project: String,
    pub(super) kind: String,
    #[serde(default)]
    pub(super) work: Option<String>,
    #[serde(default)]
    pub(super) link: Option<String>,
    #[serde(default)]
    pub(super) date: String,
    #[serde(default)]
    pub(super) remember: bool,
}

#[derive(Serialize)]
pub(super) struct Outcome {
    pub(super) id: String,
    pub(super) error: Option<String>,
}

fn apply(
    data: &mut Catalog,
    row: &Row,
    d: &Decision,
    links: &BTreeMap<String, (String, String)>,
) -> Result<Option<String>> {
    let v = &row.video;
    if d.kind == "ignore" && d.project.is_empty() {
        data.review.choices.insert(
            classify::key(v),
            Choice {
                project: String::new(),
                kind: "ignore".into(),
                work: None,
            },
        );
        return Ok(None);
    }
    let project = data
        .projects
        .get_mut(&d.project)
        .ok_or("请先收录或选择项目")?;
    if project
        .works
        .iter()
        .flat_map(|w| &w.videos)
        .any(|existing| existing.hash == v.hash)
    {
        return Err("相同内容已收录，未重复计数".into());
    }
    let work = match d.kind.as_str() {
        "new" => {
            let period = month(parse_date(&d.date)?);
            let label = v.path.file_stem().unwrap_or_default().to_string_lossy();
            let mut w = Work::new(title(&label)?);
            w.month_override = Some(period);
            w.final_video_id = Some(v.id.clone());
            w.videos.push(v.clone());
            let key = w.id.clone();
            project.works.push(w);
            Some(key)
        }
        "rework" | "version" => {
            let target = if let Some(link) = &d.link {
                let (project_id, work) = links.get(link).ok_or("主版本未确认，请核对后重试")?;
                if project_id != &project.id {
                    return Err("不能跨项目归组".into());
                }
                work
            } else {
                d.work.as_ref().ok_or("请选择对应作品")?
            };
            let w = project
                .works
                .iter_mut()
                .find(|w| w.id == *target)
                .ok_or("找不到对应作品")?;
            if d.kind == "rework" {
                if w.video().is_none() {
                    return Err("该作品还没有交付版本".into());
                }
                let date = parse_date(&d.date)?;
                data.reworks.push(Rework {
                    id: id(),
                    project_id: project.id.clone(),
                    work_id: Some(w.id.clone()),
                    video_id: Some(v.id.clone()),
                    date,
                    notes: format!("再次交付 · {}", v.name),
                });
            }
            // Preserve the original final pointer, month and duration.
            w.videos.push(v.clone());
            Some(target.clone())
        }
        "draft" | "ignore" => None,
        _ => return Err("不支持的操作".into()),
    };
    if d.kind != "ignore" && d.remember {
        if d.kind == "new" {
            if let Some(dir) = v.path.parent() {
                data.review.final_folders.insert(path_key(dir));
            }
        }
        for rule in classify::memory(v, &data.review) {
            let specific = rule.starts_with("name|");
            let ids = data.review.rules.entry(rule).or_default();
            if specific && d.project != row.project {
                ids.clear();
            }
            ids.insert(d.project.clone());
        }
    }
    let choice = Choice {
        project: d.project.clone(),
        kind: d.kind.clone(),
        work: work.clone(),
    };
    for path in std::iter::once(&v.path).chain(&row.copies) {
        data.review
            .choices
            .insert(format!("{}|{}", path_key(path), v.hash), choice.clone());
    }
    if work.is_some() && !row.copies.is_empty() {
        data.review
            .copies
            .entry(v.id.clone())
            .or_default()
            .extend(row.copies.clone());
    }
    Ok(work)
}

pub(super) fn submit(host: &Host, mut items: Vec<Decision>) -> Result<Vec<Outcome>> {
    if items.is_empty() {
        return Err("请先选择要确认的视频".into());
    }
    let mut ids = BTreeSet::new();
    if items.iter().any(|i| !ids.insert(i.id.clone())) {
        return Err("重复选择了同一个文件".into());
    }
    let (rev, rows, siblings) = {
        let s = host.workbench.review.lock()?;
        if s.running {
            return Err("视频仍在分析中，请稍后核对".into());
        }
        // Remember the versions the user reviewed together, including the
        // newer suggestion if the user explicitly picked an earlier cut.
        let groups = s
            .rows
            .iter()
            .filter(|r| ids.contains(&r.video.id))
            .map(|r| &r.group)
            .collect::<BTreeSet<_>>();
        let mut siblings = BTreeMap::<String, Vec<String>>::new();
        for r in &s.rows {
            if groups.contains(&r.group) && !ids.contains(&r.video.id) && !r.offline {
                siblings
                    .entry(r.group.clone())
                    .or_default()
                    .push(classify::key(&r.video));
            }
        }
        (
            s.catalog,
            s.rows
                .iter()
                .filter(|r| ids.contains(&r.video.id))
                .map(|r| (r.video.id.clone(), r.clone()))
                .collect::<BTreeMap<_, _>>(),
            siblings,
        )
    };
    let data = host.workbench.read(&host.store, |data| Ok(data.clone()))?;
    if Some(data.revision) != rev {
        return Err("项目已变化，请刷新候选".into());
    }
    items.sort_by_key(|d| d.link.is_some());
    let mut results = vec![];
    let mut verified = vec![];
    for d in items {
        let result = (|| -> Result<&Row> {
            let row = rows.get(&d.id).ok_or("候选已变化或已处理")?;
            if row.candidate.is_some()
                || row.role == "pending"
                || row.offline
                || row.video.hash.is_empty()
                || row.role == "delivered"
            {
                return Err("该候选目前不可确认".into());
            }
            if !allowed(&data, &row.video.path, &host.directory) {
                return Err("已超出筛选范围".into());
            }
            disk::video_metadata(&row.video)
                .map_err(|_| format!("「{}」已变化或不可用，请重新筛选", row.video.name))?;
            let fresh = disk::read_video(row.video.path.clone())?;
            if fresh.hash != row.video.hash || fresh.modified != row.video.modified {
                return Err("文件内容已变化，请重新筛选".into());
            }
            Ok(row)
        })();
        match result {
            Ok(row) => verified.push((d, row)),
            Err(message) => results.push(Outcome {
                id: d.id,
                error: Some(message),
            }),
        }
    }
    if !results.is_empty() {
        // A replacement can have the same length and mtime. Do not keep
        // offering its stale cached signature on the next manual scan.
        let rejected = results.iter().map(|o| &o.id).collect::<BTreeSet<_>>();
        let mut state = host.workbench.review.lock()?;
        Arc::make_mut(&mut state.cache).retain(|_, clip| !rejected.contains(&clip.video.id));
        host.workbench.review.request();
    }
    if verified.is_empty() {
        return Ok(results);
    }
    host.workbench.edit(&host.store, |data| {
        if Some(data.revision) != rev {
            return Err("项目已更新，请重新核对".into());
        }
        let mut links = BTreeMap::new();
        for (d, row) in verified {
            let result =
                disk::video_metadata(&row.video).and_then(|_| apply(data, row, &d, &links));
            if let Ok(Some(work)) = &result {
                links.insert(d.id.clone(), (d.project.clone(), work.clone()));
                if d.kind == "new" || d.kind == "rework" {
                    for key in siblings.get(&row.group).into_iter().flatten() {
                        data.review.choices.insert(
                            key.clone(),
                            Choice {
                                project: d.project.clone(),
                                kind: "version".into(),
                                work: Some(work.clone()),
                            },
                        );
                    }
                }
            }
            results.push(Outcome {
                id: d.id,
                error: result.err(),
            });
        }
        Ok(results)
    })
}
