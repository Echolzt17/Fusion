//! Dedicated account-pool transport. Node credentials never enter desktop DTOs.
mod business;
mod parse;
mod persistence;
mod policy;
mod types;

use crate::{storage::Store, upstream_http::UpstreamHttp, vault::Vault, Result};
use futures_util::{stream, StreamExt};
pub use parse::{infer_region, parse_subscription};
use persistence::{Index, Persistence, SnapshotIssue, SubscriptionRecord};
use serde_json::json;
use std::{
    collections::BTreeSet,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex, Weak,
    },
    time::Duration,
};
use tokio::sync::{OwnedRwLockReadGuard, RwLock};
use tokio_util::sync::CancellationToken;
pub use types::*;
pub use business::{BusinessHealth, BusinessOutcome, BusinessSample, RouteAction};

pub trait KernelBackend: Send + Sync {
    fn start(&self, config: &str) -> Result<KernelEndpoint>;
    fn stop(&self) -> Result<()>;
    fn running(&self) -> bool;
}
#[derive(Clone)]
pub struct KernelEndpoint {
    pub proxy_url: String,
    pub controller_url: String,
    pub instance_id: String,
}
#[derive(Clone)]
struct Runtime {
    endpoint: KernelEndpoint,
    password: String,
    secret: String,
}
struct State {
    index: Index,
    snapshot: Option<Snapshot>,
    runtime: Option<Runtime>,
    phase: String,
    error: Option<String>,
    pending_update: bool,
    last_switch_reason: Option<String>,
    probe_due: BTreeSet<String>,
    last_automatic: Option<BusinessSample>,
    restart_used: bool,
    restart_failed: bool,
    last_refresh_attempt: i64,
}

pub struct Network {
    persistence: Persistence,
    kernel: Arc<dyn KernelBackend>,
    state: Mutex<State>,
    routes: Arc<RwLock<()>>,
    lifecycle: tokio::sync::Mutex<()>,
    runtime_generation: AtomicUsize,
    mutation: tokio::sync::Mutex<()>,
    checks: tokio::sync::Mutex<()>,
    active: AtomicUsize,
    checking: AtomicBool,
    manual_completed: AtomicUsize,
    manual_total: AtomicUsize,
    refreshing: AtomicBool,
    stopping: AtomicBool,
    background: AtomicBool,
    system_http: UpstreamHttp,
    controller: reqwest::Client,
    wake_checks: tokio::sync::Notify,
    checks_paused: AtomicUsize,
    // Lifecycle pauses cancel all probes. The UI may only cancel its own batch.
    check_cancel: Mutex<CancellationToken>,
    manual_check_cancel: Mutex<Option<CancellationToken>>,
    probe_slots: tokio::sync::Semaphore,
    probe_locks: Mutex<std::collections::BTreeMap<String, Arc<NodeProbe>>>,
}
#[derive(Default)]
struct NodeProbe {
    lock: tokio::sync::Mutex<()>,
    generation: AtomicUsize,
}

// Every attempt and response body of one logical operation retain this lease.
// Dropping it is the only way to release a generation for replacement/stop.
pub struct RouteLease {
    network: Weak<Network>,
    node_id: String,
    reported: AtomicBool,
    _guard: OwnedRwLockReadGuard<()>,
}
impl Drop for RouteLease {
    fn drop(&mut self) {
        if let Some(network) = self.network.upgrade() {
            network.active.fetch_sub(1, Ordering::SeqCst);
        }
    }
}
pub struct ManagedRoute {
    pub proxy_url: String,
    pub username: String,
    pub password: String,
    pub cache_key: String,
    pub lease: RouteLease,
}

