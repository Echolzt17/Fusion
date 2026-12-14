use super::tests::{ctx, serve};
use super::*;
use crate::tests::{add, fixture};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

// Stall the SOCKS greeting before any HTTP bytes can be sent. Later connections
// reach a local fake upstream. No system proxy, real account or external service.
async fn flaky_proxy(
    destination: SocketAddr,
    failures: usize,
) -> (reqwest::Client, Arc<AtomicUsize>, Arc<tokio::sync::Notify>, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy = format!("socks5h://{}", listener.local_addr().unwrap());
    let attempts = Arc::new(AtomicUsize::new(0));
    let observed = attempts.clone();
    let failed = Arc::new(tokio::sync::Notify::new());
    let signal = failed.clone();
    let task = tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut greeting = [0; 2];
            socket.read_exact(&mut greeting).await.unwrap();
            assert_eq!(greeting[0], 5);
            let mut methods = vec![0; greeting[1] as usize];
            socket.read_exact(&mut methods).await.unwrap();
            let attempt = observed.fetch_add(1, Ordering::SeqCst) + 1;
            if attempt <= failures {
                // Wait for the client's connect deadline to close this attempt.
                let mut extra = [0];
                assert_eq!(socket.read(&mut extra).await.unwrap_or(0), 0);
                signal.notify_one();
                continue;
            }
            socket.write_all(&[5, 0]).await.unwrap();
            let mut connect = [0; 5];
            socket.read_exact(&mut connect).await.unwrap();
            assert_eq!(&connect[..4], &[5, 1, 0, 3]);
            let mut target = vec![0; connect[4] as usize + 2];
            socket.read_exact(&mut target).await.unwrap();
            assert_eq!(&target[..target.len() - 2], b"fixture.invalid");
            let mut upstream = TcpStream::connect(destination).await.unwrap();
            socket.write_all(&[5, 0, 0, 1, 127, 0, 0, 1, 0, 80]).await.unwrap();
            let _ = tokio::io::copy_bidirectional(&mut socket, &mut upstream).await;
        }
    });
    let client = reqwest::Client::builder().no_proxy()
        .proxy(reqwest::Proxy::all(proxy).unwrap())
        .retry(reqwest::retry::never()).pool_max_idle_per_host(0)
        .connect_timeout(Duration::from_millis(100)).build().unwrap();
    (client, attempts, failed, task)
}

#[tokio::test]
async fn transient_handshake_failure_reconnects_once_and_sends_identical_business_request_once() {
    let (_dir, accounts) = fixture();
    let business = Arc::new(AtomicUsize::new(0));
    let hits = business.clone();
    let (upstream, server) = serve(Router::new().route("/responses", post(
        move |headers: HeaderMap, Json(body): Json<Value>| {
            hits.fetch_add(1, Ordering::SeqCst);
            async move {
                assert_eq!(headers["authorization"], "Bearer fake-token");
                assert_eq!(headers["chatgpt-account-id"], "fake-account");
                assert_eq!(headers["session_id"], "fake-session");
                assert_eq!(body, json!({"input":"fake-prompt", "stream":true}));
                // A successful connection's generation may outlive its 100ms
                // connector deadline; only the original send deadline applies.
                tokio::time::sleep(Duration::from_millis(250)).await;
                "done"
            }
        }
    ))).await;
    let (client, attempts, _, proxy) = flaky_proxy(upstream[7..].parse().unwrap(), 1).await;
    let context = ctx(accounts, upstream);
    let telemetry:transport::Telemetry=Default::default();
    let response = transport::send_observed(&context, client.post("http://fixture.invalid/responses")
        .bearer_auth("fake-token").header("chatgpt-account-id", "fake-account")
        .header("session_id", "fake-session").json(&json!({"input":"fake-prompt", "stream":true})), Duration::from_secs(180), telemetry.clone(), None, "responses", &mut false)
        .await.unwrap();
    assert_eq!(response.text().await.unwrap(), "done");
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    assert_eq!(business.load(Ordering::SeqCst), 1);
    let t=telemetry.lock().unwrap();
    assert!(t.reconnect_started && t.reconnect_recovered && t.valid());
    assert_eq!(t.attempts.len(),2);
    assert_eq!(t.attempts[0].body_bytes_yielded,0);
    assert_eq!(t.attempts[1].body_bytes_yielded,t.request_bytes.unwrap());
    assert!(!serde_json::to_string(&*t).unwrap().contains("fake-"));
    proxy.abort(); server.abort();
}

