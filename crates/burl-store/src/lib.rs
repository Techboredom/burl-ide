mod analytics;
mod audit;
mod comparisons;
mod identity;
mod migrations;
mod nodes;
mod pipelines;
mod postgres;
mod projects;

pub use analytics::UsageAnalyticsFilter;
pub use migrations::{AppliedMigration, LATEST_SCHEMA_VERSION};
pub use postgres::{ControlCommand, DashboardNotifyKind, PostgresStore, StoreNotification};

use burl_core::{
    verify_job_audit_chain, AgentKind, ApiTokenPublic, AuditQueryFilter, BurlError,
    ControlPlaneAuditEvent, EventPayload, Job, JobAuditSummary, JobCommandRun, JobComparison,
    JobEvent,
    JobFileChange, JobStatus, JobVisibility, NewCommandRun, NewControlPlaneAuditEvent,
    NewFileChange, NoticeLevel, Pipeline, PipelineArtifact, PipelineRun, PipelineRunStatus,
    PipelineStepRun, Project, ProjectTask, Result, Role, RunnerNode, RunnerNodeRuntimeUpdate,
    SessionRecord, TurnCheckpointInfo, UpdateRunnerNodeRequest, UsageAnalyticsBuckets, User,
    UserJobTemplate,
};
use chrono::{DateTime, Utc};
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use sqlx::{Row, SqlitePool};
use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::str::FromStr;
use tokio::sync::mpsc;
use uuid::Uuid;

#[derive(Debug, Clone, Default)]
pub struct StoreMetricsSnapshot {
    pub by_status: BTreeMap<String, u64>,
    pub active_jobs: u64,
    pub queued_jobs: u64,
    pub total_input_tokens: u64,
    pub total_output_tokens: u64,
    pub total_estimated_cost_usd: f64,
}

/// Selects terminal jobs eligible for retention pruning based on age (`cutoff`) and/or
/// maximum retained terminal job count (`max_terminal_jobs`). Active jobs are never returned.
pub(crate) fn select_expired_terminal_jobs(
    jobs: Vec<Job>,
    cutoff: Option<DateTime<Utc>>,
    max_terminal_jobs: Option<usize>,
) -> Vec<Job> {
    if cutoff.is_none() && max_terminal_jobs.is_none() {
        return Vec::new();
    }

    let mut terminal: Vec<Job> = jobs
        .into_iter()
        .filter(|j| j.status.is_terminal())
        .collect();

    // Sort newest first by finished_at (falling back to created_at)
    terminal.sort_by(|a, b| {
        let ta = a.finished_at.unwrap_or(a.created_at);
        let tb = b.finished_at.unwrap_or(b.created_at);
        tb.cmp(&ta)
    });

    let mut expired_ids = HashSet::new();
    let mut expired = Vec::new();

    for (idx, job) in terminal.into_iter().enumerate() {
        let ts = job.finished_at.unwrap_or(job.created_at);
        let over_age = cutoff.is_some_and(|c| ts < c);
        let over_count = max_terminal_jobs.is_some_and(|max| idx >= max);
        if (over_age || over_count) && expired_ids.insert(job.id) {
            expired.push(job);
        }
    }

    expired
}

pub(crate) fn build_metrics_snapshot(
    rows: impl IntoIterator<Item = (String, i64, i64, i64, f64)>,
) -> StoreMetricsSnapshot {
    let mut by_status = BTreeMap::new();
    let mut active_jobs = 0_u64;
    let mut queued_jobs = 0_u64;
    let mut total_input_tokens = 0_u64;
    let mut total_output_tokens = 0_u64;
    let mut total_estimated_cost_usd = 0.0_f64;

    for (status_str, cnt_raw, sum_in_raw, sum_out_raw, sum_cost) in rows {
        let cnt = cnt_raw.max(0) as u64;
        let sum_in = sum_in_raw.max(0) as u64;
        let sum_out = sum_out_raw.max(0) as u64;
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

    StoreMetricsSnapshot {
        by_status,
        active_jobs,
        queued_jobs,
        total_input_tokens,
        total_output_tokens,
        total_estimated_cost_usd,
    }
}

/// Unified persistence facade supporting embedded SQLite WAL (single-binary default)
/// and PostgreSQL (stateless / HA Kubernetes control plane).
#[derive(Debug, Clone)]
pub struct NewTurnCheckpoint<'a> {
    pub job_id: Uuid,
    pub turn: u32,
    pub checkpoint_json: &'a str,
    pub git_head_sha: Option<&'a str>,
    pub git_tree_sha: Option<&'a str>,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub estimated_cost_usd: Option<f64>,
    pub summary: Option<&'a str>,
}

#[derive(Clone)]
pub enum JobStore {
    Sqlite(SqliteStore),
    Postgres(PostgresStore),
}

impl JobStore {
    pub async fn connect_sqlite(db_path: &Path) -> Result<Self> {
        Ok(Self::Sqlite(SqliteStore::connect(db_path).await?))
    }

    pub async fn connect_postgres(database_url: &str) -> Result<Self> {
        Ok(Self::Postgres(PostgresStore::connect(database_url).await?))
    }

