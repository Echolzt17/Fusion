//! Passive observations from the Codex gateway. No synthetic model requests.
use super::{policy, RouteLease, SelectionMode, COOLDOWN_SECS};
use crate::diagnostics::{FailureStage, NetworkErrorKind, ProxySource, RequestDiagnostic};
use serde::{Deserialize, Serialize};
use std::sync::atomic::Ordering;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BusinessOutcome {
    Completed,
    ConnectFailed,
    BeforeHeaders,
    ResponseInterrupted,
    Authorization,
    RateLimit,
    ServiceError,
    Rejected,
    InvalidResponse,
}

impl BusinessOutcome {
    pub fn transport_failure(self) -> bool {
        matches!(
            self,
            Self::ConnectFailed | Self::BeforeHeaders | Self::ResponseInterrupted
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RouteAction {
    Recheck,
    PreferBackup,
    Fixed,
    NoBackup,
    PreviousNode,
    AutomaticRoute,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BusinessSample {
    pub at: i64,
    pub source: ProxySource,
    pub outcome: BusinessOutcome,
    pub http_status: Option<u16>,
    pub headers_received: bool,
    pub first_byte_received: bool,
    pub first_byte_ms: Option<u64>,
    pub reconnected: bool,
    pub error_kind: Option<NetworkErrorKind>,
}

impl BusinessSample {
    pub(crate) fn from_request(
        operation: &str,
        status: &str,
        d: &RequestDiagnostic,
    ) -> Option<Self> {
        use BusinessOutcome::*;
        let x = d.execution.as_ref()?;
        if !matches!(
            operation,
            "responses" | "compact" | "image_generate" | "image_edit"
        ) || matches!(status, "cancelled" | "service_stopped")
            || !x.upstream_attempted
        {
            return None;
        }
        let failure = d
            .details
            .as_ref()
            .and_then(|f| f.upstream_failure.as_deref());
        let outcome = match (d.upstream_status, failure, d.failure_stage) {
            _ if status == "success" && x.terminal_received => Completed,
            (Some(401), _, _) | (_, Some("authorization"), _) => Authorization,
            (Some(429), _, _) | (_, Some("rate_limit"), _) => RateLimit,
            (Some(500..=599), _, _) | (_, Some("server"), _) => ServiceError,
            (_, _, Some(FailureStage::UpstreamRejected)) => Rejected,
            (_, _, Some(FailureStage::EventValidation)) => InvalidResponse,
            (_, _, Some(stage)) if d.network_error_kind.is_some() => match stage {
                FailureStage::Connect => ConnectFailed,
                FailureStage::ResponseHeaders => BeforeHeaders,
                FailureStage::ResponseRead => ResponseInterrupted,
                _ => return None,
            },
            _ => return None,
        };
        Some(Self {
            at: crate::now(),
            source: d.proxy_source,
            outcome,
            http_status: d.upstream_status,
            headers_received: x.headers_received,
            first_byte_received: x.first_byte_received,
            first_byte_ms: x.first_byte_ms,
            reconnected: x.transport.as_ref().is_some_and(|t| t.reconnect_recovered),
            error_kind: d.network_error_kind,
        })
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BusinessHealth {
    pub last: Option<BusinessSample>,
    pub completed_at: Option<i64>,
    pub prefer_backup_until: Option<i64>,
    // At most three final failures. A connector retry is not a second request.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    failures: Vec<i64>,
}

impl BusinessHealth {
    pub fn prefer_backup(&self, at: i64) -> bool {
        self.prefer_backup_until
            .is_some_and(|until| until > at && until <= at.saturating_add(COOLDOWN_SECS))
    }

    fn record(&mut self, sample: BusinessSample) {
        let at = sample.at;
        self.last = Some(sample);
        if sample.outcome.transport_failure() {
            self.failures
                .retain(|&t| t <= at && t >= at.saturating_sub(COOLDOWN_SECS));
            self.failures.push(at);
            if self.failures.len() >= 3 {
                self.failures.drain(..self.failures.len() - 3);
                self.prefer_backup_until = Some(at.saturating_add(COOLDOWN_SECS));
            }
        } else {
            self.failures.clear();
            if sample.outcome == BusinessOutcome::Completed {
                self.completed_at = Some(at);
                self.prefer_backup_until = None;
            }
        }
    }
}

impl RouteLease {
    pub(crate) fn observe(&self, sample: BusinessSample) -> Option<RouteAction> {
        if self.reported.swap(true, Ordering::SeqCst) {
            return None;
        }
        let network = self.network.upgrade()?;
        let mut state = network.state.lock().ok()?;
        let transport = sample.outcome.transport_failure();
        if self.node_id.is_empty() {
            // A configuration category is not an endpoint identity. Never
            // accumulate penalties across unrelated Windows proxy settings.
            state.last_automatic = Some(sample);
            return transport.then_some(RouteAction::AutomaticRoute);
        }
        let id = &self.node_id;
        let health = state.index.health.entry(id.clone()).or_default();
        health.business.record(sample);
        if sample.outcome == BusinessOutcome::Completed {
            health.business_successes = health.business_successes.saturating_add(1);
        } else {
            health.business_failures = health.business_failures.saturating_add(1);
        }
        let prefer_backup = health.business.prefer_backup(sample.at);
        let action = transport.then(|| {
            state.probe_due.insert(id.clone());
            let action = if state.index.current_node_id.as_ref() != Some(id) {
                RouteAction::PreviousNode
            } else if state.index.settings.mode == SelectionMode::Fixed {
                RouteAction::Fixed
            } else if !prefer_backup {
                RouteAction::Recheck
            } else if let Some(backup) = policy::backup_for_recheck(&state, id, sample.at) {
                if !state
                    .index
                    .health
                    .get(&backup)
                    .is_some_and(|h| h.recently_passed(sample.at))
                {
                    state.probe_due.insert(backup);
                }
                RouteAction::PreferBackup
            } else {
                RouteAction::NoBackup
            };
            network.wake_checks.notify_one();
            action
        });
        if network.persistence.save_index(&state.index).is_err() {
            state.error = Some("节点业务结果未能保存，请检查数据目录".into());
        }
        action
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn account_and_service_signals_are_never_transport_penalties() {
        let mut d: RequestDiagnostic = serde_json::from_value(json!({
            "proxySource":"managed_kernel", "appVersion":"fixture","failureStage":"upstream_rejected",
            "execution":{"upstreamAttempted":true,"headersReceived":true,"terminalReceived":false,"firstByteReceived":false}
        })).unwrap();
        for (http, signal, expected) in [
            (401, None, BusinessOutcome::Authorization),
            (429, None, BusinessOutcome::RateLimit),
            (403, None, BusinessOutcome::Rejected),
            (503, None, BusinessOutcome::ServiceError),
            (200, Some("rate_limit"), BusinessOutcome::RateLimit),
            (200, Some("authorization"), BusinessOutcome::Authorization),
            (200, Some("server"), BusinessOutcome::ServiceError),
        ] {
            d.upstream_status = Some(http);
            d.details = signal.map(|v| fusion_report_protocol::FailureDetails {
                upstream_failure: Some(v.to_owned()),
                ..Default::default()
            });
            let sample = BusinessSample::from_request("responses", "failed", &d).unwrap();
            assert_eq!(sample.outcome, expected);
            assert!(!sample.outcome.transport_failure());
        }
        for (op, status) in [
            ("models", "failed"),
            ("responses", "cancelled"),
            ("responses", "service_stopped"),
        ] {
            assert!(BusinessSample::from_request(op, status, &d).is_none());
        }
        d.execution.as_mut().unwrap().upstream_attempted = false;
        assert!(BusinessSample::from_request("responses", "account_unavailable", &d).is_none());
    }

    #[test]
    fn consecutive_failures_age_out_and_only_completion_confirms_business_recovery() {
        use BusinessOutcome::*;
        let mut health = BusinessHealth::default();
        let sample = |at, outcome| BusinessSample {
            at,
            outcome,
            source: ProxySource::ManagedKernel,
            http_status: None,
            headers_received: false,
            first_byte_received: false,
            first_byte_ms: None,
            reconnected: false,
            error_kind: None,
        };
        for t in [1, 2, 302] {
            health.record(sample(t, ConnectFailed));
        }
        assert!(!health.prefer_backup(302));
        health.record(sample(303, RateLimit));
        for t in [304, 305] {
            health.record(sample(t, BeforeHeaders));
        }
        assert!(!health.prefer_backup(305));
        health.record(sample(306, ResponseInterrupted));
        health.record(sample(307, Authorization));
        assert!(health.prefer_backup(307));
        assert!(!health.prefer_backup(306 + COOLDOWN_SECS));
        health.record(sample(308, Completed));
        assert_eq!(health.completed_at, Some(308));
        assert!(!health.prefer_backup(308));
    }
}
