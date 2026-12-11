//! Independent official-web account metadata. Never stores cookies or chat content.
use crate::{now, storage::Store, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};
use uuid::Uuid;

const KEY: &str = "doubao-pool/v1/directory";
pub mod quota;
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Account {
    pub id: String,
    pub name: String,
    pub paused: bool,
    pub verified_at: Option<i64>,
    #[serde(default)]
    pub binding_error: Option<String>,
    #[serde(default)]
    pub login_required: bool,
    pub created_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<String>,
    #[serde(default)]
    pub quota: Option<quota::Snapshot>,
    #[serde(default)]
    pub quota_error: Option<String>,
    #[serde(default)]
    pub quota_attempt_at: Option<i64>,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Directory {
    pub version: u32,
    pub accounts: BTreeMap<String, Account>,
    pub preferred: Option<String>,
    #[serde(default)]
    pub routing: Routing,
}
#[derive(Clone, Copy, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Routing {
    #[default]
    Preferred,
    Quota,
    Latency,
}
impl Default for Directory {
    fn default() -> Self {
        Self {
            version: 1,
            accounts: BTreeMap::new(),
            preferred: None,
            routing: Routing::Preferred,
        }
    }
}
impl Directory {
    /// Choose for a window switch. This does not change a window's account
    /// or authorize a new request in an existing conversation.
    pub fn startup_account(&self, at: i64) -> Option<&Account> {
        let mut accounts: Vec<_> = self.accounts.values().filter(|a| !a.paused).collect();
        accounts.sort_by_key(|a| {
            (
                a.identity.is_none(),
                a.binding_error.is_some(),
                self.preferred.as_deref() != Some(&a.id),
                a.created_at,
                a.id.as_str(),
            )
        });
        let first = *accounts.first()?;
        if matches!(self.routing, Routing::Latency) {
            if let Some(fastest) = accounts
                .iter()
                .copied()
                .filter_map(|a| {
                    let quota = Self::fresh_quota(a, at)?;
                    let usable = !quota.windows.is_empty()
                        && quota
                            .windows
                            .iter()
                            .filter(|w| w.section == "personal")
                            .all(|w| !w.exhausted && w.reset_at.is_none_or(|reset| reset > at));
                    usable.then_some((a, quota.response_ms?))
                })
                .min_by_key(|(_, ms)| *ms)
            {
                return Some(fastest.0);
            }
        }
        let Some(windows) = Self::fresh_personal_windows(first, at) else {
            return Some(first);
        };
        if matches!(self.routing, Routing::Quota) {
            let score = |other: &[&quota::Window]| {
                if !Self::same_windows(&windows, other) {
                    return None;
                }
                other.iter().try_fold(100.0_f64, |remaining, window| {
                    let value = if window.unlimited {
                        100.0
                    } else if window.exhausted {
                        0.0
                    } else {
                        100.0 - window.used_percent?
                    };
                    Some(remaining.min(value))
                })
            };
            if let Some((account, _)) = accounts
                .iter()
                .copied()
                .filter_map(|a| Some((a, score(&Self::fresh_personal_windows(a, at)?)?)))
                .min_by(|(_, a), (_, b)| b.total_cmp(a))
            {
                return Some(account);
            }
        }
        if !windows.iter().all(|w| w.exhausted && !w.unlimited) {
            return Some(first);
        }
        accounts
            .into_iter()
            .skip(1)
            .find(|candidate| {
                Self::fresh_personal_windows(candidate, at).is_some_and(|other| {
                    Self::same_windows(&windows, &other)
                        && other.iter().all(|w| {
                            !w.exhausted
                                && (w.unlimited || w.used_percent.is_some_and(|p| p < 100.0))
                        })
                })
            })
            .or(Some(first))
    }
    fn same_windows(first: &[&quota::Window], other: &[&quota::Window]) -> bool {
        first.len() == other.len()
            && first.iter().all(|w| {
                other
                    .iter()
                    .any(|o| o.group == w.group && o.window_type == w.window_type)
            })
    }
    fn fresh_quota(account: &Account, at: i64) -> Option<&quota::Snapshot> {
        if account.identity.is_none()
            || account.binding_error.is_some()
            || account.quota_error.is_some()
        {
            return None;
        }
        account
            .quota
            .as_ref()
            .filter(|q| (0..600).contains(&at.saturating_sub(q.updated_at)))
    }
    fn fresh_personal_windows(account: &Account, at: i64) -> Option<Vec<&quota::Window>> {
        let windows: Vec<_> = Self::fresh_quota(account, at)?
            .windows
            .iter()
            .filter(|w| w.section == "personal")
            .collect();
        if windows.is_empty()
            || windows.iter().any(|w| {
                w.group.is_empty()
                    || !w.reset_at.is_some_and(|reset| reset > at)
                    || windows
                        .iter()
                        .filter(|o| o.group == w.group && o.window_type == w.window_type)
                        .count()
                        != 1
            })
        {
            return None;
        }
        Some(windows)
    }
}
pub struct Pool {
    store: Arc<Store>,
    lock: Mutex<()>,
    key: &'static str,
}
impl Pool {
    pub fn new(store: Arc<Store>) -> Self {
        Self {
            store,
            lock: Mutex::new(()),
            key: KEY,
        }
    }
    pub fn new_native(store: Arc<Store>) -> Self {
        Self {
            store,
            lock: Mutex::new(()),
            key: "doubao-native-pool/v1/directory",
        }
    }
    pub fn directory(&self) -> Result<Directory> {
        let d: Directory = match self.store.get(self.key)? {
            Some(s) => serde_json::from_str(&s).map_err(|_| "豆包账号目录损坏，已保留原数据")?,
            None => Directory::default(),
        };
        if d.version != 1 {
            return Err("豆包账号目录来自其他版本，请使用匹配版本".into());
        }
        if d.accounts.len() > 100
            || d.accounts
                .iter()
                .any(|(id, a)| !valid_id(id) || id != &a.id)
            || d.preferred
                .as_ref()
                .is_some_and(|id| !d.accounts.contains_key(id))
        {
            return Err("豆包账号目录无效，已保留原数据".into());
        }
        Ok(d)
    }
    fn change<T>(&self, f: impl FnOnce(&mut Directory) -> Result<T>) -> Result<T> {
        let _guard = self.lock.lock().map_err(|_| "豆包账号操作锁异常")?;
        let mut d = self.directory()?;
        let result = f(&mut d)?;
        self.store.set(
            self.key,
            &serde_json::to_string(&d).map_err(|_| "豆包账号保存失败")?,
        )?;
        Ok(result)
    }
    pub fn add(&self, name: &str) -> Result<Account> {
        let name = name.trim();
        if name.is_empty() || name.chars().count() > 60 || name.chars().any(char::is_control) {
            return Err("账号名称须为 1–60 个可见字符".into());
        }
        self.change(|d| {
            if d.accounts.len() >= 100 {
                return Err("豆包账号数量已达上限".into());
            }
            let a = Account {
                id: Uuid::new_v4().to_string(),
                name: name.into(),
                paused: false,
                verified_at: None,
                binding_error: None,
                login_required: false,
                created_at: now(),
                identity: None,
                quota: None,
                quota_error: None,
                quota_attempt_at: None,
            };
            d.accounts.insert(a.id.clone(), a.clone());
            Ok(a)
        })
    }
    pub fn account(&self, id: &str) -> Result<Account> {
        if !valid_id(id) {
            return Err("豆包账号编号无效".into());
        }
        self.directory()?
            .accounts
            .remove(id)
            .ok_or("豆包账号不存在".into())
    }
    pub fn select(&self, id: &str) -> Result<()> {
        self.change(|d| {
            let a = d.accounts.get(id).ok_or("豆包账号不存在")?;
            if a.paused || a.verified_at.is_none() || a.binding_error.is_some() {
                return Err("请先完成账号登录验证并恢复账号".into());
            }
            d.preferred = Some(id.into());
            Ok(())
        })
    }
    pub fn pause(&self, id: &str, paused: bool) -> Result<()> {
        self.change(|d| {
            d.accounts.get_mut(id).ok_or("豆包账号不存在")?.paused = paused;
            if paused && d.preferred.as_deref() == Some(id) {
                d.preferred = None;
            }
            Ok(())
        })
    }
    pub fn set_routing(&self, routing: Routing) -> Result<()> {
        self.change(|d| {
            d.routing = routing;
            Ok(())
        })
    }
    pub fn verify(&self, id: &str, identity: &str, nickname: &str) -> Result<()> {
        if identity.len() != 64 || !identity.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("豆包账号验证结果无效".into());
        }
        self.change(|d| {
            if d.accounts
                .values()
                .any(|a| a.id != id && a.identity.as_deref() == Some(identity))
            {
                return Err("此豆包账号已经添加，请使用原账号卡".into());
            }
            let a = d.accounts.get_mut(id).ok_or("豆包账号不存在")?;
            if a.identity.as_deref().is_some_and(|old| old != identity) {
                return Err(
                    "登录身份与原账号不同，请在官方客户端切回原账号；新身份请另行添加".into(),
                );
            }
            a.identity = Some(identity.into());
            a.verified_at = Some(now());
            a.binding_error = None;
            a.login_required = false;
            let name: String = nickname
                .chars()
                .filter(|c| !c.is_control())
                .take(60)
                .collect();
            if !name.trim().is_empty() {
                a.name = name;
            }
            if d.preferred.is_none() && !a.paused {
                d.preferred = Some(id.into());
            }
            Ok(())
        })
    }
    pub fn binding_failed(&self, id: &str, error: &str, login_required: bool) -> Result<()> {
        self.change(|d| {
            let a = d.accounts.get_mut(id).ok_or("豆包账号不存在")?;
            a.binding_error = Some(error.into());
            a.login_required = login_required;
            Ok(())
        })
    }
    pub fn remove(&self, id: &str) -> Result<()> {
        self.change(|d| {
            d.accounts.remove(id).ok_or("豆包账号不存在")?;
            if d.preferred.as_deref() == Some(id) {
                d.preferred = None;
            }
            Ok(())
        })
    }
    pub fn quota_result(&self, id: &str, result: Result<quota::Snapshot>) -> Result<()> {
        self.change(|d| {
            let a = d.accounts.get_mut(id).ok_or("豆包账号不存在")?;
            a.quota_attempt_at = Some(now());
            match result {
                Ok(q) => {
                    a.quota = Some(q);
                    a.quota_error = None;
                }
                Err(error) => {
                    a.quota_error = Some(error);
                }
            }
            Ok(())
        })
    }
}
pub fn valid_id(id: &str) -> bool {
    Uuid::parse_str(id).is_ok_and(|u| u.to_string() == id)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn routing_policy_persists_and_compares_fresh_measurements_without_changing_preference() {
        let temp = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(&temp.path().join("test.sqlite")).unwrap());
        let pool = Pool::new_native(store.clone());
        let first = pool.add("A").unwrap();
        let backup = pool.add("B").unwrap();
        let unrelated = pool.add("C").unwrap();
        for (account, identity) in [(&first, "a"), (&backup, "b"), (&unrelated, "c")] {
            pool.verify(&account.id, &identity.repeat(64), &account.name)
                .unwrap();
        }
        let sample = |used, group, ms| {
            quota::project(&serde_json::json!({
                "recognized":true,"responseMs":ms,"windows":[
                    {"section":"personal","group":group,"windowType":1,"usedPercent":used,"resetAt":now()+7200},
                    {"section":"enterprise","group":"团队","windowType":4,"usedPercent":1}
                ]
            }))
        };
        pool.quota_result(&first.id, sample(70, "高级", 25))
            .unwrap();
        pool.quota_result(&backup.id, sample(20, "高级", 110))
            .unwrap();
        pool.quota_result(&unrelated.id, sample(2, "其他", 500))
            .unwrap();
        let choice = || {
            Pool::new_native(store.clone())
                .directory()
                .unwrap()
                .startup_account(now())
                .unwrap()
                .id
                .clone()
        };
        assert_eq!(choice(), first.id);
        pool.set_routing(Routing::Quota).unwrap();
        assert_eq!(choice(), backup.id);
        pool.set_routing(Routing::Latency).unwrap();
        assert_eq!(choice(), first.id);
        pool.quota_result(&first.id, sample(100, "高级", 25))
            .unwrap();
        assert_eq!(choice(), backup.id);
        pool.binding_failed(&backup.id, "unavailable", false)
            .unwrap();
        assert_eq!(choice(), unrelated.id);
        let directory = pool.directory().unwrap();
        assert_eq!(directory.startup_account(now() + 601).unwrap().id, first.id);
        assert_eq!(directory.preferred.as_deref(), Some(first.id.as_str()));
    }
    #[test]
    fn startup_prefers_the_existing_account_unless_fresh_matching_quota_proves_an_alternative() {
        let temp = tempfile::tempdir().unwrap();
        let pool = Pool::new_native(Arc::new(
            Store::open(&temp.path().join("test.sqlite")).unwrap(),
        ));
        let first = pool.add("A").unwrap();
        let backup = pool.add("B").unwrap();
        pool.verify(&first.id, &"a".repeat(64), "A").unwrap();
        pool.verify(&backup.id, &"b".repeat(64), "B").unwrap();
        let quota = |used, group| {
            quota::project(&serde_json::json!({"recognized":true,"windows":[
                {"section":"personal","group":group,"windowType":1,"usedPercent":used,"resetAt":now()+7200}
            ]}))
        };
        pool.quota_result(&first.id, quota(100, "功能")).unwrap();
        pool.quota_result(&backup.id, quota(8, "其他功能")).unwrap();
        let choice = || {
            pool.directory()
                .unwrap()
                .startup_account(now())
                .unwrap()
                .id
                .clone()
        };
        assert_eq!(choice(), first.id);
        pool.quota_result(&backup.id, quota(8, "功能")).unwrap();
        assert_eq!(choice(), backup.id);
        let d = pool.directory().unwrap();
        assert_eq!(d.preferred.as_deref(), Some(first.id.as_str()));
        assert_eq!(d.startup_account(now() + 601).unwrap().id, first.id);
        pool.quota_result(&backup.id, Err("temporary".into()))
            .unwrap();
        assert_eq!(choice(), first.id);
        pool.pause(&first.id, true).unwrap();
        assert_eq!(choice(), backup.id);
    }
    #[test]
    fn identities_are_separate_and_cannot_be_rebound() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(&dir.path().join("pool.sqlite")).unwrap());
        let p = Pool::new(store.clone());
        let a = p.add("A").unwrap();
        let b = p.add("B").unwrap();
        assert!(p.select(&a.id).is_err());
        p.verify(&a.id, &"a".repeat(64), "甲").unwrap();
        p.select(&a.id).unwrap();
        assert!(p.verify(&b.id, &"a".repeat(64), "duplicate").is_err());
        assert!(p.verify(&a.id, &"b".repeat(64), "other").is_err());
        p.pause(&a.id, true).unwrap();
        assert!(p.directory().unwrap().preferred.is_none());
        assert!(p.select(&a.id).is_err());
        p.remove(&a.id).unwrap();
        assert!(p.account(&a.id).is_err());
        assert!(p.account("../outside").is_err());
        assert!(store.accounts().unwrap().is_empty());
        let reopened = Pool::new(store);
        assert_eq!(reopened.directory().unwrap().accounts.len(), 1);
    }
    #[test]
    fn first_binding_sets_preference_and_failed_recheck_blocks_selection_without_rebinding() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(&dir.path().join("pool.sqlite")).unwrap());
        let p = Pool::new_native(store.clone());
        let a = p.add("A").unwrap();
        let b = p.add("B").unwrap();
        p.verify(&a.id, &"a".repeat(64), "甲").unwrap();
        assert_eq!(
            p.directory().unwrap().preferred.as_deref(),
            Some(a.id.as_str())
        );
        p.verify(&b.id, &"b".repeat(64), "乙").unwrap();
        assert_eq!(
            p.directory().unwrap().preferred.as_deref(),
            Some(a.id.as_str())
        );
        p.binding_failed(&a.id, "登录未确认", false).unwrap();
        assert!(p.select(&a.id).is_err());
        assert!(p.verify(&a.id, &"b".repeat(64), "乙").is_err());
        assert_eq!(
            p.account(&a.id).unwrap().identity.as_deref(),
            Some("a".repeat(64).as_str())
        );
        let reopened = Pool::new_native(store);
        assert!(reopened.select(&a.id).is_err());
        reopened.verify(&a.id, &"a".repeat(64), "甲").unwrap();
        reopened.select(&a.id).unwrap();
        assert!(reopened.account(&a.id).unwrap().binding_error.is_none());
    }
    #[test]
    fn future_or_corrupt_directory_is_preserved() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(&dir.path().join("pool.sqlite")).unwrap());
        let future = r#"{"version":2,"accounts":{},"preferred":null}"#;
        store.set(KEY, future).unwrap();
        let p = Pool::new(store.clone());
        assert!(p.add("A").is_err());
        assert_eq!(store.get(KEY).unwrap().unwrap(), future);
        assert!(!valid_id("00000000-0000-0000-0000-000000000000/../other"));
    }
    #[test]
    fn native_and_web_directories_are_separate_and_failed_quota_keeps_last_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(&dir.path().join("pool.sqlite")).unwrap());
        let web = Pool::new(store.clone());
        let native = Pool::new_native(store);
        let a = web.add("web").unwrap();
        assert!(native.directory().unwrap().accounts.is_empty());
        let b = native.add("native").unwrap();
        assert!(web.account(&b.id).is_err());
        assert!(native.account(&a.id).is_err());
        let q =
            quota::project(&serde_json::json!({"recognized":true,"remaining":"20","windows":[]}))
                .unwrap();
        web.quota_result(&a.id, Ok(q)).unwrap();
        web.quota_result(&a.id, Err("临时失败".into())).unwrap();
        let a = web.account(&a.id).unwrap();
        assert_eq!(a.quota.unwrap().remaining.as_deref(), Some("20"));
        assert_eq!(a.quota_error.as_deref(), Some("临时失败"));
    }
}
