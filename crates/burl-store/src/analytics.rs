use burl_core::{
    BurlError, DailyUsagePoint, Result, UsageAnalyticsBuckets, UsageBreakdownRow, UsageTotals,
};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use sqlx::{PgPool, Row, SqlitePool};
use std::collections::HashMap;
use uuid::Uuid;

#[derive(Debug, Clone)]
pub struct UsageAnalyticsFilter {
    pub since: DateTime<Utc>,
    pub until: DateTime<Utc>,
    pub days: u32,
    pub viewer_user_id: Option<Uuid>,
    pub is_admin: bool,
    pub repo: Option<String>,
    pub agent: Option<String>,
    pub model: Option<String>,
    pub user_id: Option<Uuid>,
}

struct JobMetricRow {
    status: String,
    agent: String,
    runtime_plugin_id: Option<String>,
    model: Option<String>,
    repo_path: String,
    created_at: DateTime<Utc>,
    started_at: Option<DateTime<Utc>>,
    finished_at: Option<DateTime<Utc>>,
    turns: u64,
    input_tokens: u64,
    output_tokens: u64,
    estimated_cost_usd: f64,
    created_by: Option<String>,
    created_by_name: Option<String>,
    visibility: String,
}

pub async fn sqlite_query_usage_analytics(
    pool: &SqlitePool,
    filter: &UsageAnalyticsFilter,
) -> Result<UsageAnalyticsBuckets> {
    let rows = sqlx::query(
        r#"
        SELECT status, agent, runtime_plugin_id, model, repo_path,
               created_at, started_at, finished_at, turns,
               input_tokens, output_tokens, estimated_cost_usd,
               created_by, created_by_name, visibility
        FROM jobs
        WHERE created_at >= ?1 AND created_at <= ?2
        ORDER BY created_at ASC
        "#,
    )
    .bind(filter.since.to_rfc3339())
    .bind(filter.until.to_rfc3339())
    .fetch_all(pool)
    .await
    .map_err(|e| BurlError::Store(format!("sqlite query_usage_analytics failed: {e}")))?;

    let mut parsed = Vec::with_capacity(rows.len());
    for row in rows {
        let created_raw: String = row
            .try_get("created_at")
            .map_err(|e| BurlError::Store(format!("analytics created_at: {e}")))?;
        let created_at = DateTime::parse_from_rfc3339(&created_raw)
            .map(|dt| dt.with_timezone(&Utc))
            .unwrap_or_else(|_| Utc::now());
        let started_at = row
            .try_get::<Option<String>, _>("started_at")
            .ok()
            .flatten()
            .and_then(|s| DateTime::parse_from_rfc3339(&s).ok())
            .map(|dt| dt.with_timezone(&Utc));
        let finished_at = row
            .try_get::<Option<String>, _>("finished_at")
            .ok()
            .flatten()
            .and_then(|s| DateTime::parse_from_rfc3339(&s).ok())
            .map(|dt| dt.with_timezone(&Utc));

        parsed.push(JobMetricRow {
            status: row.try_get("status").unwrap_or_default(),
            agent: row.try_get("agent").unwrap_or_default(),
            runtime_plugin_id: row.try_get("runtime_plugin_id").ok().flatten(),
            model: row.try_get("model").ok().flatten(),
            repo_path: row.try_get("repo_path").unwrap_or_default(),
            created_at,
            started_at,
            finished_at,
            turns: row.try_get::<i64, _>("turns").unwrap_or(0).max(0) as u64,
            input_tokens: row.try_get::<i64, _>("input_tokens").unwrap_or(0).max(0) as u64,
            output_tokens: row.try_get::<i64, _>("output_tokens").unwrap_or(0).max(0) as u64,
            estimated_cost_usd: row
                .try_get::<Option<f64>, _>("estimated_cost_usd")
                .ok()
                .flatten()
                .unwrap_or(0.0)
                .max(0.0),
            created_by: row.try_get("created_by").ok().flatten(),
            created_by_name: row.try_get("created_by_name").ok().flatten(),
            visibility: row
                .try_get::<String, _>("visibility")
                .unwrap_or_else(|_| "shared".to_string()),
        });
    }

    Ok(aggregate_rows(&parsed, filter))
}

