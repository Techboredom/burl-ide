use crate::migrations::{self, AppliedMigration};
use crate::{parse_uuid, NewTurnCheckpoint, build_metrics_snapshot, parse_dt, StoreMetricsSnapshot};
use burl_core::{
    TurnCheckpointInfo,
    AgentKind, BurlError, EventPayload, Job, JobEvent, JobStatus, JobVisibility, Result,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::postgres::{PgListener, PgPoolOptions, PgRow};
use sqlx::{PgPool, Row};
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
    /// Broadcasts that `job_limits` was updated so all replicas reload and apply live caps.
    JobLimitsUpdated,
    /// Broadcasts that a compute node's configuration (tags/queues/users/draining) changed.
    RunnerNodeUpdated {
        node_id: Uuid,
    },
    /// Broadcasts that a compute node was deleted/revoked so whichever replica holds its WS disconnects it.
    RunnerNodeDeleted {
        node_id: Uuid,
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
                            tokio::select! {
                    _ = tx.closed() => return,
                    _ = tokio::time::sleep(Duration::from_millis(backoff_ms)) => {}
                }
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
                            let recv_res = tokio::select! {
                                _ = tx.closed() => return,
                                res = listener.recv() => res,
                            };
                            match recv_res {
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
        let runner_tags_json =
            serde_json::to_string(&job.runner_tags).unwrap_or_else(|_| "[]".into());
        sqlx::query(
            r#"
            INSERT INTO jobs (
                id, title, prompt, agent, repo_path, base_branch,
                worktree_branch, workspace_path, command_override, model,
                status, exit_code, error_message, created_at, started_at,
                finished_at, last_seq, turns, input_tokens, output_tokens,
                estimated_cost_usd, require_approval, max_turns, max_cost_usd, thinking_token_budget,
                orchestrator_model, orchestrator_thinking_token_budget,
                system_prompt, system_prompt_replace,
                created_by, created_by_name, visibility, runtime_plugin_id, comparison_id,
                project_id, task_id, runner_tags_json, queue, assigned_node_id, assigned_node_name,
                auto_spawn_jobs, auto_spawn_max_depth, auto_spawn_max_children, parent_job_id, spawn_depth,
                applied_to_project_at, applied_commit_sha
            ) VALUES (
                $1, $2, $3, $4, $5, $6,
                $7, $8, $9, $10,
                $11, $12, $13, $14, $15,
                $16, $17, $18, $19, $20,
                $21, $22, $23, $24, $25,
                $26, $27, $28, $29, $30,
                $31, $32, $33, $34, $35, $36, $37, $38, $39, $40,
                $41, $42, $43, $44, $45, $46, $47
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
        .bind(job.thinking_token_budget.map(|v| v as i32))
        .bind(&job.orchestrator_model)
        .bind(job.orchestrator_thinking_token_budget.map(|v| v as i32))
        .bind(&job.system_prompt)
        .bind(job.system_prompt_replace)
        .bind(job.created_by.map(|u| u.to_string()))
        .bind(&job.created_by_name)
        .bind(job.visibility.as_str())
        .bind(&job.runtime_plugin_id)
        .bind(job.comparison_id.map(|u| u.to_string()))
        .bind(job.project_id.map(|u| u.to_string()))
        .bind(job.task_id.map(|u| u.to_string()))
        .bind(&runner_tags_json)
        .bind(&job.queue)
        .bind(job.assigned_node_id.map(|u| u.to_string()))
        .bind(&job.assigned_node_name)
        .bind(job.auto_spawn_jobs)
        .bind(job.auto_spawn_max_depth.map(|v| v as i32))
        .bind(job.auto_spawn_max_children.map(|v| v as i32))
        .bind(job.parent_job_id.map(|u| u.to_string()))
        .bind(job.spawn_depth as i32)
        .bind(job.applied_to_project_at.map(|t| t.to_rfc3339()))
        .bind(&job.applied_commit_sha)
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
                require_approval, max_turns, max_cost_usd, thinking_token_budget,
                orchestrator_model, orchestrator_thinking_token_budget,
                system_prompt, system_prompt_replace,
                created_by, created_by_name, visibility, runtime_plugin_id, comparison_id,
                project_id, task_id, runner_tags_json, queue, assigned_node_id, assigned_node_name,
                auto_spawn_jobs, auto_spawn_max_depth, auto_spawn_max_children, parent_job_id, spawn_depth,
                applied_to_project_at, applied_commit_sha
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
                require_approval, max_turns, max_cost_usd, thinking_token_budget,
                orchestrator_model, orchestrator_thinking_token_budget,
                system_prompt, system_prompt_replace,
                created_by, created_by_name, visibility, runtime_plugin_id, comparison_id,
                project_id, task_id, runner_tags_json, queue, assigned_node_id, assigned_node_name,
                auto_spawn_jobs, auto_spawn_max_depth, auto_spawn_max_children, parent_job_id, spawn_depth,
                applied_to_project_at, applied_commit_sha
            FROM jobs
            ORDER BY created_at DESC
            "#,
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|e| BurlError::Store(format!("postgres list_jobs failed: {e}")))?;

        rows.into_iter().map(pg_row_to_job).collect()
    }

    pub async fn list_jobs_for_comparison(&self, comparison_id: Uuid) -> Result<Vec<Job>> {
        let rows = sqlx::query(
            r#"
            SELECT
                id, title, prompt, agent, repo_path, base_branch,
                worktree_branch, workspace_path, command_override, model,
                status, exit_code, error_message, created_at, started_at,
                finished_at, last_seq, turns, input_tokens, output_tokens,
                estimated_cost_usd, (checkpoint_json IS NOT NULL) AS has_checkpoint,
                require_approval, max_turns, max_cost_usd, thinking_token_budget,
                orchestrator_model, orchestrator_thinking_token_budget,
                system_prompt, system_prompt_replace,
                created_by, created_by_name, visibility, runtime_plugin_id, comparison_id,
                project_id, task_id, runner_tags_json, queue, assigned_node_id, assigned_node_name,
                auto_spawn_jobs, auto_spawn_max_depth, auto_spawn_max_children, parent_job_id, spawn_depth,
                applied_to_project_at, applied_commit_sha
            FROM jobs
            WHERE comparison_id = $1
            ORDER BY created_at ASC
            "#,
        )
        .bind(comparison_id.to_string())
        .fetch_all(&self.pool)
        .await
        .map_err(|e| BurlError::Store(format!("postgres list_jobs_for_comparison failed: {e}")))?;

        rows.into_iter().map(pg_row_to_job).collect()
    }

    pub async fn list_jobs_for_project(&self, project_id: Uuid) -> Result<Vec<Job>> {
        let rows = sqlx::query(
            r#"
            SELECT
                id, title, prompt, agent, repo_path, base_branch,
                worktree_branch, workspace_path, command_override, model,
                status, exit_code, error_message, created_at, started_at,
                finished_at, last_seq, turns, input_tokens, output_tokens,
                estimated_cost_usd, (checkpoint_json IS NOT NULL) AS has_checkpoint,
                require_approval, max_turns, max_cost_usd, thinking_token_budget,
                orchestrator_model, orchestrator_thinking_token_budget,
                system_prompt, system_prompt_replace,
                created_by, created_by_name, visibility, runtime_plugin_id, comparison_id,
                project_id, task_id, runner_tags_json, queue, assigned_node_id, assigned_node_name,
                auto_spawn_jobs, auto_spawn_max_depth, auto_spawn_max_children, parent_job_id, spawn_depth,
                applied_to_project_at, applied_commit_sha
            FROM jobs
            WHERE project_id = $1
            ORDER BY created_at DESC
            "#,
        )
        .bind(project_id.to_string())
        .fetch_all(&self.pool)
        .await
        .map_err(|e| BurlError::Store(format!("postgres list_jobs_for_project failed: {e}")))?;

        rows.into_iter().map(pg_row_to_job).collect()
    }

    pub async fn list_jobs_for_task(&self, task_id: Uuid) -> Result<Vec<Job>> {
        let rows = sqlx::query(
            r#"
            SELECT
                id, title, prompt, agent, repo_path, base_branch,
                worktree_branch, workspace_path, command_override, model,
                status, exit_code, error_message, created_at, started_at,
                finished_at, last_seq, turns, input_tokens, output_tokens,
                estimated_cost_usd, (checkpoint_json IS NOT NULL) AS has_checkpoint,
                require_approval, max_turns, max_cost_usd, thinking_token_budget,
                orchestrator_model, orchestrator_thinking_token_budget,
                system_prompt, system_prompt_replace,
                created_by, created_by_name, visibility, runtime_plugin_id, comparison_id,
                project_id, task_id, runner_tags_json, queue, assigned_node_id, assigned_node_name,
                auto_spawn_jobs, auto_spawn_max_depth, auto_spawn_max_children, parent_job_id, spawn_depth,
                applied_to_project_at, applied_commit_sha
            FROM jobs
            WHERE task_id = $1
            ORDER BY created_at DESC
            "#,
        )
        .bind(task_id.to_string())
        .fetch_all(&self.pool)
        .await
        .map_err(|e| BurlError::Store(format!("postgres list_jobs_for_task failed: {e}")))?;

        rows.into_iter().map(pg_row_to_job).collect()
    }

    pub async fn count_child_jobs(&self, parent_job_id: Uuid) -> Result<u64> {
        let count: i64 =
            sqlx::query_scalar("SELECT COUNT(*)::BIGINT FROM jobs WHERE parent_job_id = $1")
                .bind(parent_job_id.to_string())
                .fetch_one(&self.pool)
                .await
                .map_err(|e| BurlError::Store(format!("postgres count_child_jobs failed: {e}")))?;
        Ok(count.max(0) as u64)
    }

    pub async fn list_child_jobs(&self, parent_job_id: Uuid) -> Result<Vec<Job>> {
        let rows = sqlx::query(
            r#"
            SELECT
                id, title, prompt, agent, repo_path, base_branch,
                worktree_branch, workspace_path, command_override, model,
                status, exit_code, error_message, created_at, started_at,
                finished_at, last_seq, turns, input_tokens, output_tokens,
                estimated_cost_usd, (checkpoint_json IS NOT NULL) AS has_checkpoint,
                require_approval, max_turns, max_cost_usd, thinking_token_budget,
                orchestrator_model, orchestrator_thinking_token_budget,
                system_prompt, system_prompt_replace,
                created_by, created_by_name, visibility, runtime_plugin_id, comparison_id,
                project_id, task_id, runner_tags_json, queue, assigned_node_id, assigned_node_name,
                auto_spawn_jobs, auto_spawn_max_depth, auto_spawn_max_children, parent_job_id, spawn_depth,
                applied_to_project_at, applied_commit_sha
            FROM jobs
            WHERE parent_job_id = $1
            ORDER BY created_at ASC
            "#,
        )
        .bind(parent_job_id.to_string())
        .fetch_all(&self.pool)
        .await
        .map_err(|e| BurlError::Store(format!("postgres list_child_jobs failed: {e}")))?;

        rows.into_iter().map(pg_row_to_job).collect()
    }

    pub async fn mark_job_applied_to_project(
        &self,
        job_id: Uuid,
        applied_at: DateTime<Utc>,
        commit_sha: Option<&str>,
    ) -> Result<Option<Job>> {
        sqlx::query(
            "UPDATE jobs SET applied_to_project_at = $2, applied_commit_sha = $3 WHERE id = $1",
        )
        .bind(job_id.to_string())
        .bind(applied_at.to_rfc3339())
        .bind(commit_sha)
        .execute(&self.pool)
        .await
        .map_err(|e| BurlError::Store(format!("postgres mark_job_applied_to_project failed: {e}")))?;
        let updated = self.get_job(job_id).await?;
        if updated.is_some() {
            self.notify_dashboard(DashboardNotifyKind::JobUpdated, job_id)
                .await;
        }
        Ok(updated)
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

        Ok(build_metrics_snapshot(rows.into_iter().map(|row| {
            (
                row.get::<String, _>("status"),
                row.get::<i64, _>("cnt"),
                row.get::<i64, _>("sum_in"),
                row.get::<i64, _>("sum_out"),
                row.get::<f64, _>("sum_cost"),
            )
        })))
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

    pub async fn reset_job_telemetry(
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
            SET turns = $2,
                input_tokens = $3,
                output_tokens = $4,
                estimated_cost_usd = $5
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
        .map_err(|e| BurlError::Store(format!("postgres reset_job_telemetry failed: {e}")))?;

        self.notify_dashboard(DashboardNotifyKind::JobUpdated, job_id)
            .await;
        self.get_job(job_id)
            .await?
            .ok_or(BurlError::JobNotFound(job_id))
    }

    pub async fn transition_terminal_job_to_queued(&self, job_id: Uuid) -> Result<Option<Job>> {
        let res = sqlx::query(
            r#"
            UPDATE jobs
            SET status = 'queued',
                finished_at = NULL,
                exit_code = NULL,
                error_message = NULL
            WHERE id = $1 AND status IN ('succeeded', 'failed', 'cancelled')
            "#,
        )
        .bind(job_id.to_string())
        .execute(&self.pool)
        .await
        .map_err(|e| BurlError::Store(format!("postgres transition_terminal_job_to_queued failed: {e}")))?;

        if res.rows_affected() == 0 {
            return Ok(None);
        }
        self.notify_dashboard(DashboardNotifyKind::JobUpdated, job_id)
            .await;
        self.get_job(job_id).await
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

    pub async fn save_turn_checkpoint(&self, cp: &NewTurnCheckpoint<'_>) -> Result<()> {
        sqlx::query(
            r#"
            INSERT INTO job_turn_checkpoints (
                job_id, turn, checkpoint_json, git_head_sha, git_tree_sha,
                input_tokens, output_tokens, estimated_cost_usd, summary, created_at
            ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
            ON CONFLICT (job_id, turn) DO UPDATE SET
                checkpoint_json = EXCLUDED.checkpoint_json,
                git_head_sha = COALESCE(EXCLUDED.git_head_sha, job_turn_checkpoints.git_head_sha),
                git_tree_sha = COALESCE(EXCLUDED.git_tree_sha, job_turn_checkpoints.git_tree_sha),
                input_tokens = EXCLUDED.input_tokens,
                output_tokens = EXCLUDED.output_tokens,
                estimated_cost_usd = EXCLUDED.estimated_cost_usd,
                summary = EXCLUDED.summary,
                created_at = EXCLUDED.created_at
            "#,
        )
        .bind(cp.job_id.to_string())
        .bind(cp.turn as i32)
        .bind(cp.checkpoint_json)
        .bind(cp.git_head_sha)
        .bind(cp.git_tree_sha)
        .bind(cp.input_tokens as i64)
        .bind(cp.output_tokens as i64)
        .bind(cp.estimated_cost_usd)
        .bind(cp.summary)
        .bind(Utc::now().to_rfc3339())
        .execute(&self.pool)
        .await
        .map_err(|e| BurlError::Store(format!("postgres save_turn_checkpoint failed: {e}")))?;
        Ok(())
    }

    pub async fn list_turn_checkpoints(&self, job_id: Uuid) -> Result<Vec<TurnCheckpointInfo>> {
        let rows = sqlx::query(
            r#"
            SELECT
                job_id, turn, git_head_sha, git_tree_sha,
                input_tokens, output_tokens, estimated_cost_usd, summary, created_at
            FROM job_turn_checkpoints
            WHERE job_id = $1
            ORDER BY turn ASC
            "#,
        )
        .bind(job_id.to_string())
        .fetch_all(&self.pool)
        .await
        .map_err(|e| BurlError::Store(format!("postgres list_turn_checkpoints failed: {e}")))?;

        rows.into_iter().map(pg_row_to_turn_checkpoint).collect()
    }

    pub async fn get_turn_checkpoint(
        &self,
        job_id: Uuid,
        turn: u32,
    ) -> Result<Option<(TurnCheckpointInfo, String)>> {
        let row = sqlx::query(
            r#"
            SELECT
                job_id, turn, checkpoint_json, git_head_sha, git_tree_sha,
                input_tokens, output_tokens, estimated_cost_usd, summary, created_at
            FROM job_turn_checkpoints
            WHERE job_id = $1 AND turn = $2
            "#,
        )
        .bind(job_id.to_string())
        .bind(turn as i32)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| BurlError::Store(format!("postgres get_turn_checkpoint failed: {e}")))?;

        match row {
            Some(r) => {
                let cp_json: String = r.get("checkpoint_json");
                let info = pg_row_to_turn_checkpoint(r)?;
                Ok(Some((info, cp_json)))
            }
            None => Ok(None),
        }
    }

    pub async fn truncate_turn_checkpoints_after(&self, job_id: Uuid, turn: u32) -> Result<u64> {
        let res = sqlx::query(
            "DELETE FROM job_turn_checkpoints WHERE job_id = $1 AND turn > $2",
        )
        .bind(job_id.to_string())
        .bind(turn as i32)
        .execute(&self.pool)
        .await
        .map_err(|e| {
            BurlError::Store(format!("postgres truncate_turn_checkpoints_after failed: {e}"))
        })?;
        Ok(res.rows_affected())
    }

    pub async fn prune_turn_checkpoints(&self, job_id: Uuid, keep_latest: u32) -> Result<u64> {
        let res = sqlx::query(
            r#"
            DELETE FROM job_turn_checkpoints
            WHERE job_id = $1
              AND turn > 1
              AND turn NOT IN (
                  SELECT turn FROM job_turn_checkpoints
                  WHERE job_id = $1
                  ORDER BY turn DESC
                  LIMIT $2
              )
            "#,
        )
        .bind(job_id.to_string())
        .bind(keep_latest as i64)
        .execute(&self.pool)
        .await
        .map_err(|e| BurlError::Store(format!("postgres prune_turn_checkpoints failed: {e}")))?;
        Ok(res.rows_affected())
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
    let thinking_token_budget: Option<i32> = row
        .try_get::<Option<i32>, _>("thinking_token_budget")
        .ok()
        .flatten();
    let orchestrator_model: Option<String> = row
        .try_get::<Option<String>, _>("orchestrator_model")
        .ok()
        .flatten();
    let orchestrator_thinking_token_budget: Option<i32> = row
        .try_get::<Option<i32>, _>("orchestrator_thinking_token_budget")
        .ok()
        .flatten();
    let system_prompt: Option<String> = row
        .try_get::<Option<String>, _>("system_prompt")
        .ok()
        .flatten();
    let system_prompt_replace: bool = row
        .try_get::<bool, _>("system_prompt_replace")
        .unwrap_or(false);
    let auto_spawn_jobs: bool = row
        .try_get::<bool, _>("auto_spawn_jobs")
        .unwrap_or(false);
    let auto_spawn_max_depth: Option<i32> = row
        .try_get::<Option<i32>, _>("auto_spawn_max_depth")
        .ok()
        .flatten();
    let auto_spawn_max_children: Option<i32> = row
        .try_get::<Option<i32>, _>("auto_spawn_max_children")
        .ok()
        .flatten();
    let parent_job_id = row
        .try_get::<Option<String>, _>("parent_job_id")
        .ok()
        .flatten()
        .and_then(|s| Uuid::parse_str(s.trim()).ok());
    let spawn_depth: i32 = row.try_get::<i32, _>("spawn_depth").unwrap_or(0);
    let applied_to_project_at = row
        .try_get::<Option<String>, _>("applied_to_project_at")
        .ok()
        .flatten()
        .as_deref()
        .map(parse_dt)
        .transpose()?;
    let applied_commit_sha: Option<String> = row
        .try_get::<Option<String>, _>("applied_commit_sha")
        .ok()
        .flatten();

    Ok(Job {
        id: Uuid::parse_str(&id_str)
            .map_err(|e| BurlError::Store(format!("invalid job uuid '{id_str}': {e}")))?,
        title: row.get("title"),
        prompt: row.get("prompt"),
        agent: AgentKind::from_str(&agent_str).map_err(BurlError::Store)?,
        runtime_plugin_id: row
            .try_get::<Option<String>, _>("runtime_plugin_id")
            .ok()
            .flatten(),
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
        thinking_token_budget: thinking_token_budget.and_then(|v| u32::try_from(v).ok()),
        orchestrator_model,
        orchestrator_thinking_token_budget: orchestrator_thinking_token_budget
            .and_then(|v| u32::try_from(v).ok()),
        system_prompt,
        system_prompt_replace,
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
        comparison_id: row
            .try_get::<Option<String>, _>("comparison_id")
            .ok()
            .flatten()
            .and_then(|s| Uuid::parse_str(s.trim()).ok()),
        project_id: row
            .try_get::<Option<String>, _>("project_id")
            .ok()
            .flatten()
            .and_then(|s| Uuid::parse_str(s.trim()).ok()),
        task_id: row
            .try_get::<Option<String>, _>("task_id")
            .ok()
            .flatten()
            .and_then(|s| Uuid::parse_str(s.trim()).ok()),
        runner_tags: row
            .try_get::<String, _>("runner_tags_json")
            .ok()
            .and_then(|s| serde_json::from_str::<Vec<String>>(&s).ok())
            .unwrap_or_default(),
        queue: row.try_get::<Option<String>, _>("queue").ok().flatten(),
        assigned_node_id: row
            .try_get::<Option<String>, _>("assigned_node_id")
            .ok()
            .flatten()
            .and_then(|s| Uuid::parse_str(s.trim()).ok()),
        assigned_node_name: row
            .try_get::<Option<String>, _>("assigned_node_name")
            .ok()
            .flatten(),
        auto_spawn_jobs,
        auto_spawn_max_depth: auto_spawn_max_depth.and_then(|v| u32::try_from(v).ok()),
        auto_spawn_max_children: auto_spawn_max_children.and_then(|v| u32::try_from(v).ok()),
        parent_job_id,
        spawn_depth: spawn_depth.max(0) as u32,
        applied_to_project_at,
        applied_commit_sha,
    })
}

fn pg_row_to_turn_checkpoint(row: PgRow) -> Result<TurnCheckpointInfo> {
    let job_id_str: String = row.get("job_id");
    let turn: i32 = row.get("turn");
    let input_tokens: i64 = row.get("input_tokens");
    let output_tokens: i64 = row.get("output_tokens");
    let created_str: String = row.get("created_at");
    Ok(TurnCheckpointInfo {
        job_id: parse_uuid(&job_id_str, "turn_checkpoint.job_id")?,
        turn: turn.max(0) as u32,
        git_head_sha: row.get("git_head_sha"),
        git_tree_sha: row.get("git_tree_sha"),
        input_tokens: input_tokens.max(0) as u64,
        output_tokens: output_tokens.max(0) as u64,
        estimated_cost_usd: row.get("estimated_cost_usd"),
        summary: row.get("summary"),
        created_at: parse_dt(&created_str)?,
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
