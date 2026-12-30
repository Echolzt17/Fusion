use super::*;
use futures_util::{stream::FuturesUnordered, StreamExt};
use std::time::Duration;
use tokio::sync::watch;

pub const QUOTA_REFRESH_INTERVAL_SECS: i64 = 600;
type InFlight = watch::Receiver<Option<Result<()>>>;

#[derive(Default)]
pub(super) struct Refresh {
    last_attempt: Option<i64>,
    pub(super) pending: Option<InFlight>,
}

fn due(last: Option<i64>, at: i64) -> bool {
    !last.is_some_and(|last| (0..QUOTA_REFRESH_INTERVAL_SECS).contains(&at.saturating_sub(last)))
}

const WINDOWS: [&str; 2] = ["primary_window", "secondary_window"];
// Independently sampled reset timestamps may differ by a few seconds.
// Keep the original deadline so successive readings cannot drift the window.
const RESET_TOLERANCE_SECS: u64 = 5;

/// Older query snapshots only held updatedAt. Older business windows already
/// had their own observation time, even when a separate quota query failed.
pub fn quota_window_fresh(account: &Account, key: &str, at: i64) -> bool {
    let Some(q) = &account.quota else { return false };
    let window = &q["rateLimit"][key];
    let business = window["fusionObservedAt"].is_i64() && window["fusionSource"] != "query";
    let observed = window["fusionObservedAt"].as_i64().or_else(|| q["updatedAt"].as_i64());
    (business || account.quota_error.is_none())
        && observed.and_then(|t| at.checked_sub(t))
            .is_some_and(|age| (0..=QUOTA_REFRESH_INTERVAL_SECS).contains(&age))
        && window["reset_at"].as_i64().is_none_or(|reset| reset > at)
        && used_percent(window).is_some()
}

fn used_percent(window: &Value) -> Option<f64> {
    window["used_percent"].as_f64().filter(|p| (0.0..=100.0).contains(p))
}

/// Merge one observed window. The request may have started well before a
/// concurrent refresh. Usage can still rise in that window, but cannot fall.
fn merge_window(
    previous: &mut Value, incoming: &Value, started_ms: i64, observed_ms: i64, source: &str,
) -> bool {
    let Some(used) = used_percent(incoming) else { return false };
    let observed = observed_ms / 1000;
    let mut reset = incoming["reset_at"].as_i64();
    if (!incoming["reset_at"].is_null() && reset.is_none()) || reset.is_some_and(|r| r <= observed) {
        return false;
    }
    if let Some(old_used) = used_percent(previous) {
        let old_reset = previous["reset_at"].as_i64();
        let old_ms = previous["fusionObservedAtMs"].as_i64()
            .or_else(|| previous["fusionObservedAt"].as_i64()?.checked_mul(1000)).unwrap_or(0);
        if let (Some(old), Some(next)) = (old_reset, reset) {
            let same_duration = match (previous["limit_window_seconds"].as_i64(),
                                       incoming["limit_window_seconds"].as_i64()) {
                (Some(a), Some(b)) => a == b,
                _ => true,
            };
            if old > observed && same_duration && old.abs_diff(next) <= RESET_TOLERANCE_SECS {
                reset = Some(old);
            }
        }
        if old_reset.is_some_and(|r| r > observed) && reset < old_reset {
            return false;
        }
        if old_reset == reset && reset.is_some() && used < old_used {
            return false;
        }
        let after_reset = old_reset.is_some_and(|r| r <= observed) && reset.is_some();
        let increased = reset.is_some() && (old_reset.is_none() || reset == old_reset) && used > old_used;
        if started_ms < old_ms && !after_reset && !increased {
            return false;
        }
    }
    *previous = json!({
        "used_percent": used, "fusionObservedAt": observed, "fusionObservedAtMs": observed_ms,
        "fusionSource": source,
    });
    if let Some(reset) = reset {
        previous["reset_at"] = json!(reset);
        previous["reset_after_seconds"] = json!(reset - observed);
    }
    if let Some(seconds) = incoming["limit_window_seconds"].as_i64().filter(|s| *s > 0) {
        previous["limit_window_seconds"] = json!(seconds);
    }
    true
}

fn preserve_query_time(window: &mut Value, previous_at: Option<i64>) {
    if window.is_object() && !window["fusionObservedAt"].is_i64() {
        window["fusionObservedAt"] = json!(previous_at.unwrap_or(0));
        window["fusionSource"] = json!("query");
    }
}

fn exhausted(limits: &Value) -> bool {
    WINDOWS.iter().any(|key| used_percent(&limits[*key]) == Some(100.0))
}

