use chrono::{DateTime, Datelike, TimeZone, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use uuid::Uuid;

fn default_warn_threshold_pct() -> f64 {
    80.0
}

/// Monthly USD spend limits enforced prior to launching new jobs.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpendLimitsConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub global_monthly_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_user_monthly_usd: Option<f64>,
    #[serde(default)]
    pub per_user_monthly_usd: BTreeMap<String, f64>,
    #[serde(default = "default_warn_threshold_pct")]
    pub warn_threshold_pct: f64,
}

impl Default for SpendLimitsConfig {
    fn default() -> Self {
        Self {
            global_monthly_usd: None,
            default_user_monthly_usd: None,
            per_user_monthly_usd: BTreeMap::new(),
            warn_threshold_pct: default_warn_threshold_pct(),
        }
    }
}

impl SpendLimitsConfig {
    /// Resolves the effective monthly USD cap for a specific user (explicit override > default user cap).
    pub fn effective_user_limit(
        &self,
        user_id: Option<Uuid>,
        username: Option<&str>,
    ) -> Option<f64> {
        if let Some(uid) = user_id {
            if let Some(&cap) = self.per_user_monthly_usd.get(&uid.to_string()) {
                if cap > 0.0 {
                    return Some(cap);
                }
            }
        }
        if let Some(uname) = username {
            if let Some(&cap) = self.per_user_monthly_usd.get(uname) {
                if cap > 0.0 {
                    return Some(cap);
                }
            }
        }
        self.default_user_monthly_usd.filter(|&c| c > 0.0)
    }

    pub fn effective_global_limit(&self) -> Option<f64> {
        self.global_monthly_usd.filter(|&c| c > 0.0)
    }
}

/// Live monthly budget utilization snapshot returned with analytics & spend-limit endpoints.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MonthlySpendStatus {
    pub month: String,
    pub global_spent_usd: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub global_limit_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub global_pct: Option<f64>,
    pub user_spent_usd: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_limit_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_pct: Option<f64>,
    pub warn_threshold_pct: f64,
    pub global_exceeded: bool,
    pub user_exceeded: bool,
}

impl MonthlySpendStatus {
    pub fn compute(
        now: DateTime<Utc>,
        global_spent_usd: f64,
        user_spent_usd: f64,
        limits: &SpendLimitsConfig,
        user_id: Option<Uuid>,
        username: Option<&str>,
    ) -> Self {
        let global_limit_usd = limits.effective_global_limit();
        let user_limit_usd = limits.effective_user_limit(user_id, username);
        let global_pct = global_limit_usd.map(|lim| (global_spent_usd / lim) * 100.0);
        let user_pct = user_limit_usd.map(|lim| (user_spent_usd / lim) * 100.0);
        let global_exceeded = global_limit_usd.is_some_and(|lim| global_spent_usd >= lim);
        let user_exceeded = user_limit_usd.is_some_and(|lim| user_spent_usd >= lim);
        Self {
            month: format!("{:04}-{:02}", now.year(), now.month()),
            global_spent_usd,
            global_limit_usd,
            global_pct,
            user_spent_usd,
            user_limit_usd,
            user_pct,
            warn_threshold_pct: limits.warn_threshold_pct.clamp(1.0, 100.0),
            global_exceeded,
            user_exceeded,
        }
    }
}

/// Returns the UTC start of the calendar month containing `now`.
pub fn utc_month_start(now: DateTime<Utc>) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(now.year(), now.month(), 1, 0, 0, 0)
        .single()
        .unwrap_or(now)
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UsageTotals {
    pub total_jobs: u64,
    pub active_jobs: u64,
    pub succeeded_jobs: u64,
    pub failed_jobs: u64,
    pub cancelled_jobs: u64,
    pub success_rate_pct: f64,
    pub total_turns: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub total_tokens: u64,
    pub total_cost_usd: f64,
    pub avg_cost_per_job_usd: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avg_duration_secs: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DailyUsagePoint {
    pub day: String,
    pub jobs: u64,
    pub succeeded: u64,
    pub failed: u64,
    pub cancelled: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cost_usd: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avg_duration_secs: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UsageBreakdownRow {
    pub key: String,
    pub label: String,
    pub jobs: u64,
    pub succeeded: u64,
    pub failed: u64,
    pub cancelled: u64,
    pub success_rate_pct: f64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cost_usd: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avg_duration_secs: Option<f64>,
}

/// Aggregated usage buckets returned by `burl-store`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UsageAnalyticsBuckets {
    pub totals: UsageTotals,
    pub daily: Vec<DailyUsagePoint>,
    pub by_user: Vec<UsageBreakdownRow>,
    pub by_repo: Vec<UsageBreakdownRow>,
    pub by_agent: Vec<UsageBreakdownRow>,
    pub by_model: Vec<UsageBreakdownRow>,
}

/// Full API response for `GET /api/v1/analytics/usage`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UsageAnalyticsResponse {
    pub days: u32,
    pub since: DateTime<Utc>,
    pub until: DateTime<Utc>,
    pub totals: UsageTotals,
    pub daily: Vec<DailyUsagePoint>,
    pub by_user: Vec<UsageBreakdownRow>,
    pub by_repo: Vec<UsageBreakdownRow>,
    pub by_agent: Vec<UsageBreakdownRow>,
    pub by_model: Vec<UsageBreakdownRow>,
    pub monthly_spend: MonthlySpendStatus,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spend_limits_resolve_user_override_and_compute_exceeded() {
        let uid = Uuid::new_v4();
        let mut limits = SpendLimitsConfig {
            global_monthly_usd: Some(500.0),
            default_user_monthly_usd: Some(50.0),
            per_user_monthly_usd: BTreeMap::new(),
            warn_threshold_pct: 80.0,
        };
        limits.per_user_monthly_usd.insert(uid.to_string(), 120.0);

        assert_eq!(
            limits.effective_user_limit(Some(uid), Some("alice")),
            Some(120.0)
        );
        assert_eq!(limits.effective_user_limit(None, Some("bob")), Some(50.0));

        let now = Utc.with_ymd_and_hms(2026, 6, 15, 10, 0, 0).unwrap();
        let status =
            MonthlySpendStatus::compute(now, 450.0, 125.0, &limits, Some(uid), Some("alice"));
        assert_eq!(status.month, "2026-06");
        assert!(!status.global_exceeded);
        assert!(status.user_exceeded);
        assert!((status.global_pct.unwrap() - 90.0).abs() < 0.01);
        assert_eq!(
            utc_month_start(now),
            Utc.with_ymd_and_hms(2026, 6, 1, 0, 0, 0).unwrap()
        );
    }
}
