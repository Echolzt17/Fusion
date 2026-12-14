use super::*;
use fusion_report_protocol::{SendAttempt, Transport};
use http_body::{Body as HttpBody, Frame, SizeHint};
use std::{
    pin::Pin,
    sync::Mutex as StdMutex,
    task::{Context as TaskContext, Poll},
};

pub(super) type Telemetry = Arc<StdMutex<Transport>>;

const LARGE_REQUEST: usize = 32 * 1024 * 1024;
const FRAME_BYTES: usize = 256 * 1024;
const PROGRESS_GRACE: Duration = Duration::from_secs(60);
const MAX_SEND: Duration = Duration::from_secs(300);

// This clock spans both attempts. The per-attempt counters in the report
// remain relative to that attempt and cannot establish remote delivery.
type ProgressClock = StdMutex<Option<tokio::time::Instant>>;

#[cfg(test)]
mod tests;

struct SendProgress {
    telemetry: Telemetry,
    tracking: Option<runtime::RequestHandle>,
    clock: Option<ProgressClock>,
}

// A reusable reqwest body yields one Bytes frame. Keep the original allocation
// and its exact Content-Length while exposing backpressure to the meter.
struct MeteredBody {
    inner: reqwest::Body,
    remainder: Bytes,
    progress: Arc<SendProgress>,
    index: usize,
    started: Instant,
}
impl HttpBody for MeteredBody {
    type Data = Bytes;
    type Error = reqwest::Error;
    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
    ) -> Poll<Option<std::result::Result<Frame<Bytes>, Self::Error>>> {
        let mut frame = if self.remainder.is_empty() {
            Pin::new(&mut self.inner).poll_frame(cx)
        } else {
            Poll::Ready(Some(Ok(Frame::data(std::mem::take(&mut self.remainder)))))
        };
        if let Poll::Ready(Some(Ok(data))) = &mut frame {
            if let Some(bytes) = data.data_mut().filter(|b| !b.is_empty()) {
                if let Some(clock) = &self.progress.clock {
                    *clock.lock().unwrap() = Some(tokio::time::Instant::now());
                    if bytes.len() > FRAME_BYTES {
                        self.remainder = bytes.split_off(FRAME_BYTES);
                    }
                }
                let mut t = self.progress.telemetry.lock().unwrap();
                let a = &mut t.attempts[self.index];
                // A peer can reply before consuming the whole request.
                if a.result != "sending" {
                    return frame;
                }
                let ms = self.started.elapsed().as_millis() as u64;
                a.body_bytes_yielded = a.body_bytes_yielded.saturating_add(bytes.len() as u64);
                a.body_first_yield_ms.get_or_insert(ms);
                a.body_last_yield_ms = Some(ms);
                if let Some(handle) = &self.progress.tracking {
                    handle.phase(if self.is_end_stream() {
                        "headers"
                    } else {
                        "sending"
                    });
                }
            }
        }
        frame
    }
    fn size_hint(&self) -> SizeHint {
        if self.remainder.is_empty() {
            self.inner.size_hint()
        } else {
            SizeHint::with_exact(self.remainder.len() as u64)
        }
    }
    fn is_end_stream(&self) -> bool {
        self.remainder.is_empty() && self.inner.is_end_stream()
    }
}
struct AttemptGuard {
    telemetry: Telemetry,
    index: usize,
    started: Instant,
}
impl Drop for AttemptGuard {
    fn drop(&mut self) {
        let mut t = self.telemetry.lock().unwrap();
        let attempt = &mut t.attempts[self.index];
        attempt.elapsed_ms = self.started.elapsed().as_millis() as u64;
        if attempt.result == "sending" {
            attempt.result = "cancelled".into();
        }
    }
}
async fn attempt(
    client: &reqwest::Client,
    mut request: reqwest::Request,
    progress: &Arc<SendProgress>,
) -> std::result::Result<reqwest::Response, reqwest::Error> {
    let telemetry = &progress.telemetry;
    let started = Instant::now();
    let index = {
        let mut t = telemetry.lock().unwrap();
        let index = t.attempts.len();
        t.attempts.push(SendAttempt {
            result: "sending".into(),
            ..Default::default()
        });
        index
    };
    let _guard = AttemptGuard {
        telemetry: telemetry.clone(),
        index,
        started,
    };
    if let Some(inner) = request.body_mut().take() {
        *request.body_mut() = Some(reqwest::Body::wrap(MeteredBody {
            inner,
            remainder: Bytes::new(),
            progress: progress.clone(),
            index,
            started,
        }));
    }
    let result = client.execute(request).await;
    let mut t = telemetry.lock().unwrap();
    let a = &mut t.attempts[index];
    a.result = match &result {
        Ok(_) => "headers",
        Err(e) if e.is_connect() => "connect_failure",
        Err(_) => "send_failure",
    }
    .into();
    a.network_error_kind = result
        .as_ref()
        .err()
        .and_then(|e| serde_json::to_value(NetworkErrorKind::classify(e)).ok())
        .and_then(|v| v.as_str().map(str::to_owned));
    result
}
fn large_response_upload(operation: &str, request: &reqwest::Request) -> bool {
    operation == "responses"
        && request
            .body()
            .and_then(reqwest::Body::as_bytes)
            .is_some_and(|bytes| bytes.len() >= LARGE_REQUEST)
}

