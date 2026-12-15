//! Recognize a terminal refusal before emitting any upstream headers or SSE.
use super::*;
use futures_util::stream::BoxStream;

pub(super) type Upstream = BoxStream<'static, std::result::Result<Bytes, reqwest::Error>>;
const MAX_EVENTS: usize = 16;
const MAX_BYTES: usize = 512 * 1024;

pub(super) async fn inspect(
    mut stream: Upstream,
    cancel: &CancellationToken,
) -> (Option<i64>, Upstream) {
    let deadline = tokio::time::Instant::now() + Duration::from_millis(250);
    let mut prefix = Vec::new();
    let mut frame = Vec::new();
    let mut count = 0;
    let mut total = 0usize;
    'chunks: loop {
        let next = tokio::select! {
            _ = cancel.cancelled() => break,
            value = tokio::time::timeout_at(deadline, stream.next()) => value,
        };
        let Ok(Some(chunk)) = next else { break };
        prefix.push(chunk);
        let Ok(chunk) = prefix.last().unwrap() else {
            break;
        };
        total = total.saturating_add(chunk.len());
        if total > MAX_BYTES {
            break;
        }
        for (index, &byte) in chunk.iter().enumerate() {
            frame.push(byte);
            if !frame.ends_with(b"\n\n") && !frame.ends_with(b"\r\n\r\n") {
                continue;
            }
            count += 1;
            let Ok(text) = std::str::from_utf8(&frame) else {
                break 'chunks;
            };
            let data = text
                .lines()
                .filter_map(|line| line.strip_prefix("data:"))
                .collect::<Vec<_>>()
                .join("\n");
            if data.is_empty()
                && text
                    .lines()
                    .all(|line| line.is_empty() || line.starts_with(':'))
            {
                frame.clear();
                if count >= MAX_EVENTS {
                    break 'chunks;
                }
                continue;
            }
            let Ok(event) = serde_json::from_str::<Value>(&data) else {
                break 'chunks;
            };
            if index + 1 == chunk.len() {
                if let Some(delay) = quota_rejection(&event) {
                    return (Some(delay), stream);
                }
            }
            if !control_only(&event) || count >= MAX_EVENTS {
                break 'chunks;
            }
            frame.clear();
        }
    }
    (
        None,
        futures_util::stream::iter(prefix).chain(stream).boxed(),
    )
}

fn empty_execution(response: &Value) -> bool {
    response.is_null()
        || response.as_object().is_some_and(|fields| {
            fields.keys().all(|key| {
                matches!(
                    key.as_str(),
                    "id" | "object"
                        | "created_at"
                        | "status"
                        | "model"
                        | "output"
                        | "error"
                        | "usage"
                )
            }) && (response["output"].is_null()
                || response["output"].as_array().is_some_and(Vec::is_empty))
                && response["usage"].is_null()
        })
}

fn control_only(event: &Value) -> bool {
    match event["type"].as_str() {
        Some("response.created" | "response.queued" | "response.in_progress") => {
            event.as_object().is_some_and(|fields| {
                fields
                    .keys()
                    .all(|key| matches!(key.as_str(), "type" | "sequence_number" | "response"))
            }) && empty_execution(&event["response"])
        }
        Some("codex.rate_limits") => {
            business_quota::Snapshot::from_event(event).is_some()
                && event.as_object().is_some_and(|fields| {
                    fields.keys().all(|key| {
                        matches!(
                            key.as_str(),
                            "type"
                                | "rate_limits"
                                | "metered_limit_name"
                                | "limit_name"
                                | "sequence_number"
                        )
                    })
                })
        }
        _ => false,
    }
}

fn quota_rejection(event: &Value) -> Option<i64> {
    if !matches!(
        event["type"].as_str(),
        Some("error" | "response.failed" | "response.error")
    ) || !empty_execution(&event["response"])
        || !event.as_object()?.keys().all(|key| {
            matches!(
                key.as_str(),
                "type"
                    | "sequence_number"
                    | "error"
                    | "response"
                    | "code"
                    | "message"
                    | "param"
                    | "resets_at"
            )
        })
    {
        return None;
    }
    let error = event
        .get("error")
        .or_else(|| event["response"].get("error"))
        .unwrap_or(event);
    if !confirmed_quota(error) {
        return None;
    }
    Some(reset_delay(error).unwrap_or(60).clamp(1, 7 * 86400))
}

pub(super) fn confirmed_quota(error: &Value) -> bool {
    ["type", "code"].iter().any(|key| {
        matches!(
            error[*key].as_str(),
            Some(
                "usage_limit_reached"
                    | "insufficient_quota"
                    | "quota_exceeded"
                    | "subscription_sharing_usage_limit_exceeded"
            )
        )
    })
}

pub(super) fn reset_delay(error: &Value) -> Option<i64> {
    error["resets_at"]
        .as_i64()?
        .checked_sub(crate::now())
        .filter(|delay| *delay > 0)
}
