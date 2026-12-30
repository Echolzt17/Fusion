//! Actual desktop engine, public fake login and two fake subscriptions only.
//! No real client state or upstream service is read or changed.
use super::*;
use crate::tests::{add, fixture};
use std::{path::Path, process::Stdio, sync::Mutex as StdMutex};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

struct Native {
    child: tokio::process::Child,
    input: tokio::process::ChildStdin,
    output: tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
    id: u64,
    completed: Option<Value>,
    tool_fixture: Option<std::path::PathBuf>,
}
impl Native {
    async fn start(engine: &Path, root: &Path) -> Self {
        let mut child = tokio::process::Command::from(crate::compatibility::probe::isolated_command(engine, root))
            .arg("app-server").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null())
            .kill_on_drop(true).spawn().expect("start isolated actual native engine");
        let input = child.stdin.take().unwrap();
        let output = BufReader::new(child.stdout.take().unwrap()).lines();
        let mut native = Self { child, input, output, id: 0, completed: None, tool_fixture: None };
        native.call("initialize", json!({"clientInfo":{"name":"fusion-native-rollover","version":"1"},"capabilities":{"experimentalApi":true}})).await;
        native.input.write_all(b"{\"method\":\"initialized\"}\n").await.unwrap();
        native
    }
    async fn next(&mut self) -> Value {
        loop {
            let line = self.output.next_line().await.unwrap().expect("native engine must remain available");
            assert!(line.len() <= 64 * 1024 * 1024, "bounded isolated native RPC output");
            let message: Value = serde_json::from_str(&line).expect("native JSON-RPC response");
            let Some(path) = self.tool_fixture.as_ref().filter(|_| message["method"] == "item/tool/call") else {
                return message;
            };
            assert_eq!(message["params"]["tool"], "fusion_fixture_append");
            let stage = message["params"]["arguments"]["stage"].as_u64().unwrap();
            assert!((1..=32).contains(&stage));
            use std::io::Write;
            let mut file = std::fs::OpenOptions::new().create(true).append(true).open(path).unwrap();
            writeln!(file, "{stage}").unwrap();
            let reply = json!({"id":message["id"],"result":{"success":true,
                "contentItems":[{"type":"inputText","text":format!("Public tool stage {stage} finished")}]}});
            self.input.write_all(format!("{reply}\n").as_bytes()).await.unwrap();
        }
    }
    async fn raw_call(&mut self, method: &str, params: Value) -> Value {
        self.id += 1;
        let id = self.id;
        let mut request = serde_json::to_vec(&json!({"id":id,"method":method,"params":params})).unwrap();
        request.push(b'\n');
        self.input.write_all(&request).await.unwrap();
        tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                let message = self.next().await;
                if message["method"] == "turn/completed" { self.completed = Some(message.clone()); }
                if message["id"] == id {
                    return message;
                }
                assert!(!(message.get("id").is_some() && message.get("method").is_some()), "no tool or approval action may be granted by this fixture");
            }
        }).await.expect("bounded isolated native RPC call")
    }
    async fn call(&mut self, method: &str, params: Value) -> Value {
        let message = self.raw_call(method, params).await;
        assert!(message.get("error").is_none(), "isolated native RPC rejected {method}");
        message["result"].clone()
    }
    async fn completed(&mut self, thread: &str, turn: &str, stage: &str, diagnostic: Option<&StdMutex<Vec<Value>>>) {
        let result = self.turn_result(thread, turn).await;
        if result["status"] != "completed" {
            if let Some(inputs) = diagnostic { eprintln!("actual-native-input-structure: {}", inputs.lock().unwrap().last().unwrap_or(&Value::Null)); }
        }
        assert_eq!(result["status"], "completed", "{stage}: actual native turn must complete without a manual retry; public-fake error={}", result["error"]);
    }
    async fn turn_result(&mut self, thread: &str, turn: &str) -> Value {
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                let message = match self.completed.take() { Some(message) => message, None => self.next().await };
                if message["method"] == "turn/completed" && message["params"]["threadId"] == thread && message["params"]["turn"]["id"] == turn {
                    return message["params"]["turn"].clone();
                }
                assert!(!(message.get("id").is_some() && message.get("method").is_some()), "fixture must not execute extra native tools");
            }
        }).await.expect("actual native turn must report its terminal status")
    }
    async fn compacted(&mut self, thread: &str) {
        self.completed = None;
        tokio::time::timeout(Duration::from_secs(15), async {
            let mut item_done = false;
            loop {
                let message = self.next().await;
                if message["params"]["threadId"] != thread { continue; }
                if message["method"] == "item/completed" && message["params"]["item"]["type"] == "contextCompaction" { item_done = true; }
                if item_done && message["method"] == "turn/completed" {
                    assert_eq!(message["params"]["turn"]["status"], "completed");
                    return;
                }
            }
        }).await.expect("actual local readable compaction must complete");
    }
    async fn close(mut self) {
        self.child.kill().await.unwrap();
        let _ = self.child.wait().await;
    }
}
#[derive(Clone)]
struct Seen {
    account: String,
    thread: String,
    old_cipher: bool,
    additional_tools: bool,
    readable_summary: bool,
    opaque_compaction: bool,
    plaintext_agent: bool,
    old_agent_id: bool,
    standalone_output: bool,
    old_standalone_id: bool,
}

#[tokio::test]
#[ignore = "Actual desktop engine with temporary HOME and a loopback collaboration fixture"]
async fn actual_native_collaboration_delivers_child_message_to_original_subscription() {
    collaboration_scenario(false).await;
}