impl Network {
    pub fn new(
        store: Arc<Store>,
        vault: Arc<dyn Vault>,
        directory: PathBuf,
        kernel: Arc<dyn KernelBackend>,
    ) -> Result<Arc<Self>> {
        let persistence = Persistence::new(store, vault, directory);
        let (index, snapshot) = persistence.load()?;
        let last_refresh_attempt = snapshot.as_ref().map_or(0, |s| s.updated_at);
        let controller = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(12))
            .build()
            .map_err(|_| "节点检查客户端初始化失败")?;
        Ok(Arc::new(Self {
            persistence,
            kernel,
            state: Mutex::new(State {
                index,
                snapshot,
                runtime: None,
                phase: "idle".into(),
                error: None,
                pending_update: false,
                last_switch_reason: None,
                probe_due: BTreeSet::new(),
                last_automatic: None,
                restart_used: false,
                restart_failed: false,
                last_refresh_attempt,
            }),
            routes: Arc::new(RwLock::new(())),
            lifecycle: tokio::sync::Mutex::new(()),
            runtime_generation: AtomicUsize::new(0),
            mutation: tokio::sync::Mutex::new(()),
            checks: tokio::sync::Mutex::new(()),
            active: AtomicUsize::new(0),
            checking: AtomicBool::new(false),
            manual_completed: AtomicUsize::new(0),
            manual_total: AtomicUsize::new(0),
            refreshing: AtomicBool::new(false),
            stopping: AtomicBool::new(false),
            background: AtomicBool::new(false),
            system_http: UpstreamHttp::new()?,
            controller,
            wake_checks: tokio::sync::Notify::new(),
            checks_paused: AtomicUsize::new(0),
            check_cancel: Mutex::new(CancellationToken::new()),
            manual_check_cancel: Mutex::new(None),
            probe_slots: tokio::sync::Semaphore::new(4),
            probe_locks: Mutex::new(std::collections::BTreeMap::new()),
        }))
    }
    pub fn status(&self) -> Result<NetworkStatus> {
        let state = self.state.lock().map_err(|_| "专用网络状态不可用")?;
        let settings = &state.index.settings;
        let nodes = state
            .snapshot
            .as_ref()
            .map(|s| s.nodes.as_slice())
            .unwrap_or(&[]);
        let at = crate::now();
        let selected = state.index.subscriptions.iter()
            .find(|entry| Some(&entry.id) == state.index.selected_subscription_id.as_ref());
        let issue = selected.and_then(|entry| entry.snapshot_issue.as_ref());
        Ok(NetworkStatus {
            last_automatic: state.last_automatic,
            manual_check: self.checking.load(Ordering::SeqCst).then(|| CheckProgress {
                completed: self.manual_completed.load(Ordering::SeqCst),
                total: self.manual_total.load(Ordering::SeqCst),
            }),
            selected_subscription_id: state.index.selected_subscription_id.clone(),
            subscriptions: state.index.subscriptions.iter().map(|entry| SubscriptionView {
                id: entry.id.clone(), name: entry.name.clone(), kind: entry.kind.clone(), node_count: entry.node_count, updated_at: entry.updated_at,
                error: entry.snapshot_issue.as_ref().map(|issue| issue.message().to_owned()),
                requires_upgrade: matches!(entry.snapshot_issue, Some(SnapshotIssue::NewerVersion)),
            }).collect(),
            settings: settings.clone(), kernel_running: self.kernel.running(), current_node_id: state.index.current_node_id.clone(),
            nodes: nodes.iter().map(|node| {
                let health = state.index.health.get(&node.id).cloned().unwrap_or_default();
                NodeView { id: node.id.clone(), name: node.name.clone(), region: policy::region(node, settings).into(), inferred_region: node.region.clone(), protocol: node.protocol.clone(),
                    health: health.status(at).into(), delay_ms: health.latency_ms, last_checked_at: health.checked_at, cooldown_until: health.cooldown_until,
                    failure_count: health.consecutive_failures, excluded: settings.excluded_node_ids.contains(&node.id), business_successes: health.business_successes, business_failures: health.business_failures,
                    last_business: health.business.last, last_completed_at: health.business.completed_at,
                    prefer_backup_until: health.business.prefer_backup_until.filter(|_| health.business.prefer_backup(at)),
                    recheck_pending: state.probe_due.contains(&node.id) }
            }).collect(),
            subscription_name: selected.map(|entry| entry.name.clone()), subscription_updated_at: selected.map(|entry| entry.updated_at),
            subscription_kind: selected.map(|entry| entry.kind.clone()), pending_update: state.pending_update,
            phase: if self.refreshing.load(Ordering::SeqCst) { "refreshing".into() } else if self.checking.load(Ordering::SeqCst) { "checking".into() } else if issue.is_some() { "failed".into() } else { state.phase.clone() },
            error: state.error.clone().or_else(|| issue.map(|issue| issue.message().to_owned())), last_switch_reason: state.last_switch_reason.clone(), active_requests: self.active.load(Ordering::SeqCst),
            skipped_nodes: state.snapshot.as_ref().map_or(0, |s| s.excluded),
            import_warnings: state.snapshot.as_ref().filter(|s| s.excluded > 0).map(|s| vec![format!("已跳过 {} 个不支持、重复或配置不安全的节点；仅导入独立节点，不加载订阅规则、脚本或链式依赖。", s.excluded)]).unwrap_or_default(),
        })
    }
    pub async fn acquire(self: &Arc<Self>) -> Result<Option<ManagedRoute>> {
        self.acquire_pool()
            .await
            .map(|(route, _system_lease)| route)
    }
    pub async fn acquire_pool(
        self: &Arc<Self>,
    ) -> Result<(Option<ManagedRoute>, Option<RouteLease>)> {
        let guard = self.routes.clone().read_owned().await;
        if self.stopping.load(Ordering::SeqCst) {
            return Err("专用网络正在关闭，未发送请求".into());
        }
        {
            let state = self.state.lock().map_err(|_| "专用网络状态不可用")?;
            if state.index.settings.enabled && state.snapshot.is_none() {
                return Err("当前内置代理订阅不可用；请修复订阅、选用其他订阅或手动改用自动选路".into());
            }
            if !state.index.settings.enabled {
                self.active.fetch_add(1, Ordering::SeqCst);
                return Ok((
                    None,
                    Some(RouteLease {
                        network: Arc::downgrade(self),
                        node_id: String::new(),
                        reported: AtomicBool::new(false),
                        _guard: guard,
                    }),
                ));
            }
        }
        let runtime = self.ensure_runtime().await?;
        // An unfinished background sweep must not pin new traffic forever.
        // Probe one alternative, then recheck policy before granting a lease.
        let backup = {
            let state = self.state.lock().map_err(|_| "专用网络状态不可用")?;
            policy::pending_backup(&state, crate::now())
        };
        if let Some(id) = backup {
            let cancel = self.check_cancel.lock().map_err(|_| "节点检查状态不可用")?.clone();
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err("节点健康复核已暂停，未发送请求".into()),
                _ = self.probe(&runtime, &id) => {}
            }
        }
        let mut selected = {
            let mut state = self.state.lock().map_err(|_| "专用网络状态不可用")?;
            self.choose(&mut state, "原节点不可用，已选择后续请求节点")?
                .ok_or("所选地区或节点当前不可用；已阻止改走系统代理或直连")?
        };
        for attempt in 0..3 {
            let needs_check = {
                let state = self.state.lock().map_err(|_| "专用网络状态不可用")?;
                state.probe_due.contains(&selected)
                    || !state.index.health.get(&selected).is_some_and(|h| h.recently_passed(crate::now()))
            };
            if !needs_check {
                break;
            }
            let cancellation = self
                .check_cancel
                .lock()
                .map_err(|_| "节点检查状态不可用")?
                .clone();
            let delay = tokio::select! {
                biased;
                _ = cancellation.cancelled() => {
                    if self.stopping.load(Ordering::SeqCst) {
                        return Err("专用网络正在关闭，未发送请求".into());
                    }
                    return Err("节点健康复核已暂停，未发送请求".into());
                }
                delay = self.probe(&runtime, &selected) => delay,
            };
            let mut state = self.state.lock().map_err(|_| "专用网络状态不可用")?;
            if delay.is_some() {
                break;
            }
            let next = self.choose(&mut state, "节点连续三轮探测失败，已选择后续请求节点")?;
            if next.as_deref() == Some(&selected) || attempt == 2 {
                return Err("节点本轮健康复核失败，业务尚未发送；连续三轮失败后才切换".into());
            }
            selected = next.ok_or("所选范围暂无健康节点，业务尚未发送")?;
        }
        self.active.fetch_add(1, Ordering::SeqCst);
        Ok((
            Some(ManagedRoute {
                proxy_url: runtime.endpoint.proxy_url.clone(),
                username: username(&selected),
                password: runtime.password,
                cache_key: format!("{}:{selected}", runtime.endpoint.instance_id),
                lease: RouteLease {
                    network: Arc::downgrade(self),
                    node_id: selected,
                    reported: AtomicBool::new(false),
                    _guard: guard,
                },
            }),
            None,
        ))
    }
    fn choose(&self, state: &mut State, reason: &str) -> Result<Option<String>> {
        let nodes = state
            .snapshot
            .as_ref()
            .map(|s| s.nodes.as_slice())
            .unwrap_or(&[]);
        let selected = policy::select_node(
            nodes,
            &state.index.settings,
            &state.index.health,
            state.index.current_node_id.as_deref(),
            crate::now(),
        );
        if selected != state.index.current_node_id {
            let reason = if selected.as_ref().and_then(|id| state.index.health.get(id))
                    .is_some_and(|h| h.recently_passed(crate::now()))
                && state.index.settings.mode == SelectionMode::Auto
                && state.index.current_node_id.as_ref().and_then(|id| state.index.health.get(id))
                    .is_some_and(|h| h.business.prefer_backup(crate::now()))
            {
                "原节点多次出现 Codex 传输故障，后续请求改用通过基础检测的备用节点"
            } else if selected.is_none() {
                "所选范围暂无可用节点，等待复核"
            } else {
                reason
            };
            state.index.current_node_id = selected.clone();
            state.last_switch_reason = Some(reason.into());
            self.persistence.save_index(&state.index)?;
        }
        Ok(selected)
    }
    async fn ensure_runtime(self: &Arc<Self>) -> Result<Runtime> {
        // Complete registration even if an individual request is cancelled
        // while the desktop backend is starting its child process.
        let network = self.clone();
        let generation = self.runtime_generation.load(Ordering::SeqCst);
        tokio::spawn(async move { network.ensure_runtime_inner(generation).await })
            .await
            .map_err(|_| "专用内核启动任务异常")?
    }
    async fn ensure_runtime_inner(self: &Arc<Self>, generation: usize) -> Result<Runtime> {
        let _lifecycle = self.lifecycle.lock().await;
        if generation != self.runtime_generation.load(Ordering::SeqCst)
            || self.stopping.load(Ordering::SeqCst)
        {
            return Err("专用内核启动已失效，未发送请求".into());
        }
        {
            let state = self.state.lock().map_err(|_| "专用网络状态不可用")?;
            if let Some(runtime) = &state.runtime {
                if self.kernel.running() {
                    return Ok(runtime.clone());
                }
            }
        }
        {
            let mut state = self.state.lock().map_err(|_| "专用网络状态不可用")?;
            if state.restart_failed {
                return Err("专用内核启动失败或再次退出，请点击重试；业务不会自动重放".into());
            }
            if state.runtime.is_some() {
                if state.restart_used {
                    state.phase = "failed".into();
                    state.error = Some("专用内核再次退出，请点击重试；业务不会自动重放".into());
                    return Err(state.error.clone().unwrap_or_default());
                }
                state.restart_used = true;
            }
        }
        let password = uuid::Uuid::new_v4().to_string();
        let secret = uuid::Uuid::new_v4().to_string();
        let config = {
            let mut state = self.state.lock().map_err(|_| "专用网络状态不可用")?;
            let snapshot = state.snapshot.as_ref().ok_or("请先导入订阅")?;
            let proxies: Vec<_> = snapshot
                .nodes
                .iter()
                .map(StoredNode::proxy_config)
                .collect();
            let users: Vec<_> = snapshot
                .nodes
                .iter()
                .map(|n| json!({"username":username(&n.id),"password":password}))
                .collect();
            let mut rules: Vec<String> = snapshot
                .nodes
                .iter()
                .map(|n| format!("IN-USER,{},{}", username(&n.id), n.core_name()))
                .collect();
            rules.push("MATCH,REJECT".into());
            let value = json!({"allow-lan":false,"bind-address":"127.0.0.1","mode":"rule","log-level":"silent","ipv6":false,"find-process-mode":"off",
                "external-controller":"127.0.0.1:0","secret":secret,"profile":{"store-selected":false,"store-fake-ip":false},"geo-auto-update":false,
                "listeners":[{"name":"fusion-http","type":"http","listen":"127.0.0.1","port":0,"users":users}],"proxies":proxies,"rules":rules});
            state.phase = "starting".into();
            state.error = None;
            serde_yaml_ng::to_string(&value).map_err(|_| "专用网络配置生成失败")?
        };
        let backend = self.kernel.clone();
        let result = tokio::task::spawn_blocking(move || backend.start(&config))
            .await
            .map_err(|_| "专用内核启动任务失败")?;
        if generation != self.runtime_generation.load(Ordering::SeqCst)
            || self.stopping.load(Ordering::SeqCst)
        {
            let backend = self.kernel.clone();
            tokio::task::spawn_blocking(move || backend.stop())
                .await
                .map_err(|_| "过期专用内核关闭失败")??;
            return Err("专用内核启动已失效，未发送请求".into());
        }
        let mut state = self.state.lock().map_err(|_| "专用网络状态不可用")?;
        match result {
            Ok(endpoint) => {
                validate_endpoint(&endpoint.proxy_url)?;
                validate_endpoint(&endpoint.controller_url)?;
                let runtime = Runtime {
                    endpoint,
                    password,
                    secret,
                };
                state.runtime = Some(runtime.clone());
                state.phase = "running".into();
                state.error = None;
                Ok(runtime)
            }
            Err(error) => {
                state.runtime = None;
                state.restart_failed = true;
                state.phase = "failed".into();
                state.error = Some(error.clone());
                Err(error)
            }
        }
    }
    pub async fn set_enabled(self: &Arc<Self>, enabled: bool) -> Result<NetworkStatus> {
        let _mutation = self.mutation.lock().await;
        if self.stopping.load(Ordering::SeqCst) {
            return Err("专用网络正在关闭".into());
        }
        {
            let mut state = self.state.lock().map_err(|_| "专用网络状态不可用")?;
            state.restart_failed = false;
            state.restart_used = false;
        }
        let _pause = self.pause_checks();
        let _barrier = self.routes.write().await;
        let index = {
            let state = self.state.lock().map_err(|_| "专用网络状态不可用")?;
            let mut index = state.index.clone();
            index.settings.enabled = enabled;
            if enabled {
                let snapshot = state.snapshot.as_ref().ok_or("请先修复或选用可用的订阅")?;
                policy::validate_settings(&index.settings, &snapshot.nodes)?;
            }
            index
        };
        if enabled {
            self.ensure_runtime().await?;
        } else {
            self.stop_runtime().await?;
        }
        let save = self.persistence.save_index(&index);
        if let Err(error) = save {
            if enabled
                && !self
                    .state
                    .lock()
                    .map_err(|_| "专用网络状态不可用")?
                    .index
                    .settings
                    .enabled
            {
                let _ = self.stop_runtime().await;
            }
            return Err(error);
        }
        {
            let mut state = self.state.lock().map_err(|_| "专用网络状态不可用")?;
            state.index = index;
            state.phase = if enabled { "running" } else { "disabled" }.into();
            state.error = None;
        }
        self.start_background();
        self.status()
    }
    pub async fn save_settings(
        self: &Arc<Self>,
        settings: NetworkSettings,
    ) -> Result<NetworkStatus> {
        let _mutation = self.mutation.lock().await;
        let mut state = self.state.lock().map_err(|_| "专用网络状态不可用")?;
        if settings.enabled != state.index.settings.enabled {
            return Err("请通过专用网络开关启用或关闭".into());
        }
        policy::validate_settings(
            &settings,
            state
                .snapshot
                .as_ref()
                .map(|s| s.nodes.as_slice())
                .unwrap_or(&[]),
        )?;
        let mut index = state.index.clone();
        index.settings = settings;
        self.persistence.save_index(&index)?;
        state.index = index;
        self.choose(&mut state, "已应用节点或地区选择")?;
        drop(state);
        self.status()
    }
    pub async fn select_node(self: &Arc<Self>, id: String, fixed: bool) -> Result<NetworkStatus> {
        let _mutation = self.mutation.lock().await;
        let mut state = self.state.lock().map_err(|_| "专用网络状态不可用")?;
        let mut index = state.index.clone();
        index.settings.mode = if fixed {
            SelectionMode::Fixed
        } else {
            SelectionMode::Auto
        };
        index.settings.fixed_node_id = if fixed { Some(id.clone()) } else { None };
        policy::validate_settings(
            &index.settings,
            state
                .snapshot
                .as_ref()
                .map(|s| s.nodes.as_slice())
                .unwrap_or(&[]),
        )?;
        let nodes = state
            .snapshot
            .as_ref()
            .map(|s| s.nodes.as_slice())
            .unwrap_or(&[]);
        if !nodes.iter().any(|n| n.id == id) || index.settings.excluded_node_ids.contains(&id) {
            return Err("节点不存在或已被排除".into());
        }
        let node = nodes.iter().find(|n| n.id == id).ok_or("节点不存在")?;
        if !index
            .settings
            .allowed_regions
            .iter()
            .any(|r| r == policy::region(node, &index.settings))
            || (!fixed && policy::region(node, &index.settings) == "UNKNOWN")
        {
            return Err("请先在允许地区中加入该节点的国家或地区".into());
        }
        index.current_node_id = Some(id);
        self.persistence.save_index(&index)?;
        state.index = index;
        state.last_switch_reason = Some("手动选择后续请求节点".into());
        drop(state);
        self.status()
    }
    pub async fn retry(self: &Arc<Self>) -> Result<NetworkStatus> {
        let _barrier = self.routes.read().await;
        if self.stopping.load(Ordering::SeqCst) {
            return Err("专用网络正在关闭".into());
        }
        if !self
            .state
            .lock()
            .map_err(|_| "专用网络状态不可用")?
            .index
            .settings
            .enabled
        {
            return Err("请先启用专用网络".into());
        }
        self.resume_checks();
        {
            let mut state = self.state.lock().map_err(|_| "专用网络状态不可用")?;
            state.restart_used = false;
            state.restart_failed = false;
        }
        let runtime = self.ensure_runtime().await?;
        self.start_background();
        let target = {
            let state = self.state.lock().map_err(|_| "专用网络状态不可用")?;
            let nodes = &state.snapshot.as_ref().ok_or("请先修复或选用可用的订阅")?.nodes;
            policy::select_node(nodes, &state.index.settings, &Default::default(),
                state.index.current_node_id.as_deref(), crate::now()).ok_or("所选范围暂无可复核节点")?
        };
        // Already holding the route read barrier. Re-entering it here could
        // deadlock behind a subscription change waiting for this retry.
        let cancel = self.check_cancel.lock().map_err(|_| "节点检查状态不可用")?.clone();
        let delay = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err("节点健康复核已暂停".into()),
            delay = self.probe(&runtime, &target) => delay,
        };
        {
            let mut state = self.state.lock().map_err(|_| "专用网络状态不可用")?;
            self.choose(&mut state, "已手动复核节点，后续请求使用当前选择")?;
        }
        if delay.is_none() {
            return Err("节点基础检测失败，请检查线路或选择其他节点".into());
        }
        self.status()
    }
    async fn stop_runtime(&self) -> Result<()> {
        self.runtime_generation.fetch_add(1, Ordering::SeqCst);
        let _lifecycle = self.lifecycle.lock().await;
        let kernel = self.kernel.clone();
        tokio::task::spawn_blocking(move || kernel.stop())
            .await
            .map_err(|_| "专用内核关闭任务失败")??;
        self.state.lock().map_err(|_| "专用网络状态不可用")?.runtime = None;
        Ok(())
    }
    pub async fn shutdown(self: &Arc<Self>) -> Result<()> {
        self.prepare_shutdown().await?.commit();
        Ok(())
    }

    pub async fn prepare_shutdown(self: &Arc<Self>) -> Result<NetworkShutdown> {
        self.stopping.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .map_err(|_| "专用网络正在关闭")?;
        let shutdown = NetworkShutdown { network: self.clone(), committed: false };
        let network = self.clone();
        tokio::spawn(async move {
            // The blocking kernel stop must finish before the rollback guard can reopen routes.
            let _pause = network.pause_checks();
            network.wake_checks.notify_one();
            let _mutation = network.mutation.lock().await;
            let _barrier = network.routes.write().await;
            network.stop_runtime().await?;
            Ok(shutdown)
        }).await.map_err(|_| "专用网络关闭任务失败")?
    }

    pub async fn import_subscription(
        self: &Arc<Self>,
        input: SubscriptionInput,
    ) -> Result<NetworkStatus> {
        let _mutation = self.mutation.lock().await;
        if self.stopping.load(Ordering::SeqCst) {
            return Err("Fusion 正在退出".into());
        }
        if input.url.is_some() == input.yaml.is_some() {
            return Err("请提供一个订阅地址或一份 YAML 内容".into());
        }
        let name = input
            .name
            .unwrap_or_else(|| "我的订阅".into())
            .trim()
            .to_owned();
        if name.is_empty() || name.len() > 256 || name.chars().any(char::is_control) {
            return Err("订阅名称应为 1–256 字节且不能含控制字符".into());
        }
        let url = input
            .url
            .as_deref()
            .map(persistence::validate_url)
            .transpose()?;
        let bytes = if let Some(url) = url.as_deref() {
            self.download(url, true).await?
        } else {
            input.yaml.unwrap_or_default().into_bytes()
        };
        let parsed = tokio::task::spawn_blocking(move || parse_subscription(&bytes))
            .await.map_err(|_| "订阅解析任务异常")??;
        let snapshot = Snapshot {
            version: 1,
            label: name,
            updated_at: crate::now(),
            kind: if url.is_some() { "url" } else { "file" }.into(),
            nodes: parsed.nodes,
            excluded: parsed.excluded,
        };
        let first = self
            .state
            .lock()
            .map_err(|_| "专用网络状态不可用")?
            .index
            .subscriptions
            .is_empty();
        if first {
            self.commit_snapshot(snapshot, url.as_deref(), true).await?;
        } else {
            let mut state = self.state.lock().map_err(|_| "专用网络状态不可用")?;
            state.index = self
                .persistence
                .append(&state.index, &snapshot, url.as_deref())?;
        }
        self.status()
    }
    pub async fn refresh_subscription(
        self: &Arc<Self>,
        system_proxy: bool,
    ) -> Result<NetworkStatus> {
        self.refresh_subscription_by_id(None, system_proxy).await
    }
    pub async fn refresh_subscription_by_id(
        self: &Arc<Self>,
        id: Option<&str>,
        system_proxy: bool,
    ) -> Result<NetworkStatus> {
        let _mutation = self.mutation.lock().await;
        if self.stopping.load(Ordering::SeqCst) {
            return Err("Fusion 正在退出".into());
        }
        let _flag = Flag::new(&self.refreshing).ok_or("订阅正在更新")?;
        let (url, label, target, selected) = {
            let mut state = self.state.lock().map_err(|_| "专用网络状态不可用")?;
            let target = id
                .map(str::to_owned)
                .or_else(|| state.index.selected_subscription_id.clone())
                .ok_or("请先选择代理订阅")?;
            let selected = state.index.selected_subscription_id.as_deref() == Some(&target);
            state.index.require_editable(&target)?;
            let mut index = state.index.clone();
            index.select(&target)?;
            let url = self
                .persistence
                .url(&index)?
                .ok_or("文件订阅需要重新导入 YAML")?;
            if selected {
                state.last_refresh_attempt = crate::now();
            }
            (
                url,
                index
                    .subscriptions
                    .iter()
                    .find(|entry| entry.id == target)
                    .ok_or("代理订阅不存在")?
                    .name
                    .clone(),
                target,
                selected,
            )
        };
        let result = async {
            let bytes = self.download(&url, system_proxy).await?;
            let parsed = tokio::task::spawn_blocking(move || parse_subscription(&bytes))
                .await.map_err(|_| "订阅解析任务异常")??;
            let snapshot = Snapshot {
                version: 1,
                label,
                updated_at: crate::now(),
                kind: "url".into(),
                nodes: parsed.nodes,
                excluded: parsed.excluded,
            };
            if selected {
                self.commit_snapshot(snapshot, Some(&url), false).await
            } else {
                let mut state = self.state.lock().map_err(|_| "专用网络状态不可用")?;
                state.index = self.persistence.update_inactive(
                    &state.index,
                    &target,
                    &snapshot,
                    Some(&url),
                )?;
                Ok(())
            }
        }
        .await;
        if let Err(error) = result {
            self.state.lock().map_err(|_| "专用网络状态不可用")?.error = Some(error.clone());
            return Err(error);
        }
        drop(_flag);
        self.status()
    }
    async fn download(self: &Arc<Self>, url: &str, system_proxy: bool) -> Result<Vec<u8>> {
        // The initial download deliberately uses the existing explicit system
        // route. Refreshes use an already selected node; never call acquire while
        // holding the exclusive generation barrier.
        let route = if system_proxy {
            None
        } else {
            self.acquire().await?
        };
        let (request, path) = if let Some(route) = &route {
            let proxy = reqwest::Proxy::all(&route.proxy_url)
                .map_err(|_| "专用网络监听信息无效")?
                .basic_auth(&route.username, &route.password);
            let request = reqwest::Client::builder()
                .no_proxy()
                .proxy(proxy)
                .retry(reqwest::retry::never())
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(Duration::from_secs(15))
                .build()
                .map_err(|_| "订阅下载客户端初始化失败")?
                .get(url);
            (request, "内置代理")
        } else {
            use crate::diagnostics::ProxySource::*;
            let (request, source) = self.system_http.request(reqwest::Method::GET, url).await
                .map_err(|e| format!("订阅下载需要系统代理。{e}。也可选择本地 YAML 文件"))?;
            let path = match source {
                WindowsStaticConfigured => "Windows 静态代理",
                WindowsAutomaticConfigured => "Windows 自动代理",
                EnvironmentConfigured => "环境变量代理",
                LoopbackDirect => "本机回环",
                _ => "系统代理",
            };
            (request, path)
        };
        let response = request
            .timeout(Duration::from_secs(60))
            .send()
            .await
            .map_err(|e| format!("订阅下载失败（{path}，{}），已保留原订阅",
                crate::diagnostics::NetworkErrorKind::classify(&e).description()))?;
        if !response.status().is_success() {
            return Err(format!("订阅下载失败（{path}，HTTP {}），已保留原订阅", response.status().as_u16()));
        }
        if response
            .content_length()
            .is_some_and(|size| size > MAX_SUBSCRIPTION_BYTES as u64)
        {
            return Err("订阅超过 8 MiB 限制".into());
        }
        let mut stream = response.bytes_stream();
        let mut bytes = Vec::new();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|_| format!("订阅读取中断（{path}），已保留原订阅"))?;
            if bytes.len().saturating_add(chunk.len()) > MAX_SUBSCRIPTION_BYTES {
                return Err("订阅超过 8 MiB 限制".into());
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok(bytes)
    }
    async fn commit_snapshot(
        self: &Arc<Self>,
        snapshot: Snapshot,
        url: Option<&str>,
        first: bool,
    ) -> Result<()> {
        {
            self.state
                .lock()
                .map_err(|_| "专用网络状态不可用")?
                .pending_update = true;
        }
        let _pending = Pending(self.clone());
        let _pause = self.pause_checks();
        let result = async {
            let _barrier = self.routes.write().await;
            if self.stopping.load(Ordering::SeqCst) {
                return Err("Fusion 正在退出".into());
            }
            let (old_index, old_snapshot, was_running) = {
                let state = self.state.lock().map_err(|_| "专用网络状态不可用")?;
                (
                    state.index.clone(),
                    state.snapshot.clone(),
                    self.kernel.running(),
                )
            };
            self.stop_runtime().await?;
            {
                let mut state = self.state.lock().map_err(|_| "专用网络状态不可用")?;
                let mut index = state.index.clone();
                if first {
                    let id = uuid::Uuid::new_v4().to_string();
                    index
                        .subscriptions
                        .push(SubscriptionRecord::new(id.clone(), &snapshot));
                    index.select(&id)?;
                }
                index
                    .settings
                    .node_order
                    .retain(|id| snapshot.nodes.iter().any(|n| n.id == *id));
                index
                    .settings
                    .excluded_node_ids
                    .retain(|id| snapshot.nodes.iter().any(|n| n.id == *id));
                index
                    .settings
                    .region_overrides
                    .retain(|id, _| snapshot.nodes.iter().any(|n| n.id == *id));
                if index
                    .settings
                    .fixed_node_id
                    .as_ref()
                    .is_some_and(|id| !snapshot.nodes.iter().any(|n| n.id == *id))
                {
                    // A removed fixed node remains a fail-closed choice until the
                    // user selects another node, never silently changing to auto.
                    index.current_node_id = None;
                }
                index
                    .health
                    .retain(|id, _| snapshot.nodes.iter().any(|n| n.id == *id));
                index.current_node_id = policy::select_node(
                    &snapshot.nodes,
                    &index.settings,
                    &index.health,
                    index.current_node_id.as_deref(),
                    crate::now(),
                );
                state.index = index;
                state.snapshot = Some(snapshot.clone());
                state.error = None;
                state.phase = "idle".into();
                state.restart_used = false;
                state.restart_failed = false;
            }
            // Test a fully isolated candidate runtime before committing its
            // encrypted snapshot or retiring any previously usable material.
            let validation = self.ensure_runtime().await.map(|_| ());
            let validation = if validation.is_ok() && !old_index.settings.enabled {
                self.stop_runtime().await
            } else {
                validation
            };
            let commit = validation.and_then(|_| {
                let mut state = self.state.lock().map_err(|_| "专用网络状态不可用")?;
                let mut index = state.index.clone();
                self.persistence
                    .replace(&old_index, &mut index, &snapshot, url)?;
                state.index = index;
                state.probe_due.retain(|id| snapshot.nodes.iter().any(|n| &n.id == id));
                if let Ok(mut locks) = self.probe_locks.lock() {
                    locks.retain(|id, _| snapshot.nodes.iter().any(|n| n.id == *id));
                }
                state.last_switch_reason = Some("订阅已更新，仅影响后续请求".into());
                Ok(())
            });
            if let Err(error) = commit {
                let _ = self.stop_runtime().await;
                {
                    let mut state = self.state.lock().map_err(|_| "专用网络状态不可用")?;
                    state.index = old_index;
                    state.snapshot = old_snapshot;
                    state.runtime = None;
                    state.restart_used = false;
                    state.restart_failed = false;
                    state.error = Some("新订阅未通过，已保留上一份配置".into());
                    state.phase = "failed".into();
                }
                if was_running {
                    let _ = self.ensure_runtime().await;
                }
                return Err(error);
            }
            Ok(())
        }
        .await;
        result
    }
    pub async fn remove_subscription(self: &Arc<Self>) -> Result<NetworkStatus> {
        self.remove_subscription_by_id(None).await
    }
    pub async fn remove_subscription_by_id(
        self: &Arc<Self>,
        id: Option<&str>,
    ) -> Result<NetworkStatus> {
        let _mutation = self.mutation.lock().await;
        if self.stopping.load(Ordering::SeqCst) {
            return Err("Fusion 正在退出".into());
        }
        let (target, selected) = {
            let state = self.state.lock().map_err(|_| "专用网络状态不可用")?;
            let target = id
                .map(str::to_owned)
                .or_else(|| state.index.selected_subscription_id.clone())
                .ok_or("请先选择代理订阅")?;
            state.index.require_editable(&target)?;
            let selected = state.index.selected_subscription_id.as_deref() == Some(&target);
            (target, selected)
        };
        if !selected {
            let mut state = self.state.lock().map_err(|_| "专用网络状态不可用")?;
            let mut index = state.index.clone();
            index.sync_selected();
            index.subscriptions.retain(|entry| entry.id != target);
            self.persistence.remove(&state.index, &index)?;
            state.index = index;
            drop(state);
            return self.status();
        }
        let _pause = self.pause_checks();
        let _barrier = self.routes.write().await;
        let was_running = self.kernel.running();
        self.stop_runtime().await?;
        let result = (|| {
            let mut state = self.state.lock().map_err(|_| "专用网络状态不可用")?;
            let mut index = state.index.clone();
            index.subscriptions.retain(|entry| entry.id != target);
            index.clear_selected();
            self.persistence.remove(&state.index, &index)?;
            state.index = index;
            state.snapshot = None;
            state.phase = "disabled".into();
            state.error = None;
            state.last_switch_reason = None;
            state.probe_due.clear();
            Ok(())
        })();
        if let Err(error) = result {
            if was_running {
                let _ = self.ensure_runtime().await;
            }
            return Err(error);
        }
        self.status()
    }

    pub async fn select_subscription(self: &Arc<Self>, id: &str) -> Result<NetworkStatus> {
        let _mutation = self.mutation.lock().await;
        if self.stopping.load(Ordering::SeqCst) {
            return Err("Fusion 正在退出".into());
        }
        {
            let state = self.state.lock().map_err(|_| "专用网络状态不可用")?;
            if state.index.selected_subscription_id.as_deref() == Some(id) {
                drop(state);
                return self.status();
            }
            if !state.index.subscriptions.iter().any(|entry| entry.id == id) {
                return Err("代理订阅不存在".into());
            }
        }
        let _pause = self.pause_checks();
        {
            self.state
                .lock()
                .map_err(|_| "专用网络状态不可用")?
                .pending_update = true;
        }
        let _pending = Pending(self.clone());
        let _barrier = self.routes.write().await;
        if self.stopping.load(Ordering::SeqCst) {
            return Err("Fusion 正在退出".into());
        }
        let (old, old_snapshot, candidate, snapshot) = {
            let state = self.state.lock().map_err(|_| "专用网络状态不可用")?;
            let mut old = state.index.clone();
            old.sync_selected();
            let mut candidate = old.clone();
            candidate.select(id)?;
            candidate.settings.enabled = old.settings.enabled;
            let snapshot = self.persistence.load_snapshot(candidate.snapshot_file.as_deref())?;
            if let Some(entry) = candidate.subscriptions.iter_mut().find(|entry| entry.id == id) {
                entry.snapshot_issue = None;
            }
            policy::validate_settings(&candidate.settings, &snapshot.nodes)?;
            candidate.current_node_id = policy::select_node(
                &snapshot.nodes,
                &candidate.settings,
                &candidate.health,
                candidate.current_node_id.as_deref(),
                crate::now(),
            );
            (old, state.snapshot.clone(), candidate, snapshot)
        };
        let was_running = self.kernel.running();
        self.stop_runtime().await?;
        {
            let mut state = self.state.lock().map_err(|_| "专用网络状态不可用")?;
            state.index = candidate;
            state.snapshot = Some(snapshot);
            state.restart_failed = false;
            state.restart_used = false;
        }
        let result = async {
            if old.settings.enabled {
                self.ensure_runtime().await?;
            }
            let state = self.state.lock().map_err(|_| "专用网络状态不可用")?;
            self.persistence.save_index(&state.index)
        }
        .await;
        if let Err(error) = result {
            let _ = self.stop_runtime().await;
            {
                let mut state = self.state.lock().map_err(|_| "专用网络状态不可用")?;
                state.index = old;
                state.snapshot = old_snapshot;
                state.restart_failed = false;
                state.restart_used = false;
                state.error = Some("订阅切换失败，已保留原订阅".into());
            }
            if was_running {
                let _ = self.ensure_runtime().await;
            }
            return Err(error);
        }
        {
            let mut state = self.state.lock().map_err(|_| "专用网络状态不可用")?;
            state.phase = if state.index.settings.enabled {
                "running"
            } else {
                "disabled"
            }
            .into();
            state.error = None;
            state.probe_due.clear();
            state.last_refresh_attempt = state
                .snapshot
                .as_ref()
                .map_or(0, |snapshot| snapshot.updated_at);
            state.last_switch_reason = Some("已选择订阅，仅后续请求使用此订阅".into());
        }
        self.probe_locks
            .lock()
            .map_err(|_| "节点检查状态不可用")?
            .clear();
        self.status()
    }
    pub async fn check_nodes(self: &Arc<Self>, ids: Option<Vec<String>>) -> Result<NetworkStatus> {
        self.run_node_checks(ids, true).await
    }
    async fn run_node_checks(
        self: &Arc<Self>,
        ids: Option<Vec<String>>,
        manual: bool,
    ) -> Result<NetworkStatus> {
        if self.checks_paused.load(Ordering::SeqCst) != 0 {
            return self.status();
        }
        // Do not silently drop manual checks during a background sweep.
        // Both paths share the per-node lock, generation and four slots.
        let _check = if manual {
            None
        } else {
            let Ok(guard) = self.checks.try_lock() else { return self.status() };
            Some(guard)
        };
        let cancellation = self
            .check_cancel
            .lock()
            .map_err(|_| "节点检查状态不可用")?
            .child_token();
        let _flag = if manual {
            let mut token = self.manual_check_cancel.lock().map_err(|_| "节点检查状态不可用")?;
            let flag = Flag::new(&self.checking).ok_or("节点检查正在进行")?;
            self.manual_completed.store(0, Ordering::SeqCst);
            self.manual_total.store(0, Ordering::SeqCst);
            *token = Some(cancellation.clone());
            Some(flag)
        } else { None };
        let _barrier = self.routes.read().await;
        if self.stopping.load(Ordering::SeqCst) {
            return Err("Fusion 正在退出".into());
        }
        if self.checks_paused.load(Ordering::SeqCst) != 0 || cancellation.is_cancelled() {
            drop(_flag);
            return self.status();
        }
        let nodes = {
            let state = self.state.lock().map_err(|_| "专用网络状态不可用")?;
            let snapshot = state.snapshot.as_ref().ok_or("请先导入订阅")?;
            let ids = ids.unwrap_or_else(|| snapshot.nodes.iter().map(|n| n.id.clone()).collect());
            let known: BTreeSet<_> = snapshot.nodes.iter().map(|n| &n.id).collect();
            if ids.len() > MAX_NODES || ids.iter().any(|id| !known.contains(id)) {
                return Err("待检查节点列表无效".into());
            }
            // Preserve the scheduler's priority order even under a short budget.
            let mut seen = BTreeSet::new();
            let at = crate::now();
            ids.into_iter()
                .filter(|id| !state.index.settings.excluded_node_ids.contains(id) && seen.insert(id.clone()))
                .filter(|id| manual || state.index.health.get(id).is_none_or(|h| h.eligible(at)))
                .collect::<Vec<_>>()
        };
        if nodes.is_empty() {
            drop(_flag);
            return self.status();
        }
        if manual {
            self.manual_total.store(nodes.len(), Ordering::SeqCst);
        }
        let enabled = self.state.lock().map_err(|_| "专用网络状态不可用")?.index.settings.enabled;
        if !manual && !enabled { return self.status(); }
        let runtime = self.ensure_runtime().await?;
        let this = self.clone();
        let checks = stream::iter(nodes)
            .map(move |id| {
                let this = this.clone();
                let runtime = runtime.clone();
                async move { this.probe(&runtime, &id).await }
            })
            .buffer_unordered(4);
        tokio::pin!(checks);
        let result: Result<()> = async { loop {
            let result = tokio::select! { biased; _ = cancellation.cancelled() => break, result = checks.next() => result };
            let Some(_) = result else {
                break;
            };
            if manual { self.manual_completed.fetch_add(1, Ordering::SeqCst); }
            if self.stopping.load(Ordering::SeqCst) {
                break;
            }
            let mut state = self.state.lock().map_err(|_| "专用网络状态不可用")?;
            if enabled { self.choose(&mut state, "节点连续检查失败，已为后续请求切换")?; }
        } Ok(()) }.await;
        if !enabled { self.stop_runtime().await?; }
        result?;
        drop(_flag);
        self.status()
    }
    pub fn cancel_node_checks(&self) {
        if let Ok(mut batch) = self.manual_check_cancel.lock() {
            if let Some(token) = batch.take() {
                token.cancel();
            }
        }
    }
    fn pause_checks(self: &Arc<Self>) -> CheckPause {
        self.checks_paused.fetch_add(1, Ordering::SeqCst);
        if let Ok(token) = self.check_cancel.lock() {
            token.cancel();
        }
        CheckPause(self.clone())
    }
    /// Cancel credential-free probes before taking an application-wide work
    /// freeze. Business route leases remain untouched and drain normally.
    pub fn pause_background_checks(self: &Arc<Self>) -> CheckPause {
        self.pause_checks()
    }
    fn resume_checks(&self) {
        if let Ok(mut token) = self.check_cancel.lock() {
            if token.is_cancelled()
                && self.checks_paused.load(Ordering::SeqCst) == 0
                && !self.stopping.load(Ordering::SeqCst)
            {
                *token = CancellationToken::new();
            }
        }
    }
    // Callers own cancellation. Dropping an unfinished probe releases its lock
    // and slot without counting a failure or clearing the pending recheck.
    async fn probe(&self, runtime: &Runtime, id: &str) -> Option<u64> {
        let entry = self
            .probe_locks
            .lock()
            .ok()?
            .entry(id.into())
            .or_default()
            .clone();
        let generation = entry.generation.load(Ordering::SeqCst);
        let _node = entry.lock.lock().await;
        let failures_before = {
            let state = self.state.lock().ok()?;
            let health = state.index.health.get(id);
            if entry.generation.load(Ordering::SeqCst) != generation && !state.probe_due.contains(id) {
                return health.and_then(|h| h.latency_ms);
            }
            health.map_or(0, |h| h.business_failures)
        };
        let delay = match self
            .probe_url(runtime, id, "https://www.gstatic.com/generate_204")
            .await
        {
            Some(delay) => Some(delay),
            None => {
                self.probe_url(runtime, id, "https://cp.cloudflare.com/generate_204")
                    .await
            }
        };
        if let Ok(mut state) = self.state.lock() {
            // A new failure during this probe needs a later recheck.
            if state.index.health.get(id).map_or(0, |h| h.business_failures) == failures_before {
                state.probe_due.remove(id);
            }
            state
                .index
                .health
                .entry(id.into())
                .or_default()
                .record(delay, crate::now());
            if self.persistence.save_index(&state.index).is_err() {
                state.error = Some("节点健康结果未能保存，请检查数据目录".into());
            }
        }
        entry.generation.fetch_add(1, Ordering::SeqCst);
        delay
    }
    async fn probe_url(&self, runtime: &Runtime, id: &str, target: &str) -> Option<u64> {
        let _slot = self.probe_slots.acquire().await.ok()?;
        let mut endpoint = url::Url::parse(&runtime.endpoint.controller_url).ok()?;
        endpoint
            .path_segments_mut()
            .ok()?
            .extend(["proxies", &format!("fusion_{id}"), "delay"]);
        let response = self
            .controller
            .get(endpoint)
            .bearer_auth(&runtime.secret)
            .query(&[("url", target), ("timeout", "5000"), ("expected", "204")])
            .send()
            .await
            .ok()?;
        if !response.status().is_success()
            || response.content_length().is_some_and(|n| n > 16 * 1024)
        {
            return None;
        }
        let mut bytes = Vec::new();
        let mut body = response.bytes_stream();
        while let Some(part) = body.next().await {
            let part = part.ok()?;
            if bytes.len() + part.len() > 16 * 1024 {
                return None;
            }
            bytes.extend_from_slice(&part);
        }
        let data: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
        data["delay"].as_u64().filter(|n| *n < 60_000)
    }
    pub fn start_background(self: &Arc<Self>) {
        if self.background.swap(true, Ordering::SeqCst) {
            return;
        }
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            let mut timer = tokio::time::interval(Duration::from_secs(HEALTH_INTERVAL_SECS));
            timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                let Some(network) = weak.upgrade() else {
                    return;
                };
                let scheduled = tokio::select! { _ = timer.tick() => true, _ = network.wake_checks.notified() => false };
                if network.stopping.load(Ordering::SeqCst) {
                    network.background.store(false, Ordering::SeqCst);
                    if !network.stopping.load(Ordering::SeqCst) {
                        network.start_background();
                    }
                    return;
                }
                let (enabled, refresh) = match network.state.lock() {
                    Ok(state) => (
                        state.index.settings.enabled && state.snapshot.is_some(),
                        state.snapshot.is_some() && state.index.url_key.is_some()
                            && state
                                .last_refresh_attempt
                                .saturating_add(REFRESH_INTERVAL_SECS)
                                <= crate::now(),
                    ),
                    Err(_) => return,
                };
                if enabled {
                    let ids = if scheduled {
                        Some(network.background_due_nodes())
                    } else {
                        network
                            .state
                            .lock()
                            .ok()
                            .map(|s| s.probe_due.iter().cloned().collect())
                    };
                    network.background_check(ids, Duration::from_secs(55)).await;
                }
                if refresh {
                    let _ = network.refresh_subscription(!enabled).await;
                }
            }
        });
    }
    async fn background_check(self: &Arc<Self>, ids: Option<Vec<String>>, budget: Duration) {
        // A large subscription cannot monopolize the scheduler: completed
        // rounds are already saved; dropping this future cancels only unfinished
        // credential-free probes, which remain due for the next priority pass.
        let _ = tokio::time::timeout(budget, self.run_node_checks(ids, false)).await;
    }
    fn background_due_nodes(&self) -> Vec<String> {
        let Ok(state) = self.state.lock() else {
            return vec![];
        };
        let Some(snapshot) = &state.snapshot else {
            return vec![];
        };
        let settings = &state.index.settings;
        let current = state.index.current_node_id.as_deref();
        let current_region = snapshot
            .nodes
            .iter()
            .find(|n| Some(n.id.as_str()) == current)
            .map(|n| policy::region(n, settings));
        let mut candidates: Vec<_> = snapshot
            .nodes
            .iter()
            .filter(|n| {
                Some(n.id.as_str()) != current
                    && !settings.excluded_node_ids.contains(&n.id)
                    && settings
                        .allowed_regions
                        .iter()
                        .any(|r| r == policy::region(n, settings))
                    && policy::region(n, settings) != "UNKNOWN"
            })
            .collect();
        candidates.sort_by_key(|n| {
            (
                !current_region.is_some_and(|r| r == policy::region(n, settings)),
                settings
                    .allowed_regions
                    .iter()
                    .position(|r| r == policy::region(n, settings))
                    .unwrap_or(usize::MAX),
                settings
                    .node_order
                    .iter()
                    .position(|id| id == &n.id)
                    .unwrap_or(usize::MAX),
            )
        });
        let backups: BTreeSet<_> = candidates
            .into_iter()
            .take(2)
            .map(|n| n.id.as_str())
            .collect();
        let at = crate::now();
        let mut due: Vec<_> = snapshot
            .nodes
            .iter()
            .filter(|n| {
                if settings.excluded_node_ids.contains(&n.id) {
                    return false;
                }
                let interval = if Some(n.id.as_str()) == current {
                    60
                } else if backups.contains(n.id.as_str()) {
                    180
                } else {
                    900
                };
                state.index.health.get(&n.id).is_none_or(|h| {
                    h.eligible(at) && (state.probe_due.contains(&n.id)
                        || h.cooldown_until.is_some_and(|until| until <= at)
                        || h.checked_at.is_none_or(|t| t > at || t.saturating_add(interval) <= at))
                })
            })
            .collect();
        due.sort_by_key(|n| {
            (
                !state.probe_due.contains(&n.id),
                Some(n.id.as_str()) != current,
                !backups.contains(n.id.as_str()),
                state.index.health.get(&n.id).and_then(|h| h.checked_at),
            )
        });
        due.into_iter().map(|n| n.id.clone()).collect()
    }
}

