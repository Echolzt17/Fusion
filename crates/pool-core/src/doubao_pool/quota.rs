//! Closed projection of the official membership quota summary. No token estimates.
//! Protocol evidence: official web SDK chat.1d69710aa0.js and membership service
//! s2-context-window-membership-quota-service.88773376d9.js, checked 2026-12-08.
use crate::{now, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Window {
    pub section: String,
    pub group: String,
    pub window_type: u8,
    pub used_percent: Option<f64>,
    pub less_than_one_percent: bool,
    pub used_amount: Option<String>,
    pub total_amount: Option<String>,
    pub reset_at: Option<i64>,
    pub exhausted: bool,
    pub unlimited: bool,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    pub updated_at: i64,
    #[serde(default)]
    pub response_ms: Option<u64>,
    pub remaining: Option<String>,
    pub windows: Vec<Window>,
}
fn text(v: &Value, max: usize) -> Option<String> {
    let s = v.as_str()?;
    if s.trim().is_empty() || s.chars().count() > max || s.chars().any(char::is_control) {
        return None;
    }
    Some(s.to_owned())
}
// Official end_time is epoch milliseconds; the UI stores epoch seconds.
// Accept the previously supported seconds shape without treating a duration
// or an out-of-range value as a reset date.
fn reset_time(v: &Value) -> Option<i64> {
    let n = v.as_i64()?;
    match n {
        1_000_000_000..=32_503_679_999 => Some(n),
        1_000_000_000_000..=32_503_679_999_999 => Some(n / 1000),
        _ => None,
    }
}
pub fn project(v: &Value) -> Result<Snapshot> {
    if v["recognized"].as_bool() != Some(true) {
        return Err("官方额度响应格式尚未识别，未推算额度".into());
    }
    let rows = v["windows"].as_array().ok_or("官方额度窗口格式无效")?;
    if rows.len() > 64 {
        return Err("官方额度窗口数量超出限制".into());
    }
    let mut windows = Vec::new();
    for row in rows {
        let section = row["section"]
            .as_str()
            .filter(|s| ["personal", "enterprise", "package", "incentive"].contains(s))
            .ok_or("官方额度来源无效")?;
        let kind = row["windowType"]
            .as_u64()
            .filter(|n| (1..=4).contains(n))
            .ok_or("官方额度周期尚未识别")? as u8;
        let percent = match row.get("usedPercent").filter(|v| !v.is_null()) {
            None => None,
            Some(v) => Some(
                v.as_f64()
                    .filter(|n| n.is_finite() && (0.0..=100.0).contains(n))
                    .ok_or("官方额度百分比无效")?,
            ),
        };
        let unlimited = row["unlimited"] == true;
        windows.push(Window {
            section: section.into(),
            group: text(&row["group"], 80).unwrap_or_default(),
            window_type: kind,
            used_percent: percent,
            less_than_one_percent: row["lessThanOnePercent"] == true,
            used_amount: text(&row["usedAmount"], 64),
            total_amount: text(&row["totalAmount"], 64),
            reset_at: reset_time(&row["resetAt"]),
            exhausted: !unlimited
                && (row["exhausted"] == true || percent.is_some_and(|n| n >= 100.0)),
            unlimited,
        });
    }
    let remaining = text(&v["remaining"], 64);
    if windows.is_empty() && remaining.is_none() {
        return Err("此账号未返回可展示的订阅额度，额度仍未知".into());
    }
    Ok(Snapshot {
        updated_at: now(),
        response_ms: v["responseMs"].as_u64().filter(|ms| *ms <= 5000),
        remaining,
        windows,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn quota_is_explicit_and_not_a_token_or_merged_vendor_balance() {
        let q=project(&json!({"recognized":true,"remaining":"12.5 万","windows":[
            {"section":"personal","group":"高级功能","windowType":1,"usedPercent":25.5,"usedAmount":"255","totalAmount":"1000","resetAt":1900000000},
            {"section":"enterprise","windowType":4,"usedPercent":null,"unlimited":true,"exhausted":true}],"cookies":"never persist","prompt":"never persist"})).unwrap();
        assert_eq!(q.windows[0].used_percent, Some(25.5));
        assert!(q.windows[1].used_percent.is_none());
        assert!(!q.windows[1].exhausted);
        let saved = serde_json::to_string(&q).unwrap();
        assert!(!saved.contains("never persist"));
        assert!(!saved.contains("tokens"));
    }
    #[test]
    fn unknown_invalid_and_empty_are_not_zero() {
        assert!(project(&json!({"recognized":false,"windows":[]})).is_err());
        assert!(project(&json!({"recognized":true,"windows":[]})).is_err());
        assert!(project(&json!({"recognized":true,"windows":[{"section":"personal","windowType":1,"usedPercent":101}]})).is_err());
        let q=project(&json!({"recognized":true,"windows":[{"section":"personal","windowType":2,"usedPercent":0}]})).unwrap();
        assert_eq!(q.windows[0].used_percent, Some(0.0));
    }
    #[test]
    fn reset_dates_preserve_official_milliseconds_and_reject_unknown_units() {
        assert_eq!(
            reset_time(&json!(1_900_000_000_123i64)),
            Some(1_900_000_000)
        );
        assert_eq!(reset_time(&json!(1_900_000_000)), Some(1_900_000_000));
        for value in [
            json!(0),
            json!(3600),
            json!(-1),
            json!(1900000000000000i64),
            json!(null),
        ] {
            assert_eq!(reset_time(&value), None);
        }
    }
}