/// Hold the account lock while merging. A signal for one window must not
/// refresh the age of the other or postpone the scheduled subscription read.
pub(crate) fn save_business_windows(
    account: &mut Account, limits: &Value, started_ms: i64, observed_ms: i64,
) -> bool {
    let q = account.quota.get_or_insert_with(|| json!({"rateLimit":{}}));
    if q["fusionResetAtMs"].as_i64().is_some_and(|reset| started_ms <= reset) {
        return false;
    }
    let mut changed = false;
    let was_exhausted = exhausted(&q["rateLimit"]);
    let old_at = q["updatedAt"].as_i64();
    for key in WINDOWS {
        if !limits[key].is_object() { continue; }
        let previous = &mut q["rateLimit"][key];
        preserve_query_time(previous, old_at);
        changed |= merge_window(previous, &limits[key], started_ms, observed_ms, "business");
    }
    if changed {
        if !q["updatedAt"].is_i64() {
            q["updatedAt"] = json!(observed_ms / 1000);
        }
        let reached = exhausted(&q["rateLimit"]);
        if reached || was_exhausted {
            q["rateLimit"]["allowed"] = json!(!reached);
            q["rateLimit"]["limit_reached"] = json!(reached);
        }
    }
    changed
}

fn quota_confirmed_available(value: &Value, requires_secondary: bool, at: i64) -> bool {
    let limits = &value["rateLimit"];
    let available = |window: &Value| {
        window["used_percent"].as_f64().is_some_and(|used| (0.0..100.0).contains(&used))
            && window["reset_at"].as_i64().is_some_and(|reset| reset > at)
    };
    limits["allowed"] == true && limits["limit_reached"] == false
        && available(&limits["primary_window"])
        && (available(&limits["secondary_window"])
            || (!requires_secondary && limits.get("secondary_window").is_some_and(Value::is_null)))
}

struct Query {
    baseline: Option<Value>,
    started_ms: i64,
    observed_ms: i64,
    value: Value,
}

fn apply_query(account: &mut Account, query: &Query) {
    let current = account.quota.get_or_insert_with(|| json!({"rateLimit":{}}));
    let before = query.baseline.as_ref().unwrap_or(&Value::Null);
    let incoming = &query.value["rateLimit"];
    let was_exhausted = exhausted(&current["rateLimit"]);
    let mut complete = true;
    for key in WINDOWS {
        let unchanged = current["rateLimit"][key] == before["rateLimit"][key];
        let old_at = current["updatedAt"].as_i64();
        let previous = &mut current["rateLimit"][key];
        // Carry legacy windows over with their actual age, even if the next
        // response omits them. A query racing a business update may only
        // update the other window, including when both finish in the same ms.
        preserve_query_time(previous, old_at);
        if previous.is_null() && incoming[key].is_null() {
            continue;
        }
        if !unchanged || !merge_window(previous, &incoming[key], query.started_ms, query.observed_ms, "query") {
            complete = false;
        }
    }
    // A partial query cannot refresh a previous aggregate denial.
    if complete || !current["fusionFlagsAt"].is_i64() {
        let at = if complete { query.observed_ms / 1000 } else { current["updatedAt"].as_i64().unwrap_or(0) };
        current["fusionFlagsAt"] = json!(at);
    }
    current["updatedAt"] = json!(query.observed_ms / 1000);
    current["subscription"] = query.value["subscription"].clone();
    current["planType"] = query.value["planType"].clone();
    if complete {
        for flag in ["allowed", "limit_reached"] {
            current["rateLimit"][flag] = json!(incoming[flag].as_bool());
        }
        if let Some(cooldown) = &account.quota_cooldown {
            if query.started_ms > cooldown.observed_at_ms
                && quota_confirmed_available(&query.value, cooldown.requires_secondary, now())
            {
                account.cooldown_until = cooldown.retry_until;
                account.quota_cooldown = None;
            }
        }
    } else if was_exhausted && !exhausted(&current["rateLimit"]) {
        // A reset replaced the depleted window. Its old aggregate flags
        // cannot be applied to the next period on a partial refresh.
        current["rateLimit"]["allowed"] = Value::Null;
        current["rateLimit"]["limit_reached"] = Value::Null;
    }
    account.quota_error = None;
}

impl Accounts {
    pub(crate) fn reset_confirmed(&self, account: &mut Account) {
        account.cooldown_until = 0;
        account.quota_cooldown = None;
        let q = account.quota.get_or_insert_with(|| json!({"updatedAt":now()}));
        q["rateLimit"] = json!({});
        q["fusionResetAtMs"] = json!(chrono::Utc::now().timestamp_millis());
        // The refresh requested after redeeming a credit must not join an
        // in-flight query from before the reset.
        self.quota_runtime.lock().unwrap().remove(&account.id);
    }

    pub fn quota_refreshing(&self, id: &str) -> bool {
        self.quota_runtime
            .lock()
            .unwrap()
            .get(id)
            .is_some_and(|s| s.pending.is_some())
    }

    pub async fn quota(self: &Arc<Self>, id: &str) -> Result<()> {
        self.refresh_quota(id, true).await
    }

