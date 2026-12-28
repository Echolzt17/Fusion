use super::*;

use std::{fs, thread};
use tempfile::tempdir;

fn fixture(root: &Path) -> Host {
    let app = root.join("app");
    fs::create_dir_all(&app).unwrap();
    Host::new(
        Arc::new(Store::open(&app.join("test.sqlite")).unwrap()),
        Arc::new(Updates::new(app.join("updates"))),
        Arc::new(Mutex::new(CloseIntent::default())),
        app,
    )
}

fn project(host: &Host, dir: &Path, label: &str) -> String {
    let mut p = Project::new(label.into(), "trial".into(), None, Some("2026-11".into()));
    p.origins.push(Origin {
        path: dir.into(),
        key: path_key(dir),
        fingerprint: String::new(),
    });
    let id = p.id.clone();
    host.workbench
        .edit(&host.store, |d| {
            d.projects.insert(p.id.clone(), p);
            Ok(())
        })
        .unwrap();
    id
}

fn finish(host: &Host) -> Reply {
    let t = Instant::now();
    loop {
        let r = process(host, Action::Poll { since: u64::MAX }).unwrap();
        assert!(r.error.is_none(), "{:?}", r.error);
        if !r.running {
            return r;
        }
        assert!(t.elapsed() < Duration::from_secs(60));
        thread::sleep(Duration::from_millis(60));
    }
}

fn decision(row: &Row, kind: &str, date: &str) -> confirm::Decision {
    confirm::Decision {
        id: row.video.id.clone(),
        project: row.project.clone(),
        kind: kind.into(),
        work: row.work.clone(),
        link: None,
        date: date.into(),
        remember: true,
    }
}

#[test]
#[cfg(windows)]
#[ignore = "Uses the explicitly configured FFmpeg test fixture generator"]
fn workbench_review_windows_multiframe_and_cache() {
    let sandbox = tempdir().unwrap();
    let dir = sandbox.path().join("发布会").join("成片");
    fs::create_dir_all(&dir).unwrap();
    let host = fixture(sandbox.path());
    project(&host, dir.parent().unwrap(), "发布会");
    for i in 1..=2 {
        let path = dir.join(format!("发布会_横版_V{i}.mp4"));
        let status =
            std::process::Command::new(std::env::var_os("FUSION_WORKBENCH_TEST_FFMPEG").unwrap())
                .args([
                    "-nostdin",
                    "-loglevel",
                    "error",
                    "-f",
                    "lavfi",
                    "-i",
                    "testsrc2=size=320x180:rate=12:duration=5",
                    "-c:v",
                    "libx264",
                    "-metadata",
                    &format!("title=V{i}"),
                    "-pix_fmt",
                    "yuv420p",
                ])
                .arg(&path)
                .status()
                .unwrap();
        assert!(status.success());
        fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(1798000000 + i * 86400))
            .unwrap();
    }
    process(&host, Action::Scan).unwrap();
    let first = finish(&host);
    assert_eq!(first.sampled, 2);
    let rows = first.rows.unwrap();
    let cache = host.workbench.review.lock().unwrap().cache.clone();
    let frames = cache.values().next().unwrap().frames.as_ref().unwrap();
    assert_eq!(frames.len(), 4);
    assert_ne!(frames[0], frames[3]);
    assert!(rows[0].recommended, "{}", rows[0].reason);
    assert_eq!(rows[1].role, "history");
    let host = fixture(sandbox.path());
    process(&host, Action::Scan).unwrap();
    let second = finish(&host);
    assert_eq!(second.sampled, 0);
    assert_eq!(second.rows.unwrap()[1].role, "history");
}

