//! Validated numeric quota from the authenticated Codex Responses connection.
use super::*;

#[derive(Default)]
pub(super) struct Snapshot {
    primary: Option<Window>,
    secondary: Option<Window>,
}

struct Window {
    used: f64,
    reset: i64,
    minutes: i64,
}

impl Window {
    fn new(used: f64, reset: i64, minutes: i64) -> Option<Self> {
        ((0.0..=100.0).contains(&used)
            && reset > crate::now()
            && reset <= crate::now() + 8 * 86400
            && (1..=10080).contains(&minutes))
        .then_some(Self {
            used,
            reset,
            minutes,
        })
    }
}

impl Snapshot {
    pub(super) fn from_headers(headers: &HeaderMap) -> Option<Self> {
        if headers.get("x-codex-active-limit").is_some_and(|tag| {
            !tag.to_str()
                .is_ok_and(|tag| tag.eq_ignore_ascii_case("codex"))
        }) {
            return None;
        }
        let read = |name: &str| headers.get(name)?.to_str().ok();
        let parse = |prefix: &str| {
            Window::new(
                read(&format!("x-codex-{prefix}-used-percent"))?
                    .parse()
                    .ok()?,
                read(&format!("x-codex-{prefix}-reset-at"))?.parse().ok()?,
                read(&format!("x-codex-{prefix}-window-minutes"))?
                    .parse()
                    .ok()?,
            )
        };
        let value = Self {
            primary: parse("primary"),
            secondary: parse("secondary"),
        };
        (value.primary.is_some() || value.secondary.is_some()).then_some(value)
    }

    pub(super) fn from_event(event: &Value) -> Option<Self> {
        if event["type"] != "codex.rate_limits"
            || ["limit_name", "metered_limit_name"].iter().any(|key| {
                !event[*key].is_null()
                    && !event[*key]
                        .as_str()
                        .is_some_and(|name| name.eq_ignore_ascii_case("codex"))
            })
        {
            return None;
        }
        let parse = |name: &str| {
            let value = &event["rate_limits"][name];
            Window::new(
                value["used_percent"].as_f64()?,
                value["reset_at"].as_i64()?,
                value["window_minutes"].as_i64()?,
            )
        };
        let value = Self {
            primary: parse("primary"),
            secondary: parse("secondary"),
        };
        (value.primary.is_some() || value.secondary.is_some()).then_some(value)
    }

    /// Several rate limit events can arrive in one transport chunk. Keep
    /// both windows without retaining the events or their raw JSON.
    pub(super) fn collect(pending: &mut Option<Self>, next: Self) {
        let current = pending.get_or_insert_with(Self::default);
        for (slot, signal) in [
            (&mut current.primary, next.primary),
            (&mut current.secondary, next.secondary),
        ] {
            let Some(signal) = signal else { continue };
            if slot.as_ref().is_none_or(|previous| {
                signal.reset > previous.reset
                    || (signal.reset == previous.reset && signal.used >= previous.used)
            }) {
                *slot = Some(signal);
            }
        }
    }

    fn limits(&self) -> Value {
        let window = |w: &Window| json!({
            "used_percent": w.used,
            "reset_at": w.reset,
            "limit_window_seconds": w.minutes * 60,
        });
        json!({
            "primary_window": self.primary.as_ref().map(window),
            "secondary_window": self.secondary.as_ref().map(window),
        })
    }
}

pub(super) async fn save(a: &Audit, lease: &Lease, snapshot: Snapshot) {
    let observed_ms = chrono::Utc::now().timestamp_millis();
    let accounts = &a.ctx.accounts;
    let lock = accounts.lock(&lease.account.id);
    let _guard = lock.lock().await;
    let Ok(mut account) = accounts.store.account(&lease.account.id) else {
        return;
    };
    if account.account_id != lease.account.account_id || account.state != "ready" {
        return;
    }
    if crate::account::save_business_windows(
        &mut account, &snapshot.limits(), a.quota_dispatched_at_ms, observed_ms,
    ) {
        let _ = accounts.store.save_account(&account);
    }
}
