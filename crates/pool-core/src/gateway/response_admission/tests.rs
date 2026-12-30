use super::*;
use futures_util::stream;

const REFUSAL: &str = "data: {\"type\":\"error\",\"code\":\"usage_limit_reached\"}\n\n";
const DONE: &str = "data: [DONE]\n\n";
const PING: &str = ": keep-alive\n\n";

fn chunks(parts: &[&[u8]]) -> Upstream {
    let parts: Vec<_> = parts.iter().map(|part| Ok(Bytes::copy_from_slice(part))).collect();
    stream::iter(parts).boxed()
}

async fn check(parts: &[&[u8]], expected: Option<i64>) {
    let (delay, returned) = inspect(chunks(parts), &CancellationToken::new()).await;
    assert_eq!(delay, expected);
    if expected.is_none() {
        let received = returned.map(|item| item.unwrap()).collect::<Vec<_>>().await;
        assert_eq!(received.concat(), parts.concat());
    }
}

#[tokio::test]
async fn refusal_is_invariant_under_chunking_heartbeats_and_done() {
    let named = concat!(
        ": 心跳\n\n",
        "data: {\"type\":\"response.created\",\"response\":{\"output\":[]}}\n\n",
        "event: response.failed\n",
        "data: {\"type\":\"response.failed\",\n",
        "data: \"response\":{\"status\":\"failed\",\"error\":{\"type\":\"usage_limit_reached\"}}}\n\n",
    );
    for prefix in [REFUSAL, named] {
        for suffix in ["", PING, DONE, &format!("{PING}{DONE}{PING}")] {
            let body = format!("{prefix}{suffix}");
            for bytes in [body.clone(), body.replace('\n', "\r\n")] {
                let bytes = bytes.as_bytes();
                check(&[bytes], Some(60)).await;
                for cut in 1..bytes.len() {
                    check(&[&bytes[..cut], &bytes[cut..]], Some(60)).await;
                }
                check(&bytes.chunks(1).collect::<Vec<_>>(), Some(60)).await;
            }
        }
    }
}

#[tokio::test]
async fn conflicting_or_unknown_events_before_or_after_refusal_preserve_the_stream() {
    for conflict in [
        "data: {\"type\":\"response.output_text.delta\",\"delta\":\"x\"}\n\n",
        "data: {\"type\":\"response.output_item.added\",\"item\":{\"type\":\"function_call\"}}\n\n",
        "data: {\"type\":\"response.completed\"}\n\n",
        "data: {\"type\":\"response.created\",\"response\":{\"usage\":{}}}\n\n",
        "data: {\"type\":\"unknown\"}\n\n",
        "data: invalid\n\n",
        "data: {",
    ] {
        for wire in [format!("{conflict}{REFUSAL}"), format!("{REFUSAL}{conflict}"), format!("{REFUSAL}{DONE}{conflict}")] {
            let bytes = wire.as_bytes();
            check(&[bytes], None).await;
            check(&bytes.chunks(1).collect::<Vec<_>>(), None).await;
        }
    }
    for wire in [
        "data: {\"type\":\"error\",\"code\":\"rate_limit_exceeded\"}\n\n",
        "data: {\"type\":\"response.failed\",\"response\":{\"error\":{\"code\":\"usage_limit_reached\"},\"output\":[{}]}}\n\n",
        "event: response.output_item.done\ndata: {\"type\":\"error\",\"code\":\"usage_limit_reached\"}\n\n",
        "data: {\"type\":\"response.failed\",\"response\":{\"status\":\"completed\",\"error\":{\"code\":\"usage_limit_reached\"}}}\n\n",
    ] {
        check(&[wire.as_bytes()], None).await;
    }
}

#[tokio::test]
async fn inspection_limits_are_inclusive_and_excess_is_forwarded_intact() {
    for excess in [0, 1] {
        let expected = (excess == 0).then_some(60);
        let events = format!("{}{REFUSAL}", PING.repeat(MAX_EVENTS - 1 + excess));
        check(&[events.as_bytes()], expected).await;
        let padding = " ".repeat(MAX_BYTES - REFUSAL.len() - 3 + excess);
        let body = format!(":{padding}\n\n{REFUSAL}");
        check(&[body.as_bytes()], expected).await;
    }
}

#[tokio::test(start_paused = true)]
async fn incomplete_trailer_timeout_and_cancellation_never_release_a_request() {
    let start = tokio::time::Instant::now();
    let source = chunks(&[REFUSAL.as_bytes()]).chain(stream::pending()).boxed();
    let (delay, mut returned) = inspect(source, &CancellationToken::new()).await;
    assert_eq!(delay, None);
    assert_eq!(start.elapsed(), Duration::from_millis(250));
    assert_eq!(returned.next().await.unwrap().unwrap(), REFUSAL);

    let token = CancellationToken::new();
    token.cancel();
    let (delay, mut returned) = inspect(chunks(&[REFUSAL.as_bytes()]), &token).await;
    assert_eq!(delay, None);
    assert_eq!(returned.next().await.unwrap().unwrap(), REFUSAL);
}
