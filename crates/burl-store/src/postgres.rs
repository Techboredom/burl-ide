use crate::migrations::{self, AppliedMigration};
use crate::StoreMetricsSnapshot;
use burl_core::{
    AgentKind, ApiTokenPublic, AuditQueryFilter, BurlError, ControlPlaneAuditEvent, EventPayload,
    Job, JobAuditSummary, JobCommandRun, JobEvent, JobFileChange, JobStatus, JobVisibility,
    NewCommandRun, NewControlPlaneAuditEvent, NewFileChange, NoticeLevel, Result, Role,
    SessionRecord, User, UserJobTemplate,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::postgres::{PgListener, PgPoolOptions, PgRow};
use sqlx::{PgPool, Row};
use std::collections::BTreeMap;
use std::str::FromStr;
use std::time::Duration;
use tokio::sync::mpsc;
use tracing::{debug, info, warn};
use uuid::Uuid;

pub const PG_CHANNEL_JOB_EVENTS: &str = "burl_job_events";
pub const PG_CHANNEL_DASHBOARD: &str = "burl_dashboard_events";
pub const PG_CHANNEL_CONTROL: &str = "burl_control_commands";

/// Max safe payload size for PostgreSQL `NOTIFY` (PG limit is 8000 bytes).
const MAX_PG_NOTIFY_BYTES: usize = 7500;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DashboardNotifyKind {
    JobCreated,
    JobUpdated,
    JobDeleted,
}

/// Cross-replica HITL and job-lifecycle control command delivered over PostgreSQL `LISTEN/NOTIFY`
/// so actions (`cancel`, `pause`, `unpause`, `steer`, `resolve_approval`) succeed regardless of
/// which `burl-server` replica receives the HTTP request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum ControlCommand {
    Cancel {
        job_id: Uuid,
    },
    Pause {
        job_id: Uuid,
    },
    Unpause {
        job_id: Uuid,
    },
    Steer {
        job_id: Uuid,
        message: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        actor_id: Option<Uuid>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        actor_name: Option<String>,
    },
    ResolveApproval {
        job_id: Uuid,
        request_id: String,
        approved: bool,
        note: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        actor_id: Option<Uuid>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        actor_name: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoreNotification {
    JobEvent {
        origin: Uuid,
        job_id: Uuid,
        seq: u64,
    },
    Dashboard {
        origin: Uuid,
        kind: DashboardNotifyKind,
        job_id: Uuid,
    },
    Control {
        origin: Uuid,
        command: ControlCommand,
    },
}

#[derive(Debug, Serialize, Deserialize)]
struct JobEventNotifyPayload {
    origin: Uuid,
    job_id: Uuid,
    seq: u64,
}

#[derive(Debug, Serialize, Deserialize)]
struct DashboardNotifyPayload {
    origin: Uuid,
    kind: DashboardNotifyKind,
    job_id: Uuid,
}

#[derive(Debug, Serialize, Deserialize)]
struct ControlNotifyPayload {
    origin: Uuid,
    command: ControlCommand,
}

pub fn encode_job_event_notify(origin: Uuid, job_id: Uuid, seq: u64) -> Result<String> {
    serde_json::to_string(&JobEventNotifyPayload {
        origin,
        job_id,
        seq,
    })
    .map_err(|e| BurlError::Store(format!("serialize job event notify failed: {e}")))
}

pub fn encode_dashboard_notify(
    origin: Uuid,
    kind: DashboardNotifyKind,
    job_id: Uuid,
) -> Result<String> {
    serde_json::to_string(&DashboardNotifyPayload {
        origin,
        kind,
        job_id,
    })
    .map_err(|e| BurlError::Store(format!("serialize dashboard notify failed: {e}")))
}

pub fn encode_control_notify(origin: Uuid, command: &ControlCommand) -> Result<String> {
    let encoded = serde_json::to_string(&ControlNotifyPayload {
        origin,
        command: command.clone(),
    })
    .map_err(|e| BurlError::Store(format!("serialize control command notify failed: {e}")))?;

    if encoded.len() > MAX_PG_NOTIFY_BYTES {
        return Err(BurlError::InvalidRequest(format!(
            "control command payload exceeds cluster notification limit ({} > {} bytes)",
            encoded.len(),
            MAX_PG_NOTIFY_BYTES
        )));
    }
    Ok(encoded)
}

pub fn parse_pg_notification(channel: &str, payload: &str) -> Option<StoreNotification> {
    match channel {
        PG_CHANNEL_JOB_EVENTS => {
            let p: JobEventNotifyPayload = serde_json::from_str(payload).ok()?;
            Some(StoreNotification::JobEvent {
                origin: p.origin,
                job_id: p.job_id,
                seq: p.seq,
            })
        }
        PG_CHANNEL_DASHBOARD => {
            let p: DashboardNotifyPayload = serde_json::from_str(payload).ok()?;
            Some(StoreNotification::Dashboard {
                origin: p.origin,
                kind: p.kind,
                job_id: p.job_id,
            })
        }
        PG_CHANNEL_CONTROL => {
            let p: ControlNotifyPayload = serde_json::from_str(payload).ok()?;
            Some(StoreNotification::Control {
                origin: p.origin,
                command: p.command,
            })
        }
        _ => None,
    }
}

#[derive(Clone)]
pub struct PostgresStore {
    pool: PgPool,
    origin_id: Uuid,
}

impl PostgresStore {
    pub async fn connect(database_url: &str) -> Result<Self> {
        let pool = PgPoolOptions::new()
            .max_connections(16)
            .connect(database_url)
            .await
            .map_err(|e| BurlError::Store(format!("failed to connect postgres: {e}")))?;

        let store = Self {
            pool,
            origin_id: Uuid::new_v4(),
        };
        migrations::run_postgres_migrations(&store.pool).await?;
        Ok(store)
    }

    pub fn origin_id(&self) -> Uuid {
        self.origin_id
    }

    pub async fn ping(&self) -> Result<()> {
        sqlx::query("SELECT 1")
            .execute(&self.pool)
            .await
            .map_err(|e| BurlError::Store(format!("postgres health ping failed: {e}")))?;
        Ok(())
    }

    pub(crate) fn pool(&self) -> &PgPool {
        &self.pool
    }

    pub async fn applied_migrations(&self) -> Result<Vec<AppliedMigration>> {
        migrations::list_postgres_migrations(&self.pool).await
    }

    /// Publishes a live control command to peer replicas via `burl_control_commands`.
    pub async fn publish_control_command(&self, command: &ControlCommand) -> Result<()> {
        let payload = encode_control_notify(self.origin_id, command)?;
        sqlx::query("SELECT pg_notify($1, $2)")
            .bind(PG_CHANNEL_CONTROL)
            .bind(payload)
            .execute(&self.pool)
            .await
            .map_err(|e| BurlError::Store(format!("postgres pg_notify control failed: {e}")))?;
        Ok(())
    }

    /// Spawns a resilient PostgreSQL `LISTEN` task forwarding cross-replica job,
    /// dashboard, and control notifications (filtering out notifications emitted by this replica).
    pub fn spawn_listener(&self) -> mpsc::Receiver<StoreNotification> {
        let (tx, rx) = mpsc::channel::<StoreNotification>(1024);
        let pool = self.pool.clone();
        let self_origin = self.origin_id;

        tokio::spawn(async move {
            let mut backoff_ms = 500_u64;
            loop {
                if tx.is_closed() {
                    break;
                }
                match PgListener::connect_with(&pool).await {
                    Ok(mut listener) => {
                        if let Err(e) = listener
                            .listen_all([
                                PG_CHANNEL_JOB_EVENTS,
                                PG_CHANNEL_DASHBOARD,
                                PG_CHANNEL_CONTROL,
                            ])
                            .await
                        {
                            warn!(error = %e, "failed to subscribe to PostgreSQL LISTEN channels");
                            tokio::time::sleep(Duration::from_millis(backoff_ms)).await;
                            backoff_ms = (backoff_ms * 2).min(5_000);
                            continue;
                        }
                        backoff_ms = 500;
                        info!(
                            replica = %self_origin,
                            channels = ?[PG_CHANNEL_JOB_EVENTS, PG_CHANNEL_DASHBOARD, PG_CHANNEL_CONTROL],
                            "PostgreSQL LISTEN/NOTIFY cross-replica subscriber active"
                        );

                        loop {
                            match listener.recv().await {
                                Ok(notif) => {
                                    let Some(parsed) =
                                        parse_pg_notification(notif.channel(), notif.payload())
                                    else {
                                        debug!(
                                            channel = notif.channel(),
                                            "ignored unrecognized PostgreSQL notification"
                                        );
                                        continue;
                                    };
                                    let origin = match &parsed {
                                        StoreNotification::JobEvent { origin, .. }
                                        | StoreNotification::Dashboard { origin, .. }
                                        | StoreNotification::Control { origin, .. } => *origin,
                                    };
                                    if origin == self_origin {
                                        continue;
                                    }
                                    if tx.send(parsed).await.is_err() {
                                        return;
                                    }
                                }
                                Err(e) => {
                                    warn!(error = %e, "PostgreSQL LISTEN connection error; reconnecting");
                                    break;
                                }
                            }
                        }
                    }
                    Err(e) => {
                        warn!(error = %e, "failed to open PostgreSQL LISTEN connection; retrying");
                    }
                }
                tokio::time::sleep(Duration::from_millis(backoff_ms)).await;
                backoff_ms = (backoff_ms * 2).min(5_000);
            }
        });

        rx
    }

    async fn notify_dashboard(&self, kind: DashboardNotifyKind, job_id: Uuid) {
        let Ok(payload) = encode_dashboard_notify(self.origin_id, kind, job_id) else {
            return;
        };
        if let Err(e) = sqlx::query("SELECT pg_notify($1, $2)")
            .bind(PG_CHANNEL_DASHBOARD)
            .bind(payload)
            .execute(&self.pool)
            .await
        {
            debug!(job_id = %job_id, error = %e, "pg_notify dashboard event failed");
        }
    }

    pub async fn create_job(&self, job: &Job) -> Result<()> {
        sqlx::query(
            r#"
            INSERT INTO jobs (
                id, title, prompt, agent, repo_path, base_branch,
                worktree_branch, workspace_path, command_override, model,
                status, exit_code, error_message, created_at, started_at,
                finished_at, last_seq, turns, input_tokens, output_tokens,
                estimated_cost_usd, require_approval, max_turns, max_cost_usd,
                created_by, created_by_name, visibility
            ) VALUES (
                $1, $2, $3, $4, $5, $6,
                $7, $8, $9, $10,
                $11, $12, $13, $14, $15,
                $16, $17, $18, $19, $20,
                $21, $22, $23, $24,
                $25, $26, $27
            )
            "#,
        )
        .bind(job.id.to_string())
        .bind(&job.title)
        .bind(&job.prompt)
        .bind(job.agent.as_str())
        .bind(&job.repo_path)
        .bind(&job.base_branch)
        .bind(&job.worktree_branch)
        .bind(&job.workspace_path)
        .bind(&job.command_override)
        .bind(&job.model)
        .bind(job.status.as_str())
        .bind(job.exit_code)
        .bind(&job.error_message)
        .bind(job.created_at.to_rfc3339())
        .bind(job.started_at.map(|t| t.to_rfc3339()))
        .bind(job.finished_at.map(|t| t.to_rfc3339()))
        .bind(job.last_seq as i64)
        .bind(job.turns as i32)
        .bind(job.input_tokens as i64)
        .bind(job.output_tokens as i64)
        .bind(job.estimated_cost_usd)
        .bind(job.require_approval)
        .bind(job.max_turns.map(|v| v as i32))
        .bind(job.max_cost_usd)
        .bind(job.created_by.map(|u| u.to_string()))
        .bind(&job.created_by_name)
        .bind(job.visibility.as_str())
        .execute(&self.pool)
        .await
        .map_err(|e| BurlError::Store(format!("postgres create_job failed: {e}")))?;

        self.notify_dashboard(DashboardNotifyKind::JobCreated, job.id)
            .await;
        Ok(())
    }

    pub async fn get_job(&self, job_id: Uuid) -> Result<Option<Job>> {
        let row = sqlx::query(
            r#"
            SELECT
                id, title, prompt, agent, repo_path, base_branch,
                worktree_branch, workspace_path, command_override, model,
                status, exit_code, error_message, created_at, started_at,
                finished_at, last_seq, turns, input_tokens, output_tokens,
                estimated_cost_usd, (checkpoint_json IS NOT NULL) AS has_checkpoint,
                require_approval, max_turns, max_cost_usd,
                created_by, created_by_name, visibility
            FROM jobs
            WHERE id = $1
            "#,
        )
        .bind(job_id.to_string())
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| BurlError::Store(format!("postgres get_job failed: {e}")))?;

        row.map(pg_row_to_job).transpose()
    }

    pub async fn list_jobs(&self) -> Result<Vec<Job>> {
        let rows = sqlx::query(
            r#"
            SELECT
                id, title, prompt, agent, repo_path, base_branch,
                worktree_branch, workspace_path, command_override, model,
                status, exit_code, error_message, created_at, started_at,
                finished_at, last_seq, turns, input_tokens, output_tokens,
                estimated_cost_usd, (checkpoint_json IS NOT NULL) AS has_checkpoint,
                require_approval, max_turns, max_cost_usd,
                created_by, created_by_name, visibility
            FROM jobs
            ORDER BY created_at DESC
            "#,
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|e| BurlError::Store(format!("postgres list_jobs failed: {e}")))?;

        rows.into_iter().map(pg_row_to_job).collect()
    }

    pub async fn list_expired_terminal_jobs(
        &self,
        cutoff: Option<DateTime<Utc>>,
        max_terminal_jobs: Option<usize>,
    ) -> Result<Vec<Job>> {
        let jobs = self.list_jobs().await?;
        Ok(crate::select_expired_terminal_jobs(
            jobs,
            cutoff,
            max_terminal_jobs,
        ))
    }

    pub async fn metrics_snapshot(&self) -> Result<StoreMetricsSnapshot> {
        let rows = sqlx::query(
            r#"
            SELECT
                status,
                COUNT(*)::BIGINT AS cnt,
                COALESCE(SUM(input_tokens), 0)::BIGINT AS sum_in,
                COALESCE(SUM(output_tokens), 0)::BIGINT AS sum_out,
                COALESCE(SUM(estimated_cost_usd), 0.0)::DOUBLE PRECISION AS sum_cost
            FROM jobs
            GROUP BY status
            "#,
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|e| BurlError::Store(format!("postgres metrics_snapshot failed: {e}")))?;

        let mut by_status = BTreeMap::new();
        let mut active_jobs = 0_u64;
        let mut queued_jobs = 0_u64;
        let mut total_input_tokens = 0_u64;
        let mut total_output_tokens = 0_u64;
        let mut total_estimated_cost_usd = 0.0_f64;

        for row in rows {
            let status_str: String = row.get("status");
            let cnt = row.get::<i64, _>("cnt").max(0) as u64;
            let sum_in = row.get::<i64, _>("sum_in").max(0) as u64;
            let sum_out = row.get::<i64, _>("sum_out").max(0) as u64;
            let sum_cost: f64 = row.get("sum_cost");

            if let Ok(st) = JobStatus::from_str(&status_str) {
                if st.is_active() {
                    active_jobs += cnt;
                }
                if st == JobStatus::Queued {
                    queued_jobs += cnt;
                }
            }
            by_status.insert(status_str, cnt);
            total_input_tokens += sum_in;
            total_output_tokens += sum_out;
            total_estimated_cost_usd += sum_cost;
        }

        Ok(StoreMetricsSnapshot {
            by_status,
            active_jobs,
            queued_jobs,
            total_input_tokens,
            total_output_tokens,
            total_estimated_cost_usd,
        })
    }

    pub async fn update_job_workspace(
        &self,
        job_id: Uuid,
        workspace_path: &str,
        worktree_branch: Option<&str>,
    ) -> Result<()> {
        sqlx::query(
            r#"
            UPDATE jobs
            SET workspace_path = $2, worktree_branch = $3
            WHERE id = $1
            "#,
        )
        .bind(job_id.to_string())
        .bind(workspace_path)
        .bind(worktree_branch)
        .execute(&self.pool)
        .await
        .map_err(|e| BurlError::Store(format!("postgres update_job_workspace failed: {e}")))?;

        self.notify_dashboard(DashboardNotifyKind::JobUpdated, job_id)
            .await;
        Ok(())
    }

    pub async fn update_job_status(
        &self,
        job_id: Uuid,
        status: JobStatus,
        started_at: Option<DateTime<Utc>>,
        finished_at: Option<DateTime<Utc>>,
        exit_code: Option<i32>,
        error_message: Option<&str>,
    ) -> Result<Job> {
        let clear_finished = status.is_active();
        sqlx::query(
            r#"
            UPDATE jobs
            SET
                status = $2,
                started_at = COALESCE($3, started_at),
                finished_at = CASE WHEN $7 THEN NULL ELSE COALESCE($4, finished_at) END,
                exit_code = CASE WHEN $7 THEN NULL ELSE COALESCE($5, exit_code) END,
                error_message = CASE WHEN $7 THEN NULL ELSE COALESCE($6, error_message) END
            WHERE id = $1
            "#,
        )
        .bind(job_id.to_string())
        .bind(status.as_str())
        .bind(started_at.map(|t| t.to_rfc3339()))
        .bind(finished_at.map(|t| t.to_rfc3339()))
        .bind(exit_code)
        .bind(error_message)
        .bind(clear_finished)
        .execute(&self.pool)
        .await
        .map_err(|e| BurlError::Store(format!("postgres update_job_status failed: {e}")))?;

        self.notify_dashboard(DashboardNotifyKind::JobUpdated, job_id)
            .await;
        self.get_job(job_id)
            .await?
            .ok_or(BurlError::JobNotFound(job_id))
    }

    pub async fn update_job_telemetry(
        &self,
        job_id: Uuid,
        turns: u32,
        input_tokens: u64,
        output_tokens: u64,
        estimated_cost_usd: Option<f64>,
    ) -> Result<Job> {
        sqlx::query(
            r#"
            UPDATE jobs
            SET
                turns = GREATEST(turns, $2),
                input_tokens = GREATEST(input_tokens, $3),
                output_tokens = GREATEST(output_tokens, $4),
                estimated_cost_usd = COALESCE($5, estimated_cost_usd)
            WHERE id = $1
            "#,
        )
        .bind(job_id.to_string())
        .bind(turns as i32)
        .bind(input_tokens as i64)
        .bind(output_tokens as i64)
        .bind(estimated_cost_usd)
        .execute(&self.pool)
        .await
        .map_err(|e| BurlError::Store(format!("postgres update_job_telemetry failed: {e}")))?;

        self.notify_dashboard(DashboardNotifyKind::JobUpdated, job_id)
            .await;
        self.get_job(job_id)
            .await?
            .ok_or(BurlError::JobNotFound(job_id))
    }

    pub async fn save_checkpoint(&self, job_id: Uuid, checkpoint_json: &str) -> Result<()> {
        sqlx::query("UPDATE jobs SET checkpoint_json = $2 WHERE id = $1")
            .bind(job_id.to_string())
            .bind(checkpoint_json)
            .execute(&self.pool)
            .await
            .map_err(|e| BurlError::Store(format!("postgres save_checkpoint failed: {e}")))?;
        Ok(())
    }

    pub async fn get_checkpoint(&self, job_id: Uuid) -> Result<Option<String>> {
        let row = sqlx::query("SELECT checkpoint_json FROM jobs WHERE id = $1")
            .bind(job_id.to_string())
            .fetch_optional(&self.pool)
            .await
            .map_err(|e| BurlError::Store(format!("postgres get_checkpoint failed: {e}")))?;

        Ok(row.and_then(|r| r.get::<Option<String>, _>("checkpoint_json")))
    }

    pub async fn delete_job(&self, job_id: Uuid) -> Result<bool> {
        let res = sqlx::query("DELETE FROM jobs WHERE id = $1")
            .bind(job_id.to_string())
            .execute(&self.pool)
            .await
            .map_err(|e| BurlError::Store(format!("postgres delete_job failed: {e}")))?;

        let deleted = res.rows_affected() > 0;
        if deleted {
            self.notify_dashboard(DashboardNotifyKind::JobDeleted, job_id)
                .await;
        }
        Ok(deleted)
    }

    /// Appends a sequenced event with `FOR UPDATE` row locking for safe multi-replica HA writes.
    pub async fn append_event(&self, job_id: Uuid, payload: EventPayload) -> Result<JobEvent> {
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| BurlError::Store(format!("postgres begin tx failed: {e}")))?;

        let row = sqlx::query("SELECT last_seq FROM jobs WHERE id = $1 FOR UPDATE")
            .bind(job_id.to_string())
            .fetch_optional(&mut *tx)
            .await
            .map_err(|e| BurlError::Store(format!("postgres select last_seq failed: {e}")))?;

        let current_seq: i64 = match row {
            Some(r) => r.get("last_seq"),
            None => return Err(BurlError::JobNotFound(job_id)),
        };

        let next_seq = (current_seq + 1) as u64;
        let ts = Utc::now();
        let payload_json = serde_json::to_string(&payload)
            .map_err(|e| BurlError::Store(format!("serialize event payload failed: {e}")))?;

        sqlx::query(
            r#"
            INSERT INTO job_events (job_id, seq, ts, payload)
            VALUES ($1, $2, $3, $4)
            "#,
        )
        .bind(job_id.to_string())
        .bind(next_seq as i64)
        .bind(ts.to_rfc3339())
        .bind(payload_json)
        .execute(&mut *tx)
        .await
        .map_err(|e| BurlError::Store(format!("postgres insert job_event failed: {e}")))?;

        sqlx::query("UPDATE jobs SET last_seq = $2 WHERE id = $1")
            .bind(job_id.to_string())
            .bind(next_seq as i64)
            .execute(&mut *tx)
            .await
            .map_err(|e| BurlError::Store(format!("postgres update last_seq failed: {e}")))?;

        // Emit compact NOTIFY atomically with COMMIT so peer replicas only read visible rows
        // and never exceed PostgreSQL's 8000-byte NOTIFY payload limit.
        let notify_json = encode_job_event_notify(self.origin_id, job_id, next_seq)?;
        sqlx::query("SELECT pg_notify($1, $2)")
            .bind(PG_CHANNEL_JOB_EVENTS)
            .bind(notify_json)
            .execute(&mut *tx)
            .await
            .map_err(|e| BurlError::Store(format!("postgres pg_notify event failed: {e}")))?;

        tx.commit()
            .await
            .map_err(|e| BurlError::Store(format!("postgres commit event tx failed: {e}")))?;

        Ok(JobEvent {
            job_id,
            seq: next_seq,
            ts,
            payload,
        })
    }

    pub async fn get_event(&self, job_id: Uuid, seq: u64) -> Result<Option<JobEvent>> {
        let row = sqlx::query(
            r#"
            SELECT job_id, seq, ts, payload
            FROM job_events
            WHERE job_id = $1 AND seq = $2
            "#,
        )
        .bind(job_id.to_string())
        .bind(seq as i64)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| BurlError::Store(format!("postgres get_event failed: {e}")))?;

        row.map(pg_row_to_event).transpose()
    }

    pub async fn list_events_after(
        &self,
        job_id: Uuid,
        after_seq: u64,
        limit: u32,
    ) -> Result<Vec<JobEvent>> {
        let rows = sqlx::query(
            r#"
            SELECT job_id, seq, ts, payload
            FROM job_events
            WHERE job_id = $1 AND seq > $2
            ORDER BY seq ASC
            LIMIT $3
            "#,
        )
        .bind(job_id.to_string())
        .bind(after_seq as i64)
        .bind(limit as i64)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| BurlError::Store(format!("postgres list_events_after failed: {e}")))?;

        rows.into_iter().map(pg_row_to_event).collect()
    }

    pub async fn mark_interrupted_jobs(&self, keep_active_ids: &[Uuid]) -> Result<Vec<Job>> {
        self.mark_interrupted_jobs_with_options(
            keep_active_ids,
            None,
            "Server restarted before job completed",
        )
        .await
    }

    pub async fn mark_interrupted_jobs_with_options(
        &self,
        keep_active_ids: &[Uuid],
        min_age_secs: Option<i64>,
        message: &str,
    ) -> Result<Vec<Job>> {
        let now = Utc::now();
        let jobs = self.list_jobs().await?;
        let mut updated = Vec::new();
        for job in jobs {
            if !job.status.is_active() || keep_active_ids.contains(&job.id) {
                continue;
            }
            if let Some(min_age) = min_age_secs {
                let ref_ts = job.started_at.unwrap_or(job.created_at);
                if (now - ref_ts).num_seconds() < min_age {
                    continue;
                }
            }
            let msg = message.to_string();
            let _ = self
                .append_event(
                    job.id,
                    EventPayload::SystemNotice {
                        level: NoticeLevel::Warn,
                        message: msg.clone(),
                    },
                )
                .await;
            let _ = self
                .append_event(
                    job.id,
                    EventPayload::StatusChanged {
                        from: Some(job.status),
                        to: JobStatus::Failed,
                        message: Some(msg.clone()),
                    },
                )
                .await;
            let finished = self
                .update_job_status(
                    job.id,
                    JobStatus::Failed,
                    None,
                    Some(Utc::now()),
                    None,
                    Some(&msg),
                )
                .await?;
            updated.push(finished);
        }
        Ok(updated)
    }

    pub async fn upsert_setting(
        &self,
        namespace: &str,
        key: &str,
        value_json: &str,
    ) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            r#"
            INSERT INTO settings_records (namespace, record_key, value_json, updated_at)
            VALUES ($1, $2, $3, $4)
            ON CONFLICT (namespace, record_key)
            DO UPDATE SET value_json = EXCLUDED.value_json, updated_at = EXCLUDED.updated_at
            "#,
        )
        .bind(namespace)
        .bind(key)
        .bind(value_json)
        .bind(now)
        .execute(&self.pool)
        .await
        .map_err(|e| BurlError::Store(format!("pg upsert_setting failed: {e}")))?;
        Ok(())
    }

    pub async fn get_setting(&self, namespace: &str, key: &str) -> Result<Option<String>> {
        let row = sqlx::query(
            "SELECT value_json FROM settings_records WHERE namespace = $1 AND record_key = $2",
        )
        .bind(namespace)
        .bind(key)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| BurlError::Store(format!("pg get_setting failed: {e}")))?;
        Ok(row.map(|r| r.get("value_json")))
    }

    pub async fn list_settings(&self, namespace: &str) -> Result<Vec<(String, String)>> {
        let rows = sqlx::query(
            "SELECT record_key, value_json FROM settings_records WHERE namespace = $1 ORDER BY record_key ASC",
        )
        .bind(namespace)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| BurlError::Store(format!("pg list_settings failed: {e}")))?;
        Ok(rows
            .into_iter()
            .map(|r| (r.get("record_key"), r.get("value_json")))
            .collect())
    }

    pub async fn delete_setting(&self, namespace: &str, key: &str) -> Result<bool> {
        let res = sqlx::query(
            "DELETE FROM settings_records WHERE namespace = $1 AND record_key = $2",
        )
        .bind(namespace)
        .bind(key)
        .execute(&self.pool)
        .await
        .map_err(|e| BurlError::Store(format!("pg delete_setting failed: {e}")))?;
        Ok(res.rows_affected() > 0)
    }
    pub async fn append_command_run(&self, entry: NewCommandRun) -> Result<JobCommandRun> {
        crate::audit::pg_append_command_run(&self.pool, entry).await
    }

    pub async fn append_file_change(&self, entry: NewFileChange) -> Result<JobFileChange> {
        crate::audit::pg_append_file_change(&self.pool, entry).await
    }

    pub async fn list_command_runs(&self, filter: &AuditQueryFilter) -> Result<Vec<JobCommandRun>> {
        crate::audit::pg_list_command_runs(&self.pool, filter).await
    }

    pub async fn list_file_changes(&self, filter: &AuditQueryFilter) -> Result<Vec<JobFileChange>> {
        crate::audit::pg_list_file_changes(&self.pool, filter).await
    }

    pub async fn get_job_audit(&self, job_id: Uuid) -> Result<JobAuditSummary> {
        crate::audit::pg_get_job_audit(&self.pool, job_id).await
    }

    pub async fn prune_audit_records_before(&self, cutoff: DateTime<Utc>) -> Result<u64> {
        crate::audit::pg_prune_audit_records_before(&self.pool, cutoff).await
    }

    pub async fn create_user(&self, user: &User) -> Result<()> {
        crate::identity::pg_create_user(&self.pool, user).await
    }
    pub async fn get_user(&self, id: Uuid) -> Result<Option<User>> {
        crate::identity::pg_get_user(&self.pool, id).await
    }
    pub async fn get_user_by_username(&self, username: &str) -> Result<Option<User>> {
        crate::identity::pg_get_user_by_username(&self.pool, username).await
    }
    pub async fn get_user_by_oidc(&self, issuer: &str, subject: &str) -> Result<Option<User>> {
        crate::identity::pg_get_user_by_oidc(&self.pool, issuer, subject).await
    }
    pub async fn list_users(&self) -> Result<Vec<User>> {
        crate::identity::pg_list_users(&self.pool).await
    }
    pub async fn update_user_role_and_status(
        &self,
        id: Uuid,
        role: Option<Role>,
        disabled: Option<bool>,
    ) -> Result<User> {
        crate::identity::pg_update_user_role_and_status(&self.pool, id, role, disabled).await
    }
    #[allow(clippy::too_many_arguments)]
    pub async fn upsert_oidc_user(
        &self,
        issuer: &str,
        subject: &str,
        preferred_username: &str,
        display_name: &str,
        email: Option<&str>,
        avatar_url: Option<&str>,
        mapped_role: Option<Role>,
        default_role: Role,
    ) -> Result<User> {
        crate::identity::pg_upsert_oidc_user(
            &self.pool, issuer, subject, preferred_username, display_name, email, avatar_url,
            mapped_role, default_role,
        )
        .await
    }
    pub async fn ensure_local_user(
        &self,
        username: &str,
        display_name: &str,
        email: Option<&str>,
        default_role: Role,
    ) -> Result<User> {
        crate::identity::pg_ensure_local_user(&self.pool, username, display_name, email, default_role).await
    }
    pub async fn create_session(&self, session: &SessionRecord) -> Result<()> {
        crate::identity::pg_create_session(&self.pool, session).await
    }
    pub async fn resolve_session_by_hash(&self, token_hash: &str) -> Result<Option<(SessionRecord, User)>> {
        crate::identity::pg_resolve_session_by_hash(&self.pool, token_hash).await
    }
    pub async fn delete_session_by_hash(&self, token_hash: &str) -> Result<bool> {
        crate::identity::pg_delete_session_by_hash(&self.pool, token_hash).await
    }
    pub async fn delete_user_sessions(&self, user_id: Uuid) -> Result<u64> {
        crate::identity::pg_delete_user_sessions(&self.pool, user_id).await
    }
    pub async fn prune_expired_sessions(&self, now: DateTime<Utc>) -> Result<u64> {
        crate::identity::pg_prune_expired_sessions(&self.pool, now).await
    }
    #[allow(clippy::too_many_arguments)]
    pub async fn create_api_token(
        &self,
        id: Uuid,
        user_id: Uuid,
        name: &str,
        token_prefix: &str,
        token_hash: &str,
        scopes: &[String],
        expires_at: Option<DateTime<Utc>>,
    ) -> Result<ApiTokenPublic> {
        crate::identity::pg_create_api_token(&self.pool, id, user_id, name, token_prefix, token_hash, scopes, expires_at).await
    }
    pub async fn list_user_api_tokens(&self, user_id: Uuid) -> Result<Vec<ApiTokenPublic>> {
        crate::identity::pg_list_user_api_tokens(&self.pool, user_id).await
    }
    pub async fn resolve_api_token_by_hash(&self, token_hash: &str) -> Result<Option<(ApiTokenPublic, User)>> {
        crate::identity::pg_resolve_api_token_by_hash(&self.pool, token_hash).await
    }
    pub async fn revoke_api_token(&self, token_id: Uuid, owner_filter: Option<Uuid>) -> Result<bool> {
        crate::identity::pg_revoke_api_token(&self.pool, token_id, owner_filter).await
    }
    pub async fn append_audit_event(&self, entry: NewControlPlaneAuditEvent) -> Result<ControlPlaneAuditEvent> {
        crate::identity::pg_append_audit_event(&self.pool, entry).await
    }
    pub async fn list_audit_events(
        &self,
        action: Option<&str>,
        actor: Option<&str>,
        limit: i64,
    ) -> Result<Vec<ControlPlaneAuditEvent>> {
        crate::identity::pg_list_audit_events(&self.pool, action, actor, limit).await
    }
    pub async fn list_user_templates(&self, user_id: Uuid) -> Result<Vec<UserJobTemplate>> {
        crate::identity::pg_list_user_templates(&self.pool, user_id).await
    }
    pub async fn upsert_user_template(&self, tpl: &UserJobTemplate) -> Result<UserJobTemplate> {
        crate::identity::pg_upsert_user_template(&self.pool, tpl).await
    }
    pub async fn delete_user_template(&self, user_id: Uuid, template_id: &str) -> Result<bool> {
        crate::identity::pg_delete_user_template(&self.pool, user_id, template_id).await
    }
}

