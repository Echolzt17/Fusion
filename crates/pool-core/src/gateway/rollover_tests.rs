use super::tests::{ctx, serve};
use super::*;
use crate::tests::{add, fixture};
use std::sync::Mutex as StdMutex;

fn turn(thread: &str, turn: &str) -> String {
    json!({"thread_id":thread,"turn_id":turn}).to_string()
}
fn completed(output: Value) -> String {
    format!("data: {}\n\n", json!({"type":"response.completed","response":{"status":"completed","output":output}}))
}
fn exhaust(accounts: &Accounts, id: &str) {
    let mut account = accounts.store.account(id).unwrap();
    account.quota = Some(json!({"updatedAt":crate::now(),"rateLimit":{"allowed":false,"limit_reached":true,
        "primary_window":{"used_percent":100,"reset_at":crate::now()+3600}}}));
    accounts.store.save_account(&account).unwrap();
}

#[tokio::test]
async fn collaboration_message_keeps_the_emitting_account_in_a_new_child_thread() {
    let (_dir, accounts) = fixture(); add(&accounts, "a"); add(&accounts, "b");
    let message = "gAAAA_PUBLIC_FIXTURE_HANDOFF==";
    let call = json!({"type":"function_call","namespace":"collaboration","name":"spawn_agent",
        "call_id":"spawn","encrypted_content":"fixture-outer","arguments":json!({
            "task_name":"survey","message":message}).to_string()});
    let seen = Arc::new(StdMutex::new(Vec::new()));
    let captured = seen.clone();
    let parent_call = call.clone();
    let (upstream, server) = serve(Router::new().route("/responses", post(move |headers: HeaderMap| {
        let (captured, call) = (captured.clone(), parent_call.clone());
        async move {
            let mut hits = captured.lock().unwrap();
            hits.push(headers["chatgpt-account-id"].to_str().unwrap().to_owned());
            // Native SSE can deliver the complete call only in item.done.
            let mut events = String::new();
            if hits.len() == 1 {
                let done = json!({"type":"response.output_item.done","item":call});
                events.push_str(&format!("data: {done}\n\n"));
            }
            events.push_str(&completed(json!([])));
            ([( "content-type", "text/event-stream")], events)
        }
    }))).await;
    let context = ctx(accounts.clone(), upstream);
    context.scheduler.select_account(Some("a".into())).unwrap();
    let (base, gateway) = serve(router(context.clone())).await;
    let send = |thread: &str, input: Value| accounts.local_http.post(format!("{base}/v1/responses"))
        .bearer_auth("test-key").header("x-codex-turn-metadata", turn(thread, thread))
        .json(&json!({"input":input,"stream":true})).send();
    let parent = send("parent", json!([{"role":"user","content":"public task"}])).await.unwrap();
    assert_eq!(parent.status(), StatusCode::OK);
    parent.bytes().await.unwrap();
    context.scheduler.select_account(Some("b".into())).unwrap();
    let incoming = |cipher| json!({"type":"agent_message","author":"/root","recipient":"/root/survey",
        "content":[{"type":"input_text","text":"public routing notice"},
                   {"type":"encrypted_content","encrypted_content":cipher}]});
    for (child, history) in [
        ("forked-child", json!([{"role":"user","content":"public task"},call,incoming(message)])),
        ("fresh-child", json!([incoming(message)])),
    ] {
        let response = send(child, history).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        response.bytes().await.unwrap();
        assert_eq!(accounts.store.binding(&binding_key("thread", child)).unwrap().as_deref(), Some("a"));
    }
    let unknown = send("unverified-child", json!([incoming("gAAAA_UNKNOWN")])).await.unwrap();
    assert_eq!(unknown.status(), StatusCode::CONFLICT);
    assert_eq!(*seen.lock().unwrap(), ["chatgpt-a", "chatgpt-a", "chatgpt-a"]);
    assert!(!serde_json::to_string(&accounts.store.logs().unwrap()).unwrap().contains(message));
    gateway.abort(); server.abort();
}

#[test]
fn collaboration_argument_ownership_is_scoped_and_preserves_old_parent_history() {
    let (_dir, accounts) = fixture(); add(&accounts, "a"); add(&accounts, "b");
    let context = ctx(accounts.clone(), "http://127.0.0.1:1".into());
    let message = "gAAAA_PUBLIC_MESSAGE";
    let key = binding_key("opaque", message);
    let mut call = json!({"type":"function_call","namespace":"collaboration","name":"spawn_agent",
        "call_id":"spawn","arguments":json!({"message":message}).to_string(),"encrypted_content":"old-outer"});
    accounts.store.bind(&binding_key("opaque","old-outer"), "a").unwrap();
    let pin = |call: &Value| pinned(&context, &HeaderMap::new(), &json!({"input":[call]}));
    assert_eq!(pin(&call).unwrap().as_deref(), Some("a"));
    assert!(accounts.store.binding(&key).unwrap().is_none());
    accounts.store.bind(&key, "b").unwrap();
    assert!(pin(&call).is_err());
    call.as_object_mut().unwrap().remove("encrypted_content");
    assert_eq!(pin(&call).unwrap().as_deref(), Some("b"));
    let body = json!({"input":[{"role":"user","content":"public task"},call,
        {"type":"function_call_output","call_id":"spawn","output":"done"}]});
    assert_eq!(portable::check(&body), Err(portable::BlockReason::EncryptedHistory));
    for name in ["spawn_agent","send_message","followup_task"] {
        call["name"] = json!(name);
        assert!(continuity::output_keys(&json!({"output":[call]})).contains(&key));
    }
    for (namespace, name, args) in [
        ("functions","spawn_agent",json!({"message":message}).to_string()),
        ("collaboration","unrelated",json!({"message":message}).to_string()),
        ("collaboration","spawn_agent",json!({"other":message,"message":"plain text"}).to_string()),
        ("collaboration","spawn_agent","invalid JSON".into()),
    ] {
        call["namespace"] = json!(namespace);
        call["name"] = json!(name);
        call["arguments"] = json!(args);
        assert!(continuity::output_keys(&json!({"output":[call]})).is_empty());
    }
}

#[tokio::test]
async fn interrupted_collaboration_keeps_the_step_guard_and_allows_a_new_user_turn() {
    let (_dir, accounts) = fixture(); add(&accounts, "a");
    let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = hits.clone();
    let (upstream, server) = serve(Router::new().route("/responses", post(move || {
        let attempt = count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        async move {
            let wire = if attempt == 0 {
                format!("data: {}\n\n", json!({"type":"response.output_item.done",
                    "item":{"type":"function_call","name":"fixture","call_id":"completed-call","arguments":"{}"}}))
            } else { completed(json!([])) };
            ([("content-type","text/event-stream")], wire)
        }
    }))).await;
    let (base, gw) = serve(router(ctx(accounts.clone(), upstream))).await;
    let send = |turn_id, input: Value| accounts.local_http.post(format!("{base}/v1/responses"))
        .bearer_auth("test-key").header("x-codex-turn-metadata", turn("interrupted-chat", turn_id))
        .json(&json!({"input":input,"stream":true})).send();
    let mut input = json!([{"role":"user","content":"start"},
        {"type":"function_call","namespace":"collaboration","name":"spawn_agent","call_id":"spawn",
         "arguments":"{}"},{"type":"function_call_output","call_id":"spawn","output":"child started"}]);
    // A completed output item alone is not a completed upstream response.
    let first = send("original",input.clone()).await.unwrap();
    let _ = first.bytes().await;
    input.as_array_mut().unwrap().push(json!({"type":"agent_message","author":"child","recipient":"parent",
        "content":[{"type":"input_text","text":"new notification"}]}));
    let conflict = send("original",input).await.unwrap();
    assert_eq!(conflict.status(), StatusCode::CONFLICT);
    assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 1);
    let fresh = send("new",json!([{"role":"user","content":"results checked, continue"}])).await.unwrap();
    assert_eq!(fresh.status(), StatusCode::OK);
    fresh.bytes().await.unwrap();
    assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 2);
    gw.abort(); server.abort();
}

