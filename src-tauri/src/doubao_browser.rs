//! Official pages in isolated Edge profiles. CDP uses inherited pipes, never TCP.
//! Chromium pipe switches: content/public/common/content_switches.cc (BSD-3-Clause).
use pool_core::{doubao_pool, Result};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

#[cfg(windows)]
mod native;
#[cfg(windows)]
use native::Session;

pub enum IdentityCheck {
    Verified { hash: String, name: String },
    SignedOut,
    Unavailable,
}

pub struct Browser {
    root: PathBuf,
    native_client: bool,
    #[cfg(windows)]
    sessions: Mutex<BTreeMap<String, Arc<Mutex<Session>>>>,
}
impl Browser {
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            native_client: false,
            #[cfg(windows)]
            sessions: Mutex::new(BTreeMap::new()),
        }
    }
    pub fn new_native(root: PathBuf) -> Self {
        let mut browser = Self::new(root);
        browser.native_client = true;
        browser
    }
    fn profile(&self, id: &str) -> Result<PathBuf> {
        if !doubao_pool::valid_id(id) {
            return Err("豆包账号编号无效".into());
        }
        Ok(self.root.join(id))
    }
    #[cfg(windows)]
    pub fn open(&self, id: &str) -> Result<()> {
        let mut sessions = self
            .sessions
            .try_lock()
            .map_err(|_| "豆包窗口正在处理，请稍后重试")?;
        sessions.retain(|_, s| s.try_lock().map_or(true, |s| !s.exited()));
        if let Some(session) = sessions.get(id).cloned() {
            drop(sessions);
            return session
                .try_lock()
                .map_err(|_| "此账号正在检查，请稍后重试")?
                .activate();
        }
        if sessions.len() >= 4 {
            return Err("最多同时打开 4 个豆包账号窗口，请先关闭不用的窗口".into());
        }
        let profile = self.profile(id)?;
        native::private_directory(&self.root)?;
        native::private_directory(&profile)?;
        let executable = if self.native_client {
            crate::doubao_native::discover()?
        } else {
            native::edge()?
        };
        let mut session = Session::launch(
            &executable,
            &profile,
            if self.native_client {
                "doubao://doubao-chat/"
            } else {
                "https://www.doubao.com/chat/"
            },
            false,
        )?;
        session.set_native(self.native_client);
        let session = Arc::new(Mutex::new(session));
        sessions.insert(id.into(), session.clone());
        drop(sessions);
        // Publish ownership before waiting: a slow startup must not disappear
        // from status or be killed by dropping its job on a readiness timeout.
        let result = session.lock().map_err(|_| "豆包会话锁异常")?.ready();
        result
    }
    #[cfg(windows)]
    pub fn verify(&self, id: &str) -> Result<IdentityCheck> {
        let sessions = self
            .sessions
            .try_lock()
            .map_err(|_| "豆包窗口正在处理，请稍后重试")?;
        let session = sessions
            .get(id)
            .cloned()
            .ok_or("请先打开此账号的官方客户端")?;
        drop(sessions);
        let mut s = session
            .try_lock()
            .map_err(|_| "此账号正在检查，请稍后重试")?;
        if s.exited() {
            return Err("豆包窗口已关闭，请重新打开后检查登录".into());
        }
        let value = s.identity()?;
        Ok(match value["status"].as_str() {
            Some("verified") => match value["identity"].as_str() {
                Some(hash) => IdentityCheck::Verified {
                    hash: hash.into(),
                    name: value["name"].as_str().unwrap_or("").into(),
                },
                None => IdentityCheck::Unavailable,
            },
            Some("signedOut") => IdentityCheck::SignedOut,
            _ => IdentityCheck::Unavailable,
        })
    }
    #[cfg(windows)]
    pub fn open_projects(&self, id: &str) -> Result<()> {
        let session = self.sessions.try_lock().map_err(|_| "豆包窗口正在处理，请稍后重试")?
            .get(id).cloned().ok_or("请先打开项目所属账号")?;
        let result = session.try_lock().map_err(|_| "豆包账号正在检查，请稍后重试")?.open_projects();
        result
    }
    #[cfg(not(windows))]
    pub fn open_projects(&self, _: &str) -> Result<()> {
        Err("豆包官方项目入口仅支持 Windows".into())
    }
    #[cfg(windows)]
    pub fn quota(
        &self,
        id: &str,
    ) -> Result<(String, String, pool_core::doubao_pool::quota::Snapshot)> {
        let sessions = self
            .sessions
            .try_lock()
            .map_err(|_| "豆包窗口正在处理，请稍后刷新额度")?;
        let session = sessions
            .get(id)
            .cloned()
            .ok_or("请先打开此账号的官方客户端，再刷新额度")?;
        drop(sessions);
        let mut session = session
            .try_lock()
            .map_err(|_| "此账号正在检查，请稍后刷新额度")?;
        if session.exited() {
            return Err("请重新打开此账号客户端后刷新额度".into());
        }
        let before = session.identity()?;
        let identity = before["identity"]
            .as_str()
            .ok_or("暂未核验豆包登录状态，未查询额度")?;
        let value = session.evaluate_official(QUOTA_JS)?;
        let after = session.identity()?;
        if after["identity"].as_str() != Some(identity) {
            return Err("查询期间未能确认原账号，未保存额度".into());
        }
        let snapshot = pool_core::doubao_pool::quota::project(&value)?;
        Ok((
            identity.into(),
            after["name"].as_str().unwrap_or("").into(),
            snapshot,
        ))
    }
    #[cfg(windows)]
    pub fn opened(&self) -> Result<Vec<String>> {
        let mut sessions = self
            .sessions
            .try_lock()
            .map_err(|_| "豆包窗口状态正在更新")?;
        sessions.retain(|_, s| s.try_lock().map_or(true, |s| !s.exited()));
        Ok(sessions.keys().cloned().collect())
    }
    pub fn ensure_closed(&self) -> Result<()> {
        if !self.opened()?.is_empty() {
            return Err(
                "请先在豆包窗口保存输入、等待生成结束并关闭窗口，再重试；Fusion 不会强关官方页面"
                    .into(),
            );
        }
        Ok(())
    }
    #[cfg(windows)]
    pub fn close_all_for_update(&self) -> Result<()> {
        let sessions = self.sessions.try_lock().map_err(|_| "豆包窗口正在处理，请稍后重试")?
            .values().cloned().collect::<Vec<_>>();
        for session in sessions {
            session.try_lock().map_err(|_| "豆包正在检查，请稍后重试关闭")?.close_for_update()?;
        }
        self.ensure_closed()
    }
    #[cfg(not(windows))]
    pub fn close_all_for_update(&self) -> Result<()> { self.ensure_closed() }
    pub fn remove_profile(&self, id: &str) -> Result<()> {
        if self.opened()?.iter().any(|a| a == id) {
            return Err("请先关闭此账号的全部豆包窗口，再移除账号".into());
        }
        let path = self.profile(id)?;
        if !path.exists() {
            return Ok(());
        }
        // Never follow a replacement junction outside the dedicated profile root.
        let root = self
            .root
            .canonicalize()
            .map_err(|_| "无法核验豆包数据目录")?;
        let target = path.canonicalize().map_err(|_| "无法核验豆包账号目录")?;
        if target.parent() != Some(root.as_path())
            || target.file_name() != Some(std::ffi::OsStr::new(id))
        {
            return Err("豆包账号目录位置变化，未删除任何文件".into());
        }
        reject_links(&path)?;
        std::fs::remove_dir_all(&path)
            .map_err(|_| "豆包登录目录仍被占用或无法移除，账号记录已保留，请关闭窗口后重试".into())
    }
    #[cfg(not(windows))]
    pub fn open(&self, _: &str) -> Result<()> {
        Err("豆包独立网页目前仅支持 Windows".into())
    }
    #[cfg(not(windows))]
    pub fn verify(&self, _: &str) -> Result<IdentityCheck> {
        Err("豆包独立网页目前仅支持 Windows".into())
    }
    #[cfg(not(windows))]
    pub fn quota(
        &self,
        _: &str,
    ) -> Result<(String, String, pool_core::doubao_pool::quota::Snapshot)> {
        Err("豆包独立网页目前仅支持 Windows".into())
    }
    #[cfg(not(windows))]
    pub fn opened(&self) -> Result<Vec<String>> {
        Ok(vec![])
    }
}
fn reject_links(path: &Path) -> Result<()> {
    let m = std::fs::symlink_metadata(path).map_err(|_| "无法核验豆包目录")?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if m.file_attributes() & 0x400 != 0 {
            return Err("豆包目录包含重解析链接，未删除文件".into());
        }
    }
    if m.is_symlink() {
        return Err("豆包目录包含链接，未删除文件".into());
    }
    if m.is_dir() {
        for entry in std::fs::read_dir(path).map_err(|_| "无法读取豆包目录")? {
            reject_links(&entry.map_err(|_| "无法核验豆包目录")?.path())?;
        }
    }
    Ok(())
}
fn reject_links_shallow(path: &Path) -> Result<()> {
    let m = std::fs::symlink_metadata(path).map_err(|_| "无法核验豆包目录")?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if m.file_attributes() & 0x400 != 0 {
            return Err("豆包目录包含重解析链接，未打开浏览器".into());
        }
    }
    if m.is_symlink() || !m.is_dir() {
        return Err("豆包目录位置无效".into());
    }
    Ok(())
}

