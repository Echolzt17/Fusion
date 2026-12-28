use super::*;
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};
use tempfile::tempdir;

fn run_fixture_scan(bench: &Workbench, store: &Store, root: &Path, exclusions: Vec<PathBuf>) {
    let flag = AtomicU8::new(RUN);
    let (point, result) = scan_loop(
        bench,
        store,
        scan::Checkpoint::new(vec![root.into()], exclusions),
        &flag,
        0,
    );
    result.unwrap();
    assert!(point.frontier.is_empty());
}

#[test]
fn workbench_reads_and_restores_saved_checkpoint_without_scanning() {
    let folder = tempdir().unwrap();
    let store = Store::open(&folder.path().join("workbench.sqlite")).unwrap();
    let bench = Workbench::default();
    let work = folder.path().join("新的项目");
    fs::create_dir(&work).unwrap();
    fs::write(work.join("新的项目.prproj"), b"only read the metadata").unwrap();
    bench
        .edit(&store, |data| {
            data.roots = vec![folder.path().to_owned()];
            data.checkpoint = Some(scan::Checkpoint::new(data.roots.clone(), Vec::new()));
            Ok(())
        })
        .unwrap();
    let restarted = Workbench::default();
    for _ in 0..10 {
        let snapshot = restarted
            .read(&store, |data| {
                snapshot(data, &month(Local::now().date_naive()))
            })
            .unwrap();
        assert!(snapshot.projects.is_empty());
        assert!(snapshot.last_scan.is_none());
    }
    let checkpoint = restarted
        .read(&store, |data| Ok(data.checkpoint.clone().unwrap()))
        .unwrap();
    let paused = AtomicU8::new(PAUSE);
    let (pending, result) = scan_loop(&restarted, &store, checkpoint, &paused, 0);
    result.unwrap();
    assert_eq!(pending.checked, 0);
    let run = AtomicU8::new(RUN);
    scan_loop(&restarted, &store, pending, &run, 0).1.unwrap();
    restarted
        .read(&store, |data| {
            assert_eq!(data.projects.len(), 1);
            assert!(data.checkpoint.is_none());
            assert!(data.last_scan.is_some());
            Ok(())
        })
        .unwrap();
}

