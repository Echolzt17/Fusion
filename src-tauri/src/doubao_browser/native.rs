use super::*;
use std::{
    fs::File,
    io::{BufRead, BufReader, Read, Write},
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle},
    },
    sync::mpsc,
    time::{Duration, Instant},
};
use windows::{
    core::{PCWSTR, PWSTR},
    Win32::{
        Foundation::{
            CloseHandle, LocalFree, SetHandleInformation, HANDLE, HANDLE_FLAG_INHERIT, HLOCAL,
            WAIT_OBJECT_0,
        },
        Security::{
            Authorization::{
                ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
            },
            SetFileSecurityW, DACL_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION,
            SECURITY_ATTRIBUTES,
        },
        System::{
            JobObjects::{
                AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
                SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
                JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            },
            Pipes::CreatePipe,
            Threading::{
                CreateProcessW, DeleteProcThreadAttributeList, InitializeProcThreadAttributeList,
                ResumeThread, TerminateProcess, UpdateProcThreadAttribute, WaitForSingleObject,
                CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT,
                EXTENDED_STARTUPINFO_PRESENT, LPPROC_THREAD_ATTRIBUTE_LIST, PROCESS_INFORMATION,
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST, STARTUPINFOEXW,
            },
        },
    },
};

fn wide(s: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain(Some(0)).collect()
}
pub(super) fn edge() -> Result<PathBuf> {
    for base in ["ProgramFiles(x86)", "ProgramFiles", "LOCALAPPDATA"] {
        if let Some(root) = std::env::var_os(base) {
            let p = PathBuf::from(root).join("Microsoft/Edge/Application/msedge.exe");
            if p.is_file() {
                return Ok(p);
            }
        }
    }
    Err("未找到 Microsoft Edge，请先安装官方 Edge 浏览器".into())
}
pub(super) fn private_directory(path: &Path) -> Result<()> {
    if path.exists() {
        super::reject_links_shallow(path)?;
    }
    std::fs::create_dir_all(path).map_err(|_| "无法创建豆包独立登录目录")?;
    // Protected DACL: full control for the owning Windows user and SYSTEM.
    let sddl = wide("D:P(A;OICI;FA;;;OW)(A;OICI;FA;;;SY)");
    let mut descriptor = Default::default();
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            PCWSTR(sddl.as_ptr()),
            SDDL_REVISION_1,
            &mut descriptor,
            None,
        )
        .map_err(|_| "无法准备豆包目录权限")?;
        let p = wide(path);
        let result = SetFileSecurityW(
            PCWSTR(p.as_ptr()),
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            descriptor,
        );
        let _ = LocalFree(Some(HLOCAL(descriptor.0)));
        result
            .ok()
            .map_err(|_| "无法限制豆包登录目录权限，未打开浏览器")?;
    }
    Ok(())
}
struct Owned(HANDLE);
unsafe impl Send for Owned {}
impl Drop for Owned {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}
fn pipe() -> Result<(File, File)> {
    let mut r = HANDLE::default();
    let mut w = HANDLE::default();
    let sa = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        bInheritHandle: true.into(),
        ..Default::default()
    };
    unsafe { CreatePipe(&mut r, &mut w, Some(&sa), 0) }
        .map_err(|_| "无法创建豆包浏览器私有管道")?;
    Ok(unsafe { (File::from_raw_handle(r.0), File::from_raw_handle(w.0)) })
}
fn quote(s: &std::ffi::OsStr) -> String {
    let s = s.to_string_lossy();
    let mut out = String::from("\"");
    let mut slashes = 0;
    for c in s.chars() {
        if c == '\\' {
            slashes += 1;
            continue;
        }
        if c == '"' {
            out.push_str(&"\\".repeat(slashes * 2 + 1));
        } else {
            out.push_str(&"\\".repeat(slashes));
        }
        slashes = 0;
        out.push(c);
    }
    out.push_str(&"\\".repeat(slashes * 2));
    out.push('"');
    out
}
pub(super) struct Session {
    _job: Owned,
    process: Owned,
    input: File,
    replies: mpsc::Receiver<Value>,
    next: u64,
    broken: bool,
    native_client: bool,
}
impl Session {
    pub(super) fn set_native(&mut self, native_client: bool) {
        self.native_client = native_client;
    }
    pub(super) fn launch(exe: &Path, profile: &Path, url: &str, headless: bool) -> Result<Self> {
        let job =
            Owned(unsafe { CreateJobObjectW(None, None) }.map_err(|_| "无法创建独立豆包进程组")?);
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        unsafe {
            SetInformationJobObject(
                job.0,
                JobObjectExtendedLimitInformation,
                (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                std::mem::size_of_val(&limits) as u32,
            )
        }
        .map_err(|_| "无法保护独立豆包进程组")?;
        let (child_in, input) = pipe()?;
        let (output, child_out) = pipe()?;
        unsafe {
            SetHandleInformation(
                HANDLE(input.as_raw_handle()),
                HANDLE_FLAG_INHERIT.0,
                Default::default(),
            )
            .map_err(|_| "无法保护浏览器管道")?;
            SetHandleInformation(
                HANDLE(output.as_raw_handle()),
                HANDLE_FLAG_INHERIT.0,
                Default::default(),
            )
            .map_err(|_| "无法保护浏览器管道")?;
        }
        let handles = [
            HANDLE(child_in.as_raw_handle()),
            HANDLE(child_out.as_raw_handle()),
        ];
        let mut size = 0;
        unsafe {
            let _ = InitializeProcThreadAttributeList(None, 1, None, &mut size);
        }
        let mut attributes = vec![0usize; size.div_ceil(std::mem::size_of::<usize>())];
        let list = LPPROC_THREAD_ATTRIBUTE_LIST(attributes.as_mut_ptr().cast());
        unsafe { InitializeProcThreadAttributeList(Some(list), 1, None, &mut size) }
            .map_err(|_| "无法初始化浏览器句柄保护")?;
        struct Attributes(LPPROC_THREAD_ATTRIBUTE_LIST);
        impl Drop for Attributes {
            fn drop(&mut self) {
                unsafe {
                    DeleteProcThreadAttributeList(self.0);
                }
            }
        }
        let _attributes = Attributes(list);
        unsafe {
            UpdateProcThreadAttribute(
                list,
                0,
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                Some(handles.as_ptr().cast()),
                std::mem::size_of_val(&handles),
                None,
                None,
            )
        }
        .map_err(|_| "无法限制浏览器继承句柄")?;
        let native_exe = exe
            .file_name()
            .is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case("Doubao.exe"));
        let args = [
            exe.as_os_str().to_os_string(),
            format!("--user-data-dir={}", profile.display()).into(),
            "--remote-debugging-pipe".into(),
            format!(
                "--remote-debugging-io-pipes={},{}",
                handles[0].0 as usize, handles[1].0 as usize
            )
            .into(),
            "--no-first-run".into(),
            "--no-default-browser-check".into(),
            "--disable-background-mode".into(),
            "--disable-extensions".into(),
            if headless {
                "--headless=new".into()
            } else {
                "--new-window".into()
            },
            url.into(),
        ];
        let command = args
            .iter()
            .filter(|s| {
                !native_exe
                    || (*s != std::ffi::OsStr::new("--disable-extensions")
                        && *s != std::ffi::OsStr::new("--new-window")
                        && *s != std::ffi::OsStr::new(url))
            })
            .map(|s| quote(s))
            .collect::<Vec<_>>()
            .join(" ");
        let mut command = wide(command);
        let mut startup = STARTUPINFOEXW::default();
        startup.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
        startup.lpAttributeList = list;
        let mut info = PROCESS_INFORMATION::default();
        let program = wide(exe);
        let mut environment = Vec::<u16>::new();
        for name in [
            "APPDATA",
            "LOCALAPPDATA",
            "PATH",
            "SystemRoot",
            "TEMP",
            "TMP",
            "USERPROFILE",
            "WINDIR",
        ] {
            let value = if native_exe
                && ["APPDATA", "LOCALAPPDATA", "USERPROFILE", "TEMP", "TMP"].contains(&name)
            {
                Some(profile.as_os_str().to_owned())
            } else {
                std::env::var_os(name)
            };
            if let Some(value) = value {
                environment.extend(std::ffi::OsString::from(format!("{name}=")).encode_wide());
                environment.extend(value.encode_wide());
                environment.push(0);
            }
        }
        environment.push(0);
        unsafe {
            CreateProcessW(
                PCWSTR(program.as_ptr()),
                Some(PWSTR(command.as_mut_ptr())),
                None,
                None,
                true,
                EXTENDED_STARTUPINFO_PRESENT
                    | CREATE_NO_WINDOW
                    | CREATE_UNICODE_ENVIRONMENT
                    | CREATE_SUSPENDED,
                Some(environment.as_ptr().cast()),
                None,
                &startup.StartupInfo,
                &mut info,
            )
        }
        .map_err(|_| "无法打开独立豆包浏览器")?;
        let process = Owned(info.hProcess);
        let _thread = Owned(info.hThread);
        if unsafe { AssignProcessToJobObject(job.0, process.0) }.is_err()
            || unsafe { ResumeThread(_thread.0) } == u32::MAX
        {
            unsafe {
                let _ = TerminateProcess(process.0, 1);
            }
            return Err("无法核验独立豆包进程组，未运行客户端".into());
        }
        drop(child_in);
        drop(child_out);
        let (tx, replies) = mpsc::sync_channel(16);
        std::thread::Builder::new()
            .name("doubao-browser-pipe".into())
            .spawn(move || {
                let mut reader = BufReader::new(output);
                loop {
                    let mut frame = Vec::new();
                    // Bound a CDP frame without reading unlimited data into memory.
                    let read = (&mut reader).take(128 * 1024 + 1).read_until(0, &mut frame);
                    if read.is_err()
                        || frame.is_empty()
                        || frame.len() > 128 * 1024
                        || frame.last() != Some(&0)
                    {
                        break;
                    }
                    frame.pop();
                    if let Ok(v) = serde_json::from_slice::<Value>(&frame) {
                        if v.get("id").is_some() && tx.try_send(v).is_err() {
                            break;
                        }
                    }
                }
            })
            .map_err(|_| "无法启动浏览器管道读取")?;
        Ok(Self {
            _job: job,
            process,
            input,
            replies,
            next: 0,
            broken: false,
            native_client: false,
        })
    }
    pub(super) fn exited(&self) -> bool {
        unsafe { WaitForSingleObject(self.process.0, 0) == WAIT_OBJECT_0 }
    }
    fn call(&mut self, method: &str, params: Value, session: Option<&str>) -> Result<Value> {
        if self.broken {
            return Err("豆包浏览器连接未恢复，请保存输入并关闭该窗口后重新打开".into());
        }
        self.next += 1;
        let id = self.next;
        let mut message = json!({"id":id,"method":method,"params":params});
        if let Some(session) = session {
            message["sessionId"] = session.into();
        }
        let mut bytes = serde_json::to_vec(&message).map_err(|_| "浏览器命令无效")?;
        bytes.push(0);
        if self.input.write_all(&bytes).is_err() {
            self.broken = true;
            return Err("豆包浏览器连接已关闭".into());
        }
        let until =
            Instant::now() + Duration::from_secs(if method == "Runtime.evaluate" { 20 } else { 8 });
        loop {
            let v = match self
                .replies
                .recv_timeout(until.saturating_duration_since(Instant::now()))
            {
                Ok(v) => v,
                Err(_) => {
                    self.broken = true;
                    return Err("豆包浏览器未及时响应，请保存输入并关闭该窗口后重新打开".into());
                }
            };
            if v["id"].as_u64() != Some(id) {
                continue;
            }
            if v.get("error").is_some() {
                return Err("豆包浏览器命令未完成，请重新检查窗口".into());
            }
            return Ok(v["result"].clone());
        }
    }
    fn target(&mut self) -> Result<String> {
        let until = Instant::now() + Duration::from_secs(5);
        loop {
            let v = self.call("Target.getTargets", json!({}), None)?;
            if let Some(id) = v["targetInfos"]
                .as_array()
                .and_then(|a| {
                    a.iter().find(|t| {
                        t["type"] == "page"
                            && t["url"].as_str().is_some_and(|u| {
                                u.starts_with("https://www.doubao.com/")
                                    || self.native_client && u.starts_with("doubao://doubao-chat/")
                            })
                    })
                })
                .and_then(|t| t["targetId"].as_str())
            {
                return Ok(id.into());
            }
            if Instant::now() >= until {
                return Err("请在此账号窗口打开豆包官方网页".into());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    fn wait_ready(&mut self, session: &str, origin: &str) -> Result<()> {
        let expression = format!(
            "location.origin==={} && document.readyState!=='loading'",
            serde_json::to_string(origin).map_err(|_| "网页地址无效")?
        );
        let until = Instant::now() + Duration::from_secs(20);
        loop {
            let result = self.call(
                "Runtime.evaluate",
                json!({"expression":expression,"returnByValue":true}),
                Some(session),
            );
            if matches!(&result,Ok(v) if v["result"]["value"]==true) {
                return Ok(());
            }
            if self.broken || Instant::now() >= until {
                return Err("官方网页尚未加载完成，请稍后检查登录".into());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    pub(super) fn activate(&mut self) -> Result<()> {
        let target = self.target()?;
        self.call("Target.activateTarget", json!({"targetId":target}), None)?;
        Ok(())
    }
    pub(super) fn identity(&mut self) -> Result<Value> {
        self.evaluate_official(super::IDENTITY_JS)
    }
    pub(super) fn evaluate_official(&mut self, expression: &str) -> Result<Value> {
        let target = self.target()?;
        let attached = self.call(
            "Target.attachToTarget",
            json!({"targetId":target,"flatten":true}),
            None,
        )?;
        let session = attached["sessionId"].as_str().ok_or("无法检查豆包网页")?;
        let origin = if self.native_client {
            "chrome://doubao-chat"
        } else {
            "https://www.doubao.com"
        };
        let expression = if self.native_client {
            expression
                .replace(
                    "location.origin!=='https://www.doubao.com'",
                    "!['https://www.doubao.com','chrome://doubao-chat'].includes(location.origin)",
                )
                .replace("fetch('/", "fetch('https://www.doubao.com/")
                .replace("credentials:'same-origin'", "credentials:'include'")
        } else {
            expression.into()
        };
        let result=self.wait_ready(session,origin).and_then(|_|self.call("Runtime.evaluate",json!({"expression":expression,"awaitPromise":true,"returnByValue":true,"timeout":18000}),Some(session)));
        let _ = self.call(
            "Target.detachFromTarget",
            json!({"sessionId":session}),
            None,
        );
        let v = result?;
        Ok(v["result"]["value"].clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn official_quota_script_projects_only_known_fields() {
        use std::{
            net::TcpListener,
            sync::{
                atomic::{AtomicBool, Ordering},
                Arc,
            },
        };
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let running = Arc::new(AtomicBool::new(true));
        let flag = running.clone();
        let worker = std::thread::spawn(move || {
            while flag.load(Ordering::SeqCst) {
                if let Ok((mut stream, _)) = listener.accept() {
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(1)));
                    let mut request = [0u8; 4096];
                    let n = stream.read(&mut request).unwrap_or(0);
                    let is_quota = String::from_utf8_lossy(&request[..n])
                        .starts_with("POST /alice/commerce/sale/subscription/quota/summary/");
                    let body = if is_quota {
                        r#"{"code":0,"data":{"quota_remaining_amount":"12.5 万","window_limit_section":{"usage_exhausted":false,"window_limit_groups":[{"feature_group_name":"高级功能","window_limits":[{"window_type":1,"used_percent":"25.5","used_amount":"255","total_amount":"1000","end_time":"1900000000"},{"window_type":2,"used_percent":null}]}]},"secret":"never-export-this","prompt":"never-export-chat"}}"#
                    } else {
                        "<!doctype html><title>Public fixture</title>"
                    };
                    let response=format!("HTTP/1.1 200 OK\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",if is_quota{"application/json"}else{"text/html"},body.len(),body);
                    let _ = stream.write_all(response.as_bytes());
                } else {
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
        });
        let dir = tempfile::tempdir().unwrap();
        let mut browser =
            Session::launch(&edge().unwrap(), dir.path(), "about:blank", true).unwrap();
        let result = (|| -> Result<()> {
            let created = browser.call(
                "Target.createTarget",
                json!({"url":format!("{origin}/")}),
                None,
            )?;
            let attached = browser.call(
                "Target.attachToTarget",
                json!({"targetId":created["targetId"],"flatten":true}),
                None,
            )?;
            let sid = attached["sessionId"]
                .as_str()
                .ok_or("missing fixture session")?;
            browser.wait_ready(sid, &origin)?;
            let value=browser.call("Runtime.evaluate",json!({"expression":super::super::QUOTA_JS.replace("https://www.doubao.com",&origin),"awaitPromise":true,"returnByValue":true,"timeout":6000}),Some(sid))?;
            let value = &value["result"]["value"];
            if value.to_string().contains("never-export") {
                return Err("quota projection leaked an unknown field".into());
            }
            let q = pool_core::doubao_pool::quota::project(value)?;
            if q.remaining.as_deref() != Some("12.5 万")
                || q.windows.len() != 2
                || q.windows[0].used_percent != Some(25.5)
                || q.windows[1].used_percent.is_some()
            {
                return Err("quota values or unknown semantics changed".into());
            }
            Ok(())
        })();
        let _ = browser.call("Browser.close", json!({}), None);
        let until = Instant::now() + Duration::from_secs(10);
        while !browser.exited() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(50));
        }
        running.store(false, Ordering::SeqCst);
        worker.join().unwrap();
        result.unwrap();
    }
    #[test]
    #[ignore = "Explicit installed Doubao probe; fresh temporary profile, no saved login or user requests"]
    fn installed_doubao_private_profile_probe() {
        let executable = PathBuf::from(
            std::env::var_os("FUSION_DOUBAO_PROBE_EXE").expect("explicit executable required"),
        );
        let dir = tempfile::tempdir().unwrap();
        private_directory(dir.path()).unwrap();
        let mut session = Session::launch(&executable, dir.path(), "about:blank", false).unwrap();
        let result = (|| -> Result<()> {
            if crate::doubao_native::discover()?.canonicalize().ok()
                != executable.canonicalize().ok()
            {
                return Err("discovery fingerprint mismatch".into());
            }
            let version = session.call("Browser.getVersion", json!({}), None)?;
            if !version["product"].is_string() {
                return Err("native browser version missing".into());
            }
            let targets = session.call("Target.getTargets", json!({}), None)?;
            let pages = targets["targetInfos"].as_array().ok_or("targets missing")?;
            let origins = pages
                .iter()
                .filter_map(|t| t["url"].as_str())
                .map(|url| {
                    let mut p = url.split('/');
                    format!("{}//{}", p.next().unwrap_or(""), p.nth(1).unwrap_or(""))
                })
                .collect::<Vec<_>>();
            println!(
                "Native probe product: {}; target origins: {:?}; temporary Local State exists: {}",
                version["product"],
                origins,
                dir.path().join("Local State").exists()
            );
            if !dir.path().join("Local State").exists() {
                return Err("temporary native profile was not established".into());
            }
            session.set_native(true);
            let target = session.target()?;
            let attached = session.call(
                "Target.attachToTarget",
                json!({"targetId":target,"flatten":true}),
                None,
            )?;
            let sid = attached["sessionId"]
                .as_str()
                .ok_or("missing inspection session")?;
            let metadata=session.call("Runtime.evaluate",json!({"expression":"({origin:location.origin,protocol:location.protocol,host:location.hostname,state:document.readyState})","returnByValue":true}),Some(sid))?;
            println!(
                "Native isolated document metadata: {}",
                metadata["result"]["value"]
            );
            if metadata["result"]["value"]["origin"] != "chrome://doubao-chat" {
                return Err("unexpected native origin".into());
            }
            if session.evaluate_official("location.origin")? != "chrome://doubao-chat" {
                return Err("native evaluation origin mismatch".into());
            }
            Ok(())
        })();
        if session.call("Browser.close", json!({}), None).is_err() {
            // Only this explicitly created temporary, headless fixture handle.
            unsafe {
                let _ = windows::Win32::System::Threading::TerminateProcess(session.process.0, 1);
            }
        }
        let until = Instant::now() + Duration::from_secs(10);
        while !session.exited() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(50));
        }
        if !session.exited() {
            unsafe {
                let _ = windows::Win32::System::JobObjects::TerminateJobObject(session._job.0, 1);
            }
            let until = Instant::now() + Duration::from_secs(5);
            while !session.exited() && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        assert!(session.exited());
        result.unwrap();
    }
    #[test]
    fn identity_probe_returns_only_hash_and_name_and_keeps_failed_login_unknown() {
        use std::{
            net::TcpListener,
            sync::{
                atomic::{AtomicBool, Ordering},
                Arc,
            },
        };
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let running = Arc::new(AtomicBool::new(true));
        let signed_in = Arc::new(AtomicBool::new(true));
        let (server_running, server_signed_in) = (running.clone(), signed_in.clone());
        let worker = std::thread::spawn(move || {
            while server_running.load(Ordering::SeqCst) {
                if let Ok((mut stream, _)) = listener.accept() {
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(1)));
                    let mut request = [0u8; 4096];
                    let n = stream.read(&mut request).unwrap_or(0);
                    let profile = String::from_utf8_lossy(&request[..n])
                        .starts_with("GET /passport/account/info/v2/?account_sdk_source=web&aid=497858&device_platform=web&sdk_version=2.2.11-doubao.0 ");
                    let body = if profile {
                        if server_signed_in.load(Ordering::SeqCst) {
                            r#"{"code":0,"data":{"device_id":"fake-device","user_id_str":"1234567890123456789","sec_user_id":"public-fixture-identity","name":"Fixture","cookie":"never-export"}}"#
                        } else {
                            r#"{"code":0,"data":{"device_id":"fake-device","user_id_str":"0","sec_user_id":"","name":"Anonymous device"}}"#
                        }
                    } else {
                        "<!doctype html><title>Public fixture</title>"
                    };
                    let response=format!("HTTP/1.1 200 OK\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",if profile{"application/json"}else{"text/html"},body.len(),body);
                    let _ = stream.write_all(response.as_bytes());
                } else {
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
        });
        let dir = tempfile::tempdir().unwrap();
        let mut browser =
            Session::launch(&edge().unwrap(), dir.path(), "about:blank", true).unwrap();
        let result = (|| -> Result<()> {
            let created = browser.call(
                "Target.createTarget",
                json!({"url":format!("{origin}/")}),
                None,
            )?;
            let attached = browser.call(
                "Target.attachToTarget",
                json!({"targetId":created["targetId"],"flatten":true}),
                None,
            )?;
            let session = attached["sessionId"].as_str().unwrap();
            browser.wait_ready(session, &origin)?;
            let script = super::super::IDENTITY_JS.replace("https://www.doubao.com", &origin);
            let request = json!({"expression":script,"awaitPromise":true,"returnByValue":true,"timeout":18000});
            let value = browser.call("Runtime.evaluate", request.clone(), Some(session))?;
            let value = &value["result"]["value"];
            if value["name"] != "Fixture"
                || value["identity"].as_str().map(str::len) != Some(64)
                || value.to_string().contains("public-fixture-identity")
                || value.to_string().contains("1234567890123456789")
                || value.to_string().contains("never-export")
            {
                return Err("临时站点身份投影未通过".into());
            }
            signed_in.store(false, Ordering::SeqCst);
            let value = browser.call("Runtime.evaluate", request, Some(session))?;
            if !value["result"]["value"].is_null() {
                return Err("未登录状态不应生成身份".into());
            }
            Ok(())
        })();
        let _ = browser.call("Browser.close", json!({}), None);
        let until = Instant::now() + Duration::from_secs(10);
        while !browser.exited() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(50));
        }
        running.store(false, Ordering::SeqCst);
        worker.join().unwrap();
        result.unwrap();
    }
    #[test]
    fn edge_pipe_uses_only_temporary_profile_and_no_tcp() {
        let dir = tempfile::tempdir().unwrap();
        private_directory(dir.path()).unwrap();
        let mut s = Session::launch(&edge().unwrap(), dir.path(), "about:blank", true).unwrap();
        let version = s.call("Browser.getVersion", json!({}), None).unwrap();
        assert!(version["product"].is_string());
        s.call("Browser.close", json!({}), None).unwrap();
        let until = Instant::now() + Duration::from_secs(10);
        while !s.exited() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(s.exited());
    }
    #[test]
    fn independent_edge_profiles_keep_only_their_own_fixture_cookies() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        let exe = edge().unwrap();
        let mut first = Session::launch(&exe, a.path(), "about:blank", true).unwrap();
        let mut second = Session::launch(&exe, b.path(), "about:blank", true).unwrap();
        let result = (|| -> Result<()> {
            first.call("Storage.setCookies",json!({"cookies":[{"name":"fusion_fixture","value":"public-A","domain":"example.test","path":"/","expires":4102444800u64}]}),None)?;
            second.call("Storage.setCookies",json!({"cookies":[{"name":"fusion_fixture","value":"public-B","domain":"example.test","path":"/","expires":4102444800u64}]}),None)?;
            for (session, expected) in [(&mut first, "public-A"), (&mut second, "public-B")] {
                let v = session.call("Storage.getCookies", json!({}), None)?;
                assert_eq!(
                    v["cookies"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .find(|c| c["name"] == "fusion_fixture")
                        .unwrap()["value"],
                    expected
                );
            }
            Ok(())
        })();
        for session in [&mut first, &mut second] {
            let _ = session.call("Browser.close", json!({}), None);
        }
        let until = Instant::now() + Duration::from_secs(10);
        while (!first.exited() || !second.exited()) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(50));
        }
        for session in [&mut first, &mut second] {
            if !session.exited() {
                unsafe {
                    let _ =
                        windows::Win32::System::JobObjects::TerminateJobObject(session._job.0, 1);
                }
            }
        }
        let until = Instant::now() + Duration::from_secs(5);
        while (!first.exited() || !second.exited()) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(first.exited() && second.exited());
        result.unwrap();
        assert!(!a.path().join("DevToolsActivePort").exists());
        assert!(!b.path().join("DevToolsActivePort").exists());
        let mut reopened = Session::launch(&exe, a.path(), "about:blank", true).unwrap();
        let v = reopened.call("Storage.getCookies", json!({}), None);
        let _ = reopened.call("Browser.close", json!({}), None);
        let until = Instant::now() + Duration::from_secs(10);
        while !reopened.exited() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(50));
        }
        let v = v.unwrap();
        assert_eq!(
            v["cookies"]
                .as_array()
                .unwrap()
                .iter()
                .find(|c| c["name"] == "fusion_fixture")
                .unwrap()["value"],
            "public-A"
        );
    }
}