// Doubao 2.38.20's own desktop login check. Resources 7232 and 7920 use
// the callback result's isOK, data.isLogin and data.userId. Only the derived
// account hash and display name leave the verified official page.
const NATIVE_IDENTITY_JS: &str = r#"(async()=>{
 const unavailable={status:'unavailable'};
 if(location.origin!=='chrome://doubao-chat')return unavailable;
 let timer;
 try{
  const account=window.neotix?.account;
  if(typeof account?.getLoginUser!=='function')return unavailable;
  const reply=await Promise.race([
   account.getLoginUser(),
   new Promise(resolve=>{timer=setTimeout(resolve,2500);})
  ]);
  if(reply?.isOK!==true)return unavailable;
  const user=reply.data;
  if(user?.isLogin===false)return {status:'signedOut'};
  if(user?.isLogin!==true)return unavailable;
  const id=user.userId;
  if(!(typeof id==='string'&&/^[1-9][0-9]{0,39}$/.test(id)||Number.isSafeInteger(id)&&id>0))return unavailable;
  const hash=await crypto.subtle.digest('SHA-256',new TextEncoder().encode('fusion-doubao-v1:'+String(id)));
  const name=typeof user.userName==='string'?user.userName:user.nickName;
  return {status:'verified',identity:Array.from(new Uint8Array(hash),x=>x.toString(16).padStart(2,'0')).join(''),name:typeof name==='string'?name.slice(0,60):''};
 }catch{return unavailable;}finally{clearTimeout(timer);}
})()"#;

