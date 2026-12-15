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

    pub(super) fn merge(&self, quota: &mut Value, observed_at: i64) -> bool {
        let mut changed = false;
        for (snapshot, slot) in [
            (&self.primary, "primary_window"),
            (&self.secondary, "secondary_window"),
        ] {
            let Some(snapshot) = snapshot else { continue };
            let previous = &quota["rateLimit"][slot];
            let previous_at = previous["fusionObservedAt"]
                .as_i64()
                .or_else(|| quota["updatedAt"].as_i64())
                .unwrap_or(0);
            if previous_at > observed_at
                || previous["reset_at"]
                    .as_i64()
                    .is_some_and(|reset| reset > snapshot.reset)
                || (previous["reset_at"].as_i64() == Some(snapshot.reset)
                    && previous["used_percent"]
                        .as_f64()
                        .is_some_and(|used| used > snapshot.used))
            {
                continue;
            }
            quota["rateLimit"][slot] = json!({"used_percent":snapshot.used,"reset_at":snapshot.reset,
                "limit_window_seconds":snapshot.minutes * 60,"reset_after_seconds":snapshot.reset - observed_at,
                "fusionObservedAt":observed_at});
            changed = true;
        }
        if changed {
            let reached = ["primary_window", "secondary_window"].iter().any(|slot| {
                let window = &quota["rateLimit"][*slot];
                window["used_percent"].as_f64().is_some_and(|n| n >= 100.0)
                    && window["reset_at"]
                        .as_i64()
                        .is_some_and(|n| n > crate::now())
            });
            if reached {
                quota["rateLimit"]["allowed"] = json!(false);
                quota["rateLimit"]["limit_reached"] = json!(true);
            } else if self.primary.is_some() && self.secondary.is_some() {
                quota["rateLimit"]["allowed"] = json!(true);
                quota["rateLimit"]["limit_reached"] = json!(false);
            }
        }
        changed
    }
}

pub(super) async fn save(a: &Audit, lease: &Lease, snapshot: Snapshot) {
    let accounts = &a.ctx.accounts;
    let lock = accounts.lock(&lease.account.id);
    let _guard = lock.lock().await;
    let Ok(mut account) = accounts.store.account(&lease.account.id) else {
        return;
    };
    if account.account_id != lease.account.account_id || account.state != "ready" {
        return;
    }
    let quota = account
        .quota
        .get_or_insert_with(|| json!({"rateLimit":{},"updatedAt":crate::now()}));
    if snapshot.merge(quota, a.started_at / 1000) {
        let _ = accounts.store.save_account(&account);
    }
}
