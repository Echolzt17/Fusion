use super::*;
use std::collections::{HashMap, HashSet};
use tokio::sync::watch;
use tokio::time::{timeout_at, Instant};

// Image tools may start as soon as output_item.done reaches the client.
// Never infer model completion from that event or from a released lock.
const MODEL_FINISH_WAIT: Duration = Duration::from_secs(15);
const BUSY: &str = "同一轮次已有请求正在派发，本次未发送上游";
const UNCONFIRMED: &str = "同轮上一步未确认完成，图片请求未发送上游。请先核对原任务";

#[derive(Default)]
pub(super) struct ActiveTurns {
    turns: HashMap<String, Pending>,
    chats: HashSet<String>,
}

#[derive(PartialEq, Eq)]
enum Kind {
    Model,
    NativeImage,
    Other,
}

struct Pending {
    kind: Kind,
    // Only allocate a signal if a native image actually races this step.
    signal: Option<watch::Sender<Option<String>>>,
}

pub(super) struct TurnDispatch {
    active: Arc<std::sync::Mutex<ActiveTurns>>,
    pub(super) key: String,
    chat: Option<String>,
    confirmed: Option<String>,
}

impl TurnDispatch {
    pub(super) fn confirm(&mut self, account: &str) {
        self.confirmed = Some(account.to_owned());
    }
}

impl Drop for TurnDispatch {
    fn drop(&mut self) {
        let mut active = self.active.lock().unwrap();
        if let Some(chat) = &self.chat {
            active.chats.remove(chat);
        }
        let signal = active.turns.remove(&self.key).and_then(|p| p.signal);
        drop(active);
        // Failure, cancellation and transport loss close the channel without
        // publishing an owner. Waiters must not use a provisional binding.
        if let (Some(signal), Some(owner)) = (signal, self.confirmed.take()) {
            let _ = signal.send(Some(owner));
        }
    }
}

fn conflict(a: &mut Audit, message: &str) -> Box<Response> {
    a.diagnostic.failure_stage = Some(FailureStage::RequestValidation);
    Box::new(a.error(StatusCode::CONFLICT, "continuity_unavailable", message))
}

pub(super) async fn guard_turn(
    a: &mut Audit,
    h: &HeaderMap,
    v: &Value,
) -> std::result::Result<Option<TurnDispatch>, Box<Response>> {
    if !authorized(&a.ctx, h) {
        return Err(Box::new(a.error(
            StatusCode::UNAUTHORIZED,
            "invalid_local_key",
            "本地接入密钥无效，请检查 Codex provider 配置",
        )));
    }
    let ids = continuity::identities(h, v).map_err(|e| conflict(a, &e))?;
    let kind = match a.operation.as_str() {
        "responses" => Kind::Model,
        "image_generate" | "image_edit"
            if h.get("x-codex-image-turn-id")
                .and_then(|value| value.to_str().ok())
                .is_some_and(|id| !id.is_empty()) =>
        {
            Kind::NativeImage
        }
        _ => Kind::Other,
    };
    let chat = ids.iter().find(|key| !key.starts_with("turn:")).cloned();
    if kind == Kind::NativeImage {
        a.conversation_key = chat.clone();
        if let Some(request) = &a.tracking {
            request.identify(None, chat.as_deref());
        }
    }
    let native_image = kind == Kind::NativeImage;
    let chat = chat.filter(|_| kind == Kind::Model);
    let Some(key) = ids.into_iter().find(|key| key.starts_with("turn:")) else {
        return Ok(None);
    };
    let active = a.ctx.dispatching_turns.clone();
    let deadline =
        Instant::now() + crate::scheduler::REQUEST_QUEUE_WAIT.saturating_sub(a.start.elapsed());
    let mut owner: Option<String> = None;
    loop {
        let (mut signal, until) = {
            let mut pending = active.lock().unwrap();
            if chat.as_ref().is_some_and(|id| pending.chats.contains(id)) {
                return Err(conflict(a, BUSY));
            }
            if let Some(step) = pending.turns.get_mut(&key) {
                if kind != Kind::NativeImage
                    || step.kind == Kind::Other
                    || (step.kind == Kind::Model && owner.is_some())
                {
                    return Err(conflict(a, BUSY));
                }
                let until = if step.kind == Kind::Model {
                    deadline.min(Instant::now() + MODEL_FINISH_WAIT)
                } else {
                    deadline
                };
                let tx = step.signal.get_or_insert_with(|| watch::channel(None).0);
                (tx.subscribe(), until)
            } else {
                pending
                    .turns
                    .insert(key.clone(), Pending { kind, signal: None });
                pending.chats.extend(chat.iter().cloned());
                drop(pending);
                let guard = TurnDispatch {
                    active,
                    key,
                    chat,
                    confirmed: None,
                };
                // A delayed tool can arrive after the stream has already
                // failed and the in-memory guard has gone away.
                if native_image
                    && replay_guard::step_pending(&a.ctx, &guard.key)
                        .map_err(|e| conflict(a, &e))?
                {
                    return Err(conflict(a, UNCONFIRMED));
                }
                if let Some(expected) = owner {
                    let current = a
                        .ctx
                        .accounts
                        .store
                        .binding(&guard.key)
                        .map_err(|e| conflict(a, &e))?;
                    if current.as_ref() != Some(&expected) {
                        return Err(conflict(a, "图片轮次的账号绑定已变更，本次未发送上游"));
                    }
                }
                return Ok(Some(guard));
            }
        };
        // No scheduler lease, credentials or network request while waiting.
        // Reacquire exclusivity before prepare() rechecks all image references.
        if a.phase_name != "catalog_queue" {
            a.phase("catalog_queue");
        }
        let result = tokio::select! {
            biased;
            _ = a.ctx.cancel.cancelled() => return Err(Box::new(a.error(
                StatusCode::SERVICE_UNAVAILABLE, "service_stopped", "服务已停止，图片请求未发送上游",
            ))),
            result = timeout_at(until, signal.changed()) => result,
        };
        match result {
            Err(_) => {
                return Err(conflict(
                    a,
                    "等待同轮上一步完成超时，图片请求未发送上游。请先核对原任务",
                ))
            }
            Ok(Err(_)) => return Err(conflict(a, UNCONFIRMED)),
            Ok(Ok(())) => {
                let next = signal
                    .borrow_and_update()
                    .clone()
                    .ok_or_else(|| conflict(a, UNCONFIRMED))?;
                if owner.as_ref().is_some_and(|id| id != &next) {
                    return Err(conflict(a, "同轮图片账号不一致，本次未发送上游"));
                }
                owner = Some(next);
            }
        }
    }
}