// Runs only in the official top-level origin. No cookies, prompts or chat data
// are returned. Unknown responses remain unknown, never guessed as signed in.
// Endpoint and signed-in predicate checked against installed 2.38.20 public
// biz.pak resource 7212 (account SDK); no client credential files are accessed.
const IDENTITY_JS: &str = r#"(async()=>{
 const unavailable={status:'unavailable'};
 if(location.origin!=='https://www.doubao.com')return unavailable;
 try {
  const r=await fetch('/passport/account/info/v2/?account_sdk_source=web&aid=497858&device_platform=web&sdk_version=2.2.11-doubao.0',{credentials:'same-origin',cache:'no-store',redirect:'error',signal:AbortSignal.timeout(5000)});
  if(!r.ok||!r.body)return unavailable;
  const reader=r.body.getReader(),decoder=new TextDecoder();let text='',size=0;
  for(;;){const {done,value}=await reader.read();if(done)break;size+=value.byteLength;if(size>1048576){void reader.cancel();return unavailable;}text+=decoder.decode(value,{stream:true});}text+=decoder.decode();
  const userId=id=>typeof id==='string'&&/^[1-9][0-9]{0,39}$/.test(id)||Number.isSafeInteger(id)&&id>0;
  const absent=v=>v==null||v===''||v===0||v==='0';
  let d=JSON.parse(text), leaf;
  for(let i=0;i<5&&d&&typeof d==='object'&&!Array.isArray(d);i++,d=d.data){
   if(d.code!==0&&d.code!==undefined)return unavailable;
   leaf=d;
   const id=userId(d.user_id_str)?d.user_id_str:d.user_id;
   if(!userId(id)||typeof d.sec_user_id!=='string'||!d.sec_user_id.trim())continue;
   const hash=await crypto.subtle.digest('SHA-256',new TextEncoder().encode('fusion-doubao-v1:'+String(id)));
   return {status:'verified',identity:Array.from(new Uint8Array(hash),x=>x.toString(16).padStart(2,'0')).join(''),name:typeof d.name==='string'?d.name.slice(0,60):''};
  }
  if(leaf&&(typeof leaf.device_id==='string'&&leaf.device_id.trim()||Number.isSafeInteger(leaf.device_id)&&leaf.device_id>0)
     && absent(leaf.user_id_str)&&absent(leaf.user_id)&&absent(leaf.sec_user_id))return {status:'signedOut'};
  return unavailable;
 }catch{return unavailable;}
})()"#;

