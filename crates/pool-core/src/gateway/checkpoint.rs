//! Bounded in-memory history from completed Responses. No backup or log copy.
use super::*;
use crate::diagnostics::CheckpointStatus;
use std::collections::{HashMap, VecDeque};

const MAX_CACHE_BYTES: usize = 16 * 1024 * 1024;
const MAX_CHECKPOINT_BYTES: usize = 4 * 1024 * 1024;
const MAX_CHECKPOINTS: usize = 16;
const MAX_OUTPUT_ITEMS: usize = 1024;

/// Some native streams deliver all items separately, with an empty terminal
/// output. Never patch the response sent to the client. Only a completed,
/// contiguous sequence is eligible for the in-memory checkpoint.
#[derive(Default)]
pub(super) struct FinishedItems {
    items: Vec<Value>,
    announced: HashMap<usize, Vec<(&'static str, String)>>,
    bytes: usize,
    invalid: bool,
}

impl FinishedItems {
    // A stream can announce multiple calls before any of them finishes.
    // Only keep fixed-size fingerprints of the identifying fields present
    // at that time. Arguments and status can change until the item is done.
    pub(super) fn announce(&mut self, event: &Value) {
        if self.invalid {
            return;
        }
        let item = &event["item"];
        let Some(index) = event["output_index"]
            .as_u64()
            .filter(|&i| i < MAX_OUTPUT_ITEMS as u64)
        else {
            self.invalid = true;
            return;
        };
        let index = index as usize;
        if !item["type"].is_string()
            || index < self.items.len()
            || self.announced.contains_key(&index)
        {
            self.invalid = true;
            return;
        }
        let fields = ["type", "id", "call_id", "name", "namespace"]
            .into_iter()
            .filter_map(|key| item[key].as_str().map(|s| (key, binding_key(key, s))))
            .collect();
        self.announced.insert(index, fields);
    }

    pub(super) fn push(&mut self, event: &Value) {
        if self.invalid {
            return;
        }
        let item = &event["item"];
        if event["output_index"].as_u64() != Some(self.items.len() as u64)
            || !item.is_object()
            || self.items.len() >= MAX_OUTPUT_ITEMS
            || measured(item).is_none_or(|size| {
                self.bytes += size;
                self.bytes > MAX_CHECKPOINT_BYTES
            })
        {
            self.items.clear();
            self.invalid = true;
            return;
        }
        self.items.push(item.clone());
    }