pub async fn pg_query_usage_analytics(
    pool: &PgPool,
    filter: &UsageAnalyticsFilter,
) -> Result<UsageAnalyticsBuckets> {
    let rows = sqlx::query(
        r#"
        SELECT status, agent, runtime_plugin_id, model, repo_path,
               created_at, started_at, finished_at, turns,
               input_tokens, output_tokens, estimated_cost_usd,
               created_by, created_by_name, visibility
        FROM jobs
        WHERE created_at >= $1 AND created_at <= $2
        ORDER BY created_at ASC
        "#,
    )
    .bind(filter.since.to_rfc3339())
    .bind(filter.until.to_rfc3339())
    .fetch_all(pool)
    .await
    .map_err(|e| BurlError::Store(format!("postgres query_usage_analytics failed: {e}")))?;

    let mut parsed = Vec::with_capacity(rows.len());
    for row in rows {
        let created_raw: String = row
            .try_get("created_at")
            .map_err(|e| BurlError::Store(format!("analytics created_at: {e}")))?;
        let created_at = DateTime::parse_from_rfc3339(&created_raw)
            .map(|dt| dt.with_timezone(&Utc))
            .unwrap_or_else(|_| Utc::now());
        let started_at = row
            .try_get::<Option<String>, _>("started_at")
            .ok()
            .flatten()
            .and_then(|s| DateTime::parse_from_rfc3339(&s).ok())
            .map(|dt| dt.with_timezone(&Utc));
        let finished_at = row
            .try_get::<Option<String>, _>("finished_at")
            .ok()
            .flatten()
            .and_then(|s| DateTime::parse_from_rfc3339(&s).ok())
            .map(|dt| dt.with_timezone(&Utc));

        parsed.push(JobMetricRow {
            status: row.try_get("status").unwrap_or_default(),
            agent: row.try_get("agent").unwrap_or_default(),
            runtime_plugin_id: row.try_get("runtime_plugin_id").ok().flatten(),
            model: row.try_get("model").ok().flatten(),
            repo_path: row.try_get("repo_path").unwrap_or_default(),
            created_at,
            started_at,
            finished_at,
            turns: row.try_get::<i32, _>("turns").unwrap_or(0).max(0) as u64,
            input_tokens: row.try_get::<i64, _>("input_tokens").unwrap_or(0).max(0) as u64,
            output_tokens: row.try_get::<i64, _>("output_tokens").unwrap_or(0).max(0) as u64,
            estimated_cost_usd: row
                .try_get::<Option<f64>, _>("estimated_cost_usd")
                .ok()
                .flatten()
                .unwrap_or(0.0)
                .max(0.0),
            created_by: row.try_get("created_by").ok().flatten(),
            created_by_name: row.try_get("created_by_name").ok().flatten(),
            visibility: row
                .try_get::<String, _>("visibility")
                .unwrap_or_else(|_| "shared".to_string()),
        });
    }

    Ok(aggregate_rows(&parsed, filter))
}

pub async fn sqlite_monthly_spend_totals(
    pool: &SqlitePool,
    month_start: DateTime<Utc>,
    user_id: Option<Uuid>,
) -> Result<(f64, f64)> {
    let since_str = month_start.to_rfc3339();
    let global_spent: f64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(COALESCE(estimated_cost_usd, 0.0)), 0.0) FROM jobs WHERE created_at >= ?1",
    )
    .bind(&since_str)
    .fetch_one(pool)
    .await
    .map_err(|e| BurlError::Store(format!("sqlite monthly_spend_totals (global) failed: {e}")))?;

    let user_spent: f64 = if let Some(uid) = user_id {
        sqlx::query_scalar(
            "SELECT COALESCE(SUM(COALESCE(estimated_cost_usd, 0.0)), 0.0) FROM jobs WHERE created_at >= ?1 AND created_by = ?2",
        )
        .bind(&since_str)
        .bind(uid.to_string())
        .fetch_one(pool)
        .await
        .map_err(|e| BurlError::Store(format!("sqlite monthly_spend_totals (user) failed: {e}")))?
    } else {
        global_spent
    };

    Ok((global_spent.max(0.0), user_spent.max(0.0)))
}

pub async fn pg_monthly_spend_totals(
    pool: &PgPool,
    month_start: DateTime<Utc>,
    user_id: Option<Uuid>,
) -> Result<(f64, f64)> {
    let since_str = month_start.to_rfc3339();
    let global_spent: f64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(COALESCE(estimated_cost_usd, 0.0)), 0.0)::DOUBLE PRECISION FROM jobs WHERE created_at >= $1",
    )
    .bind(&since_str)
    .fetch_one(pool)
    .await
    .map_err(|e| BurlError::Store(format!("postgres monthly_spend_totals (global) failed: {e}")))?;

    let user_spent: f64 = if let Some(uid) = user_id {
        sqlx::query_scalar(
            "SELECT COALESCE(SUM(COALESCE(estimated_cost_usd, 0.0)), 0.0)::DOUBLE PRECISION FROM jobs WHERE created_at >= $1 AND created_by = $2",
        )
        .bind(&since_str)
        .bind(uid.to_string())
        .fetch_one(pool)
        .await
        .map_err(|e| BurlError::Store(format!("postgres monthly_spend_totals (user) failed: {e}")))?
    } else {
        global_spent
    };

    Ok((global_spent.max(0.0), user_spent.max(0.0)))
}