// Public official web SDK: membership quota summary, product_line=membership.
// Query only: never purchases, redeems, shares chats or changes subscriptions.
const QUOTA_JS: &str = r#"(async()=>{
 if(location.origin!=='https://www.doubao.com')return null;
 try{
  const r=await fetch('/alice/commerce/sale/subscription/quota/summary/',{method:'POST',credentials:'same-origin',redirect:'error',headers:{'Content-Type':'application/json'},body:JSON.stringify({product_line:'membership'}),signal:AbortSignal.timeout(5000)});
  if(!r.ok||!r.body)return null;
  const reader=r.body.getReader(),decoder=new TextDecoder();let text='',size=0;
  for(;;){const {done,value}=await reader.read();if(done)break;size+=value.byteLength;if(size>1048576){void reader.cancel();return null;}text+=decoder.decode(value,{stream:true});}text+=decoder.decode();
  const p=JSON.parse(text);if(p.code!==0&&p.code!==undefined)return null;const d=p.data;if(!d||typeof d!=='object')return null;
  const display=v=>typeof v==='string'&&v.length<=64?v:typeof v==='number'&&Number.isFinite(v)?String(v):null;
  const numeric=v=>(typeof v==='number'||typeof v==='string'&&v.trim()!=='')&&Number.isFinite(Number(v))?Number(v):null;
  const sections=[['personal',d.window_limit_section],['enterprise',d.enterprise_window_limit_section],['package',d.quota_package_section],['incentive',d.incentive_quota_section]];
  const windows=[];let recognized=Object.hasOwn(d,'quota_remaining_amount');
  for(const [section,data]of sections){if(!data||!Array.isArray(data.window_limit_groups))continue;recognized=true;
   for(const group of data.window_limit_groups.slice(0,64)){if(!Array.isArray(group.window_limits))continue;
    for(const w of group.window_limits.slice(0,64)){const kind=numeric(w.window_type);if(![1,2,3,4].includes(kind))continue;if(windows.length>=64)return null;
     const exempt=kind===1&&w.exemption?.active===true;
     windows.push({section,group:typeof group.feature_group_name==='string'?group.feature_group_name.slice(0,80):'',windowType:kind,usedPercent:numeric(w.used_percent),lessThanOnePercent:w.less_than_one_percent===true,usedAmount:display(w.used_amount),totalAmount:display(w.total_amount),resetAt:numeric(exempt?w.exemption.end_time:w.end_time),exhausted:data.usage_exhausted===true||w.exhausted===true,unlimited:exempt||w.unlimited===true});
    }
   }
  }
  return {recognized,remaining:display(d.quota_remaining_amount),windows};
 }catch{return null;}
})()"#;

