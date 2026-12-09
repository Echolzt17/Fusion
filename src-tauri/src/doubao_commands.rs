use crate::{
    doubao_browser::{Browser, IdentityCheck},
    App, Result,
};
use pool_core::{doubao_pool::Pool, storage::Store};
use serde::Deserialize;
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};
#[path = "doubao_projects.rs"]
mod projects;

pub struct Doubao {
    native_pool: Pool,
    native_browser: Browser,
    native_active: Mutex<Option<String>>,
    pending_start: Mutex<Option<String>>,
    projects: projects::Projects,
    operation: Mutex<()>,
}
impl Doubao {
    pub fn new(store: Arc<Store>, root: PathBuf) -> Self {
        Self {
            native_pool: Pool::new_native(store.clone()),
            native_browser: Browser::new_native(root.with_file_name("doubao-native-profiles")),
            native_active: Mutex::new(None),
            pending_start: Mutex::new(None),
            projects: projects::Projects::new(store),
            operation: Mutex::new(()),
        }
    }
    pub fn ensure_closed(&self) -> Result<()> {
        self.native_browser.ensure_closed()
    }
    pub fn close_for_update(&self) -> Result<()> {
        let _op = self
            .operation
            .try_lock()
            .map_err(|_| "豆包操作正在进行，请稍后重试更新")?;
        self.native_browser.close_all_for_update()?;
        *self.native_active.lock().map_err(|_| "豆包状态锁异常")? = None;
        *self.pending_start.lock().map_err(|_| "豆包状态锁异常")? = None;
        Ok(())
    }
}
#[derive(Clone, Copy, Default, Deserialize, serde::Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum Client {
    Web,
    #[default]
    Native,
}
impl Doubao {
    fn parts(&self, client: Client) -> Result<(&Pool, &Browser, &Mutex<Option<String>>)> {
        match client {
            Client::Web => Err("豆包仅支持官方 Windows 客户端，请更新界面后重试".into()),
            Client::Native => Ok((&self.native_pool, &self.native_browser, &self.native_active)),
        }
    }
}
#[tauri::command]
pub async fn doubao_pool_status(
    a: tauri::State<'_, App>,
    client: Option<Client>,
) -> Result<serde_json::Value> {
    let p = a.doubao.clone();
    crate::blocking_read("doubao_pool_status",move||{
        let client=client.unwrap_or_default();let(pool,browser,selected)=p.parts(client)?;
        let directory=pool.directory()?;let opened=browser.opened()?;
        let pending = p.pending_start.lock().map_err(|_|"豆包状态锁异常")?.clone();
        let mut active=selected.lock().map_err(|_|"豆包状态锁异常")?;
        if active.as_ref().is_some_and(|id|!opened.contains(id)){*active=None;}
        let accounts=directory.accounts.values().map(|a|serde_json::json!({"id":a.id,"name":a.name,"paused":a.paused,"verifiedAt":a.verified_at,"opened":opened.contains(&a.id),"quota":a.quota,"quotaError":a.quota_error,"bindingError":a.binding_error,"loginRequired":a.login_required})).collect::<Vec<_>>();
        let mut status = serde_json::json!({"accounts":accounts,"preferred":directory.preferred,"active":*active,"pendingStart":pending.filter(|id| opened.contains(id)),"openedCount":opened.len(),"running":active.is_some(),"capabilities":{"quota":directory.accounts.values().any(|a|a.quota.is_some()),"quotaQueryImplemented":true,"usage":false,"nativeDesktop":client==Client::Native&&!opened.is_empty(),"nativeAccountVerified":client==Client::Native&&active.is_some(),"automaticRollover":false}});
        match p.projects.read() {
            Ok(projects) => status["projects"] = serde_json::json!(projects),
            Err(error) => status["projectsError"] = error.into(),
        }
        Ok(status)
    }).await
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Action {
    Add,
    Open,
    Verify,
    Refresh,
    Use,
    Start,
    Pause,
    Resume,
    Remove,
    Stop,
    AddProject,
    RemoveProject,
    OpenProjectFolder,
    OpenProjectOwner,
    OpenOfficialProjects,
}
#[tauri::command]
pub async fn doubao_pool_action(
    app: tauri::AppHandle,
    a: tauri::State<'_, App>,
    action: Action,
    id: Option<String>,
    name: Option<String>,
    path: Option<String>,
    client: Option<Client>,
) -> Result<()> {
    let _work = a.updates.enter_work()?;
    let p = a.doubao.clone();
    crate::blocking(move || {
        let client = client.unwrap_or_default();
        let (pool, browser, selected) = p.parts(client)?;
        if matches!(action, Action::Refresh) {
            return refresh_quota(&p, client, id.as_deref().ok_or("请选择豆包账号")?);
        }
        let _op = p
            .operation
            .try_lock()
            .map_err(|_| "豆包操作正在进行，请等待完成")?;
        match action {
            Action::AddProject => {
                let account = pool.account(id.as_deref().ok_or("请选择项目所属账号")?)?;
                if account.paused || account.identity.is_none() || account.binding_error.is_some() {
                    return Err("请先登录并绑定项目所属账号".into());
                }
                p.projects.add(
                    &account.id,
                    name.as_deref().unwrap_or_default(),
                    path.as_deref().unwrap_or_default(),
                )
            }
            Action::RemoveProject => p.projects.remove(id.as_deref().ok_or("请选择本机项目")?),
            Action::OpenProjectFolder => {
                use tauri_plugin_opener::OpenerExt;
                let project = p.projects.get(id.as_deref().ok_or("请选择本机项目")?)?;
                let folder = projects::existing_directory(&project.directory)?;
                app.opener()
                    .open_path(folder, None::<&str>)
                    .map_err(|_| "无法打开本机项目目录".into())
            }
            Action::OpenProjectOwner | Action::OpenOfficialProjects => {
                let id = id.ok_or("请选择项目所属账号")?;
                let account_id = if matches!(action, Action::OpenProjectOwner) {
                    p.projects.get(&id)?.account_id
                } else {
                    id
                };
                let account = pool.account(&account_id)?;
                if account.paused {
                    return Err("请先恢复项目所属账号".into());
                }
                browser.open(&account.id)?;
                verify_and_complete(&p, client, &account.id)?;
                browser.open_projects(&account.id)
            }
            Action::Start => {
                let directory = pool.directory()?;
                let already = selected.lock().map_err(|_| "豆包状态锁异常")?.clone();
                let opened = browser.opened()?;
                if let Some(active) = already.filter(|id| opened.contains(id)) {
                    return browser.open(&active);
                }
                let waiting = p
                    .pending_start
                    .lock()
                    .map_err(|_| "豆包状态锁异常")?
                    .clone();
                let account = waiting
                    .as_ref()
                    .filter(|id| opened.contains(id))
                    .and_then(|id| directory.accounts.get(id))
                    .filter(|a| !a.paused)
                    .or_else(|| directory.startup_account(pool_core::now()))
                    .ok_or("请先添加或恢复一个豆包账号")?;
                // Remember the startup intent before opening. If the new
                // window takes longer than the handshake, it is still owned
                // and the background check can finish the same startup.
                *p.pending_start.lock().map_err(|_| "豆包状态锁异常")? = Some(account.id.clone());
                browser.open(&account.id)?;
                verify_and_complete(&p, client, &account.id)
            }
            Action::Add => {
                let account = pool.add(name.as_deref().unwrap_or("豆包账号"))?;
                browser
                    .open(&account.id)
                    .map_err(|error| format!("账号已保存；{error}。请在账号卡的打开入口重试"))
            }
            Action::Stop => {
                browser.ensure_closed()?;
                *selected.lock().map_err(|_| "豆包状态锁异常")? = None;
                *p.pending_start.lock().map_err(|_| "豆包状态锁异常")? = None;
                Ok(())
            }
            _ => {
                let id = id.ok_or("请选择豆包账号")?;
                let account = pool.account(&id)?;
                match action {
                    Action::Open => browser.open(&id),
                    Action::Verify => {
                        verify_and_complete(&p, client, &id)?;
                        // Binding succeeds independently of a temporary quota failure.
                        let _ = refresh_quota(&p, client, &id);
                        Ok(())
                    }
                    Action::Use => {
                        if account.paused {
                            return Err("请先恢复此账号".into());
                        }
                        browser.open(&id)?;
                        verify_binding(&p, client, &id)?;
                        pool.select(&id)?;
                        *selected.lock().map_err(|_| "豆包状态锁异常")? = Some(id.clone());
                        *p.pending_start.lock().map_err(|_| "豆包状态锁异常")? = None;
                        let _ = refresh_quota(&p, client, &id);
                        Ok(())
                    }
                    Action::Pause | Action::Resume => {
                        if matches!(action, Action::Pause) && browser.opened()?.contains(&id) {
                            return Err("请先关闭此账号的豆包窗口再暂停".into());
                        }
                        pool.pause(&id, matches!(action, Action::Pause))
                    }
                    Action::Remove => {
                        browser.remove_profile(&id)?;
                        pool.remove(&id)
                    }
                    _ => unreachable!(),
                }
            }
        }
    })
    .await
}

fn verify_and_complete(p: &Doubao, client: Client, id: &str) -> Result<()> {
    verify_binding(p, client, id)?;
    let (pool, _, selected) = p.parts(client)?;
    let mut pending = p.pending_start.lock().map_err(|_| "豆包状态锁异常")?;
    if pending.as_deref() == Some(id) {
        if pool.account(id)?.paused {
            return Err("请先恢复此账号".into());
        }
        *selected.lock().map_err(|_| "豆包状态锁异常")? = Some(id.into());
        *pending = None;
    }
    Ok(())
}

// A remembered identity is immutable; failed checks must not leave a stale active binding.
fn verify_binding(p: &Doubao, client: Client, id: &str) -> Result<(String, String)> {
    let (pool, browser, selected) = p.parts(client)?;
    let check = browser.verify(id);
    let needs_login = matches!(check, Ok(IdentityCheck::SignedOut));
    let result = check.and_then(|check| match check {
        IdentityCheck::Verified { hash, name } => {
            pool.verify(id, &hash, &name)?;
            Ok((hash, name))
        }
        IdentityCheck::SignedOut => Err("豆包官方窗口当前未登录，请在该窗口登录原账号".into()),
        IdentityCheck::Unavailable => Err("暂时无法核验豆包登录状态，Fusion 会重试检查".into()),
    });
    if let Err(error) = &result {
        pool.binding_failed(id, error, needs_login)?;
        let mut active = selected.lock().map_err(|_| "豆包状态锁异常")?;
        if active.as_deref() == Some(id) {
            *active = None;
        }
    }
    result
}

fn refresh_quota(p: &Doubao, client: Client, id: &str) -> Result<()> {
    let (pool, browser, selected) = p.parts(client)?;
    let account = pool.account(id)?;
    if account.paused {
        return Err("请先恢复此账号".into());
    }
    let result = (|| {
        let (identity, name, quota) = browser.quota(id)?;
        if account.identity.as_deref() != Some(identity.as_str()) {
            let error = "额度查询身份与账号卡不一致，请切回原账号后检查登录";
            pool.binding_failed(id, error, false)?;
            let mut active = selected.lock().map_err(|_| "豆包状态锁异常")?;
            if active.as_deref() == Some(id) {
                *active = None;
            }
            return Err(error.into());
        }
        pool.verify(id, &identity, &name)?;
        Ok(quota)
    })();
    let error = result.as_ref().err().cloned();
    pool.quota_result(id, result)?;
    error.map_or(Ok(()), Err)
}
pub fn start_background(app: tauri::AppHandle) {
    use tauri::Manager;
    tauri::async_runtime::spawn(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(30)).await;
            let a = app.state::<App>();
            if let Ok(_work) = a.updates.enter_work() {
                let pool = a.doubao.clone();
                let _ = crate::blocking(move || {
                    for client in [Client::Native] {
                        let (metadata, browser, _) = pool.parts(client)?;
                        let opened = browser.opened()?;
                        let directory = metadata.directory()?;
                        let waiting = pool
                            .pending_start
                            .lock()
                            .map_err(|_| "豆包状态锁异常")?
                            .clone();
                        for account in directory.accounts.values().filter(|a| {
                            !a.paused
                                && (a.verified_at.is_none()
                                    || a.binding_error.is_some()
                                    || waiting.as_deref() == Some(a.id.as_str()))
                                && opened.contains(&a.id)
                        }) {
                            if let Ok(_op) = pool.operation.try_lock() {
                                if verify_and_complete(&pool, client, &account.id).is_ok() {
                                    let _ = refresh_quota(&pool, client, &account.id);
                                }
                            }
                        }
                        if let Some(account) = directory.accounts.values().find(|a| {
                            !a.paused
                                && a.verified_at.is_some()
                                && opened.contains(&a.id)
                                && a.quota_attempt_at
                                    .is_none_or(|at| pool_core::now() - at >= 600)
                        }) {
                            refresh_quota(&pool, client, &account.id)?;
                        }
                    }
                    Ok(())
                })
                .await;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn desktop_is_default_and_legacy_web_cannot_open_or_read_accounts() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(&dir.path().join("pool.sqlite")).unwrap());
        let legacy = Pool::new(store.clone());
        let a = legacy.add("legacy").unwrap();
        let manager = Doubao::new(store, dir.path().join("profiles"));
        assert!(matches!(Client::default(), Client::Native));
        assert!(manager.parts(Client::Web).is_err());
        assert!(manager
            .parts(Client::Native)
            .unwrap()
            .0
            .directory()
            .unwrap()
            .accounts
            .is_empty());
        assert_eq!(legacy.account(&a.id).unwrap().name, "legacy");
    }
}
