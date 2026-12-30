use super::*;
use std::collections::BTreeMap;

fn fixture() -> Vec<u8> {
    br#"proxies:
  - {name: 'US one', type: http, server: example.invalid, port: 443, tls: true}
  - {name: 'Japan two', type: socks5, server: another.invalid, port: 1080}
rules: ['MATCH,DIRECT']
tun: {enable: true}
external-controller: '0.0.0.0:9090'
"#
    .to_vec()
}

#[test]
fn subscription_imports_only_explicit_nodes_and_stable_identity() {
    let parsed = parse_subscription(&fixture()).unwrap();
    assert_eq!(parsed.nodes.len(), 2);
    assert_eq!(parsed.nodes[0].region, "US");
    assert_eq!(parsed.nodes[1].region, "JP");
    assert!(parsed.nodes[0].config.get("tun").is_none());
    assert_eq!(parsed.nodes[0].config["skip-cert-verify"], false);
    let renamed = String::from_utf8(fixture())
        .unwrap()
        .replace("US one", "renamed");
    assert_eq!(
        parse_subscription(renamed.as_bytes()).unwrap().nodes[0].id,
        parsed.nodes[0].id
    );
}

#[test]
fn unsafe_or_unsupported_nodes_are_excluded_without_echoing_credentials() {
    let raw = br#"proxies:
  - {name: good, type: http, server: example.invalid, port: 80}
  - {name: plugin, type: ss, server: example.invalid, port: 80, cipher: aes-128-gcm, password: secret, plugin: unknown}
  - {name: insecure, type: trojan, server: example.invalid, port: 443, password: secret, skip-cert-verify: true}
  - {name: chain, type: http, server: example.invalid, port: 80, dialer-proxy: DIRECT}
  - {name: group, type: select, proxies: [DIRECT]}
  - {name: localfile, type: wireguard, private-key: secret}
"#;
    let parsed = parse_subscription(raw).unwrap();
    assert_eq!(parsed.nodes.len(), 1);
    assert_eq!(parsed.excluded, 5);
    let error = match parse_subscription(b"proxies: [secret-with-invalid-yaml") {
        Err(e) => e,
        Ok(_) => panic!("invalid YAML accepted"),
    };
    assert!(!error.contains("secret-with-invalid-yaml"));
}

#[test]
fn subscription_limits_and_dedup_are_enforced() {
    assert!(parse_subscription(&vec![b' '; MAX_SUBSCRIPTION_BYTES + 1]).is_err());
    let many = serde_json::json!({"proxies":(0..1001).map(|i| serde_json::json!({"name":format!("node {i}"),"type":"http","server":"example.invalid","port":80})).collect::<Vec<_>>()});
    assert!(parse_subscription(&serde_json::to_vec(&many).unwrap()).is_err());
    let duplicate = br#"proxies:
 - {name: a, type: http, server: example.invalid, port: 80}
 - {name: b, type: http, server: example.invalid, port: 80}
"#;
    let parsed = parse_subscription(duplicate).unwrap();
    assert_eq!(parsed.nodes.len(), 1);
    assert_eq!(parsed.excluded, 1);
}
#[test]
fn yaml_alias_expansion_and_duplicate_keys_are_bounded() {
    let mut raw = String::from("seed: &a0 [one, two, three]\n");
    for i in 1..12 {
        raw.push_str(&format!(
            "v{i}: &a{i} [*a{}, *a{}, *a{}]\n",
            i - 1,
            i - 1,
            i - 1
        ));
    }
    raw.push_str("proxies: []\n");
    assert!(parse_subscription(raw.as_bytes()).is_err());
    assert!(parse_subscription(b"proxies: []\nproxies: []\n").is_err());
}

#[test]
fn regions_are_annotations_and_can_be_corrected() {
    assert_eq!(infer_region("🇸🇬 Premium"), "SG");
    assert_eq!(infer_region("印度尼西亚 Jakarta"), "ID");
    assert_eq!(infer_region("unknown route"), "UNKNOWN");
    let nodes = parse_subscription(&fixture()).unwrap().nodes;
    let mut settings = NetworkSettings::default();
    settings
        .region_overrides
        .insert(nodes[0].id.clone(), "CA".into());
    assert_eq!(policy::region(&nodes[0], &settings), "CA");
    settings.allowed_regions = vec!["CA".into()];
    assert_eq!(
        policy::select_node(&nodes, &settings, &BTreeMap::new(), None, 10),
        Some(nodes[0].id.clone())
    );
    settings.allowed_regions = vec!["not-a-region".into()];
    assert!(policy::validate_settings(&settings, &nodes).is_err());
}

#[test]
fn sticky_selection_waits_three_rounds_and_does_not_steal_back() {
    let nodes = parse_subscription(&fixture()).unwrap().nodes;
    let settings = NetworkSettings {
        allowed_regions: vec!["US".into(), "JP".into()],
        ..NetworkSettings::default()
    };
    let mut health = BTreeMap::new();
    let first = nodes[0].id.clone();
    let second = nodes[1].id.clone();
    health
        .entry(first.clone())
        .or_insert_with(NodeHealth::default)
        .record(Some(100), 10);
    health
        .entry(second.clone())
        .or_insert_with(NodeHealth::default)
        .record(Some(1), 10);
    assert_eq!(
        policy::select_node(&nodes, &settings, &health, Some(&first), 11),
        Some(first.clone())
    );
    for at in [11, 12] {
        health.get_mut(&first).unwrap().record(None, at);
        assert_eq!(
            policy::select_node(&nodes, &settings, &health, Some(&first), at),
            Some(first.clone())
        );
    }
    health.get_mut(&first).unwrap().record(None, 13);
    assert_eq!(health[&first].cooldown_until, Some(313));
    assert_eq!(
        policy::select_node(&nodes, &settings, &health, Some(&first), 13),
        Some(second.clone())
    );
    health.get_mut(&first).unwrap().record(Some(1), 314);
    assert_eq!(
        policy::select_node(&nodes, &settings, &health, Some(&second), 314),
        Some(second)
    );
}

#[test]
fn fixed_node_never_falls_through_to_another_region_or_node() {
    let nodes = parse_subscription(&fixture()).unwrap().nodes;
    let mut settings = NetworkSettings {
        mode: SelectionMode::Fixed,
        fixed_node_id: Some(nodes[0].id.clone()),
        allowed_regions: vec!["US".into(), "JP".into()],
        ..NetworkSettings::default()
    };
    let mut health = BTreeMap::new();
    let mut bad = NodeHealth::default();
    for at in 1..=3 {
        bad.record(None, at);
    }
    health.insert(nodes[0].id.clone(), bad);
    assert!(policy::select_node(&nodes, &settings, &health, None, 5).is_none());
    settings.allowed_regions = vec!["JP".into()];
    assert!(policy::select_node(&nodes, &settings, &BTreeMap::new(), None, 5).is_none());
}

