use super::*;
use crate::tests::{add, fixture};
use axum::{
    extract::State,
    http::{HeaderMap, StatusCode},
    routing::get,
    Json,
};
use std::sync::atomic::{AtomicUsize, Ordering};

#[tokio::test]
async fn free_plan_is_retained_from_own_authorization_even_when_quota_is_missing() {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD,Engine};
    let (_temporary,accounts)=fixture();
    let account_id="free-public-fixture";
    let jwt=format!("fixture.{}.fixture",URL_SAFE_NO_PAD.encode(json!({"email":"free@example.test","https://api.openai.com/auth":{"chatgpt_account_id":account_id,"chatgpt_plan_type":"free"}}).to_string()));
    let tokens=Tokens {access_token:"public-fixture-access".into(),refresh_token:"public-fixture-refresh".into(),id_token:jwt,expires_at:now()+3600};
    let account=accounts.accept_login(tokens,None).await.unwrap();
    assert!(account.quota.is_none());
    let plan=accounts.store.get(&format!("account-plan/v1/{}",account.id)).unwrap().unwrap();
    assert_eq!(crate::subscription::label_code(&plan),"Free");
}

#[test]
fn ten_minute_due_boundary_and_clock_rollback() {
    assert!(!due(Some(1000), 1599));
    assert!(due(Some(1000), 1600));
    assert!(due(None, 1000));
    assert!(due(Some(1001), 1000));
}

