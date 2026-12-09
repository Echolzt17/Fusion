//! Local directory references only. Official project and chat data stay in Doubao.
use pool_core::{doubao_pool::valid_id, storage::Store, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    path::{Component, Path},
    sync::Arc,
};

const KEY: &str = "doubao-native-pool/v1/local-projects";
const LIMIT: usize = 256;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Project {
    id: String,
    name: String,
    pub directory: String,
    pub account_id: String,
}

#[derive(Serialize, Deserialize)]
struct Catalog {
    version: u32,
    items: Vec<Project>,
}

pub(super) struct Projects(Arc<Store>);

fn label_ok(s: &str, max: usize) -> bool {
    !s.trim().is_empty() && s.chars().count() <= max && !s.chars().any(char::is_control)
}

fn local_absolute(path: &str) -> bool {
    let path = Path::new(path);
    if !path.is_absolute() {
        return false;
    }
    #[cfg(windows)]
    {
        use std::path::Prefix;
        matches!(path.components().next(), Some(Component::Prefix(prefix))
            if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
    }
    #[cfg(not(windows))]
    matches!(path.components().next(), Some(Component::RootDir))
}

pub(super) fn existing_directory(path: &str) -> Result<String> {
    if !label_ok(path, 4096) || !local_absolute(path) {
        return Err("请填写绝对的本机目录路径".into());
    }
    let resolved = std::fs::canonicalize(path).map_err(|_| "本机项目目录不存在或无法访问")?;
    let resolved = resolved
        .to_str()
        .filter(|p| local_absolute(p))
        .ok_or("项目目录不是本机路径")?;
    #[cfg(windows)]
    let resolved = resolved.strip_prefix(r"\\?\").unwrap_or(resolved);
    if !Path::new(resolved).is_dir() {
        return Err("请选择目录而不是文件".into());
    }
    Ok(resolved.into())
}

impl Projects {
    pub fn new(store: Arc<Store>) -> Self {
        Self(store)
    }
    pub fn read(&self) -> Result<Vec<Project>> {
        let Some(raw) = self.0.get(KEY)? else {
            return Ok(vec![]);
        };
        if raw.len() > 5 * 1024 * 1024 {
            return Err("本机项目记录超出读取上限，原数据已保留".into());
        }
        let catalog: Catalog =
            serde_json::from_str(&raw).map_err(|_| "本机项目记录损坏，原数据已保留")?;
        if catalog.version != 1 {
            return Err("本机项目记录来自其他版本，原数据已保留".into());
        }
        let mut seen = HashSet::new();
        if catalog.items.len() > LIMIT
            || catalog.items.iter().any(|p| {
                !valid_id(&p.id)
                    || !seen.insert(p.id.as_str())
                    || !valid_id(&p.account_id)
                    || !label_ok(&p.name, 80)
                    || !label_ok(&p.directory, 4096)
                    || !local_absolute(&p.directory)
            })
        {
            return Err("本机项目记录无效，原数据已保留".into());
        }
        Ok(catalog.items)
    }
    pub fn get(&self, id: &str) -> Result<Project> {
        self.read()?
            .into_iter()
            .find(|p| p.id == id)
            .ok_or_else(|| "找不到本机项目记录".into())
    }
    // Mutations run under Doubao's existing operation lock.
    fn save(&self, items: Vec<Project>) -> Result<()> {
        self.0.set(
            KEY,
            &serde_json::to_string(&Catalog { version: 1, items })
                .map_err(|_| "无法保存本机项目记录")?,
        )
    }
    pub fn add(&self, account_id: &str, name: &str, directory: &str) -> Result<()> {
        let name = name.trim();
        if !valid_id(account_id) || !label_ok(name, 80) {
            return Err("请选择账号并填写 1–80 字的项目名称".into());
        }
        let directory = existing_directory(directory.trim())?;
        let mut items = self.read()?;
        if items.len() >= LIMIT {
            return Err("本机项目记录已达上限".into());
        }
        if items
            .iter()
            .any(|p| p.account_id == account_id && p.directory == directory)
        {
            return Err("这个账号已经记录了该本机目录".into());
        }
        items.push(Project {
            id: uuid::Uuid::new_v4().to_string(),
            name: name.into(),
            directory,
            account_id: account_id.into(),
        });
        self.save(items)
    }
    pub fn remove(&self, id: &str) -> Result<()> {
        let mut items = self.read()?;
        let index = items
            .iter()
            .position(|p| p.id == id)
            .ok_or("找不到本机项目记录")?;
        items.remove(index);
        self.save(items)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recorded_directory_and_original_account_survive_reopening_and_removal_leaves_files() {
        let root = tempfile::tempdir().unwrap();
        let database = root.path().join("test.sqlite");
        let directory = root.path().join("project");
        std::fs::create_dir(&directory).unwrap();
        std::fs::write(directory.join("fixture.txt"), "public fixture").unwrap();
        let owner = uuid::Uuid::new_v4().to_string();
        {
            let projects = Projects::new(Arc::new(Store::open(&database).unwrap()));
            projects
                .add(&owner, "Project", directory.to_str().unwrap())
                .unwrap();
            assert!(projects
                .add(&owner, "Duplicate", directory.to_str().unwrap())
                .is_err());
            assert!(projects.add(&owner, "Relative", "relative").is_err());
        }
        let store = Arc::new(Store::open(&database).unwrap());
        let projects = Projects::new(store.clone());
        let saved = projects.read().unwrap().pop().unwrap();
        assert_eq!(saved.account_id, owner);
        assert_eq!(
            saved.directory,
            existing_directory(directory.to_str().unwrap()).unwrap()
        );
        projects.remove(&saved.id).unwrap();
        assert!(directory.join("fixture.txt").is_file());
        assert!(projects.read().unwrap().is_empty());
        let future = r#"{"version":2,"items":[]}"#;
        store.set(KEY, future).unwrap();
        assert!(projects
            .add(&owner, "Blocked", directory.to_str().unwrap())
            .is_err());
        assert_eq!(store.get(KEY).unwrap().as_deref(), Some(future));
    }
}