fn parse_dt(raw: &str) -> Result<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(raw)
        .map(|dt| dt.with_timezone(&Utc))
        .map_err(|e| BurlError::Store(format!("invalid timestamp '{raw}': {e}")))
}

fn pg_row_to_job(row: PgRow) -> Result<Job> {
    let id_str: String = row.get("id");
    let agent_str: String = row.get("agent");
    let status_str: String = row.get("status");
    let created_str: String = row.get("created_at");
    let started_str: Option<String> = row.get("started_at");
    let finished_str: Option<String> = row.get("finished_at");
    let last_seq: i64 = row.get("last_seq");
    let turns: i32 = row.get("turns");
    let input_tokens: i64 = row.get("input_tokens");
    let output_tokens: i64 = row.get("output_tokens");
    let has_checkpoint: bool = row.get("has_checkpoint");
    let require_approval: bool = row.get("require_approval");
    let max_turns: Option<i32> = row.get("max_turns");

    Ok(Job {
        id: Uuid::parse_str(&id_str)
            .map_err(|e| BurlError::Store(format!("invalid job uuid '{id_str}': {e}")))?,
        title: row.get("title"),
        prompt: row.get("prompt"),
        agent: AgentKind::from_str(&agent_str).map_err(BurlError::Store)?,
        repo_path: row.get("repo_path"),
        base_branch: row.get("base_branch"),
        worktree_branch: row.get("worktree_branch"),
        workspace_path: row.get("workspace_path"),
        command_override: row.get("command_override"),
        model: row.get("model"),
        status: JobStatus::from_str(&status_str).map_err(BurlError::Store)?,
        exit_code: row.get("exit_code"),
        error_message: row.get("error_message"),
        created_at: parse_dt(&created_str)?,
        started_at: started_str.as_deref().map(parse_dt).transpose()?,
        finished_at: finished_str.as_deref().map(parse_dt).transpose()?,
        last_seq: last_seq.max(0) as u64,
        turns: turns.max(0) as u32,
        input_tokens: input_tokens.max(0) as u64,
        output_tokens: output_tokens.max(0) as u64,
        estimated_cost_usd: row.get("estimated_cost_usd"),
        has_checkpoint,
        require_approval,
        max_turns: max_turns.and_then(|v| u32::try_from(v).ok()),
        max_cost_usd: row.get("max_cost_usd"),
        created_by: row
            .try_get::<Option<String>, _>("created_by")
            .ok()
            .flatten()
            .and_then(|s| Uuid::parse_str(&s).ok()),
        created_by_name: row
            .try_get::<Option<String>, _>("created_by_name")
            .ok()
            .flatten(),
        visibility: row
            .try_get::<String, _>("visibility")
            .ok()
            .and_then(|s| JobVisibility::from_str(&s).ok())
            .unwrap_or_default(),
    })
}

