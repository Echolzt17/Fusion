use super::tests::{ctx, serve};
use super::*;
use crate::tests::{add, fixture};
use std::sync::atomic::{AtomicUsize, Ordering};

fn metadata() -> String {
    json!({"thread_id":"public-thread","turn_id":"public-turn"}).to_string()
}

fn call() -> Value {
    json!({"type":"function_call","name":"fixture","call_id":"once",
        "arguments":"{}","status":"completed","encrypted_content":"PUBLIC_OPAQUE_MARKER"})
}

fn followup() -> Value {
    json!({"input":[{"role":"user","content":"public task"},call(),
        {"type":"function_call_output","call_id":"once","output":"PUBLIC_ALREADY_FINISHED"}]})
}

fn inspect(context: &Context, body: &Value) -> (bool, ContinuityEvidence) {
    let mut headers = HeaderMap::new();
    headers.insert("x-codex-turn-metadata", metadata().parse().unwrap());
    let mut audit = Audit::new(context.clone(), "responses");
    let ok = response_route(&mut audit, &headers, body)
        .unwrap()
        .is_some();
    (ok, audit.diagnostic.continuity.take().unwrap())
}

fn bind_task(c: &Context) -> String {
    let chat = binding_key("thread", "public-thread");
    c.accounts
        .store
        .bind_many(&[chat.clone(), binding_key("turn", "public-turn")], "a")
        .unwrap();
    chat
}