#[test]
fn auto_requires_explicit_regions_and_prefers_same_region_then_saved_order() {
    let raw = br#"proxies:
 - {name: 'US primary', type: http, server: one.invalid, port: 80}
 - {name: 'JP fast', type: http, server: two.invalid, port: 80}
 - {name: 'US backup', type: http, server: three.invalid, port: 80}
 - {name: anonymous, type: http, server: four.invalid, port: 80}
"#;
    let nodes = parse_subscription(raw).unwrap().nodes;
    let mut settings = NetworkSettings::default();
    assert!(policy::select_node(&nodes, &settings, &BTreeMap::new(), None, 10).is_none());
    settings.enabled = true;
    assert!(policy::validate_settings(&settings, &nodes).is_err());
    settings.allowed_regions = vec!["JP".into(), "US".into(), "UNKNOWN".into()];
    settings.node_order = vec![
        nodes[3].id.clone(),
        nodes[1].id.clone(),
        nodes[2].id.clone(),
    ];
    let mut health = BTreeMap::new();
    let mut bad = NodeHealth::default();
    for at in 1..=3 {
        bad.record(None, at);
    }
    health.insert(nodes[0].id.clone(), bad);
    assert_eq!(
        policy::select_node(&nodes, &settings, &health, Some(&nodes[0].id), 10),
        Some(nodes[2].id.clone())
    );
    assert_eq!(
        policy::select_node(&nodes, &settings, &health, None, 10),
        Some(nodes[1].id.clone())
    );
}

#[test]
fn only_https_subscription_urls_without_authority_credentials_are_accepted() {
    assert!(persistence::validate_url("https://example.invalid/sub?token=fake").is_ok());
    for raw in [
        "http://example.invalid/a",
        "https://a:b@example.invalid/sub",
        "file:///c:/foo",
        "https://example.invalid/sub#fragment",
    ] {
        assert!(persistence::validate_url(raw).is_err());
    }
}