#[tokio::test]
async fn reconnect_is_bounded_and_streaming_bodies_are_not_retried() {
    let (_dir, accounts) = fixture();
    for cloneable in [true, false] {
        let (client, attempts, _, proxy) = flaky_proxy("127.0.0.1:1".parse().unwrap(), usize::MAX).await;
        let context = ctx(accounts.clone(), "http://fixture.invalid".into());
        let body = if cloneable { reqwest::Body::from("fake-prompt") } else {
            reqwest::Body::wrap_stream(futures_util::stream::once(async {
                Ok::<_, std::io::Error>(Bytes::from_static(b"fake-prompt"))
            }))
        };
        let failure = send(&context, client.post("http://fixture.invalid/responses").body(body)).await.unwrap_err();
        assert_eq!(failure.stage, FailureStage::Connect);
        assert_eq!(attempts.load(Ordering::SeqCst), if cloneable { 2 } else { 1 });
        assert!(!failure.message.contains("fake-"));
        proxy.abort();
    }
}

#[tokio::test]
async fn cancellation_and_original_deadline_stop_the_reconnect_delay() {
    let (_dir, accounts) = fixture();
    for cancel in [true, false] {
        let (client, attempts, failed, proxy) = flaky_proxy("127.0.0.1:1".parse().unwrap(), usize::MAX).await;
        let context = ctx(accounts.clone(), "http://fixture.invalid".into());
        let token = context.cancel.clone();
        let sending = tokio::spawn(async move {
            send_timeout(&context, client.post("http://fixture.invalid/responses").body("fake-prompt"),
                if cancel { Duration::from_secs(3) } else { Duration::from_millis(100) }).await
        });
        tokio::time::timeout(Duration::from_secs(2), failed.notified()).await.unwrap();
        if cancel { token.cancel(); }
        let failure = tokio::time::timeout(Duration::from_secs(1), sending).await.unwrap().unwrap().unwrap_err();
        assert_eq!(failure.code, if cancel { "service_stopped" } else { "upstream_header_timeout" });
        // Wait past the backoff to catch a detached retry after cancellation.
        tokio::time::sleep(Duration::from_millis(5100)).await;
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
        proxy.abort();
    }
}

#[tokio::test]
async fn sent_request_without_response_headers_and_http_rejections_are_never_replayed() {
    let (_dir, accounts) = fixture();
    for response in [None, Some("429 Too Many Requests"), Some("502 Bad Gateway")] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (client, attempts, _, proxy) = flaky_proxy(listener.local_addr().unwrap(), 0).await;
        let upstream = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0; 4096];
            assert!(socket.read(&mut request).await.unwrap() > 0);
            if let Some(status) = response {
                socket.write_all(format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
            }
            // EOF before any response headers is still uncertain execution.
            socket.shutdown().await.unwrap();
        });
        let context = ctx(accounts.clone(), "http://fixture.invalid".into());
        let result = send(&context, client.post("http://fixture.invalid/responses").body("fake-prompt")).await;
        match response {
            Some("429 Too Many Requests") => assert_eq!(result.unwrap().status(), StatusCode::TOO_MANY_REQUESTS),
            Some(_) => assert_eq!(result.unwrap().status(), StatusCode::BAD_GATEWAY),
            None => assert_eq!(result.unwrap_err().stage, FailureStage::ResponseHeaders),
        }
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
        upstream.await.unwrap(); proxy.abort();
    }
}