#[tokio::test]
async fn low_quota_new_user_turn_switches_atomically_and_records_selection_evidence() {
    let (_dir, accounts) = fixture(); add(&accounts, "a"); add(&accounts, "b");
    let chat = binding_key("thread", "low-quota-chat");
    crate::scheduler::Scheduler::new(accounts.store.clone())
        .set_policy(crate::scheduler::SelectionPolicy::QuotaDesc).unwrap();
    accounts.store.bind(&chat, "a").unwrap();
    for (id, used) in [("a", 95), ("b", 0)] {
        let mut a = accounts.store.account(id).unwrap();
        a.quota = Some(json!({"updatedAt":crate::now(),"rateLimit":{
            "primary_window":{"used_percent":used,"reset_at":crate::now()+3600}}}));
        accounts.store.save_account(&a).unwrap();
    }
    let seen = Arc::new(StdMutex::new(Vec::new())); let captured = seen.clone();
    let (upstream, up) = serve(Router::new().route("/responses", post(move |h: HeaderMap| {
        let captured = captured.clone(); async move {
            captured.lock().unwrap().push(h["chatgpt-account-id"].to_str().unwrap().to_owned());
            ([("content-type", "text/event-stream")], completed(json!([])))
        }
    }))).await;
    let (base, gw) = serve(router(ctx(accounts.clone(), upstream))).await;
    let response = reqwest::Client::new().post(format!("{base}/v1/responses")).bearer_auth("test-key")
        .header("x-codex-turn-metadata", turn("low-quota-chat", "new-turn"))
        .json(&json!({"input":[{"role":"user","content":"PUBLIC LOW QUOTA FIXTURE"}]}))
        .send().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK); response.bytes().await.unwrap();
    assert_eq!(*seen.lock().unwrap(), ["chatgpt-b"]);
    assert_eq!(accounts.store.binding(&chat).unwrap().as_deref(), Some("b"));
    let logs = accounts.store.logs().unwrap();
    let log = logs.iter().find(|log| log.status == "success").unwrap();
    assert_eq!(log.account.as_deref(), Some("b"));
    assert_eq!(log.diagnostic.as_ref().unwrap().selection, Some(crate::scheduler::SelectionReason::LowQuotaSwitch));
    let decision = log.diagnostic.as_ref().unwrap().quota_decision.unwrap();
    assert_eq!(decision.policy, crate::scheduler::SelectionPolicy::QuotaDesc);
    assert!(decision.low_quota_handoff && decision.backup_available);
    assert_eq!(decision.remaining_percent, Some(5.0));
    assert!(!serde_json::to_string(&logs).unwrap().contains("PUBLIC LOW QUOTA FIXTURE"));
    gw.abort(); up.abort();
}

#[tokio::test]
async fn in_flight_turn_excludes_competing_stages_until_quota_rollover_finishes() {
    let (_dir, accounts) = fixture();
    add(&accounts, "a");
    add(&accounts, "b");
    let entered = Arc::new(tokio::sync::Notify::new());
    let refused = Arc::new(tokio::sync::Notify::new());
    let seen = Arc::new(StdMutex::new(Vec::new()));
    let signals = (entered.clone(), refused.clone(), seen.clone());
    let (upstream, up) = serve(Router::new().route("/responses", post(move |h: HeaderMap| {
        let (entered, refused, seen) = signals.clone();
        async move {
            let id = h["chatgpt-account-id"].to_str().unwrap().to_owned();
            seen.lock().unwrap().push(id.clone());
            if id == "chatgpt-a" {
                entered.notify_one();
                refused.notified().await;
                return StatusCode::TOO_MANY_REQUESTS.into_response();
            }
            ([("content-type", "text/event-stream")], completed(json!([]))).into_response()
        }
    }))).await;
    let context = ctx(accounts.clone(), upstream);
    context.scheduler.select_account(Some("a".into())).unwrap();
    let (base, gateway) = serve(router(context)).await;
    let request = reqwest::Client::new().post(format!("{base}/v1/responses"))
        .bearer_auth("test-key").header("x-codex-turn-metadata", turn("concurrent-chat", "concurrent-turn"));
    let input = json!([{"role":"user","content":"public task"}]);
    let first = tokio::spawn(request.try_clone().unwrap().json(&json!({"input":input,"stream":false})).send());
    tokio::time::timeout(Duration::from_secs(3), entered.notified()).await.unwrap();
    let key = binding_key("turn", "concurrent-turn");
    assert_eq!(accounts.store.binding(&key).unwrap().as_deref(), Some("a"));
    for (body, status) in [
        (json!({"input":input,"stream":true,"store":true,"instructions":""}), StatusCode::BAD_REQUEST),
        (json!({"input":input,"instructions":"a different business option"}), StatusCode::CONFLICT),
    ] {
        let response = tokio::time::timeout(Duration::from_secs(3),
            request.try_clone().unwrap().json(&body).send()).await.unwrap().unwrap();
        assert_eq!(response.status(), status);
    }
    assert_eq!(*seen.lock().unwrap(), ["chatgpt-a"]);
    refused.notify_one();
    let response = tokio::time::timeout(Duration::from_secs(3), first).await.unwrap().unwrap().unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    response.bytes().await.unwrap();
    assert_eq!(accounts.store.binding(&key).unwrap().as_deref(), Some("b"));
    let stage = json!({"input":[input[0],
        {"type":"function_call","name":"fixture_tool","call_id":"fixture","arguments":"{}"},
        {"type":"function_call_output","call_id":"fixture","output":"fixture result"}]});
    let followup = request.json(&stage).send().await.unwrap();
    assert_eq!(followup.status(), StatusCode::OK);
    followup.bytes().await.unwrap();
    assert_eq!(*seen.lock().unwrap(), ["chatgpt-a", "chatgpt-b", "chatgpt-b"]);
    gateway.abort();
    up.abort();
}

#[tokio::test]
async fn completed_tool_quota_refusal_continues_on_backup_in_same_turn() {
    let (_dir, accounts) = fixture();
    add(&accounts, "a");
    add(&accounts, "b");
    let reset_at = crate::now() + 3600;
    let user = json!({"role":"user","content":"Public initial request"});
    let tool = json!({"type":"function_call","name":"fixture_tool","call_id":"call-fixture","arguments":"{}"});
    let result = json!({"type":"function_call_output","call_id":"call-fixture","output":"Public completed tool result"});
    let followup = json!({"role":"user","content":"Public new request"});
    let first = json!([user]);
    let continuation = json!([user, tool, result]);
    let next = json!([user, tool, result, followup]);
    let expected = (first.clone(), continuation.clone(), next.clone());
    let seen = Arc::new(StdMutex::new(Vec::new()));
    let recorded = seen.clone();
    let (upstream, up) = serve(Router::new().route("/responses", post(move |h: HeaderMap, Json(v): Json<Value>| {
        let recorded = recorded.clone();
        let (first, continuation, next) = expected.clone();
        async move {
            let account = h["chatgpt-account-id"].to_str().unwrap();
            recorded.lock().unwrap().push(account.to_owned());
            if v["input"] == first {
                assert_eq!(account, "chatgpt-a");
                let output = json!([{"type":"function_call","name":"fixture_tool","call_id":"call-fixture","arguments":"{}"}]);
                return ([("content-type", "text/event-stream")], completed(output)).into_response();
            }
            if v["input"] == continuation && account == "chatgpt-a" {
                assert_eq!(account, "chatgpt-a");
                return (StatusCode::TOO_MANY_REQUESTS, [("retry-after", "60")], Json(json!({"error":{
                    "type":"usage_limit_reached", "resets_at":reset_at, "message":"private quota response marker"
                }}))).into_response();
            }
            assert!(v["input"] == continuation || v["input"] == next);
            assert_eq!(account, "chatgpt-b");
            ([("content-type", "text/event-stream")], completed(json!([]))).into_response()
        }
    }))).await;
    let context = ctx(accounts.clone(), upstream);
    context.scheduler.select_account(Some("a".into())).unwrap();
    let (base, gw) = serve(router(context)).await;
    let client = reqwest::Client::new();
    let send = |input: Value, id| client.post(format!("{base}/v1/responses"))
        .bearer_auth("test-key").header("x-codex-turn-metadata", turn("tool-quota-chat", id))
        .json(&json!({"input":input,"stream":false})).send();

    let initial = send(first, "initial-turn").await.unwrap();
    assert_eq!(initial.status(), StatusCode::OK);
    initial.bytes().await.unwrap();
    let refusal = send(continuation.clone(), "initial-turn").await.unwrap();
    assert_eq!(refusal.status(), StatusCode::OK);
    refusal.bytes().await.unwrap();
    let logs = accounts.store.logs().unwrap();
    let rollover = logs.iter().find_map(|log| log.diagnostic.as_ref()?.rollover.as_ref()).unwrap();
    assert!(rollover.completed);
    assert_eq!((&*rollover.from_account, &*rollover.to_account, rollover.attempts), ("a", "b", 2));
    assert_eq!(accounts.store.binding(&binding_key("turn", "initial-turn")).unwrap().as_deref(), Some("b"));
    let cooled = accounts.store.account("a").unwrap();
    assert!(cooled.quota_cooldown.is_some());
    assert!(cooled.cooldown_until >= reset_at);
    let cooldown = cooled.cooldown_until;
    accounts.mark_failure("a", 429, 60).await.unwrap();
    assert_eq!(accounts.store.account("a").unwrap().cooldown_until, cooldown);

    let blocked = send(continuation, "initial-turn").await.unwrap();
    assert_eq!(blocked.status(), StatusCode::BAD_REQUEST);
    let routed = send(next, "next-turn").await.unwrap();
    assert_eq!(routed.status(), StatusCode::OK);
    routed.bytes().await.unwrap();
    assert_eq!(*seen.lock().unwrap(), ["chatgpt-a", "chatgpt-a", "chatgpt-b", "chatgpt-b"]);
    assert_eq!(accounts.store.binding(&binding_key("thread", "tool-quota-chat")).unwrap().as_deref(), Some("b"));
    assert!(!serde_json::to_string(&accounts.store.logs().unwrap()).unwrap().contains("private quota response marker"));
    gw.abort();
    up.abort();
}