#[test]
fn workbench_scoped_scanning_classifies_and_preserves_manual_changes() {
    let sandbox = tempdir().unwrap();
    let outside = sandbox.path().join("范围外");
    let scope = sandbox.path().join("范围");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("不应识别.prproj"), b"fixture").unwrap();
    let category = scope.join("客户项目");
    let project = category.join("开幕短片");
    let assets = project.join("素材");
    let autosave = project.join("自动保存");
    let export = project.join("导出");
    for location in [&assets, &autosave, &export] {
        fs::create_dir_all(location).unwrap();
    }
    fs::write(project.join("开幕短片.prproj"), b"metadata only").unwrap();
    fs::write(assets.join("档案.aep"), b"asset project").unwrap();
    fs::write(autosave.join("副本.prproj"), b"autosave").unwrap();
    fs::write(export.join("开幕.mp4"), b"unselected output").unwrap();
    let ambiguous = category.join("未归属");
    fs::create_dir(&ambiguous).unwrap();
    fs::write(ambiguous.join("散片.mp4"), b"media without project").unwrap();
    let code = scope.join("代码");
    fs::create_dir(&code).unwrap();
    fs::write(code.join("example.ts"), b"export const fixture = 1").unwrap();
    let mixed = scope.join("资料合集");
    fs::create_dir(&mixed).unwrap();
    fs::write(mixed.join("片一.aep"), b"a").unwrap();
    fs::write(mixed.join("片二.prproj"), b"b").unwrap();
    let prior_archive = scope.join("2026年12月工作汇总 (2)").join("样片");
    fs::create_dir_all(&prior_archive).unwrap();
    fs::write(prior_archive.join("测试.mp4"), b"exported clips").unwrap();

    let store = Store::open(&sandbox.path().join("scan.sqlite")).unwrap();
    let bench = Workbench::default();
    run_fixture_scan(&bench, &store, &scope, Vec::new());
    let project_id = bench
        .edit(&store, |data| {
            assert_eq!(data.projects.len(), 1);
            assert_eq!(data.candidates.len(), 2);
            let project = data.projects.values_mut().next().unwrap();
            assert_eq!(project.name, "开幕短片");
            assert_eq!(project.category_id, "client");
            assert!(project.works.is_empty());
            project.category_id = "trial".into();
            project.name = "已改名的项目".into();
            project.month = Some("2026-10".into());
            Ok(project.id.clone())
        })
        .unwrap();
    let renamed = category.join("文件夹改名");
    fs::rename(&project, &renamed).unwrap();
    run_fixture_scan(&bench, &store, &scope, Vec::new());
    bench
        .read(&store, |data| {
            let item = &data.projects[&project_id];
            assert_eq!(data.projects.len(), 1);
            assert_eq!(item.name, "已改名的项目");
            assert_eq!(item.category_id, "trial");
            assert_eq!(item.month.as_deref(), Some("2026-10"));
            assert_eq!(item.origins[0].path, renamed);
            assert!(item.works.is_empty());
            Ok(())
        })
        .unwrap();
    fs::write(renamed.join("开幕短片.prproj"), b"a changed project").unwrap();
    run_fixture_scan(&bench, &store, &scope, Vec::new());
    let scanned = load(&store).unwrap();
    if month(Local::now().date_naive()) > "2026-10".to_owned() {
        let change = scanned.changes.values().next().unwrap();
        assert_eq!(change.project_id, project_id);
        assert_eq!(scanned.changes.len(), 1);
        let change_id = change.id.clone();
        bench
            .edit(&store, |data| {
                edit::apply_edit(
                    data,
                    edit::Edit::SaveRework {
                        project_id: project_id.clone(),
                        change_id: Some(change_id),
                        rework_id: None,
                        date: change.date.to_string(),
                        notes: "第一次修改".into(),
                        work_id: None,
                        video_id: None,
                    },
                )
            })
            .unwrap();
        run_fixture_scan(&bench, &store, &scope, Vec::new());
        assert!(load(&store).unwrap().changes.is_empty());
        fs::write(
            renamed.join("开幕短片.prproj"),
            b"a second change after recording rework",
        )
        .unwrap();
        run_fixture_scan(&bench, &store, &scope, Vec::new());
        let refreshed = load(&store).unwrap();
        assert_eq!(refreshed.changes.len(), 1);
        assert_eq!(refreshed.reworks.len(), 1);
    }
}

#[cfg(windows)]
#[test]
fn workbench_paths_reject_a_junction_pointing_outside_scope() {
    let sandbox = tempdir().unwrap();
    let scope = sandbox.path().join("inside");
    let outside = sandbox.path().join("outside");
    fs::create_dir(&scope).unwrap();
    fs::create_dir(&outside).unwrap();
    let video = outside.join("样片.mp4");
    fs::write(&video, b"fixture").unwrap();
    let link = scope.join("linked");
    make_fixture_junction(sandbox.path());
    assert!(disk::checked_path(&link, true).is_err());
    assert!(disk::checked_path(&link.join("样片.mp4"), false).is_err());
    let (children, found, _) = scan::visit(&scope, &[], &|| true);
    assert!(children.is_empty());
    assert!(found.is_empty());
}

fn fixture_video(path: &Path, content: &[u8]) -> Video {
    use sha2::{Digest, Sha256};
    fs::write(path, content).unwrap();
    Video {
        id: id(),
        path: path.to_owned(),
        name: path.file_name().unwrap().to_string_lossy().into_owned(),
        size: content.len() as u64,
        modified: disk::stamp(fs::metadata(path).unwrap().modified().unwrap()),
        hash: format!("{:x}", Sha256::digest(content)),
        duration_seconds: Some(5),
        width: None,
        height: None,
    }
}