    pub(super) fn reconcile<'a>(&'a self, response: &'a Value) -> Option<&'a [Value]> {
        if self.invalid || !response["output"].is_null() && !response["output"].is_array() {
            return None;
        }
        let completed: &[Value] = match response["output"].as_array() {
            Some(items) if !items.is_empty() => {
                if self.items.is_empty() {
                    if items.len() > MAX_OUTPUT_ITEMS || measured(&response["output"]).is_none() {
                        return None;
                    }
                } else if self.items != *items {
                    return None;
                }
                items
            }
            _ if !self.items.is_empty() => &self.items,
            Some(items) => items,
            None => return None,
        };
        for (index, fields) in &self.announced {
            let item = completed.get(*index)?;
            for (key, digest) in fields {
                if binding_key(key, item[*key].as_str()?) != *digest {
                    return None;
                }
            }
        }
        Some(completed)
    }
}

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
    last_message: Option<String>,
    unavailable: Option<CheckpointStatus>,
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
    if item["type"] == "tool_search_call" {
        return Some(binding_key(
            "completed-tool-search",
            &json!([
                item["call_id"].as_str()?,
                item["execution"],
                item["arguments"]
            ])
            .to_string(),
        ));
    }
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

fn assistant_texts(item: &Value) -> Option<String> {
    if item["role"] != "assistant" {
        return None;
    }
    let parts = item["content"].as_array()?;
    if parts.is_empty() {
        return None;
    }
    let texts = parts
        .iter()
        .map(|p| p["text"].as_str())
        .collect::<Option<Vec<_>>>()?;
    Some(binding_key(
        "assistant-message",
        &json!([item["phase"], texts]).to_string(),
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
        body: Option<Value>,
        response: Option<&Value>,
        output: Option<&[Value]>,
    ) {
        self.entries.retain(|entry| {
            if entry.chat == chat {
                self.bytes -= entry.bytes;
                false
            } else {
                true
            }
        });
        // A larger or unrecordable step must invalidate the previous reference.
        let Some(id) = response
            .and_then(|r| r["id"].as_str())
            .filter(|s| !s.is_empty())
        else {
            return;
        };
        // A full request can exceed the local cache cap. Still retain bounded
        // evidence of the latest calls so an older result cannot be accepted.
        let mut entry = Entry {
            chat,
            turn,
            account: account.into(),
            response: binding_key("response", id),
            options: Value::Null,
            input: vec![],
            completed_calls: vec![],
            last_message: None,
            unavailable: Some(CheckpointStatus::Mismatch),
            bytes: 0,
        };
        // FinishedItems::reconcile already bounded the combined output, even
        // for a terminal-only stream.
        if let Some(items) = output {
            entry.completed_calls = items.iter().filter_map(call_fingerprint).collect();
            entry.last_message = items.last().and_then(assistant_texts);
            entry.bytes =
                (entry.completed_calls.len() + usize::from(entry.last_message.is_some())) * 96;
            entry.unavailable = Some(CheckpointStatus::TooLarge);
            if let Some(mut body) = body.filter(|v| v["input"].is_array()) {
                body["input"]
                    .as_array_mut()
                    .unwrap()
                    .extend_from_slice(items);
                if let Some(size) =
                    measured(&body).filter(|size| *size + entry.bytes <= MAX_CHECKPOINT_BYTES)
                {
                    entry.options = options(&body);
                    entry.input = std::mem::take(body["input"].as_array_mut().unwrap());
                    entry.bytes += size;
                    entry.unavailable = None;
                }
            }
        }
        self.bytes += entry.bytes;
        self.entries.push_back(entry);
        while self.bytes > MAX_CACHE_BYTES || self.entries.len() > MAX_CHECKPOINTS {
            if let Some(entry) = self.entries.pop_front() {
                self.bytes -= entry.bytes;
            }
        }
    }

    /// A newer checkpoint for this turn can disprove a delayed request. An
    /// inline document needs no cache when its earlier steps are self-contained.
    pub(super) fn inline_status(
        &self,
        chat: &str,
        turn: &str,
        owner: &str,
        body: &Value,
    ) -> CheckpointStatus {
        let known = self
            .entries
            .iter()
            .find(|entry| entry.chat == chat && entry.turn == turn && entry.account == owner);
        let Some(known) = known else {
            return CheckpointStatus::Missing;
        };
        if known.completed_calls.is_empty() {
            // A child notification can follow the parent's last commentary.
            let last = body["input"]
                .as_array()
                .into_iter()
                .flatten()
                .rev()
                .find(|item| {
                    !matches!(
                        item["type"].as_str(),
                        Some("agent_message" | "additional_tools" | "configuration_update")
                    )
                });
            return if portable::agent_tail(body)
                && known.last_message.is_some()
                && known.last_message == last.and_then(assistant_texts)
            {
                CheckpointStatus::Matched
            } else {
                CheckpointStatus::Mismatch
            };
        }
        let calls: Vec<_> = body["input"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(call_fingerprint)
            .collect();
        if calls.ends_with(&known.completed_calls) {
            CheckpointStatus::Matched
        } else {
            CheckpointStatus::Mismatch
        }
    }

    /// Expand only an exact response from this chat and turn. Tools and
    /// instructions must be supplied unchanged by the incoming request.
    pub(super) fn expand(
        &self,
        chat: &str,
        turn: &str,
        owner: &str,
        body: &Value,
    ) -> std::result::Result<Value, CheckpointStatus> {
        let reference = binding_key(
            "response",
            body["previous_response_id"]
                .as_str()
                .ok_or(CheckpointStatus::Mismatch)?,
        );
        let entry = self
            .entries
            .iter()
            .find(|entry| entry.chat == chat)
            .ok_or(CheckpointStatus::Missing)?;
        if entry.turn != turn || entry.account != owner || entry.response != reference {
            return Err(CheckpointStatus::Mismatch);
        }
        if let Some(reason) = entry.unavailable {
            return Err(reason);
        }
        let delta = body["input"]
            .as_array()
            .ok_or(CheckpointStatus::UnsupportedDelta)?;
        if delta.is_empty()
            || !delta.iter().all(|item| {
                matches!(
                    item["type"].as_str(),
                    Some(
                        "function_call_output"
                            | "custom_tool_call_output"
                            | "tool_search_output"
                            | "configuration_update"
                            | "additional_tools"
                    )
                )
            })
        {
            return Err(CheckpointStatus::UnsupportedDelta);
        }
        measured(body).ok_or(CheckpointStatus::TooLarge)?;
        if options(body) != entry.options {
            return Err(CheckpointStatus::OptionsChanged);
        }
        let mut full = body.clone();
        let mut input = entry.input.clone();
        input.extend_from_slice(delta);
        full["input"] = Value::Array(input);
        full.as_object_mut()
            .ok_or(CheckpointStatus::UnsupportedDelta)?
            .remove("previous_response_id");
        measured(&full).ok_or(CheckpointStatus::TooLarge)?;
        Ok(full)
    }
}
