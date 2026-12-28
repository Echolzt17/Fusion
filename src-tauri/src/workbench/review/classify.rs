use super::*;

fn stem(v: &Video) -> String {
    Path::new(&v.name)
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .to_lowercase()
}
fn compact(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}
fn has(s: &str, words: &[&str]) -> bool {
    words.iter().any(|w| s.contains(w))
}
fn sample(s: &str) -> bool {
    let clean = s.replace("无水印", "").replace("去水印", "");
    has(
        &clean,
        &[
            "送审",
            "样片",
            "内部",
            "草稿",
            "小样",
            "预览",
            "水印",
            "测试版",
            "初稿",
            "审片",
            "试剪",
            "demo",
            "preview",
            "draft",
            "sample",
            "roughcut",
            "审核版",
        ],
    )
}
fn final_hint(s: &str) -> bool {
    has(
        s,
        &[
            "成片",
            "交付",
            "定稿",
            "终版",
            "正式版",
            "最终",
            "final",
            "master",
            "deliverable",
        ],
    )
}
fn role(data: &Catalog, v: &Video) -> &'static str {
    let s = stem(v);
    let mut dirs = vec![];
    for dir in v.path.ancestors().skip(1) {
        let name = dir
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_lowercase();
        dirs.push(name);
        if data.review.roots.iter().any(|p| p == dir)
            || data
                .projects
                .values()
                .any(|p| p.origins.iter().any(|o| o.path == dir))
        {
            break;
        }
    }
    if sample(&s) || dirs.iter().any(|part| sample(part)) {
        return "draft";
    }
    if final_hint(&s) || dirs.iter().any(|part| final_hint(part)) {
        return "new";
    }
    if v.path
        .parent()
        .is_some_and(|p| data.review.final_folders.contains(&path_key(p)))
    {
        return "learned";
    }
    "review"
}

pub(super) fn owner(data: &Catalog, v: &Video) -> String {
    assign(data, v).0
}
pub(super) fn is_draft(data: &Catalog, v: &Video) -> bool {
    data.review
        .choices
        .get(&key(v))
        .map_or_else(|| role(data, v) == "draft", |choice| choice.kind == "draft")
}
pub(super) fn key(v: &Video) -> String {
    format!("{}|{}", path_key(&v.path), v.hash)
}
pub(super) fn memory(v: &Video, book: &Book) -> Vec<String> {
    let s = stem(v);
    let mut keys = vec![];
    let Some(dir) = v.path.parent() else {
        return keys;
    };
    let folder = path_key(dir);
    let prefix = compact(s.split(['_', '-', ' ', '（', '(']).next().unwrap_or(""));
    let prefix = prefix.trim_end_matches(|c: char| c.is_ascii_digit());
    if prefix.chars().count() >= 3
        && !has(
            prefix,
            &[
                "成片",
                "送审",
                "final",
                "视频",
                "宣传片",
                "样片",
                "导出",
                "竖版",
                "横版",
            ],
        )
    {
        keys.push(format!("name|{folder}|{prefix}"));
    }
    if book
        .roots
        .iter()
        .any(|r| under(dir, r) && path_key(r) != folder)
        && !book.roots.iter().any(|r| path_key(r) == folder)
    {
        keys.push(format!("folder|{folder}"));
    }
    keys
}

