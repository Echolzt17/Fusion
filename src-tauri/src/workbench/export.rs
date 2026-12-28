use super::{disk, model::*, Result};
use chrono::{Datelike, NaiveDate};
use rust_xlsxwriter::{
    Chart, ChartType, Color, ExcelDateTime, Format, Workbook, Worksheet, XlsxError,
};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
};
use tempfile::Builder;

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum Kind {
    Workbook,
    Samples,
    Full,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Self::Workbook => "workbook",
            Self::Samples => "samples",
            Self::Full => "full",
        }
    }
}

fn header() -> Format {
    Format::new()
        .set_bold()
        .set_background_color(Color::RGB(0x54448a))
        .set_font_color(Color::White)
}

fn sheets_header(
    sheet: &mut Worksheet,
    columns: &[(&str, u16)],
    rows: usize,
) -> std::result::Result<(), XlsxError> {
    for (index, (name, width)) in columns.iter().enumerate() {
        sheet.write_string_with_format(0, index as u16, *name, &header())?;
        sheet.set_column_width(index as u16, *width)?;
    }
    sheet.set_freeze_panes(1, 0)?;
    if rows > 0 {
        sheet.autofilter(0, 0, rows as u32, columns.len() as u16 - 1)?;
    }
    sheet.set_row_height(0, 23)?;
    Ok(())
}

fn write_date(
    sheet: &mut Worksheet,
    row: u32,
    column: u16,
    value: Option<NaiveDate>,
) -> std::result::Result<(), XlsxError> {
    if let Some(value) = value {
        let excel =
            ExcelDateTime::from_ymd(value.year() as u16, value.month() as u8, value.day() as u8)?;
        sheet.write_datetime_with_format(
            row,
            column,
            &excel,
            &Format::new().set_num_format("yyyy-mm-dd"),
        )?;
    }
    Ok(())
}

fn write_duration(
    sheet: &mut Worksheet,
    row: u32,
    column: u16,
    value: Option<u64>,
) -> std::result::Result<(), XlsxError> {
    if let Some(seconds) = value {
        sheet.write_number_with_format(
            row,
            column,
            seconds as f64 / 86_400.,
            &Format::new().set_num_format("[h]:mm:ss"),
        )?;
    }
    Ok(())
}

fn letters(credits: &[Credit]) -> String {
    credits
        .iter()
        .map(|c| format!("{} · {}", c.role, c.person))
        .collect::<Vec<_>>()
        .join("，")
}

fn write_totals(
    sheet: &mut Worksheet,
    row: u32,
    label: &str,
    totals: &Totals,
) -> std::result::Result<(), XlsxError> {
    sheet.write_string(row, 0, label)?;
    sheet.write_number(row, 1, totals.projects as f64)?;
    sheet.write_number(row, 2, totals.works as f64)?;
    write_duration(sheet, row, 3, totals.duration_seconds)?;
    sheet.write_number(row, 4, totals.reworks as f64)?;
    Ok(())
}