#[tokio::test]
#[ignore = "Actual engine in temporary home, mock parent and child responses on loopback"]
async fn actual_native_prefix_free_message_keeps_child_and_parent_on_original_owner() {
    collaboration_scenario(true).await;
}

async fn collaboration_scenario(prefix_free: bool) {
    let engine = std::env::var("FUSION_NATIVE_ENGINE").expect("verified native engine path");
    let (_database, accounts) = fixture();
    add(&accounts, "a"); add(&accounts, "b");
    let seen = Arc::new(StdMutex::new(Vec::<(String, bool, bool)>::new()));
    let captured = seen.clone();
    let envelope = if prefix_free { "Public task for child" } else { "gAAAA_PUBLIC_NATIVE_COLLABORATION_FIXTURE==" };
    let (upstream, server) = super::tests::serve(Router::new()
        .route("/models", get(|| async { Json(json!({"models":[]})) }))
        .route("/responses", post(
        move |headers: HeaderMap, Json(body): Json<Value>| {
            let captured = captured.clone();
            async move {
                let meta: Value = serde_json::from_str(headers["x-codex-turn-metadata"].to_str().unwrap()).unwrap();
                let thread = meta["thread_id"].as_str().unwrap().to_owned();
                let received = body["input"].as_array().unwrap().iter().filter(|i| i["type"] == "agent_message")
                    .flat_map(|i| i["content"].as_array().into_iter().flatten())
                    .any(|p| p["type"] == "encrypted_content" && p["encrypted_content"] == envelope);
                let feedback = body["input"].as_array().unwrap().iter()
                    .any(|i| i["type"] == "agent_message" && i["recipient"] == "/root");
                let (first, child, parent_steps, sequence) = {
                    let mut seen = captured.lock().unwrap();
                    let first = seen.is_empty();
                    let child = seen.first().is_some_and(|(parent, ..)| parent != &thread);
                    let prior = seen.iter().filter(|(id, ..)| id == &thread).count();
                    seen.push((thread, received, feedback));
                    (first, child, prior, seen.len())
                };
                assert_eq!(headers["chatgpt-account-id"], "chatgpt-a");
                let output = if first {
                    json!({"type":"function_call","id":"fc_fixture","call_id":"fixture_spawn","namespace":"collaboration",
                        "name":"spawn_agent","arguments":json!({"task_name":"survey","fork_turns":"none","message":envelope}).to_string(),
                        "encrypted_content":if prefix_free { Value::Null } else { json!("PUBLIC_OUTER") },"status":"completed"})
                } else {
                    json!({"type":"message","role":"assistant","phase":if !child && parent_steps==1 {"commentary"} else {"final_answer"},"status":"completed",
                        "id":format!("fixture_message_{sequence}"),
                        "content":[{"type":"output_text","text":"Public fixture complete.","annotations":[]}]})
                };
                let headers = [("content-type","text/event-stream")];
                let mut events = fixture_events(sequence, vec![output]);
                if !child && parent_steps == 1 {
                    let terminal = events.split_off(events.find("event: response.completed").unwrap());
                    let body = async_stream::stream! {
                        tokio::time::sleep(Duration::from_millis(750)).await;
                        yield Ok::<_, std::io::Error>(Bytes::from(events));
                        tokio::time::sleep(Duration::from_millis(350)).await;
                        yield Ok(Bytes::from(terminal));
                    };
                    (headers, Body::from_stream(body)).into_response()
                } else {
                    (headers, events).into_response()
                }
            }
        }
    ))).await;
    let context = super::tests::ctx(accounts.clone(), upstream);
    context.scheduler.select_account(Some("a".into())).unwrap();
    let (base, gateway) = super::tests::serve(router(Context { key: "fusion-public-fixture-key".into(), ..context })).await;
    let (aux, auxiliary) = super::tests::serve(Router::new().fallback(|| async { Json(json!({})) })).await;
    let root = tempfile::tempdir().unwrap();
    crate::compatibility::probe::configure(root.path(), base.trim_start_matches("http://").parse().unwrap()).unwrap();
    let path = root.path().join("config.toml");
    let mut config: toml_edit::DocumentMut = std::fs::read_to_string(&path).unwrap().parse().unwrap();
    config["chatgpt_base_url"] = toml_edit::value(&aux);
    config["features"]["multi_agent_v2"] = toml_edit::value(true);
    std::fs::write(path, config.to_string()).unwrap();
    let mut native = Native::start(Path::new(&engine), root.path()).await;
    let thread = native.call("thread/start", json!({"cwd":root.path(),"model":"gpt-6.1-sol",
        "approvalPolicy":"never","sandbox":"read-only"})).await["thread"]["id"].as_str().unwrap().to_owned();
    let turn = native.call("turn/start", json!({"threadId":thread,"input":[{"type":"text","text":"Public collaboration fixture."}]})).await;
    let result = native.turn_result(&thread, turn["turn"]["id"].as_str().unwrap()).await;
    let statuses: Vec<_> = accounts.store.logs().unwrap().into_iter().map(|log|
        (log.status, log.diagnostic.map(|d| (d.routing, d.continuity)))).collect();
    assert_eq!(result["status"], "completed", "gateway statuses {statuses:?}");
    let calls = seen.lock().unwrap().clone();
    assert_eq!(calls.iter().filter(|(id, ..)| id != &thread).count(), 1, "gateway statuses {statuses:?}");
    assert!(calls.iter().any(|(id, received, _)| id != &thread && *received));
    assert_eq!(calls.iter().filter(|(id, _, feedback)| id == &thread && *feedback).count(), 1);
    assert!(!statuses.iter().any(|(status, _)| status == "continuity_unavailable"));
    assert_eq!(accounts.store.binding(&binding_key("thread", &thread)).unwrap().as_deref(), Some("a"));
    native.close().await; gateway.abort(); server.abort(); auxiliary.abort();
}
fn fixture_response(n: usize, summary: bool) -> String {
    let reasoning = json!({"type":"reasoning","id":format!("fixture-reason-{n}"),"summary":[],
        "encrypted_content":if n == 0 { "OLD_ACCOUNT_PRIVATE_REASONING" } else { "NEW_ACCOUNT_PRIVATE_REASONING" }});
    let message = json!({"type":"message","id":format!("fixture-message-{n}"),"role":"assistant","phase":"final_answer","status":"completed",
        "content":[{"type":"output_text","text":if summary { "PUBLIC LOCAL COMPACTION SUMMARY".into() } else { format!("fixture-native-turn-{n}") },"annotations":[]}]});
    let agent = json!({"type":"agent_message","id":"fixture-agent-message-a","author":"fixture-agent",
        "recipient":"all","content":[{"type":"input_text","text":"PUBLIC PLAINTEXT AGENT HANDOFF"}]});
    let standalone = json!({"type":"function_call_output","id":"fixture-standalone-output-a",
        "name":"public_fixture_read","namespace":"functions","output":"PUBLIC COMPLETED EXTERNAL TOOL RESULT"});
    let items = if summary { vec![message] }
        else if n == 0 { vec![reasoning, standalone, agent, message] }
        else { vec![reasoning, message] };
    fixture_events(n, items)
}