    pub fn backend_name(&self) -> &'static str {
        match self {
            Self::Sqlite(_) => "sqlite",
            Self::Postgres(_) => "postgres",
        }
    }

    pub fn is_cluster_backed(&self) -> bool {
        matches!(self, Self::Postgres(_))
    }

    pub async fn ping(&self) -> Result<()> {
        match self {
            Self::Sqlite(s) => s.ping().await,
            Self::Postgres(p) => p.ping().await,
        }
    }

    pub async fn applied_migrations(&self) -> Result<Vec<AppliedMigration>> {
        match self {
            Self::Sqlite(s) => s.applied_migrations().await,
            Self::Postgres(p) => p.applied_migrations().await,
        }
    }

    pub async fn create_job(&self, job: &Job) -> Result<()> {
        match self {
            Self::Sqlite(s) => s.create_job(job).await,
            Self::Postgres(p) => p.create_job(job).await,
        }
    }

    pub async fn get_job(&self, job_id: Uuid) -> Result<Option<Job>> {
        match self {
            Self::Sqlite(s) => s.get_job(job_id).await,
            Self::Postgres(p) => p.get_job(job_id).await,
        }
    }

    pub async fn list_jobs(&self) -> Result<Vec<Job>> {
        match self {
            Self::Sqlite(s) => s.list_jobs().await,
            Self::Postgres(p) => p.list_jobs().await,
        }
    }

    pub async fn list_jobs_for_comparison(&self, comparison_id: Uuid) -> Result<Vec<Job>> {
        match self {
            Self::Sqlite(s) => s.list_jobs_for_comparison(comparison_id).await,
            Self::Postgres(p) => p.list_jobs_for_comparison(comparison_id).await,
        }
    }

    pub async fn list_jobs_for_project(&self, project_id: Uuid) -> Result<Vec<Job>> {
        match self {
            Self::Sqlite(s) => s.list_jobs_for_project(project_id).await,
            Self::Postgres(p) => p.list_jobs_for_project(project_id).await,
        }
    }

    pub async fn list_jobs_for_task(&self, task_id: Uuid) -> Result<Vec<Job>> {
        match self {
            Self::Sqlite(s) => s.list_jobs_for_task(task_id).await,
            Self::Postgres(p) => p.list_jobs_for_task(task_id).await,
        }
    }

    pub async fn count_child_jobs(&self, parent_job_id: Uuid) -> Result<u64> {
        match self {
            Self::Sqlite(s) => s.count_child_jobs(parent_job_id).await,
            Self::Postgres(p) => p.count_child_jobs(parent_job_id).await,
        }
    }

    pub async fn list_child_jobs(&self, parent_job_id: Uuid) -> Result<Vec<Job>> {
        match self {
            Self::Sqlite(s) => s.list_child_jobs(parent_job_id).await,
            Self::Postgres(p) => p.list_child_jobs(parent_job_id).await,
        }
    }

    pub async fn mark_job_applied_to_project(
        &self,
        job_id: Uuid,
        applied_at: DateTime<Utc>,
        commit_sha: Option<&str>,
    ) -> Result<Option<Job>> {
        match self {
            Self::Sqlite(s) => {
                s.mark_job_applied_to_project(job_id, applied_at, commit_sha)
                    .await
            }
            Self::Postgres(p) => {
                p.mark_job_applied_to_project(job_id, applied_at, commit_sha)
                    .await
            }
        }
    }

    // --- Projects & Project Tasks ---

    pub async fn create_project(&self, project: &Project) -> Result<()> {
        match self {
            Self::Sqlite(s) => projects::sqlite_create_project(&s.pool, project).await,
            Self::Postgres(p) => projects::pg_create_project(p.pool(), project).await,
        }
    }

    pub async fn get_project(&self, id: Uuid) -> Result<Option<Project>> {
        match self {
            Self::Sqlite(s) => projects::sqlite_get_project(&s.pool, id).await,
            Self::Postgres(p) => projects::pg_get_project(p.pool(), id).await,
        }
    }

    pub async fn get_project_by_slug(&self, slug: &str) -> Result<Option<Project>> {
        match self {
            Self::Sqlite(s) => projects::sqlite_get_project_by_slug(&s.pool, slug).await,
            Self::Postgres(p) => projects::pg_get_project_by_slug(p.pool(), slug).await,
        }
    }

    pub async fn list_projects(&self) -> Result<Vec<Project>> {
        match self {
            Self::Sqlite(s) => projects::sqlite_list_projects(&s.pool).await,
            Self::Postgres(p) => projects::pg_list_projects(p.pool()).await,
        }
    }

    pub async fn update_project(&self, project: &Project) -> Result<Option<Project>> {
        match self {
            Self::Sqlite(s) => projects::sqlite_update_project(&s.pool, project).await,
            Self::Postgres(p) => projects::pg_update_project(p.pool(), project).await,
        }
    }

    pub async fn update_project_workspace_path(
        &self,
        id: Uuid,
        workspace_path: &str,
    ) -> Result<bool> {
        match self {
            Self::Sqlite(s) => {
                projects::sqlite_update_project_workspace_path(&s.pool, id, workspace_path).await
            }
            Self::Postgres(p) => {
                projects::pg_update_project_workspace_path(p.pool(), id, workspace_path).await
            }
        }
    }

    pub async fn touch_project(&self, id: Uuid) -> Result<()> {
        match self {
            Self::Sqlite(s) => projects::sqlite_touch_project(&s.pool, id).await,
            Self::Postgres(p) => projects::pg_touch_project(p.pool(), id).await,
        }
    }

    pub async fn delete_project(&self, id: Uuid) -> Result<bool> {
        match self {
            Self::Sqlite(s) => projects::sqlite_delete_project(&s.pool, id).await,
            Self::Postgres(p) => projects::pg_delete_project(p.pool(), id).await,
        }
    }

    pub async fn create_project_task(&self, task: &ProjectTask) -> Result<()> {
        match self {
            Self::Sqlite(s) => projects::sqlite_create_project_task(&s.pool, task).await,
            Self::Postgres(p) => projects::pg_create_project_task(p.pool(), task).await,
        }
    }

    pub async fn get_project_task(&self, id: Uuid) -> Result<Option<ProjectTask>> {
        match self {
            Self::Sqlite(s) => projects::sqlite_get_project_task(&s.pool, id).await,
            Self::Postgres(p) => projects::pg_get_project_task(p.pool(), id).await,
        }
    }

    pub async fn list_project_tasks(&self, project_id: Uuid) -> Result<Vec<ProjectTask>> {
        match self {
            Self::Sqlite(s) => projects::sqlite_list_project_tasks(&s.pool, project_id).await,
            Self::Postgres(p) => projects::pg_list_project_tasks(p.pool(), project_id).await,
        }
    }

    pub async fn list_all_project_tasks(&self) -> Result<Vec<ProjectTask>> {
        match self {
            Self::Sqlite(s) => projects::sqlite_list_all_project_tasks(&s.pool).await,
            Self::Postgres(p) => projects::pg_list_all_project_tasks(p.pool()).await,
        }
    }

    pub async fn update_project_task(&self, task: &ProjectTask) -> Result<Option<ProjectTask>> {
        match self {
            Self::Sqlite(s) => projects::sqlite_update_project_task(&s.pool, task).await,
            Self::Postgres(p) => projects::pg_update_project_task(p.pool(), task).await,
        }
    }

    pub async fn delete_project_task(&self, id: Uuid) -> Result<bool> {
        match self {
            Self::Sqlite(s) => projects::sqlite_delete_project_task(&s.pool, id).await,
            Self::Postgres(p) => projects::pg_delete_project_task(p.pool(), id).await,
        }
    }

    // --- Phase 18: Parallel "Best-of-N" / Model Arena Comparisons ---

    pub async fn create_comparison(&self, cmp: &JobComparison) -> Result<()> {
        match self {
            Self::Sqlite(s) => comparisons::sqlite_create_comparison(&s.pool, cmp).await,
            Self::Postgres(p) => comparisons::pg_create_comparison(p.pool(), cmp).await,
        }
    }

    pub async fn get_comparison(&self, id: Uuid) -> Result<Option<JobComparison>> {
        match self {
            Self::Sqlite(s) => comparisons::sqlite_get_comparison(&s.pool, id).await,
            Self::Postgres(p) => comparisons::pg_get_comparison(p.pool(), id).await,
        }
    }

    pub async fn list_comparisons(&self) -> Result<Vec<JobComparison>> {
        match self {
            Self::Sqlite(s) => comparisons::sqlite_list_comparisons(&s.pool).await,
            Self::Postgres(p) => comparisons::pg_list_comparisons(p.pool()).await,
        }
    }

    pub async fn set_comparison_winner(
        &self,
        id: Uuid,
        winner_job_id: Uuid,
    ) -> Result<Option<JobComparison>> {
        match self {
            Self::Sqlite(s) => comparisons::sqlite_set_comparison_winner(&s.pool, id, winner_job_id).await,
            Self::Postgres(p) => comparisons::pg_set_comparison_winner(p.pool(), id, winner_job_id).await,
        }
    }

    pub async fn delete_comparison(&self, id: Uuid) -> Result<bool> {
        match self {
            Self::Sqlite(s) => comparisons::sqlite_delete_comparison(&s.pool, id).await,
            Self::Postgres(p) => comparisons::pg_delete_comparison(p.pool(), id).await,
        }
    }

    pub async fn list_expired_terminal_jobs(
        &self,
        cutoff: Option<DateTime<Utc>>,
        max_terminal_jobs: Option<usize>,
    ) -> Result<Vec<Job>> {
        let jobs = self.list_jobs().await?;
        Ok(select_expired_terminal_jobs(jobs, cutoff, max_terminal_jobs))
    }

    pub async fn metrics_snapshot(&self) -> Result<StoreMetricsSnapshot> {
        match self {
            Self::Sqlite(s) => s.metrics_snapshot().await,
            Self::Postgres(p) => p.metrics_snapshot().await,
        }
    }

    pub async fn update_job_workspace(
        &self,
        job_id: Uuid,
        workspace_path: &str,
        worktree_branch: Option<&str>,
    ) -> Result<()> {
        match self {
            Self::Sqlite(s) => {
                s.update_job_workspace(job_id, workspace_path, worktree_branch)
                    .await
            }
            Self::Postgres(p) => {
                p.update_job_workspace(job_id, workspace_path, worktree_branch)
                    .await
            }
        }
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
        match self {
            Self::Sqlite(s) => {
                s.update_job_status(
                    job_id,
                    status,
                    started_at,
                    finished_at,
                    exit_code,
                    error_message,
                )
                .await
            }
            Self::Postgres(p) => {
                p.update_job_status(
                    job_id,
                    status,
                    started_at,
                    finished_at,
                    exit_code,
                    error_message,
                )
                .await
            }
        }
    }

    pub async fn update_job_telemetry(
        &self,
        job_id: Uuid,
        turns: u32,
        input_tokens: u64,
        output_tokens: u64,
        estimated_cost_usd: Option<f64>,
    ) -> Result<Job> {
        match self {
            Self::Sqlite(s) => {
                s.update_job_telemetry(
                    job_id,
                    turns,
                    input_tokens,
                    output_tokens,
                    estimated_cost_usd,
                )
                .await
            }
            Self::Postgres(p) => {
                p.update_job_telemetry(
                    job_id,
                    turns,
                    input_tokens,
                    output_tokens,
                    estimated_cost_usd,
                )
                .await
            }
        }
    }

    pub async fn reset_job_telemetry(
        &self,
        job_id: Uuid,
        turns: u32,
        input_tokens: u64,
        output_tokens: u64,
        estimated_cost_usd: Option<f64>,
    ) -> Result<Job> {
        match self {
            Self::Sqlite(s) => {
                s.reset_job_telemetry(
                    job_id,
                    turns,
                    input_tokens,
                    output_tokens,
                    estimated_cost_usd,
                )
                .await
            }
            Self::Postgres(p) => {
                p.reset_job_telemetry(
                    job_id,
                    turns,
                    input_tokens,
                    output_tokens,
                    estimated_cost_usd,
                )
                .await
            }
        }
    }

    pub async fn transition_terminal_job_to_queued(&self, job_id: Uuid) -> Result<Option<Job>> {
        match self {
            Self::Sqlite(s) => s.transition_terminal_job_to_queued(job_id).await,
            Self::Postgres(p) => p.transition_terminal_job_to_queued(job_id).await,
        }
    }

    pub async fn save_checkpoint(&self, job_id: Uuid, checkpoint_json: &str) -> Result<()> {
        match self {
            Self::Sqlite(s) => s.save_checkpoint(job_id, checkpoint_json).await,
            Self::Postgres(p) => p.save_checkpoint(job_id, checkpoint_json).await,
        }
    }

    pub async fn get_checkpoint(&self, job_id: Uuid) -> Result<Option<String>> {
        match self {
            Self::Sqlite(s) => s.get_checkpoint(job_id).await,
            Self::Postgres(p) => p.get_checkpoint(job_id).await,
        }
    }

    pub async fn save_turn_checkpoint(&self, cp: &NewTurnCheckpoint<'_>) -> Result<()> {
        match self {
            Self::Sqlite(s) => s.save_turn_checkpoint(cp).await,
            Self::Postgres(p) => p.save_turn_checkpoint(cp).await,
        }
    }

    pub async fn list_turn_checkpoints(&self, job_id: Uuid) -> Result<Vec<TurnCheckpointInfo>> {
        match self {
            Self::Sqlite(s) => s.list_turn_checkpoints(job_id).await,
            Self::Postgres(p) => p.list_turn_checkpoints(job_id).await,
        }
    }

    pub async fn get_turn_checkpoint(
        &self,
        job_id: Uuid,
        turn: u32,
    ) -> Result<Option<(TurnCheckpointInfo, String)>> {
        match self {
            Self::Sqlite(s) => s.get_turn_checkpoint(job_id, turn).await,
            Self::Postgres(p) => p.get_turn_checkpoint(job_id, turn).await,
        }
    }

    pub async fn truncate_turn_checkpoints_after(&self, job_id: Uuid, turn: u32) -> Result<u64> {
        match self {
            Self::Sqlite(s) => s.truncate_turn_checkpoints_after(job_id, turn).await,
            Self::Postgres(p) => p.truncate_turn_checkpoints_after(job_id, turn).await,
        }
    }

    /// Prunes older turn checkpoints for a job while preserving turn 1 and the latest
    /// `keep_latest` turns so long-running jobs do not grow checkpoint storage unboundedly.
    pub async fn prune_turn_checkpoints(&self, job_id: Uuid, keep_latest: u32) -> Result<u64> {
        match self {
            Self::Sqlite(s) => s.prune_turn_checkpoints(job_id, keep_latest).await,
            Self::Postgres(p) => p.prune_turn_checkpoints(job_id, keep_latest).await,
        }
    }

    pub async fn delete_job(&self, job_id: Uuid) -> Result<bool> {
        match self {
            Self::Sqlite(s) => s.delete_job(job_id).await,
            Self::Postgres(p) => p.delete_job(job_id).await,
        }
    }

    pub async fn append_event(&self, job_id: Uuid, payload: EventPayload) -> Result<JobEvent> {
        match self {
            Self::Sqlite(s) => s.append_event(job_id, payload).await,
            Self::Postgres(p) => p.append_event(job_id, payload).await,
        }
    }

    pub async fn get_event(&self, job_id: Uuid, seq: u64) -> Result<Option<JobEvent>> {
        match self {
            Self::Sqlite(s) => s.get_event(job_id, seq).await,
            Self::Postgres(p) => p.get_event(job_id, seq).await,
        }
    }

    pub async fn list_events_after(
        &self,
        job_id: Uuid,
        after_seq: u64,
        limit: u32,
    ) -> Result<Vec<JobEvent>> {
        match self {
            Self::Sqlite(s) => s.list_events_after(job_id, after_seq, limit).await,
            Self::Postgres(p) => p.list_events_after(job_id, after_seq, limit).await,
        }
    }

    /// Spawns a cross-replica notification listener when backed by PostgreSQL.
    /// Returns `None` for single-node SQLite stores.
    pub fn spawn_cluster_listener(&self) -> Option<mpsc::Receiver<StoreNotification>> {
        match self {
            Self::Sqlite(_) => None,
            Self::Postgres(p) => Some(p.spawn_listener()),
        }
    }

    /// Broadcasts a live control command over PostgreSQL `burl_control_commands`.
    /// Returns `Ok(true)` when published to cluster peers, or `Ok(false)` on single-node SQLite.
    pub async fn publish_control_command(&self, command: &ControlCommand) -> Result<bool> {
        match self {
            Self::Sqlite(_) => Ok(false),
            Self::Postgres(p) => {
                p.publish_control_command(command).await?;
                Ok(true)
            }
        }
    }

    pub async fn upsert_setting(
        &self,
        namespace: &str,
        key: &str,
        value_json: &str,
    ) -> Result<()> {
        match self {
            Self::Sqlite(s) => s.upsert_setting(namespace, key, value_json).await,
            Self::Postgres(p) => p.upsert_setting(namespace, key, value_json).await,
        }
    }

    pub async fn get_setting(&self, namespace: &str, key: &str) -> Result<Option<String>> {
        match self {
            Self::Sqlite(s) => s.get_setting(namespace, key).await,
            Self::Postgres(p) => p.get_setting(namespace, key).await,
        }
    }

    pub async fn list_settings(&self, namespace: &str) -> Result<Vec<(String, String)>> {
        match self {
            Self::Sqlite(s) => s.list_settings(namespace).await,
            Self::Postgres(p) => p.list_settings(namespace).await,
        }
    }

    pub async fn delete_setting(&self, namespace: &str, key: &str) -> Result<bool> {
        match self {
            Self::Sqlite(s) => s.delete_setting(namespace, key).await,
            Self::Postgres(p) => p.delete_setting(namespace, key).await,
        }
    }

    pub async fn append_command_run(&self, entry: NewCommandRun) -> Result<JobCommandRun> {
        match self {
            Self::Sqlite(s) => audit::sqlite_append_command_run(&s.pool, entry).await,
            Self::Postgres(p) => audit::pg_append_command_run(p.pool(), entry).await,
        }
    }

    pub async fn append_file_change(&self, entry: NewFileChange) -> Result<JobFileChange> {
        match self {
            Self::Sqlite(s) => audit::sqlite_append_file_change(&s.pool, entry).await,
            Self::Postgres(p) => audit::pg_append_file_change(p.pool(), entry).await,
        }
    }

    pub async fn list_command_runs(&self, filter: &AuditQueryFilter) -> Result<Vec<JobCommandRun>> {
        match self {
            Self::Sqlite(s) => audit::sqlite_list_command_runs(&s.pool, filter).await,
            Self::Postgres(p) => audit::pg_list_command_runs(p.pool(), filter).await,
        }
    }

    pub async fn list_file_changes(&self, filter: &AuditQueryFilter) -> Result<Vec<JobFileChange>> {
        match self {
            Self::Sqlite(s) => audit::sqlite_list_file_changes(&s.pool, filter).await,
            Self::Postgres(p) => audit::pg_list_file_changes(p.pool(), filter).await,
        }
    }

    pub async fn get_job_audit(&self, job_id: Uuid) -> Result<JobAuditSummary> {
        let (commands, file_changes) = match self {
            Self::Sqlite(s) => (
                audit::sqlite_list_all_job_command_runs(&s.pool, job_id).await?,
                audit::sqlite_list_all_job_file_changes(&s.pool, job_id).await?,
            ),
            Self::Postgres(p) => (
                audit::pg_list_all_job_command_runs(p.pool(), job_id).await?,
                audit::pg_list_all_job_file_changes(p.pool(), job_id).await?,
            ),
        };
        let chain = verify_job_audit_chain(&commands, &file_changes);
        Ok(JobAuditSummary {
            job_id,
            commands,
            file_changes,
            chain,
        })
    }

    pub async fn prune_audit_records_before(&self, cutoff: DateTime<Utc>) -> Result<u64> {
        match self {
            Self::Sqlite(s) => audit::sqlite_prune_audit_records_before(&s.pool, cutoff).await,
            Self::Postgres(p) => audit::pg_prune_audit_records_before(p.pool(), cutoff).await,
        }
    }

    pub async fn create_runner_node(&self, node: &RunnerNode, token_hash: &str) -> Result<()> {
        match self {
            Self::Sqlite(s) => nodes::sqlite_create_runner_node(&s.pool, node, token_hash).await,
            Self::Postgres(p) => nodes::pg_create_runner_node(p.pool(), node, token_hash).await,
        }
    }

    pub async fn list_runner_nodes(&self) -> Result<Vec<RunnerNode>> {
        match self {
            Self::Sqlite(s) => nodes::sqlite_list_runner_nodes(&s.pool).await,
            Self::Postgres(p) => nodes::pg_list_runner_nodes(p.pool()).await,
        }
    }

    pub async fn get_runner_node(&self, id: Uuid) -> Result<Option<RunnerNode>> {
        match self {
            Self::Sqlite(s) => nodes::sqlite_get_runner_node(&s.pool, id).await,
            Self::Postgres(p) => nodes::pg_get_runner_node(p.pool(), id).await,
        }
    }

    pub async fn resolve_runner_node_by_token_hash(
        &self,
        token_hash: &str,
    ) -> Result<Option<RunnerNode>> {
        match self {
            Self::Sqlite(s) => {
                nodes::sqlite_resolve_runner_node_by_token_hash(&s.pool, token_hash).await
            }
            Self::Postgres(p) => {
                nodes::pg_resolve_runner_node_by_token_hash(p.pool(), token_hash).await
            }
        }
    }

    pub async fn update_runner_node(
        &self,
        id: Uuid,
        req: &UpdateRunnerNodeRequest,
    ) -> Result<RunnerNode> {
        match self {
            Self::Sqlite(s) => nodes::sqlite_update_runner_node(&s.pool, id, req).await,
            Self::Postgres(p) => nodes::pg_update_runner_node(p.pool(), id, req).await,
        }
    }

    pub async fn update_runner_node_runtime(
        &self,
        id: Uuid,
        rt: &RunnerNodeRuntimeUpdate,
    ) -> Result<RunnerNode> {
        match self {
            Self::Sqlite(s) => nodes::sqlite_update_runner_node_runtime(&s.pool, id, rt).await,
            Self::Postgres(p) => nodes::pg_update_runner_node_runtime(p.pool(), id, rt).await,
        }
    }

    pub async fn touch_runner_node_heartbeat(&self, id: Uuid) -> Result<()> {
        match self {
            Self::Sqlite(s) => nodes::sqlite_touch_runner_node_heartbeat(&s.pool, id).await,
            Self::Postgres(p) => nodes::pg_touch_runner_node_heartbeat(p.pool(), id).await,
        }
    }

    pub async fn delete_runner_node(&self, id: Uuid) -> Result<bool> {
        match self {
            Self::Sqlite(s) => nodes::sqlite_delete_runner_node(&s.pool, id).await,
            Self::Postgres(p) => nodes::pg_delete_runner_node(p.pool(), id).await,
        }
    }

    pub async fn set_job_assigned_node(
        &self,
        job_id: Uuid,
        node_id: Option<Uuid>,
        node_name: Option<&str>,
    ) -> Result<()> {
        match self {
            Self::Sqlite(s) => {
                nodes::sqlite_set_job_assigned_node(&s.pool, job_id, node_id, node_name).await
            }
            Self::Postgres(p) => {
                nodes::pg_set_job_assigned_node(p.pool(), job_id, node_id, node_name).await
            }
        }
    }

    pub async fn create_user(&self, user: &User) -> Result<()> {
        match self {
            Self::Sqlite(s) => identity::sqlite_create_user(&s.pool, user).await,
            Self::Postgres(p) => identity::pg_create_user(p.pool(), user).await,
        }
    }

    pub async fn create_user_with_password(
        &self,
        user: &User,
        password_hash: Option<&str>,
    ) -> Result<()> {
        match self {
            Self::Sqlite(s) => {
                identity::sqlite_create_user_with_password(&s.pool, user, password_hash).await
            }
            Self::Postgres(p) => {
                identity::pg_create_user_with_password(p.pool(), user, password_hash).await
            }
        }
    }

    pub async fn get_user_credentials(
        &self,
        identifier: &str,
    ) -> Result<Option<(User, Option<String>)>> {
        match self {
            Self::Sqlite(s) => identity::sqlite_get_user_credentials(&s.pool, identifier).await,
            Self::Postgres(p) => identity::pg_get_user_credentials(p.pool(), identifier).await,
        }
    }

    pub async fn set_user_password_hash(
        &self,
        id: Uuid,
        password_hash: Option<&str>,
    ) -> Result<User> {
        match self {
            Self::Sqlite(s) => {
                identity::sqlite_set_user_password_hash(&s.pool, id, password_hash).await
            }
            Self::Postgres(p) => {
                identity::pg_set_user_password_hash(p.pool(), id, password_hash).await
            }
        }
    }

    pub async fn touch_user_last_login(&self, id: Uuid) -> Result<()> {
        match self {
            Self::Sqlite(s) => identity::sqlite_touch_user_last_login(&s.pool, id).await,
            Self::Postgres(p) => identity::pg_touch_user_last_login(p.pool(), id).await,
        }
    }

    pub async fn delete_user(&self, id: Uuid) -> Result<bool> {
        match self {
            Self::Sqlite(s) => identity::sqlite_delete_user(&s.pool, id).await,
            Self::Postgres(p) => identity::pg_delete_user(p.pool(), id).await,
        }
    }

    pub async fn has_password_users(&self) -> Result<bool> {
        match self {
            Self::Sqlite(s) => identity::sqlite_has_password_users(&s.pool).await,
            Self::Postgres(p) => identity::pg_has_password_users(p.pool()).await,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn upsert_ldap_user(
        &self,
        ldap_dn: &str,
        preferred_username: &str,
        display_name: &str,
        email: Option<&str>,
        mapped_role: Option<Role>,
        default_role: Role,
    ) -> Result<User> {
        match self {
            Self::Sqlite(s) => {
                identity::sqlite_upsert_ldap_user(
                    &s.pool,
                    ldap_dn,
                    preferred_username,
                    display_name,
                    email,
                    mapped_role,
                    default_role,
                )
                .await
            }
            Self::Postgres(p) => {
                identity::pg_upsert_ldap_user(
                    p.pool(),
                    ldap_dn,
                    preferred_username,
                    display_name,
                    email,
                    mapped_role,
                    default_role,
                )
                .await
            }
        }
    }

    pub async fn get_user(&self, id: Uuid) -> Result<Option<User>> {
        match self {
            Self::Sqlite(s) => identity::sqlite_get_user(&s.pool, id).await,
            Self::Postgres(p) => identity::pg_get_user(p.pool(), id).await,
        }
    }

    pub async fn get_user_by_username(&self, username: &str) -> Result<Option<User>> {
        match self {
            Self::Sqlite(s) => identity::sqlite_get_user_by_username(&s.pool, username).await,
            Self::Postgres(p) => identity::pg_get_user_by_username(p.pool(), username).await,
        }
    }

    pub async fn list_users(&self) -> Result<Vec<User>> {
        match self {
            Self::Sqlite(s) => identity::sqlite_list_users(&s.pool).await,
            Self::Postgres(p) => identity::pg_list_users(p.pool()).await,
        }
    }

    pub async fn update_user_role_and_status(
        &self,
        id: Uuid,
        role: Option<Role>,
        disabled: Option<bool>,
    ) -> Result<User> {
        match self {
            Self::Sqlite(s) => identity::sqlite_update_user_role_and_status(&s.pool, id, role, disabled).await,
            Self::Postgres(p) => identity::pg_update_user_role_and_status(p.pool(), id, role, disabled).await,
        }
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
        match self {
            Self::Sqlite(s) => {
                identity::sqlite_upsert_oidc_user(
                    &s.pool, issuer, subject, preferred_username, display_name, email, avatar_url,
                    mapped_role, default_role,
                )
                .await
            }
            Self::Postgres(p) => {
                identity::pg_upsert_oidc_user(
                    p.pool(), issuer, subject, preferred_username, display_name, email, avatar_url,
                    mapped_role, default_role,
                )
                .await
            }
        }
    }

    pub async fn ensure_local_user(
        &self,
        username: &str,
        display_name: &str,
        email: Option<&str>,
        default_role: Role,
    ) -> Result<User> {
        match self {
            Self::Sqlite(s) => {
                identity::sqlite_ensure_local_user(&s.pool, username, display_name, email, default_role).await
            }
            Self::Postgres(p) => {
                identity::pg_ensure_local_user(p.pool(), username, display_name, email, default_role).await
            }
        }
    }

    pub async fn create_session(&self, session: &SessionRecord) -> Result<()> {
        match self {
            Self::Sqlite(s) => identity::sqlite_create_session(&s.pool, session).await,
            Self::Postgres(p) => identity::pg_create_session(p.pool(), session).await,
        }
    }

    pub async fn resolve_session_by_hash(
        &self,
        token_hash: &str,
    ) -> Result<Option<(SessionRecord, User)>> {
        match self {
            Self::Sqlite(s) => identity::sqlite_resolve_session_by_hash(&s.pool, token_hash).await,
            Self::Postgres(p) => identity::pg_resolve_session_by_hash(p.pool(), token_hash).await,
        }
    }

    pub async fn delete_session_by_hash(&self, token_hash: &str) -> Result<bool> {
        match self {
            Self::Sqlite(s) => identity::sqlite_delete_session_by_hash(&s.pool, token_hash).await,
            Self::Postgres(p) => identity::pg_delete_session_by_hash(p.pool(), token_hash).await,
        }
    }

    pub async fn delete_user_sessions(&self, user_id: Uuid) -> Result<u64> {
        match self {
            Self::Sqlite(s) => identity::sqlite_delete_user_sessions(&s.pool, user_id).await,
            Self::Postgres(p) => identity::pg_delete_user_sessions(p.pool(), user_id).await,
        }
    }

    pub async fn prune_expired_sessions(&self, now: DateTime<Utc>) -> Result<u64> {
        match self {
            Self::Sqlite(s) => identity::sqlite_prune_expired_sessions(&s.pool, now).await,
            Self::Postgres(p) => identity::pg_prune_expired_sessions(p.pool(), now).await,
        }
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
        match self {
            Self::Sqlite(s) => {
                identity::sqlite_create_api_token(
                    &s.pool, id, user_id, name, token_prefix, token_hash, scopes, expires_at,
                )
                .await
            }
            Self::Postgres(p) => {
                identity::pg_create_api_token(
                    p.pool(), id, user_id, name, token_prefix, token_hash, scopes, expires_at,
                )
                .await
            }
        }
    }

    pub async fn list_user_api_tokens(&self, user_id: Uuid) -> Result<Vec<ApiTokenPublic>> {
        match self {
            Self::Sqlite(s) => identity::sqlite_list_user_api_tokens(&s.pool, user_id).await,
            Self::Postgres(p) => identity::pg_list_user_api_tokens(p.pool(), user_id).await,
        }
    }

    pub async fn resolve_api_token_by_hash(
        &self,
        token_hash: &str,
    ) -> Result<Option<(ApiTokenPublic, User)>> {
        match self {
            Self::Sqlite(s) => identity::sqlite_resolve_api_token_by_hash(&s.pool, token_hash).await,
            Self::Postgres(p) => identity::pg_resolve_api_token_by_hash(p.pool(), token_hash).await,
        }
    }

    pub async fn revoke_api_token(&self, token_id: Uuid, owner_filter: Option<Uuid>) -> Result<bool> {
        match self {
            Self::Sqlite(s) => identity::sqlite_revoke_api_token(&s.pool, token_id, owner_filter).await,
            Self::Postgres(p) => identity::pg_revoke_api_token(p.pool(), token_id, owner_filter).await,
        }
    }

    pub async fn append_audit_event(
        &self,
        entry: NewControlPlaneAuditEvent,
    ) -> Result<ControlPlaneAuditEvent> {
        match self {
            Self::Sqlite(s) => identity::sqlite_append_audit_event(&s.pool, entry).await,
            Self::Postgres(p) => identity::pg_append_audit_event(p.pool(), entry).await,
        }
    }

    pub async fn list_audit_events(
        &self,
        action: Option<&str>,
        actor: Option<&str>,
        limit: i64,
    ) -> Result<Vec<ControlPlaneAuditEvent>> {
        match self {
            Self::Sqlite(s) => identity::sqlite_list_audit_events(&s.pool, action, actor, limit).await,
            Self::Postgres(p) => identity::pg_list_audit_events(p.pool(), action, actor, limit).await,
        }
    }

    pub async fn list_user_templates(&self, user_id: Uuid) -> Result<Vec<UserJobTemplate>> {
        match self {
            Self::Sqlite(s) => identity::sqlite_list_user_templates(&s.pool, user_id).await,
            Self::Postgres(p) => identity::pg_list_user_templates(p.pool(), user_id).await,
        }
    }

    pub async fn upsert_user_template(&self, tpl: &UserJobTemplate) -> Result<UserJobTemplate> {
        match self {
            Self::Sqlite(s) => identity::sqlite_upsert_user_template(&s.pool, tpl).await,
            Self::Postgres(p) => identity::pg_upsert_user_template(p.pool(), tpl).await,
        }
    }

    pub async fn delete_user_template(&self, user_id: Uuid, template_id: &str) -> Result<bool> {
        match self {
            Self::Sqlite(s) => identity::sqlite_delete_user_template(&s.pool, user_id, template_id).await,
            Self::Postgres(p) => identity::pg_delete_user_template(p.pool(), user_id, template_id).await,
        }
    }


    // --- Phase 10: Pipelines, Runs, Steps & Artifacts ---
    pub async fn upsert_pipeline(
        &self,
        pipeline: &Pipeline,
        webhook_secret_enc: Option<Option<&str>>,
    ) -> Result<()> {
        match self {
            Self::Sqlite(s) => pipelines::sqlite_upsert_pipeline(&s.pool, pipeline, webhook_secret_enc).await,
            Self::Postgres(p) => pipelines::pg_upsert_pipeline(p.pool(), pipeline, webhook_secret_enc).await,
        }
    }

    pub async fn get_pipeline(&self, id: Uuid) -> Result<Option<(Pipeline, Option<String>)>> {
        match self {
            Self::Sqlite(s) => pipelines::sqlite_get_pipeline(&s.pool, id).await,
            Self::Postgres(p) => pipelines::pg_get_pipeline(p.pool(), id).await,
        }
    }

    pub async fn find_pipeline_by_source(
        &self,
        repo_path: &str,
        source_path: &str,
    ) -> Result<Option<Pipeline>> {
        match self {
            Self::Sqlite(s) => pipelines::sqlite_find_pipeline_by_source(&s.pool, repo_path, source_path).await,
            Self::Postgres(p) => pipelines::pg_find_pipeline_by_source(p.pool(), repo_path, source_path).await,
        }
    }

    pub async fn list_pipelines(&self) -> Result<Vec<Pipeline>> {
        match self {
            Self::Sqlite(s) => pipelines::sqlite_list_pipelines(&s.pool).await,
            Self::Postgres(p) => pipelines::pg_list_pipelines(p.pool()).await,
        }
    }

    pub async fn list_due_scheduled_pipelines(&self, now: DateTime<Utc>) -> Result<Vec<Pipeline>> {
        match self {
            Self::Sqlite(s) => pipelines::sqlite_list_due_scheduled_pipelines(&s.pool, now).await,
            Self::Postgres(p) => pipelines::pg_list_due_scheduled_pipelines(p.pool(), now).await,
        }
    }

    pub async fn claim_due_scheduled_pipelines(&self, now: DateTime<Utc>) -> Result<Vec<Pipeline>> {
        match self {
            Self::Sqlite(s) => pipelines::sqlite_claim_due_scheduled_pipelines(&s.pool, now).await,
            Self::Postgres(p) => pipelines::pg_claim_due_scheduled_pipelines(p.pool(), now).await,
        }
    }

    pub async fn update_pipeline_schedule_run(
        &self,
        id: Uuid,
        last_run_at: DateTime<Utc>,
        next_run_at: Option<DateTime<Utc>>,
    ) -> Result<()> {
        match self {
            Self::Sqlite(s) => {
                pipelines::sqlite_update_pipeline_schedule_run(&s.pool, id, last_run_at, next_run_at).await
            }
            Self::Postgres(p) => {
                pipelines::pg_update_pipeline_schedule_run(p.pool(), id, last_run_at, next_run_at).await
            }
        }
    }

    pub async fn delete_pipeline(&self, id: Uuid) -> Result<bool> {
        match self {
            Self::Sqlite(s) => pipelines::sqlite_delete_pipeline(&s.pool, id).await,
            Self::Postgres(p) => pipelines::pg_delete_pipeline(p.pool(), id).await,
        }
    }

    pub async fn create_pipeline_run(
        &self,
        run: &PipelineRun,
        steps: &[PipelineStepRun],
    ) -> Result<()> {
        match self {
            Self::Sqlite(s) => pipelines::sqlite_create_pipeline_run(&s.pool, run, steps).await,
            Self::Postgres(p) => pipelines::pg_create_pipeline_run(p.pool(), run, steps).await,
        }
    }

    pub async fn get_pipeline_run(&self, run_id: Uuid) -> Result<Option<PipelineRun>> {
        match self {
            Self::Sqlite(s) => pipelines::sqlite_get_pipeline_run(&s.pool, run_id).await,
            Self::Postgres(p) => pipelines::pg_get_pipeline_run(p.pool(), run_id).await,
        }
    }

    pub async fn list_pipeline_runs(
        &self,
        pipeline_id: Option<Uuid>,
        limit: usize,
    ) -> Result<Vec<PipelineRun>> {
        match self {
            Self::Sqlite(s) => pipelines::sqlite_list_pipeline_runs(&s.pool, pipeline_id, limit).await,
            Self::Postgres(p) => pipelines::pg_list_pipeline_runs(p.pool(), pipeline_id, limit).await,
        }
    }

    pub async fn update_pipeline_run_status(
        &self,
        run_id: Uuid,
        status: PipelineRunStatus,
        started_at: Option<DateTime<Utc>>,
        finished_at: Option<DateTime<Utc>>,
        error_message: Option<&str>,
    ) -> Result<()> {
        match self {
            Self::Sqlite(s) => {
                pipelines::sqlite_update_pipeline_run_status(
                    &s.pool,
                    run_id,
                    status,
                    started_at,
                    finished_at,
                    error_message,
                )
                .await
            }
            Self::Postgres(p) => {
                pipelines::pg_update_pipeline_run_status(
                    p.pool(),
                    run_id,
                    status,
                    started_at,
                    finished_at,
                    error_message,
                )
                .await
            }
        }
    }

    pub async fn mark_interrupted_pipeline_runs(&self, message: &str) -> Result<u64> {
        match self {
            Self::Sqlite(s) => pipelines::sqlite_mark_interrupted_pipeline_runs(&s.pool, message).await,
            Self::Postgres(p) => pipelines::pg_mark_interrupted_pipeline_runs(p.pool(), message).await,
        }
    }

    pub async fn list_pipeline_steps(&self, run_id: Uuid) -> Result<Vec<PipelineStepRun>> {
        match self {
            Self::Sqlite(s) => pipelines::sqlite_list_pipeline_steps(&s.pool, run_id).await,
            Self::Postgres(p) => pipelines::pg_list_pipeline_steps(p.pool(), run_id).await,
        }
    }

    pub async fn update_pipeline_step(&self, step: &PipelineStepRun) -> Result<()> {
        match self {
            Self::Sqlite(s) => pipelines::sqlite_update_pipeline_step(&s.pool, step).await,
            Self::Postgres(p) => pipelines::pg_update_pipeline_step(p.pool(), step).await,
        }
    }

    pub async fn create_pipeline_artifact(&self, artifact: &PipelineArtifact) -> Result<()> {
        match self {
            Self::Sqlite(s) => pipelines::sqlite_create_pipeline_artifact(&s.pool, artifact).await,
            Self::Postgres(p) => pipelines::pg_create_pipeline_artifact(p.pool(), artifact).await,
        }
    }

    pub async fn list_pipeline_artifacts(
        &self,
        run_id: Uuid,
        step_key: Option<&str>,
    ) -> Result<Vec<PipelineArtifact>> {
        match self {
            Self::Sqlite(s) => pipelines::sqlite_list_pipeline_artifacts(&s.pool, run_id, step_key).await,
            Self::Postgres(p) => pipelines::pg_list_pipeline_artifacts(p.pool(), run_id, step_key).await,
        }
    }

    pub async fn get_pipeline_artifact(&self, artifact_id: Uuid) -> Result<Option<PipelineArtifact>> {
        match self {
            Self::Sqlite(s) => pipelines::sqlite_get_pipeline_artifact(&s.pool, artifact_id).await,
            Self::Postgres(p) => pipelines::pg_get_pipeline_artifact(p.pool(), artifact_id).await,
        }
    }

    // --- Phase 19: Usage Analytics & Monthly Spend Totals ---

    pub async fn query_usage_analytics(
        &self,
        filter: &UsageAnalyticsFilter,
    ) -> Result<UsageAnalyticsBuckets> {
        match self {
            Self::Sqlite(s) => analytics::sqlite_query_usage_analytics(&s.pool, filter).await,
            Self::Postgres(p) => analytics::pg_query_usage_analytics(p.pool(), filter).await,
        }
    }

    pub async fn monthly_spend_totals(
        &self,
        month_start: DateTime<Utc>,
        user_id: Option<Uuid>,
    ) -> Result<(f64, f64)> {
        match self {
            Self::Sqlite(s) => {
                analytics::sqlite_monthly_spend_totals(&s.pool, month_start, user_id).await
            }
            Self::Postgres(p) => {
                analytics::pg_monthly_spend_totals(p.pool(), month_start, user_id).await
            }
        }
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
                // In multi-replica cluster mode, never mark Queued jobs interrupted on startup —
                // they may be actively waiting in another healthy replica's fair-use scheduler.
                if job.status == JobStatus::Queued {
                    continue;
                }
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
}

#[derive(Clone)]
pub struct SqliteStore {
    pool: SqlitePool,
}

impl SqliteStore {
    pub async fn connect(db_path: &Path) -> Result<Self> {
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent)?;
        }

        let options = SqliteConnectOptions::new()
            .filename(db_path)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Normal)
            .foreign_keys(true)
            .busy_timeout(std::time::Duration::from_secs(10));

        let pool = SqlitePoolOptions::new()
            .max_connections(8)
            .connect_with(options)
            .await
            .map_err(|e| BurlError::Store(format!("failed to connect sqlite: {e}")))?;

        let store = Self { pool };
        migrations::run_sqlite_migrations(&store.pool).await?;
        Ok(store)
    }

    pub async fn ping(&self) -> Result<()> {
        sqlx::query("SELECT 1")
            .execute(&self.pool)
            .await
            .map_err(|e| BurlError::Store(format!("sqlite health ping failed: {e}")))?;
        Ok(())
    }

    pub async fn applied_migrations(&self) -> Result<Vec<AppliedMigration>> {
        migrations::list_sqlite_migrations(&self.pool).await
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
                ?1, ?2, ?3, ?4, ?5, ?6,
                ?7, ?8, ?9, ?10,
                ?11, ?12, ?13, ?14, ?15,
                ?16, ?17, ?18, ?19, ?20,
                ?21, ?22, ?23, ?24, ?25,
                ?26, ?27, ?28, ?29, ?30,
                ?31, ?32, ?33, ?34, ?35, ?36, ?37, ?38, ?39, ?40,
                ?41, ?42, ?43, ?44, ?45, ?46, ?47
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
        .bind(job.turns as i64)
        .bind(job.input_tokens as i64)
        .bind(job.output_tokens as i64)
        .bind(job.estimated_cost_usd)
        .bind(if job.require_approval { 1_i64 } else { 0_i64 })
        .bind(job.max_turns.map(|v| v as i64))
        .bind(job.max_cost_usd)
        .bind(job.thinking_token_budget.map(|v| v as i64))
        .bind(&job.orchestrator_model)
        .bind(job.orchestrator_thinking_token_budget.map(|v| v as i64))
        .bind(&job.system_prompt)
        .bind(if job.system_prompt_replace { 1_i64 } else { 0_i64 })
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
        .bind(if job.auto_spawn_jobs { 1_i64 } else { 0_i64 })
        .bind(job.auto_spawn_max_depth.map(|v| v as i64))
        .bind(job.auto_spawn_max_children.map(|v| v as i64))
        .bind(job.parent_job_id.map(|u| u.to_string()))
        .bind(job.spawn_depth as i64)
        .bind(job.applied_to_project_at.map(|t| t.to_rfc3339()))
        .bind(&job.applied_commit_sha)
        .execute(&self.pool)
        .await
        .map_err(|e| BurlError::Store(format!("create_job failed: {e}")))?;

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
            WHERE id = ?1
            "#,
        )
        .bind(job_id.to_string())
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| BurlError::Store(format!("get_job failed: {e}")))?;

        row.map(row_to_job).transpose()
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
        .map_err(|e| BurlError::Store(format!("list_jobs failed: {e}")))?;

        rows.into_iter().map(row_to_job).collect()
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
            WHERE comparison_id = ?1
            ORDER BY created_at ASC
            "#,
        )
        .bind(comparison_id.to_string())
        .fetch_all(&self.pool)
        .await
        .map_err(|e| BurlError::Store(format!("list_jobs_for_comparison failed: {e}")))?;

        rows.into_iter().map(row_to_job).collect()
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
            WHERE project_id = ?1
            ORDER BY created_at DESC
            "#,
        )
        .bind(project_id.to_string())
        .fetch_all(&self.pool)
        .await
        .map_err(|e| BurlError::Store(format!("list_jobs_for_project failed: {e}")))?;

        rows.into_iter().map(row_to_job).collect()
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
            WHERE task_id = ?1
            ORDER BY created_at DESC
            "#,
        )
        .bind(task_id.to_string())
        .fetch_all(&self.pool)
        .await
        .map_err(|e| BurlError::Store(format!("list_jobs_for_task failed: {e}")))?;

        rows.into_iter().map(row_to_job).collect()
    }

    pub async fn count_child_jobs(&self, parent_job_id: Uuid) -> Result<u64> {
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM jobs WHERE parent_job_id = ?1")
            .bind(parent_job_id.to_string())
            .fetch_one(&self.pool)
            .await
            .map_err(|e| BurlError::Store(format!("count_child_jobs failed: {e}")))?;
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
            WHERE parent_job_id = ?1
            ORDER BY created_at ASC
            "#,
        )
        .bind(parent_job_id.to_string())
        .fetch_all(&self.pool)
        .await
        .map_err(|e| BurlError::Store(format!("list_child_jobs failed: {e}")))?;

        rows.into_iter().map(row_to_job).collect()
    }

    pub async fn mark_job_applied_to_project(
        &self,
        job_id: Uuid,
        applied_at: DateTime<Utc>,
        commit_sha: Option<&str>,
    ) -> Result<Option<Job>> {
        sqlx::query(
            "UPDATE jobs SET applied_to_project_at = ?2, applied_commit_sha = ?3 WHERE id = ?1",
        )
        .bind(job_id.to_string())
        .bind(applied_at.to_rfc3339())
        .bind(commit_sha)
        .execute(&self.pool)
        .await
        .map_err(|e| BurlError::Store(format!("mark_job_applied_to_project failed: {e}")))?;
        self.get_job(job_id).await
    }

    pub async fn metrics_snapshot(&self) -> Result<StoreMetricsSnapshot> {
        let rows = sqlx::query(
            r#"
            SELECT
                status,
                COUNT(*) AS cnt,
                COALESCE(SUM(input_tokens), 0) AS sum_in,
                COALESCE(SUM(output_tokens), 0) AS sum_out,
                COALESCE(SUM(estimated_cost_usd), 0.0) AS sum_cost
            FROM jobs
            GROUP BY status
            "#,
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|e| BurlError::Store(format!("sqlite metrics_snapshot failed: {e}")))?;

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
            SET workspace_path = ?2, worktree_branch = ?3
            WHERE id = ?1
            "#,
        )
        .bind(job_id.to_string())
        .bind(workspace_path)
        .bind(worktree_branch)
        .execute(&self.pool)
        .await
        .map_err(|e| BurlError::Store(format!("update_job_workspace failed: {e}")))?;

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
                status = ?2,
                started_at = COALESCE(?3, started_at),
                finished_at = CASE WHEN ?7 THEN NULL ELSE COALESCE(?4, finished_at) END,
                exit_code = CASE WHEN ?7 THEN NULL ELSE COALESCE(?5, exit_code) END,
                error_message = CASE WHEN ?7 THEN NULL ELSE COALESCE(?6, error_message) END
            WHERE id = ?1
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
        .map_err(|e| BurlError::Store(format!("update_job_status failed: {e}")))?;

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
                turns = MAX(turns, ?2),
                input_tokens = MAX(input_tokens, ?3),
                output_tokens = MAX(output_tokens, ?4),
                estimated_cost_usd = COALESCE(?5, estimated_cost_usd)
            WHERE id = ?1
            "#,
        )
        .bind(job_id.to_string())
        .bind(turns as i64)
        .bind(input_tokens as i64)
        .bind(output_tokens as i64)
        .bind(estimated_cost_usd)
        .execute(&self.pool)
        .await
        .map_err(|e| BurlError::Store(format!("update_job_telemetry failed: {e}")))?;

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
            SET turns = ?2,
                input_tokens = ?3,
                output_tokens = ?4,
                estimated_cost_usd = ?5
            WHERE id = ?1
            "#,
        )
        .bind(job_id.to_string())
        .bind(turns as i64)
        .bind(input_tokens as i64)
        .bind(output_tokens as i64)
        .bind(estimated_cost_usd)
        .execute(&self.pool)
        .await
        .map_err(|e| BurlError::Store(format!("reset_job_telemetry failed: {e}")))?;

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
            WHERE id = ?1 AND status IN ('succeeded', 'failed', 'cancelled')
            "#,
        )
        .bind(job_id.to_string())
        .execute(&self.pool)
        .await
        .map_err(|e| BurlError::Store(format!("transition_terminal_job_to_queued failed: {e}")))?;

        if res.rows_affected() == 0 {
            return Ok(None);
        }
        self.get_job(job_id).await
    }

    pub async fn save_checkpoint(&self, job_id: Uuid, checkpoint_json: &str) -> Result<()> {
        sqlx::query("UPDATE jobs SET checkpoint_json = ?2 WHERE id = ?1")
            .bind(job_id.to_string())
            .bind(checkpoint_json)
            .execute(&self.pool)
            .await
            .map_err(|e| BurlError::Store(format!("save_checkpoint failed: {e}")))?;
        Ok(())
    }

    pub async fn get_checkpoint(&self, job_id: Uuid) -> Result<Option<String>> {
        let row = sqlx::query("SELECT checkpoint_json FROM jobs WHERE id = ?1")
            .bind(job_id.to_string())
            .fetch_optional(&self.pool)
            .await
            .map_err(|e| BurlError::Store(format!("get_checkpoint failed: {e}")))?;

        Ok(row.and_then(|r| r.get::<Option<String>, _>("checkpoint_json")))
    }

    pub async fn save_turn_checkpoint(&self, cp: &NewTurnCheckpoint<'_>) -> Result<()> {
        sqlx::query(
            r#"
            INSERT INTO job_turn_checkpoints (
                job_id, turn, checkpoint_json, git_head_sha, git_tree_sha,
                input_tokens, output_tokens, estimated_cost_usd, summary, created_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
            ON CONFLICT(job_id, turn) DO UPDATE SET
                checkpoint_json = excluded.checkpoint_json,
                git_head_sha = COALESCE(excluded.git_head_sha, job_turn_checkpoints.git_head_sha),
                git_tree_sha = COALESCE(excluded.git_tree_sha, job_turn_checkpoints.git_tree_sha),
                input_tokens = excluded.input_tokens,
                output_tokens = excluded.output_tokens,
                estimated_cost_usd = excluded.estimated_cost_usd,
                summary = excluded.summary,
                created_at = excluded.created_at
            "#,
        )
        .bind(cp.job_id.to_string())
        .bind(cp.turn as i64)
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
        .map_err(|e| BurlError::Store(format!("save_turn_checkpoint failed: {e}")))?;
        Ok(())
    }

    pub async fn list_turn_checkpoints(&self, job_id: Uuid) -> Result<Vec<TurnCheckpointInfo>> {
        let rows = sqlx::query(
            r#"
            SELECT
                job_id, turn, git_head_sha, git_tree_sha,
                input_tokens, output_tokens, estimated_cost_usd, summary, created_at
            FROM job_turn_checkpoints
            WHERE job_id = ?1
            ORDER BY turn ASC
            "#,
        )
        .bind(job_id.to_string())
        .fetch_all(&self.pool)
        .await
        .map_err(|e| BurlError::Store(format!("list_turn_checkpoints failed: {e}")))?;

        rows.into_iter().map(row_to_turn_checkpoint).collect()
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
            WHERE job_id = ?1 AND turn = ?2
            "#,
        )
        .bind(job_id.to_string())
        .bind(turn as i64)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| BurlError::Store(format!("get_turn_checkpoint failed: {e}")))?;

        match row {
            Some(r) => {
                let cp_json: String = r.get("checkpoint_json");
                let info = row_to_turn_checkpoint(r)?;
                Ok(Some((info, cp_json)))
            }
            None => Ok(None),
        }
    }

    pub async fn truncate_turn_checkpoints_after(&self, job_id: Uuid, turn: u32) -> Result<u64> {
        let res = sqlx::query(
            "DELETE FROM job_turn_checkpoints WHERE job_id = ?1 AND turn > ?2",
        )
        .bind(job_id.to_string())
        .bind(turn as i64)
        .execute(&self.pool)
        .await
        .map_err(|e| BurlError::Store(format!("truncate_turn_checkpoints_after failed: {e}")))?;
        Ok(res.rows_affected())
    }

    pub async fn prune_turn_checkpoints(&self, job_id: Uuid, keep_latest: u32) -> Result<u64> {
        let res = sqlx::query(
            r#"
            DELETE FROM job_turn_checkpoints
            WHERE job_id = ?1
              AND turn > 1
              AND turn NOT IN (
                  SELECT turn FROM job_turn_checkpoints
                  WHERE job_id = ?1
                  ORDER BY turn DESC
                  LIMIT ?2
              )
            "#,
        )
        .bind(job_id.to_string())
        .bind(keep_latest as i64)
        .execute(&self.pool)
        .await
        .map_err(|e| BurlError::Store(format!("prune_turn_checkpoints failed: {e}")))?;
        Ok(res.rows_affected())
    }

    pub async fn delete_job(&self, job_id: Uuid) -> Result<bool> {
        let res = sqlx::query("DELETE FROM jobs WHERE id = ?1")
            .bind(job_id.to_string())
            .execute(&self.pool)
            .await
            .map_err(|e| BurlError::Store(format!("delete_job failed: {e}")))?;

        Ok(res.rows_affected() > 0)
    }

    /// Appends a sequenced event inside an explicit `BEGIN IMMEDIATE` write transaction so
    /// concurrent SQLite writers serialize cleanly via `busy_timeout` without `SQLITE_BUSY`
    /// deferred-upgrade errors or `(job_id, seq)` collisions.
    pub async fn append_event(&self, job_id: Uuid, payload: EventPayload) -> Result<JobEvent> {
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|e| BurlError::Store(format!("begin immediate tx failed: {e}")))?;

        let row = sqlx::query("SELECT last_seq FROM jobs WHERE id = ?1")
            .bind(job_id.to_string())
            .fetch_optional(&mut *tx)
            .await
            .map_err(|e| BurlError::Store(format!("select last_seq failed: {e}")))?;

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
            VALUES (?1, ?2, ?3, ?4)
            "#,
        )
        .bind(job_id.to_string())
        .bind(next_seq as i64)
        .bind(ts.to_rfc3339())
        .bind(payload_json)
        .execute(&mut *tx)
        .await
        .map_err(|e| BurlError::Store(format!("insert job_event failed: {e}")))?;

        sqlx::query("UPDATE jobs SET last_seq = ?2 WHERE id = ?1")
            .bind(job_id.to_string())
            .bind(next_seq as i64)
            .execute(&mut *tx)
            .await
            .map_err(|e| BurlError::Store(format!("update last_seq failed: {e}")))?;

        tx.commit()
            .await
            .map_err(|e| BurlError::Store(format!("commit event tx failed: {e}")))?;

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
            WHERE job_id = ?1 AND seq = ?2
            "#,
        )
        .bind(job_id.to_string())
        .bind(seq as i64)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| BurlError::Store(format!("get_event failed: {e}")))?;

        row.map(row_to_event).transpose()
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
            WHERE job_id = ?1 AND seq > ?2
            ORDER BY seq ASC
            LIMIT ?3
            "#,
        )
        .bind(job_id.to_string())
        .bind(after_seq as i64)
        .bind(limit as i64)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| BurlError::Store(format!("list_events_after failed: {e}")))?;

        rows.into_iter().map(row_to_event).collect()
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
            VALUES (?1, ?2, ?3, ?4)
            ON CONFLICT(namespace, record_key)
            DO UPDATE SET value_json = excluded.value_json, updated_at = excluded.updated_at
            "#,
        )
        .bind(namespace)
        .bind(key)
        .bind(value_json)
        .bind(now)
        .execute(&self.pool)
        .await
        .map_err(|e| BurlError::Store(format!("sqlite upsert_setting failed: {e}")))?;
        Ok(())
    }

    pub async fn get_setting(&self, namespace: &str, key: &str) -> Result<Option<String>> {
        let row = sqlx::query(
            "SELECT value_json FROM settings_records WHERE namespace = ?1 AND record_key = ?2",
        )
        .bind(namespace)
        .bind(key)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| BurlError::Store(format!("sqlite get_setting failed: {e}")))?;
        Ok(row.map(|r| r.get("value_json")))
    }

    pub async fn list_settings(&self, namespace: &str) -> Result<Vec<(String, String)>> {
        let rows = sqlx::query(
            "SELECT record_key, value_json FROM settings_records WHERE namespace = ?1 ORDER BY record_key ASC",
        )
        .bind(namespace)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| BurlError::Store(format!("sqlite list_settings failed: {e}")))?;
        Ok(rows
            .into_iter()
            .map(|r| (r.get("record_key"), r.get("value_json")))
            .collect())
    }

    pub async fn delete_setting(&self, namespace: &str, key: &str) -> Result<bool> {
        let res = sqlx::query(
            "DELETE FROM settings_records WHERE namespace = ?1 AND record_key = ?2",
        )
        .bind(namespace)
        .bind(key)
        .execute(&self.pool)
        .await
        .map_err(|e| BurlError::Store(format!("sqlite delete_setting failed: {e}")))?;
        Ok(res.rows_affected() > 0)
    }
}