fn build_workbook(
    data: &Catalog,
    report: &MonthReport<'_>,
    period: &str,
    path: &Path,
) -> std::result::Result<(), XlsxError> {
    let mut book = Workbook::new();
    let summary = book.add_worksheet().set_name("月度工作汇总")?;
    summary.merge_range(
        0,
        0,
        0,
        4,
        &format!("{period} 工作汇总"),
        &header().set_font_size(16),
    )?;
    summary.set_row_height(0, 34)?;
    for (index, (label, width)) in [
        ("工作类型", 28),
        ("项目数", 13),
        ("已记录作品", 16),
        ("已知成片时长", 20),
        ("返工次数", 14),
    ]
    .iter()
    .enumerate()
    {
        summary.write_string_with_format(2, index as u16, *label, &header())?;
        summary.set_column_width(index as u16, *width)?;
    }
    summary.set_freeze_panes(3, 0)?;
    write_totals(summary, 3, "本月合计", &report.totals)?;
    for (index, (category, total)) in data.categories.iter().zip(&report.by_type).enumerate() {
        write_totals(summary, index as u32 + 4, &category.name, &total.totals)?;
    }
    let last = 3 + data.categories.len() as u32;
    if report.totals.unknown_durations > 0 {
        summary.write_string(
            last + 2,
            0,
            format!("{} 条作品的时长尚未记录", report.totals.unknown_durations),
        )?;
    }
    let mut chart = Chart::new(ChartType::Bar);
    chart.title().set_name("按工作类型统计");
    chart
        .add_series()
        .set_name("项目数")
        .set_categories(("月度工作汇总", 4, 0, last, 0))
        .set_values(("月度工作汇总", 4, 1, last, 1));
    chart
        .add_series()
        .set_name("已记录作品")
        .set_categories(("月度工作汇总", 4, 0, last, 0))
        .set_values(("月度工作汇总", 4, 2, last, 2));
    summary.insert_chart(last + 4, 0, &chart)?;

    let projects = book.add_worksheet().set_name("项目清单")?;
    sheets_header(
        projects,
        &[
            ("序号", 8),
            ("项目名称", 35),
            ("工作类型", 17),
            ("创建日期", 15),
            ("作品数", 12),
            ("已知成片时长", 19),
            ("发布平台", 17),
            ("账号", 22),
            ("账号名称", 22),
            ("发布时间", 15),
            ("人员分工", 32),
            ("备注", 36),
        ],
        report.project_rows.len(),
    )?;
    let mut project_work = BTreeMap::<&str, Totals>::new();
    for (project, work) in &report.work_rows {
        project_work.entry(&project.id).or_default().add_work(work);
    }
    for (index, project) in report.project_rows.iter().enumerate() {
        let row = index as u32 + 1;
        projects.write_number(row, 0, row)?;
        projects.write_string(row, 1, &project.name)?;
        projects.write_string(row, 2, category_name(data, &project.category_id))?;
        write_date(projects, row, 3, project.created)?;
        if let Some(total) = project_work.get(project.id.as_str()) {
            projects.write_number(row, 4, total.works as f64)?;
            write_duration(projects, row, 5, total.duration_seconds)?;
        }
        write_publication(
            projects,
            row,
            6,
            &project.details.publication,
            &Publication::default(),
        )?;
        projects.write_string(row, 10, letters(&project.details.credits))?;
        projects.write_string(row, 11, &project.details.notes)?;
    }

    let works = book.add_worksheet().set_name("作品明细")?;
    sheets_header(
        works,
        &[
            ("所属项目", 34),
            ("作品名称", 34),
            ("工作类型", 17),
            ("时长", 14),
            ("发布平台", 17),
            ("账号", 22),
            ("账号名称", 22),
            ("发布时间", 15),
            ("人员分工", 32),
            ("备注", 36),
        ],
        report.work_rows.len(),
    )?;
    for (index, (project, work)) in report.work_rows.iter().enumerate() {
        let row = index as u32 + 1;
        works.write_string(row, 0, &project.name)?;
        works.write_string(row, 1, &work.name)?;
        works.write_string(row, 2, category_name(data, &project.category_id))?;
        write_duration(works, row, 3, work.duration().map(u64::from))?;
        write_publication(
            works,
            row,
            4,
            &work.details.publication,
            &project.details.publication,
        )?;
        let credits = if work.details.credits.is_empty() {
            &project.details.credits
        } else {
            &work.details.credits
        };
        works.write_string(row, 8, letters(credits))?;
        works.write_string(row, 9, &work.details.notes)?;
    }

    let reworks = book.add_worksheet().set_name("返工记录")?;
    sheets_header(
        reworks,
        &[
            ("原项目", 35),
            ("工作类型", 17),
            ("项目归属月份", 16),
            ("返工日期", 15),
            ("本次改动", 45),
            ("关联作品", 32),
            ("关联样片", 34),
        ],
        report.rework_rows.len(),
    )?;
    for (index, (project, rework)) in report.rework_rows.iter().enumerate() {
        let row = index as u32 + 1;
        reworks.write_string(row, 0, &project.name)?;
        reworks.write_string(row, 1, category_name(data, &project.category_id))?;
        if let Some(month) = &project.month {
            reworks.write_string(row, 2, month)?;
        }
        write_date(reworks, row, 3, Some(rework.date))?;
        reworks.write_string(row, 4, &rework.notes)?;
        if let Some(work) = project
            .works
            .iter()
            .find(|w| Some(&w.id) == rework.work_id.as_ref())
        {
            reworks.write_string(row, 5, &work.name)?;
            if let Some(video) = work
                .videos
                .iter()
                .find(|v| Some(&v.id) == rework.video_id.as_ref())
            {
                reworks.write_string(row, 6, &video.name)?;
            }
        }
    }
    book.save(path)
}

fn write_publication(
    sheet: &mut Worksheet,
    row: u32,
    column: u16,
    own: &Publication,
    fallback: &Publication,
) -> std::result::Result<(), XlsxError> {
    for (index, (value, inherited)) in [
        (&own.platform, &fallback.platform),
        (&own.account, &fallback.account),
        (&own.account_name, &fallback.account_name),
    ]
    .into_iter()
    .enumerate()
    {
        let value = if value.is_empty() { inherited } else { value };
        sheet.write_string(row, column + index as u16, value)?;
    }
    let date = if own.date.is_empty() {
        &fallback.date
    } else {
        &own.date
    };
    write_date(sheet, row, column + 3, parse_date(date).ok())
}