#[tokio::test]
async fn string_user_turn_rolls_on_exhaustion_and_429_and_cannot_be_replayed_as_an_array() {
    for exhausted in [true, false] {
        let (_dir, accounts) = fixture(); add(&accounts, "a"); add(&accounts, "b");
        let chat = binding_key("thread", "string-chat");
        accounts.store.bind(&chat, "a").unwrap();
        let seen = Arc::new(StdMutex::new(Vec::new())); let captured = seen.clone();
        let (upstream, up) = serve(Router::new().route("/responses", post(move |h: HeaderMap, Json(v): Json<Value>| {
            let captured = captured.clone(); async move {
                let account = h["chatgpt-account-id"].to_str().unwrap().to_owned();
                captured.lock().unwrap().push(account.clone());
                assert_eq!(v["input"], json!([{"role":"user","content":[{"type":"input_text","text":"PUBLIC STRING TURN"}]}]));
                if account == "chatgpt-a" {
                    (StatusCode::TOO_MANY_REQUESTS, [("content-type", "text/event-stream")], String::new())
                } else {
                    (StatusCode::OK, [("content-type", "text/event-stream")], completed(json!([])))
                }
            }
        }))).await;
        let context = ctx(accounts.clone(), upstream);
        context.scheduler.select_account(Some("a".into())).unwrap();
        if exhausted { exhaust(&accounts, "a"); }
        let (base, gw) = serve(router(context)).await;
        let client = reqwest::Client::new();
        let url = format!("{base}/v1/responses");
        let headers = turn("string-chat", "new-string-turn");
        let response = client.post(&url).bearer_auth("test-key")
            .header("x-codex-turn-metadata", &headers)
            .json(&json!({"input":"PUBLIC STRING TURN","stream":false})).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK); response.bytes().await.unwrap();
        assert_eq!(accounts.store.binding(&chat).unwrap().as_deref(), Some("b"));
        for input in [json!("PUBLIC STRING TURN"), json!([{"role":"user","content":[{"type":"input_text","text":"PUBLIC STRING TURN"}]}])] {
            let repeated = client.post(&url).bearer_auth("test-key")
                .header("x-codex-turn-metadata", &headers)
                .json(&json!({"input":input,"stream":false})).send().await.unwrap();
            assert_eq!(repeated.status(), StatusCode::BAD_REQUEST);
        }
        assert_eq!(*seen.lock().unwrap(), if exhausted { vec!["chatgpt-b"] } else { vec!["chatgpt-a", "chatgpt-b"] });
        let logs = accounts.store.logs().unwrap();
        let routed = logs.iter().find(|log| log.status == "success").unwrap();
        assert_eq!(routed.diagnostic.as_ref().unwrap().routing, Some(crate::diagnostics::RoutingDecision::Portable));
        let transport = routed.diagnostic.as_ref().unwrap().execution.as_ref().unwrap().transport.as_ref().unwrap();
        assert!(transport.valid());
        assert_eq!(transport.attempts.len(), 1, "report describes the account that completed the request");
        assert!(!serde_json::to_string(&logs).unwrap().contains("PUBLIC STRING TURN"));
        gw.abort(); up.abort();
    }
}