#[test]
fn workbench_review_scan_coverage_rework_duplicate_and_archive() {
    let sandbox = tempdir().unwrap();
    let root = sandbox.path().join("春季发布会");
    let dir = root.join("部门/剪辑/交付/成片");
    fs::create_dir_all(&dir).unwrap();
    let host = fixture(sandbox.path());
    let pid = project(&host, &root, "春季发布会");
    for i in 0..305 {
        fs::write(dir.join(format!("item{i}.txt")), b"test").unwrap();
    }
    let original = dir.join("春季发布会_横版.mp4");
    let backup = dir.join("春季发布会_横版_副本.mp4");
    fs::write(&original, b"horizontal").unwrap();
    fs::copy(&original, &backup).unwrap();
    fs::write(dir.join("春季发布会_竖版.mp4"), b"vertical").unwrap();
    fs::write(dir.join("春季发布会_15秒.mp4"), b"short").unwrap();
    fs::write(dir.join("内部送审.mp4"), b"draft").unwrap();
    for folder in ["proxy", "2026年12月工作汇总", "缓存"] {
        fs::create_dir(dir.join(folder)).unwrap();
        fs::write(dir.join(folder).join("ignore.mp4"), b"x").unwrap();
    }
    fs::write(sandbox.path().join("outside.mp4"), b"outside").unwrap();
    process(
        &host,
        Action::Configure {
            roots: vec![dir.clone()],
            automatic: false,
        },
    )
    .unwrap();
    let r = finish(&host);
    let rows = r.rows.unwrap();
    assert_eq!(rows.len(), 4);
    assert_eq!(rows.iter().filter(|r| r.role == "draft").count(), 1);
    assert!(rows.iter().all(|r| !r.recommended));
    assert_eq!(
        rows.iter()
            .find(|r| r.video.path == original)
            .unwrap()
            .copies
            .len(),
        1
    );
    let items = rows
        .iter()
        .filter(|r| r.role != "draft")
        .map(|r| decision(r, "new", "2026-12-23"))
        .collect::<Vec<_>>();
    let result = confirm::submit(&host, items.clone()).unwrap();
    assert!(result.iter().all(|o| o.error.is_none()));
    assert!(confirm::submit(&host, items).is_err());
    fs::write(&original, b"modified subtitles").unwrap();
    process(&host, Action::Scan).unwrap();
    let revised = finish(&host)
        .rows
        .unwrap()
        .into_iter()
        .find(|r| r.video.path == original)
        .unwrap();
    assert_eq!(revised.role, "rework");
    confirm::submit(&host, vec![decision(&revised, "rework", "2027-01-04")]).unwrap();
    let data = load(&host.store).unwrap();
    assert_eq!(data.projects[&pid].works.len(), 3);
    let dec = MonthReport::new(&data, "2026-12");
    assert_eq!(dec.totals.works, 3);
    let jan = MonthReport::new(&data, "2027-01");
    assert_eq!((jan.totals.works, jan.totals.reworks), (0, 1));
    for (period, n) in [("2026-12", 3), ("2027-01", 1)] {
        let out = export::run(
            &data,
            export::Kind::Full,
            period,
            sandbox.path(),
            |_, _, _| Ok(()),
        )
        .unwrap();
        let files = walkdir::WalkDir::new(out)
            .into_iter()
            .flatten()
            .filter(|e| disk::is_video(e.path()))
            .map(|e| fs::read(e.path()).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(files.len(), n);
        assert!(files.contains(&if n == 3 {
            b"horizontal".to_vec()
        } else {
            b"modified subtitles".to_vec()
        }));
    }
    fs::remove_file(backup).unwrap();
    assert!(export::run(
        &data,
        export::Kind::Samples,
        "2026-12",
        sandbox.path(),
        |_, _, _| Ok(())
    )
    .is_err());
}

#[test]
fn workbench_review_confirm_refuses_stale_content_and_locks_manual_month() {
    let s = tempdir().unwrap();
    let host = fixture(s.path());
    let root = s.path().join("活动");
    fs::create_dir(&root).unwrap();
    let project = project(&host, &root, "活动");
    let stale = root.join("横版.mp4");
    fs::write(&stale, b"abc").unwrap();
    let changed = fs::metadata(&stale).unwrap().modified().unwrap();
    let current = root.join("竖版.mp4");
    fs::write(&current, b"current").unwrap();
    let jan = chrono::NaiveDate::from_ymd_opt(2027, 1, 1)
        .unwrap()
        .and_hms_opt(0, 0, 1)
        .unwrap()
        .and_local_timezone(Local)
        .single()
        .unwrap();
    fs::File::options()
        .write(true)
        .open(&current)
        .unwrap()
        .set_modified(jan.into())
        .unwrap();
    process(&host, Action::Scan).unwrap();
    let rows = finish(&host).rows.unwrap();
    assert_eq!(
        rows.iter().find(|r| r.video.path == current).unwrap().date,
        "2027-01-01"
    );
    fs::write(&stale, b"xyz").unwrap();
    fs::File::options()
        .write(true)
        .open(&stale)
        .unwrap()
        .set_modified(changed)
        .unwrap();
    let items = rows
        .iter()
        .map(|r| decision(r, "new", "2026-12-01"))
        .collect::<Vec<_>>();
    let results = confirm::submit(&host, items).unwrap();
    assert_eq!(results.iter().filter(|o| o.error.is_some()).count(), 1);
    host.workbench
        .edit(&host.store, |d| {
            let p = d.projects.get_mut(&project).unwrap();
            assert_eq!(p.works.len(), 1);
            assert_eq!(p.works[0].video().unwrap().path, current);
            p.month = Some("2027-02".into());
            Ok(())
        })
        .unwrap();
    let data = load(&host.store).unwrap();
    assert_eq!(MonthReport::new(&data, "2026-12").totals.works, 1);
    assert_eq!(MonthReport::new(&data, "2027-02").totals.works, 0);
}

#[test]
fn workbench_review_learns_only_confirmed_hints_in_shared_output() {
    let s = tempdir().unwrap();
    let host = fixture(s.path());
    let shared = s.path().join("导出");
    fs::create_dir(&shared).unwrap();
    let p = project(&host, &s.path().join("A"), "品牌甲");
    let q = project(&host, &s.path().join("B"), "品牌乙");
    fs::write(shared.join("春季发布会_横版.mp4"), b"wide").unwrap();
    process(
        &host,
        Action::Configure {
            roots: vec![shared.clone()],
            automatic: false,
        },
    )
    .unwrap();
    let row = finish(&host).rows.unwrap().pop().unwrap();
    assert!(row.project.is_empty());
    assert!(load(&host.store).unwrap().review.rules.is_empty());
    let mut d = decision(&row, "draft", "2026-12-01");
    d.project = p.clone();
    confirm::submit(&host, vec![d]).unwrap();
    for label in [
        "春季发布会_竖版",
        "春季发布会_品牌乙",
        "品牌乙_横版",
        "其他客户",
    ] {
        fs::write(shared.join(format!("{label}.mp4")), label.as_bytes()).unwrap();
    }
    process(&host, Action::Scan).unwrap();
    let rows = finish(&host).rows.unwrap();
    let owner = |label: &str| {
        rows.iter()
            .find(|r| r.video.name == format!("{label}.mp4"))
            .unwrap()
            .project
            .as_str()
    };
    assert_eq!(owner("春季发布会_竖版"), p);
    assert_eq!(owner("品牌乙_横版"), q);
    assert_eq!(owner("春季发布会_品牌乙"), "");
    assert_eq!(owner("其他客户"), "");
    assert_eq!(load(&host.store).unwrap().projects[&p].works.len(), 0);
    process(&host, Action::Forget).unwrap();
    let rows = finish(&host).rows.unwrap();
    assert!(rows
        .iter()
        .find(|r| r.video.name == "春季发布会_竖版.mp4")
        .unwrap()
        .project
        .is_empty());
    assert_eq!(
        rows.iter()
            .find(|r| r.video.name == "春季发布会_横版.mp4")
            .unwrap()
            .project,
        p
    );
}

#[test]
fn workbench_review_numbering_alone_never_folds_an_independent_delivery() {
    let s = tempdir().unwrap();
    let host = fixture(s.path());
    let root = s.path().join("成片");
    fs::create_dir(&root).unwrap();
    let pid = project(&host, &root, "活动");
    let data = load(&host.store).unwrap();
    let mut cache = Cache::new();
    let pixels: Vec<u8> = (0..288).map(|i| if i % 6 < 3 { 32 } else { 224 }).collect();
    let inverse: Vec<u8> = pixels.iter().map(|x| 255 - x).collect();
    for (index, (label, frame)) in [
        ("宣传片01", &pixels),
        ("宣传片02", &inverse),
        ("活动01", &pixels),
        ("活动02", &pixels),
        ("广告_粤语版", &pixels),
        ("广告_国语版", &pixels),
    ]
    .into_iter()
    .enumerate()
    {
        let path = root.join(format!("{label}.mp4"));
        let video = Video {
            id: id(),
            name: format!("{label}.mp4"),
            path: path.clone(),
            size: 33,
            modified: 1790000000000000000 + index as u64 * 10000000000,
            hash: format!("hash{index}"),
            duration_seconds: Some(60),
            width: Some(1920),
            height: Some(1080),
        };
        cache.insert(
            path_key(&path),
            Clip {
                video,
                frames: Some(vec![frame.clone(); 4]),
                offline: false,
            },
        );
    }
    let (rows, _) = classify::classify(&data, &mut cache, &host.workbench.review, true).unwrap();
    assert_eq!(rows.iter().filter(|r| r.recommended).count(), 4);
    assert!(rows
        .iter()
        .all(|r| r.project == pid && r.group == r.video.id));
    assert!(rows
        .iter()
        .filter(|r| r.video.name.starts_with("活动"))
        .all(|r| r.role == "review"));
    assert_eq!(frames::similar(&[vec![0; 288]], &[vec![0; 288]]), None);
}

#[test]
fn workbench_review_pause_offline_and_reconnect_preserve_catalog() {
    let s = tempdir().unwrap();
    let host = fixture(s.path());
    let root = s.path().join("demo");
    fs::create_dir(&root).unwrap();
    let pid = project(&host, &root, "演示");
    fs::write(root.join("试片.mp4"), b"draft").unwrap();
    process(&host, Action::Scan).unwrap();
    assert_eq!(finish(&host).scanned, 1);
    process(&host, Action::Pause).unwrap();
    fs::write(root.join("试片2.mp4"), b"draft2").unwrap();
    let paused = finish(&host);
    assert!(paused.paused);
    assert_eq!(paused.scanned, 1);
    fs::rename(&root, s.path().join("offline")).unwrap();
    process(&host, Action::Scan).unwrap();
    let offline = finish(&host);
    assert!(offline.rows.unwrap()[0].offline);
    assert!(!offline.issues.is_empty());
    fs::rename(s.path().join("offline"), &root).unwrap();
    process(&host, Action::Scan).unwrap();
    let restored = finish(&host);
    assert_eq!(restored.scanned, 2);
    assert!(restored.rows.unwrap().iter().all(|r| !r.offline));
    assert!(load(&host.store).unwrap().projects[&pid].works.is_empty());
}

#[test]
#[cfg(windows)]
fn workbench_review_waits_for_export_and_keeps_sample_history() {
    use std::io::Write;
    let s = tempdir().unwrap();
    let host = fixture(s.path());
    let root = s.path().join("成片");
    fs::create_dir(&root).unwrap();
    project(&host, &root, "活动");
    let path = root.join("活动送审.mp4");
    let mut writer = fs::File::create(&path).unwrap();
    writer.write_all(b"partial").unwrap();
    process(&host, Action::Scan).unwrap();
    let pending = finish(&host);
    assert_eq!(pending.rows.unwrap()[0].role, "pending");
    assert_eq!(pending.pending, 1);
    writer.write_all(b"end").unwrap();
    drop(writer);
    process(&host, Action::Scan).unwrap();
    assert_eq!(finish(&host).rows.unwrap()[0].role, "draft");
    fs::write(&path, b"new revision of the sample").unwrap();
    process(&host, Action::Scan).unwrap();
    let rows = finish(&host).rows.unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows.iter().filter(|r| r.offline).count(), 1);
    assert!(rows.iter().all(|r| !r.recommended && r.role == "draft"));
    assert_eq!(
        MonthReport::new(&load(&host.store).unwrap(), "2026-11")
            .totals
            .works,
        0
    );
}