fn assign(data: &Catalog, v: &Video) -> (String, Option<String>, String) {
    if let Some(choice) = data
        .review
        .choices
        .get(&key(v))
        .filter(|c| data.projects.contains_key(&c.project) || c.kind == "ignore")
    {
        return (choice.project.clone(), None, "已确认归属".into());
    }
    let mut owners = BTreeSet::new();
    let mut hints = vec![];
    let mut depth = 0;
    for p in data.projects.values() {
        for o in &p.origins {
            if !under(&v.path, &o.path) {
                continue;
            }
            let n = o.path.components().count();
            if n > depth {
                owners.clear();
                depth = n;
            }
            if n == depth {
                owners.insert(p.id.clone());
            }
        }
    }
    if !owners.is_empty() {
        hints.push("项目目录");
    }
    if let Some(c) = data
        .candidates
        .values()
        .filter(|c| under(&v.path, &c.origin.path))
        .max_by_key(|c| c.origin.path.components().count())
    {
        if c.origin.path.components().count() > depth {
            return (
                String::new(),
                Some(c.name.clone()),
                "先在扫描发现中收录项目".into(),
            );
        }
    }
    let name = compact(&stem(v));
    let names: Vec<_> = data
        .projects
        .values()
        .filter_map(|p| {
            let label = compact(&p.name);
            (label.chars().count() >= 2 && name.contains(&label))
                .then_some((label.len(), p.id.clone()))
        })
        .collect();
    if let Some(longest) = names.iter().map(|(n, _)| *n).max() {
        owners.extend(
            names
                .into_iter()
                .filter(|(n, _)| *n == longest)
                .map(|(_, id)| id),
        );
        hints.push("文件名");
    }
    for k in memory(v, &data.review) {
        if let Some(ids) = data.review.rules.get(&k) {
            owners.extend(
                ids.iter()
                    .filter(|id| data.projects.contains_key(*id))
                    .cloned(),
            );
            hints.push("本机记忆");
        }
    }
    match owners.len() {
        1 => (owners.pop_first().unwrap(), None, hints.join("、")),
        0 => (String::new(), None, "未找到匹配的项目".into()),
        _ => (
            String::new(),
            None,
            format!("归属冲突 · {}", hints.join("、")),
        ),
    }
}

pub(super) fn initial(data: &Catalog, v: &Video) -> Row {
    let (project, candidate, reason) = assign(data, v);
    let time = (v.modified > 0)
        .then(|| DateTime::from_timestamp((v.modified / 1_000_000_000) as i64, 0))
        .flatten()
        .map(|t| t.with_timezone(&Local));
    Row {
        video: v.clone(),
        project,
        candidate,
        group: v.id.clone(),
        work: None,
        role: "pending",
        reason,
        recommended: false,
        date: time
            .map(|t| t.format("%Y-%m-%d").to_string())
            .unwrap_or_default(),
        modified_text: time
            .map(|t| t.format("%Y-%m-%d %H:%M:%S").to_string())
            .unwrap_or_default(),
        copies: vec![],
        offline: false,
    }
}

struct Name {
    base: String,
    explicit: bool,
}
fn name(v: &Video) -> Name {
    let mut s = stem(v);
    // A date in a filename is never the ordering key.
    s = s
        .split(['_', ' ', '.', '（', '）'])
        .filter(|part| {
            !["%Y%m%d", "%Y-%m-%d"]
                .iter()
                .any(|format| chrono::NaiveDate::parse_from_str(part, format).is_ok())
        })
        .collect::<Vec<_>>()
        .join("_");
    let mut explicit = false;
    for word in [
        "修改稿",
        "修改版",
        "修订版",
        "修订",
        "修改",
        "改字幕",
        "改稿",
        "改版",
        "调整版",
        "更新版",
        "终稿",
        "定稿",
        "最终版",
        "最终",
        "终版",
        "成片",
        "正式版",
        "final",
        "_rev",
        "版本",
        "副本",
        "拷贝",
        "copy",
    ] {
        if s.contains(word) {
            explicit |= has(word, &["修订", "改", "调整", "更新", "_rev", "版本"]);
            s = s.replace(word, "");
        }
    }
    let mut s = compact(&s);
    // Remove version suffixes for comparison only. Numbering by itself is ambiguous.
    for _ in 0..3 {
        let base = s.trim_end_matches(|c: char| c.is_ascii_digit());
        if base == s || base.is_empty() {
            break;
        }
        if let Some(rest) = base.strip_suffix('v').or_else(|| base.strip_suffix('改')) {
            if !rest.is_empty() {
                s = rest.into();
                explicit = true;
                continue;
            }
        }
        s = base.into();
        break;
    }
    // Preserve a channel / language distinction expressed by folder alone.
    let folders = v
        .path
        .parent()
        .unwrap_or(Path::new(""))
        .to_string_lossy()
        .to_lowercase();
    for label in [
        "粤语",
        "国语",
        "普通话",
        "中文版",
        "英文",
        "日语",
        "韩语",
        "抖音",
        "快手",
        "小红书",
        "视频号",
        "横版",
        "竖版",
        "精简版",
        "短版",
        "长版",
    ] {
        if folders.contains(label) && !s.contains(label) {
            s.push_str(label);
        }
    }
    Name { base: s, explicit }
}
fn compatible(x: &Video, y: &Video) -> bool {
    let size = |v: &Video| Some((v.width?, v.height?, v.duration_seconds?));
    let (Some((w, h, a)), Some((u, k, b))) = (size(x), size(y)) else {
        return false;
    };
    let ar = w as f64 / h as f64;
    let br = u as f64 / k as f64;
    (ar - br).abs() <= 0.05 && a.abs_diff(b) <= 2.max(a.max(b) / 15)
}
fn prior(data: &Catalog, r: &Row) -> Option<(String, bool)> {
    let p = data.projects.get(&r.project)?;
    let base = name(&r.video).base;
    let mut matches = BTreeSet::new();
    for work in &p.works {
        for old in &work.videos {
            if old.hash == r.video.hash {
                return Some((work.id.clone(), true));
            }
            if path_key(&r.video.path) == path_key(&old.path)
                || (!base.is_empty() && base == name(old).base && compatible(&r.video, old))
            {
                matches.insert(work.id.clone());
            }
        }
    }
    matches.pop_first().map(|id| {
        (
            if matches.is_empty() {
                id
            } else {
                String::new()
            },
            false,
        )
    })
}