#[tokio::test]
async fn quota_refusal_then_backup_queue_cancellation_releases_only_the_unsent_claim() {
    let (_dir, accounts) = fixture(); add(&accounts, "a"); add(&accounts, "b");
    let seen = Arc::new(StdMutex::new(Vec::new())); let captured = seen.clone();
    let (upstream, up) = serve(Router::new().route("/responses", post(move |h: HeaderMap| {
        let captured = captured.clone(); async move {
            let account = h["chatgpt-account-id"].to_str().unwrap().to_owned();
            captured.lock().unwrap().push(account.clone());
            if account == "chatgpt-a" {
                (StatusCode::TOO_MANY_REQUESTS, [("content-type", "text/event-stream")], String::new())
            } else {
                (StatusCode::OK, [("content-type", "text/event-stream")], completed(json!([])))
            }
        }
    }))).await;
    let context = ctx(accounts, upstream);
    context.scheduler.save_service_settings(18765, 1).unwrap();
    context.scheduler.select_account(Some("a".into())).unwrap();
    let occupied = context.scheduler.acquire(Some("b")).await.unwrap();
    let (base, gw) = serve(router(context.clone())).await;
    let client = reqwest::Client::new(); let url = format!("{base}/v1/responses");
    let metadata = turn("cancel-backup-chat", "cancel-backup-turn");
    let body = json!({"input":[{"role":"user","content":"PUBLIC BACKUP QUEUE TASK"}],"stream":false});
    let (pending_client, pending_url, pending_metadata, pending_body) = (client.clone(), url.clone(), metadata.clone(), body.clone());
    let pending = tokio::spawn(async move {
        pending_client.post(pending_url).bearer_auth("test-key")
            .header("x-codex-turn-metadata", pending_metadata).json(&pending_body).send().await.unwrap()
    });
    let id = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if seen.lock().unwrap().len() == 1 {
                if let Some(request) = context.requests.snapshot().into_iter().find(|r| r.phase == "queued") { break request.id; }
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.expect("explicit refusal must reach the actual backup queue");
    context.requests.cancel(&id).await.unwrap();
    assert_eq!(pending.await.unwrap().status().as_u16(), 499);
    drop(occupied);
    let retry = client.post(&url).bearer_auth("test-key").header("x-codex-turn-metadata", metadata)
        .json(&body).send().await.unwrap();
    assert_eq!(retry.status(), StatusCode::OK); retry.bytes().await.unwrap();
    assert_eq!(*seen.lock().unwrap(), vec!["chatgpt-a", "chatgpt-b"]);
    gw.abort(); up.abort();
}

#[tokio::test]
async fn top_level_image_reference_keeps_the_chat_on_its_owner_after_quota_refusal() {
    let (_dir, accounts) = fixture();
    add(&accounts, "a"); add(&accounts, "b");
    let chat = binding_key("thread", "referenced-image-chat");
    accounts.store.bind(&chat, "a").unwrap();
    accounts.store.bind(&binding_key("image_file", "public-fixture-image"), "a").unwrap();
    let seen = Arc::new(StdMutex::new(Vec::new()));
    let captured = seen.clone();
    let (upstream, up) = serve(Router::new().route("/responses", post(move |h: HeaderMap| {
        let captured = captured.clone();
        async move {
            captured.lock().unwrap().push(h["chatgpt-account-id"].to_str().unwrap().to_owned());
            StatusCode::TOO_MANY_REQUESTS
        }
    }))).await;
    let (base, gateway) = serve(router(ctx(accounts.clone(), upstream))).await;
    let response = reqwest::Client::new().post(format!("{base}/v1/responses")).bearer_auth("test-key")
        .header("x-codex-turn-metadata", turn("referenced-image-chat", "referenced-image-turn"))
        .json(&json!({"input":"public fixture task","images":[{"file_id":"public-fixture-image"}],"stream":false}))
        .send().await.unwrap();
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(*seen.lock().unwrap(), ["chatgpt-a"]);
    assert_eq!(accounts.store.binding(&chat).unwrap().as_deref(), Some("a"));
    gateway.abort(); up.abort();
}

#[tokio::test]
async fn encrypted_agent_history_reports_its_actual_blocker_without_sending_or_stripping_it() {
    let (_dir, accounts) = fixture(); add(&accounts, "a"); add(&accounts, "b");
    let chat = binding_key("thread", "encrypted-agent-chat");
    accounts.store.bind(&chat, "a").unwrap();
    accounts.store.bind(&binding_key("opaque", "PRIVATE_AGENT_CIPHER"), "a").unwrap();
    exhaust(&accounts, "a");
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0)); let count = calls.clone();
    let (upstream, up) = serve(Router::new().route("/responses", post(move || {
        let count = count.clone(); async move {
            count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            ([("content-type", "text/event-stream")], completed(json!([])))
        }
    }))).await;
    let (base, gateway) = serve(router(ctx(accounts.clone(), upstream))).await;
    let response = reqwest::Client::new().post(format!("{base}/v1/responses")).bearer_auth("test-key")
        .header("x-codex-turn-metadata", turn("encrypted-agent-chat", "new-turn"))
        .json(&json!({"input":[{"role":"user","content":"PUBLIC ORIGINAL TASK"},
            {"type":"agent_message","author":"public-agent","recipient":"all","content":[
                {"type":"input_text","text":"PUBLIC READABLE PART"},
                {"type":"encrypted_content","encrypted_content":"PRIVATE_AGENT_CIPHER"}]},
            {"role":"user","content":"PUBLIC FOLLOWUP"}],"stream":false})).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    let error = response.json::<Value>().await.unwrap();
    assert!(error["error"]["message"].as_str().unwrap().contains("账号专属加密内容"));
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert_eq!(accounts.store.binding(&chat).unwrap().as_deref(), Some("a"));
    let logs = accounts.store.logs().unwrap();
    assert_eq!(logs[0].diagnostic.as_ref().unwrap().routing, Some(crate::diagnostics::RoutingDecision::EncryptedHistory));
    let serialized = serde_json::to_string(&logs).unwrap();
    assert!(!serialized.contains("PRIVATE_AGENT_CIPHER") && !serialized.contains("PUBLIC FOLLOWUP"));
    gateway.abort(); up.abort();
}

#[tokio::test]
async fn unknown_reasoning_in_a_readable_user_turn_is_never_dropped_to_enable_rollover() {
    let (_dir, accounts) = fixture(); add(&accounts, "a"); add(&accounts, "b");
    let chat = binding_key("thread", "unknown-reasoning-chat");
    accounts.store.bind(&chat, "a").unwrap();
    exhaust(&accounts, "a");
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0)); let count = calls.clone();
    let (upstream, up) = serve(Router::new().route("/responses", post(move || {
        let count = count.clone(); async move {
            count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            ([("content-type", "text/event-stream")], completed(json!([])))
        }
    }))).await;
    let (base, gateway) = serve(router(ctx(accounts.clone(), upstream))).await;
    let response = reqwest::Client::new().post(format!("{base}/v1/responses")).bearer_auth("test-key")
        .header("x-codex-turn-metadata", turn("unknown-reasoning-chat", "new-turn"))
        .json(&json!({"input":[{"role":"user","content":"PUBLIC ORIGINAL TASK"},
            {"type":"reasoning","encrypted_content":"UNOWNED_PRIVATE_REASONING"},
            {"role":"user","content":"PUBLIC FOLLOWUP"}],"stream":false})).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::CONFLICT);
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert_eq!(accounts.store.binding(&chat).unwrap().as_deref(), Some("a"));
    assert!(accounts.store.binding(&binding_key("opaque", "UNOWNED_PRIVATE_REASONING")).unwrap().is_none());
    let logs = accounts.store.logs().unwrap();
    assert_eq!(logs[0].diagnostic.as_ref().unwrap().routing, Some(crate::diagnostics::RoutingDecision::EncryptedHistory));
    assert!(!serde_json::to_string(&logs).unwrap().contains("UNOWNED_PRIVATE_REASONING"));
    gateway.abort(); up.abort();
}

#[tokio::test]
async fn nested_account_cipher_cannot_follow_a_chat_preference_to_another_account() {
    for known in [false, true] {
        for nested in [
            json!({"type":"agent_message","author":"public-agent","recipient":"all","content":[
                {"type":"input_text","text":"PUBLIC HANDOFF"},
                {"type":"encrypted_content","encrypted_content":"PRIVATE_NESTED_CIPHER"}]}),
            json!({"type":"function_call","name":"read","call_id":"old-call","arguments":"{}",
                "encrypted_function_args":["PRIVATE_NESTED_CIPHER"]}),
        ] {
            let (_dir, accounts) = fixture(); add(&accounts, "a"); add(&accounts, "b");
            let chat = binding_key("thread", "nested-cipher-chat");
            accounts.store.bind(&chat, "a").unwrap();
            accounts.store.switch_chat_bindings(std::slice::from_ref(&chat), "a", "b").unwrap();
            if known { accounts.store.bind(&binding_key("opaque", "PRIVATE_NESTED_CIPHER"), "a").unwrap(); }
            let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0)); let count = calls.clone();
            let (upstream, up) = serve(Router::new().route("/responses", post(move || {
                let count = count.clone(); async move {
                    count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    ([("content-type", "text/event-stream")], completed(json!([])))
                }
            }))).await;
            let context = ctx(accounts.clone(), upstream);
            let item = json!({"output":[nested.clone()]});
            let keys = continuity::output_keys(&item);
            assert!(keys.contains(&binding_key("opaque", "PRIVATE_NESTED_CIPHER")), "output and input must share the same ownership extraction");
            let (base, gateway) = serve(router(context)).await;
            let response = reqwest::Client::new().post(format!("{base}/v1/responses")).bearer_auth("test-key")
                .header("x-codex-turn-metadata", turn("nested-cipher-chat", "new-turn"))
                .json(&json!({"input":[{"role":"user","content":"PUBLIC TASK"},nested,
                    {"role":"user","content":"PUBLIC FOLLOWUP"}],"stream":false})).send().await.unwrap();
            assert_eq!(response.status(), StatusCode::CONFLICT);
            assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
            assert_eq!(accounts.store.binding(&chat).unwrap().as_deref(), Some("b"));
            assert!(!serde_json::to_string(&accounts.store.logs().unwrap()).unwrap().contains("PRIVATE_NESTED_CIPHER"));
            gateway.abort(); up.abort();
        }
    }
}