pub(crate) fn parse_dt(raw: &str) -> Result<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(raw)
        .map(|dt| dt.with_timezone(&Utc))
        .map_err(|e| BurlError::Store(format!("invalid timestamp '{raw}': {e}")))
}

pub(crate) fn parse_uuid(raw: &str, label: &str) -> Result<Uuid> {
    Uuid::parse_str(raw).map_err(|e| BurlError::Store(format!("invalid {label} uuid '{raw}': {e}")))
}

fn row_to_job(row: sqlx::sqlite::SqliteRow) -> Result<Job> {
    let id_str: String = row.get("id");
    let agent_str: String = row.get("agent");
    let status_str: String = row.get("status");
    let created_str: String = row.get("created_at");
    let started_str: Option<String> = row.get("started_at");
    let finished_str: Option<String> = row.get("finished_at");
    let last_seq: i64 = row.get("last_seq");
    let turns: i64 = row.get("turns");
    let input_tokens: i64 = row.get("input_tokens");
    let output_tokens: i64 = row.get("output_tokens");
    let has_checkpoint: i64 = row.get("has_checkpoint");
    let require_approval: i64 = row.get("require_approval");
    let max_turns: Option<i64> = row.get("max_turns");
    let thinking_token_budget: Option<i64> = row
        .try_get::<Option<i64>, _>("thinking_token_budget")
        .ok()
        .flatten();
    let orchestrator_model: Option<String> = row
        .try_get::<Option<String>, _>("orchestrator_model")
        .ok()
        .flatten();
    let orchestrator_thinking_token_budget: Option<i64> = row
        .try_get::<Option<i64>, _>("orchestrator_thinking_token_budget")
        .ok()
        .flatten();
    let system_prompt: Option<String> = row
        .try_get::<Option<String>, _>("system_prompt")
        .ok()
        .flatten();
    let system_prompt_replace: i64 = row
        .try_get::<i64, _>("system_prompt_replace")
        .unwrap_or(0);
    let auto_spawn_jobs: i64 = row.try_get::<i64, _>("auto_spawn_jobs").unwrap_or(0);
    let auto_spawn_max_depth: Option<i64> = row
        .try_get::<Option<i64>, _>("auto_spawn_max_depth")
        .ok()
        .flatten();
    let auto_spawn_max_children: Option<i64> = row
        .try_get::<Option<i64>, _>("auto_spawn_max_children")
        .ok()
        .flatten();
    let parent_job_id = row
        .try_get::<Option<String>, _>("parent_job_id")
        .ok()
        .flatten()
        .and_then(|s| Uuid::parse_str(s.trim()).ok());
    let spawn_depth: i64 = row.try_get::<i64, _>("spawn_depth").unwrap_or(0);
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
        has_checkpoint: has_checkpoint != 0,
        require_approval: require_approval != 0,
        max_turns: max_turns.and_then(|v| u32::try_from(v).ok()),
        max_cost_usd: row.get("max_cost_usd"),
        thinking_token_budget: thinking_token_budget.and_then(|v| u32::try_from(v).ok()),
        orchestrator_model,
        orchestrator_thinking_token_budget: orchestrator_thinking_token_budget
            .and_then(|v| u32::try_from(v).ok()),
        system_prompt,
        system_prompt_replace: system_prompt_replace != 0,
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
        auto_spawn_jobs: auto_spawn_jobs != 0,
        auto_spawn_max_depth: auto_spawn_max_depth.and_then(|v| u32::try_from(v).ok()),
        auto_spawn_max_children: auto_spawn_max_children.and_then(|v| u32::try_from(v).ok()),
        parent_job_id,
        spawn_depth: spawn_depth.max(0) as u32,
        applied_to_project_at,
        applied_commit_sha,
    })
}