fn pg_row_to_event(row: PgRow) -> Result<JobEvent> {
    let job_id_str: String = row.get("job_id");
    let seq: i64 = row.get("seq");
    let ts_str: String = row.get("ts");
    let payload_str: String = row.get("payload");

    let payload: EventPayload = serde_json::from_str(&payload_str)
        .map_err(|e| BurlError::Store(format!("invalid event payload json: {e}")))?;

    Ok(JobEvent {
        job_id: Uuid::parse_str(&job_id_str)
            .map_err(|e| BurlError::Store(format!("invalid event job_id '{job_id_str}': {e}")))?,
        seq: seq.max(0) as u64,
        ts: parse_dt(&ts_str)?,
        payload,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_and_parses_compact_pg_notifications() {
        let origin = Uuid::new_v4();
        let job_id = Uuid::new_v4();

        let ev_payload = encode_job_event_notify(origin, job_id, 42).unwrap();
        assert!(
            ev_payload.len() < 256,
            "notify payload must stay compact: {ev_payload}"
        );
        let parsed = parse_pg_notification(PG_CHANNEL_JOB_EVENTS, &ev_payload).unwrap();
        assert_eq!(
            parsed,
            StoreNotification::JobEvent {
                origin,
                job_id,
                seq: 42
            }
        );

        let dash_payload =
            encode_dashboard_notify(origin, DashboardNotifyKind::JobUpdated, job_id).unwrap();
        assert!(dash_payload.len() < 256);
        let parsed_dash = parse_pg_notification(PG_CHANNEL_DASHBOARD, &dash_payload).unwrap();
        assert_eq!(
            parsed_dash,
            StoreNotification::Dashboard {
                origin,
                kind: DashboardNotifyKind::JobUpdated,
                job_id,
            }
        );

        let ctrl_cmd = ControlCommand::ResolveApproval {
            job_id,
            request_id: "req-1".to_string(),
            approved: true,
            note: Some("Looks safe".to_string()),
            actor_id: None,
            actor_name: None,
        };
        let ctrl_payload = encode_control_notify(origin, &ctrl_cmd).unwrap();
        let parsed_ctrl = parse_pg_notification(PG_CHANNEL_CONTROL, &ctrl_payload).unwrap();
        assert_eq!(
            parsed_ctrl,
            StoreNotification::Control {
                origin,
                command: ctrl_cmd,
            }
        );

        let steer_cmd = ControlCommand::Steer {
            job_id,
            message: "Focus on unit tests".to_string(),
            actor_id: None,
            actor_name: None,
        };
        let steer_payload = encode_control_notify(origin, &steer_cmd).unwrap();
        assert_eq!(
            parse_pg_notification(PG_CHANNEL_CONTROL, &steer_payload),
            Some(StoreNotification::Control {
                origin,
                command: steer_cmd,
            })
        );

        // Oversized control notification is rejected safely before PG 8KB limit
        let huge_steer = ControlCommand::Steer {
            job_id,
            message: "x".repeat(MAX_PG_NOTIFY_BYTES + 100),
            actor_id: None,
            actor_name: None,
        };
        assert!(encode_control_notify(origin, &huge_steer).is_err());

        assert!(parse_pg_notification("unknown_channel", &ev_payload).is_none());
        assert!(parse_pg_notification(PG_CHANNEL_JOB_EVENTS, "not-json").is_none());
    }
}