#[tokio::test]
async fn exhausted_chat_rolls_to_backup_and_tool_continuation_keeps_new_account() {
    let (_dir, accounts) = fixture(); add(&accounts,"a"); add(&accounts,"b");
    let chat = binding_key("thread","same-local-chat");
    accounts.store.bind(&chat,"a").unwrap();
    accounts.store.bind(&binding_key("opaque","OLD_PRIVATE_REASONING"),"a").unwrap();
    exhaust(&accounts,"a");
    let seen = Arc::new(StdMutex::new(Vec::new())); let captured = seen.clone();
    let (upstream, up) = serve(Router::new().route("/responses",post(move |h: HeaderMap, Json(v): Json<Value>| {
        let captured = captured.clone(); async move {
            assert_eq!(h["chatgpt-account-id"],"chatgpt-b");
            assert!(!v.to_string().contains("OLD_PRIVATE_REASONING"));
            let mut seen = captured.lock().unwrap();
            if seen.is_empty() { assert!(!h.contains_key("x-codex-turn-state")); }
            else { assert!(v.to_string().contains("NEW_PRIVATE_REASONING")); }
            seen.push(v);
            ([("content-type","text/event-stream")],completed(json!([
                {"type":"reasoning","encrypted_content":"NEW_PRIVATE_REASONING"},
                {"type":"function_call","id":"new-item","call_id":"local-read","name":"read_file","arguments":"{}"}
            ])))
        }
    }))).await;
    let context = ctx(accounts.clone(),upstream);
    let (base, gw) = serve(router(context)).await;
    let history = json!([
        {"role":"user","content":"original task"},
        {"type":"reasoning","encrypted_content":"OLD_PRIVATE_REASONING"},
        {"role":"assistant","content":"previous work is complete"},
        {"role":"user","content":"continue in the same local chat"}
    ]);
    let client = reqwest::Client::new();
    let first = client.post(format!("{base}/v1/responses")).bearer_auth("test-key")
        .header("x-codex-turn-metadata",turn("same-local-chat","new-turn"))
        .header("x-codex-turn-state","old-account-state")
        .json(&json!({"input":history,"stream":false})).send().await.unwrap();
    assert_eq!(first.status(),StatusCode::OK); first.bytes().await.unwrap();
    assert_eq!(accounts.store.binding(&chat).unwrap().as_deref(),Some("b"));
    assert_eq!(accounts.store.binding(&binding_key("opaque","OLD_PRIVATE_REASONING")).unwrap().as_deref(),Some("a"));
    let mut next = history.as_array().unwrap().clone();
    next.extend([
        json!({"type":"reasoning","encrypted_content":"NEW_PRIVATE_REASONING"}),
        json!({"type":"function_call","id":"new-item","call_id":"local-read","name":"read_file","arguments":"{}"}),
        json!({"type":"function_call_output","call_id":"local-read","output":"read exactly once"})
    ]);
    let second = client.post(format!("{base}/v1/responses")).bearer_auth("test-key")
        .header("x-codex-turn-metadata",turn("same-local-chat","new-turn"))
        .json(&json!({"input":next,"stream":false})).send().await.unwrap();
    assert_eq!(second.status(),StatusCode::OK); second.bytes().await.unwrap();
    assert_eq!(seen.lock().unwrap().len(),2);
    let logs = serde_json::to_string(&accounts.store.logs().unwrap()).unwrap();
    assert!(!logs.contains("PRIVATE_REASONING") && !logs.contains("original task") && !logs.contains("read exactly once"));
    gw.abort(); up.abort();
}

#[tokio::test]
async fn explicit_quota_refusal_selects_backup_but_server_error_is_not_replayed() {
    for status in [StatusCode::TOO_MANY_REQUESTS,StatusCode::INTERNAL_SERVER_ERROR] {
        let (_dir, accounts) = fixture(); add(&accounts,"a"); add(&accounts,"b");
        let seen = Arc::new(StdMutex::new(Vec::new())); let captured = seen.clone();
        let (upstream, up) = serve(Router::new().route("/responses",post(move |h: HeaderMap| {
            let captured = captured.clone(); async move {
                let account = h["chatgpt-account-id"].to_str().unwrap().to_owned();
                captured.lock().unwrap().push(account.clone());
                if account == "chatgpt-a" { (status,[("content-type","text/event-stream")],"private error body".to_owned()) }
                else { (StatusCode::OK,[("content-type","text/event-stream")],completed(json!([]))) }
            }
        }))).await;
        let context = ctx(accounts.clone(),upstream);
        context.scheduler.select_account(Some("a".into())).unwrap();
        let (base, gw) = serve(router(context)).await;
        let response = reqwest::Client::new().post(format!("{base}/v1/responses")).bearer_auth("test-key")
            .header("x-codex-turn-metadata",turn("quota-chat","first-turn"))
            .json(&json!({"input":[{"role":"user","content":"one task"}],"stream":false})).send().await.unwrap();
        assert_eq!(response.status(),if status==StatusCode::TOO_MANY_REQUESTS { StatusCode::OK } else { status });
        assert!(!response.text().await.unwrap().contains("private error body"));
        assert_eq!(*seen.lock().unwrap(),if status==StatusCode::TOO_MANY_REQUESTS { vec!["chatgpt-a","chatgpt-b"] } else { vec!["chatgpt-a"] });
        gw.abort(); up.abort();
    }
}

#[tokio::test]
async fn legacy_header_auth_discards_personal_credentials_and_rejects_fallback() {
    let (_dir, accounts) = fixture(); add(&accounts,"a");
    let (upstream, up) = serve(Router::new().route("/responses",post(|h: HeaderMap|async move {
        assert_eq!(h["authorization"],"Bearer fake-access-token");
        assert!(!h.contains_key("x-fusion-client-key"));
        ([("content-type","text/event-stream")],completed(json!([])))
    }))).await;
    let (base,gw) = serve(router(ctx(accounts.clone(),upstream))).await;
    let client = reqwest::Client::new();
    let url = format!("{base}/v1/responses");
    let denied = client.post(&url).bearer_auth("test-key").header("x-fusion-client-key", "wrong")
        .body("not json").send().await.unwrap();
    assert_eq!(denied.status(),StatusCode::UNAUTHORIZED);
    let accepted = client.post(&url).bearer_auth("PERSONAL_CREDENTIAL_MUST_BE_DISCARDED")
        .header("x-fusion-client-key", "test-key")
        .header("x-codex-turn-metadata", turn("authenticated-chat", "authenticated-turn"))
        .json(&json!({"input":[{"role":"user","content":"hello"}],"stream":false})).send().await.unwrap();
    assert_eq!(accepted.status(),StatusCode::OK); accepted.bytes().await.unwrap();
    assert!(!serde_json::to_string(&accounts.store.logs().unwrap()).unwrap().contains("PERSONAL_CREDENTIAL_MUST_BE_DISCARDED"));
    gw.abort(); up.abort();
}

#[tokio::test]
async fn rollover_late_original_turn_keeps_its_body_and_never_moves_to_new_account() {
    let (_dir, accounts) = fixture(); add(&accounts, "a"); add(&accounts, "b");
    let chat = binding_key("thread", "late-chat");
    accounts.store.bind(&chat, "a").unwrap();
    accounts.store.switch_chat_bindings(std::slice::from_ref(&chat), "a", "b").unwrap();
    accounts.store.bind(&binding_key("turn", "old-turn"), "a").unwrap();
    accounts.store.bind(&binding_key("opaque", "OLD_TURN_REASONING"), "a").unwrap();
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0)); let count = calls.clone();
    let (upstream, up) = serve(Router::new().route("/responses", post(move || {
        let count = count.clone(); async move {
            count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            ([("content-type", "text/event-stream")], completed(json!([])))
        }
    }))).await;
    let context = ctx(accounts.clone(), upstream);
    let mut headers = HeaderMap::new();
    headers.insert("x-codex-turn-metadata", turn("late-chat", "old-turn").parse().unwrap());
    headers.insert("x-codex-turn-state", "original-turn-state".parse().unwrap());
    let original = json!({"input":[{"role":"user","content":"old task"},
        {"type":"reasoning","encrypted_content":"OLD_TURN_REASONING"},
        {"type":"function_call","id":"original-item","call_id":"read","name":"read","arguments":"{}"},
        {"type":"function_call_output","call_id":"read","output":"already read"}],"stream":false});
    let mut preserved = original.clone();
    portable::sanitize_rolled_history(&context, &mut headers, &mut preserved).unwrap();
    assert_eq!(preserved, original);
    assert_eq!(headers["x-codex-turn-state"], "original-turn-state");
    let (base, gateway) = serve(router(context)).await;
    let response = reqwest::Client::new().post(format!("{base}/v1/responses"))
        .bearer_auth("test-key").headers(headers).json(&original).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::CONFLICT);
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert_eq!(accounts.store.binding(&binding_key("turn", "old-turn")).unwrap().as_deref(), Some("a"));
    gateway.abort(); up.abort();
}

