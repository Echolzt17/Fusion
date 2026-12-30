//! A proof is scoped to the original local chat, account, opaque envelope and
//! visible payload. It is issued only for an item of a successfully completed
//! response. It neither decrypts anything nor makes a ciphertext portable.
use super::*;

fn nonempty(v: &Value) -> Option<&str> {
    v.as_str().filter(|s| !s.trim().is_empty())
}

fn payload(item: &Value) -> Option<Value> {
    let kind = item["type"].as_str()?;
    let allowed: &[&str] = match kind {
        "function_call" => &[
            "call_id",
            "name",
            "namespace",
            "arguments",
            "encrypted_function_args",
        ],
        "custom_tool_call" => &["call_id", "name", "namespace", "input"],
        "message" => &["role", "phase", "content"],
        _ => return None,
    };
    if item.as_object()?.keys().any(|k| {
        !matches!(
            k.as_str(),
            "type"
                | "id"
                | "status"
                | "encrypted_content"
                | "internal_chat_message_metadata_passthrough"
        ) && !allowed.contains(&k.as_str())
    }) || !item["encrypted_function_args"].is_null()
        || (!item["status"].is_null() && item["status"] != "completed")
        || collaboration::is_message_call(item)
    {
        return None;
    }
    if kind == "message" {
        if item["role"] != "assistant"
            || !matches!(
                item["phase"].as_str(),
                None | Some("commentary" | "final_answer")
            )
        {
            return None;
        }
        let mut texts = Vec::new();
        for part in item["content"].as_array()? {
            if part["type"] != "output_text"
                || part
                    .as_object()?
                    .keys()
                    .any(|key| !matches!(key.as_str(), "type" | "text" | "annotations"))
                || !(part["annotations"].is_null()
                    || part["annotations"].as_array().is_some_and(Vec::is_empty))
            {
                return None;
            }
            texts.push(nonempty(&part["text"])?);
        }
        return (!texts.is_empty()).then(|| json!([kind, "assistant", item["phase"], texts]));
    }
    let data = if kind == "function_call" {
        let args = nonempty(&item["arguments"])?;
        // An opaque argument, a placeholder or a partial argument stream is
        // not a complete local invocation.
        let parsed = serde_json::from_str::<Value>(args).ok()?;
        if !parsed.is_object() || portable::contains_private_field(&parsed) {
            return None;
        }
        args
    } else {
        nonempty(&item["input"])?
    };
    Some(json!([
        kind,
        nonempty(&item["call_id"])?,
        nonempty(&item["name"])?,
        item["namespace"],
        data
    ]))
}

fn proof_key(chat: &str, item: &Value) -> Option<String> {
    let envelope = nonempty(&item["encrypted_content"])?;
    let proof = json!([chat, binding_key("opaque", envelope), payload(item)?]);
    Some(binding_key("readable-item-v1", &proof.to_string()))
}

pub(super) fn record(ctx: &Context, chat: &str, account: &str, output: &[Value]) -> Result<()> {
    let keys = output
        .iter()
        .filter_map(|item| proof_key(chat, item))
        .collect::<Vec<_>>();
    ctx.accounts.store.bind_many(&keys, account)
}

pub(super) fn owner(ctx: &Context, chat: &str, item: &Value) -> Option<String> {
    let key = proof_key(chat, item)?;
    let store = &ctx.accounts.store;
    let owner = store.binding(&key).ok()??;
    let envelope = binding_key("opaque", item["encrypted_content"].as_str()?);
    (store.binding(&envelope).ok()?? == owner).then_some(owner)
}
