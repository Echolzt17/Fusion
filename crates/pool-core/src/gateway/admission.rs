use super::*;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

// Charge reserved upload capacity. Serialize collection so partially buffered
// unknown-length uploads cannot deadlock one another under memory pressure.
// Upstream requests and responses remain concurrent.
pub(super) struct Admission {
    pub slots: Arc<Semaphore>,
    waiting: Arc<Semaphore>,
    bytes: Arc<Semaphore>,
    uploads: Mutex<()>,
    budget: usize,
    idle: Duration,
    total: Duration,
}
impl Default for Admission {
    fn default() -> Self {
        Self::new(
            8,
            STANDARD_BODY_LIMIT,
            Duration::from_secs(15),
            Duration::from_secs(60),
        )
    }
}
impl Admission {
    fn new(slots: usize, budget: usize, idle: Duration, total: Duration) -> Self {
        Self {
            slots: Arc::new(Semaphore::new(slots)),
            waiting: Arc::new(Semaphore::new(32)),
            bytes: Arc::new(Semaphore::new(budget)),
            uploads: Mutex::new(()),
            budget,
            idle,
            total,
        }
    }

    async fn reserve_buffer(
        &self,
        out: &mut Vec<u8>,
        bytes: &mut OwnedSemaphorePermit,
        received: usize,
        limit: usize,
    ) -> std::result::Result<(), Rejection> {
        // Known lengths already hold their full charge. With chunked input,
        // never wait for speculative growth while another request owns bytes.
        let held = bytes.num_permits();
        let capacity = if received <= out.capacity() {
            received
        } else if held == self.budget || received > self.budget {
            limit
        } else {
            let available = held + self.bytes.available_permits();
            out.capacity()
                .saturating_mul(2)
                .min(available)
                .min(limit)
                .max(received)
                .max(held)
        };
        let additional = capacity.min(self.budget).saturating_sub(held);
        if additional > 0 {
            bytes.merge(
                self.bytes
                    .clone()
                    .acquire_many_owned(additional as u32)
                    .await
                    .map_err(|_| {
                        Rejection(
                            StatusCode::SERVICE_UNAVAILABLE,
                            "service_stopped",
                            "服务已停止，未发送至上游",
                        )
                    })?,
            );
        }
        if capacity > out.capacity() {
            out.try_reserve_exact(capacity - out.len()).map_err(|_| {
                Rejection(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "ingress_busy",
                    "本机内存不足，未发送至上游。请缩小附件或释放内存后重试。",
                )
            })?;
        }
        Ok(())
    }
}
struct Rejection(StatusCode, &'static str, &'static str);
impl Rejection {
    fn response(self, audit: &mut Audit) -> Response {
        audit.error(self.0, self.1, self.2)
    }
}
fn too_large(audit: &mut Audit, limit: usize, observed: usize, declared: bool) -> Response {
    audit.transport.lock().unwrap().request_bytes = Some(observed as u64);
    let source = if declared {
        "声明大小为"
    } else {
        "已读取至少"
    };
    let limit = if limit % MIB == 0 {
        format!("{} MiB", limit / MIB)
    } else {
        format!("{limit} 字节")
    };
    audit.error(StatusCode::PAYLOAD_TOO_LARGE, "request_too_large", &format!(
        "请求超过 Fusion 本地上限（{limit}），{source} {observed} 字节，未发送至上游。请缩小或拆分附件。若历史已超限，可另开聊天只带必要资料。"
    ))
}
pub(super) async fn admit(ctx: &Context, req: axum::extract::Request, next: Next) -> Response {
    // This layer runs only after local authentication. One audit owns every accepted request,
    // including failures before an extractor/handler can take over.
    let operation = match req.uri().path() {
        "/v1/responses" => "responses", "/v1/responses/compact" => "compact",
        "/v1/images/generations" => "image_generate", "/v1/images/edits" => "image_edit",
        "/v1/models" => "models", _ => "request",
    };
    let mut audit = Audit::new(ctx.clone(), operation);
    if ctx.draining.is_cancelled() || ctx.cancel.is_cancelled() {
        return audit.error(StatusCode::SERVICE_UNAVAILABLE, "service_stopped", "服务正在停止接收请求，未发送至上游");
    }
    audit.diagnostic.failure_stage=Some(FailureStage::IngressQueue);
    audit.phase("ingress_queue");
    let admission = &ctx.admission;
    let Ok(waiting) = admission.waiting.clone().try_acquire_owned() else {
        return audit.error(StatusCode::SERVICE_UNAVAILABLE, "ingress_busy", "本机等待队列已满，未发送至上游");
    };
    let cap = match operation {
        "responses" | "compact" => CONTEXT_BODY_LIMIT.min(admission.budget * 2),
        "image_generate" => IMAGE_GENERATION_BODY_LIMIT.min(admission.budget),
        _ => STANDARD_BODY_LIMIT.min(admission.budget),
    };
    let declared = req.headers().get("content-length").and_then(|v|v.to_str().ok()).and_then(|s|s.parse::<usize>().ok());
    let size = if req.method()==http::Method::GET { 0 } else { declared.unwrap_or(cap) };
    if size > cap {
        audit.diagnostic.failure_stage=Some(FailureStage::RequestValidation);
        return too_large(&mut audit, cap, size, true);
    }
    let (mut request, registration) = ctx.requests.register(operation, audit.id.clone(), audit.start, audit.started_at);
    request.phase("ingress_queue");
    let slot = tokio::select! {
        _ = ctx.cancel.cancelled() => Err(Rejection(StatusCode::SERVICE_UNAVAILABLE,"service_stopped","服务已停止，未发送至上游")),
        _ = request.cancel.cancelled() => Err(Rejection(StatusCode::from_u16(499).unwrap(),"cancelled","本机请求已取消，未发送至上游")),
        result = tokio::time::timeout(crate::scheduler::REQUEST_QUEUE_WAIT, admission.slots.clone().acquire_owned()) =>
            result.ok().and_then(|r|r.ok()).ok_or(Rejection(StatusCode::SERVICE_UNAVAILABLE,"ingress_timeout","入口排队超时，未发送至上游")),
    };
    drop(waiting);
    let slot = match slot { Ok(slot)=>slot, Err(error)=>return error.response(&mut audit) };
    audit.phase("uploading");
    request.ingress_queue_ms=audit.diagnostic.execution.as_ref().and_then(|x|x.ingress_queue_ms);
    audit.diagnostic.failure_stage=Some(FailureStage::Upload);
    request.phase("uploading");
    let (mut parts, body) = req.into_parts();
    let read = async {
        let _upload = admission.uploads.lock().await;
        // A large upload occupies the entire shared byte budget until the
        // request body is no longer needed. Smaller uploads still share it.
        let initial = if declared.is_some() { size.min(admission.budget) } else { 0 };
        let mut bytes = admission.bytes.clone().acquire_many_owned(initial as u32).await
            .map_err(|_| Rejection(StatusCode::SERVICE_UNAVAILABLE,"service_stopped","服务已停止，未发送至上游"))?;
        let mut chunks = body.into_data_stream();
        let mut out = Vec::new();
        let mut uploading = Duration::ZERO;
        loop {
            let started = Instant::now();
            let remaining=admission.total.saturating_sub(uploading);
            let next = tokio::time::timeout(admission.idle.min(remaining), chunks.next()).await.map_err(|_| {
                if remaining<=admission.idle { Rejection(StatusCode::REQUEST_TIMEOUT,"upload_timeout","正文实际上传超时，未发送至上游") }
                else { Rejection(StatusCode::REQUEST_TIMEOUT,"upload_idle_timeout","等待正文数据超时，未发送至上游") }
            })?;
            uploading += started.elapsed();
            match next {
                None => return Ok((out, bytes)),
                Some(Err(_)) => return Err(Rejection(StatusCode::BAD_REQUEST,"body_read_error","正文传输读取失败，未发送至上游")),
                Some(Ok(b)) => {
                    let received = out.len().saturating_add(b.len());
                    if received > size {
                        audit.transport.lock().unwrap().request_bytes = Some(received as u64);
                        return Err(Rejection(StatusCode::PAYLOAD_TOO_LARGE,"request_too_large","正文超过大小限制，未发送至上游"));
                    }
                    admission.reserve_buffer(&mut out, &mut bytes, received, size).await?;
                    out.extend_from_slice(&b);
                }
            }
        }
    };
    let data = tokio::select! {
        _ = ctx.cancel.cancelled() => Err(Rejection(StatusCode::SERVICE_UNAVAILABLE,"service_stopped","服务已停止，未发送至上游")),
        _ = request.cancel.cancelled() => Err(Rejection(StatusCode::from_u16(499).unwrap(),"cancelled","本机请求已取消，未发送至上游")),
        r = tokio::time::timeout(crate::scheduler::REQUEST_QUEUE_WAIT, read) => r.unwrap_or(Err(Rejection(StatusCode::REQUEST_TIMEOUT,"upload_wait_timeout","正文处理等待超时，未发送至上游"))),
    };
    let (data, bytes) = match data {
        Ok(data) => data,
        Err(error) if error.0 == StatusCode::PAYLOAD_TOO_LARGE => {
            let observed = audit.transport.lock().unwrap().request_bytes.unwrap_or(size as u64);
            return too_large(&mut audit, size, observed as usize, false);
        }
        Err(error) => return error.response(&mut audit),
    };
    request.hold_upload(bytes);
    audit.diagnostic.failure_stage=Some(FailureStage::RequestValidation);
    let mut quoted=false;let mut escaped=false;let mut structure=0usize;
    for b in &data {
        if quoted {
            if escaped { escaped=false; } else if *b==b'\\' { escaped=true; } else if *b==b'"' { quoted=false; }
        } else if *b==b'"' { quoted=true; } else if matches!(*b,b'{'|b'['|b','|b':') { structure+=1; }
        if structure>250_000 {
            audit.transport.lock().unwrap().request_bytes = Some(data.len() as u64);
            return audit.error(StatusCode::PAYLOAD_TOO_LARGE,"json_structure_limit",
                "聊天历史的 JSON 结构超过 Fusion 本地上限，未发送至上游。可在新聊天中只带必要上下文。");
        }
    }
    parts.extensions.insert(request.clone());
    audit.handoff=Some(request.audit_claimed.clone());
    let response = tokio::select! {
        biased;
        _ = request.cancel.cancelled() => return audit.error(StatusCode::from_u16(499).unwrap(),"cancelled","本机请求已取消，未自动重放"),
        response = next.run(axum::extract::Request::from_parts(parts, Body::from(data))) => response,
    };
    request.finish_upload();
    let response = if !request.audit_claimed.load(std::sync::atomic::Ordering::Acquire) {
        audit.error(response.status(),"invalid_request","请求格式或内容类型无效，未发送至上游")
    } else { response };
    hold(response, slot, request, registration, ctx.cancel.clone())
}
struct CancelOnDrop(CancellationToken);
impl Drop for CancelOnDrop {
    fn drop(&mut self) { self.0.cancel(); }
}
fn hold(response: Response, slot: OwnedSemaphorePermit,
    request: runtime::RequestHandle, registration: runtime::Registration, service_cancel: CancellationToken) -> Response {
    let (parts, body) = response.into_parts();
    // A bounded producer watches cancellation even when a slow/disconnected client
    // is no longer polling its response. At most one transport chunk is buffered.
    let (sender, mut receiver) = tokio::sync::mpsc::channel(1);
    let cancel_on_drop = CancelOnDrop(request.cancel.clone());
    tokio::spawn(async move {
        let mut stream = body.into_data_stream();
        loop {
            let chunk = tokio::select! {
                biased;
                _ = request.cancel.cancelled() => break,
                _ = service_cancel.cancelled() => break,
                _ = sender.closed() => break,
                chunk = stream.next() => match chunk { Some(chunk) => chunk, None => break },
            };
            tokio::select! {
                biased;
                _ = request.cancel.cancelled() => break,
                _ = service_cancel.cancelled() => break,
                result = sender.send(chunk) => if result.is_err() { break; },
            }
        }
        // Drop the handler/body (including its lease) before acknowledging release.
        drop(stream);
        drop(slot);
        drop(registration);
    });
    let stream = async_stream::stream! {
        let _cancel_on_drop = cancel_on_drop;
        while let Some(chunk) = receiver.recv().await { yield chunk; }
    };
    Response::from_parts(parts, Body::from_stream(stream))
}

#[cfg(test)]
mod tests;