#[tokio::test]
async fn rollover_unknown_current_reasoning_cannot_be_stripped_from_tool_continuation() {
    let (_dir, accounts) = fixture(); add(&accounts, "a"); add(&accounts, "b");
    let chat = binding_key("thread", "unknown-chat");
    accounts.store.bind(&chat, "a").unwrap();
    accounts.store.switch_chat_bindings(std::slice::from_ref(&chat), "a", "b").unwrap();
    accounts.store.bind(&binding_key("turn", "current-turn"), "b").unwrap();
    accounts.store.bind(&binding_key("opaque", "OLD_REASONING"), "a").unwrap();
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0)); let count = calls.clone();
    let (upstream, up) = serve(Router::new().route("/responses", post(move || {
        let count = count.clone(); async move {
            count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            ([("content-type", "text/event-stream")], completed(json!([])))
        }
    }))).await;
    let (base, gateway) = serve(router(ctx(accounts.clone(), upstream))).await;
    let response = reqwest::Client::new().post(format!("{base}/v1/responses")).bearer_auth("test-key")
        .header("x-codex-turn-metadata", turn("unknown-chat", "current-turn"))
        .json(&json!({"input":[{"role":"user","content":"original task"},
            {"type":"reasoning","encrypted_content":"OLD_REASONING"},
            {"role":"user","content":"new task"},
            {"type":"reasoning","encrypted_content":"UNKNOWN_CURRENT_REASONING"},
            {"type":"function_call","call_id":"read","name":"read","arguments":"{}"},
            {"type":"function_call_output","call_id":"read","output":"already read"}],"stream":false}))
        .send().await.unwrap();
    assert_eq!(response.status(), StatusCode::CONFLICT);
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert!(accounts.store.binding(&binding_key("opaque", "UNKNOWN_CURRENT_REASONING")).unwrap().is_none());
    gateway.abort(); up.abort();
}

#[tokio::test]
async fn rollover_compaction_stays_with_exhausted_original_account_without_sending_to_backup() {
    let (_dir, accounts) = fixture(); add(&accounts, "a"); add(&accounts, "b");
    let chat = binding_key("thread", "compact-chat");
    accounts.store.bind(&chat, "a").unwrap();
    accounts.store.bind(&binding_key("opaque", "ORIGINAL_COMPACTION"), "a").unwrap();
    exhaust(&accounts, "a");
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0)); let count = calls.clone();
    let (upstream, up) = serve(Router::new().route("/responses", post(move || {
        let count = count.clone(); async move {
            count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            ([("content-type", "text/event-stream")], completed(json!([])))
        }
    }))).await;
    let (base, gateway) = serve(router(ctx(accounts.clone(), upstream))).await;
    let response = reqwest::Client::new().post(format!("{base}/v1/responses")).bearer_auth("test-key")
        .header("x-codex-turn-metadata", turn("compact-chat", "next-turn"))
        .json(&json!({"input":[{"role":"user","content":"original task"},
            {"type":"compaction","encrypted_content":"ORIGINAL_COMPACTION"},
            {"role":"user","content":"continue"}],"stream":false})).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert_eq!(accounts.store.binding(&chat).unwrap().as_deref(), Some("a"));
    gateway.abort(); up.abort();
}

#[tokio::test]
async fn legacy_replay_responses_block_completed_server_error_and_output_eof_retries() {
    for mode in ["completed", "server_error", "output_eof"] {
        let (_dir, accounts) = fixture(); add(&accounts, "a"); add(&accounts, "b");
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0)); let count = calls.clone();
        let (upstream, up) = serve(Router::new().route("/responses", post(move || {
            let count = count.clone(); async move {
                count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let (status, body) = match mode {
                    "server_error" => (StatusCode::INTERNAL_SERVER_ERROR, "private upstream error".into()),
                    "output_eof" => (StatusCode::OK, format!("data: {}\n\n", json!({"type":"response.output_text.delta","delta":"PRIVATE_OUTPUT_CANARY"}))),
                    _ => (StatusCode::OK, completed(json!([]))),
                };
                (status, [("content-type", "text/event-stream")], body)
            }
        }))).await;
        let (base, gateway) = serve(router(ctx(accounts.clone(), upstream))).await;
        let url = format!("{base}/v1/responses");
        let body = json!({"input":[{"role":"user","content":"PRIVATE_INPUT_CANARY"}],"stream":true});
        let client = reqwest::Client::new();
        let first = client.post(&url).header("x-fusion-client-key", "test-key")
            .bearer_auth("PERSONAL_CREDENTIAL_MUST_BE_DISCARDED")
            .header("x-codex-turn-metadata", turn("legacy-chat", "same-turn"))
            .json(&body).send().await.unwrap();
        assert_eq!(first.status(), if mode == "server_error" { StatusCode::INTERNAL_SERVER_ERROR } else { StatusCode::OK });
        let _ = first.bytes().await;
        // An intervening quota refresh must not turn the repeated turn into a B dispatch.
        exhaust(&accounts, "a");
        let retry = client.post(&url).header("x-fusion-client-key", "test-key")
            .bearer_auth("PERSONAL_CREDENTIAL_MUST_BE_DISCARDED")
            .header("x-codex-turn-metadata", turn("legacy-chat", "same-turn"))
            .json(&body).send().await.unwrap();
        assert_eq!(retry.status(), StatusCode::BAD_REQUEST);
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        let logs = serde_json::to_string(&accounts.store.logs().unwrap()).unwrap();
        assert!(!logs.contains("PRIVATE_INPUT_CANARY") && !logs.contains("PRIVATE_OUTPUT_CANARY"));
        gateway.abort(); up.abort();
    }
}

#[tokio::test]
async fn tool_continuation_reports_upstream_sse_server_error_without_replaying() {
    let (_dir, accounts) = fixture();
    add(&accounts, "a");
    add(&accounts, "b");
    let chat = binding_key("thread", "failed-tool-chat");
    accounts.store.bind(&chat, "a").unwrap();
    let sse = concat!(
        "data: {\"type\":\"response.created\"}\r\n\r\n",
        "event: error\r\ndata: {\"type\":\"error\",\"code\":\"server_error\",\"message\":\"PRIVATE_ERROR_CANARY\"}\r\n\r\n"
    );
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = calls.clone();
    let (upstream, up) = serve(Router::new().route("/responses", post(move |h: HeaderMap| {
        let count = count.clone();
        async move {
            assert_eq!(h["chatgpt-account-id"], "chatgpt-a");
            count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Response::new(Body::from(sse))
        }
    }))).await;
    let context = ctx(accounts.clone(), upstream);
    let (base, gateway) = serve(router(context.clone())).await;
    let client = reqwest::Client::new();
    for (turn_id, stream) in [("stream-turn", true), ("json-turn", false)] {
        let input = json!([
            {"role":"user","content":"PRIVATE_INPUT_CANARY"},
            {"type":"function_call","call_id":"tool","name":"read","arguments":"{}"},
            {"type":"function_call_output","call_id":"tool","output":"PRIVATE_TOOL_CANARY"}
        ]);
        let send = || client.post(format!("{base}/v1/responses"))
            .bearer_auth("test-key")
            .header("x-codex-turn-metadata", turn("failed-tool-chat", turn_id))
            .json(&json!({"input":input,"stream":stream}))
            .send();
        let response = send().await.unwrap();
        let request_id = response.headers()["x-request-id"].to_str().unwrap().to_owned();
        if stream {
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(response.headers()["content-type"], "text/event-stream");
            assert_eq!(response.text().await.unwrap(), sse);
        } else {
            assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
            let error: Value = response.json().await.unwrap();
            assert_eq!(error["error"]["code"], "response_failed");
            assert_eq!(error["error"]["retryable"], false);
            assert!(!error.to_string().contains("PRIVATE_ERROR_CANARY"));
        }
        assert_eq!(send().await.unwrap().status(), StatusCode::BAD_REQUEST);

        let logs = accounts.store.logs().unwrap();
        let log = logs.iter().find(|log| log.id == request_id).unwrap();
        assert_eq!(log.status, "response_failed");
        assert!(log.advice.contains("服务端错误"));
        let diagnostic = log.diagnostic.as_ref().unwrap();
        assert_eq!(diagnostic.upstream_status, Some(200));
        assert_eq!(diagnostic.response_type, Some(ResponseType::Missing));
        assert_eq!(diagnostic.detected_response_type, Some(ResponseType::Sse));
        assert_eq!(diagnostic.failure_stage, Some(FailureStage::UpstreamRejected));
        assert_eq!(diagnostic.routing, Some(crate::diagnostics::RoutingDecision::ToolContinuation));
        let details = diagnostic.details.as_ref().unwrap();
        assert_eq!(details.origin.as_deref(), Some("upstream_service"));
        assert_eq!(details.terminal_event.as_deref(), Some("error"));
        assert_eq!(details.upstream_failure.as_deref(), Some("server"));
        let execution = diagnostic.execution.as_ref().unwrap();
        assert!(execution.terminal_received);
        let transport = execution.transport.as_ref().unwrap();
        assert!(!transport.output_event_observed && !transport.tool_call_observed);
        assert!(!serde_json::to_string(&logs).unwrap().contains("CANARY"));
        assert_eq!(accounts.store.binding(&binding_key("turn", turn_id)).unwrap().as_deref(), Some("a"));
    }
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
    assert!(context.scheduler.available(&accounts.store.account("a").unwrap()));
    gateway.abort();
    up.abort();
}

