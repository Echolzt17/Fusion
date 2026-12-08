use crate::{doubao_browser::Browser, App, Result};
use pool_core::{doubao_pool::Pool, storage::Store};
use serde::Deserialize;
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};

pub struct Doubao {
    pub pool: Pool,
    pub browser: Browser,
    active: Mutex<Option<String>>,
    native_pool: Pool,
    native_browser: Browser,
    native_active: Mutex<Option<String>>,
    operation: Mutex<()>,
}
impl Doubao {
    pub fn new(store: Arc<Store>, root: PathBuf) -> Self {
        Self {
            pool: Pool::new(store.clone()),
            native_pool: Pool::new_native(store),
            native_browser: Browser::new_native(root.with_file_name("doubao-native-profiles")),
            native_active: Mutex::new(None),
            browser: Browser::new(root),
            active: Mutex::new(None),
            operation: Mutex::new(()),
        }
    }
    pub fn ensure_closed(&self) -> Result<()> {
        self.browser.ensure_closed()?;
        self.native_browser.ensure_closed()
    }
}
#[derive(Clone, Copy, Default, Deserialize, serde::Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum Client {
    #[default]
    Web,
    Native,
}
impl Doubao {
    fn parts(&self, client: Client) -> (&Pool, &Browser, &Mutex<Option<String>>) {
        match client {
            Client::Web => (&self.pool, &self.browser, &self.active),
            Client::Native => (&self.native_pool, &self.native_browser, &self.native_active),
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
        let client=client.unwrap_or_default();let(pool,browser,selected)=p.parts(client);
        let directory=pool.directory()?;let opened=browser.opened()?;
        let mut active=selected.lock().map_err(|_|"豆包状态锁异常")?;
        if active.as_ref().is_some_and(|id|!opened.contains(id)){*active=None;}
        let accounts=directory.accounts.values().map(|a|serde_json::json!({"id":a.id,"name":a.name,"paused":a.paused,"verifiedAt":a.verified_at,"opened":opened.contains(&a.id),"quota":a.quota,"quotaError":a.quota_error})).collect::<Vec<_>>();
        Ok(serde_json::json!({"accounts":accounts,"preferred":directory.preferred,"active":*active,"openedCount":opened.len(),"running":active.is_some(),"capabilities":{"quota":directory.accounts.values().any(|a|a.quota.is_some()),"quotaQueryImplemented":true,"usage":false,"nativeDesktop":client==Client::Native&&!opened.is_empty(),"nativeAccountVerified":client==Client::Native&&active.is_some(),"automaticRollover":false}}))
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
    Pause,
    Resume,
    Remove,
    Stop,
}
#[tauri::command]
pub async fn doubao_pool_action(
    a: tauri::State<'_, App>,
    action: Action,
    id: Option<String>,
    name: Option<String>,
    client: Option<Client>,
) -> Result<()> {
    let _work = a.updates.enter_work()?;
    let p = a.doubao.clone();
    crate::blocking(move || {
        let client = client.unwrap_or_default();
        let (pool, browser, selected) = p.parts(client);
        if matches!(action, Action::Refresh) {
            return refresh_quota(&p, client, id.as_deref().ok_or("请选择豆包账号")?);
        }
        let _op = p
            .operation
            .try_lock()
            .map_err(|_| "豆包操作正在进行，请等待完成")?;
        match action {
            Action::Add => {
                let account = pool.add(name.as_deref().unwrap_or("豆包账号"))?;
                browser
                    .open(&account.id)
                    .map_err(|error| format!("账号已保存；{error}。请在账号卡的打开入口重试"))
            }
            Action::Stop => {
                browser.ensure_closed()?;
                *selected.lock().map_err(|_| "豆包状态锁异常")? = None;
                Ok(())
            }
            _ => {
                let id = id.ok_or("请选择豆包账号")?;
                let account = pool.account(&id)?;
                match action {
                    Action::Open => browser.open(&id),
                    Action::Verify => {
                        let (hash, nickname) = browser.verify(&id)?;
                        pool.verify(&id, &hash, &nickname)
                    }
                    Action::Use => {
                        if account.paused {
                            return Err("请先恢复此账号".into());
                        }
                        browser.open(&id)?;
                        let (hash, nickname) = browser.verify(&id)?;
                        pool.verify(&id, &hash, &nickname)?;
                        pool.select(&id)?;
                        *selected.lock().map_err(|_| "豆包状态锁异常")? = Some(id);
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

fn refresh_quota(p: &Doubao, client: Client, id: &str) -> Result<()> {
    let (pool, browser, _) = p.parts(client);
    let account = pool.account(id)?;
    if account.paused {
        return Err("请先恢复此账号".into());
    }
    let result = (|| {
        let (identity, name, quota) = browser.quota(id)?;
        if account.identity.as_deref() != Some(identity.as_str()) {
            return Err("额度查询身份与账号卡不一致，未保存数据".into());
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
                    for client in [Client::Web, Client::Native] {
                        let (metadata, browser, _) = pool.parts(client);
                        let opened = browser.opened()?;
                        let directory = metadata.directory()?;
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
