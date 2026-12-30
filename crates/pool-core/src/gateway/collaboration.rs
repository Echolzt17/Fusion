use super::{Bytes, Duration, Value, IMAGE_TIMEOUT};
use tokio::time::Instant;

pub(super) fn is_message_call(item: &Value) -> bool {
    item["type"] == "function_call" && item["namespace"] == "collaboration"
        && matches!(item["name"].as_str(), Some("spawn_agent" | "send_message" | "followup_task"))
}

pub(super) fn awaiting_agent(input: &Value) -> bool {
    input.as_array().into_iter().flatten().rev()
        .take_while(|item| item["role"] != "user")
        .any(is_message_call)
}

// A native parent may close its SSE connection at an output_item.done to
// consume a child notification. Keep that boundary briefly so that a nearby
// response.completed is observed and committed before the parent advances.
// Early deltas stream normally. Preserve every byte and bound time and memory.
const MAX_TAIL_BYTES: usize = 4 * 1024 * 1024;
const MAX_TAIL_WAIT: Duration = Duration::from_secs(15);
// Tool consumers can advance immediately on output_item.done. Wait only at
// that boundary for a nearby terminal. Do not delay text or argument deltas.
const TOOL_TAIL_WAIT: Duration = Duration::from_millis(450);

pub(super) struct CompletionTail {
    enabled: bool,
    bytes: Vec<u8>,
    deadline: Option<Instant>,
    wait: Duration,
}

impl CompletionTail {
    pub(super) fn new(enabled: bool) -> Self {
        Self { enabled, bytes: Vec::new(), deadline: None, wait: MAX_TAIL_WAIT }
    }

    pub(super) fn tool_step(enabled: bool) -> Self {
        Self { wait: TOOL_TAIL_WAIT, ..Self::new(enabled) }
    }

    pub(super) fn hold(&mut self, chunk: &Bytes, item_done: bool) -> bool {
        if !self.enabled || !item_done {
            return false;
        }
        if chunk.is_empty() { return self.deadline.is_some(); }
        if chunk.len() > MAX_TAIL_BYTES - self.bytes.len()
            || self.deadline.is_some_and(|end| Instant::now() >= end)
        {
            self.enabled = false;
            return false;
        }
        self.deadline.get_or_insert_with(|| Instant::now() + self.wait);
        self.bytes.extend_from_slice(chunk);
        true
    }

    pub(super) fn read_timeout(&self) -> Duration {
        self.deadline.map_or(IMAGE_TIMEOUT, |end| end.saturating_duration_since(Instant::now()))
    }

    pub(super) fn flush(&mut self) -> Option<Bytes> {
        self.deadline.take()?;
        self.enabled = false;
        Some(Bytes::from(std::mem::take(&mut self.bytes)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tail_limits_flush_original_bytes_and_restore_streaming() {
        let mut tail = CompletionTail::new(true);
        assert!(!tail.hold(&Bytes::from_static(b"delta"), false));
        assert!(tail.hold(&Bytes::from_static(b"done"), true));
        assert!(!tail.hold(&Bytes::from(vec![0; MAX_TAIL_BYTES]), true));
        assert_eq!(tail.flush().unwrap(), &b"done"[..]);
        assert!(!tail.hold(&Bytes::from_static(b"later"), true));
        let mut tail = CompletionTail::new(true);
        assert!(tail.hold(&Bytes::from_static(b"done"), true));
        tail.deadline = Some(Instant::now());
        assert_eq!(tail.read_timeout(), Duration::ZERO);
        assert_eq!(tail.flush().unwrap(), &b"done"[..]);
        assert_eq!(tail.read_timeout(), IMAGE_TIMEOUT);
    }
}