#[tokio::test]
async fn replay_guard_cancelled_queued_turn_can_be_sent_once_after_capacity_recovers() {
    let (_dir, accounts) = fixture(); add(&accounts, "a");
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0)); let count = calls.clone();
    let (upstream, up) = serve(Router::new().route("/responses", post(move || {
        let count = count.clone(); async move {
            count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            ([("content-type", "text/event-stream")], completed(json!([])))
        }
    }))).await;
    let context = ctx(accounts, upstream);
    context.scheduler.save_service_settings(18765, 1).unwrap();
    let occupied = context.scheduler.acquire(Some("a")).await.unwrap();
    let (base, gateway) = serve(router(context.clone())).await;
    let url = format!("{base}/v1/responses");
    let metadata = turn("queued-cancel-chat", "queued-cancel-turn");
    let body = json!({"input":[{"role":"user","content":"public queued task"}],"stream":false});
    let client = reqwest::Client::new();
    let queued_client = client.clone(); let queued_url = url.clone();
    let queued_metadata = metadata.clone(); let queued_body = body.clone();
    let pending = tokio::spawn(async move {
        queued_client.post(queued_url).header("x-fusion-client-key", "test-key")
            .header("x-codex-turn-metadata", queued_metadata).json(&queued_body).send().await.unwrap()
    });
    let id = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Some(request) = context.requests.snapshot().into_iter().find(|request| request.phase == "queued") {
                break request.id;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.expect("request must enter the actual account-capacity queue before cancellation");
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    context.requests.cancel(&id).await.unwrap();
    let cancelled = tokio::time::timeout(Duration::from_secs(3), pending).await.unwrap().unwrap();
    assert_eq!(cancelled.status().as_u16(), 499);
    assert!(context.requests.snapshot().is_empty());
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    drop(occupied);
    let retried = client.post(&url).header("x-fusion-client-key", "test-key")
        .header("x-codex-turn-metadata", metadata).json(&body).send().await.unwrap();
    assert_eq!(retried.status(), StatusCode::OK);
    retried.bytes().await.unwrap();
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    gateway.abort(); up.abort();
}

#[tokio::test]
async fn completed_parallel_tools_continue_after_sse_refusal_and_second_account_rejection() {
    let (_dir, accounts) = fixture();
    for id in ["a", "b", "c"] { add(&accounts, id); }
    let history = json!([
        {"role":"user","content":"public parallel fixture"},
        {"type":"function_call","call_id":"one","name":"write","arguments":"{}"},
        {"type":"function_call","call_id":"two","name":"read","arguments":"{}"},
        {"type":"function_call_output","call_id":"two","output":"already read"},
        {"type":"function_call_output","call_id":"one","output":"already written"}
    ]);
    let chat = binding_key("thread", "parallel-fixture");
    let task = binding_key("turn", "parallel-task");
    accounts.store.bind_many(&[chat.clone(),task.clone()],"a").unwrap();
    let seen = Arc::new(StdMutex::new(Vec::new()));
    let captured = seen.clone();
    let first = history.clone();
    let store = accounts.store.clone();
    let (upstream, up) = serve(Router::new().route("/responses", post(move |h: HeaderMap, Json(v): Json<Value>| {
        let (captured, first, store, chat, task) = (captured.clone(), first.clone(), store.clone(), chat.clone(), task.clone());
        async move {
            let id = h["chatgpt-account-id"].to_str().unwrap();
            captured.lock().unwrap().push(id.to_owned());
            assert_eq!(v["input"], first);
            assert_eq!(store.binding(&chat).unwrap().as_deref(), Some("a"));
            assert_eq!(store.binding(&task).unwrap().as_deref(), Some("a"));
            match id {
                "chatgpt-a" => ([("content-type","text/event-stream")], format!(
                    "data: {}\n\ndata: {}\n\n: keep-alive\n\ndata: [DONE]\n\n",
                    json!({"type":"response.created","response":{"id":"refused-attempt","output":[]}}),
                    json!({"type":"response.failed","response":{"error":{"code":"usage_limit_reached"}}})
                )).into_response(),
                "chatgpt-b" => (StatusCode::UNAUTHORIZED,
                    Json(json!({"error":{"code":"token_expired"}}))).into_response(),
                "chatgpt-c" => ([("content-type","text/event-stream")], completed(json!([]))).into_response(),
                _ => panic!("unexpected fixture account"),
            }
        }
    }))).await;
    let ctx = ctx(accounts.clone(), upstream);
    ctx.scheduler.select_account(Some("b".into())).unwrap();
    let (base, gw) = serve(router(ctx)).await;
    let response = reqwest::Client::new().post(format!("{base}/v1/responses")).bearer_auth("test-key")
        .header("x-codex-turn-metadata", turn("parallel-fixture", "parallel-task"))
        .json(&json!({"input":history})).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    response.bytes().await.unwrap();
    assert_eq!(*seen.lock().unwrap(), ["chatgpt-a","chatgpt-b","chatgpt-c"]);
    assert_eq!(accounts.store.binding(&binding_key("turn","parallel-task")).unwrap().as_deref(), Some("c"));
    assert!(accounts.store.binding(&binding_key("response","refused-attempt")).unwrap().is_none());
    assert!(accounts.store.account("a").unwrap().cooldown_until > crate::now());
    assert_eq!(accounts.store.account("b").unwrap().state, "reauth");
    gw.abort(); up.abort();
}