#[test]
fn workbench_samples_count_actual_works_and_versions() {
    let folder = tempdir().unwrap();
    let mut p = Project::new(
        "试片（共三条）".into(),
        "trial".into(),
        None,
        Some("2026-12".into()),
    );
    assert!(p.works.is_empty());
    let first = fixture_video(&folder.path().join("试片01.mp4"), b"one");
    let own = first.clone();
    assert_eq!(edit::add_videos(&mut p, None, vec![first]).unwrap(), 1);
    assert_eq!(p.works.len(), 1);
    let second = fixture_video(&folder.path().join("试片02.mp4"), b"two");
    let third = fixture_video(&folder.path().join("试片03.mp4"), b"three");
    assert_eq!(
        edit::add_videos(&mut p, None, vec![own, second, third]).unwrap(),
        2
    );
    assert_eq!(p.works.len(), 3);
    let version = fixture_video(&folder.path().join("试片01-v2.mp4"), b"revision of one");
    let work = p.works[0].id.clone();
    assert_eq!(
        edit::add_videos(&mut p, Some(&work), vec![version.clone()]).unwrap(),
        1
    );
    assert_eq!(p.works.len(), 3);
    assert_eq!(p.works[0].videos.len(), 2);
    assert_eq!(p.works[0].video().unwrap().id, version.id);
}

fn report_fixture() -> Catalog {
    let mut data = Catalog::default();
    for (index, values) in [
        vec![188],
        vec![133],
        vec![15],
        vec![19],
        vec![88],
        vec![179],
        vec![128],
        vec![10],
        vec![27],
        vec![31],
        vec![34, 33, 19],
        vec![45],
        vec![12],
    ]
    .into_iter()
    .enumerate()
    {
        let cat = data.categories[index % data.categories.len()].id.clone();
        let mut p = Project::new(
            format!("合成项目 {index:02}"),
            cat,
            Some(parse_date("2026-12-03").unwrap()),
            Some("2026-12".into()),
        );
        p.details.publication.account = "0012345678901234567".into();
        p.details.publication.date = "2027-01-01".into();
        for (line, seconds) in values.into_iter().enumerate() {
            let mut w = Work::new(format!("作品 {line:02}"));
            w.duration_override_seconds = Some(seconds);
            p.works.push(w);
        }
        data.projects.insert(p.id.clone(), p);
    }
    data
}

#[test]
fn workbench_monthly_report_preserves_sample_statistics_and_excel_fields() {
    let folder = tempdir().unwrap();
    let data = report_fixture();
    let report = MonthReport::new(&data, "2026-12");
    assert_eq!(
        (
            report.totals.projects,
            report.totals.works,
            report.totals.duration_seconds
        ),
        (13, 15, Some(961))
    );
    assert_eq!(MonthReport::new(&data, "2027-01").totals.projects, 0);
    let file = export::run(
        &data,
        export::Kind::Workbook,
        "2026-12",
        folder.path(),
        |_, _, _| Ok(()),
    )
    .unwrap();
    let mut zip = zip::ZipArchive::new(fs::File::open(file).unwrap()).unwrap();
    let mut book = String::new();
    zip.by_name("xl/workbook.xml")
        .unwrap()
        .read_to_string(&mut book)
        .unwrap();
    for name in ["月度工作汇总", "项目清单", "作品明细", "返工记录"] {
        assert!(book.contains(name));
    }
    let mut sheet = String::new();
    zip.by_name("xl/worksheets/sheet3.xml")
        .unwrap()
        .read_to_string(&mut sheet)
        .unwrap();
    assert!(sheet.contains("ref=\"A1:J16\""));
    assert!(sheet.contains("state=\"frozen\""));
    let mut strings = String::new();
    zip.by_name("xl/sharedStrings.xml")
        .unwrap()
        .read_to_string(&mut strings)
        .unwrap();
    assert!(strings.contains("0012345678901234567"));
    assert!(!strings.contains(folder.path().to_string_lossy().as_ref()));
}