#[derive(Default)]
struct BucketAcc {
    label: String,
    jobs: u64,
    succeeded: u64,
    failed: u64,
    cancelled: u64,
    input_tokens: u64,
    output_tokens: u64,
    cost_usd: f64,
    duration_sum_secs: f64,
    duration_count: u64,
}

impl BucketAcc {
    fn add(&mut self, row: &JobMetricRow, duration_secs: Option<f64>) {
        self.jobs += 1;
        match row.status.as_str() {
            "succeeded" => self.succeeded += 1,
            "failed" => self.failed += 1,
            "cancelled" => self.cancelled += 1,
            _ => {}
        }
        self.input_tokens += row.input_tokens;
        self.output_tokens += row.output_tokens;
        self.cost_usd += row.estimated_cost_usd;
        if let Some(d) = duration_secs {
            self.duration_sum_secs += d;
            self.duration_count += 1;
        }
    }

    fn avg_duration(&self) -> Option<f64> {
        if self.duration_count > 0 {
            Some(self.duration_sum_secs / (self.duration_count as f64))
        } else {
            None
        }
    }

    fn success_rate_pct(&self) -> f64 {
        let terminal = self.succeeded + self.failed + self.cancelled;
        if terminal == 0 {
            0.0
        } else {
            ((self.succeeded as f64) / (terminal as f64)) * 100.0
        }
    }
}

fn agent_bucket_key_and_label(row: &JobMetricRow) -> (String, String) {
    if row.agent == "plugin" {
        if let Some(pid) = row.runtime_plugin_id.as_deref().filter(|s| !s.is_empty()) {
            return (format!("plugin:{pid}"), format!("{pid} (plugin)"));
        }
    }
    (row.agent.clone(), row.agent.clone())
}

fn repo_display_label(repo_path: &str) -> String {
    let trimmed = repo_path.trim_end_matches('/');
    let last = trimmed.rsplit('/').next().unwrap_or(trimmed);
    if last.is_empty() {
        repo_path.to_string()
    } else {
        last.trim_end_matches(".git").to_string()
    }
}