#[tokio::test]
async fn exhausted_account_after_business_header_or_event_is_skipped_at_next_tool_step() {
    for signal in ["header", "event", "other_meter"] {
        let (_dir, accounts) = fixture(); add(&accounts, "a"); add(&accounts, "b");
        let seen = Arc::new(StdMutex::new(Vec::new()));
        let captured = seen.clone();
        let (upstream, up) = serve(Router::new().route("/responses", post(move |h: HeaderMap, Json(v): Json<Value>| {
            let captured = captured.clone();
            async move {
                let id = h["chatgpt-account-id"].to_str().unwrap();
                captured.lock().unwrap().push(id.to_owned());
                if !portable::is_tool_step(&v) {
                    // Regression: the first valid snapshot used to be lost
                    // whenever authentication or inference crossed a second.
                    if signal != "other_meter" {
                        tokio::time::sleep(Duration::from_millis(1100)).await;
                    }
                    let call = json!({"type":"function_call","call_id":"x","name":"read","arguments":"{}"});
                    let mut headers = HeaderMap::new();
                    headers.insert("content-type", "text/event-stream".parse().unwrap());
                    let reset = crate::now() + 3600;
                    let event = if signal == "header" {
                        headers.insert("x-codex-primary-used-percent","100".parse().unwrap());
                        headers.insert("x-codex-primary-window-minutes","300".parse().unwrap());
                        headers.insert("x-codex-primary-reset-at",reset.to_string().parse().unwrap());
                        String::new()
                    } else {
                        let tag = if signal == "event" { "codex" } else { "other" };
                        // Multiple frames may be delivered together. A second
                        // window must not replace the first observation.
                        format!("data: {}\n\ndata: {}\n\n",
                            json!({"type":"codex.rate_limits","limit_name":tag,
                                "rate_limits":{"primary":{"used_percent":100,"window_minutes":300,"reset_at":reset}}}),
                            json!({"type":"codex.rate_limits","limit_name":tag,
                                "rate_limits":{"secondary":{"used_percent":40,"window_minutes":10080,"reset_at":reset+86400}}}))
                    };
                    let done = json!({"type":"response.completed","response":{"id":"previous-tool-model-step",
                        "status":"completed","output":[call]}});
                    return (headers, format!("{event}data: {done}\n\n"));
                }
                assert!(v["previous_response_id"].is_null());
                assert_eq!(v["input"].as_array().unwrap().len(), 3);
                (HeaderMap::new(), completed(json!([])))
            }
        }))).await;
        let ctx = ctx(accounts.clone(), upstream);
        ctx.scheduler.select_account(Some("a".into())).unwrap();
        let (base, gw) = serve(router(ctx)).await;
        let client = reqwest::Client::new();
        let user = json!({"role":"user","content":"public task"});
        let first = client.post(format!("{base}/v1/responses")).bearer_auth("test-key")
            .header("x-codex-turn-metadata", turn("quota-signals","the-turn"))
            .json(&json!({"input":[user]})).send().await.unwrap();
        assert_eq!(first.status(), StatusCode::OK);
        first.bytes().await.unwrap();
        let observed = accounts.store.account("a").unwrap().quota;
        if signal == "other_meter" {
            assert!(observed.is_none());
        } else {
            let observed = observed.unwrap();
            assert_eq!(observed["rateLimit"]["primary_window"]["used_percent"], 100.0);
            if signal == "event" {
                assert_eq!(observed["rateLimit"]["secondary_window"]["used_percent"], 40.0);
            }
        }
        let step = if signal == "event" {
            // The B request must contain the original user step and the tool call
            // from Fusion's verified, in-memory checkpoint.
            json!({"previous_response_id":"previous-tool-model-step","input":[
                {"type":"function_call_output","call_id":"x","output":"already done"}
            ]})
        } else {
            json!({"input":[user,
                {"type":"function_call","call_id":"x","name":"read","arguments":"{}"},
                {"type":"function_call_output","call_id":"x","output":"already done"}
            ]})
        };
        let second = client.post(format!("{base}/v1/responses")).bearer_auth("test-key")
            .header("x-codex-turn-metadata", turn("quota-signals","the-turn"))
            .json(&step).send().await.unwrap();
        assert_eq!(second.status(), StatusCode::OK);
        second.bytes().await.unwrap();
        let expected = if signal == "other_meter" { "chatgpt-a" } else { "chatgpt-b" };
        assert_eq!(*seen.lock().unwrap(), ["chatgpt-a",expected], "{signal}");
        gw.abort(); up.abort();
    }
}

#[tokio::test]
async fn output_before_quota_error_preserves_owner_and_blocks_changed_body_replay() {
    check_quota_error_with_output(false).await;
}

#[tokio::test]
async fn output_after_quota_error_preserves_owner_and_blocks_changed_body_replay() {
    check_quota_error_with_output(true).await;
}

async fn check_quota_error_with_output(refused_first: bool) {
    for output in [
        json!({"type":"response.output_text.delta","delta":"public partial output"}),
        json!({"type":"response.output_item.added","item":{"type":"function_call","name":"write","call_id":"x"}}),
    ] {
        let (_dir, accounts) = fixture(); add(&accounts, "a"); add(&accounts, "b");
        let seen = Arc::new(StdMutex::new(Vec::new()));
        let captured = seen.clone();
        let (upstream, up) = serve(Router::new().route("/responses", post(move |h: HeaderMap| {
            let (captured, output) = (captured.clone(), output.clone());
            async move {
                captured.lock().unwrap().push(h["chatgpt-account-id"].to_str().unwrap().to_owned());
                let error = json!({"type":"error","code":"usage_limit_reached"});
                let (first, second) = if refused_first { (error, output) } else { (output, error) };
                ([("content-type","text/event-stream")], format!("data: {first}\n\ndata: {second}\n\n"))
            }
        }))).await;
        let ctx = ctx(accounts.clone(), upstream);
        ctx.scheduler.select_account(Some("a".into())).unwrap();
        let (base, gw) = serve(router(ctx)).await;
        let client = reqwest::Client::new();
        let send = |message| client.post(format!("{base}/v1/responses")).bearer_auth("test-key")
            .header("x-codex-turn-metadata", turn("output-guard", "active-turn"))
            .json(&json!({"input":message,"stream":true})).send();
        let first = send("public original task").await.unwrap();
        assert_eq!(first.status(), StatusCode::OK);
        first.bytes().await.unwrap();
        let second = send("same turn with an altered body").await.unwrap();
        assert_eq!(second.status(), StatusCode::CONFLICT);
        assert_eq!(*seen.lock().unwrap(), ["chatgpt-a"]);
        assert_eq!(accounts.store.binding(&binding_key("turn","active-turn")).unwrap().as_deref(), Some("a"));
        gw.abort(); up.abort();
    }
}

#[tokio::test]
async fn a_429_with_execution_evidence_or_ambiguous_body_cannot_release_a_step() {
    for (content_type, body) in [
        ("application/json", r#"{"error":{"code":"usage_limit_reached","tool_calls":[{}]}}"#),
        ("application/json", r#"{"type":"response.output_item.added","item":{"type":"function_call"}}"#),
        ("text/event-stream", "data: {\"type\":\"response.output_text.delta\",\"delta\":\"x\"}\n\n"),
        ("application/json", "{\"error\":"),
    ] {
        let (_dir, accounts) = fixture();
        add(&accounts, "a");
        add(&accounts, "b");
        let seen = Arc::new(StdMutex::new(Vec::new()));
        let capture = seen.clone();
        let (upstream, up) = serve(Router::new().route("/responses", post(move |h: HeaderMap| {
            let capture = capture.clone();
            async move {
                capture.lock().unwrap().push(h["chatgpt-account-id"].to_str().unwrap().to_owned());
                (StatusCode::TOO_MANY_REQUESTS, [("content-type", content_type)], body)
            }
        }))).await;
        let (base, gw) = serve(router(ctx(accounts.clone(), upstream))).await;
        for input in ["public first", "public changed"] {
            let result = accounts.local_http.post(format!("{base}/v1/responses")).bearer_auth("test-key")
                .header("x-codex-turn-metadata", turn("guard-chat", "guard-turn"))
                .json(&json!({"input":input})).send().await.unwrap();
            assert_eq!(result.status(), StatusCode::CONFLICT);
        }
        assert_eq!(*seen.lock().unwrap(), ["chatgpt-a"]);
        assert!(accounts.store.account("a").unwrap().quota_cooldown.is_none());
        gw.abort();
        up.abort();
    }
}

#[test]
fn retry_floor_preserves_the_longest_delay_and_marks_unknown_headers() {
    let mut headers = HeaderMap::new();
    assert_eq!(retry_after(&headers), (None, true));
    let future = chrono::Utc::now() + chrono::Duration::seconds(180);
    let date = future.format("%a, %d %b %Y %H:%M:%S GMT").to_string();
    headers.append("retry-after", date.parse().unwrap());
    let (delay, known) = retry_after(&headers);
    assert!(known && (175..=180).contains(&delay.unwrap()));
    headers.append("retry-after", "240".parse().unwrap());
    headers.append("retry-after", "bad-value".parse().unwrap());
    assert_eq!(retry_after(&headers), (Some(240), false));
}