fn category_name<'a>(data: &'a Catalog, id: &str) -> &'a str {
    data.category(id)
        .map(|category| category.name.as_str())
        .unwrap_or("其他")
}

fn safe_name(value: &str) -> String {
    let value: String = value
        .chars()
        .map(|c| {
            if c.is_control() || r#"<>:"/\|?*"#.contains(c) {
                '_'
            } else {
                c
            }
        })
        .take(100)
        .collect();
    let value = value.trim().trim_end_matches([' ', '.']);
    let head = value.split('.').next().unwrap_or("").to_ascii_uppercase();
    if value.is_empty() {
        "未命名".into()
    } else if matches!(head.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (head.starts_with("COM") || head.starts_with("LPT")) && head.chars().count() == 4
    {
        format!("_{value}")
    } else {
        value.into()
    }
}

fn unique(names: &mut BTreeSet<String>, value: &str, extension: &str) -> String {
    let value = safe_name(value);
    for version in 1u64.. {
        let name = if version == 1 {
            format!("{value}{extension}")
        } else {
            format!("{value} ({version}){extension}")
        };
        if names.insert(name.to_lowercase()) {
            return name;
        }
    }
    unreachable!()
}

struct CopyItem {
    video: Video,
    relative: PathBuf,
}

fn selected_videos<'a>(data: &'a Catalog, report: &MonthReport<'a>) -> Vec<CopyItem> {
    let mut copy_items = Vec::new();
    let categories: BTreeMap<_, _> = data
        .categories
        .iter()
        .enumerate()
        .map(|(idx, c)| {
            (
                c.id.as_str(),
                format!("{:02} {}", idx + 1, safe_name(&c.name)),
            )
        })
        .collect();
    let mut project_paths = BTreeMap::new();
    let mut project_names = BTreeMap::<&str, BTreeSet<String>>::new();
    let mut file_names = BTreeMap::<&str, BTreeSet<String>>::new();
    let mut seen = BTreeSet::new();
    let planned = report
        .work_rows
        .iter()
        .filter_map(|(p, w)| Some((*p, w.video()?)));
    let reworks = report.rework_rows.iter().filter_map(|(p, r)| {
        let work = p
            .works
            .iter()
            .find(|work| Some(&work.id) == r.work_id.as_ref())?;
        let video = work
            .videos
            .iter()
            .find(|v| Some(&v.id) == r.video_id.as_ref())?;
        Some((*p, video))
    });
    for (project, video) in planned.chain(reworks) {
        if !seen.insert((&project.id, &video.hash)) {
            continue;
        }
        let category = categories
            .get(project.category_id.as_str())
            .map(String::as_str)
            .unwrap_or("其他");
        let project_path = project_paths.entry(project.id.as_str()).or_insert_with(|| {
            let name = unique(
                project_names.entry(category).or_default(),
                &project.name,
                "",
            );
            PathBuf::from("项目样片").join(category).join(name)
        });
        let file = Path::new(&video.name);
        let base = file
            .file_stem()
            .and_then(|part| part.to_str())
            .unwrap_or("样片");
        let extension = file
            .extension()
            .and_then(|ext| ext.to_str())
            .filter(|ext| ext.chars().all(|c| c.is_ascii_alphanumeric()))
            .map(|v| format!(".{v}"))
            .unwrap_or_default();
        let name = unique(file_names.entry(&project.id).or_default(), base, &extension);
        copy_items.push(CopyItem {
            video: video.clone(),
            relative: project_path.join(name),
        });
    }
    copy_items
}

fn copy_video(
    item: &CopyItem,
    stage: &Path,
    mut progress: impl FnMut(u64) -> Result<()>,
) -> Result<()> {
    disk::video_metadata(&item.video)?;
    let target = stage.join(&item.relative);
    fs::create_dir_all(target.parent().ok_or("样片目标路径无效")?)
        .map_err(|_| "无法创建样片文件夹")?;
    let mut source =
        File::open(&item.video.path).map_err(|_| format!("无法读取「{}」", item.video.name))?;
    let mut destination = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&target)
        .map_err(|_| "无法创建样片副本，请检查保存位置或磁盘空间")?;
    let mut buffer = vec![0u8; 1024 * 1024];
    let mut hash = Sha256::new();
    let mut length = 0;
    loop {
        progress(0)?;
        let read = source
            .read(&mut buffer)
            .map_err(|_| format!("读取「{}」时失败", item.video.name))?;
        if read == 0 {
            break;
        }
        destination
            .write_all(&buffer[..read])
            .map_err(|_| "写入样片失败，请检查磁盘空间")?;
        hash.update(&buffer[..read]);
        length += read as u64;
        progress(read as u64)?;
    }
    destination
        .flush()
        .map_err(|_| "写入样片失败，请检查磁盘空间")?;
    if length != item.video.size || format!("{:x}", hash.finalize()) != item.video.hash {
        return Err(format!(
            "「{}」在归档前或归档中发生变化，请重新关联文件",
            item.video.name
        ));
    }
    Ok(())
}

