use super::*;
use tokio::time::{advance, Instant as Clock};

#[tokio::test(start_paused = true)]
async fn only_recent_progress_extends_the_original_deadline_and_never_past_300s() {
    let seconds = Duration::from_secs;
    for (progress, expected) in [
        (&[][..], 180),
        (&[5][..], 180),
        (&[120][..], 180),
        (&[170][..], 230),
        (&[170, 220, 265][..], 300),
    ] {
        let start = Clock::now();
        let last = ProgressClock::default();
        let timeout = send_deadline(start, seconds(180), Some(&last));
        tokio::pin!(timeout);
        for &elapsed in progress {
            tokio::select! {
                _ = &mut timeout => panic!("a progressing upload timed out early"),
                _ = tokio::time::sleep_until(start + seconds(elapsed)) => {
                    *last.lock().unwrap() = Some(Clock::now());
                }
            }
        }
        timeout.await;
        assert_eq!(start.elapsed().as_secs(), expected);
    }
    let start = Clock::now();
    send_deadline(start, seconds(600), None).await;
    assert_eq!(start.elapsed().as_secs(), 600);
}

#[tokio::test(start_paused = true)]
async fn frames_keep_exact_length_order_and_attempt_local_progress_after_retry() {
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let bytes = Bytes::from(
        (0..LARGE_REQUEST + 7)
            .map(|i| (i % 251) as u8)
            .collect::<Vec<_>>(),
    );
    let build = |body: reqwest::Body| client.post("http://127.0.0.1/").body(body).build().unwrap();
    let mut request = build(bytes.clone().into());
    assert!(large_response_upload("responses", &request));
    assert!(large_response_upload(
        "responses",
        &build(bytes.slice(..LARGE_REQUEST).into())
    ));
    assert!(!large_response_upload(
        "responses",
        &build(bytes.slice(..LARGE_REQUEST - 1).into())
    ));
    assert!(!large_response_upload("image_edit", &request));
    assert!(!large_response_upload("compact", &request));
    let streaming = build(reqwest::Body::wrap(reqwest::Body::from(bytes.clone())));
    assert!(!large_response_upload("responses", &streaming));

    let registry = Arc::new(runtime::Registry::default());
    let (handle, _registration) = registry.register("responses", "test".into(), Instant::now(), 0);
    let progress = Arc::new(SendProgress {
        telemetry: Default::default(),
        tracking: Some(handle),
        clock: Some(ProgressClock::default()),
    });
    {
        let mut t = progress.telemetry.lock().unwrap();
        t.attempts.push(SendAttempt {
            result: "connect_failure".into(),
            ..Default::default()
        });
        t.attempts.push(SendAttempt {
            result: "sending".into(),
            ..Default::default()
        });
    }
    let start = Clock::now();
    advance(Duration::from_secs(24)).await;
    let mut body = MeteredBody {
        inner: request.body_mut().take().unwrap(),
        remainder: Bytes::new(),
        progress: progress.clone(),
        index: 1,
        started: Instant::now(),
    };
    let mut offset = 0;
    while !body.is_end_stream() {
        assert_eq!(
            body.size_hint().exact(),
            Some((bytes.len() - offset) as u64)
        );
        let frame = std::future::poll_fn(|cx| Pin::new(&mut body).poll_frame(cx))
            .await
            .unwrap()
            .unwrap()
            .into_data()
            .unwrap();
        assert_eq!(frame.len(), FRAME_BYTES.min(bytes.len() - offset));
        assert_eq!(frame.as_ref(), &bytes[offset..offset + frame.len()]);
        assert_eq!(frame.as_ptr(), bytes[offset..].as_ptr());
        offset += frame.len();
        if offset == FRAME_BYTES {
            assert_eq!(registry.snapshot()[0].phase, "sending");
            advance(Duration::from_secs(146)).await;
        }
    }
    assert_eq!(offset, bytes.len());
    assert_eq!(body.size_hint().exact(), Some(0));
    assert_eq!(registry.snapshot()[0].phase, "headers");
    assert_eq!(
        progress.telemetry.lock().unwrap().attempts[1].body_bytes_yielded,
        offset as u64
    );
    send_deadline(start, Duration::from_secs(180), progress.clock.as_ref()).await;
    assert_eq!(start.elapsed().as_secs(), 230);
}
