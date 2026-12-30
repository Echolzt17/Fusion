//! Recognize a terminal refusal before emitting any upstream headers or SSE.
use super::*;
use futures_util::stream::BoxStream;

#[cfg(test)]
mod tests;

pub(super) type Upstream = BoxStream<'static, std::result::Result<Bytes, reqwest::Error>>;
const MAX_EVENTS: usize = 16;
const MAX_BYTES: usize = 512 * 1024;

pub(super) async fn inspect(
    stream: Upstream,
    cancel: &CancellationToken,
) -> (Option<i64>, Upstream) {
    let deadline = tokio::time::Instant::now() + Duration::from_millis(250);
    // The caller can still consume buffered data after we observed EOF.
    let mut stream = stream.fuse();
    let mut prefix = Vec::new();
    let mut frame = Vec::new();
    let mut count = 0;
    let mut total = 0usize;
    let mut refusal = None;
    let mut done = false;
    'chunks: loop {
        // A ready stream can keep winning timeout_at even past the deadline.
        if tokio::time::Instant::now() >= deadline {
            break;
        }
        let next = tokio::select! {
            biased;
            _ = cancel.cancelled() => break,
            value = tokio::time::timeout_at(deadline, stream.next()) => value,
        };
        let chunk = match next {
            Ok(Some(chunk)) => chunk,
            // Only a clean end rules out contradictory events in later chunks,
            // even when a [DONE] marker was already seen.
            Ok(None) if refusal.is_some() && frame.is_empty() && !cancel.is_cancelled()
                && tokio::time::Instant::now() < deadline => return (refusal, stream.boxed()),
            _ => break,
        };
        prefix.push(chunk);
        let Ok(chunk) = prefix.last().unwrap() else {
            break;
        };
        total = total.saturating_add(chunk.len());
        if total > MAX_BYTES {
            break;
        }
        for &byte in chunk.iter() {
            if count == MAX_EVENTS {
                break 'chunks;
            }
            frame.push(byte);
            if !frame.ends_with(b"\n\n") && !frame.ends_with(b"\n\r\n") {
                continue;
            }
            count += 1;
            match parse_frame(&frame) {
                Some(Frame::Comment) => {}
                Some(Frame::Control) if refusal.is_none() => {}
                Some(Frame::Refused(delay)) if refusal.is_none() => refusal = Some(delay),
                Some(Frame::Done) if refusal.is_some() && !done => done = true,
                _ => break 'chunks,
            }
            frame.clear();
        }
    }
    (
        None,
        futures_util::stream::iter(prefix).chain(stream).boxed(),
    )
}

enum Frame {
    Comment,
    Control,
    Refused(i64),
    Done,
}

fn parse_frame(frame: &[u8]) -> Option<Frame> {
    let text = std::str::from_utf8(frame).ok()?;
    let mut name = None;
    let mut data = String::new();
    for line in text.lines() {
        if line.contains('\r') {
            return None;
        }
        if line.is_empty() || line.starts_with(':') {
            continue;
        }
        let (field, value) = line.split_once(':')?;
        let value = value.strip_prefix(' ').unwrap_or(value);
        match field {
            "data" => {
                data.push_str(value);
                data.push('\n');
            }
            "event" if name.is_none() => name = Some(value),
            "id" | "retry" => {}
            _ => return None,
        }
    }
    if name.is_none() {
        if data.is_empty() {
            return Some(Frame::Comment);
        }
        if data.trim() == "[DONE]" {
            return Some(Frame::Done);
        }
    }
    let event = serde_json::from_str::<Value>(&data).ok()?;
    if name.is_some() && name != event["type"].as_str() {
        return None;
    }
    if control_only(&event) {
        Some(Frame::Control)
    } else {
        quota_rejection(&event).map(Frame::Refused)
    }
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
                && event["response"]["error"].is_null()
                && (event["response"]["status"].is_null()
                    || matches!(event["response"]["status"].as_str(), Some("created" | "queued" | "in_progress")))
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
        || (!event["response"]["status"].is_null() && event["response"]["status"] != "failed")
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
    let error = match (event.get("error"), event["response"].get("error")) {
        (None, None) => event,
        (Some(error), None) | (None, Some(error)) => {
            if !error.as_object()?.keys().all(|key| matches!(key.as_str(),
                "type" | "code" | "message" | "param" | "resets_at" | "resets_in_seconds"
                    | "retry_after_seconds" | "plan_type"
            )) {
                return None;
            }
            error
        }
        (Some(_), Some(_)) => return None,
    };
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
