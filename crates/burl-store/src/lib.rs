pub mod postgres;

pub use postgres::{
    DashboardNotifyKind, PostgresStore, StoreNotification, PG_CHANNEL_DASHBOARD,
    PG_CHANNEL_JOB_EVENTS,
};

use burl_core::{
    AgentKind, BurlError, EventPayload, Job, JobEvent, JobStatus, NoticeLevel, Result,
};
use chrono::{DateTime, Utc};
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use sqlx::{Row, SqlitePool};
use std::collections::HashSet;
use std::path::Path;
use std::str::FromStr;
use tokio::sync::mpsc;
use uuid::Uuid;

/// Unified persistence facade supporting embedded SQLite WAL (single-binary default)
/// and PostgreSQL (stateless / HA Kubernetes control plane).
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

    pub async fn mark_interrupted_jobs(&self, keep_active_ids: &[Uuid]) -> Result<Vec<Job>> {
        match self {
            Self::Sqlite(s) => s.mark_interrupted_jobs(keep_active_ids).await,
            Self::Postgres(p) => p.mark_interrupted_jobs(keep_active_ids).await,
        }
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
        store.init_schema().await?;
        Ok(store)
    }

    async fn init_schema(&self) -> Result<()> {
        sqlx::query(
            r#"
            CREATE TABLE IF NOT EXISTS jobs (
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
                last_seq INTEGER NOT NULL DEFAULT 0,
                turns INTEGER NOT NULL DEFAULT 0,
                input_tokens INTEGER NOT NULL DEFAULT 0,
                output_tokens INTEGER NOT NULL DEFAULT 0,
                estimated_cost_usd REAL,
                checkpoint_json TEXT,
                require_approval INTEGER NOT NULL DEFAULT 0,
                max_turns INTEGER,
                max_cost_usd REAL
            );
            "#,
        )
        .execute(&self.pool)
        .await
        .map_err(|e| BurlError::Store(format!("init jobs table failed: {e}")))?;

        // Idempotent column migrations for databases created in earlier phases
        let existing_cols: HashSet<String> = sqlx::query("PRAGMA table_info(jobs)")
            .fetch_all(&self.pool)
            .await
            .map_err(|e| BurlError::Store(format!("inspect jobs columns failed: {e}")))?
            .into_iter()
            .map(|r| r.get::<String, _>("name"))
            .collect();

        let migrations = [
            (
                "turns",
                "ALTER TABLE jobs ADD COLUMN turns INTEGER NOT NULL DEFAULT 0",
            ),
            (
                "input_tokens",
                "ALTER TABLE jobs ADD COLUMN input_tokens INTEGER NOT NULL DEFAULT 0",
            ),
            (
                "output_tokens",
                "ALTER TABLE jobs ADD COLUMN output_tokens INTEGER NOT NULL DEFAULT 0",
            ),
            (
                "estimated_cost_usd",
                "ALTER TABLE jobs ADD COLUMN estimated_cost_usd REAL",
            ),
            (
                "checkpoint_json",
                "ALTER TABLE jobs ADD COLUMN checkpoint_json TEXT",
            ),
            (
                "require_approval",
                "ALTER TABLE jobs ADD COLUMN require_approval INTEGER NOT NULL DEFAULT 0",
            ),
            (
                "max_turns",
                "ALTER TABLE jobs ADD COLUMN max_turns INTEGER",
            ),
            (
                "max_cost_usd",
                "ALTER TABLE jobs ADD COLUMN max_cost_usd REAL",
            ),
        ];

        for (col, ddl) in migrations {
            if !existing_cols.contains(col) {
                sqlx::query(ddl)
                    .execute(&self.pool)
                    .await
                    .map_err(|e| BurlError::Store(format!("migrate column '{col}' failed: {e}")))?;
            }
        }

        sqlx::query(
            r#"
            CREATE TABLE IF NOT EXISTS job_events (
                job_id TEXT NOT NULL,
                seq INTEGER NOT NULL,
                ts TEXT NOT NULL,
                payload TEXT NOT NULL,
                PRIMARY KEY (job_id, seq),
                FOREIGN KEY (job_id) REFERENCES jobs(id) ON DELETE CASCADE
            );
            "#,
        )
        .execute(&self.pool)
        .await
        .map_err(|e| BurlError::Store(format!("init job_events table failed: {e}")))?;

        sqlx::query(
            r#"
            CREATE INDEX IF NOT EXISTS idx_jobs_created_at ON jobs(created_at DESC);
            "#,
        )
        .execute(&self.pool)
        .await
        .map_err(|e| BurlError::Store(format!("init index failed: {e}")))?;

        Ok(())
    }

    pub async fn create_job(&self, job: &Job) -> Result<()> {
        sqlx::query(
            r#"
            INSERT INTO jobs (
                id, title, prompt, agent, repo_path, base_branch,
                worktree_branch, workspace_path, command_override, model,
                status, exit_code, error_message, created_at, started_at,
                finished_at, last_seq, turns, input_tokens, output_tokens,
                estimated_cost_usd, require_approval, max_turns, max_cost_usd
            ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6,
                ?7, ?8, ?9, ?10,
                ?11, ?12, ?13, ?14, ?15,
                ?16, ?17, ?18, ?19, ?20,
                ?21, ?22, ?23, ?24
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
                require_approval, max_turns, max_cost_usd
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
                require_approval, max_turns, max_cost_usd
            FROM jobs
            ORDER BY created_at DESC
            "#,
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|e| BurlError::Store(format!("list_jobs failed: {e}")))?;

        rows.into_iter().map(row_to_job).collect()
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

    pub async fn delete_job(&self, job_id: Uuid) -> Result<bool> {
        let res = sqlx::query("DELETE FROM jobs WHERE id = ?1")
            .bind(job_id.to_string())
            .execute(&self.pool)
            .await
            .map_err(|e| BurlError::Store(format!("delete_job failed: {e}")))?;

        Ok(res.rows_affected() > 0)
    }

    pub async fn append_event(&self, job_id: Uuid, payload: EventPayload) -> Result<JobEvent> {
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| BurlError::Store(format!("begin tx failed: {e}")))?;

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

    pub async fn mark_interrupted_jobs(&self, keep_active_ids: &[Uuid]) -> Result<Vec<Job>> {
        let jobs = self.list_jobs().await?;
        let mut updated = Vec::new();
        for job in jobs {
            if job.status.is_active() && !keep_active_ids.contains(&job.id) {
                let msg = "Server restarted before local job completed".to_string();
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
        }
        Ok(updated)
    }
}

fn parse_dt(raw: &str) -> Result<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(raw)
        .map(|dt| dt.with_timezone(&Utc))
        .map_err(|e| BurlError::Store(format!("invalid timestamp '{raw}': {e}")))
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
        has_checkpoint: has_checkpoint != 0,
        require_approval: require_approval != 0,
        max_turns: max_turns.and_then(|v| u32::try_from(v).ok()),
        max_cost_usd: row.get("max_cost_usd"),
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