#[test]
fn visible_proof_matches_only_completed_payload_and_original_chat() {
    let (_dir, accounts) = fixture();
    add(&accounts, "a");
    let c = ctx(accounts, "http://127.0.0.1:1".into());
    let chat = bind_task(&c);
    let item = call();
    bind_output(&c, &json!({"output":[item]}), "a").unwrap();
    let original = followup();
    let (allowed, evidence) = inspect(&c, &original);
    assert!(!allowed);
    assert_eq!(evidence.blocker, Some(HistoryBlocker::UnverifiedEnvelope));
    assert_eq!(evidence.tools_paired, Some(true));
    readable::record(&c, "other-chat", "a", std::slice::from_ref(&item)).unwrap();
    assert!(!inspect(&c, &original).0);
    readable::record(&c, &chat, "a", std::slice::from_ref(&item)).unwrap();
    assert!(inspect(&c, &original).0);
    for (field, value) in [
        ("name", json!("changed")),
        ("namespace", json!("foreign")),
        ("arguments", json!(r#"{"extra":true}"#)),
        ("encrypted_content", json!("other")),
        ("encrypted_function_args", json!(["still-private"])),
        ("status", json!("in_progress")),
        ("unknown", json!("must not be forwarded")),
    ] {
        let mut altered = original.clone();
        altered["input"][1][field] = value;
        assert!(!inspect(&c, &altered).0, "{field}");
    }
    let mut missing = original.clone();
    missing["input"].as_array_mut().unwrap().pop();
    missing["input"]
        .as_array_mut()
        .unwrap()
        .push(json!({"role":"user","content":"next"}));
    let (allowed, evidence) = inspect(&c, &missing);
    assert!(!allowed);
    assert_eq!(evidence.tools_paired, Some(false));
    assert_eq!(evidence.blocker, Some(HistoryBlocker::IncompleteTools));
}

#[test]
fn readable_assistant_and_custom_tool_are_bound_to_their_exact_text() {
    let (_dir, accounts) = fixture();
    add(&accounts, "a");
    let c = ctx(accounts, "http://127.0.0.1:1".into());
    let chat = bind_task(&c);
    let output = json!([
        {"type":"message","role":"assistant","phase":"commentary","encrypted_content":"wrapped_text",
            "content":[{"type":"output_text","text":"visible update","annotations":[]}]},
        {"type":"custom_tool_call","name":"exec","call_id":"tool","input":"public payload",
            "status":"completed","encrypted_content":"wrapped_tool"}
    ]);
    bind_output(&c, &json!({"output":output}), "a").unwrap();
    readable::record(&c, &chat, "a", output.as_array().unwrap()).unwrap();
    let mut body = json!({"input":[{"role":"user","content":"task"},output[0],output[1],
        {"type":"custom_tool_call_output","call_id":"tool","output":"public result"}]});
    let (ok, info) = inspect(&c, &body);
    assert!(ok && info.verified_items == 2);
    let mut projected = body.clone();
    portable::apply_projection(&mut projected);
    assert!(!projected.to_string().contains("wrapped_"));
    assert_eq!(projected["input"][1]["content"], output[0]["content"]);
    assert_eq!(projected["input"][2]["input"], output[1]["input"]);
    body["input"][1]["content"][0]["text"] = json!("different");
    assert!(!inspect(&c, &body).0);
}

#[test]
fn client_search_requires_matching_results_and_hosted_search_images_and_compaction_stay_pinned() {
    let (_dir, accounts) = fixture();
    add(&accounts, "a");
    let c = ctx(accounts, "http://127.0.0.1:1".into());
    bind_task(&c);
    let user = json!({"role":"user","content":"public task"});
    let call = json!({"type":"tool_search_call","execution":"client","arguments":{"query":"fixture"},
        "call_id":"find","status":"completed","id":"old-search"});
    let result = json!({"type":"tool_search_output","call_id":"find","execution":"client",
        "tools":[{"type":"function","name":"fixture","parameters":{"type":"object"}}],"status":"completed"});
    let body = json!({"input":[user,call,result]});
    assert!(inspect(&c, &body).0);
    let projected = portable::project(&body).unwrap();
    assert!(projected["input"][1]["id"].is_null());
    assert_eq!(projected["input"][2], result);
    for (key, value) in [
        ("call_id", json!("other")),
        ("execution", json!("server")),
        ("status", json!("failed")),
        ("tools", json!([{"type":"file","file_id":"private"}])),
    ] {
        let mut invalid = body.clone();
        invalid["input"][2][key] = value;
        assert!(!inspect(&c, &invalid).0);
    }
    for (item, reason) in [
        (
            json!({"type":"web_search_call","status":"completed","id":"hosted"}),
            HistoryBlocker::RemoteSearch,
        ),
        (
            json!({"type":"compaction","encrypted_content":"compact"}),
            HistoryBlocker::Compaction,
        ),
        (
            json!({"type":"image_generation_call","id":"image"}),
            HistoryBlocker::ImageReference,
        ),
        (
            json!({"type":"agent_message","content":[{"type":"encrypted_content","encrypted_content":"agent"}]}),
            HistoryBlocker::EncryptedAgent,
        ),
    ] {
        let (ok, info) = inspect(&c, &json!({"input":[user,item,user]}));
        assert!(!ok);
        assert_eq!(info.blocker, Some(reason));
    }
}

#[test]
fn oversize_step_invalidates_old_delta_but_a_complete_large_inline_history_can_move() {
    let (_dir, accounts) = fixture();
    add(&accounts, "a");
    let c = ctx(accounts, "http://127.0.0.1:1".into());
    let chat = bind_task(&c);
    let turn = binding_key("turn", "public-turn");
    let reference = "prior";
    c.accounts
        .store
        .bind(&binding_key("response", reference), "a")
        .unwrap();
    let mut full = followup();
    full["input"][1]
        .as_object_mut()
        .unwrap()
        .remove("encrypted_content");
    let source = json!({"input":[full["input"][0]]});
    let terminal = json!({"id":reference,"output":[full["input"][1]]});
    c.checkpoints.lock().unwrap().record(
        chat.clone(),
        turn.clone(),
        "a",
        Some(source),
        Some(&terminal),
        Some(terminal["output"].as_array().unwrap()),
    );
    let mut delta = json!({"input":[full["input"][2]],"previous_response_id":reference});
    let (ok, info) = inspect(&c, &delta);
    assert!(ok);
    assert_eq!(info.checkpoint, Some(CheckpointStatus::Expanded));
    delta["instructions"] = json!("changed");
    let (ok, info) = inspect(&c, &delta);
    assert!(!ok);
    assert_eq!(info.checkpoint, Some(CheckpointStatus::OptionsChanged));
    full["input"][0]["content"] = json!("a".repeat(5 * MIB));
    let oversized = checkpoint::Checkpoints::source(&full);
    assert!(oversized.is_none());
    let large_terminal = json!({"id":"large","output":[full["input"][1]]});
    c.accounts
        .store
        .bind(&binding_key("response", "large"), "a")
        .unwrap();
    c.checkpoints.lock().unwrap().record(
        chat,
        turn,
        "a",
        oversized,
        Some(&large_terminal),
        Some(large_terminal["output"].as_array().unwrap()),
    );
    assert_eq!(
        inspect(&c, &delta).1.checkpoint,
        Some(CheckpointStatus::Mismatch)
    );
    delta["previous_response_id"] = json!("large");
    assert_eq!(
        inspect(&c, &delta).1.checkpoint,
        Some(CheckpointStatus::TooLarge)
    );
    assert!(inspect(&c, &full).0);
    full["input"][1]["arguments"] = json!(r#"{"different":true}"#);
    assert!(!inspect(&c, &full).0);
}

#[test]
fn readable_child_feedback_needs_matching_parent_completion_in_the_same_turn() {
    let (_dir, accounts) = fixture();
    add(&accounts, "a");
    let c = ctx(accounts, "http://127.0.0.1:1".into());
    let chat = bind_task(&c);
    let turn = binding_key("turn", "public-turn");
    let user = json!({"role":"user","content":"task"});
    let comment = json!({"type":"message","role":"assistant","phase":"commentary",
        "content":[{"type":"output_text","text":"progress"}]});
    let reply = json!({"type":"agent_message","author":"public-child","recipient":"parent",
        "content":[{"type":"input_text","text":"public reply"}]});
    let mut body = json!({"input":[user,comment,reply]});
    assert!(!inspect(&c, &body).0);
    let completed = json!({"id":"parent","output":[comment]});
    c.checkpoints.lock().unwrap().record(
        chat,
        turn,
        "a",
        Some(json!({"input":[user]})),
        Some(&completed),
        Some(completed["output"].as_array().unwrap()),
    );
    assert!(inspect(&c, &body).0);
    let projected = portable::project(&body).unwrap();
    assert_eq!(projected["input"][2], reply);
    body["input"][1]["content"][0]["text"] = json!("wrong");
    assert!(!inspect(&c, &body).0);
}

#[test]
fn every_announced_tool_needs_the_matching_completion_before_handoff() {
    let (_dir, accounts) = fixture();
    add(&accounts, "a");
    let c = ctx(accounts, "http://127.0.0.1:1".into());
    for (index, call_id, valid) in [
        (1, "unfinished", false),
        (0, "replaced", false),
        (0, "once", true),
    ] {
        let mut obs = Observer {
            streaming: true,
            capture_completed: true,
            ..Observer::default()
        };
        let events = [
            json!({"type":"response.output_item.added","output_index":index,
                "item":{"type":"function_call","call_id":call_id,"status":"in_progress","arguments":""}}),
            json!({"type":"response.output_item.done","output_index":0,"item":call()}),
            json!({"type":"response.completed","response":{"status":"completed","output":[]}}),
        ];
        for event in events {
            let frame = format!("data: {event}\n\r\n");
            for chunk in frame.as_bytes().chunks(3) {
                obs.push(chunk, &c, "a").unwrap();
            }
        }
        assert!(obs.terminal && obs.tool_call_observed);
        let items = obs
            .finished_items
            .reconcile(obs.completed.as_ref().unwrap());
        assert_eq!(
            items.is_some(),
            valid,
            "announced index {index}, id {call_id}"
        );
    }
}

#[test]
fn contradictory_completed_output_is_not_evidence_for_a_portable_step() {
    let mut finished = checkpoint::FinishedItems::default();
    finished.push(&json!({"item":call(),"output_index":0}));
    let mut changed = call();
    changed["arguments"] = json!(r#"{"changed":true}"#);
    assert!(finished.reconcile(&json!({"output":[changed]})).is_none());
    finished.push(&json!({"item":call(),"output_index":2}));
    assert!(finished.reconcile(&json!({"output":[]})).is_none());
}

#[tokio::test]
async fn cancelling_a_slow_quota_save_cannot_undo_an_already_observed_completion() {
    for streaming in [false, true] {
        let (_dir, accounts) = fixture();
        add(&accounts, "a");
        add(&accounts, "b");
        let hits = Arc::new(AtomicUsize::new(0));
        let counter = hits.clone();
        let lock = accounts.lock("b");
        let held = Arc::new(std::sync::Mutex::new(None));
        let hold = held.clone();
        let (upstream, server) = serve(Router::new().route("/responses", post(move |h: HeaderMap| {
            let (lock, hold, hits) = (lock.clone(), hold.clone(), counter.clone());
            async move {
                assert_eq!(h["chatgpt-account-id"], "chatgpt-b");
                hits.fetch_add(1,Ordering::SeqCst);
                let guard = lock.lock_owned().await;
                hold.lock().unwrap().replace(guard);
                let limits = json!({"type":"codex.rate_limits","limit_name":"codex",
                    "rate_limits":{"primary":{"used_percent":45,"window_minutes":300,"reset_at":crate::now()+3600}}});
                let done = json!({"type":"response.completed","response":{
                    "id":"quota-completed","status":"completed","output":[]}});
                ([("content-type","text/event-stream")], format!("data: {limits}\n\ndata: {done}\n\n"))
            }
        }))).await;
        let c = ctx(accounts, upstream);
        let chat = bind_task(&c);
        c.accounts.mark_failure("a", 429, 3600).await.unwrap();
        let (base, gateway) = serve(router(c.clone())).await;
        let mut body = followup();
        body["input"][1]
            .as_object_mut()
            .unwrap()
            .remove("encrypted_content");
        body["stream"] = json!(streaming);
        let request = c
            .accounts
            .local_http
            .post(format!("{base}/v1/responses"))
            .bearer_auth("test-key")
            .header("x-codex-turn-metadata", metadata())
            .json(&body);
        let repeat = request.try_clone().unwrap();
        let pending = tokio::spawn(async move {
            if let Ok(response) = request.send().await {
                let _ = response.bytes().await;
            }
        });
        let id = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if c.accounts
                    .store
                    .binding(&binding_key("response", "quota-completed"))
                    .unwrap()
                    .is_some()
                {
                    break c.requests.snapshot()[0].id.clone();
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        c.requests.cancel(&id).await.unwrap();
        held.lock().unwrap().take();
        pending.await.unwrap();
        assert_eq!(
            c.accounts.store.binding(&chat).unwrap().as_deref(),
            Some("b")
        );
        assert_eq!(
            c.accounts
                .store
                .binding(&binding_key("turn", "public-turn"))
                .unwrap()
                .as_deref(),
            Some("b")
        );
        let logs = c.accounts.store.logs().unwrap();
        let d = logs
            .iter()
            .find(|l| l.id == id)
            .unwrap()
            .diagnostic
            .as_ref()
            .unwrap();
        assert!(
            d.rollover.as_ref().unwrap().completed
                && d.execution.as_ref().unwrap().terminal_received
        );
        assert_eq!(
            repeat.send().await.unwrap().status(),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        gateway.abort();
        server.abort();
    }
}

async fn start_split(
    terminal: bool,
) -> (
    tempfile::TempDir,
    Context,
    String,
    Arc<AtomicUsize>,
    JoinHandle<()>,
    JoinHandle<()>,
) {
    let (dir, accounts) = fixture();
    add(&accounts, "a");
    add(&accounts, "b");
    let hits = Arc::new(AtomicUsize::new(0));
    let count = hits.clone();
    let (upstream, server) = serve(Router::new().route("/responses", post(move |h: HeaderMap, Json(v): Json<Value>| {
        let n = count.fetch_add(1, Ordering::SeqCst);
        async move {
            let mime = [("content-type", "text/event-stream")];
            if n > 0 {
                assert_eq!(h["chatgpt-account-id"], "chatgpt-b");
                assert!(!v.to_string().contains("PUBLIC_OPAQUE_MARKER"));
                assert_eq!(v["input"][2]["output"], "PUBLIC_ALREADY_FINISHED");
                return (mime, "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",\"output\":[]}}\n\n").into_response();
            }
            assert_eq!(h["chatgpt-account-id"], "chatgpt-a");
            let body = async_stream::stream! {
                let done = json!({"type":"response.output_item.done","output_index":0,"item":call()});
                yield Ok::<_, std::io::Error>(Bytes::from(format!("data: {done}\n\n")));
                if terminal {
                    tokio::time::sleep(Duration::from_millis(140)).await;
                    let end = json!({"type":"response.completed","response":{"id":"public-completion","output":[],"status":"completed"}});
                    yield Ok(Bytes::from(format!("data: {end}\n\n")));
                } else {
                    std::future::pending::<()>().await;
                }
            };
            (mime, Body::from_stream(body)).into_response()
        }
    }))).await;
    let context = ctx(accounts, upstream);
    context.scheduler.select_account(Some("a".into())).unwrap();
    let (base, gateway) = serve(router(context.clone())).await;
    (dir, context, base, hits, server, gateway)
}

async fn first_chunk(context: &Context, base: &str) -> String {
    let mut response = context
        .accounts
        .local_http
        .post(format!("{base}/v1/responses"))
        .bearer_auth("test-key")
        .header("x-codex-turn-metadata", metadata())
        .json(&json!({"stream":true,"input":[{"role":"user","content":"public task"}]}))
        .send()
        .await
        .unwrap();
    let request_id = response.headers()["x-request-id"]
        .to_str()
        .unwrap()
        .to_owned();
    let chunk = tokio::time::timeout(Duration::from_secs(3), response.chunk())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(String::from_utf8_lossy(&chunk).contains("output_item.done"));
    drop(response);
    tokio::time::timeout(Duration::from_secs(3), async {
        while !context.requests.snapshot().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    request_id
}

#[tokio::test]
async fn split_tool_boundary_commits_before_client_advances_and_never_reissues_the_tool() {
    let (_dir, c, base, hits, server, gateway) = start_split(true).await;
    first_chunk(&c, &base).await;
    assert_eq!(c.accounts.store.logs().unwrap()[0].status, "success");
    c.accounts.mark_failure("a", 429, 3600).await.unwrap();
    let next = c
        .accounts
        .local_http
        .post(format!("{base}/v1/responses"))
        .bearer_auth("test-key")
        .header("x-codex-turn-metadata", metadata())
        .json(&followup())
        .send()
        .await
        .unwrap();
    assert_eq!(next.status(), StatusCode::OK);
    next.bytes().await.unwrap();
    let logs = c.accounts.store.logs().unwrap();
    let d = logs
        .iter()
        .find_map(|l| l.diagnostic.as_ref().filter(|d| d.rollover.is_some()))
        .unwrap();
    assert!(d.rollover.as_ref().unwrap().completed);
    let info = d.continuity.as_ref().unwrap();
    assert_eq!(info.checkpoint, Some(CheckpointStatus::Matched));
    assert_eq!(info.tools_paired, Some(true));
    assert_eq!(info.verified_items, 1);
    assert_eq!(hits.load(Ordering::SeqCst), 2);
    gateway.abort();
    server.abort();
}

#[tokio::test]
async fn cancelled_step_without_terminal_correlates_exact_409_and_stays_reserved_after_restart() {
    let (dir, c, base, hits, server, gateway) = start_split(false).await;
    let id = first_chunk(&c, &base).await;
    let response = c
        .accounts
        .local_http
        .post(format!("{base}/v1/responses"))
        .bearer_auth("test-key")
        .header("x-codex-turn-metadata", metadata())
        .json(&followup())
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CONFLICT);
    response.bytes().await.unwrap();
    let reopened = crate::storage::Store::open(&dir.path().join("pool.sqlite")).unwrap();
    let key = binding_key("responses-step/v1", &binding_key("turn", "public-turn"));
    let digest = key.split_once(':').unwrap().1;
    assert!(reopened.claim_native_replay(digest, &[]).is_err());
    assert!(reopened.prior_step(digest, "another-chat").is_none());
    let logs = reopened.logs().unwrap();
    let prior = logs
        .iter()
        .find_map(|l| l.diagnostic.as_ref()?.continuity.as_ref()?.prior.as_ref())
        .unwrap();
    assert_eq!(prior.request_id, id);
    assert!(prior.cancelled && prior.tool_observed && !prior.terminal_received);
    let text = serde_json::to_string(&logs).unwrap();
    assert!(!text.contains("PUBLIC_OPAQUE_MARKER") && !text.contains("PUBLIC_ALREADY_FINISHED"));
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    gateway.abort();
    server.abort();
}