pub struct NetworkShutdown {
    network: Arc<Network>,
    committed: bool,
}
impl NetworkShutdown {
    pub fn commit(mut self) {
        self.committed = true;
    }
}
impl Drop for NetworkShutdown {
    fn drop(&mut self) {
        if !self.committed {
            self.network.stopping.store(false, Ordering::SeqCst);
            self.network.resume_checks();
            self.network.start_background();
        }
    }
}

struct Flag<'a>(&'a AtomicBool);
impl<'a> Flag<'a> {
    fn new(flag: &'a AtomicBool) -> Option<Self> {
        (!flag.swap(true, Ordering::SeqCst)).then_some(Self(flag))
    }
}
impl Drop for Flag<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}
struct Pending(Arc<Network>);
impl Drop for Pending {
    fn drop(&mut self) {
        if let Ok(mut state) = self.0.state.lock() {
            state.pending_update = false;
        }
    }
}
pub struct CheckPause(Arc<Network>);
impl Drop for CheckPause {
    fn drop(&mut self) {
        // A shutdown pause can overlap an in-flight subscription mutation.
        // Publish a fresh token only after the last owner releases its pause,
        // under the same lock used by probes to obtain the current token.
        if let Ok(mut token) = self.0.check_cancel.lock() {
            if self.0.checks_paused.fetch_sub(1, Ordering::SeqCst) == 1
                && !self.0.stopping.load(Ordering::SeqCst)
            {
                *token = CancellationToken::new();
            }
        } else {
            self.0.checks_paused.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

fn username(id: &str) -> String {
    format!("n_{id}")
}
fn validate_endpoint(raw: &str) -> Result<()> {
    let url = url::Url::parse(raw).map_err(|_| "专用内核监听信息无效")?;
    if url.scheme() != "http"
        || url.host_str() != Some("127.0.0.1")
        || url.port().is_none_or(|p| p == 0)
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || !matches!(url.path(), "" | "/")
    {
        return Err("专用内核必须仅监听本机回环地址".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests;