#[test]
fn workbench_archive_respects_category_and_copies_only_final_versions() {
    let folder = tempdir().unwrap();
    let origin = folder.path().join("source");
    let destination = folder.path().join("destination");
    fs::create_dir(&origin).unwrap();
    fs::create_dir(&destination).unwrap();
    let mut data = Catalog::default();
    let mut project = Project::new(
        "原项目/含非法字符".into(),
        "trial".into(),
        None,
        Some("2026-12".into()),
    );
    let old = fixture_video(&origin.join("样片旧版.mp4"), b"old");
    let new = fixture_video(&origin.join("样片.mp4"), b"final");
    edit::add_videos(&mut project, None, vec![old.clone()]).unwrap();
    let work_id = project.works[0].id.clone();
    edit::add_videos(&mut project, Some(&work_id), vec![new.clone()]).unwrap();
    let no_sample = Project::new(
        "待添加样片".into(),
        "client".into(),
        None,
        Some("2026-12".into()),
    );
    data.projects.insert(project.id.clone(), project);
    data.projects.insert(no_sample.id.clone(), no_sample);
    let progress = |_: &str, _: u64, _: u64| Ok(());
    let first = export::run(&data, export::Kind::Full, "2026-12", &destination, progress).unwrap();
    let video = first.join("项目样片/03 试片/原项目_含非法字符/样片.mp4");
    assert_eq!(fs::read(video).unwrap(), b"final");
    assert!(first.join("2026年12月工作内容.xlsx").is_file());
    assert!(!first.join("项目样片/02 客户项目").exists());
    assert_eq!(fs::read(old.path).unwrap(), b"old");
    assert_eq!(fs::read(new.path).unwrap(), b"final");
    let second = export::run(&data, export::Kind::Full, "2026-12", &destination, progress).unwrap();
    assert!(second.ends_with("2026年12月工作汇总 (2)"));

    let cancelled = export::run(
        &data,
        export::Kind::Full,
        "2026-12",
        &destination,
        |description, _, _| {
            if description == "正在复制样片" {
                Err("已取消".into())
            } else {
                Ok(())
            }
        },
    );
    assert!(cancelled.is_err());
    assert_eq!(fs::read_dir(&destination).unwrap().count(), 2);
}

#[test]
fn workbench_unknown_version_is_preserved() {
    let folder = tempdir().unwrap();
    let store = Store::open(&folder.path().join("version.sqlite")).unwrap();
    let mut data = Catalog::default();
    data.version = 3;
    let payload = serde_json::to_string(&data).unwrap();
    store.set(KEY, &payload).unwrap();
    let bench = Workbench::default();
    assert!(bench
        .edit(&store, |data| {
            data.roots = vec![PathBuf::from("fixture")];
            Ok(())
        })
        .is_err());
    assert_eq!(store.get(KEY).unwrap().as_deref(), Some(payload.as_str()));
}

#[test]
fn workbench_combining_versions_preserves_the_selected_delivery_file_and_rework_link() {
    let dir = tempdir().unwrap();
    let mut catalog = Catalog::default();
    let mut project = Project::new("试片".into(), "trial".into(), None, Some("2026-12".into()));
    let old = fixture_video(&dir.path().join("试片.mp4"), b"prior");
    let new = fixture_video(&dir.path().join("试片-v2.mp4"), b"revision");
    edit::add_videos(&mut project, None, vec![old.clone(), new.clone()]).unwrap();
    let from_id = project.works[1].id.clone();
    let to_id = project.works[0].id.clone();
    let project_id = project.id.clone();
    catalog.reworks.push(Rework {
        id: id(),
        project_id: project_id.clone(),
        date: parse_date("2027-01-03").unwrap(),
        notes: "调色".into(),
        work_id: Some(from_id.clone()),
        video_id: Some(new.id.clone()),
    });
    catalog.projects.insert(project_id.clone(), project);
    edit::apply_edit(
        &mut catalog,
        edit::Edit::CombineWorks {
            project_id: project_id.clone(),
            from_id,
            to_id: to_id.clone(),
        },
    )
    .unwrap();
    let works = &catalog.projects[&project_id].works;
    assert_eq!(works.len(), 1);
    assert_eq!(works[0].videos.len(), 2);
    assert_eq!(works[0].video().unwrap().id, old.id);
    assert_eq!(catalog.reworks[0].work_id.as_deref(), Some(to_id.as_str()));
    assert_eq!(
        catalog.reworks[0].video_id.as_deref(),
        Some(new.id.as_str())
    );
    assert_eq!(MonthReport::new(&catalog, "2027-01").totals.works, 0);
    assert_eq!(MonthReport::new(&catalog, "2027-01").totals.reworks, 1);
}