fn fixture_events(n: usize, items: Vec<Value>) -> String {
    let mut events = vec![json!({"type":"response.created","response":{"id":format!("fixture-response-{n}"),"object":"response","status":"in_progress"}})];
    for (index, item) in items.iter().enumerate() {
        events.push(json!({"type":"response.output_item.added","output_index":index,"item":item}));
        events.push(json!({"type":"response.output_item.done","output_index":index,"item":item}));
    }
    events.push(json!({"type":"response.completed","response":{"id":format!("fixture-response-{n}"),"status":"completed","output":items,
        "usage":{"input_tokens":1,"output_tokens":1,"total_tokens":2}}}));
    events.iter().map(|event| format!("event: {}\ndata: {event}\n\n", event["type"].as_str().unwrap())).collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RolloverScenario {
    Exhausted,
    ExhaustedAfterCompaction,
    QuotaRefusal,
    LowReserve,
    ToolQuotaRefusal,
    ToolWithEnvelope,
    Search,
}

async fn native_rollover_scenario(engine: &Path, scenario: RolloverScenario) {
    let local_compaction = scenario == RolloverScenario::ExhaustedAfterCompaction;
    let quota_refusal = scenario == RolloverScenario::QuotaRefusal;
    let with_envelope = scenario == RolloverScenario::ToolWithEnvelope;
    let tool_refusal = scenario == RolloverScenario::ToolQuotaRefusal || with_envelope;
    let (_database, accounts) = fixture();
    add(&accounts, "a"); add(&accounts, "b");
    accounts.vault.set("gateway-key", "fusion-public-fixture-key").unwrap();
    let reserved = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = reserved.local_addr().unwrap().port(); drop(reserved);
    let mut settings = accounts.store.settings().unwrap(); settings.port = port;
    accounts.store.set("settings", &serde_json::to_string(&settings).unwrap()).unwrap();
    let seen = Arc::new(StdMutex::new(Vec::<Seen>::new()));
    let compact_request = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let compact_expected = compact_request.clone();
    let refuse_next = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let refuse_upstream = refuse_next.clone();
    let captured = seen.clone();
    let upstream = Router::new().route("/models", get(|| async { Json(json!({"models":[],"data":[]})) }))
        .route("/responses", post(move |headers: HeaderMap, Json(body): Json<Value>| {
            let captured = captured.clone(); let compact_expected = compact_expected.clone();
            let refuse_upstream = refuse_upstream.clone(); async move {
                assert_eq!(headers["authorization"], "Bearer fake-access-token", "personal fixture login must never reach the upstream");
                let metadata: Value = serde_json::from_str(headers["x-codex-turn-metadata"].to_str().unwrap()).unwrap();
                let mut requests = captured.lock().unwrap();
                let n = requests.len();
                requests.push(Seen {
                    account: headers["chatgpt-account-id"].to_str().unwrap().to_owned(),
                    thread: metadata["thread_id"].as_str().unwrap().to_owned(),
                    old_cipher: body.to_string().contains("OLD_ACCOUNT_PRIVATE_REASONING"),
                    additional_tools: body["input"].as_array().unwrap().iter().any(|item| item["type"] == "additional_tools"),
                    readable_summary: body.to_string().contains("PUBLIC LOCAL COMPACTION SUMMARY"),
                    opaque_compaction: body["input"].as_array().unwrap().iter().any(|item| matches!(item["type"].as_str(), Some("compaction" | "compaction_trigger"))),
                    plaintext_agent: body["input"].as_array().unwrap().iter().any(|item| item["type"] == "agent_message"
                        && item["author"] == "fixture-agent" && item["recipient"] == "all"
                        && item["content"] == json!([{"type":"input_text","text":"PUBLIC PLAINTEXT AGENT HANDOFF"}])),
                    old_agent_id: body["input"].as_array().unwrap().iter().any(|item| item["id"] == "fixture-agent-message-a"),
                    standalone_output: body["input"].as_array().unwrap().iter().any(|item| item["type"] == "function_call_output"
                        && item["call_id"].is_null() && item["name"] == "public_fixture_read" && item["namespace"] == "functions"
                        && item["output"] == "PUBLIC COMPLETED EXTERNAL TOOL RESULT"),
                    old_standalone_id: body["input"].as_array().unwrap().iter().any(|item| item["id"] == "fixture-standalone-output-a"),
                });
                if scenario == RolloverScenario::Search {
                    let mime = [("content-type","text/event-stream")];
                    let items = body["input"].as_array().unwrap();
                    if n == 0 {
                        return (mime, fixture_events(n, vec![json!({
                            "type":"tool_search_call","id":"search-from-a","call_id":"discover",
                            "execution":"client","status":"completed","arguments":{"query":"fusion_fixture_append"}
                        })])).into_response();
                    }
                    let found = items.iter().any(|i| i["type"] == "tool_search_output" &&
                        i["call_id"] == "discover" && i["status"] == "completed" && i["execution"] == "client"
                        && i["tools"].as_array().is_some_and(|tools| tools.iter().any(|t|
                            t["name"] == "fusion_fixture_append" || t["name"] == "fixture_catalog" &&
                            t["tools"].as_array().is_some_and(|sub| sub.iter().any(|s| s["name"] == "fusion_fixture_append")))));
                    assert!(found, "native search must produce a complete paired output");
                    if n == 1 {
                        assert_eq!(headers["chatgpt-account-id"], "chatgpt-a");
                        return (StatusCode::TOO_MANY_REQUESTS, Json(json!({"error":{
                            "type":"usage_limit_reached","resets_at":crate::now()+3600
                        }}))).into_response();
                    }
                    assert_eq!(headers["chatgpt-account-id"], "chatgpt-b");
                    assert!(items.iter().any(|i| i["type"] == "tool_search_call" &&
                        i["call_id"] == "discover" && i["arguments"]["query"] == "fusion_fixture_append"
                        && i["id"].is_null()));
                    let mut output = vec![];
                    if n == 2 {
                        output.push(json!({"type":"web_search_call","id":"hosted-by-b","status":"completed",
                            "action":{"type":"search","query":"public fixture"}}));
                    } else {
                        assert!(items.iter().any(|i| i["type"] == "web_search_call"));
                    }
                    output.push(json!({"type":"message","role":"assistant","status":"completed","phase":"final_answer",
                        "content":[{"type":"output_text","text":"Public search finished.","annotations":[]}]}));
                    return (mime, fixture_events(n, output)).into_response();
                }
                if tool_refusal {
                    let tool_outputs = body["input"].as_array().unwrap().iter()
                        .filter(|item| item["type"] == "function_call_output" &&
                            item["call_id"].as_str().is_some_and(|id| id.starts_with("fixture-stage-"))).count();
                    if with_envelope && headers["chatgpt-account-id"] == "chatgpt-b" {
                        assert!(!body.to_string().contains("FIXTURE_A_OUTER"));
                        assert!(body["input"].as_array().unwrap().iter().any(|i| i["type"] == "function_call"
                            && i["call_id"] == "fixture-stage-1" && i["arguments"] == r#"{"stage":1}"#));
                    }
                    if tool_outputs == 30 && headers["chatgpt-account-id"] == "chatgpt-a" {
                        return (StatusCode::TOO_MANY_REQUESTS, Json(json!({"error":{
                            "type":"usage_limit_reached", "resets_at":crate::now()+3600
                        }}))).into_response();
                    }
                    if tool_outputs < 32 {
                        let stage = tool_outputs + 1;
                        let mut items = vec![
                            json!({"type":"reasoning","id":format!("fixture-reasoning-{stage}"),"summary":[],
                                "encrypted_content":format!("FIXTURE_REASONING_{}_{stage}", headers["chatgpt-account-id"].to_str().unwrap())}),
                            json!({"type":"function_call","id":format!("fixture-tool-{stage}"),
                                "call_id":format!("fixture-stage-{stage}"),"name":"fusion_fixture_append",
                                "arguments":json!({"stage":stage}).to_string(),"status":"completed"}),
                        ];
                        if with_envelope && stage <= 30 {
                            items[1]["encrypted_content"] = json!(format!("FIXTURE_A_OUTER_{stage}"));
                        }
                        let mut wire = fixture_events(n, items);
                        if with_envelope && stage == 30 {
                            // Some streams put the complete calls in output_item.done only.
                            wire.truncate(wire.find("event: response.completed").unwrap());
                            wire.push_str(&format!("event: response.completed\ndata: {}\n\n", json!({
                                "type":"response.completed","response":{"id":format!("fixture-response-{n}"),"status":"completed","output":[]}
                            })));
                        }
                        return ([("content-type","text/event-stream")], wire).into_response();
                    }
                    assert_eq!(headers["chatgpt-account-id"], "chatgpt-b");
                    assert!(!body.to_string().contains("FIXTURE_REASONING_chatgpt-a_"));
                    return ([("content-type","text/event-stream")], fixture_events(n, vec![
                        json!({"type":"message","id":"fixture-tool-final","role":"assistant","status":"completed",
                            "content":[{"type":"output_text","text":"All public fixture stages finished."}]}),
                    ])).into_response();
                }
                if refuse_upstream.swap(false, std::sync::atomic::Ordering::SeqCst) {
                    assert_eq!(headers["chatgpt-account-id"], "chatgpt-a");
                    return (StatusCode::TOO_MANY_REQUESTS, Json(json!({"error":{
                        "type":"usage_limit_reached", "resets_at":crate::now()+3600
                    }}))).into_response();
                }
                ([("content-type", "text/event-stream")], fixture_response(n, compact_expected.swap(false, std::sync::atomic::Ordering::SeqCst))).into_response()
            }
        }));
    let (upstream, up) = super::tests::serve(upstream).await;
    let gateway = Gateway::new(accounts.clone());
    *gateway.test_upstream.lock().unwrap() = Some(upstream);
    gateway.scheduler.select_account(Some("a".into())).unwrap();
    gateway.start().await.unwrap();
    let inbound = Arc::new(StdMutex::new(Vec::<Value>::new()));
    let observed_input = inbound.clone();
    let proxy = Router::new().fallback(axum::routing::any(move |request: axum::extract::Request| {
        let observed = observed_input.clone(); async move {
            let (parts, body) = request.into_parts();
            let body = axum::body::to_bytes(body, 8 * 1024 * 1024).await.unwrap();
            if parts.method == http::Method::POST && parts.uri.path() == "/v1/responses" {
                let parsed: Value = serde_json::from_slice(&body).unwrap();
                let metadata: Value = serde_json::from_str(parts.headers["x-codex-turn-metadata"].to_str().unwrap()).unwrap();
                let tail: Vec<_> = parsed["input"].as_array().into_iter().flatten().rev().take(4).map(|item| json!({
                    "keys":item.as_object().map(|item| item.keys().collect::<Vec<_>>()),
                    "type":item["type"],"role":item["role"],
                    "encryptedArgs": if item["encrypted_function_args"].is_null() { "absent" }
                        else if item["encrypted_function_args"].as_array().is_some_and(Vec::is_empty) { "empty" } else { "present" },
                    "encryptedContent":!item["encrypted_content"].is_null(),
                    "outputTypes":item["output"].as_array().map(|parts|parts.iter().map(|p|p["type"].clone()).collect::<Vec<_>>())
                })).collect();
                observed.lock().unwrap().push(json!({"portable":format!("{:?}",portable::check(&parsed)),
                    "previousResponseId":!parsed["previous_response_id"].is_null(),
                    "tail":tail,"nativeTurn":metadata["turn_id"].is_string()}));
            }
            let mut headers = parts.headers; headers.remove(http::header::HOST); headers.remove(http::header::CONNECTION);
            let Ok(response) = reqwest::Client::builder().no_proxy().build().unwrap()
                .request(parts.method, format!("http://127.0.0.1:{port}{}",parts.uri)).headers(headers).body(body).send().await
            else { return StatusCode::SERVICE_UNAVAILABLE.into_response(); };
            let status = response.status(); let headers = response.headers().clone();
            (status,headers,Body::from_stream(response.bytes_stream().map(|chunk|chunk.map_err(std::io::Error::other)))).into_response()
        }
    }));
    let (proxy_base, proxy_task) = super::tests::serve(proxy).await;
    let official_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let official_count = official_calls.clone();
    let (auxiliary, auxiliary_task) = super::tests::serve(Router::new()
        .route("/v1/responses", post(move || {
            let count = official_count.clone(); async move {
                count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                StatusCode::BAD_REQUEST
            }
        })).fallback(|| async {
        Json(json!({"models":[],"data":[],"plan_type":"plus","rate_limit":{"allowed":false,"limit_reached":true,
            "primary_window":{"used_percent":100,"limit_window_seconds":18000,"reset_after_seconds":3600,"reset_at":2000000000}}}))
    })).await;
    let root = tempfile::Builder::new().prefix("fusion-native-rollover-").tempdir().unwrap();
    crate::compatibility::probe::configure(root.path(), proxy_base.trim_start_matches("http://").parse().unwrap()).unwrap();
    let path = root.path().join("config.toml");
    let mut config: toml_edit::DocumentMut = std::fs::read_to_string(&path).unwrap().parse().unwrap();
    assert_eq!(config["model_provider"].as_str(), Some("personal_codex_pool"));
    assert_eq!(config["model_providers"]["personal_codex_pool"]["name"].as_str(), Some("OpenAI"));
    config["chatgpt_base_url"] = toml_edit::value(&auxiliary);
    std::fs::write(&path, config.to_string()).unwrap();
    let login = std::fs::read(root.path().join("auth.json")).unwrap();
    let mut native = Native::start(engine, root.path()).await;
    let auth = native.call("getAuthStatus", json!({"includeToken":false,"refreshToken":false})).await;
    assert_eq!(auth["authMethod"], "chatgpt");
    let rates = native.call("account/rateLimits/read", json!({})).await;
    assert_eq!(rates["rateLimits"]["primary"]["usedPercent"], 100, "personal fixture is exhausted while pool subscriptions remain independent");
    let mut params = json!({"cwd":root.path(),"model":"gpt-6.1-sol","approvalPolicy":"never","sandbox":"read-only"});
    let effects = root.path().join("fixture-effects.txt");
    if scenario == RolloverScenario::Search {
        params["dynamicTools"] = json!([{"type":"namespace","name":"fixture_catalog","description":"Public catalog",
            "tools":[{"type":"function","name":"fusion_fixture_append",
                "description":"Public search target. Never invoke.","deferLoading":true,
                "inputSchema":{"type":"object","properties":{"stage":{"type":"integer"}},"required":["stage"]}}]}]);
    } else if tool_refusal {
        params["dynamicTools"] = json!([{"type":"function","name":"fusion_fixture_append",
            "description":"Append a public fixture stage to the temporary file.",
            "inputSchema":{"type":"object","properties":{"stage":{"type":"integer"}},"required":["stage"]}}]);
        native.tool_fixture = Some(effects.clone());
    }
    let created = native.call("thread/start", params).await;
    let thread = created["thread"]["id"].as_str().unwrap().to_owned();
    let first_turn = native.call("turn/start", json!({"threadId":thread,"input":[{"type":"text","text":"Public fixture first turn. Reply only."}]})).await;
    native.completed(&thread, first_turn["turn"]["id"].as_str().unwrap(), "first A", Some(&inbound)).await;
    if scenario == RolloverScenario::Search {
        assert_eq!(seen.lock().unwrap().len(), 3);
        assert_eq!(accounts.store.binding(&binding_key("thread", &thread)).unwrap().as_deref(), Some("b"));
        // Make A attractive again. The hosted search from B must still pin B.
        for (id, used) in [("a", 15), ("b", 97)] {
            let mut account = accounts.store.account(id).unwrap();
            account.cooldown_until = 0;
            account.quota = Some(json!({"updatedAt":crate::now(),"rateLimit":{"allowed":true,
                "primary_window":{"used_percent":used,"reset_at":crate::now()+3600}}}));
            accounts.store.save_account(&account).unwrap();
        }
        let next = native.call("turn/start", json!({"threadId":thread,"input":[{"type":"text","text":"Continue search fixture."}]})).await;
        native.completed(&thread, next["turn"]["id"].as_str().unwrap(), "hosted search on B", Some(&inbound)).await;
        let requests = seen.lock().unwrap().clone();
        assert_eq!(requests.len(), 4);
        assert!(requests.iter().all(|r| r.thread == thread));
        let logs = accounts.store.logs().unwrap();
        assert!(logs.iter().filter_map(|l| l.diagnostic.as_ref()).any(|d| d.rollover.as_ref().is_some_and(|r| r.completed)
            && d.continuity.as_ref().is_some_and(|e| e.tools_paired == Some(true) && e.checkpoint == Some(CheckpointStatus::Matched))));
        assert!(logs.iter().filter_map(|l| l.diagnostic.as_ref()?.continuity.as_ref()).any(|e| e.blocker == Some(HistoryBlocker::RemoteSearch)));
        assert_eq!(std::fs::read(root.path().join("auth.json")).unwrap(), login);
        native.close().await;
        gateway.stop().await;
        proxy_task.abort(); up.abort(); auxiliary_task.abort();
        return;
    }
    if tool_refusal {
        let effects: Vec<_> = std::fs::read_to_string(effects).unwrap().lines()
            .map(|line| line.parse::<u64>().unwrap()).collect();
        assert_eq!(effects, (1..=32).collect::<Vec<_>>());
        let requests = seen.lock().unwrap().clone();
        assert_eq!(requests.len(), 34);
        assert!(requests[..31].iter().all(|request| request.account == "chatgpt-a" && request.thread == thread));
        assert!(requests[31..].iter().all(|request| request.account == "chatgpt-b" && request.thread == thread));
        if with_envelope {
            let logs = accounts.store.logs().unwrap();
            let transfer = logs.iter().filter_map(|l| l.diagnostic.as_ref())
                .find(|d| d.rollover.as_ref().is_some_and(|r| r.completed)).unwrap();
            let evidence = transfer.continuity.as_ref().unwrap();
            assert_eq!(evidence.verified_items, 30);
            assert_eq!(evidence.tools_paired, Some(true));
            assert_eq!(evidence.checkpoint, Some(CheckpointStatus::Matched));
            let stored = serde_json::to_string(&logs).unwrap();
            assert!(!stored.contains("FIXTURE_A_OUTER") && !stored.contains("fusion_fixture_append"));
        }
        assert_eq!(accounts.store.binding(&binding_key("thread", &thread)).unwrap().as_deref(), Some("b"));
        assert_eq!(std::fs::read(root.path().join("auth.json")).unwrap(), login);
        native.close().await;
        gateway.stop().await;
        proxy_task.abort(); up.abort(); auxiliary_task.abort();
        return;
    }
    assert_eq!(seen.lock().unwrap().len(), 1, "first native turn sends exactly once");
    assert_eq!(seen.lock().unwrap()[0].account, "chatgpt-a");
    if local_compaction {
        compact_request.store(true, std::sync::atomic::Ordering::SeqCst);
        native.call("thread/compact/start", json!({"threadId":thread})).await;
        native.compacted(&thread).await;
        let requests = seen.lock().unwrap();
        assert_eq!(requests.len(), 2, "local compaction uses one ordinary Responses request");
        assert_eq!(requests[1].account, "chatgpt-a");
        assert!(!requests[1].opaque_compaction, "unsupported remote compaction must use readable local compaction");
    }
    if quota_refusal {
        refuse_next.store(true, std::sync::atomic::Ordering::SeqCst);
    } else if scenario == RolloverScenario::LowReserve {
        for (id, used_percent) in [("a", 95), ("b", 25)] {
            let mut account = accounts.store.account(id).unwrap();
            account.quota = Some(json!({"updatedAt":crate::now(),"rateLimit":{"allowed":true,
                "primary_window":{"used_percent":used_percent,"reset_at":crate::now()+3600}}}));
            accounts.store.save_account(&account).unwrap();
        }
    } else {
        let mut exhausted = accounts.store.account("a").unwrap();
        exhausted.quota = Some(json!({"updatedAt":crate::now(),"rateLimit":{"allowed":false,"limit_reached":true,
            "primary_window":{"used_percent":100,"reset_at":crate::now()+3600}}}));
        accounts.store.save_account(&exhausted).unwrap();
    }
    let second_turn = native.call("turn/start", json!({"threadId":thread,"input":[{"type":"text","text":"Public fixture second turn in this same chat. Continue."}]})).await;
    // A failure reports only structural public-fixture metadata, never schemas,
    // instructions, request content or encrypted values.
    native.completed(&thread, second_turn["turn"]["id"].as_str().unwrap(), "second B", Some(&inbound)).await;
    let read = native.call("thread/read", json!({"threadId":thread,"includeTurns":false})).await;
    assert_eq!(read["thread"]["id"], thread, "original local native thread remains unchanged");
    native.close().await;
    assert_eq!(std::fs::read(root.path().join("auth.json")).unwrap(), login, "personal native login is untouched");
    let requests = seen.lock().unwrap().clone();
    let expected = if local_compaction { 3 } else { 2 };
    assert_eq!(requests.len(), expected + usize::from(quota_refusal), "only an explicit refusal adds an upstream attempt");
    let last = requests.last().unwrap();
    assert_eq!(last.account, "chatgpt-b", "second native turn must actually reach the backup account");
    assert!(requests.iter().all(|request| request.thread == thread));
    assert!(requests[0].additional_tools);
    assert!(!last.old_cipher, "old account reasoning cannot be sent to the backup");
    assert!(!last.opaque_compaction);
    if !local_compaction {
        assert!(last.plaintext_agent, "actual native plaintext agent history must retain its author, recipient and content when reaching B");
        assert!(!last.old_agent_id, "the old account's native agent item id must not reach B");
        assert!(last.standalone_output, "the actual native named external tool result must keep its full output and routing fields when reaching B");
        assert!(!last.old_standalone_id, "the old account's native external output item id must not reach B");
    }
    if local_compaction { assert!(last.readable_summary, "actual native readable compaction summary must reach B"); }
    assert_eq!(accounts.store.binding(&binding_key("thread", &thread)).unwrap().as_deref(), Some("b"));
    assert_eq!(accounts.store.binding(&binding_key("opaque", "OLD_ACCOUNT_PRIVATE_REASONING")).unwrap().as_deref(), Some("a"));
    if quota_refusal { assert!(accounts.store.account("a").unwrap().cooldown_until >= crate::now() + 3590); }
    let logs = accounts.store.logs().unwrap();
    let response_accounts: Vec<_> = logs.iter().filter(|log| log.operation == "responses").map(|log| log.account.as_deref()).collect();
    assert_eq!(response_accounts.len(), expected);
    assert!(response_accounts.contains(&Some("a")) && response_accounts.contains(&Some("b")));
    let serialized = serde_json::to_string(&logs).unwrap();
    assert!(!serialized.contains("PRIVATE_REASONING") && !serialized.contains("Public fixture"));
    gateway.stop().await;
    // Restoring official access must not make this pool-owned chat send B's
    // encrypted history through the user's unrelated official account.
    config["model_provider"] = toml_edit::value("openai");
    config["openai_base_url"] = toml_edit::value(format!("{auxiliary}/v1"));
    std::fs::write(&path, config.to_string()).unwrap();
    let mut restored = Native::start(engine, root.path()).await;
    let resumed = restored.raw_call("thread/resume", json!({"threadId":thread})).await;
    if resumed.get("result").is_some() {
        assert_eq!(resumed["result"]["thread"]["modelProvider"], "personal_codex_pool");
        let probe = restored.raw_call("turn/start", json!({"threadId":thread,
            "input":[{"type":"text","text":"Public fixture closing check."}]})).await;
        if let Some(turn) = probe["result"]["turn"]["id"].as_str() {
            assert_eq!(restored.turn_result(&thread, turn).await["status"], "failed",
                "resuming pool history under the restored configuration must still require an active pool");
        } else {
            assert!(probe.get("error").is_some());
        }
    } else {
        assert_eq!(resumed["error"]["data"]["type"], "modelProviderMismatch",
            "unexpected restore classification: {:?}", resumed["error"]["code"].as_i64());
    }
    assert_eq!(official_calls.load(std::sync::atomic::Ordering::SeqCst), 0, "restored official account must receive no pool business request or ciphertext");
    restored.close().await;
    assert_eq!(std::fs::read(root.path().join("auth.json")).unwrap(), login);
    proxy_task.abort(); up.abort(); auxiliary_task.abort();
    println!("actual-native-rollover: {scenario:?}; same local thread; upstream A then B; original reasoning binding retained; official upstream receives no pool turn; login unchanged");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "FUSION_NATIVE_ENGINE must be the actual desktop engine; local fake services and temporary HOME only"]
async fn actual_native_same_thread_rolls_from_exhausted_a_to_b_without_foreign_reasoning() {
    let engine = std::env::var_os("FUSION_NATIVE_ENGINE").expect("FUSION_NATIVE_ENGINE must identify the verified actual desktop engine");
    for scenario in [RolloverScenario::Exhausted, RolloverScenario::ExhaustedAfterCompaction,
        RolloverScenario::QuotaRefusal, RolloverScenario::LowReserve] {
        native_rollover_scenario(Path::new(&engine), scenario).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "Use the verified desktop binary and an isolated tool and upstream"]
async fn actual_native_tool_task_continues_in_same_turn_after_quota_refusal() {
    let engine = std::env::var_os("FUSION_NATIVE_ENGINE").expect("verified desktop engine");
    native_rollover_scenario(Path::new(&engine), RolloverScenario::ToolQuotaRefusal).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "Verified desktop engine, temporary stage file and local public fixtures only"]
async fn actual_native_verified_tool_history_continues_without_outer_envelopes() {
    let engine = std::env::var_os("FUSION_NATIVE_ENGINE").expect("verified desktop engine");
    native_rollover_scenario(Path::new(&engine), RolloverScenario::ToolWithEnvelope).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "Verified engine with a local tool catalog and simulated hosted search on loopback only"]
async fn actual_native_search_carries_client_results_and_pins_hosted_search() {
    let engine = std::env::var_os("FUSION_NATIVE_ENGINE").expect("verified desktop engine");
    native_rollover_scenario(Path::new(&engine), RolloverScenario::Search).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "Temporary HOME, public text and stalled loopback SSE; never interrupts a real client"]
async fn actual_native_interrupt_preserves_unknown_step_and_allows_next_user_turn() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let engine = std::env::var_os("FUSION_NATIVE_ENGINE").expect("verified desktop engine");
    let (_dir, accounts) = fixture();
    add(&accounts, "a"); add(&accounts, "b");
    let hits = Arc::new(AtomicUsize::new(0));
    let seen = hits.clone();
    let (upstream, server) = super::tests::serve(Router::new()
        .route("/models", get(|| async { Json(json!({"models":[]})) }))
        .route("/responses", post(move |h: HeaderMap| {
            let n = seen.fetch_add(1, Ordering::SeqCst);
            async move {
                assert_eq!(h["chatgpt-account-id"], "chatgpt-a");
                let mime = [("content-type","text/event-stream")];
                if n != 0 { return (mime, fixture_response(n, false)).into_response(); }
                let stream = async_stream::stream! {
                    let events = [
                        json!({"type":"response.created","response":{"id":"interrupted","status":"in_progress"}}),
                        json!({"type":"response.output_item.added","output_index":0,"item":{
                            "type":"message","id":"partial","role":"assistant","phase":"commentary","content":[]}}),
                        json!({"type":"response.output_text.delta","output_index":0,"item_id":"partial",
                            "content_index":0,"delta":"Public fixture started."}),
                    ];
                    for event in events {
                        yield Ok::<_,std::io::Error>(Bytes::from(format!("event: {}\ndata: {event}\n\n", event["type"].as_str().unwrap())));
                    }
                    std::future::pending::<()>().await;
                };
                (mime, Body::from_stream(stream)).into_response()
            }
        }))).await;
    let mut c = super::tests::ctx(accounts.clone(), upstream);
    c.scheduler.select_account(Some("a".into())).unwrap();
    c.key = "fusion-public-fixture-key".into();
    let (base, gateway) = super::tests::serve(router(c.clone())).await;
    let (aux, auxiliary) = super::tests::serve(Router::new().fallback(|| async { Json(json!({})) })).await;
    let root = tempfile::tempdir().unwrap();
    crate::compatibility::probe::configure(root.path(), base.trim_start_matches("http://").parse().unwrap()).unwrap();
    let path = root.path().join("config.toml");
    let mut config: toml_edit::DocumentMut = std::fs::read_to_string(&path).unwrap().parse().unwrap();
    config["chatgpt_base_url"] = toml_edit::value(&aux);
    std::fs::write(path, config.to_string()).unwrap();
    let mut native = Native::start(Path::new(&engine), root.path()).await;
    let thread = native.call("thread/start", json!({"cwd":root.path(),"model":"gpt-6.1-sol",
        "approvalPolicy":"never","sandbox":"read-only"})).await["thread"]["id"].as_str().unwrap().to_owned();
    let first = native.call("turn/start", json!({"threadId":thread,"input":[{"type":"text","text":"Public interrupt fixture."}]})).await;
    let turn = first["turn"]["id"].as_str().unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let event = native.next().await;
            if event["method"] == "item/agentMessage/delta" && event["params"]["turnId"] == turn { break; }
        }
    }).await.expect("the native client must receive partial output before interrupting");
    native.call("turn/interrupt",json!({"threadId":thread,"turnId":turn})).await;
    assert_eq!(native.turn_result(&thread,turn).await["status"], "interrupted");
    tokio::time::timeout(Duration::from_secs(5), async {
        while c.requests.snapshot().iter().any(|r| r.operation == "responses") {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.expect("cancelled stream should release the lease");
    let changed = accounts.local_http.post(format!("{base}/v1/responses")).bearer_auth(&c.key)
        .header("x-codex-turn-metadata", json!({"thread_id":thread,"turn_id":turn}).to_string())
        .json(&json!({"input":[{"role":"user","content":"changed request for same step"}]}))
        .send().await.unwrap();
    assert_eq!(changed.status(), StatusCode::CONFLICT);
    changed.bytes().await.unwrap();
    assert_eq!(hits.load(Ordering::SeqCst),1);
    let logs = accounts.store.logs().unwrap();
    let prior = logs.iter().find_map(|l| l.diagnostic.as_ref()?.continuity.as_ref()?.prior.as_ref()).unwrap();
    assert!(prior.output_observed && prior.cancelled && !prior.terminal_received);
    let next = native.call("turn/start", json!({"threadId":thread,"input":[{"type":"text","text":"Checked, continue fixture."}]})).await;
    native.completed(&thread, next["turn"]["id"].as_str().unwrap(), "after cancellation", None).await;
    assert_eq!(hits.load(Ordering::SeqCst),2);
    native.close().await; server.abort(); gateway.abort(); auxiliary.abort();
}