#[cfg(windows)]
mod runtime {
    use super::*;
    impl RouteLease {
        fn record_business(&self, success: bool, network_failure: bool) {
            let outcome = if success { BusinessOutcome::Completed }
                else if network_failure { BusinessOutcome::ConnectFailed }
                else { BusinessOutcome::Rejected };
            self.observe(BusinessSample {
                at: crate::now(), source: crate::diagnostics::ProxySource::ManagedKernel, outcome,
                headers_received: success, first_byte_received: success, first_byte_ms: None,
                reconnected: false, error_kind: None, http_status: success.then_some(200),
            });
        }
    }
    use std::{
        io::{Read, Write},
        net::TcpListener,
    };
    struct FakeKernel {
        running: Arc<AtomicBool>,
        config: Mutex<Option<serde_json::Value>>,
        fail: AtomicBool,
        starts: AtomicUsize,
        reject_server: Mutex<Option<String>>,
        stall_probe: Arc<AtomicBool>,
        stall_start: AtomicBool,
    }
    impl FakeKernel {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                running: Arc::new(AtomicBool::new(false)),
                config: Mutex::new(None),
                fail: AtomicBool::new(false),
                starts: AtomicUsize::new(0),
                reject_server: Mutex::new(None),
                stall_probe: Arc::new(AtomicBool::new(false)),
                stall_start: AtomicBool::new(false),
            })
        }
    }
    impl KernelBackend for FakeKernel {
        fn start(&self, config: &str) -> Result<KernelEndpoint> {
            self.starts.fetch_add(1, Ordering::SeqCst);
            while self.stall_start.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(2));
            }
            if self.fail.load(Ordering::SeqCst) {
                return Err("假内核拒绝启动".into());
            }
            let parsed: serde_json::Value =
                serde_yaml_ng::from_str(config).map_err(|_| "假内核配置无效")?;
            if self
                .reject_server
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(|server| {
                    parsed["proxies"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|n| n["server"] == *server)
                })
            {
                return Err("候选假内核配置不兼容".into());
            }
            *self.config.lock().unwrap() = Some(parsed);
            self.running.store(true, Ordering::SeqCst);
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let address = listener.local_addr().unwrap();
            listener.set_nonblocking(true).unwrap();
            let running = self.running.clone();
            let stall_probe = self.stall_probe.clone();
            std::thread::spawn(move || {
                while running.load(Ordering::SeqCst) {
                    if let Ok((mut socket, _)) = listener.accept() {
                        socket
                            .set_read_timeout(Some(Duration::from_secs(2)))
                            .unwrap();
                        let mut bytes = [0; 8192];
                        let _ = socket.read(&mut bytes);
                        if stall_probe.load(Ordering::SeqCst) {
                            while stall_probe.load(Ordering::SeqCst)
                                && running.load(Ordering::SeqCst)
                            {
                                std::thread::sleep(Duration::from_millis(5));
                            }
                            continue;
                        }
                        let body = b"{\"delay\":12}";
                        let header = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                        let _ = socket.write_all(header.as_bytes());
                        let _ = socket.write_all(body);
                    } else {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                }
            });
            Ok(KernelEndpoint {
                proxy_url: format!("http://{address}"),
                controller_url: format!("http://{address}"),
                instance_id: uuid::Uuid::new_v4().to_string(),
            })
        }
        fn stop(&self) -> Result<()> {
            self.running.store(false, Ordering::SeqCst);
            Ok(())
        }
        fn running(&self) -> bool {
            self.running.load(Ordering::SeqCst)
        }
    }
    fn network(temp: &tempfile::TempDir, kernel: Arc<FakeKernel>) -> Arc<Network> {
        Network::new(
            Arc::new(Store::open(&temp.path().join("pool.sqlite")).unwrap()),
            Arc::new(crate::vault::MemoryVault::default()),
            temp.path().join("network"),
            kernel,
        )
        .unwrap()
    }
    async fn import(network: &Arc<Network>) {
        network
            .import_subscription(SubscriptionInput {
                url: None,
                yaml: Some(String::from_utf8(fixture()).unwrap()),
                name: Some("公开假订阅".into()),
            })
            .await
            .unwrap();
        let mut settings = network.status().unwrap().settings;
        settings.allowed_regions = vec!["US".into(), "JP".into()];
        network.save_settings(settings).await.unwrap();
    }
    async fn add(network: &Arc<Network>, name: &str) -> String {
        network
            .import_subscription(SubscriptionInput {
                url: None,
                yaml: Some(String::from_utf8(fixture()).unwrap()),
                name: Some(name.into()),
            })
            .await
            .unwrap()
            .subscriptions
            .last()
            .unwrap()
            .id
            .clone()
    }
    #[tokio::test]
    async fn latency_checks_work_while_disabled_and_stop_the_temporary_kernel() {
        let temporary=tempfile::tempdir().unwrap();let kernel=FakeKernel::new();
        let network=network(&temporary,kernel.clone());import(&network).await;
        let before=network.status().unwrap();assert!(!before.settings.enabled&&!kernel.running());
        let status=network.check_nodes(None).await.unwrap();
        assert!(!status.settings.enabled&&!kernel.running());
        assert_eq!(status.current_node_id,before.current_node_id);
        assert!(status.nodes.iter().all(|n|n.delay_ms==Some(12)));
    }
    #[tokio::test]
    async fn subscriptions_coexist_and_keep_independent_policy_health_across_restart() {
        let temporary = tempfile::tempdir().unwrap();
        let kernel = FakeKernel::new();
        let network = network(&temporary, kernel.clone());
        let a = add(&network, "订阅 A").await;
        assert!(!network.status().unwrap().settings.enabled);
        assert_eq!(
            network.status().unwrap().settings.allowed_regions,
            vec!["JP", "US"]
        );
        network.set_enabled(true).await.unwrap();
        let before_starts = kernel.starts.load(Ordering::SeqCst);
        let a_route = network.acquire().await.unwrap().unwrap();
        a_route.lease.record_business(true, false);
        drop(a_route);
        let mut settings = network.status().unwrap().settings;
        settings
            .region_overrides
            .insert(network.status().unwrap().nodes[0].id.clone(), "CA".into());
        settings.allowed_regions = vec!["CA".into()];
        network.save_settings(settings.clone()).await.unwrap();
        let b = add(&network, "订阅 B").await;
        assert_eq!(kernel.starts.load(Ordering::SeqCst), before_starts);
        assert_eq!(
            network
                .status()
                .unwrap()
                .selected_subscription_id
                .as_deref(),
            Some(a.as_str())
        );
        network.select_subscription(&b).await.unwrap();
        assert!(network
            .status()
            .unwrap()
            .settings
            .region_overrides
            .is_empty());
        assert!(network
            .status()
            .unwrap()
            .nodes
            .iter()
            .all(|node| node.business_successes == 0));
        let mut b_settings = network.status().unwrap().settings;
        b_settings.allowed_regions = vec!["JP".into()];
        network.save_settings(b_settings).await.unwrap();
        network.select_subscription(&a).await.unwrap();
        assert_eq!(
            network.status().unwrap().settings.region_overrides,
            settings.region_overrides
        );
        assert_eq!(
            network
                .status()
                .unwrap()
                .nodes
                .iter()
                .map(|node| node.business_successes)
                .sum::<u64>(),
            1
        );
        network.set_enabled(false).await.unwrap();
        let restarted = Network::new(
            network.persistence.store.clone(),
            Arc::new(crate::vault::MemoryVault::default()),
            temporary.path().join("network"),
            FakeKernel::new(),
        )
        .unwrap();
        assert_eq!(restarted.status().unwrap().subscriptions.len(), 2);
        restarted.select_subscription(&b).await.unwrap();
        assert_eq!(
            restarted.status().unwrap().settings.allowed_regions,
            vec!["JP"]
        );
        assert!(!restarted.status().unwrap().settings.enabled);
    }
    #[tokio::test]
    async fn subscription_switch_drains_old_routes_and_cancels_old_checks() {
        let temporary = tempfile::tempdir().unwrap();
        let kernel = FakeKernel::new();
        let network = network(&temporary, kernel.clone());
        let a = add(&network, "A").await;
        let b = add(&network, "B").await;
        network.set_enabled(true).await.unwrap();
        let old_route = network.acquire().await.unwrap().unwrap();
        kernel.stall_probe.store(true, Ordering::SeqCst);
        let checking = network.clone();
        let check = tokio::spawn(async move { checking.check_nodes(None).await });
        tokio::time::sleep(Duration::from_millis(20)).await;
        let selecting = network.clone();
        let mut switch = tokio::spawn(async move { selecting.select_subscription(&b).await });
        assert!(tokio::time::timeout(Duration::from_millis(40), &mut switch)
            .await
            .is_err());
        assert_eq!(
            network
                .status()
                .unwrap()
                .selected_subscription_id
                .as_deref(),
            Some(a.as_str())
        );
        assert!(kernel.running());
        check.await.unwrap().unwrap();
        old_route.lease.record_business(true, false);
        drop(old_route);
        switch.await.unwrap().unwrap();
        assert!(network
            .status()
            .unwrap()
            .nodes
            .iter()
            .all(|node| node.business_successes == 0));
        kernel.stall_probe.store(false, Ordering::SeqCst);
        network.set_enabled(false).await.unwrap();
    }
    #[tokio::test]
    async fn removing_inactive_is_immediate_and_removing_selected_keeps_other_subscriptions_disabled(
    ) {
        let temporary = tempfile::tempdir().unwrap();
        let kernel = FakeKernel::new();
        let network = network(&temporary, kernel.clone());
        let a = add(&network, "A").await;
        let b = add(&network, "B").await;
        let c = add(&network, "C").await;
        network.set_enabled(true).await.unwrap();
        let route = network.acquire().await.unwrap().unwrap();
        let starts = kernel.starts.load(Ordering::SeqCst);
        tokio::time::timeout(
            Duration::from_secs(1),
            network.remove_subscription_by_id(Some(&b)),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(kernel.starts.load(Ordering::SeqCst), starts);
        assert_eq!(
            network
                .status()
                .unwrap()
                .selected_subscription_id
                .as_deref(),
            Some(a.as_str())
        );
        let deleting = network.clone();
        let mut deletion = tokio::spawn(async move { deleting.remove_subscription().await });
        assert!(
            tokio::time::timeout(Duration::from_millis(40), &mut deletion)
                .await
                .is_err()
        );
        drop(route);
        deletion.await.unwrap().unwrap();
        let status = network.status().unwrap();
        assert!(status.selected_subscription_id.is_none());
        assert!(!status.kernel_running && !status.settings.enabled);
        assert_eq!(status.subscriptions.len(), 1);
        assert_eq!(status.subscriptions[0].id, c);
        assert!(status.nodes.is_empty());
        assert_eq!(
            std::fs::read_dir(temporary.path().join("network"))
                .unwrap()
                .count(),
            1
        );
        let reloaded = network.persistence.load().unwrap().0;
        assert_eq!(reloaded.subscriptions.len(), 1);
        assert!(reloaded.selected_subscription_id.is_none());
        add(&network, "D").await;
        assert!(network.status().unwrap().selected_subscription_id.is_none());
    }
    #[tokio::test]
    async fn inactive_refresh_keeps_selected_generation_and_each_url_separate() {
        let temporary = tempfile::tempdir().unwrap();
        let network = network(&temporary, FakeKernel::new());
        let a = add(&network, "A").await;
        let b = add(&network, "B").await;
        assert!(network
            .refresh_subscription_by_id(Some(&b), true)
            .await
            .unwrap_err()
            .contains("文件订阅"));
        {
            let mut state = network.state.lock().unwrap();
            let active_file = state.index.snapshot_file.clone();
            let mut snapshot = state.snapshot.clone().unwrap();
            snapshot.label = "B 更新".into();
            snapshot.kind = "url".into();
            snapshot.nodes.pop();
            snapshot.updated_at += 1;
            state.index = network
                .persistence
                .update_inactive(
                    &state.index,
                    &b,
                    &snapshot,
                    Some("https://example.invalid/sub?fake=1"),
                )
                .unwrap();
            assert_eq!(state.index.snapshot_file, active_file);
            assert_eq!(
                state.index.selected_subscription_id.as_deref(),
                Some(a.as_str())
            );
            let mut projected = state.index.clone();
            projected.select(&b).unwrap();
            assert_eq!(
                network.persistence.url(&projected).unwrap().as_deref(),
                Some("https://example.invalid/sub?fake=1")
            );
            assert!(network.persistence.url(&state.index).unwrap().is_none());
            let updated_file = projected.snapshot_file.clone();
            let raw = network
                .persistence
                .store
                .get("network/v1/state")
                .unwrap()
                .unwrap();
            assert!(!raw.contains("example.invalid"));
            state.index = network
                .persistence
                .update_inactive(
                    &state.index,
                    &b,
                    &snapshot,
                    Some("https://example.invalid/sub?fake=2"),
                )
                .unwrap();
            assert_ne!(
                state
                    .index
                    .subscriptions
                    .iter()
                    .find(|entry| entry.id == b)
                    .unwrap()
                    .snapshot_file,
                updated_file
            );
        }
        network.select_subscription(&b).await.unwrap();
        assert_eq!(network.status().unwrap().nodes.len(), 1);
        network.remove_subscription_by_id(Some(&a)).await.unwrap();
        assert_eq!(network.status().unwrap().subscriptions.len(), 1);
        network.remove_subscription().await.unwrap();
        assert_eq!(
            std::fs::read_dir(temporary.path().join("network"))
                .unwrap()
                .count(),
            0
        );
    }
    #[tokio::test]
    async fn legacy_single_subscription_upgrades_and_future_snapshots_are_protected() {
        let temporary = tempfile::tempdir().unwrap();
        let network = network(&temporary, FakeKernel::new());
        add(&network, "旧订阅").await;
        let mut raw: serde_json::Value = serde_json::from_str(
            &network
                .persistence
                .store
                .get("network/v1/state")
                .unwrap()
                .unwrap(),
        )
        .unwrap();
        raw["version"] = 1.into();
        raw.as_object_mut().unwrap().remove("subscriptions");
        raw.as_object_mut()
            .unwrap()
            .remove("selectedSubscriptionId");
        network
            .persistence
            .store
            .set("network/v1/state", &raw.to_string())
            .unwrap();
        let (loaded, snapshot) = network.persistence.load().unwrap();
        assert_eq!(loaded.subscriptions.len(), 1);
        assert_eq!(snapshot.unwrap().label, "旧订阅");
        network.persistence.save_index(&loaded).unwrap();
        assert_eq!(network.persistence.load().unwrap().0.version, 2);
        raw["version"] = 3.into();
        network
            .persistence
            .store
            .set("network/v1/state", &raw.to_string())
            .unwrap();
        assert!(network.persistence.load().err().unwrap().contains("较新版本"));
        network.persistence.save_index(&loaded).unwrap();
        let mut future = network.state.lock().unwrap().snapshot.clone().unwrap();
        future.version = 2;
        let mut updated = loaded.clone();
        network
            .persistence
            .replace(&loaded, &mut updated, &future, None)
            .unwrap();
        let (index, snapshot) = network.persistence.load().unwrap();
        assert!(snapshot.is_none());
        let id = index.selected_subscription_id.as_deref().unwrap();
        assert!(index.require_editable(id).unwrap_err().contains("较新版本"));
        let reopened = super::runtime::network(&temporary, FakeKernel::new());
        let status = reopened.status().unwrap();
        assert!(status.subscriptions[0].requires_upgrade);
        assert!(reopened.remove_subscription().await.is_err());
        assert!(reopened.refresh_subscription(true).await.is_err());
        assert_eq!(status.selected_subscription_id.as_deref(), Some(id));
    }

    #[tokio::test]
    async fn missing_subscription_snapshot_only_disables_its_own_route() {
        let temporary = tempfile::tempdir().unwrap();
        let original = network(&temporary, FakeKernel::new());
        let selected = add(&original, "当前订阅").await;
        let missing = add(&original, "缺失的备用订阅").await;
        original.set_enabled(true).await.unwrap();
        let saved = original.state.lock().unwrap().index.clone();
        let missing_file = saved.subscriptions.iter().find(|entry| entry.id == missing)
            .unwrap().snapshot_file.as_ref().unwrap();
        let directory = temporary.path().join("network");
        std::fs::remove_file(directory.join(missing_file)).unwrap();
        let reopened = network(&temporary, FakeKernel::new());
        let status = reopened.status().unwrap();
        assert_eq!(status.selected_subscription_id.as_deref(), Some(selected.as_str()));
        assert_eq!(status.subscriptions.len(), 2);
        assert!(status.subscriptions[1].error.is_some());
        assert!(reopened.select_subscription(&missing).await.is_err());
        assert!(reopened.acquire_pool().await.unwrap().0.is_some());
        reopened.shutdown().await.unwrap();

        let backup = add(&original, "可用备用订阅").await;
        std::fs::remove_file(directory.join(saved.snapshot_file.unwrap())).unwrap();
        let reopened = network(&temporary, FakeKernel::new());
        let status = reopened.status().unwrap();
        assert!(status.settings.enabled);
        assert_eq!(status.selected_subscription_id.as_deref(), Some(selected.as_str()));
        assert!(status.nodes.is_empty());
        assert!(reopened.acquire_pool().await.is_err());
        assert!(reopened.select_subscription(&missing).await.is_err());
        assert!(reopened.select_subscription(&backup).await.unwrap().settings.enabled);
        assert!(reopened.acquire_pool().await.unwrap().0.is_some());
        assert!(reopened.remove_subscription_by_id(Some(&missing)).await.is_ok());
        reopened.shutdown().await.unwrap();
        original.shutdown().await.unwrap();
    }
    #[tokio::test]
    async fn cancelled_queued_starts_cannot_restart_after_disable_shutdown_or_subscription_switch()
    {
        for action in ["disable", "shutdown", "switch"] {
            let temporary = tempfile::tempdir().unwrap();
            let kernel = FakeKernel::new();
            let network = network(&temporary, kernel.clone());
            add(&network, "A").await;
            let b = add(&network, "B").await;
            let lifecycle = network.lifecycle.lock().await;
            let generation = network.runtime_generation.load(Ordering::SeqCst);
            let starting = network.clone();
            let start = tokio::spawn(async move { starting.ensure_runtime().await });
            tokio::task::yield_now().await;
            tokio::task::yield_now().await;
            start.abort();
            let stopping = network.clone();
            let stop = tokio::spawn(async move {
                match action {
                    "disable" => stopping.set_enabled(false).await.map(|_| ()),
                    "switch" => stopping.select_subscription(&b).await.map(|_| ()),
                    _ => stopping.shutdown().await,
                }
            });
            tokio::time::timeout(Duration::from_secs(1), async {
                while generation == network.runtime_generation.load(Ordering::SeqCst) {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            drop(lifecycle);
            stop.await.unwrap().unwrap();
            tokio::time::sleep(Duration::from_millis(20)).await;
            assert!(!kernel.running());
            assert_eq!(kernel.starts.load(Ordering::SeqCst), 1);
        }
    }
    #[tokio::test]
    async fn a_start_already_in_the_backend_is_retired_before_disable_completes() {
        let temporary = tempfile::tempdir().unwrap();
        let kernel = FakeKernel::new();
        let network = network(&temporary, kernel.clone());
        add(&network, "A").await;
        kernel.stall_start.store(true, Ordering::SeqCst);
        let starts = kernel.starts.load(Ordering::SeqCst);
        let starting = network.clone();
        let start = tokio::spawn(async move { starting.ensure_runtime().await });
        tokio::time::timeout(Duration::from_secs(1), async {
            while kernel.starts.load(Ordering::SeqCst) == starts {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        start.abort();
        let stopping = network.clone();
        let mut stop = tokio::spawn(async move { stopping.set_enabled(false).await });
        assert!(tokio::time::timeout(Duration::from_millis(30), &mut stop)
            .await
            .is_err());
        kernel.stall_start.store(false, Ordering::SeqCst);
        stop.await.unwrap().unwrap();
        assert!(!kernel.running());
        assert!(network.state.lock().unwrap().runtime.is_none());
    }
    #[tokio::test]
    async fn persistence_encrypts_snapshot_and_never_exports_credentials() {
        let temporary = tempfile::tempdir().unwrap();
        let kernel = FakeKernel::new();
        let network = network(&temporary, kernel);
        import(&network).await;
        let status = serde_json::to_string(&network.status().unwrap()).unwrap();
        assert!(!status.contains("example.invalid"));
        assert!(!status.contains("password"));
        let files: Vec<_> = std::fs::read_dir(temporary.path().join("network"))
            .unwrap()
            .collect();
        assert_eq!(files.len(), 1);
        let raw = std::fs::read(files[0].as_ref().unwrap().path()).unwrap();
        assert!(!String::from_utf8_lossy(&raw).contains("example.invalid"));
        let reloaded = Network::new(
            network.persistence.store.clone(),
            Arc::new(crate::vault::MemoryVault::default()),
            temporary.path().join("network"),
            FakeKernel::new(),
        )
        .unwrap();
        assert_eq!(reloaded.status().unwrap().nodes.len(), 2);
    }
    #[tokio::test]
    async fn route_lease_pins_node_and_disable_waits_for_full_response() {
        let temporary = tempfile::tempdir().unwrap();
        let kernel = FakeKernel::new();
        let network = network(&temporary, kernel.clone());
        import(&network).await;
        network.set_enabled(true).await.unwrap();
        let first = network.acquire().await.unwrap().unwrap();
        let first_node = network.status().unwrap().current_node_id.unwrap();
        let second_node = network
            .status()
            .unwrap()
            .nodes
            .into_iter()
            .find(|n| n.id != first_node)
            .unwrap()
            .id;
        network
            .select_node(second_node.clone(), true)
            .await
            .unwrap();
        let second = network.acquire().await.unwrap().unwrap();
        assert_ne!(first.username, second.username);
        assert_ne!(first.cache_key, second.cache_key);
        assert_eq!(first.password, second.password);
        first.lease.record_business(false, true);
        first.lease.record_business(false, true);
        let first_health = network
            .status()
            .unwrap()
            .nodes
            .into_iter()
            .find(|n| n.id == first_node)
            .unwrap();
        assert_eq!(first_health.failure_count, 0);
        assert_eq!(first_health.business_failures, 1);
        drop(second);
        let off_network = network.clone();
        let mut off = tokio::spawn(async move { off_network.set_enabled(false).await });
        assert!(tokio::time::timeout(Duration::from_millis(50), &mut off)
            .await
            .is_err());
        assert!(kernel.running());
        drop(first);
        off.await.unwrap().unwrap();
        assert!(!kernel.running());
        assert!(network.acquire().await.unwrap().is_none());
    }
    #[tokio::test]
    async fn failed_initial_start_does_not_enable_or_bypass_the_switch() {
        let temporary = tempfile::tempdir().unwrap();
        let kernel = FakeKernel::new();
        let network = network(&temporary, kernel.clone());
        import(&network).await;
        let mut settings = network.status().unwrap().settings;
        settings.enabled = true;
        assert!(network.save_settings(settings).await.is_err());
        kernel.fail.store(true, Ordering::SeqCst);
        assert!(network.set_enabled(true).await.is_err());
        assert!(!network.status().unwrap().settings.enabled);
        kernel.fail.store(false, Ordering::SeqCst);
        network.set_enabled(true).await.unwrap();
        let shutdown = network.prepare_shutdown().await.unwrap();
        assert!(network.acquire().await.is_err());
        assert!(network.retry().await.is_err());
        drop(shutdown);
        assert!(network.acquire().await.unwrap().is_some());
        network.set_enabled(false).await.unwrap();
    }
    #[tokio::test]
    async fn candidate_start_failure_preserves_previous_snapshot_and_restarts_it() {
        let temporary = tempfile::tempdir().unwrap();
        let kernel = FakeKernel::new();
        let network = network(&temporary, kernel.clone());
        import(&network).await;
        network.set_enabled(true).await.unwrap();
        let before = network.persistence.store.get("network/v1/state").unwrap();
        let old_ids: Vec<_> = network
            .status()
            .unwrap()
            .nodes
            .iter()
            .map(|n| n.id.clone())
            .collect();
        *kernel.reject_server.lock().unwrap() = Some("bad.invalid".into());
        let yaml = String::from_utf8(fixture())
            .unwrap()
            .replace("example.invalid", "bad.invalid");
        let added = network
            .import_subscription(SubscriptionInput {
                url: None,
                yaml: Some(yaml),
                name: Some("不兼容的假候选".into()),
            })
            .await
            .unwrap();
        assert_eq!(added.subscriptions.len(), 2);
        let candidate = added.subscriptions.last().unwrap().id.clone();
        assert!(network.select_subscription(&candidate).await.is_err());
        let status = network.status().unwrap();
        assert_eq!(
            status
                .nodes
                .iter()
                .map(|n| n.id.clone())
                .collect::<Vec<_>>(),
            old_ids
        );
        assert!(status.kernel_running);
        assert!(status.settings.enabled);
        assert!(!status.pending_update);
        let saved: serde_json::Value = serde_json::from_str(
            &network
                .persistence
                .store
                .get("network/v1/state")
                .unwrap()
                .unwrap(),
        )
        .unwrap();
        let prior: serde_json::Value = serde_json::from_str(&before.unwrap()).unwrap();
        assert_eq!(saved["snapshotFile"], prior["snapshotFile"]);
        assert!(network.acquire().await.unwrap().is_some());
        network.set_enabled(false).await.unwrap();
    }
    #[tokio::test]
    async fn phase3_auto_rechecks_a_cold_backup_but_never_bypasses_fixed_or_excluded_nodes() {
        for mode in ["fixed", "excluded", "auto"] {
            let temp = tempfile::tempdir().unwrap();
            let network = network(&temp, FakeKernel::new());
            import(&network).await;
            network.background.store(true, Ordering::SeqCst);
            let status = network.set_enabled(true).await.unwrap();
            let id = status.current_node_id.unwrap();
            let other = status.nodes.iter().find(|n| n.id != id).unwrap().id.clone();
            if mode == "fixed" {
                network.select_node(id.clone(), true).await.unwrap();
            } else if mode == "excluded" {
                let mut settings = status.settings;
                settings.excluded_node_ids.push(other.clone());
                network.save_settings(settings).await.unwrap();
            }
            for _ in 0..3 {
                let route = network.acquire().await.unwrap().unwrap();
                assert_eq!(route.lease.node_id, id);
                route.lease.record_business(false, true);
            }
            let next = network.acquire().await.unwrap().unwrap();
            assert_eq!(next.lease.node_id, if mode == "auto" { other } else { id });
            let status = network.status().unwrap();
            assert_eq!(status.nodes.iter().filter(|n| n.delay_ms.is_some()).count(), if mode == "auto" { 2 } else { 1 });
        }
    }

    #[tokio::test]
    async fn phase3_a_fresh_backup_is_not_probed_twice_and_cooldown_stops_automatic_checks() {
        let temp = tempfile::tempdir().unwrap();
        let network = network(&temp, FakeKernel::new());
        import(&network).await;
        network.background.store(true, Ordering::SeqCst);
        let status = network.set_enabled(true).await.unwrap();
        let id = status.current_node_id.unwrap();
        let other = status.nodes.iter().find(|n| n.id != id).unwrap().id.clone();
        network.check_nodes(Some(vec![other.clone()])).await.unwrap();
        for _ in 0..3 {
            network.acquire().await.unwrap().unwrap().lease.record_business(false, true);
        }
        assert_eq!(network.acquire().await.unwrap().unwrap().lease.node_id, other);
        {
            let mut state = network.state.lock().unwrap();
            let backup = state.index.health.get_mut(&other).unwrap();
            assert_eq!(backup.successful_checks, 1);
            for _ in 0..3 { backup.record(None, crate::now() - 200); }
        }
        assert!(!network.background_due_nodes().contains(&other));
        network.run_node_checks(Some(vec![other.clone()]), false).await.unwrap();
        assert_eq!(network.state.lock().unwrap().index.health[&other].successful_checks, 1);
        network.check_nodes(Some(vec![other.clone()])).await.unwrap();
        assert_eq!(network.state.lock().unwrap().index.health[&other].successful_checks, 2);
    }

    #[tokio::test]
    async fn phase3_manual_check_runs_during_a_sweep_and_an_older_probe_cannot_clear_a_new_failure() {
        let temp = tempfile::tempdir().unwrap();
        let network = network(&temp, FakeKernel::new());
        import(&network).await;
        network.background.store(true, Ordering::SeqCst);
        let status = network.set_enabled(true).await.unwrap();
        let route = network.acquire().await.unwrap().unwrap();
        let id = route.lease.node_id.clone();
        let other = status.nodes.iter().find(|n| n.id != id).unwrap().id.clone();
        let slots = network.probe_slots.acquire_many(4).await.unwrap();
        let checking = network.clone();
        let first = id.clone();
        let timer = tokio::spawn(async move { checking.run_node_checks(Some(vec![first]), false).await });
        wait_for_probe(&network, &id).await;
        route.lease.record_business(false, true);
        let checking = network.clone();
        let second = other.clone();
        let batch = tokio::spawn(async move { checking.check_nodes(Some(vec![second])).await });
        wait_for_probe(&network, &other).await;
        let progress = network.status().unwrap().manual_check.unwrap();
        assert_eq!((progress.completed, progress.total), (0, 1));
        drop(slots);
        timer.await.unwrap().unwrap();
        batch.await.unwrap().unwrap();
        assert!(network.state.lock().unwrap().probe_due.contains(&id));
        assert!(network.status().unwrap().manual_check.is_none());
        let retried = network.retry().await.unwrap();
        assert!(!retried.nodes.iter().any(|n| n.recheck_pending));
        assert_eq!(network.state.lock().unwrap().index.health[&id].successful_checks, 3);
    }

    #[tokio::test]
    async fn phase3_failed_download_only_reports_source_and_category_and_keeps_the_original() {
        let temp = tempfile::tempdir().unwrap();
        let mut network = network(&temp, FakeKernel::new());
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let proxy = format!("http://{}", listener.local_addr().unwrap());
        Arc::get_mut(&mut network).unwrap().system_http =
            crate::upstream_http::with_proxy(Arc::new(Mutex::new(proxy)));
        import(&network).await;
        let status = network.status().unwrap();
        drop(listener);
        let error = network.import_subscription(SubscriptionInput {
            url: Some("https://fixture.invalid/sub?token=public-secret".into()), yaml: None, name: None,
        }).await.unwrap_err();
        assert!(error.contains("Windows 静态代理") && error.contains("订阅下载失败"));
        assert!(!error.contains("fixture") && !error.contains("public-secret") && !error.contains("127.0.0.1"));
        assert_eq!(network.status().unwrap().selected_subscription_id, status.selected_subscription_id);
        assert_eq!(network.status().unwrap().subscriptions.len(), 1);
    }

    #[tokio::test]
    async fn phase3_generic_success_cannot_erase_repeated_codex_transport_failures() {
        let temp = tempfile::tempdir().unwrap();
        let network = network(&temp, FakeKernel::new());
        import(&network).await;
        network.background.store(true, Ordering::SeqCst);
        network.set_enabled(true).await.unwrap();
        let pinned = network.acquire().await.unwrap().unwrap();
        let original = pinned.lease.node_id.clone();
        for _ in 0..3 {
            let route = network.acquire().await.unwrap().unwrap();
            assert_eq!(route.lease.node_id, original);
            route.lease.record_business(false, true);
            route.lease.record_business(false, true);
            network.check_nodes(None).await.unwrap();
        }
        let next = network.acquire().await.unwrap().unwrap();
        assert_ne!(next.lease.node_id, original);
        assert_eq!(pinned.lease.node_id, original);
        let status = network.status().unwrap();
        let first = status.nodes.iter().find(|n| n.id == original).unwrap();
        assert_eq!((first.delay_ms, first.failure_count, first.business_failures), (Some(12), 0, 3));
        assert!(status.last_switch_reason.unwrap().contains("Codex"));
        pinned.lease.record_business(true, false);
        assert_eq!(network.acquire().await.unwrap().unwrap().cache_key, next.cache_key);
    }

    #[tokio::test]
    async fn phase3_fixed_node_is_rechecked_after_cooldown_without_an_extra_manual_test() {
        let temp = tempfile::tempdir().unwrap();
        let network = network(&temp, FakeKernel::new());
        import(&network).await;
        network.background.store(true, Ordering::SeqCst);
        let id = network.set_enabled(true).await.unwrap().nodes[0].id.clone();
        network.select_node(id.clone(), true).await.unwrap();
        {
            let mut state = network.state.lock().unwrap();
            let health = state.index.health.entry(id.clone()).or_default();
            for _ in 0..3 { health.record(None, crate::now() - COOLDOWN_SECS); }
        }
        assert_eq!(network.acquire().await.unwrap().unwrap().lease.node_id, id);
        assert_eq!(network.state.lock().unwrap().index.health[&id].successful_checks, 1);
    }

    #[tokio::test]
    async fn phase3_due_order_survives_batch_filtering_and_skips_duplicates() {
        let temp = tempfile::tempdir().unwrap();
        let network = network(&temp, FakeKernel::new());
        let yaml = (0..8).fold("proxies:\n".to_owned(), |s, i| {
            s + &format!(" - {{name: 'US {i}', type: http, server: n{i}.invalid, port: 443}}\n")
        });
        network.import_subscription(SubscriptionInput { url: None, yaml: Some(yaml), name: None }).await.unwrap();
        network.background.store(true, Ordering::SeqCst);
        let id = network.set_enabled(true).await.unwrap().nodes[7].id.clone();
        network.select_node(id.clone(), false).await.unwrap();
        let mut due = network.background_due_nodes();
        assert_eq!(due.first(), Some(&id));
        due.push(id.clone());
        let slots = network.probe_slots.acquire_many(4).await.unwrap();
        let check = network.clone();
        let batch = tokio::spawn(async move { check.run_node_checks(Some(due), false).await });
        tokio::time::timeout(Duration::from_secs(2), async {
            while network.probe_locks.lock().unwrap().len() < 4 { tokio::task::yield_now().await; }
        }).await.unwrap();
        assert!(network.probe_locks.lock().unwrap().contains_key(&id));
        drop(slots);
        batch.await.unwrap().unwrap();
        assert_eq!(network.state.lock().unwrap().index.health[&id].successful_checks, 1);
    }

    #[tokio::test]
    async fn cancelling_manual_batch_keeps_due_business_probe_and_current_lease() {
        let temporary = tempfile::tempdir().unwrap();
        let kernel = FakeKernel::new();
        let network = network(&temporary, kernel.clone());
        import(&network).await;
        // Prevent the timer from satisfying the business recheck in our place.
        network.background.store(true, Ordering::SeqCst);
        network.set_enabled(true).await.unwrap();
        let current = network.acquire().await.unwrap().unwrap();
        let id = current.lease.node_id.clone();
        current.lease.record_business(false, true);
        let slots = network.probe_slots.acquire_many(4).await.unwrap();
        let checking = network.clone();
        let selected = id.clone();
        let batch = tokio::spawn(async move { checking.check_nodes(Some(vec![selected])).await });
        wait_for_probe(&network, &id).await;
        network.cancel_node_checks();
        tokio::time::timeout(Duration::from_secs(2), batch)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        {
            let state = network.state.lock().unwrap();
            assert!(state.probe_due.contains(&id));
            assert_eq!(state.index.health[&id].consecutive_failures, 0);
            assert_eq!(state.index.health[&id].successful_checks, 1);
        }
        drop(slots);
        let next = network.acquire().await.unwrap().unwrap();
        assert_eq!(current.cache_key, next.cache_key);
        assert_eq!(network.active.load(Ordering::SeqCst), 2);
        {
            let state = network.state.lock().unwrap();
            assert!(!state.probe_due.contains(&id));
            assert_eq!(state.index.health[&id].successful_checks, 2);
        }
        drop(next);
        drop(current);
        network.set_enabled(false).await.unwrap();
        assert!(!kernel.running());
    }

    async fn wait_for_probe(network: &Network, id: &str) {
        tokio::time::timeout(Duration::from_secs(2), async {
            while !network
                .probe_locks
                .lock()
                .unwrap()
                .get(id)
                .is_some_and(|entry| entry.lock.try_lock().is_err())
            {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("probe did not acquire the per-node lock");
    }

    #[tokio::test]
    async fn stopping_a_manual_batch_spares_inflight_business_and_scheduled_probes() {
        let temporary = tempfile::tempdir().unwrap();
        let network = network(&temporary, FakeKernel::new());
        import(&network).await;
        network.background.store(true, Ordering::SeqCst);
        let status = network.set_enabled(true).await.unwrap();
        let current = status.current_node_id.unwrap();
        let other = status
            .nodes
            .into_iter()
            .find(|n| n.id != current)
            .unwrap()
            .id;
        let slots = network.probe_slots.acquire_many(4).await.unwrap();
        let business = network.clone();
        let request = tokio::spawn(async move { business.acquire().await });
        wait_for_probe(&network, &current).await;
        let manual = network.clone();
        let id = other.clone();
        let batch = tokio::spawn(async move { manual.check_nodes(Some(vec![id])).await });
        wait_for_probe(&network, &other).await;
        network.cancel_node_checks();
        tokio::time::timeout(Duration::from_secs(2), batch)
            .await
            .unwrap()
            .unwrap()
            .unwrap();

        let scheduled = network.clone();
        let id = other.clone();
        let timer = tokio::spawn(async move {
            scheduled
                .background_check(Some(vec![id]), Duration::from_secs(5))
                .await;
        });
        wait_for_probe(&network, &other).await;
        network.cancel_node_checks(); // A late second click still targets only manual work.
        drop(slots);
        let route = request.await.unwrap().unwrap().unwrap();
        assert_eq!(route.lease.node_id, current);
        drop(route);
        timer.await.unwrap();
        assert!(network
            .status()
            .unwrap()
            .nodes
            .iter()
            .all(|n| n.delay_ms == Some(12)));
        network.set_enabled(false).await.unwrap();
    }

    #[tokio::test]
    async fn shutdown_stops_pending_recheck_without_counting_a_node_failure() {
        let temporary = tempfile::tempdir().unwrap();
        let kernel = FakeKernel::new();
        let network = network(&temporary, kernel.clone());
        import(&network).await;
        network.background.store(true, Ordering::SeqCst);
        network.set_enabled(true).await.unwrap();
        let existing = network.acquire().await.unwrap().unwrap();
        let id = existing.lease.node_id.clone();
        existing.lease.record_business(false, true);
        let _slots = network.probe_slots.acquire_many(4).await.unwrap();
        let business = network.clone();
        let request = tokio::spawn(async move { business.acquire().await });
        wait_for_probe(&network, &id).await;
        let stopping = network.clone();
        let shutdown = tokio::spawn(async move { stopping.shutdown().await });
        let result = tokio::time::timeout(Duration::from_secs(2), request)
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(result, Err(error) if error.contains("正在关闭")));
        assert!(kernel.running() && !shutdown.is_finished());
        {
            let state = network.state.lock().unwrap();
            assert!(state.probe_due.contains(&id));
            assert_eq!(state.index.health[&id].failed_checks, 0);
        }
        drop(existing);
        shutdown.await.unwrap().unwrap();
        assert!(!kernel.running());
    }

    #[tokio::test]
    async fn disabling_cancels_the_unauthenticated_probe_batch() {
        let temporary = tempfile::tempdir().unwrap();
        let kernel = FakeKernel::new();
        let network = network(&temporary, kernel.clone());
        import(&network).await;
        network.set_enabled(true).await.unwrap();
        kernel.stall_probe.store(true, Ordering::SeqCst);
        let checking = network.clone();
        let check = tokio::spawn(async move { checking.check_nodes(None).await });
        tokio::time::sleep(Duration::from_millis(30)).await;
        tokio::time::timeout(Duration::from_secs(2), network.set_enabled(false))
            .await
            .unwrap()
            .unwrap();
        check.await.unwrap().unwrap();
        assert!(!kernel.running());
    }
    #[tokio::test]
    async fn system_pool_lease_also_blocks_enable_until_old_request_finishes() {
        let temporary = tempfile::tempdir().unwrap();
        let kernel = FakeKernel::new();
        let network = network(&temporary, kernel.clone());
        import(&network).await;
        let (route, system) = network.acquire_pool().await.unwrap();
        assert!(route.is_none());
        let on_network = network.clone();
        let mut on = tokio::spawn(async move { on_network.set_enabled(true).await });
        assert!(tokio::time::timeout(Duration::from_millis(50), &mut on)
            .await
            .is_err());
        assert!(!kernel.running());
        drop(system);
        on.await.unwrap().unwrap();
        assert!(kernel.running());
        network.set_enabled(false).await.unwrap();
    }
    #[tokio::test]
    async fn failed_controlled_restart_is_latched_until_explicit_retry() {
        let temporary = tempfile::tempdir().unwrap();
        let kernel = FakeKernel::new();
        let network = network(&temporary, kernel.clone());
        import(&network).await;
        let _checks = network.checks.lock().await;
        network.set_enabled(true).await.unwrap();
        kernel.running.store(false, Ordering::SeqCst);
        kernel.fail.store(true, Ordering::SeqCst);
        let starts = kernel.starts.load(Ordering::SeqCst);
        assert!(network.acquire().await.is_err());
        assert!(network.acquire().await.is_err());
        assert_eq!(kernel.starts.load(Ordering::SeqCst), starts + 1);
        kernel.fail.store(false, Ordering::SeqCst);
        network.retry().await.unwrap();
        assert!(network.acquire().await.unwrap().is_some());
        network.set_enabled(false).await.unwrap();
    }
    #[tokio::test]
    async fn concurrent_same_node_checks_share_one_round_and_use_global_slots() {
        let temporary = tempfile::tempdir().unwrap();
        let kernel = FakeKernel::new();
        let network = network(&temporary, kernel);
        import(&network).await;
        let _checks = network.checks.lock().await;
        network.set_enabled(true).await.unwrap();
        let runtime = network.state.lock().unwrap().runtime.clone().unwrap();
        let id = network.status().unwrap().nodes[0].id.clone();
        let permits = network.probe_slots.acquire_many(4).await.unwrap();
        let a = network.clone();
        let ar = runtime.clone();
        let ai = id.clone();
        let first = tokio::spawn(async move { a.probe(&ar, &ai).await });
        let b = network.clone();
        let br = runtime.clone();
        let bi = id.clone();
        let second = tokio::spawn(async move { b.probe(&br, &bi).await });
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(!first.is_finished());
        assert!(!second.is_finished());
        drop(permits);
        assert_eq!(first.await.unwrap(), Some(12));
        assert_eq!(second.await.unwrap(), Some(12));
        assert_eq!(
            network.state.lock().unwrap().index.health[&id].successful_checks,
            1
        );
        network.set_enabled(false).await.unwrap();
    }
    #[test]
    fn foreign_vault_references_are_rejected_before_access_or_removal() {
        let temporary = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(&temporary.path().join("pool.sqlite")).unwrap());
        store.set("network/v1/state", r#"{"version":1,"settings":{"enabled":false,"mode":"auto","allowedRegions":[],"nodeOrder":[],"fixedNodeId":null,"excludedNodeIds":[],"regionOverrides":{}},"snapshotFile":null,"urlKey":"account/do-not-delete","currentNodeId":null,"health":{}}"#).unwrap();
        assert!(Network::new(
            store,
            Arc::new(crate::vault::MemoryVault::default()),
            temporary.path().join("network"),
            FakeKernel::new()
        )
        .is_err());
    }
    #[tokio::test]
    async fn background_checks_current_each_minute_and_backups_each_three() {
        let temporary = tempfile::tempdir().unwrap();
        let network = network(&temporary, FakeKernel::new());
        import(&network).await;
        let current = network.status().unwrap().current_node_id.unwrap();
        {
            let mut state = network.state.lock().unwrap();
            let ids: Vec<_> = state
                .snapshot
                .as_ref()
                .unwrap()
                .nodes
                .iter()
                .map(|n| n.id.clone())
                .collect();
            for id in ids {
                state
                    .index
                    .health
                    .entry(id)
                    .or_default()
                    .record(Some(12), crate::now() - 100);
            }
        }
        assert_eq!(network.background_due_nodes(), vec![current]);
    }
    #[tokio::test]
    async fn nested_check_pauses_resume_only_after_last_guard_in_either_drop_order() {
        for outer_first in [false, true] {
            let temporary = tempfile::tempdir().unwrap();
            let network = network(&temporary, FakeKernel::new());
            let original = network.check_cancel.lock().unwrap().clone();
            let mut outer = Some(network.pause_background_checks());
            let mut inner = Some(network.pause_checks());
            assert_eq!(network.checks_paused.load(Ordering::SeqCst), 2);
            assert!(original.is_cancelled());

            if outer_first {
                drop(outer.take());
            } else {
                drop(inner.take());
            }
            assert_eq!(network.checks_paused.load(Ordering::SeqCst), 1);
            // Even the explicit retry-resume path cannot override a live pause.
            network.resume_checks();
            assert!(network.check_cancel.lock().unwrap().is_cancelled());
            // With no subscription this would fail if a prematurely resumed
            // check reached its ordinary validation or tried to start a kernel.
            assert!(network.check_nodes(None).await.is_ok());

            drop(outer.take());
            drop(inner.take());
            assert_eq!(network.checks_paused.load(Ordering::SeqCst), 0);
            assert!(!network.check_cancel.lock().unwrap().is_cancelled());
            assert!(original.is_cancelled());

            // Shutdown still releases the count without restarting probes;
            // a later explicit retry can then resume after stopping is cleared.
            let stopped = network.pause_background_checks();
            network.stopping.store(true, Ordering::SeqCst);
            drop(stopped);
            assert_eq!(network.checks_paused.load(Ordering::SeqCst), 0);
            assert!(network.check_cancel.lock().unwrap().is_cancelled());
            network.stopping.store(false, Ordering::SeqCst);
            network.resume_checks();
            assert!(!network.check_cancel.lock().unwrap().is_cancelled());
        }
    }
    #[tokio::test]
    async fn background_budget_cancels_unfinished_probes_without_consuming_health_rounds() {
        let temporary = tempfile::tempdir().unwrap();
        let kernel = FakeKernel::new();
        let network = network(&temporary, kernel.clone());
        import(&network).await;
        // Drive one pass directly so this test need not wait a production minute.
        network.background.store(true, Ordering::SeqCst);
        network.set_enabled(true).await.unwrap();
        kernel.stall_probe.store(true, Ordering::SeqCst);
        tokio::time::timeout(
            Duration::from_secs(2),
            network.background_check(None, Duration::from_millis(40)),
        )
        .await
        .unwrap();
        assert!(!network.checking.load(Ordering::SeqCst));
        assert!(network.checks.try_lock().is_ok());
        assert!(network.routes.try_write().is_ok());
        assert!(network
            .status()
            .unwrap()
            .nodes
            .iter()
            .all(|n| n.failure_count == 0 && n.last_checked_at.is_none()));
        assert_eq!(network.background_due_nodes().len(), 2);
        network.set_enabled(false).await.unwrap();
    }
}