#[cfg(windows)]
#[test]
#[ignore = "Requires an explicitly selected FFmpeg executable to synthesize a temporary sample"]
fn workbench_native_windows_reads_real_media_fixture() {
    let folder = tempdir().unwrap();
    let path = folder.path().join("合成样片.mp4");
    let producer =
        std::env::var_os("FUSION_WORKBENCH_TEST_FFMPEG").expect("set fixture producer path");
    let status = std::process::Command::new(producer)
        .args([
            "-nostdin",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=size=160x90:rate=25:duration=2",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-movflags",
            "+faststart",
        ])
        .arg(&path)
        .status()
        .unwrap();
    assert!(status.success());
    let video = disk::read_video(path.clone()).unwrap();
    assert_eq!(video.duration_seconds, Some(2));
    assert_eq!((video.width, video.height), (Some(160), Some(90)));
    assert!(disk::thumbnail(&path).is_some_and(|image| image.starts_with("data:image/bmp;base64,")));
}

#[cfg(windows)]
pub(super) fn make_fixture_junction(sandbox: &Path) {
    use std::os::windows::ffi::OsStrExt;
    use windows::{
        core::{PCWSTR, PWSTR},
        Win32::{
            Foundation::{CloseHandle, WAIT_OBJECT_0},
            System::Threading::{
                CreateProcessW, GetExitCodeProcess, WaitForSingleObject, CREATE_NO_WINDOW,
                PROCESS_INFORMATION, STARTUPINFOW,
            },
        },
    };
    let cmd = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32/cmd.exe");
    let exe: Vec<u16> = cmd.as_os_str().encode_wide().chain(Some(0)).collect();
    let cwd: Vec<u16> = sandbox.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut arguments: Vec<u16> = "cmd.exe /D /C mklink /J inside\\linked outside"
        .encode_utf16()
        .chain(Some(0))
        .collect();
    let startup = STARTUPINFOW {
        cb: std::mem::size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    let mut info = PROCESS_INFORMATION::default();
    unsafe {
        // Explicitly disable handle inheritance so that this fixture can
        // coexist with native process-isolation tests.
        CreateProcessW(
            PCWSTR(exe.as_ptr()),
            Some(PWSTR(arguments.as_mut_ptr())),
            None,
            None,
            false,
            CREATE_NO_WINDOW,
            None,
            PCWSTR(cwd.as_ptr()),
            &startup,
            &mut info,
        )
        .unwrap();
        let wait = WaitForSingleObject(info.hProcess, 10_000);
        let mut exit_code = 1;
        let status = GetExitCodeProcess(info.hProcess, &mut exit_code);
        CloseHandle(info.hThread).unwrap();
        CloseHandle(info.hProcess).unwrap();
        assert_eq!(wait, WAIT_OBJECT_0);
        status.unwrap();
        assert_eq!(exit_code, 0);
    }
}

#[test]
fn workbench_opening_a_relinked_project_skips_an_offline_origin() {
    let temporary = tempdir().unwrap();
    let current = temporary.path().join("目前的工程");
    let previous = temporary.path().join("旧位置");
    fs::create_dir(&current).unwrap();
    let origins = [previous, current.clone()].map(|path| Origin {
        key: id(),
        path,
        fingerprint: String::new(),
    });
    assert_eq!(accessible_project_directory(&origins).unwrap(), current);
}