#[tokio::test]
async fn native_replay_guard_releases_only_when_the_connector_proves_no_dispatch() {
    for connected in [false, true] {
        let (_dir, accounts) = fixture();
        add(&accounts, "a");
        let socket = tokio::net::TcpSocket::new_v4().unwrap();
        socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let address = socket.local_addr().unwrap();
        let (reserved, upstream) = if connected {
            let listener = socket.listen(1).unwrap();
            let task = tokio::spawn(async move {
                let (mut client, _) = listener.accept().await.unwrap();
                let mut data = [0; 4096];
                assert!(client.read(&mut data).await.unwrap() > 0);
                client.shutdown().await.unwrap();
                listener
            });
            (None, Some(task))
        } else {
            (Some(socket), None)
        };
        let (base, gateway) = serve(router(ctx(accounts.clone(), format!("http://{address}")))).await;
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let submit = || client.post(format!("{base}/v1/responses"))
            .bearer_auth("test-key")
            .header("x-codex-turn-metadata", r#"{"thread_id":"connect-fixture","turn_id":"public-turn"}"#)
            .json(&json!({"input":"public fixture task","stream":false}));
        let first = submit().send().await.unwrap();
        assert_eq!(first.status(), StatusCode::BAD_GATEWAY);
        let turn = binding_key("turn", "public-turn");
        assert_eq!(accounts.store.binding(&turn).unwrap().as_deref(), connected.then_some("a"));
        let listener = if let Some(upstream) = upstream {
            upstream.await.unwrap()
        } else {
            reserved.unwrap().listen(1).unwrap()
        };
        let hits = Arc::new(AtomicUsize::new(0));
        let accepted = hits.clone();
        let server = tokio::spawn(async move {
            axum::serve(listener, Router::new().route("/responses", post(move || {
                accepted.fetch_add(1, Ordering::SeqCst);
                async {
                    ([("content-type", "text/event-stream")],
                     "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",\"output\":[]}}\n\n")
                }
            }))).await.unwrap();
        });
        let second = submit().json(&json!({"input":"public fixture task","stream":true})).send().await.unwrap();
        assert_eq!(second.status(), if connected { StatusCode::BAD_REQUEST } else { StatusCode::OK });
        second.bytes().await.unwrap();
        assert_eq!(hits.load(Ordering::SeqCst), usize::from(!connected));
        server.abort(); gateway.abort();
    }
}

async fn wait_for_retry(context: &Context) -> String {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Some(request) = context.requests.snapshot().into_iter().find(|r| r.phase == "reconnecting") {
                return request.id;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.expect("gateway must reach its pre-dispatch backoff")
}

#[tokio::test]
async fn cancellation_releases_only_during_proven_pre_dispatch_backoff() {
    for during_backoff in [true, false] {
        let (_dir, accounts) = fixture();
        add(&accounts, "a");
        let socket = tokio::net::TcpSocket::new_v4().unwrap();
        socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let context = ctx(accounts.clone(), format!("http://{}", socket.local_addr().unwrap()));
        let (base, gateway) = serve(router(context.clone())).await;
        let submit = || accounts.local_http.post(format!("{base}/v1/responses"))
            .bearer_auth("test-key")
            .header("x-codex-turn-metadata", r#"{"thread_id":"retry-fixture","turn_id":"retry-turn"}"#)
            .json(&json!({"input":"fixture","stream":false}));
        let pending = tokio::spawn(submit().send());
        let id = wait_for_retry(&context).await;
        let listener = socket.listen(1).unwrap();
        let turn = binding_key("turn", "retry-turn");
        assert_eq!(accounts.store.binding(&turn).unwrap().as_deref(), Some("a"));
        let _sent = if during_backoff {
            None
        } else {
            let (mut upstream, _) = tokio::time::timeout(Duration::from_secs(8), listener.accept())
                .await.unwrap().unwrap();
            assert!(upstream.read(&mut [0; 1024]).await.unwrap() > 0);
            Some(upstream)
        };
        context.requests.cancel(&id).await.unwrap();
        assert_eq!(pending.await.unwrap().unwrap().status().as_u16(), 499);
        assert!(context.requests.snapshot().is_empty());
        assert!(!context.scheduler.is_active("a"));
        assert_eq!(accounts.store.binding(&turn).unwrap().as_deref(), (!during_backoff).then_some("a"));
        if during_backoff {
            let server = tokio::spawn(async move {
                let (mut upstream, _) = listener.accept().await.unwrap();
                assert!(upstream.read(&mut [0; 1024]).await.unwrap() > 0);
                upstream.write_all(b"HTTP/1.1 503 Unavailable\r\nContent-Length: 0\r\n\r\n").await.unwrap();
            });
            let response = submit().send().await.unwrap();
            assert_ne!(response.status(), StatusCode::BAD_REQUEST);
            server.await.unwrap();
        } else {
            assert_eq!(submit().send().await.unwrap().status(), StatusCode::BAD_REQUEST);
        }
        gateway.abort();
    }
}

#[tokio::test]
async fn two_tls_handshake_disconnects_are_one_unsent_failure_and_release_the_turn() {
    let (_dir, mut accounts) = fixture();
    add(&accounts, "a");
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy = format!("http://{}", listener.local_addr().unwrap());
    Arc::get_mut(&mut accounts).unwrap().http =
        crate::upstream_http::with_proxy(Arc::new(std::sync::Mutex::new(proxy)));
    let context = ctx(accounts.clone(), "https://fixture.invalid".into());
    let (base, gateway) = serve(router(context.clone())).await;
    let task = tokio::spawn(async move {
        for _ in 0..2 {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut connect = Vec::new();
            while !connect.ends_with(b"\r\n\r\n") {
                assert!(connect.len() < 4096);
                connect.push(socket.read_u8().await.unwrap());
            }
            assert!(connect.starts_with(b"CONNECT fixture.invalid:443 "));
            socket.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n").await.unwrap();
            // Read a TLS handshake record, then close without negotiating TLS.
            let mut record = [0; 5];
            socket.read_exact(&mut record).await.unwrap();
            assert_eq!(record[0], 22);
            let length = u16::from_be_bytes([record[3], record[4]]) as usize;
            socket.read_exact(&mut vec![0; length]).await.unwrap();
            socket.shutdown().await.unwrap();
        }
    });
    let response = accounts.local_http.post(format!("{base}/v1/responses"))
        .bearer_auth("test-key")
        .header("x-codex-turn-metadata", r#"{"thread_id":"tls-test","turn_id":"tls-turn"}"#)
        .json(&json!({"input":"fixture","stream":false}))
        .timeout(Duration::from_secs(12)).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    let logs = accounts.store.logs().unwrap();
    assert_eq!(logs.len(), 1);
    let diagnostic = logs[0].diagnostic.as_ref().unwrap();
    assert_eq!(diagnostic.failure_stage, Some(FailureStage::Connect));
    assert!(!diagnostic.recurring_transport_failure);
    assert!(logs[0].advice.contains("业务请求尚未发送"));
    assert!(logs[0].advice.contains("可重新提交本次请求"));
    let t = diagnostic.execution.as_ref().unwrap().transport.as_ref().unwrap();
    assert!(t.valid() && t.reconnect_started && !t.reconnect_recovered);
    assert_eq!(t.attempts.len(), 2);
    assert!(t.attempts.iter().all(|a| a.result == "connect_failure" && a.body_bytes_yielded == 0));
    assert!(accounts.store.binding(&binding_key("turn", "tls-turn")).unwrap().is_none());
    task.await.unwrap();
    gateway.abort();
}

#[tokio::test]
async fn production_proxy_retry_allows_a_slow_handshake_and_dispatches_once() {
    let (_dir, mut accounts) = fixture();
    add(&accounts, "a");
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy = format!("socks5h://{}", listener.local_addr().unwrap());
    Arc::get_mut(&mut accounts).unwrap().http =
        crate::upstream_http::with_proxy(Arc::new(std::sync::Mutex::new(proxy)));
    let context = ctx(accounts.clone(), "http://fixture.invalid".into());
    let (base, gateway) = serve(router(context.clone())).await;
    let pending = tokio::spawn(accounts.local_http.post(format!("{base}/v1/responses"))
        .bearer_auth("test-key").json(&json!({"input":"fixture","stream":false})).send());
    // Stall a real handshake to elicit a connector timeout. SOCKS dial
    // refusal can be reported as an unclassified, non-retryable error.
    let (mut stalled, _) = tokio::time::timeout(Duration::from_secs(8), listener.accept())
        .await.unwrap().unwrap();
    let mut first = [0; 3];
    stalled.read_exact(&mut first).await.unwrap();
    assert_eq!(first, [5, 1, 0]);
    assert_eq!(tokio::time::timeout(Duration::from_secs(25), stalled.read(&mut [0]))
        .await.unwrap().unwrap_or(0), 0);
    wait_for_retry(&context).await;
    let (mut stream, _) = tokio::time::timeout(Duration::from_secs(8), listener.accept())
        .await.unwrap().unwrap();
    let mut greeting = [0; 2];
    stream.read_exact(&mut greeting).await.unwrap();
    assert_eq!(greeting[0], 5);
    stream.read_exact(&mut vec![0; greeting[1] as usize]).await.unwrap();
    stream.write_all(&[5, 0]).await.unwrap();
    let mut connect = [0; 5];
    stream.read_exact(&mut connect).await.unwrap();
    assert_eq!(&connect[..4], &[5, 1, 0, 3]);
    stream.read_exact(&mut vec![0; connect[4] as usize + 2]).await.unwrap();
    tokio::time::sleep(Duration::from_millis(10_200)).await;
    stream.write_all(&[5, 0, 0, 1, 127, 0, 0, 1, 0, 80]).await.unwrap();
    let mut request = [0; 5];
    stream.read_exact(&mut request).await.unwrap();
    assert_eq!(&request, b"POST ");
    let event = "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",\"output\":[]}}\n\n";
    stream.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\r\n{event}",event.len()).as_bytes()).await.unwrap();
    let response = pending.await.unwrap().unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    response.bytes().await.unwrap();
    let logs = accounts.store.logs().unwrap();
    assert_eq!(logs.len(), 1);
    let diag = logs[0].diagnostic.as_ref().unwrap();
    assert!(!diag.recurring_transport_failure);
    let t = diag.execution.as_ref().unwrap().transport.as_ref().unwrap();
    assert!(t.valid() && t.reconnect_recovered);
    assert_eq!(t.attempts.len(), 2);
    assert_eq!(t.attempts[0].result, "connect_failure");
    assert!(t.attempts[0].elapsed_ms >= 19_000);
    assert_eq!(t.attempts[0].body_bytes_yielded, 0);
    assert_eq!(t.attempts[1].body_bytes_yielded, t.request_bytes.unwrap());
    assert!(t.attempts[1].body_first_yield_ms.unwrap() >= 10_000);
    gateway.abort();
}