#[tokio::test]
async fn quota_scan_discovers_accounts_skips_fresh_and_manual_resets_due_time() {
    let count = Arc::new(AtomicUsize::new(0));
    let handler_count = count.clone();
    let server = axum::Router::new().route(
        "/usage",
        get(move || {
            let count = handler_count.clone();
            async move {
                count.fetch_add(1, Ordering::SeqCst);
                Json(
                    json!({"plan_type":"plus","rate_limit":{"primary_window":{"used_percent":25}}}),
                )
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (_dir, mut accounts) = fixture();
    Arc::get_mut(&mut accounts).unwrap().quota_endpoint =
        format!("http://{}/usage", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, server).await.unwrap() });
    add(&accounts, "a");
    let mut account = accounts.store.account("a").unwrap();
    account.quota = Some(json!({"updatedAt":now(),"rateLimit":{}}));
    accounts.store.save_account(&account).unwrap();
    accounts.refresh_due_quotas().await.unwrap();
    assert_eq!(count.load(Ordering::SeqCst), 0);
    account.quota.as_mut().unwrap()["updatedAt"] = json!(now() - 600);
    accounts.store.save_account(&account).unwrap();
    accounts.refresh_due_quotas().await.unwrap();
    assert_eq!(count.load(Ordering::SeqCst), 1);
    accounts.quota("a").await.unwrap(); // Manual refresh bypasses the interval.
    accounts.refresh_due_quotas().await.unwrap();
    assert_eq!(count.load(Ordering::SeqCst), 2);
    add(&accounts, "new");
    for id in ["reauth", "deleting"] {
        add(&accounts, id);
        let mut account = accounts.store.account(id).unwrap();
        account.state = id.into();
        accounts.store.save_account(&account).unwrap();
    }
    accounts.refresh_due_quotas().await.unwrap();
    assert_eq!(count.load(Ordering::SeqCst), 3);
    assert!(accounts.store.account("new").unwrap().quota.is_some());
    add(&accounts, "stale-window");
    let mut stale = accounts.store.account("stale-window").unwrap();
    stale.quota = Some(json!({"updatedAt":now(),"rateLimit":{
        "primary_window":{"used_percent":8,"fusionObservedAt":now()-7200}
    }}));
    accounts.store.save_account(&stale).unwrap();
    accounts.refresh_due_quotas().await.unwrap();
    accounts.refresh_due_quotas().await.unwrap();
    assert_eq!(count.load(Ordering::SeqCst), 4);
    assert_eq!(crate::scheduler::remaining(&accounts.store.account("stale-window").unwrap()), Some(75.0));
    server.abort();
}

#[tokio::test]
async fn positive_quota_reconciles_only_a_verified_subscription_cooldown() {
    let app = axum::Router::new().route("/usage", get(|| async {
        Json(json!({"rate_limit":{"allowed":true,"limit_reached":false,
            "primary_window":{"used_percent":29,"reset_at":now()+86400},"secondary_window":null}}))
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (_dir, mut accounts) = fixture();
    Arc::get_mut(&mut accounts).unwrap().quota_endpoint =
        format!("http://{}/usage", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    for id in ["exhausted", "recovered", "retry-after", "unknown", "partial"] {
        add(&accounts, id);
    }
    let mut exhausted = accounts.store.account("exhausted").unwrap();
    exhausted.quota = Some(json!({"updatedAt":now(),"rateLimit":{"allowed":false,
        "primary_window":{"used_percent":100,"reset_at":now()+1800}}}));
    accounts.store.save_account(&exhausted).unwrap();
    let mut partial = accounts.store.account("partial").unwrap();
    partial.quota = Some(json!({"updatedAt":now(),"rateLimit":{
        "secondary_window":{"used_percent":100,"reset_at":now()+3600}}}));
    accounts.store.save_account(&partial).unwrap();
    for (id, floor) in [("recovered", 1), ("retry-after", 120), ("partial", 1)] {
        accounts.record_failure(id, 429, 3600, Some(floor)).await.unwrap();
        let mut account = accounts.store.account(id).unwrap();
        let cooldown = account.quota_cooldown.as_mut().unwrap();
        cooldown.observed_at_ms -= 2000;
        if id == "recovered" {
            cooldown.retry_until = now() - 1;
        }
        accounts.store.save_account(&account).unwrap();
    }
    accounts.mark_failure("unknown", 429, 3600).await.unwrap();
    let scheduler = crate::scheduler::Scheduler::new(accounts.store.clone());
    let blocked = scheduler.acquire_portable_observed(Some("exhausted"), false, |_| {}).await.err().unwrap();
    assert!(blocked.contains("2 个额度已用尽、3 个限流冷却中"), "{blocked}");
    for id in ["recovered", "retry-after", "unknown", "partial"] {
        accounts.quota(id).await.unwrap();
    }
    let backup = scheduler.acquire_portable_observed(Some("exhausted"), false, |_| {}).await.unwrap();
    assert_eq!(backup.account.id, "recovered");
    assert_eq!(backup.selection, crate::scheduler::SelectionReason::UnavailableSwitch);
    assert!(accounts.store.account("recovered").unwrap().quota_cooldown.is_none());
    assert!((now()+110..=now()+120).contains(&accounts.store.account("retry-after").unwrap().cooldown_until));
    for id in ["unknown", "partial"] {
        accounts.quota(id).await.unwrap();
        assert!(accounts.store.account(id).unwrap().cooldown_until > now()+3500);
    }
    server.abort();
}

#[tokio::test]
async fn failed_quota_preserves_snapshot_and_waits_next_interval() {
    let calls = Arc::new(AtomicUsize::new(0));
    let handler_calls = calls.clone();
    let server = axum::Router::new().route(
        "/usage",
        get(move || {
            handler_calls.fetch_add(1, Ordering::SeqCst);
            async {
                (
                    StatusCode::BAD_GATEWAY,
                    "private response must not be stored",
                )
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (_dir, mut accounts) = fixture();
    Arc::get_mut(&mut accounts).unwrap().quota_endpoint =
        format!("http://{}/usage", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, server).await.unwrap() });
    add(&accounts, "a");
    let mut account = accounts.store.account("a").unwrap();
    account.quota =
        Some(json!({"updatedAt":now()-1000,"rateLimit":{"primary_window":{"used_percent":13}},"subscription":{"expiresAt":1793750400,"checkedAt":1793678400}}));
    let original = account.quota.clone();
    accounts.store.save_account(&account).unwrap();
    assert!(accounts.quota("a").await.is_err());
    let failed = accounts.store.account("a").unwrap();
    assert_eq!(failed.quota, original);
    assert!(!failed.quota_error.unwrap().contains("private response"));
    accounts.refresh_due_quotas().await.unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(!accounts.quota_refreshing("a"));
    // Authorization failures before HTTP also preserve the snapshot and expose an error.
    accounts.vault.delete("account/a").unwrap();
    assert!(accounts.quota("a").await.is_err());
    assert_eq!(accounts.store.account("a").unwrap().quota, original);
    assert!(accounts.store.account("a").unwrap().quota_error.is_some());
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    server.abort();
}

#[tokio::test]
async fn quota_persists_only_matching_subscription_metadata_and_clears_missing_claims() {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
    let app = axum::Router::new().route("/usage", get(|headers: HeaderMap| async move {
        assert_eq!(headers["chatgpt-account-id"], "chatgpt-a");
        assert_eq!(headers["authorization"], "Bearer fake-access-token");
        Json(json!({"plan_type":"plus","rate_limit":{"primary_window":{"used_percent":25}}}))
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (dir, mut accounts) = fixture();
    Arc::get_mut(&mut accounts).unwrap().quota_endpoint = format!("http://{}/usage", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    add(&accounts, "a");
    let raw = accounts.vault.get("account/a").unwrap().unwrap();
    let mut tokens: Tokens = serde_json::from_str(&raw).unwrap();
    let payload = json!({"https://api.openai.com/auth":{"chatgpt_account_id":"chatgpt-a","chatgpt_plan_type":"plus","chatgpt_subscription_active_until":"2026-11-04T00:00:00Z","chatgpt_subscription_last_checked":"2026-11-03T04:00:00Z","private":"discard"}});
    tokens.id_token = format!("fixture.{}.signature", URL_SAFE_NO_PAD.encode(payload.to_string()));
    accounts.vault.set("account/a", &serde_json::to_string(&tokens).unwrap()).unwrap();
    accounts.store.bind("session:existing", "a").unwrap();
    accounts.quota("a").await.unwrap();
    let reopened = Store::open(&dir.path().join("pool.sqlite")).unwrap();
    let quota = reopened.account("a").unwrap().quota.unwrap();
    assert_eq!(quota["subscription"], json!({"expiresAt":1793750400,"checkedAt":1793678400}));
    let saved = quota.to_string();
    for secret in ["fake-access-token", "signature", "private", "discard", "https://api.openai.com/auth"] {
        assert!(!saved.contains(secret));
    }
    tokens.id_token = "fixture-without-metadata".into();
    accounts.vault.set("account/a", &serde_json::to_string(&tokens).unwrap()).unwrap();
    accounts.quota("a").await.unwrap();
    assert!(accounts.store.account("a").unwrap().quota.unwrap()["subscription"].is_null());
    assert_eq!(accounts.store.binding("session:existing").unwrap().as_deref(), Some("a"));
    assert_eq!(accounts.store.account("a").unwrap().state, "ready");
    server.abort();
}

#[derive(Clone)]
struct Gate {
    permits: Arc<tokio::sync::Semaphore>,
    arrived: tokio::sync::mpsc::UnboundedSender<String>,
    reset: i64,
    active: Arc<AtomicUsize>,
    peak: Arc<AtomicUsize>,
    calls: Arc<AtomicUsize>,
}
async fn gated(State(gate): State<Gate>, headers: HeaderMap) -> Json<Value> {
    let active = gate.active.fetch_add(1, Ordering::SeqCst) + 1;
    gate.peak.fetch_max(active, Ordering::SeqCst);
    gate.calls.fetch_add(1, Ordering::SeqCst);
    assert!(active <= 2);
    gate.arrived
        .send(headers["chatgpt-account-id"].to_str().unwrap().to_owned())
        .unwrap();
    gate.permits.acquire().await.unwrap().forget();
    gate.active.fetch_sub(1, Ordering::SeqCst);
    Json(json!({"rate_limit":{"allowed":true,"limit_reached":false,
        "primary_window":{"used_percent":42,"reset_at":gate.reset},
        "secondary_window":{"used_percent":35,"reset_at":gate.reset+86400}}}))
}
async fn setup_gate() -> (
    tempfile::TempDir,
    Arc<Accounts>,
    Gate,
    tokio::sync::mpsc::UnboundedReceiver<String>,
    tokio::task::JoinHandle<()>,
) {
    let (arrived, receiver) = tokio::sync::mpsc::unbounded_channel();
    let gate = Gate {
        reset: now() + 3600,
        permits: Arc::new(tokio::sync::Semaphore::new(0)),
        arrived,
        active: Arc::new(AtomicUsize::new(0)),
        peak: Arc::new(AtomicUsize::new(0)),
        calls: Arc::new(AtomicUsize::new(0)),
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (dir, mut accounts) = fixture();
    Arc::get_mut(&mut accounts).unwrap().quota_endpoint =
        format!("http://{}/usage", listener.local_addr().unwrap());
    let router = axum::Router::new()
        .route("/usage", get(gated))
        .with_state(gate.clone());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (dir, accounts, gate, receiver, server)
}

#[tokio::test]
async fn quota_single_flight_limits_two_and_survives_reader_cancellation_without_a_window() {
    let (_dir, accounts, gate, mut arrived, server) = setup_gate().await;
    for id in ["a", "b", "c", "d"] {
        add(&accounts, id);
    }
    let background = {
        let accounts = accounts.clone();
        tokio::spawn(async move { accounts.refresh_due_quotas().await })
    };
    let first = tokio::time::timeout(Duration::from_secs(3), arrived.recv())
        .await
        .unwrap()
        .unwrap();
    tokio::time::timeout(Duration::from_secs(3), arrived.recv())
        .await
        .unwrap()
        .unwrap();
    let id = first.strip_prefix("chatgpt-").unwrap().to_owned();
    let manual = {
        let accounts = accounts.clone();
        let id = id.clone();
        tokio::spawn(async move { accounts.quota(&id).await })
    };
    assert!(accounts.quota_refreshing(&id));
    assert!(
        tokio::time::timeout(Duration::from_millis(50), arrived.recv())
            .await
            .is_err()
    );
    background.abort(); // Independent tasks still persist their results.
    gate.permits.add_permits(4);
    manual.await.unwrap().unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        while ["a", "b", "c", "d"]
            .iter()
            .any(|id| accounts.quota_refreshing(id))
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(gate.calls.load(Ordering::SeqCst), 4);
    assert_eq!(gate.peak.load(Ordering::SeqCst), 2);
    accounts.refresh_due_quotas().await.unwrap();
    assert_eq!(gate.calls.load(Ordering::SeqCst), 4);
    for account in accounts.store.accounts().unwrap() {
        assert!(account.quota.is_some());
    }
    server.abort();
}

#[tokio::test]
async fn older_query_cannot_replace_newer_business_window_or_clear_its_cooldown() {
    let (_dir, accounts, gate, mut arrived, server) = setup_gate().await;
    add(&accounts, "a");
    accounts.record_failure("a", 429, 3600, Some(60)).await.unwrap();
    let mut account = accounts.store.account("a").unwrap();
    account.quota_cooldown.as_mut().unwrap().observed_at_ms -= 2000;
    accounts.store.save_account(&account).unwrap();
    let pending = {
        let accounts = accounts.clone();
        tokio::spawn(async move { accounts.quota("a").await })
    };
    tokio::time::timeout(Duration::from_secs(3), arrived.recv()).await.unwrap().unwrap();
    let at = chrono::Utc::now().timestamp_millis();
    let limits = json!({"primary_window":{"used_percent":100,"reset_at":gate.reset}});
    assert!(save_business_windows(&mut account, &limits, at - 2000, at));
    accounts.store.save_account(&account).unwrap();
    gate.permits.add_permits(1);
    pending.await.unwrap().unwrap();
    let saved = accounts.store.account("a").unwrap();
    let r = &saved.quota.as_ref().unwrap()["rateLimit"];
    assert_eq!(r["primary_window"]["used_percent"], 100.0);
    assert_eq!(r["primary_window"]["fusionSource"], "business");
    assert_eq!(r["secondary_window"]["used_percent"], 35.0);
    assert_eq!(r["secondary_window"]["fusionSource"], "query");
    assert_eq!(r["limit_reached"], true);
    assert!(saved.cooldown_until > now() + 3500);
    assert!(saved.quota_cooldown.is_some());
    assert_eq!(crate::scheduler::remaining(&saved), Some(0.0));
    server.abort();
}

#[test]
fn query_reset_rounding_updates_weekly_quota_without_reopening_exhaustion() {
    let (_dir, accounts) = fixture();
    add(&accounts, "a");
    let mut account = accounts.store.account("a").unwrap();
    let at = now();
    let reset = at + 5 * 86400;
    account.quota = Some(
        json!({"updatedAt":at-10, "fusionFlagsAt":at-7200,"rateLimit":{
            "primary_window":{"used_percent":8, "reset_at":reset, "limit_window_seconds":604800,
                "fusionObservedAt":at-7200, "fusionSource":"query"},"secondary_window":null
        }}),
    );
    assert_eq!(crate::scheduler::remaining(&account), None);
    let read = |account: &mut Account, used: u32, delta: i64, ms: i64| {
        let query = Query {
            baseline: account.quota.clone(),
            started_ms: at * 1000 + ms,
            observed_ms: at * 1000 + ms + 1,
            value: json!({"rateLimit":{"primary_window":{"used_percent":used,
                "reset_at":reset+delta,"limit_window_seconds":604800},
                "secondary_window":null, "allowed":used<100, "limit_reached":used==100}}),
        };
        apply_query(account, &query);
    };
    read(&mut account, 8, -1, 1);
    assert_eq!(crate::scheduler::remaining(&account), Some(92.0));
    read(&mut account, 29, -1, 10);
    assert_eq!(crate::scheduler::remaining(&account), Some(71.0));
    let window = |used, delta| {
        json!({"primary_window":{"used_percent":used,
        "reset_at":reset+delta, "limit_window_seconds":604800}})
    };
    assert!(save_business_windows(
        &mut account,
        &window(100, -1i64),
        at * 1000 + 20,
        at * 1000 + 21
    ));
    read(&mut account, 29, 1, 30);
    assert_eq!(crate::scheduler::remaining(&account), Some(0.0));
    let q = account.quota.as_ref().unwrap();
    assert_eq!(q["rateLimit"]["primary_window"]["reset_at"], reset);
    assert_eq!(q["rateLimit"]["limit_reached"], true);
    assert!(!save_business_windows(
        &mut account,
        &window(99, -120),
        at * 1000 + 40,
        at * 1000 + 41
    ));
}

#[test]
fn long_request_can_report_exhaustion_after_refresh_without_reviving_the_other_window() {
    let (_dir, accounts) = fixture();
    add(&accounts, "a");
    let mut a = accounts.store.account("a").unwrap();
    let t = now() * 1000;
    let reset = t / 1000 + 7200;
    let short = |used, reset| json!({"primary_window":{"used_percent":used,"reset_at":reset}});
    let query = Query {
        baseline: None,
        started_ms: t - 900,
        observed_ms: t - 500,
        value: json!({"rateLimit":short(30, reset)}),
    };
    apply_query(&mut a, &query);
    assert!(save_business_windows(&mut a, &short(100, reset), t - 900_000, t));
    assert_eq!(crate::scheduler::remaining(&a), Some(0.0));
    assert!(!save_business_windows(&mut a, &short(20, reset), t + 100, t + 200));
    assert!(!save_business_windows(&mut a, &short(30, reset - 1), t + 100, t + 200));
    assert!(save_business_windows(&mut a, &json!({
        "secondary_window":{"used_percent":85,"reset_at":reset+86400}
    }), t + 599_000, t + 601_000));
    assert!(quota_window_fresh(&a, "primary_window", t / 1000 + 600));
    assert!(!quota_window_fresh(&a, "primary_window", t / 1000 + 601));
    assert!(quota_window_fresh(&a, "secondary_window", t / 1000 + 601));
    // A long-running request can span the actual reset boundary too.
    assert!(save_business_windows(&mut a, &short(2, reset + 18000), t - 900_000, reset * 1000 + 10));
    assert!(!save_business_windows(&mut a, &short(100, reset), t, reset * 1000 + 20));
    let r = &a.quota.as_ref().unwrap()["rateLimit"];
    assert_eq!(r["primary_window"]["used_percent"], 2.0);
    assert_eq!(r["limit_reached"], false);
}

#[test]
fn partial_query_accepts_new_period_but_cannot_clear_cooldown_or_reuse_old_flags() {
    let (_dir, accounts) = fixture();
    add(&accounts, "a");
    let mut a = accounts.store.account("a").unwrap();
    let t = now();
    a.quota = Some(json!({"updatedAt":t-10,"rateLimit":{
        "primary_window":{"used_percent":100,"reset_at":t-1},
        "secondary_window":{"used_percent":15,"reset_at":t+86400},
        "allowed":false,"limit_reached":true
    }}));
    a.cooldown_until = t + 3600;
    a.quota_cooldown = Some(QuotaCooldown {
        observed_at_ms: (t - 10) * 1000, retry_until: t - 1, requires_secondary: true,
    });
    let query = Query {
        baseline: a.quota.clone(),
        started_ms: t * 1000,
        observed_ms: t * 1000 + 40,
        value: json!({"rateLimit":{
            "primary_window":{"used_percent":2,"reset_at":t+18000},
            "secondary_window":null,"allowed":true,"limit_reached":false
        }}),
    };
    apply_query(&mut a, &query);
    assert_eq!(a.cooldown_until, t + 3600);
    assert_eq!(crate::scheduler::remaining(&a), Some(85.0));
    let r = &a.quota.as_ref().unwrap()["rateLimit"];
    assert!(r["allowed"].is_null() && r["limit_reached"].is_null());
    assert_eq!(r["secondary_window"]["fusionObservedAt"], t - 10);
}

#[test]
fn partial_refresh_preserves_legacy_age_and_query_failure_only_invalidates_query_data() {
    let (_dir, accounts) = fixture();
    add(&accounts, "a");
    let mut a = accounts.store.account("a").unwrap();
    let t = now();
    a.quota = Some(json!({"updatedAt":t-700,"rateLimit":{
        "secondary_window":{"used_percent":100,"reset_at":t+3600}
    }}));
    let query = Query {
        baseline: a.quota.clone(),
        started_ms: t * 1000,
        observed_ms: t * 1000 + 70,
        value: json!({"rateLimit":{"primary_window":{"used_percent":25,"reset_at":t+300}}}),
    };
    apply_query(&mut a, &query);
    assert!(!quota_window_fresh(&a, "secondary_window", t));
    assert!(quota_window_fresh(&a, "primary_window", t));
    assert!(!quota_window_fresh(&a, "primary_window", t + 300));
    assert_eq!(crate::scheduler::remaining(&a), Some(75.0));
    let other = json!({"secondary_window":{"used_percent":100,"reset_at":t+3600}});
    assert!(save_business_windows(&mut a, &other, t*1000+71, t*1000+72));
    a.quota_error = Some("fixture read failed".into());
    assert!(!quota_window_fresh(&a, "primary_window", t));
    assert!(quota_window_fresh(&a, "secondary_window", t));
}

#[tokio::test]
async fn confirmed_reset_invalidates_pre_reset_queries_and_inflight_responses() {
    let (_dir, accounts, gate, mut arrived, server) = setup_gate().await;
    add(&accounts, "a");
    let old = {
        let accounts = accounts.clone();
        tokio::spawn(async move { accounts.quota("a").await })
    };
    tokio::time::timeout(Duration::from_secs(3), arrived.recv()).await.unwrap().unwrap();
    let mut a = accounts.store.account("a").unwrap();
    accounts.reset_confirmed(&mut a);
    accounts.store.save_account(&a).unwrap();
    gate.permits.add_permits(1);
    assert!(old.await.unwrap().is_err());
    assert_eq!(accounts.store.account("a").unwrap().quota, a.quota);
    let reset_ms = a.quota.as_ref().unwrap()["fusionResetAtMs"].as_i64().unwrap();
    let old_limits = json!({"primary_window":{"used_percent":100,"reset_at":gate.reset}});
    assert!(!save_business_windows(&mut a, &old_limits, reset_ms-1, reset_ms+10));
    gate.permits.add_permits(1);
    accounts.quota("a").await.unwrap();
    assert_eq!(crate::scheduler::remaining(&accounts.store.account("a").unwrap()), Some(58.0));
    server.abort();
}

#[tokio::test]
async fn quota_result_cannot_resurrect_a_removed_account() {
    let (_dir, accounts, gate, mut arrived, server) = setup_gate().await;
    add(&accounts, "a");
    let reader = {
        let accounts = accounts.clone();
        tokio::spawn(async move { accounts.quota("a").await })
    };
    tokio::time::timeout(Duration::from_secs(3), arrived.recv())
        .await
        .unwrap()
        .unwrap();
    accounts.remove("a").await.unwrap();
    gate.permits.add_permits(1);
    assert!(reader.await.unwrap().is_err());
    assert!(accounts.store.account("a").is_err());
    assert!(!accounts.quota_refreshing("a"));
    server.abort();
}

#[tokio::test]
async fn removed_then_readded_account_keeps_its_new_refresh_generation() {
    let (_dir, accounts, gate, mut arrived, server) = setup_gate().await;
    add(&accounts, "a");
    let old = {
        let accounts = accounts.clone();
        tokio::spawn(async move { accounts.quota("a").await })
    };
    tokio::time::timeout(Duration::from_secs(3), arrived.recv())
        .await
        .unwrap()
        .unwrap();
    accounts.remove("a").await.unwrap();
    add(&accounts, "a");
    let new = {
        let accounts = accounts.clone();
        tokio::spawn(async move { accounts.quota("a").await })
    };
    tokio::time::timeout(Duration::from_secs(3), arrived.recv())
        .await
        .unwrap()
        .unwrap();
    gate.permits.add_permits(1);
    assert!(old.await.unwrap().is_err());
    assert!(accounts.quota_refreshing("a"));
    assert!(accounts.store.account("a").unwrap().quota.is_none());
    gate.permits.add_permits(1);
    new.await.unwrap().unwrap();
    assert!(!accounts.quota_refreshing("a"));
    assert!(accounts.store.account("a").unwrap().quota.is_some());
    server.abort();
}

#[test]
fn partial_query_does_not_renew_a_stale_denial() {
    let (_dir, accounts) = fixture();
    add(&accounts, "a");
    let mut account = accounts.store.account("a").unwrap();
    let t = now();
    account.quota = Some(json!({"updatedAt":t-700,"rateLimit":{
        "allowed":false,"secondary_window":{"used_percent":25,"reset_at":t+3600}
    }}));
    let query = Query {
        baseline: account.quota.clone(),
        started_ms: t * 1000,
        observed_ms: t * 1000 + 70,
        value: json!({"rateLimit":{"primary_window":{"used_percent":25,"reset_at":t+300}}}),
    };
    apply_query(&mut account, &query);
    assert!(crate::scheduler::Scheduler::new(accounts.store.clone()).available(&account));
}