// Explicit debug diagnostic: only response shapes leave the isolated page.
#[cfg(all(debug_assertions, windows))]
pub fn inspect_protocol() -> Result<()> {
    use std::time::Duration;
    let temporary = tempfile::Builder::new()
        .prefix("fusion-doubao-live-protocol-")
        .tempdir()
        .map_err(|_| "无法创建隔离检查目录")?;
    let browser = Browser::new_native(temporary.path().join("profiles"));
    let id = uuid::Uuid::new_v4().to_string();
    browser.open(&id)?;
    let session = browser
        .sessions
        .lock()
        .map_err(|_| "窗口锁异常")?
        .get(&id)
        .cloned()
        .ok_or("隔离窗口未建立")?;
    session
        .lock()
        .map_err(|_| "窗口锁异常")?
        .evaluate_official(SCHEMA_OBSERVER_JS)?;
    println!("ISOLATED_NATIVE_WINDOW_READY: 请在新打开的豆包隔离窗口自行登录，打开「我的项目列表」和一个已有的纯文本聊天。无需发送新消息；完成后请退出此隔离实例。");
    let mut last = String::new();
    let mut quota_checked = false;
    let mut last_login = String::new();
    loop {
        std::thread::sleep(Duration::from_secs(2));
        let mut session = session.lock().map_err(|_| "窗口锁异常")?;
        if session.exited() {
            break;
        }
        // Login can replace the renderer document. The observer belongs to
        // that document, so reinstall the idempotent hook after navigation.
        // Never navigate or resend a user message to recover observation.
        let _ = session.evaluate_official(SCHEMA_OBSERVER_JS);
        let login = session.identity().ok()
            .and_then(|v| v["status"].as_str().map(str::to_owned))
            .unwrap_or_else(|| "unavailable".into());
        if login != last_login {
            println!("LOGIN_CHECK: {login}");
            last_login.clone_from(&login);
        }
        if !quota_checked && login == "verified" {
            println!("LOGIN_VERIFIED: 已确认隔离窗口登录，未导出凭据或账号身份。");
            let script=format!("(async()=>{{const q=await {QUOTA_JS};return {{recognized:q?.recognized===true,windows:Array.isArray(q?.windows)?q.windows.length:0}};}})()");
            if let Ok(v) = session.evaluate_official(&script) {
                println!("QUOTA_PROJECTION: {}", v);
            }
            quota_checked = true;
        }
        if let Ok(v) = session.evaluate_official("window.__fusionProtocolShapeV1?.items||[]") {
            let encoded = v.to_string();
            if encoded != last {
                println!("SCHEMA_ONLY: {encoded}");
                last = encoded;
            }
        }
    }
    println!("ISOLATED_NATIVE_WINDOW_CLOSED: 临时登录目录即将清理。");
    Ok(())
}
#[cfg(all(debug_assertions, windows))]
const SCHEMA_OBSERVER_JS: &str = r#"(()=>{
 if(!['https://www.doubao.com','chrome://doubao-chat'].includes(location.origin))return false;
 if(window.__fusionProtocolShapeV1)return true;
 const state={items:[]};Object.defineProperty(window,'__fusionProtocolShapeV1',{value:state});
 const allowed=path=>/^\/(alice\/commerce\/sale\/subscription\/quota\/summary\/|alice\/message\/list(?:\/v2)?|im\/message\/chain_by_block|im\/thread\/list|im\/thread\/info|im\/project\/list)\/?$/.test(path);
 const sendRoute=path=>/^\/(chat\/completion|samantha\/chat\/completion|chat\/async\/chunk_stream|im\/conversation\/create|im\/message\/send_rate_limit)\/?$/.test(path);
 const trusted=url=>['https://www.doubao.com','chrome://doubao-chat','doubao://doubao-chat'].includes(url.origin) || url.protocol==='doubao:'&&url.hostname==='doubao-chat';
 const shape=(v,depth=0)=>{if(v===null)return 'null';if(Array.isArray(v))return {type:'array',sample:v.length&&depth<5?shape(v[0],depth+1):null};if(typeof v!=='object')return typeof v;if(depth>=4)return 'object';const out={};for(const k of Object.keys(v).slice(0,20)){if(/token|cookie|auth|secret|password/i.test(k)){out['redacted-field']='redacted';continue;}if(!/^[a-zA-Z_][a-zA-Z0-9_]{0,70}$/.test(k))continue;out[k]=shape(v[k],depth+1);}return out;};
 const record=item=>{if(state.items.length<20&&JSON.stringify(item).length<=16000&&JSON.stringify(state.items).length+JSON.stringify(item).length<=60000&&!state.items.some(i=>JSON.stringify(i)===JSON.stringify(item)))state.items.push(item);};
 const save=(path,status,value)=>{const code=typeof value?.code==='number'?value.code:null;record({path,status,code,schema:shape(value)});};
 const original=window.fetch;
 window.fetch=async function(...args){
  const response=await Reflect.apply(original,this,args);
  try{
   const url=new URL(args[0] instanceof Request?args[0].url:String(args[0]),location.href),path=url.pathname;
   if(!trusted(url))return response;
   if(sendRoute(path)){record({path,status:response.status,stream:response.headers.get('content-type')?.startsWith('text/event-stream')===true});return response;}
   if(allowed(path)){const clone=response.clone();void(async()=>{const reader=clone.body?.getReader();if(!reader)return;let size=0,text='';const decoder=new TextDecoder();for(;;){const r=await reader.read();if(r.done)break;size+=r.value.length;if(size>1048576){void reader.cancel();return;}text+=decoder.decode(r.value,{stream:true});}text+=decoder.decode();try{save(path,response.status,JSON.parse(text));}catch{}})().catch(()=>{});}
  }catch{}
  return response;
 };
 const open=XMLHttpRequest.prototype.open;
 XMLHttpRequest.prototype.open=function(method,value,...rest){
  const url=new URL(String(value),location.href),path=url.pathname;
  if(trusted(url)&&sendRoute(path)){
   const observe=()=>{if(this.readyState===2)record({path,status:this.status,stream:this.getResponseHeader('content-type')?.startsWith('text/event-stream')===true});};
   this.addEventListener('readystatechange',observe);
   this.addEventListener('loadend',()=>this.removeEventListener('readystatechange',observe),{once:true});
  }else if(trusted(url)&&allowed(path))this.addEventListener('load',()=>{try{if(this.responseType==='json')save(path,this.status,this.response);else if((this.responseType===''||this.responseType==='text')&&this.responseText.length<=1048576)save(path,this.status,JSON.parse(this.responseText));}catch{}},{once:true});
  return Reflect.apply(open,this,[method,value,...rest]);
 };
 return true;
})()"#;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn profile_removal_is_confined_to_own_uuid_directory() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("profiles");
        let b = Browser::new(root.clone());
        assert!(b.profile("../outside").is_err());
        let id = uuid::Uuid::new_v4().to_string();
        let p = b.profile(&id).unwrap();
        std::fs::create_dir_all(&p).unwrap();
        std::fs::write(p.join("fake-session"), "public-fixture").unwrap();
        let untouched = dir.path().join("untouched");
        std::fs::write(&untouched, "keep").unwrap();
        b.remove_profile(&id).unwrap();
        assert!(untouched.exists());
        assert!(!p.exists());
    }
}
