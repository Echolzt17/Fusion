//! Bounded in-memory history from completed Responses. No backup or log copy.
use super::*;
use std::collections::VecDeque;

const MAX_CACHE_BYTES: usize = 16 * 1024 * 1024;
const MAX_CHECKPOINT_BYTES: usize = 4 * 1024 * 1024;
const MAX_CHECKPOINTS: usize = 16;

#[derive(Default)]
pub(super) struct Checkpoints {
    entries: VecDeque<Entry>,
    bytes: usize,
}

struct Entry {
    chat: String,
    turn: String,
    account: String,
    response: String,
    options: Value,
    input: Vec<Value>,
    completed_calls: Vec<String>,
    bytes: usize,
}

fn measured(body: &Value) -> Option<usize> {
    struct Counter(usize);
    impl std::io::Write for Counter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0 = self.0.saturating_add(buf.len());
            if self.0 > MAX_CHECKPOINT_BYTES {
                return Err(std::io::Error::other("checkpoint limit"));
            }
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut count = Counter(0);
    serde_json::to_writer(&mut count, body).ok()?;
    Some(count.0)
}

fn options(body: &Value) -> Value {
    let Some(fields) = body.as_object() else {
        return Value::Null;
    };
    let mut options: serde_json::Map<String, Value> = fields
        .iter()
        .filter(|(key, _)| {
            !matches!(
                key.as_str(),
                "input" | "previous_response_id" | "client_metadata" | "store" | "stream"
            )
        })
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    options.entry("instructions").or_insert_with(|| json!(""));
    Value::Object(options)
}

fn call_fingerprint(item: &Value) -> Option<String> {
    let content = match item["type"].as_str()? {
        "function_call" => item["arguments"].as_str()?,
        "custom_tool_call" => item["input"].as_str()?,
        _ => return None,
    };
    Some(binding_key(
        "completed-tool-call",
        &json!([
            item["type"],
            item["call_id"].as_str()?,
            item["name"].as_str()?,
            item["namespace"],
            content
        ])
        .to_string(),
    ))
}

pub(super) fn identities(h: &HeaderMap, body: &Value) -> Option<(String, String)> {
    let ids = continuity::identities(h, body).ok()?;
    let chat = ids
        .iter()
        .find(|key| key.starts_with("thread:") || key.starts_with("session:"))?;
    let turn = ids.iter().find(|key| key.starts_with("turn:"))?;
    Some((chat.clone(), turn.clone()))
}

impl Checkpoints {
    pub(super) fn source(body: &Value) -> Option<Value> {
        if !body["previous_response_id"].is_null() {
            return None;
        }
        measured(body)?;
        Some(body.clone())
    }

    pub(super) fn record(
        &mut self,
        chat: String,
        turn: String,
        account: &str,
        mut body: Value,
        response: &Value,
    ) {
        self.entries.retain(|entry| {
            if entry.chat == chat {
                self.bytes -= entry.bytes;
                false
            } else {
                true
            }
        });
        let Some(id) = response["id"].as_str() else {
            return;
        };
        let Some(output) = response["output"].as_array() else {
            return;
        };
        let Some(input) = body["input"].as_array_mut() else {
            return;
        };
        let Some(output_size) = measured(response) else {
            return;
        };
        let completed_calls = output.iter().filter_map(call_fingerprint).collect();
        input.extend(output.iter().cloned());
        let Some(bytes) = measured(&body).map(|size| size + output_size) else {
            return;
        };
        if bytes > MAX_CHECKPOINT_BYTES {
            return;
        }
        let options = options(&body);
        let Some(input) = body["input"].take().as_array_mut().map(std::mem::take) else {
            return;
        };
        self.entries.push_back(Entry {
            chat,
            turn,
            account: account.into(),
            response: binding_key("response", id),
            options,
            input,
            completed_calls,
            bytes,
        });
        self.bytes += bytes;
        while self.bytes > MAX_CACHE_BYTES || self.entries.len() > MAX_CHECKPOINTS {
            if let Some(entry) = self.entries.pop_front() {
                self.bytes -= entry.bytes;
            }
        }
    }

    /// A newer checkpoint for this turn can disprove a delayed request. An
    /// inline document needs no cache when its earlier steps are self-contained.
    pub(super) fn accepts_inline(&self, chat: &str, turn: &str, owner: &str, body: &Value) -> bool {
        let known = self
            .entries
            .iter()
            .find(|entry| entry.chat == chat && entry.turn == turn && entry.account == owner);
        let Some(known) = known else { return true };
        if known.completed_calls.is_empty() {
            return false;
        }
        let calls: Vec<_> = body["input"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(call_fingerprint)
            .collect();
        calls.ends_with(&known.completed_calls)
    }

    /// Expand only an exact response from this chat and turn. Tools and
    /// instructions must be supplied unchanged by the incoming request.
    pub(super) fn expand(
        &self,
        chat: &str,
        turn: &str,
        owner: &str,
        body: &Value,
    ) -> Option<Value> {
        let reference = binding_key("response", body["previous_response_id"].as_str()?);
        let entry = self.entries.iter().find(|entry| {
            entry.chat == chat
                && entry.turn == turn
                && entry.account == owner
                && entry.response == reference
        })?;
        let delta = body["input"].as_array()?;
        if delta.is_empty()
            || !delta.iter().all(|item| {
                matches!(
                    item["type"].as_str(),
                    Some(
                        "function_call_output"
                            | "custom_tool_call_output"
                            | "configuration_update"
                            | "additional_tools"
                    )
                )
            })
        {
            return None;
        }
        if options(body) != entry.options {
            return None;
        }
        let mut full = body.clone();
        let mut input = entry.input.clone();
        input.extend_from_slice(delta);
        full["input"] = Value::Array(input);
        full.as_object_mut()?.remove("previous_response_id");
        measured(&full)?;
        Some(full)
    }
}