fn row_to_turn_checkpoint(row: sqlx::sqlite::SqliteRow) -> Result<TurnCheckpointInfo> {
    let job_id_str: String = row.get("job_id");
    let turn: i64 = row.get("turn");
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

fn row_to_event(row: sqlx::sqlite::SqliteRow) -> Result<JobEvent> {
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
    use chrono::Duration as ChronoDuration;

    fn test_db_path(label: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("burl-store-test-{label}-{}.db", Uuid::new_v4()))
    }

    fn make_job(status: JobStatus, created_at: DateTime<Utc>, finished_at: Option<DateTime<Utc>>) -> Job {
        Job {
            id: Uuid::new_v4(),
            title: "Test".to_string(),
            prompt: "Do work".to_string(),
            agent: AgentKind::CustomShell,
            runtime_plugin_id: None,
            repo_path: "/tmp/repo".to_string(),
            base_branch: None,
            worktree_branch: None,
            workspace_path: None,
            command_override: None,
            model: None,
            status,
            exit_code: None,
            error_message: None,
            created_at,
            started_at: Some(created_at),
            finished_at,
            last_seq: 0,
            turns: 2,
            input_tokens: 100,
            output_tokens: 50,
            estimated_cost_usd: Some(0.05),
            has_checkpoint: false,
            require_approval: false,
            max_turns: None,
            max_cost_usd: None,
            thinking_token_budget: None,
            orchestrator_model: None,
            orchestrator_thinking_token_budget: None,
            system_prompt: None,
            system_prompt_replace: false,
            created_by: None,
            created_by_name: None,
            visibility: JobVisibility::Shared,
            comparison_id: None,
            project_id: None,
            task_id: None,
            runner_tags: Vec::new(),
            queue: None,
            assigned_node_id: None,
            assigned_node_name: None,
            auto_spawn_jobs: false,
            auto_spawn_max_depth: None,
            auto_spawn_max_children: None,
            parent_job_id: None,
            spawn_depth: 0,
            applied_to_project_at: None,
            applied_commit_sha: None,
        }
    }

    #[tokio::test]
    async fn sqlite_migrations_are_versioned_idempotent_and_upgrade_legacy_schema() {
        let path = test_db_path("legacy-upgrade");

        // 1. Seed a legacy Phase 1 database without `schema_migrations` or Phase 2/3/5 columns
        {
            let options = SqliteConnectOptions::new()
                .filename(&path)
                .create_if_missing(true);
            let pool = SqlitePoolOptions::new()
                .max_connections(1)
                .connect_with(options)
                .await
                .unwrap();
            sqlx::query(
                r#"
                CREATE TABLE jobs (
                    id TEXT PRIMARY KEY NOT NULL,
                    title TEXT NOT NULL,
                    prompt TEXT NOT NULL,
                    agent TEXT NOT NULL,
                    repo_path TEXT NOT NULL,
                    base_branch TEXT,
                    worktree_branch TEXT,
                    workspace_path TEXT,
                    command_override TEXT,
                    model TEXT,
                    status TEXT NOT NULL,
                    exit_code INTEGER,
                    error_message TEXT,
                    created_at TEXT NOT NULL,
                    started_at TEXT,
                    finished_at TEXT,
                    last_seq INTEGER NOT NULL DEFAULT 0
                );
                "#,
            )
            .execute(&pool)
            .await
            .unwrap();
            pool.close().await;
        }

        // 2. Connect via SqliteStore — should run migrations 1..=LATEST_SCHEMA_VERSION cleanly
        let store = SqliteStore::connect(&path).await.unwrap();
        store.ping().await.unwrap();
        let applied = store.applied_migrations().await.unwrap();
        assert_eq!(applied.len() as i64, LATEST_SCHEMA_VERSION);
        assert_eq!(applied.last().unwrap().version, LATEST_SCHEMA_VERSION);

        // 3. Reconnecting must be idempotent
        let store2 = SqliteStore::connect(&path).await.unwrap();
        let applied2 = store2.applied_migrations().await.unwrap();
        assert_eq!(applied, applied2);

        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn sqlite_append_event_serializes_concurrent_writers() {
        let path = test_db_path("concurrent-events");
        let store = SqliteStore::connect(&path).await.unwrap();
        let job = make_job(JobStatus::Running, Utc::now(), None);
        let job_id = job.id;
        store.create_job(&job).await.unwrap();

        let mut handles = Vec::new();
        for i in 0..24 {
            let s = store.clone();
            handles.push(tokio::spawn(async move {
                s.append_event(
                    job_id,
                    EventPayload::SystemNotice {
                        level: NoticeLevel::Info,
                        message: format!("event-{i}"),
                    },
                )
                .await
            }));
        }

        let mut seqs = Vec::new();
        for h in handles {
            let ev = h.await.unwrap().expect("concurrent append_event must succeed");
            seqs.push(ev.seq);
        }
        seqs.sort_unstable();
        let expected: Vec<u64> = (1..=24).collect();
        assert_eq!(seqs, expected);

        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn retention_selects_old_and_excess_terminal_jobs_only() {
        let path = test_db_path("retention");
        let store = JobStore::connect_sqlite(&path).await.unwrap();
        let now = Utc::now();

        let active_old = make_job(JobStatus::Running, now - ChronoDuration::days(30), None);
        let term_recent_1 = make_job(
            JobStatus::Succeeded,
            now - ChronoDuration::hours(2),
            Some(now - ChronoDuration::hours(1)),
        );
        let term_recent_2 = make_job(
            JobStatus::Failed,
            now - ChronoDuration::hours(4),
            Some(now - ChronoDuration::hours(3)),
        );
        let term_old = make_job(
            JobStatus::Cancelled,
            now - ChronoDuration::days(10),
            Some(now - ChronoDuration::days(10)),
        );

        for j in [&active_old, &term_recent_1, &term_recent_2, &term_old] {
            store.create_job(j).await.unwrap();
        }

        let cutoff = now - ChronoDuration::days(7);
        let expired = store
            .list_expired_terminal_jobs(Some(cutoff), Some(1))
            .await
            .unwrap();
        let expired_ids: HashSet<Uuid> = expired.iter().map(|j| j.id).collect();

        // active_old is NEVER expired; term_recent_1 is kept (newest 1); term_recent_2 & term_old are expired
        assert!(!expired_ids.contains(&active_old.id));
        assert!(!expired_ids.contains(&term_recent_1.id));
        assert!(expired_ids.contains(&term_recent_2.id));
        assert!(expired_ids.contains(&term_old.id));

        let snap = store.metrics_snapshot().await.unwrap();
        assert_eq!(snap.active_jobs, 1);
        assert_eq!(snap.total_input_tokens, 400);
        assert_eq!(snap.total_output_tokens, 200);
        assert!((snap.total_estimated_cost_usd - 0.20).abs() < 1e-6);

        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn sqlite_settings_records_crud_works() {
        let path = test_db_path("settings");
        let store = SqliteStore::connect(&path).await.unwrap();

        store
            .upsert_setting("git_credentials", "cred-1", r#"{"host":"github.com"}"#)
            .await
            .unwrap();
        store
            .upsert_setting("git_credentials", "cred-2", r#"{"host":"gitlab.com"}"#)
            .await
            .unwrap();
        store
            .upsert_setting("git_credentials", "cred-1", r#"{"host":"github.example"}"#)
            .await
            .unwrap();

        assert_eq!(
            store.get_setting("git_credentials", "cred-1").await.unwrap().as_deref(),
            Some(r#"{"host":"github.example"}"#)
        );
        let all = store.list_settings("git_credentials").await.unwrap();
        assert_eq!(all.len(), 2);
        assert!(store.delete_setting("git_credentials", "cred-1").await.unwrap());
        assert!(!store.delete_setting("git_credentials", "cred-1").await.unwrap());
        assert_eq!(store.list_settings("git_credentials").await.unwrap().len(), 1);

        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn sqlite_audit_chain_survives_job_delete_and_supports_filters_and_retention() {
        use burl_core::{ApprovalOutcome, FileChangeKind, PolicyAction};

        let path = test_db_path("audit-chain");
        let store = JobStore::connect_sqlite(&path).await.unwrap();
        let now = Utc::now();
        let job = make_job(JobStatus::Succeeded, now, Some(now));
        let job_id = job.id;
        store.create_job(&job).await.unwrap();

        let cmd = store
            .append_command_run(NewCommandRun {
                job_id,
                job_title: job.title.clone(),
                repo_path: "/workspace/my-app".into(),
                agent: AgentKind::Native,
                event_seq: Some(3),
                turn: Some(1),
                tool_call_id: Some("tc-1".into()),
                tool_name: "run_command".into(),
                command: "cargo test --workspace".into(),
                working_dir: Some("/workspace/my-app".into()),
                started_at: now - ChronoDuration::days(10),
                finished_at: Some(now - ChronoDuration::days(10)),
                duration_ms: Some(420),
                exit_code: Some(0),
                output_excerpt: Some("test result: ok".into()),
                approval_outcome: ApprovalOutcome::Auto,
                policy_action: Some(PolicyAction::Allow),
                policy_rule: None,
                actor_id: None,
                actor_name: None,
            })
            .await
            .unwrap();
        assert_eq!(cmd.chain_seq, 1);

        let fc = store
            .append_file_change(NewFileChange {
                job_id,
                job_title: job.title.clone(),
                repo_path: "/workspace/my-app".into(),
                agent: AgentKind::Native,
                event_seq: Some(5),
                turn: Some(1),
                tool_call_id: Some("tc-2".into()),
                source: "tool:edit_file".into(),
                change_kind: FileChangeKind::Modified,
                path: "src/main.rs".into(),
                old_path: None,
                before_sha256: Some("aaa".into()),
                after_sha256: Some("bbb".into()),
                added_lines: 4,
                removed_lines: 1,
                diff_patch: Some("-old
+new
".into()),
                approval_outcome: ApprovalOutcome::Approved,
                policy_action: Some(PolicyAction::RequireApproval),
                policy_rule: Some("Protect main".into()),
                actor_id: None,
                actor_name: None,
                created_at: now,
            })
            .await
            .unwrap();
        assert_eq!(fc.chain_seq, 2);
        assert_eq!(fc.prev_hash, cmd.entry_hash);

        // Deleting the job must NOT delete audit trail records (independent retention)
        store.delete_job(job_id).await.unwrap();
        assert!(store.get_job(job_id).await.unwrap().is_none());

        let summary = store.get_job_audit(job_id).await.unwrap();
        assert!(summary.chain.valid, "{:?}", summary.chain);
        assert_eq!(summary.chain.total_entries, 2);
        assert_eq!(summary.commands.len(), 1);
        assert_eq!(summary.file_changes.len(), 1);

        // Cross-job glob + substring filters
        let filtered_files = store
            .list_file_changes(&AuditQueryFilter {
                path_glob: Some("src/*.rs".into()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(filtered_files.len(), 1);

        let filtered_cmds = store
            .list_command_runs(&AuditQueryFilter {
                command: Some("cargo test".into()),
                exit_status: Some("ok".into()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(filtered_cmds.len(), 1);

        // Whole-job audit retention must NOT prune a job mid-chain when it still has
        // entries newer than the cutoff (otherwise seq 1 is deleted and chain breaks).
        let pruned_partial = store
            .prune_audit_records_before(now - ChronoDuration::days(5))
            .await
            .unwrap();
        assert_eq!(pruned_partial, 0);
        assert!(store.get_job_audit(job_id).await.unwrap().chain.valid);

        // Once the entire job is older than the cutoff, all entries for that job are pruned together.
        let pruned_whole = store
            .prune_audit_records_before(now + ChronoDuration::seconds(60))
            .await
            .unwrap();
        assert_eq!(pruned_whole, 2);

        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn sqlite_identity_sessions_pats_audit_and_templates_work() {
        let path = test_db_path("identity-rbac");
        let store = JobStore::connect_sqlite(&path).await.unwrap();
        let now = Utc::now();

        let alice = store
            .upsert_oidc_user(
                "https://idp.example.com",
                "sub-alice",
                "alice",
                "Alice Admin",
                Some("alice@example.com"),
                None,
                Some(Role::Admin),
                Role::Viewer,
            )
            .await
            .unwrap();
        assert_eq!(alice.role, Role::Admin);

        let updated = store
            .update_user_role_and_status(alice.id, Some(Role::Developer), None)
            .await
            .unwrap();
        assert_eq!(updated.role, Role::Developer);

        // Session create, resolve, delete
        let sess = SessionRecord {
            id: Uuid::new_v4(),
            user_id: alice.id,
            token_hash: "sess-hash-1".into(),
            created_at: now,
            expires_at: now + ChronoDuration::hours(2),
            last_seen_at: now,
            user_agent: Some("test-ua".into()),
            ip_address: Some("127.0.0.1".into()),
        };
        store.create_session(&sess).await.unwrap();
        let (resolved_sess, resolved_user) = store
            .resolve_session_by_hash("sess-hash-1")
            .await
            .unwrap()
            .expect("session should resolve");
        assert_eq!(resolved_sess.id, sess.id);
        assert_eq!(resolved_user.id, alice.id);
        assert!(store.delete_session_by_hash("sess-hash-1").await.unwrap());
        assert!(store.resolve_session_by_hash("sess-hash-1").await.unwrap().is_none());

        // PAT create, resolve, revoke
        let pat = store
            .create_api_token(
                Uuid::new_v4(),
                alice.id,
                "CI runner",
                "burl_pat_abcd",
                "pat-hash-1",
                &["jobs:write".into()],
                Some(now + ChronoDuration::days(30)),
            )
            .await
            .unwrap();
        assert_eq!(store.list_user_api_tokens(alice.id).await.unwrap().len(), 1);
        let (resolved_pat, pat_user) = store
            .resolve_api_token_by_hash("pat-hash-1")
            .await
            .unwrap()
            .expect("pat should resolve");
        assert_eq!(resolved_pat.id, pat.id);
        assert_eq!(pat_user.id, alice.id);
        assert!(store.revoke_api_token(pat.id, Some(alice.id)).await.unwrap());
        assert!(store.resolve_api_token_by_hash("pat-hash-1").await.unwrap().is_none());

        // Control-plane audit log
        let ev = store
            .append_audit_event(NewControlPlaneAuditEvent {
                actor_id: Some(alice.id),
                actor_name: Some("Alice Admin".into()),
                actor_role: Some(Role::Developer),
                action: "token.create".into(),
                target_type: Some("api_token".into()),
                target_id: Some(pat.id.to_string()),
                summary: "Created PAT CI runner".into(),
                metadata: serde_json::json!({"name": "CI runner"}),
                ip_address: Some("127.0.0.1".into()),
            })
            .await
            .unwrap();
        let events = store.list_audit_events(Some("token"), None, 50).await.unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].id, ev.id);

        // User job templates
        let tpl = UserJobTemplate {
            id: "tpl-1".into(),
            user_id: alice.id,
            name: "Security Audit".into(),
            description: Some("Check auth".into()),
            agent: AgentKind::Native,
            prompt: "Audit auth middleware".into(),
            model: None,
            require_approval: true,
            max_turns: Some(15),
            max_cost_usd: Some(2.0),
            thinking_token_budget: Some(8196),
            orchestrator_model: Some("anthropic/claude-opus-4".into()),
            orchestrator_thinking_token_budget: Some(16384),
            system_prompt: Some("Be extra concise.".into()),
            system_prompt_replace: true,
            auto_spawn_jobs: true,
            auto_spawn_max_depth: Some(3),
            auto_spawn_max_children: Some(4),
            visibility: JobVisibility::Private,
            created_at: now,
            updated_at: now,
        };
        store.upsert_user_template(&tpl).await.unwrap();
        let tpls = store.list_user_templates(alice.id).await.unwrap();
        assert_eq!(tpls.len(), 1);
        assert_eq!(tpls[0].visibility, JobVisibility::Private);
        assert_eq!(tpls[0].thinking_token_budget, Some(8196));
        assert_eq!(
            tpls[0].orchestrator_model.as_deref(),
            Some("anthropic/claude-opus-4")
        );
        assert_eq!(tpls[0].orchestrator_thinking_token_budget, Some(16384));
        assert!(store.delete_user_template(alice.id, "tpl-1").await.unwrap());
        assert!(store.list_user_templates(alice.id).await.unwrap().is_empty());

        let _ = std::fs::remove_file(&path);
    }


    #[tokio::test]
    async fn sqlite_pipelines_runs_steps_and_artifacts_work() {
        use burl_core::{
            ArtifactStorageKind, PipelineDefinition, PipelineStepKind, PipelineStepStatus,
            PipelineTriggerKind,
        };
        let path = std::env::temp_dir().join(format!("burl-pipelines-{}.db", Uuid::new_v4()));
        let store = JobStore::connect_sqlite(&path).await.unwrap();
        let now = Utc::now();

        let def = PipelineDefinition::from_yaml(
            r#"
name: RAG Test
steps:
  - key: ingest
    agent: custom-shell
    prompt: echo ingest
  - key: eval
    agent: custom-shell
    depends_on: [ingest]
    prompt: echo eval
"#,
        )
        .unwrap();

        let pipeline = Pipeline {
            id: Uuid::new_v4(),
            name: def.name.clone(),
            description: Some("Test RAG".into()),
            repo_path: Some("/tmp/repo".into()),
            base_branch: Some("main".into()),
            source_path: Some(".burl/pipelines/rag.yaml".into()),
            definition: def,
            yaml_source: None,
            schedule_cron: Some("0 * * * *".into()),
            schedule_enabled: true,
            next_run_at: Some(now - chrono::Duration::minutes(1)),
            webhook_enabled: true,
            webhook_secret_configured: true,
            visibility: JobVisibility::Shared,
            created_by: None,
            created_by_name: Some("Tester".into()),
            created_at: now,
            updated_at: now,
            last_run_at: None,
            project_id: None,
        };
        store
            .upsert_pipeline(&pipeline, Some(Some("enc-secret")))
            .await
            .unwrap();

        let (loaded, sec) = store.get_pipeline(pipeline.id).await.unwrap().unwrap();
        assert_eq!(loaded.name, "RAG Test");
        assert!(loaded.webhook_secret_configured);
        assert_eq!(sec.as_deref(), Some("enc-secret"));

        let due = store.list_due_scheduled_pipelines(now).await.unwrap();
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].id, pipeline.id);

        let run_id = Uuid::new_v4();
        let run = PipelineRun {
            id: run_id,
            pipeline_id: pipeline.id,
            pipeline_name: pipeline.name.clone(),
            status: PipelineRunStatus::Running,
            trigger_kind: PipelineTriggerKind::Manual,
            trigger_actor: Some("Tester".into()),
            trigger_payload: Some(serde_json::json!({"ref": "refs/heads/main"})),
            inputs: std::collections::HashMap::from([("k".into(), "v".into())]),
            visibility: JobVisibility::Shared,
            created_by: None,
            created_by_name: Some("Tester".into()),
            created_at: now,
            started_at: Some(now),
            finished_at: None,
            error_message: None,
        };
        let mut step = PipelineStepRun {
            id: Uuid::new_v4(),
            run_id,
            step_key: "ingest".into(),
            step_name: "ingest".into(),
            kind: PipelineStepKind::Job,
            status: PipelineStepStatus::Pending,
            job_id: None,
            attempt: 0,
            max_retries: 1,
            outputs: serde_json::json!({}),
            approval_note: None,
            approved_by_id: None,
            approved_by_name: None,
            started_at: None,
            finished_at: None,
            error_message: None,
        };
        store
            .create_pipeline_run(&run, std::slice::from_ref(&step))
            .await
            .unwrap();

        step.status = PipelineStepStatus::Succeeded;
        step.attempt = 1;
        step.outputs = serde_json::json!({"docs": 12});
        store.update_pipeline_step(&step).await.unwrap();
        let steps = store.list_pipeline_steps(run_id).await.unwrap();
        assert_eq!(steps.len(), 1);
        assert_eq!(steps[0].outputs["docs"], 12);

        let art = PipelineArtifact {
            id: Uuid::new_v4(),
            run_id,
            step_key: "ingest".into(),
            job_id: None,
            name: "eval.json".into(),
            content_type: "application/json".into(),
            size_bytes: 14,
            sha256: "abc123".into(),
            storage_kind: ArtifactStorageKind::Local,
            storage_uri: "/tmp/eval.json".into(),
            metadata: serde_json::json!({}),
            created_at: now,
        };
        store.create_pipeline_artifact(&art).await.unwrap();
        let arts = store
            .list_pipeline_artifacts(run_id, Some("ingest"))
            .await
            .unwrap();
        assert_eq!(arts.len(), 1);
        assert_eq!(arts[0].name, "eval.json");
        assert!(store.delete_pipeline(pipeline.id).await.unwrap());

        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn sqlite_turn_checkpoints_persist_list_and_truncate() {
        let path = test_db_path("turn-checkpoints");
        let store = JobStore::connect_sqlite(&path).await.unwrap();
        let job = make_job(JobStatus::Running, Utc::now(), None);
        store.create_job(&job).await.unwrap();

        for turn in 1..=3_u32 {
            store
                .save_turn_checkpoint(&NewTurnCheckpoint {
                    job_id: job.id,
                    turn,
                    checkpoint_json: &format!("{{\"turn\":{turn}}}"),
                    git_head_sha: Some("1111111111111111111111111111111111111111"),
                    git_tree_sha: Some(&format!("{turn:040x}")),
                    input_tokens: u64::from(turn) * 100,
                    output_tokens: u64::from(turn) * 40,
                    estimated_cost_usd: Some(f64::from(turn) * 0.01),
                    summary: Some(&format!("Turn {turn} summary")),
                })
                .await
                .unwrap();
        }

        let listed = store.list_turn_checkpoints(job.id).await.unwrap();
        assert_eq!(listed.len(), 3);
        assert_eq!(listed[1].turn, 2);
        assert_eq!(listed[1].summary.as_deref(), Some("Turn 2 summary"));

        let (meta, raw) = store.get_turn_checkpoint(job.id, 2).await.unwrap().unwrap();
        assert_eq!(meta.turn, 2);
        assert_eq!(raw, "{\"turn\":2}");

        let removed = store.truncate_turn_checkpoints_after(job.id, 2).await.unwrap();
        assert_eq!(removed, 1);
        assert_eq!(store.list_turn_checkpoints(job.id).await.unwrap().len(), 2);

        let _ = std::fs::remove_file(&path);
    }
    #[tokio::test]
    async fn sqlite_comparisons_crud_and_linked_jobs_work() {
        let dir = std::env::temp_dir().join(format!("burl-cmp-test-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("test.db");
        let store = JobStore::connect_sqlite(&db).await.unwrap();

        let cmp_id = Uuid::new_v4();
        let cmp = JobComparison {
            id: cmp_id,
            title: "Arena: Implement dark mode".to_string(),
            prompt: "Add dark mode toggle".to_string(),
            repo_path: "/tmp/repo".to_string(),
            base_branch: Some("main".to_string()),
            winner_job_id: None,
            created_by: None,
            created_by_name: Some("alice".to_string()),
            visibility: JobVisibility::Shared,
            created_at: Utc::now(),
            resolved_at: None,
            project_id: None,
        };
        store.create_comparison(&cmp).await.unwrap();

        let mut j1 = make_job(JobStatus::Succeeded, Utc::now(), Some(Utc::now()));
        j1.comparison_id = Some(cmp_id);
        let mut j2 = make_job(JobStatus::Succeeded, Utc::now(), Some(Utc::now()));
        j2.comparison_id = Some(cmp_id);
        store.create_job(&j1).await.unwrap();
        store.create_job(&j2).await.unwrap();

        let linked = store.list_jobs_for_comparison(cmp_id).await.unwrap();
        assert_eq!(linked.len(), 2);
        assert_eq!(linked[0].comparison_id, Some(cmp_id));

        let promoted = store
            .set_comparison_winner(cmp_id, j2.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(promoted.winner_job_id, Some(j2.id));
        assert!(promoted.resolved_at.is_some());

        let all = store.list_comparisons().await.unwrap();
        assert_eq!(all.len(), 1);
        assert!(store.delete_comparison(cmp_id).await.unwrap());
        assert!(store.get_comparison(cmp_id).await.unwrap().is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn sqlite_usage_analytics_and_monthly_spend_work() {
        let dir = std::env::temp_dir().join(format!("burl-analytics-test-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("burl.db");
        let store = JobStore::connect_sqlite(&db_path).await.unwrap();

        let now = Utc::now();
        let alice = Uuid::new_v4();
        let bob = Uuid::new_v4();

        let mut j1 = make_job(JobStatus::Succeeded, now - chrono::Duration::hours(2), Some(now - chrono::Duration::hours(1)));
        j1.started_at = Some(now - chrono::Duration::hours(2));
        j1.agent = AgentKind::Native;
        j1.model = Some("claude-sonnet-4".into());
        j1.repo_path = "/repos/api".into();
        j1.turns = 6;
        j1.input_tokens = 12_000;
        j1.output_tokens = 3_000;
        j1.estimated_cost_usd = Some(0.45);
        j1.created_by = Some(alice);
        j1.created_by_name = Some("Alice".into());
        store.create_job(&j1).await.unwrap();

        let mut j2 = make_job(JobStatus::Failed, now - chrono::Duration::minutes(30), Some(now - chrono::Duration::minutes(20)));
        j2.started_at = Some(now - chrono::Duration::minutes(30));
        j2.agent = AgentKind::Plugin;
        j2.runtime_plugin_id = Some("codex".into());
        j2.model = Some("gpt-5".into());
        j2.repo_path = "/repos/web".into();
        j2.turns = 3;
        j2.input_tokens = 8_000;
        j2.output_tokens = 1_500;
        j2.estimated_cost_usd = Some(0.25);
        j2.created_by = Some(bob);
        j2.created_by_name = Some("Bob".into());
        j2.visibility = JobVisibility::Private;
        store.create_job(&j2).await.unwrap();

        // Admin sees both jobs
        let admin_buckets = store
            .query_usage_analytics(&UsageAnalyticsFilter {
                since: now - chrono::Duration::days(7),
                until: now + chrono::Duration::minutes(1),
                days: 7,
                viewer_user_id: Some(alice),
                is_admin: true,
                repo: None,
                agent: None,
                model: None,
                user_id: None,
            })
            .await
            .unwrap();
        assert_eq!(admin_buckets.totals.total_jobs, 2);
        assert_eq!(admin_buckets.totals.succeeded_jobs, 1);
        assert_eq!(admin_buckets.totals.failed_jobs, 1);
        assert!((admin_buckets.totals.success_rate_pct - 50.0).abs() < 0.01);
        assert!((admin_buckets.totals.total_cost_usd - 0.70).abs() < 0.001);
        assert_eq!(admin_buckets.daily.len(), 7);
        assert_eq!(admin_buckets.by_agent.len(), 2);
        assert_eq!(admin_buckets.by_model.len(), 2);
        assert_eq!(admin_buckets.by_repo.len(), 2);

        // Non-admin Alice does not see Bob's private job
        let alice_buckets = store
            .query_usage_analytics(&UsageAnalyticsFilter {
                since: now - chrono::Duration::days(7),
                until: now + chrono::Duration::minutes(1),
                days: 7,
                viewer_user_id: Some(alice),
                is_admin: false,
                repo: None,
                agent: None,
                model: None,
                user_id: None,
            })
            .await
            .unwrap();
        assert_eq!(alice_buckets.totals.total_jobs, 1);
        assert!((alice_buckets.totals.total_cost_usd - 0.45).abs() < 0.001);

        // Monthly spend totals
        let month_start = burl_core::utc_month_start(now);
        let (global_spent, alice_spent) = store
            .monthly_spend_totals(month_start, Some(alice))
            .await
            .unwrap();
        assert!((global_spent - 0.70).abs() < 0.001);
        assert!((alice_spent - 0.45).abs() < 0.001);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn sqlite_projects_and_tasks_crud_and_unlink_on_delete() {
        let dir = std::env::temp_dir().join(format!("burl-proj-test-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("test.db");
        let store = JobStore::connect_sqlite(&db).await.unwrap();

        let now = Utc::now();
        let proj = Project {
            id: Uuid::new_v4(),
            slug: "demo-app".to_string(),
            name: "Demo App".to_string(),
            description: Some("Sample uploaded project".to_string()),
            source_kind: burl_core::ProjectSourceKind::Upload,
            repo_url: None,
            default_branch: Some("main".to_string()),
            workspace_path: dir.join("demo-app").display().to_string(),
            visibility: JobVisibility::Shared,
            created_by: None,
            created_by_name: Some("Tester".to_string()),
            created_at: now,
            updated_at: now,
        };
        store.create_project(&proj).await.unwrap();
        assert_eq!(store.list_projects().await.unwrap().len(), 1);
        assert_eq!(
            store.get_project_by_slug("demo-app").await.unwrap().unwrap().id,
            proj.id
        );

        let task = ProjectTask {
            id: Uuid::new_v4(),
            project_id: proj.id,
            title: "Add health endpoint".to_string(),
            description: "Expose GET /healthz".to_string(),
            status: burl_core::ProjectTaskStatus::Todo,
            priority: burl_core::ProjectTaskPriority::High,
            labels: vec!["backend".to_string()],
            default_agent: Some(AgentKind::Native),
            default_model: None,
            base_branch: Some("main".to_string()),
            latest_job_id: None,
            created_by: None,
            created_by_name: Some("Tester".to_string()),
            created_at: now,
            updated_at: now,
        };
        store.create_project_task(&task).await.unwrap();
        assert_eq!(store.list_project_tasks(proj.id).await.unwrap().len(), 1);

        let mut job = make_job(JobStatus::Succeeded, now, Some(now));
        job.project_id = Some(proj.id);
        job.task_id = Some(task.id);
        store.create_job(&job).await.unwrap();

        assert_eq!(store.list_jobs_for_project(proj.id).await.unwrap().len(), 1);
        assert_eq!(store.list_jobs_for_task(task.id).await.unwrap().len(), 1);

        // Deleting project deletes tasks and unlinks jobs cleanly
        assert!(store.delete_project(proj.id).await.unwrap());
        assert!(store.get_project(proj.id).await.unwrap().is_none());
        assert!(store.list_project_tasks(proj.id).await.unwrap().is_empty());
        let reloaded_job = store.get_job(job.id).await.unwrap().unwrap();
        assert_eq!(reloaded_job.project_id, None);
        assert_eq!(reloaded_job.task_id, None);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn sqlite_local_password_and_ldap_users_roundtrip() {
        let dir = std::env::temp_dir().join(format!("burl-ldap-local-test-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("burl.db");
        let store = JobStore::connect_sqlite(&path).await.unwrap();

        assert!(!store.has_password_users().await.unwrap());

        let local_user = User {
            id: Uuid::new_v4(),
            username: "alice".to_string(),
            display_name: "Alice Local".to_string(),
            email: Some("alice@example.com".to_string()),
            avatar_url: None,
            role: Role::Admin,
            auth_source: "local".to_string(),
            oidc_subject: None,
            oidc_issuer: None,
            ldap_dn: None,
            has_password: true,
            disabled: false,
            created_at: Utc::now(),
            last_login_at: None,
        };
        store
            .create_user_with_password(&local_user, Some("$pbkdf2-sha256$i=600000$salt$hash"))
            .await
            .unwrap();
        assert!(store.has_password_users().await.unwrap());

        let (by_email, hash) = store
            .get_user_credentials("ALICE@EXAMPLE.COM")
            .await
            .unwrap()
            .expect("lookup by email");
        assert_eq!(by_email.id, local_user.id);
        assert!(by_email.has_password);
        assert_eq!(by_email.auth_source, "local");
        assert_eq!(hash.as_deref(), Some("$pbkdf2-sha256$i=600000$salt$hash"));

        let cleared = store.set_user_password_hash(local_user.id, None).await.unwrap();
        assert!(!cleared.has_password);
        assert!(!store.has_password_users().await.unwrap());

        let ldap_user = store
            .upsert_ldap_user(
                "uid=bob,ou=people,dc=example,dc=com",
                "bob",
                "Bob LDAP",
                Some("bob@example.com"),
                Some(Role::Operator),
                Role::Developer,
            )
            .await
            .unwrap();
        assert_eq!(ldap_user.auth_source, "ldap");
        assert_eq!(ldap_user.role, Role::Operator);
        assert_eq!(
            ldap_user.ldap_dn.as_deref(),
            Some("uid=bob,ou=people,dc=example,dc=com")
        );

        // Subsequent LDAP login updates role/display_name in place without duplicating user
        let ldap_updated = store
            .upsert_ldap_user(
                "UID=bob,OU=people,DC=example,DC=com",
                "bob",
                "Bob Updated",
                Some("bob2@example.com"),
                Some(Role::Admin),
                Role::Developer,
            )
            .await
            .unwrap();
        assert_eq!(ldap_updated.id, ldap_user.id);
        assert_eq!(ldap_updated.role, Role::Admin);
        assert_eq!(ldap_updated.display_name, "Bob Updated");

        assert!(store.delete_user(ldap_user.id).await.unwrap());
        assert!(store.get_user(ldap_user.id).await.unwrap().is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn sqlite_runner_nodes_crud_and_job_assignment_persist() {
        let dir = std::env::temp_dir().join(format!("burl-store-nodes-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = JobStore::connect_sqlite(&dir.join("burl.db")).await.unwrap();

        let node_id = Uuid::new_v4();
        let node = burl_core::RunnerNode {
            id: node_id,
            name: "gpu-box-01".into(),
            token_prefix: "burl_node_ab".into(),
            tags: vec!["gpu".into(), "linux".into()],
            assigned_queues: vec!["gpu".into()],
            assigned_users: vec!["alice".into()],
            executor: "local".into(),
            max_concurrency: 6,
            draining: false,
            status: burl_core::RunnerNodeStatus::Offline,
            active_jobs: 0,
            os: None,
            arch: None,
            hostname: None,
            version: None,
            container_cli: None,
            available_agents: Vec::new(),
            last_heartbeat_at: None,
            created_at: Utc::now(),
        };
        store
            .create_runner_node(&node, "hash-abc123")
            .await
            .unwrap();
        assert_eq!(node.name, "gpu-box-01");
        assert_eq!(node.tags, vec!["gpu", "linux"]);
        assert_eq!(node.max_concurrency, 6);
        assert!(!node.draining);

        let resolved = store
            .resolve_runner_node_by_token_hash("hash-abc123")
            .await
            .unwrap()
            .expect("node resolved by token hash");
        assert_eq!(resolved.id, node_id);

        let updated = store
            .update_runner_node_runtime(
                node_id,
                &burl_core::RunnerNodeRuntimeUpdate {
                    executor: "docker".into(),
                    os: Some("linux".into()),
                    arch: Some("x86_64".into()),
                    hostname: Some("gpu-host".into()),
                    version: Some("1.6.0".into()),
                    container_cli: Some("docker".into()),
                    available_agents: vec!["native".into(), "claude".into()],
                    tags: Some(vec!["gpu".into(), "linux".into(), "docker".into()]),
                    max_concurrency: Some(8),
                },
            )
            .await
            .unwrap();
        assert_eq!(updated.executor, "docker");
        assert_eq!(updated.container_cli.as_deref(), Some("docker"));
        assert_eq!(updated.max_concurrency, 8);
        assert!(updated.tags.contains(&"docker".to_string()));

        let drained = store
            .update_runner_node(
                node_id,
                &burl_core::UpdateRunnerNodeRequest {
                    name: None,
                    tags: None,
                    assigned_queues: Some(vec!["gpu".into(), "batch".into()]),
                    assigned_users: Some(vec!["alice".into(), "bob".into()]),
                    max_concurrency: None,
                    draining: Some(true),
                },
            )
            .await
            .unwrap();
        assert!(drained.draining);
        assert_eq!(drained.assigned_queues, vec!["gpu", "batch"]);
        assert_eq!(drained.assigned_users, vec!["alice", "bob"]);

        let mut job = make_job(JobStatus::Queued, Utc::now(), None);
        job.runner_tags = vec!["gpu".into(), "linux".into()];
        job.queue = Some("gpu".into());
        job.thinking_token_budget = Some(8192);
        job.orchestrator_model = Some("anthropic/claude-opus-4".into());
        job.orchestrator_thinking_token_budget = Some(16384);
        job.system_prompt = Some("Focus on minimal diffs.".into());
        job.system_prompt_replace = true;
        job.auto_spawn_jobs = true;
        job.auto_spawn_max_depth = Some(3);
        job.auto_spawn_max_children = Some(4);
        store.create_job(&job).await.unwrap();
        store
            .set_job_assigned_node(job.id, Some(node_id), Some("gpu-box-01"))
            .await
            .unwrap();
        let loaded = store.get_job(job.id).await.unwrap().unwrap();
        assert_eq!(loaded.runner_tags, vec!["gpu", "linux"]);
        assert_eq!(loaded.queue.as_deref(), Some("gpu"));
        assert_eq!(loaded.thinking_token_budget, Some(8192));
        assert_eq!(
            loaded.orchestrator_model.as_deref(),
            Some("anthropic/claude-opus-4")
        );
        assert_eq!(loaded.orchestrator_thinking_token_budget, Some(16384));
        assert_eq!(
            loaded.system_prompt.as_deref(),
            Some("Focus on minimal diffs.")
        );
        assert!(loaded.system_prompt_replace);
        assert!(loaded.auto_spawn_jobs);
        assert_eq!(loaded.auto_spawn_max_depth, Some(3));
        assert_eq!(loaded.auto_spawn_max_children, Some(4));
        assert_eq!(loaded.parent_job_id, None);
        assert_eq!(loaded.spawn_depth, 0);
        assert_eq!(loaded.assigned_node_id, Some(node_id));
        assert_eq!(loaded.assigned_node_name.as_deref(), Some("gpu-box-01"));

        let mut child = make_job(JobStatus::Queued, Utc::now(), None);
        child.auto_spawn_jobs = true;
        child.auto_spawn_max_depth = Some(3);
        child.auto_spawn_max_children = Some(4);
        child.parent_job_id = Some(job.id);
        child.spawn_depth = 1;
        store.create_job(&child).await.unwrap();
        assert_eq!(store.count_child_jobs(job.id).await.unwrap(), 1);
        let children = store.list_child_jobs(job.id).await.unwrap();
        assert_eq!(children.len(), 1);
        assert_eq!(children[0].id, child.id);
        assert_eq!(children[0].parent_job_id, Some(job.id));
        assert_eq!(children[0].spawn_depth, 1);

        assert!(store.delete_runner_node(node_id).await.unwrap());
        assert!(store.get_runner_node(node_id).await.unwrap().is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