fn aggregate_rows(rows: &[JobMetricRow], filter: &UsageAnalyticsFilter) -> UsageAnalyticsBuckets {
    let viewer_id_str = filter.viewer_user_id.map(|u| u.to_string());
    let filter_user_str = filter.user_id.map(|u| u.to_string());

    let mut totals = UsageTotals::default();
    let mut total_dur_sum = 0.0_f64;
    let mut total_dur_cnt = 0_u64;

    let mut daily_map: HashMap<String, BucketAcc> = HashMap::new();
    let mut user_map: HashMap<String, BucketAcc> = HashMap::new();
    let mut repo_map: HashMap<String, BucketAcc> = HashMap::new();
    let mut agent_map: HashMap<String, BucketAcc> = HashMap::new();
    let mut model_map: HashMap<String, BucketAcc> = HashMap::new();

    for row in rows {
        // Respect private job visibility unless admin or owner
        if row.visibility == "private" && !filter.is_admin {
            let is_owner = viewer_id_str
                .as_deref()
                .is_some_and(|vid| row.created_by.as_deref() == Some(vid));
            if !is_owner {
                continue;
            }
        }

        if let Some(ref repo_f) = filter.repo {
            if !repo_f.is_empty() && row.repo_path != *repo_f {
                continue;
            }
        }
        let (agent_key, agent_label) = agent_bucket_key_and_label(row);
        if let Some(ref agent_f) = filter.agent {
            if !agent_f.is_empty() && agent_key != *agent_f && row.agent != *agent_f {
                continue;
            }
        }
        let model_key = row
            .model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("(default)")
            .to_string();
        if let Some(ref model_f) = filter.model {
            if !model_f.is_empty() && model_key != *model_f {
                continue;
            }
        }
        if let Some(ref user_f) = filter_user_str {
            if row.created_by.as_deref() != Some(user_f.as_str()) {
                continue;
            }
        }

        let duration_secs = match (row.started_at, row.finished_at) {
            (Some(s), Some(f)) => Some(((f - s).num_milliseconds().max(0) as f64) / 1000.0),
            _ => None,
        };

        totals.total_jobs += 1;
        match row.status.as_str() {
            "succeeded" => totals.succeeded_jobs += 1,
            "failed" => totals.failed_jobs += 1,
            "cancelled" => totals.cancelled_jobs += 1,
            "queued" | "provisioning" | "running" | "waiting_for_input" | "paused" => {
                totals.active_jobs += 1;
            }
            _ => {}
        }
        totals.total_turns += row.turns;
        totals.input_tokens += row.input_tokens;
        totals.output_tokens += row.output_tokens;
        totals.total_cost_usd += row.estimated_cost_usd;
        if let Some(d) = duration_secs {
            total_dur_sum += d;
            total_dur_cnt += 1;
        }

        let day_key = row.created_at.format("%Y-%m-%d").to_string();
        daily_map
            .entry(day_key.clone())
            .or_insert_with(|| BucketAcc {
                label: day_key,
                ..Default::default()
            })
            .add(row, duration_secs);

        let user_key = row
            .created_by
            .clone()
            .unwrap_or_else(|| "local-operator".to_string());
        let user_label = row
            .created_by_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Local Operator")
            .to_string();
        user_map
            .entry(user_key)
            .or_insert_with(|| BucketAcc {
                label: user_label,
                ..Default::default()
            })
            .add(row, duration_secs);

        let repo_key = row.repo_path.clone();
        let repo_label = repo_display_label(&row.repo_path);
        repo_map
            .entry(repo_key)
            .or_insert_with(|| BucketAcc {
                label: repo_label,
                ..Default::default()
            })
            .add(row, duration_secs);

        agent_map
            .entry(agent_key)
            .or_insert_with(|| BucketAcc {
                label: agent_label,
                ..Default::default()
            })
            .add(row, duration_secs);

        model_map
            .entry(model_key.clone())
            .or_insert_with(|| BucketAcc {
                label: model_key,
                ..Default::default()
            })
            .add(row, duration_secs);
    }

    totals.total_tokens = totals.input_tokens + totals.output_tokens;
    let terminal_total = totals.succeeded_jobs + totals.failed_jobs + totals.cancelled_jobs;
    totals.success_rate_pct = if terminal_total == 0 {
        0.0
    } else {
        ((totals.succeeded_jobs as f64) / (terminal_total as f64)) * 100.0
    };
    totals.avg_cost_per_job_usd = if totals.total_jobs == 0 {
        0.0
    } else {
        totals.total_cost_usd / (totals.total_jobs as f64)
    };
    totals.avg_duration_secs = if total_dur_cnt > 0 {
        Some(total_dur_sum / (total_dur_cnt as f64))
    } else {
        None
    };

    // Build continuous daily series over the requested day window
    let days_count = filter.days.clamp(1, 365) as i64;
    let end_date = filter.until.date_naive();
    let start_date = end_date - ChronoDuration::days(days_count - 1);
    let mut daily = Vec::with_capacity(days_count as usize);
    for offset in 0..days_count {
        let day_str = (start_date + ChronoDuration::days(offset))
            .format("%Y-%m-%d")
            .to_string();
        if let Some(acc) = daily_map.get(&day_str) {
            daily.push(DailyUsagePoint {
                day: day_str,
                jobs: acc.jobs,
                succeeded: acc.succeeded,
                failed: acc.failed,
                cancelled: acc.cancelled,
                input_tokens: acc.input_tokens,
                output_tokens: acc.output_tokens,
                cost_usd: acc.cost_usd,
                avg_duration_secs: acc.avg_duration(),
            });
        } else {
            daily.push(DailyUsagePoint {
                day: day_str,
                jobs: 0,
                succeeded: 0,
                failed: 0,
                cancelled: 0,
                input_tokens: 0,
                output_tokens: 0,
                cost_usd: 0.0,
                avg_duration_secs: None,
            });
        }
    }

    let finalize_breakdown = |map: HashMap<String, BucketAcc>| -> Vec<UsageBreakdownRow> {
        let mut out: Vec<UsageBreakdownRow> = map
            .into_iter()
            .map(|(key, acc)| UsageBreakdownRow {
                key,
                label: acc.label.clone(),
                jobs: acc.jobs,
                succeeded: acc.succeeded,
                failed: acc.failed,
                cancelled: acc.cancelled,
                success_rate_pct: acc.success_rate_pct(),
                input_tokens: acc.input_tokens,
                output_tokens: acc.output_tokens,
                cost_usd: acc.cost_usd,
                avg_duration_secs: acc.avg_duration(),
            })
            .collect();
        out.sort_by(|a, b| {
            b.cost_usd
                .total_cmp(&a.cost_usd)
                .then_with(|| b.jobs.cmp(&a.jobs))
                .then_with(|| a.label.cmp(&b.label))
        });
        out
    };

    UsageAnalyticsBuckets {
        totals,
        daily,
        by_user: finalize_breakdown(user_map),
        by_repo: finalize_breakdown(repo_map),
        by_agent: finalize_breakdown(agent_map),
        by_model: finalize_breakdown(model_map),
    }
}