    // This is backend-owned: neither window visibility nor widget reads drive queries.
    // Each scan also discovers newly authorized accounts. Failures stay on their cards.
    pub async fn refresh_due_quotas(self: &Arc<Self>) -> Result<()> {
        let accounts = self.store.accounts()?;
        let mut reads = FuturesUnordered::new();
        for account in accounts {
            if account.state != "reauth" && account.state != "deleting" {
                let this = self.clone();
                reads.push(async move { this.refresh_quota(&account.id, false).await });
            }
        }
        while reads.next().await.is_some() {}
        Ok(())
    }

    async fn refresh_quota(self: &Arc<Self>, id: &str, force: bool) -> Result<()> {
        let account = self.store.account(id)?;
        if account.state == "deleting" || account.state == "reauth" {
            return Err("账号正在移除或需要重新授权，无法查询额度".into());
        }
        let mut receiver = {
            let mut states = self.quota_runtime.lock().unwrap();
            let state = states.entry(id.to_owned()).or_default();
            if let Some(pending) = &state.pending {
                pending.clone()
            } else {
                let last = state.last_attempt.or_else(|| {
                    // A recent lookup may have left the old numeric windows
                    // untouched. Recheck those at startup, once per interval.
                    let quota = account.quota.as_ref()?;
                    let mut last = quota.get("updatedAt")?.as_i64()?;
                    for key in WINDOWS {
                        let window = &quota["rateLimit"][key];
                        if let Some(at) = window["fusionObservedAt"].as_i64() {
                            last = last.min(at);
                        }
                    }
                    Some(last)
                });
                if !force && !due(last, now()) {
                    return Ok(());
                }
                let (sender, receiver) = watch::channel(None);
                state.pending = Some(receiver.clone());
                let this = self.clone();
                let id = id.to_owned();
                let flight = receiver.clone();
                // A cancelled IPC reader must not lose the persisted result or leave a
                // stuck refreshing flag. All callers join the same independent task.
                tokio::spawn(async move {
                    let result = this.query_quota(&id, &flight).await;
                    if let Some(state) = this.quota_runtime.lock().unwrap().get_mut(&id) {
                        if state
                            .pending
                            .as_ref()
                            .is_some_and(|pending| pending.same_channel(&flight))
                        {
                            state.last_attempt = Some(now());
                            state.pending = None;
                        }
                    }
                    let _ = sender.send(Some(result));
                });
                receiver
            }
        };
        loop {
            let result = receiver.borrow_and_update().clone();
            if let Some(result) = result {
                return result;
            }
            receiver.changed().await.map_err(|_| "额度查询任务异常")?;
        }
    }

    fn owns_quota_refresh(&self, id: &str, flight: &InFlight) -> bool {
        self.quota_runtime
            .lock()
            .unwrap()
            .get(id)
            .and_then(|state| state.pending.as_ref())
            .is_some_and(|pending| pending.same_channel(flight))
    }

    async fn query_quota(self: &Arc<Self>, id: &str, flight: &InFlight) -> Result<()> {
        let _slot = self
            .quota_slots
            .acquire()
            .await
            .map_err(|_| "额度查询已停止")?;
        let result: Result<Query> = async {
            if !self.owns_quota_refresh(id, flight) { return Err("账号已移除，已取消旧额度查询".into()); }
            let t = self.token(id).await?;
            let (request, _route_lease) = self.http.pool_get(&self.quota_endpoint).await?;
            let account = self.store.account(id)?;
            let started_ms = chrono::Utc::now().timestamp_millis();
            let response = request
                .bearer_auth(&t.access_token)
                .header("ChatGPT-Account-ID", &account.account_id)
                .timeout(Duration::from_secs(20))
                .send().await.map_err(|_| "额度查询网络失败".to_owned())?;
            if !response.status().is_success() {
                return Err("额度查询失败；不代表额度为零".into());
            }
            let value = response.json::<Value>().await.map_err(|_| "额度响应格式错误")?;
            if !value["rate_limit"].is_object() { return Err("额度响应缺少有效的周期信息".into()); }
            let subscription = crate::subscription::expiry(&t, &account.account_id, value["plan_type"].as_str().unwrap_or(""));
            Ok(Query {
                baseline: account.quota,
                started_ms,
                observed_ms: chrono::Utc::now().timestamp_millis(),
                value: json!({"rateLimit":value["rate_limit"],"planType":value["plan_type"].as_str(),"subscription":subscription}),
            })
        }.await;
        let lock = self.lock(id);
        let _guard = lock.lock().await;
        // Re-read under the account lock. Never resurrect a removed account or
        // overwrite the durable deletion intent / concurrent account state.
        let mut account = self.store.account(id)?;
        if !self.owns_quota_refresh(id, flight) {
            return Err("账号已移除或额度已重置，已丢弃旧额度查询结果".into());
        }
        if account.state == "deleting" {
            return Err("账号正在移除，已丢弃额度查询结果".into());
        }
        match &result {
            Ok(query) => apply_query(&mut account, query),
            Err(error) => account.quota_error = Some(error.clone()),
        }
        self.store.save_account(&account)?;
        result.map(|_| ())
    }
}

#[cfg(test)]
mod tests;