async fn send_deadline(
    start: tokio::time::Instant,
    timeout: Duration,
    clock: Option<&ProgressClock>,
) {
    let mut deadline = start + timeout;
    loop {
        tokio::time::sleep_until(deadline).await;
        let Some(last) = clock.and_then(|clock| *clock.lock().unwrap()) else {
            return;
        };
        let next = (last + PROGRESS_GRACE).min(start + MAX_SEND);
        if next <= deadline {
            return;
        }
        deadline = next;
    }
}

pub(super) async fn send_observed(
    ctx: &Context,
    r: reqwest::RequestBuilder,
    timeout: Duration,
    telemetry: Telemetry,
    tracking: Option<runtime::RequestHandle>,
    operation: &str,
    dispatched: &mut bool,
) -> std::result::Result<reqwest::Response, NetworkFailure> {
    let (client, request) = r.build_split();
    let request = request.map_err(|e| NetworkFailure::transport(&e, false))?;
    telemetry.lock().unwrap().request_bytes =
        request.body().map_or(Some(0), |b| b.size_hint().exact());
    // Clone BEFORE wrapping: only existing reusable in-memory bodies qualify.
    let reconnect = request.try_clone();
    let progress = Arc::new(SendProgress {
        telemetry: telemetry.clone(),
        tracking,
        clock: large_response_upload(operation, &request).then(ProgressClock::default),
    });
    let start = tokio::time::Instant::now();
    let sending = async {
        if let Some(handle) = &progress.tracking {
            if request.body().is_some() {
                handle.phase("connecting");
            }
        }
        // Arm before every possible dispatch. Only a proven connector error
        // permits cancellation in backoff to release the durable reservation.
        *dispatched = true;
        let result = match (attempt(&client, request, &progress).await, reconnect) {
            (Err(error), Some(reconnect)) if transient_connect_failure(&error) => {
                *dispatched = false;
                telemetry.lock().unwrap().reconnect_started = true;
                if let Some(t) = &progress.tracking {
                    t.phase("reconnecting");
                }
                let jitter = (uuid::Uuid::new_v4().as_u128() % 2001) as u64;
                tokio::time::sleep(Duration::from_millis(3000 + jitter)).await;
                *dispatched = true;
                let result = attempt(&client, reconnect, &progress).await;
                telemetry.lock().unwrap().reconnect_recovered = result.is_ok();
                result
            }
            (result, _) => result,
        };
        if result.as_ref().is_err_and(|error| error.is_connect()) {
            *dispatched = false;
        }
        result.map_err(|e| NetworkFailure::transport(&e, false))
    };
    let result = tokio::select! {
        biased;
        _ = ctx.cancel.cancelled() => Err(NetworkFailure::stopped()),
        _ = send_deadline(start, timeout, progress.clock.as_ref()) => {
            Err(NetworkFailure::timeout(if *dispatched { FailureStage::ResponseHeaders } else { FailureStage::Connect }))
        },
        result = sending => result,
    };
    if result
        .as_ref()
        .is_err_and(|e| e.kind == Some(NetworkErrorKind::Timeout))
    {
        if let Some(a) = telemetry
            .lock()
            .unwrap()
            .attempts
            .last_mut()
            .filter(|a| a.result == "cancelled")
        {
            a.result = "deadline".into();
        }
    }
    result
}