fn compare(
    cache: &mut Cache,
    x: &Video,
    y: &Video,
    rt: &Runtime,
    inspect: bool,
    sampled: &mut usize,
) -> Option<bool> {
    let keys = [path_key(&x.path), path_key(&y.path)];
    for k in &keys {
        let clip = cache.get_mut(k)?;
        if clip.frames.is_none()
            && inspect
            && !rt.stop.load(Ordering::Acquire)
            && disk::video_metadata(&clip.video).is_ok()
        {
            clip.frames = Some(frames::extract(&clip.video.path));
            *sampled += 1;
        }
    }
    frames::similar(
        cache[&keys[0]].frames.as_deref()?,
        cache[&keys[1]].frames.as_deref()?,
    )
}

pub(super) fn classify(
    data: &Catalog,
    cache: &mut Cache,
    rt: &Runtime,
    inspect: bool,
) -> Result<(Vec<Row>, usize)> {
    let mut rows: Vec<Row> = vec![];
    let mut seen = BTreeMap::<(String, String), usize>::new();
    let mut samples = 0;
    let mut clips = cache.values().collect::<Vec<_>>();
    clips.sort_by_cached_key(|c| {
        (
            c.offline,
            is_draft(data, &c.video),
            has(&stem(&c.video), &["副本", "拷贝", "copy"]),
            c.video.modified,
        )
    });
    for clip in clips {
        let v = &clip.video;
        let mut r = initial(data, v);
        r.offline = clip.offline;
        if v.hash.is_empty() || clip.offline {
            if clip.offline && is_draft(data, v) {
                r.role = "draft";
            }
            r.reason = if clip.offline {
                "原版本暂不可用 · 仅保留记录"
            } else {
                "文件仍在写入或暂不可读"
            }
            .into();
            rows.push(r);
            continue;
        }
        if !r.project.is_empty() {
            let identity = (r.project.clone(), v.hash.clone());
            if let Some(i) = seen.get(&identity) {
                rows[*i].copies.push(v.path.clone());
                continue;
            }
            seen.insert(identity, rows.len());
        }
        r.role = role(data, v);
        if r.role == "learned" {
            r.role = "new";
            r.reason.push_str(" · 常用交付目录");
        }
        if let Some((work, exact)) = prior(data, &r) {
            if !work.is_empty() {
                r.work = Some(work);
            }
            if exact {
                r.role = "delivered";
                r.reason = "已收录版本 · 不重复计数".into();
            } else if r.role != "draft"
                && (r.work.is_none()
                    || (!name(v).explicit
                        && !data.projects[&r.project]
                            .works
                            .iter()
                            .flat_map(|w| &w.videos)
                            .any(|old| path_key(&old.path) == path_key(&v.path))))
            {
                r.role = "review";
                r.reason = "与已交付作品相近 · 请核对是否独立交付或返工".into();
            } else if r.role != "draft" {
                r.role = "rework";
                r.reason = "与已交付作品相关 · 再次交付后才记返工".into();
            }
        }
        if let Some(c) = data.review.choices.get(&key(v)).filter(|c| {
            c.project == r.project && matches!(c.kind.as_str(), "ignore" | "draft" | "version")
        }) {
            if r.role != "delivered" {
                r.role = match c.kind.as_str() {
                    "ignore" => "ignored",
                    "version" => "history",
                    _ => "draft",
                };
                r.work = c.work.clone();
                r.reason = "已保存人工判断".into();
            }
        }
        if r.project.is_empty() && r.role != "ignored" {
            r.role = "review";
        }
        if r.role == "draft" {
            r.reason.push_str(" · 送审或样片，暂不计数");
        }
        if r.role == "new" {
            if !r.reason.contains("常用交付目录") {
                r.reason.push_str(" · 成片标识");
            }
            if v.duration_seconds.is_none()
                || v.width.is_none()
                || v.height.is_none()
                || r.date.is_empty()
            {
                r.role = "review";
                r.reason.push_str(" · 媒体信息不全");
            }
        }
        rows.push(r);
    }
    rows.sort_by_key(|r| std::cmp::Reverse(r.video.modified));
    let mut buckets = BTreeMap::<(String, String), Vec<usize>>::new();
    for (i, r) in rows.iter().enumerate() {
        if r.project.is_empty() || !matches!(r.role, "new" | "review" | "rework") {
            continue;
        }
        let n = name(&r.video);
        if n.base.is_empty() {
            continue;
        }
        buckets
            .entry((r.project.clone(), n.base))
            .or_default()
            .push(i);
    }
    for indices in buckets.values() {
        let mut leaders: Vec<usize> = vec![];
        for &i in indices {
            if rt.stop.load(Ordering::Acquire) {
                return Err("已暂停".into());
            }
            let mut merged = false;
            for &j in &leaders {
                let (a, b) = rows.split_at_mut(i);
                let (first, next) = (&mut a[j], &mut b[0]);
                let (x, y) = (&first.video, &next.video);
                if !compatible(x, y) {
                    continue;
                }
                let similar = compare(cache, x, y, rt, inspect, &mut samples);
                let revision = name(x).explicit || name(y).explicit;
                if similar == Some(false) {
                    first.reason.push_str(" · 正片不同");
                    next.reason.push_str(" · 正片不同");
                    continue;
                }
                let tied = x.modified / 1_000_000_000 == y.modified / 1_000_000_000;
                if similar == Some(true)
                    && revision
                    && !tied
                    && first.role != "review"
                    && next.role == first.role
                    && next.work == first.work
                {
                    next.group = first.group.clone();
                    next.role = "history";
                    next.reason = "修订标识、时长与多处画面吻合 · 较早版本".into();
                    first.reason.push_str(" · 同组最新");
                    merged = true;
                    break;
                }
                let why = if tied {
                    "修改时间相同"
                } else if similar.is_none() {
                    "正片比对证据不足"
                } else {
                    "画面接近，需核对编号、配音或用途"
                };
                for row in [first, next] {
                    row.role = "review";
                    row.reason = why.into();
                }
                break;
            }
            if !merged {
                leaders.push(i);
            }
        }
    }
    for r in &mut rows {
        r.recommended = r.role == "new";
        if r.role == "review" && !r.project.is_empty() && !r.reason.contains("核对") {
            r.reason.push_str(" · 需核对");
        }
    }
    Ok((rows, samples))
}