#[test]
fn workbench_review_recognition_alone_produces_only_preview_for_uncertain_project() {
    let s = tempdir().unwrap();
    let host = fixture(s.path());
    let root = s.path().join("未收录");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("成片.mp4"), b"example").unwrap();
    let point = scan::Checkpoint::new(vec![root], vec![]);
    let (_, result) = scan_loop(
        &host.workbench,
        &host.store,
        point,
        &AtomicU8::new(RUN),
        Local::now().timestamp(),
    );
    result.unwrap();
    host.workbench.review.request();
    let reply = finish(&host);
    let r = &reply.rows.unwrap()[0];
    assert_eq!(r.candidate.as_deref(), Some("未收录"));
    assert!(!r.recommended);
    assert!(load(&host.store).unwrap().projects.is_empty());
}

#[test]
fn workbench_remove_project_clears_only_its_records_and_allows_explicit_relink() {
    let temp = tempdir().unwrap();
    let root = temp.path().join("开幕短片");
    let other = temp.path().join("其他项目");
    let folder = root.join("成片");
    fs::create_dir_all(&folder).unwrap();
    fs::create_dir(&other).unwrap();
    let source = root.join("开幕短片.prproj");
    let video = folder.join("开幕短片.mp4");
    let archive = temp.path().join("归档.mp4");
    fs::write(&source, b"project").unwrap();
    fs::write(&video, b"delivery").unwrap();
    fs::copy(&video, &archive).unwrap();
    let host = fixture(temp.path());
    let pid = project(&host, &root, "开幕短片");
    let keep = project(&host, &other, "其他项目");
    process(&host, Action::Scan).unwrap();
    let row = finish(&host).rows.unwrap().pop().unwrap();
    let result = confirm::submit(&host, vec![decision(&row, "new", "2026-12-12")]).unwrap();
    assert!(result[0].error.is_none());
    let date = parse_date("2027-01-02").unwrap();
    host.workbench
        .edit(&host.store, |d| {
            d.review
                .rules
                .insert("shared".into(), BTreeSet::from([pid.clone(), keep.clone()]));
            d.review
                .copies
                .insert(row.video.id.clone(), BTreeSet::from([archive.clone()]));
            d.exports.push(Export {
                id: id(),
                month: "2026-12".into(),
                kind: "samples".into(),
                at: 1,
                path: archive.clone(),
            });
            d.changes.insert(
                "change".into(),
                Change {
                    id: "change".into(),
                    project_id: pid.clone(),
                    date,
                },
            );
            d.reworks.push(Rework {
                id: id(),
                project_id: pid.clone(),
                date,
                notes: String::new(),
                work_id: None,
                video_id: None,
            });
            assert_eq!(MonthReport::new(d, "2026-12").totals.works, 1);
            assert_eq!(MonthReport::new(d, "2027-01").totals.reworks, 1);
            assert!(!d.review.choices.is_empty());
            Ok(())
        })
        .unwrap();
    host.workbench
        .edit(&host.store, |d| {
            edit::apply_edit(d, edit::Edit::RemoveProject { id: pid.clone() })
        })
        .unwrap();
    assert!(finish(&host).rows.unwrap().is_empty());
    drop(host);

    let host = fixture(temp.path());
    let rescan = || {
        scan_loop(
            &host.workbench,
            &host.store,
            scan::Checkpoint::new(vec![root.clone()], vec![]),
            &AtomicU8::new(RUN),
            0,
        )
        .1
        .unwrap()
    };
    rescan();
    let d = load(&host.store).unwrap();
    assert_eq!(d.projects.len(), 1);
    assert!(d.projects.contains_key(&keep));
    assert!(d.candidates.is_empty() && d.changes.is_empty() && d.reworks.is_empty());
    assert_eq!(MonthReport::new(&d, "2026-12").totals.works, 0);
    assert_eq!(MonthReport::new(&d, "2027-01").totals.reworks, 0);
    assert!(d.ignored.contains(&path_key(&root)));
    assert_eq!(d.review.rules["shared"], BTreeSet::from([keep]));
    assert!(d.review.rules.values().all(|ids| !ids.contains(&pid)));
    assert!(d.review.choices.is_empty() && d.review.copies.is_empty());
    assert_eq!(d.exports[0].path, archive);
    assert_eq!(fs::read(&source).unwrap(), b"project");
    assert_eq!(fs::read(&video).unwrap(), b"delivery");
    assert_eq!(fs::read(&archive).unwrap(), b"delivery");

    let new_id = host
        .workbench
        .edit(&host.store, |d| {
            edit::apply_edit(
                d,
                edit::Edit::SaveProject {
                    id: None,
                    name: "重新收录".into(),
                    category_id: "trial".into(),
                    created: None,
                    month: Some("2026-11".into()),
                    path: Some(root.clone()),
                    details: Details::default(),
                },
            )
        })
        .unwrap()
        .unwrap();
    rescan();
    let d = load(&host.store).unwrap();
    assert!(!d.ignored.contains(&path_key(&root)));
    assert_eq!(d.projects.len(), 2);
    assert!(!d.projects[&new_id].origins[0].fingerprint.is_empty());
    assert!(d.projects[&new_id].works.is_empty());
}