pub fn run(
    data: &Catalog,
    kind: Kind,
    period: &str,
    destination: &Path,
    mut progress: impl FnMut(&str, u64, u64) -> Result<()>,
) -> Result<PathBuf> {
    let date = parse_month(period)?;
    let month_label = format!("{}年{:02}月", date.year(), date.month());
    disk::checked_path(destination, true)?;
    let report = MonthReport::new(data, period);
    let report_name = format!("{month_label}工作内容.xlsx");
    let archive_name = format!(
        "{month_label}{}",
        if kind == Kind::Samples {
            "样片整理"
        } else {
            "工作汇总"
        }
    );
    if kind == Kind::Workbook {
        let stage = Builder::new()
            .prefix(".fusion-workbench-")
            .tempfile_in(destination)
            .map_err(|_| "无法在保存位置创建报表")?;
        progress("正在生成 Excel", 0, 0)?;
        build_workbook(data, &report, period, stage.path())
            .map_err(|_| "无法保存 Excel，请检查磁盘空间")?;
        progress("正在保存月报", 0, 0)?;
        let stem = report_name.trim_end_matches(".xlsx");
        let mut stage = stage;
        for i in 1..=10_000 {
            let output = numbered(destination, stem, ".xlsx", i);
            match stage.persist_noclobber(&output) {
                Ok(_) => return Ok(output),
                Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => {
                    stage = error.file
                }
                Err(_) => return Err("无法保存月报，请检查保存位置".into()),
            }
        }
        return Err("已有过多同名月报，请选择其他位置".into());
    }
    let mut items = selected_videos(data, &report);
    let total: u64 = items.iter().map(|item| item.video.size).sum();
    let mut missing = Vec::new();
    for item in &mut items {
        let video = &item.video;
        progress("正在核验交付版本", 0, total)?;
        if let Some(paths) = data.review.copies.get(&video.id) {
            // Only use a replacement whose bytes match the confirmed delivery.
            if let Some(found) = std::iter::once(&video.path).chain(paths)
                .filter(|p| disk::checked_path(p, false).is_ok_and(|m| m.len() == video.size))
                .find_map(|p| disk::read_video(p.clone()).ok().filter(|v| v.hash == video.hash))
            {
                item.video = found;
                continue;
            }
        } else if disk::video_metadata(video).is_ok() {
            continue;
        } else if let Ok(found) = disk::read_video(video.path.clone()) {
            if found.hash == video.hash {
                item.video = found;
                continue;
            }
        }
        missing.push(video.name.clone());
    }
    if !missing.is_empty() {
        return Err(format!("找不到原交付版本，文件已变化或丢失 · {}", missing.join("、")));
    }
    let stage = Builder::new()
        .prefix(".fusion-workbench-")
        .tempdir_in(destination)
        .map_err(|_| "无法在保存位置创建临时文件夹")?;
    let mut done = 0;
    if kind == Kind::Full {
        progress("正在生成 Excel", done, total)?;
        build_workbook(data, &report, period, &stage.path().join(report_name))
            .map_err(|_| "无法保存 Excel，请检查磁盘空间")?;
    }
    for item in items {
        copy_video(&item, stage.path(), |bytes| {
            done += bytes;
            progress("正在复制样片", done, total)
        })?;
    }
    progress("正在保存整理后的文件夹", done, total)?;
    for i in 1..=10_000 {
        let output = numbered(destination, &archive_name, "", i);
        // Windows directory renames fail when a destination already exists.
        // The preceding check also handles the common repeated-export case.
        if fs::symlink_metadata(&output).is_ok() {
            continue;
        }
        match fs::rename(stage.path(), &output) {
            Ok(()) => return Ok(output),
            Err(_) if fs::symlink_metadata(&output).is_ok() => continue,
            Err(_) => return Err("无法保存整理后的文件夹，请检查保存位置".into()),
        }
    }
    Err("已有过多同名文件夹，请选择其他位置".into())
}

fn numbered(destination: &Path, name: &str, extension: &str, index: u32) -> PathBuf {
    destination.join(if index == 1 {
        format!("{name}{extension}")
    } else {
        format!("{name} ({index}){extension}")
    })
}
