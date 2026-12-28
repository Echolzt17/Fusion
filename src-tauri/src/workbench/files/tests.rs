use super::*;
use tempfile::{tempdir, TempDir};

struct Fixture {
    _temp: TempDir,
    app: PathBuf,
    root: PathBuf,
    db: Connection,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempdir().unwrap();
        let root = temp.path().join("作品文件夹");
        let app = root.join("app-data");
        fs::create_dir_all(&app).unwrap();
        let db = database(&app).unwrap();
        Self {
            _temp: temp,
            app,
            root,
            db,
        }
    }

    fn write(&self, relative: &str, bytes: &[u8]) -> PathBuf {
        let path = self.root.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, bytes).unwrap();
        path
    }

    fn start(&mut self) {
        let roots = vec![self.root.clone()];
        begin(&mut self.db, roots.clone(), roots, false).unwrap();
    }

    fn finish(&mut self) {
        build_index(&mut self.db, &self.app, &AtomicBool::new(false)).unwrap();
    }

    fn query(&mut self, text: &str) -> FilePage {
        search(
            &mut self.db,
            FileQuery {
                text: text.into(),
                ..FileQuery::default()
            },
        )
        .unwrap()
    }
}

#[test]
fn workbench_files_searches_every_type_beneath_project_grouping_directories() {
    let mut f = Fixture::new();
    let first = f.write("素材/客户/第一版/年会 终稿.MP4", b"one");
    let second = f.write("导出/中文/深层/项目/年会 终稿.MP4", b"second");
    f.write("导出/报价说明.PDF", b"");
    f.write("导出/ReadMe", b"");
    f.write("导出/脚本.ts", b"");
    f.write(".codex/不应出现.txt", b"");
    f.write("app-data/不应出现.txt", b"");
    f.start();
    f.finish();
    let result = f.query("终稿 年会");
    assert_eq!(result.total, 2);
    assert!(result.items.iter().any(|r| Path::new(&r.path) == first));
    assert!(result.items.iter().any(|r| Path::new(&r.path) == second));
    assert_eq!(f.query("说明.pdf").total, 1);
    assert_eq!(f.query("readme").total, 1);
    assert_eq!(f.query("脚本.ts").total, 1);
    assert_eq!(f.query("不应出现").total, 0);
    assert_eq!(f.query("年会 *.mP4").total, 2);
    assert_eq!(f.query("导出/中文 *.mp4").total, 1);
    assert_eq!(f.query(&format!("\"{}\"", first.display())).total, 1);
    assert_eq!(f.query("*.pdf").total, 1);
    assert_eq!(f.query("*.mp").total, 0);
    let folders = search(
        &mut f.db,
        FileQuery {
            text: "素材".into(),
            kind: FileKind::Folders,
            ..FileQuery::default()
        },
    )
    .unwrap();
    assert_eq!(folders.total, 1);
    assert!(folders.items[0].folder);
    let filtered = search(
        &mut f.db,
        FileQuery {
            text: "导出/中文 年会".into(),
            match_path: true,
            extension: ".mp4".into(),
            kind: FileKind::Files,
            sort: FileSort::Size,
            page: u32::MAX,
        },
    )
    .unwrap();
    assert_eq!(filtered.total, 1);
    assert_eq!(filtered.page, 0);
    assert_eq!(Path::new(&filtered.items[0].path), second);
    assert_eq!(filtered.items[0].size, 6);
}

