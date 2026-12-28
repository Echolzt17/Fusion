use super::{scan::Checkpoint, Result};
use chrono::{Datelike, NaiveDate};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
};
use uuid::Uuid;

pub const KEY: &str = "personal-workbench/v1";
pub const DEFAULT_CATEGORY: &str = "other";

pub fn id() -> String {
    Uuid::new_v4().to_string()
}

pub fn month(date: NaiveDate) -> String {
    date.format("%Y-%m").to_string()
}

pub fn parse_month(value: &str) -> Result<NaiveDate> {
    let date = NaiveDate::parse_from_str(&format!("{value}-01"), "%Y-%m-%d")
        .map_err(|_| "月份格式无效")?;
    if !(1900..=9999).contains(&date.year()) || month(date) != value {
        return Err("月份格式无效".into());
    }
    Ok(date)
}

pub fn parse_date(value: &str) -> Result<NaiveDate> {
    let date = NaiveDate::parse_from_str(value, "%Y-%m-%d").map_err(|_| "日期格式无效")?;
    parse_month(&month(date))?;
    Ok(date)
}

pub fn text(value: &str, limit: usize) -> String {
    value
        .trim()
        .chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .take(limit)
        .collect()
}

pub fn title(value: &str) -> Result<String> {
    let value = text(value, 160);
    if value.is_empty() {
        return Err("请填写名称".into());
    }
    Ok(value)
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Category {
    pub id: String,
    pub name: String,
    pub color: String,
}

fn default_categories() -> Vec<Category> {
    [
        ("social", "自媒体内容", "#7857dc"),
        ("client", "客户项目", "#2f8fac"),
        ("trial", "试片", "#a14fb6"),
        (DEFAULT_CATEGORY, "其他", "#72738b"),
    ]
    .into_iter()
    .map(|(id, name, color)| Category {
        id: id.into(),
        name: name.into(),
        color: color.into(),
    })
    .collect()
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Publication {
    pub platform: String,
    pub account: String,
    pub account_name: String,
    pub date: String,
}

impl Publication {
    pub fn sanitize(&mut self) -> Result<()> {
        self.platform = text(&self.platform, 100);
        self.account = text(&self.account, 100);
        self.account_name = text(&self.account_name, 100);
        if !self.date.is_empty() {
            self.date = parse_date(&self.date)?.to_string();
        }
        Ok(())
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Credit {
    pub role: String,
    pub person: String,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Details {
    pub publication: Publication,
    pub credits: Vec<Credit>,
    pub notes: String,
}

impl Details {
    pub fn sanitize(&mut self) -> Result<()> {
        self.publication.sanitize()?;
        self.credits = self
            .credits
            .iter()
            .take(64)
            .filter_map(|credit| {
                let role = text(&credit.role, 40);
                let person = text(&credit.person, 100);
                (!role.is_empty() && !person.is_empty()).then_some(Credit { role, person })
            })
            .collect();
        self.notes = text(&self.notes, 3000);
        Ok(())
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Video {
    pub id: String,
    pub path: PathBuf,
    pub name: String,
    pub size: u64,
    pub modified: u64,
    pub hash: String,
    pub duration_seconds: Option<u32>,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Work {
    pub id: String,
    pub name: String,
    pub videos: Vec<Video>,
    pub final_video_id: Option<String>,
    pub duration_override_seconds: Option<u32>,
    pub month_override: Option<String>,
    pub details: Details,
}

impl Work {
    pub fn new(name: String) -> Self {
        Self {
            id: id(),
            name,
            videos: Vec::new(),
            final_video_id: None,
            duration_override_seconds: None,
            month_override: None,
            details: Details::default(),
        }
    }
    pub fn video(&self) -> Option<&Video> {
        self.videos
            .iter()
            .find(|video| Some(&video.id) == self.final_video_id.as_ref())
    }
    pub fn duration(&self) -> Option<u32> {
        self.duration_override_seconds
            .or_else(|| self.video()?.duration_seconds)
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Origin {
    pub path: PathBuf,
    pub key: String,
    pub fingerprint: String,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Project {
    pub id: String,
    pub name: String,
    pub category_id: String,
    pub created: Option<NaiveDate>,
    pub month: Option<String>,
    pub details: Details,
    pub origins: Vec<Origin>,
    pub works: Vec<Work>,
}

impl Project {
    pub fn new(
        name: String,
        category_id: String,
        created: Option<NaiveDate>,
        month: Option<String>,
    ) -> Self {
        Self {
            id: id(),
            name,
            category_id,
            created,
            month,
            details: Details::default(),
            origins: Vec::new(),
            works: Vec::new(),
        }
    }

    pub fn work_month<'a>(&'a self, work: &'a Work) -> Option<&'a str> {
        work.month_override.as_deref().or(self.month.as_deref())
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Candidate {
    pub id: String,
    pub name: String,
    pub origin: Origin,
    pub created: Option<NaiveDate>,
    pub category_id: String,
    pub evidence: String,
    pub conflict: bool,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Change {
    pub id: String,
    pub project_id: String,
    pub date: NaiveDate,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Rework {
    pub id: String,
    pub project_id: String,
    pub date: NaiveDate,
    pub notes: String,
    pub work_id: Option<String>,
    pub video_id: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Export {
    pub id: String,
    pub month: String,
    pub kind: String,
    pub at: i64,
    pub path: PathBuf,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PersonBook {
    pub publications: Vec<Publication>,
    pub people: Vec<String>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Catalog {
    pub version: u32,
    pub revision: u64,
    pub roots: Vec<PathBuf>,
    pub destination: Option<PathBuf>,
    pub categories: Vec<Category>,
    pub projects: BTreeMap<String, Project>,
    pub candidates: BTreeMap<String, Candidate>,
    pub ignored: BTreeSet<String>,
    pub changes: BTreeMap<String, Change>,
    pub reworks: Vec<Rework>,
    pub exports: Vec<Export>,
    pub checkpoint: Option<Checkpoint>,
    pub last_scan: Option<i64>,
    #[serde(default)]
    pub review: super::review::Book,
    pub category_rules: BTreeMap<String, String>,
}

impl Default for Catalog {
    fn default() -> Self {
        Self {
            version: 1,
            revision: 0,
            roots: Vec::new(),
            destination: None,
            categories: default_categories(),
            projects: BTreeMap::new(),
            candidates: BTreeMap::new(),
            ignored: BTreeSet::new(),
            changes: BTreeMap::new(),
            reworks: Vec::new(),
            exports: Vec::new(),
            checkpoint: None,
            last_scan: None,
            review: Default::default(),
            category_rules: BTreeMap::new(),
        }
    }
}

impl Catalog {
    pub fn category(&self, id: &str) -> Result<&Category> {
        self.categories
            .iter()
            .find(|category| category.id == id)
            .ok_or_else(|| "分类已不存在".into())
    }

    pub fn suggested_category(&self, path: &std::path::Path, inherit: bool) -> String {
        let mut parent = path.parent();
        while let Some(dir) = parent {
            if inherit {
                if let Some(id) = self.category_rules.get(&super::disk::path_key(dir)) {
                    return id.clone();
                }
            }
            parent = dir.parent();
        }
        let path = path.to_string_lossy();
        let groups: [(&str, &[&str]); 3] = [
            ("trial", &["试片", "小样", "测试片"]),
            ("social", &["自媒体", "抖音", "视频号", "小红书"]),
            ("client", &["客户项目", "客户工作", "客户交付"]),
        ];
        let mut matches = groups
            .iter()
            .filter(|(_, words)| words.iter().any(|word| path.contains(word)));
        let first = matches.next();
        match (first, matches.next()) {
            (Some((id, _)), None) => (*id).into(),
            _ => DEFAULT_CATEGORY.into(),
        }
    }

    pub fn book(&self) -> PersonBook {
        let mut keys = BTreeSet::new();
        let mut people = BTreeSet::new();
        let mut publications = Vec::new();
        for p in self.projects.values() {
            for d in std::iter::once(&p.details).chain(p.works.iter().map(|work| &work.details)) {
                let account = &d.publication;
                if !(account.platform.is_empty()
                    && account.account.is_empty()
                    && account.account_name.is_empty())
                    && keys.insert((&account.platform, &account.account, &account.account_name))
                {
                    publications.push(Publication {
                        date: String::new(),
                        ..account.clone()
                    });
                }
                people.extend(d.credits.iter().map(|credit| credit.person.clone()));
            }
        }
        PersonBook {
            publications,
            people: people.into_iter().collect(),
        }
    }
}

#[derive(Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Totals {
    pub projects: u64,
    pub works: u64,
    pub duration_seconds: Option<u64>,
    pub unknown_durations: u64,
    pub reworks: u64,
}

impl Totals {
    pub fn add_work(&mut self, work: &Work) {
        self.works += 1;
        if let Some(seconds) = work.duration() {
            self.duration_seconds = Some(self.duration_seconds.unwrap_or(0) + u64::from(seconds));
        } else {
            self.unknown_durations += 1;
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MonthTotal {
    pub month: String,
    pub totals: Totals,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CategoryTotal {
    pub id: String,
    pub totals: Totals,
}

pub struct MonthReport<'a> {
    pub project_rows: Vec<&'a Project>,
    pub work_rows: Vec<(&'a Project, &'a Work)>,
    pub rework_rows: Vec<(&'a Project, &'a Rework)>,
    pub totals: Totals,
    pub by_type: Vec<CategoryTotal>,
}

impl<'a> MonthReport<'a> {
    pub fn new(data: &'a Catalog, target: &str) -> Self {
        let mut by_id: BTreeMap<&str, Totals> = BTreeMap::new();
        let mut totals = Totals::default();
        let mut project_rows = Vec::new();
        let mut work_rows = Vec::new();
        for p in data.projects.values() {
            let category = by_id.entry(&p.category_id).or_default();
            if p.month.as_deref() == Some(target) {
                totals.projects += 1;
                category.projects += 1;
                project_rows.push(p);
            }
            for work in p
                .works
                .iter()
                .filter(|work| p.work_month(work) == Some(target))
            {
                totals.add_work(work);
                category.add_work(work);
                work_rows.push((p, work));
            }
        }
        let mut rework_rows = Vec::new();
        for r in data.reworks.iter().filter(|r| month(r.date) == target) {
            if let Some(p) = data.projects.get(&r.project_id) {
                totals.reworks += 1;
                by_id.entry(&p.category_id).or_default().reworks += 1;
                rework_rows.push((p, r));
            }
        }
        project_rows
            .sort_by(|a, b| (&b.created, &a.name, &a.id).cmp(&(&a.created, &b.name, &b.id)));
        work_rows.sort_by_key(|(p, w)| (&p.name, &p.id, &w.name, &w.id));
        rework_rows.sort_by_key(|(p, r)| (r.date, &p.name, &r.id));
        let by_type = data
            .categories
            .iter()
            .map(|c| CategoryTotal {
                id: c.id.clone(),
                totals: by_id.remove(c.id.as_str()).unwrap_or_default(),
            })
            .collect();
        Self {
            project_rows,
            work_rows,
            rework_rows,
            totals,
            by_type,
        }
    }
}