#[test]
fn workbench_files_previous_cache_does_not_opt_into_monitoring() {
    let mut value = serde_json::to_value(IndexState::default()).unwrap();
    for field in [
        "automatic",
        "manuallyPaused",
        "revision",
        "lastChange",
        "volumes",
    ] {
        value.as_object_mut().unwrap().remove(field);
    }
    let state: IndexState = serde_json::from_value(value).unwrap();
    assert!(!state.automatic && state.volumes.is_empty());
    assert!(matches!(
        serde_json::from_str::<IndexAction>(r#"{"type":"start"}"#).unwrap(),
        IndexAction::Start {
            automatic: None,
            roots: None
        }
    ));
}

#[test]
fn workbench_files_only_resumes_interrupted_automatic_builds() {
    let mut f = Fixture::new();
    let roots = vec![f.root.clone()];
    let resume = |db: &Connection| {
        read_state(db)
            .unwrap()
            .status(vec![], &Runtime::default())
            .resume_on_open
    };
    f.start();
    assert!(!resume(&f.db));
    begin(&mut f.db, roots.clone(), roots, true).unwrap();
    assert!(resume(&f.db));
    set_manual_pause(&mut f.db, true).unwrap();
    f.db = database(&f.app).unwrap();
    assert!(!resume(&f.db));
    set_manual_pause(&mut f.db, false).unwrap();
    assert!(resume(&f.db));
    f.finish();
    assert!(!resume(&f.db));
}

#[cfg(windows)]
#[test]
fn workbench_files_live_batch_handles_renames_deletes_and_stale_events() {
    use live::Change::*;
    let mut f = Fixture::new();
    let old = f.write("a%_b/中文/终稿.mp4", b"data");
    f.write("a%_b2/保留", b"");
    let roots = vec![f.root.clone()];
    begin(&mut f.db, roots.clone(), roots, true).unwrap();
    f.finish();
    let state = read_state(&f.db).unwrap();
    let from = f.root.join("a%_b");
    let to = f.root.join("新目录");
    fs::rename(&from, &to).unwrap();
    let document = f.write("文件.PDF", b"text");
    let hidden = f.write(".codex/隐藏.txt", b"");
    let outside = f._temp.path().join("外部.txt");
    fs::write(&outside, b"").unwrap();
    let changes = [
        (old, Removed),
        (from, Removed),
        (to.clone(), Added),
        (document.clone(), Added),
        (hidden, Added),
        (outside, Added),
    ]
    .into_iter()
    .collect();
    let stop = AtomicBool::new(false);
    live::apply_changes(&mut f.db, &f.app, state.generation, changes, &stop).unwrap();
    assert_eq!(f.query("a%_b/中文").total, 0);
    assert_eq!(f.query("新目录/中文 *.mp4").total, 1);
    assert_eq!(f.query("保留").total, 1);
    assert_eq!(f.query("*.pdf").total, 1);
    assert_eq!(f.query("*.txt").total, 0);
    assert_eq!(f.query("").total, state.count + 1);
    fs::write(&document, b"changed").unwrap();
    fs::remove_dir_all(&to).unwrap();
    let batch = || {
        [(document.clone(), Write), (to.clone(), Removed)]
            .into_iter()
            .collect()
    };
    live::apply_changes(&mut f.db, &f.app, state.generation - 1, batch(), &stop).unwrap();
    assert_eq!(f.query("*.mp4").total, 1);
    live::apply_changes(&mut f.db, &f.app, state.generation, batch(), &stop).unwrap();
    let final_state = read_state(&f.db).unwrap();
    assert_eq!(final_state.count, 3);
    assert_eq!(final_state.revision, 2);
    assert!(final_state.last_change.is_some());
    assert_eq!(f.query("*.pdf").items[0].size, 7);
    assert_eq!(f.query("*.mp4").total, 0);
    clear(&mut f.db, Some(vec![f.root.clone()])).unwrap();
    live::apply_changes(&mut f.db, &f.app, state.generation, batch(), &stop).unwrap();
    assert_eq!(f.query("").total, 0);
}

#[test]
fn workbench_files_pages_past_the_project_sampling_limit() {
    let mut f = Fixture::new();
    for n in 0..=304 {
        f.write(&format!("素材/片段 {n:03}.mov"), b"");
    }
    f.start();
    f.finish();
    for (page, expected_count) in [(0, 100), (1, 100), (2, 100), (3, 5)] {
        let result = search(
            &mut f.db,
            FileQuery {
                text: "片段".into(),
                page,
                ..FileQuery::default()
            },
        )
        .unwrap();
        assert_eq!(result.items.len(), expected_count);
        assert_eq!(result.total, 305);
        assert_eq!(
            result.items.first().unwrap().name,
            format!("片段 {:03}.mov", page * 100)
        );
    }
}

#[test]
fn workbench_files_refresh_publishes_atomically_and_reopens_pending_scan() {
    let mut f = Fixture::new();
    let old = f.write("作品/旧文件.txt", b"");
    f.start();
    f.finish();
    let first = f.query("作品");
    assert_eq!(f.query("旧文件").total, 1);
    fs::rename(old, f.root.join("作品/新文件.txt")).unwrap();
    f.start();
    assert_eq!(f.query("旧文件").total, 1);
    assert_eq!(f.query("新文件").total, 0);
    build_index(&mut f.db, &f.app, &AtomicBool::new(true)).unwrap();
    f.db = database(&f.app).unwrap();
    assert!(read_state(&f.db).unwrap().building);
    f.finish();
    assert_eq!(f.query("旧文件").total, 0);
    let next = f.query("新文件");
    assert_ne!(first.generation, next.generation);
    assert_eq!(next.total, 1);
    clear(&mut f.db, Some(vec![f.root.clone()])).unwrap();
    assert_eq!(read_state(&f.db).unwrap().roots, Some(vec![f.root.clone()]));
    assert_eq!(f.query("").generation, None);
    assert!(f.root.join("作品/新文件.txt").is_file());
}

#[test]
fn workbench_files_unreadable_scope_keeps_published_snapshot() {
    let mut f = Fixture::new();
    f.write("旧文件.txt", b"");
    f.start();
    f.finish();
    let root = f.root.join("已断开");
    begin(&mut f.db, vec![f.root.clone()], vec![root], false).unwrap();
    assert!(build_index(&mut f.db, &f.app, &AtomicBool::new(false)).is_err());
    assert_eq!(f.query("旧文件").total, 1);
}

#[test]
fn workbench_files_does_not_open_a_newer_cache_schema() {
    let f = Fixture::new();
    f.db.pragma_update(None, "user_version", 2).unwrap();
    assert!(database(&f.app).is_err());
    assert_eq!(
        f.db.pragma_query_value(None, "user_version", |r| r.get::<_, u32>(0))
            .unwrap(),
        2
    );
}

#[cfg(windows)]
#[test]
fn workbench_files_skips_junctions_even_inside_scope() {
    let mut f = Fixture::new();
    let inside = f.root.join("inside");
    let outside = f.root.join("outside");
    fs::create_dir(&inside).unwrap();
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("不应经过联接.txt"), b"").unwrap();
    crate::workbench::tests::make_fixture_junction(&f.root);
    begin(&mut f.db, vec![inside.clone()], vec![inside], false).unwrap();
    f.finish();
    assert_eq!(f.query("").total, 0);
    assert_eq!(read_state(&f.db).unwrap().skipped, 1);
}
