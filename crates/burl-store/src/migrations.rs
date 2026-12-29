use burl_core::{BurlError, Result};
use chrono::Utc;
use serde::Serialize;
use sqlx::{PgPool, Row, SqlitePool};
use std::collections::HashSet;
use tracing::info;

/// PostgreSQL advisory lock key to serialize schema migrations across concurrently starting HA replicas.
const PG_MIGRATION_ADVISORY_LOCK_KEY: i64 = 72_819_402_101;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AppliedMigration {
    pub version: i64,
    pub name: String,
    pub applied_at: String,
}

pub const LATEST_SCHEMA_VERSION: i64 = 19;

async fn ensure_sqlite_migrations_table(pool: &SqlitePool) -> Result<()> {
    sqlx::query(
        r#"
        CREATE TABLE IF NOT EXISTS schema_migrations (
            version INTEGER PRIMARY KEY NOT NULL,
            name TEXT NOT NULL,
            applied_at TEXT NOT NULL
        );
        "#,
    )
    .execute(pool)
    .await
    .map_err(|e| BurlError::Store(format!("init schema_migrations failed: {e}")))?;
    Ok(())
}

pub async fn list_sqlite_migrations(pool: &SqlitePool) -> Result<Vec<AppliedMigration>> {
    ensure_sqlite_migrations_table(pool).await?;
    let rows = sqlx::query(
        "SELECT version, name, applied_at FROM schema_migrations ORDER BY version ASC",
    )
    .fetch_all(pool)
    .await
    .map_err(|e| BurlError::Store(format!("list schema_migrations failed: {e}")))?;

    Ok(rows
        .into_iter()
        .map(|r| AppliedMigration {
            version: r.get("version"),
            name: r.get("name"),
            applied_at: r.get("applied_at"),
        })
        .collect())
}

async fn sqlite_table_columns(
    conn: &mut sqlx::SqliteConnection,
    table: &str,
) -> Result<HashSet<String>> {
    if table.is_empty() || !table.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return Err(BurlError::Store(format!("invalid SQLite table identifier: {table}")));
    }
    let query = format!("PRAGMA table_info({table})");
    let rows = sqlx::query(sqlx::AssertSqlSafe(query))
        .fetch_all(&mut *conn)
        .await
        .map_err(|e| BurlError::Store(format!("inspect {table} columns failed: {e}")))?;
    Ok(rows
        .into_iter()
        .map(|r| r.get::<String, _>("name"))
        .collect())
}

/// Runs numbered, transactional SQLite schema migrations tracked in `schema_migrations`.
/// Safely upgrades databases created before versioned migrations were introduced.
pub async fn run_sqlite_migrations(pool: &SqlitePool) -> Result<Vec<AppliedMigration>> {
    ensure_sqlite_migrations_table(pool).await?;

    let applied: HashSet<i64> = list_sqlite_migrations(pool)
        .await?
        .into_iter()
        .map(|m| m.version)
        .collect();

    if !applied.contains(&1) {
        let mut tx = pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|e| BurlError::Store(format!("begin sqlite migration 1 failed: {e}")))?;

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
                last_seq INTEGER NOT NULL DEFAULT 0
            );
            "#,
        )
        .execute(&mut *tx)
        .await
        .map_err(|e| BurlError::Store(format!("sqlite migration 1 (jobs) failed: {e}")))?;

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
        .execute(&mut *tx)
        .await
        .map_err(|e| BurlError::Store(format!("sqlite migration 1 (job_events) failed: {e}")))?;

        sqlx::query("CREATE INDEX IF NOT EXISTS idx_jobs_created_at ON jobs(created_at DESC);")
            .execute(&mut *tx)
            .await
            .map_err(|e| BurlError::Store(format!("sqlite migration 1 (index) failed: {e}")))?;

        record_sqlite_migration(&mut tx, 1, "0001_initial_jobs_and_events").await?;
        tx.commit()
            .await
            .map_err(|e| BurlError::Store(format!("commit sqlite migration 1 failed: {e}")))?;
        info!(version = 1, name = "0001_initial_jobs_and_events", "applied SQLite schema migration");
    }

    if !applied.contains(&2) {
        let mut tx = pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|e| BurlError::Store(format!("begin sqlite migration 2 failed: {e}")))?;

        let cols = sqlite_table_columns(&mut tx, "jobs").await?;
        for (col, ddl) in [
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
        ] {
            if !cols.contains(col) {
                sqlx::query(ddl).execute(&mut *tx).await.map_err(|e| {
                    BurlError::Store(format!("sqlite migration 2 ({col}) failed: {e}"))
                })?;
            }
        }

        record_sqlite_migration(&mut tx, 2, "0002_telemetry_and_checkpoints").await?;
        tx.commit()
            .await
            .map_err(|e| BurlError::Store(format!("commit sqlite migration 2 failed: {e}")))?;
        info!(version = 2, name = "0002_telemetry_and_checkpoints", "applied SQLite schema migration");
    }

    if !applied.contains(&3) {
        let mut tx = pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|e| BurlError::Store(format!("begin sqlite migration 3 failed: {e}")))?;

        let cols = sqlite_table_columns(&mut tx, "jobs").await?;
        for (col, ddl) in [
            (
                "require_approval",
                "ALTER TABLE jobs ADD COLUMN require_approval INTEGER NOT NULL DEFAULT 0",
            ),
            ("max_turns", "ALTER TABLE jobs ADD COLUMN max_turns INTEGER"),
            ("max_cost_usd", "ALTER TABLE jobs ADD COLUMN max_cost_usd REAL"),
        ] {
            if !cols.contains(col) {
                sqlx::query(ddl).execute(&mut *tx).await.map_err(|e| {
                    BurlError::Store(format!("sqlite migration 3 ({col}) failed: {e}"))
                })?;
            }
        }

        sqlx::query(
            "CREATE INDEX IF NOT EXISTS idx_jobs_status_created_at ON jobs(status, created_at DESC);",
        )
        .execute(&mut *tx)
        .await
        .map_err(|e| BurlError::Store(format!("sqlite migration 3 (status index) failed: {e}")))?;

        sqlx::query("CREATE INDEX IF NOT EXISTS idx_jobs_finished_at ON jobs(finished_at);")
            .execute(&mut *tx)
            .await
            .map_err(|e| {
                BurlError::Store(format!("sqlite migration 3 (finished index) failed: {e}"))
            })?;

        record_sqlite_migration(&mut tx, 3, "0003_guardrails_and_indexes").await?;
        tx.commit()
            .await
            .map_err(|e| BurlError::Store(format!("commit sqlite migration 3 failed: {e}")))?;
        info!(version = 3, name = "0003_guardrails_and_indexes", "applied SQLite schema migration");
    }

    if !applied.contains(&4) {
        let mut tx = pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|e| BurlError::Store(format!("begin sqlite migration 4 failed: {e}")))?;

        sqlx::query(
            r#"
            CREATE TABLE IF NOT EXISTS settings_records (
                namespace TEXT NOT NULL,
                record_key TEXT NOT NULL,
                value_json TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                PRIMARY KEY (namespace, record_key)
            );
            "#,
        )
        .execute(&mut *tx)
        .await
        .map_err(|e| BurlError::Store(format!("sqlite migration 4 (settings_records) failed: {e}")))?;

        record_sqlite_migration(&mut tx, 4, "0004_settings_records").await?;
        tx.commit()
            .await
            .map_err(|e| BurlError::Store(format!("commit sqlite migration 4 failed: {e}")))?;
        info!(version = 4, name = "0004_settings_records", "applied SQLite schema migration");
    }

    if !applied.contains(&5) {
        let mut tx = pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|e| BurlError::Store(format!("begin sqlite migration 5 failed: {e}")))?;

        sqlx::query(
            r#"
            CREATE TABLE IF NOT EXISTS job_command_runs (
                id TEXT PRIMARY KEY NOT NULL,
                job_id TEXT NOT NULL,
                job_title TEXT NOT NULL,
                repo_path TEXT NOT NULL,
                agent TEXT NOT NULL,
                chain_seq INTEGER NOT NULL,
                event_seq INTEGER,
                turn INTEGER,
                tool_call_id TEXT,
                tool_name TEXT NOT NULL,
                command TEXT NOT NULL,
                working_dir TEXT,
                started_at TEXT NOT NULL,
                finished_at TEXT,
                duration_ms INTEGER,
                exit_code INTEGER,
                output_excerpt TEXT,
                approval_outcome TEXT NOT NULL,
                policy_action TEXT,
                policy_rule TEXT,
                prev_hash TEXT NOT NULL,
                entry_hash TEXT NOT NULL
            );
            "#,
        )
        .execute(&mut *tx)
        .await
        .map_err(|e| BurlError::Store(format!("sqlite migration 5 (job_command_runs) failed: {e}")))?;

        sqlx::query(
            r#"
            CREATE TABLE IF NOT EXISTS job_file_changes (
                id TEXT PRIMARY KEY NOT NULL,
                job_id TEXT NOT NULL,
                job_title TEXT NOT NULL,
                repo_path TEXT NOT NULL,
                agent TEXT NOT NULL,
                chain_seq INTEGER NOT NULL,
                event_seq INTEGER,
                turn INTEGER,
                tool_call_id TEXT,
                source TEXT NOT NULL,
                change_kind TEXT NOT NULL,
                path TEXT NOT NULL,
                old_path TEXT,
                before_sha256 TEXT,
                after_sha256 TEXT,
                added_lines INTEGER NOT NULL DEFAULT 0,
                removed_lines INTEGER NOT NULL DEFAULT 0,
                diff_patch TEXT,
                approval_outcome TEXT NOT NULL,
                policy_action TEXT,
                policy_rule TEXT,
                created_at TEXT NOT NULL,
                prev_hash TEXT NOT NULL,
                entry_hash TEXT NOT NULL
            );
            "#,
        )
        .execute(&mut *tx)
        .await
        .map_err(|e| BurlError::Store(format!("sqlite migration 5 (job_file_changes) failed: {e}")))?;

        for idx in [
            "CREATE INDEX IF NOT EXISTS idx_cmd_runs_job_chain ON job_command_runs(job_id, chain_seq);",
            "CREATE INDEX IF NOT EXISTS idx_cmd_runs_started ON job_command_runs(started_at DESC);",
            "CREATE INDEX IF NOT EXISTS idx_cmd_runs_repo ON job_command_runs(repo_path);",
            "CREATE INDEX IF NOT EXISTS idx_file_changes_job_chain ON job_file_changes(job_id, chain_seq);",
            "CREATE INDEX IF NOT EXISTS idx_file_changes_created ON job_file_changes(created_at DESC);",
            "CREATE INDEX IF NOT EXISTS idx_file_changes_repo ON job_file_changes(repo_path);",
        ] {
            sqlx::query(idx)
                .execute(&mut *tx)
                .await
                .map_err(|e| BurlError::Store(format!("sqlite migration 5 (index) failed: {e}")))?;
        }

        record_sqlite_migration(&mut tx, 5, "0005_audit_trail").await?;
        tx.commit()
            .await
            .map_err(|e| BurlError::Store(format!("commit sqlite migration 5 failed: {e}")))?;
        info!(version = 5, name = "0005_audit_trail", "applied SQLite schema migration");
    }

    if !applied.contains(&6) {
        let mut tx = pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|e| BurlError::Store(format!("begin sqlite migration 6 failed: {e}")))?;

        let job_cols = sqlite_table_columns(&mut tx, "jobs").await?;
        for (col, ddl) in [
            ("created_by", "ALTER TABLE jobs ADD COLUMN created_by TEXT"),
            ("created_by_name", "ALTER TABLE jobs ADD COLUMN created_by_name TEXT"),
            (
                "visibility",
                "ALTER TABLE jobs ADD COLUMN visibility TEXT NOT NULL DEFAULT 'shared'",
            ),
        ] {
            if !job_cols.contains(col) {
                sqlx::query(ddl).execute(&mut *tx).await.map_err(|e| {
                    BurlError::Store(format!("sqlite migration 6 (jobs.{col}) failed: {e}"))
                })?;
            }
        }

        let cmd_cols = sqlite_table_columns(&mut tx, "job_command_runs").await?;
        for (col, ddl) in [
            ("actor_id", "ALTER TABLE job_command_runs ADD COLUMN actor_id TEXT"),
            ("actor_name", "ALTER TABLE job_command_runs ADD COLUMN actor_name TEXT"),
        ] {
            if !cmd_cols.contains(col) {
                sqlx::query(ddl).execute(&mut *tx).await.map_err(|e| {
                    BurlError::Store(format!("sqlite migration 6 (job_command_runs.{col}) failed: {e}"))
                })?;
            }
        }

        let fc_cols = sqlite_table_columns(&mut tx, "job_file_changes").await?;
        for (col, ddl) in [
            ("actor_id", "ALTER TABLE job_file_changes ADD COLUMN actor_id TEXT"),
            ("actor_name", "ALTER TABLE job_file_changes ADD COLUMN actor_name TEXT"),
        ] {
            if !fc_cols.contains(col) {
                sqlx::query(ddl).execute(&mut *tx).await.map_err(|e| {
                    BurlError::Store(format!("sqlite migration 6 (job_file_changes.{col}) failed: {e}"))
                })?;
            }
        }

        for ddl in [
            r#"
            CREATE TABLE IF NOT EXISTS users (
                id TEXT PRIMARY KEY NOT NULL,
                username TEXT NOT NULL UNIQUE,
                display_name TEXT NOT NULL,
                email TEXT,
                avatar_url TEXT,
                role TEXT NOT NULL,
                oidc_subject TEXT,
                oidc_issuer TEXT,
                disabled INTEGER NOT NULL DEFAULT 0,
                created_at TEXT NOT NULL,
                last_login_at TEXT,
                UNIQUE(oidc_issuer, oidc_subject)
            );
            "#,
            r#"
            CREATE TABLE IF NOT EXISTS sessions (
                id TEXT PRIMARY KEY NOT NULL,
                user_id TEXT NOT NULL,
                token_hash TEXT NOT NULL UNIQUE,
                created_at TEXT NOT NULL,
                expires_at TEXT NOT NULL,
                last_seen_at TEXT NOT NULL,
                user_agent TEXT,
                ip_address TEXT,
                FOREIGN KEY (user_id) REFERENCES users(id) ON DELETE CASCADE
            );
            "#,
            r#"
            CREATE TABLE IF NOT EXISTS api_tokens (
                id TEXT PRIMARY KEY NOT NULL,
                user_id TEXT NOT NULL,
                name TEXT NOT NULL,
                token_prefix TEXT NOT NULL,
                token_hash TEXT NOT NULL UNIQUE,
                scopes_json TEXT NOT NULL DEFAULT '[]',
                created_at TEXT NOT NULL,
                expires_at TEXT,
                last_used_at TEXT,
                revoked_at TEXT,
                FOREIGN KEY (user_id) REFERENCES users(id) ON DELETE CASCADE
            );
            "#,
            r#"
            CREATE TABLE IF NOT EXISTS audit_events (
                id TEXT PRIMARY KEY NOT NULL,
                ts TEXT NOT NULL,
                actor_id TEXT,
                actor_name TEXT,
                actor_role TEXT,
                action TEXT NOT NULL,
                target_type TEXT,
                target_id TEXT,
                summary TEXT NOT NULL,
                metadata_json TEXT NOT NULL DEFAULT '{}',
                ip_address TEXT
            );
            "#,
            r#"
            CREATE TABLE IF NOT EXISTS user_templates (
                id TEXT NOT NULL,
                user_id TEXT NOT NULL,
                name TEXT NOT NULL,
                description TEXT,
                agent TEXT NOT NULL,
                prompt TEXT NOT NULL,
                model TEXT,
                require_approval INTEGER NOT NULL DEFAULT 0,
                max_turns INTEGER,
                max_cost_usd REAL,
                visibility TEXT NOT NULL DEFAULT 'shared',
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                PRIMARY KEY (user_id, id),
                FOREIGN KEY (user_id) REFERENCES users(id) ON DELETE CASCADE
            );
            "#,
            "CREATE INDEX IF NOT EXISTS idx_jobs_created_by ON jobs(created_by, created_at DESC);",
            "CREATE INDEX IF NOT EXISTS idx_sessions_user_id ON sessions(user_id);",
            "CREATE INDEX IF NOT EXISTS idx_sessions_expires_at ON sessions(expires_at);",
            "CREATE INDEX IF NOT EXISTS idx_api_tokens_user_id ON api_tokens(user_id);",
            "CREATE INDEX IF NOT EXISTS idx_audit_events_ts ON audit_events(ts DESC);",
            "CREATE INDEX IF NOT EXISTS idx_audit_events_action ON audit_events(action);",
        ] {
            sqlx::query(ddl).execute(&mut *tx).await.map_err(|e| {
                BurlError::Store(format!("sqlite migration 6 failed: {e}"))
            })?;
        }

        record_sqlite_migration(&mut tx, 6, "0006_multi_user_rbac").await?;
        tx.commit()
            .await
            .map_err(|e| BurlError::Store(format!("commit sqlite migration 6 failed: {e}")))?;
        info!(version = 6, name = "0006_multi_user_rbac", "applied SQLite schema migration");
    }

    if !applied.contains(&7) {
        let mut tx = pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|e| BurlError::Store(format!("begin sqlite migration 7 failed: {e}")))?;

        for ddl in [
            r#"
            CREATE TABLE IF NOT EXISTS pipelines (
                id TEXT PRIMARY KEY NOT NULL,
                name TEXT NOT NULL,
                description TEXT,
                repo_path TEXT,
                base_branch TEXT,
                source_path TEXT,
                definition_json TEXT NOT NULL,
                yaml_source TEXT,
                schedule_cron TEXT,
                schedule_enabled INTEGER NOT NULL DEFAULT 0,
                next_run_at TEXT,
                webhook_enabled INTEGER NOT NULL DEFAULT 0,
                webhook_secret_enc TEXT,
                visibility TEXT NOT NULL DEFAULT 'shared',
                created_by TEXT,
                created_by_name TEXT,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                last_run_at TEXT
            );
            "#,
            r#"
            CREATE TABLE IF NOT EXISTS pipeline_runs (
                id TEXT PRIMARY KEY NOT NULL,
                pipeline_id TEXT NOT NULL,
                pipeline_name TEXT NOT NULL,
                status TEXT NOT NULL,
                trigger_kind TEXT NOT NULL,
                trigger_actor TEXT,
                trigger_payload_json TEXT,
                inputs_json TEXT NOT NULL DEFAULT '{}',
                visibility TEXT NOT NULL DEFAULT 'shared',
                created_by TEXT,
                created_by_name TEXT,
                created_at TEXT NOT NULL,
                started_at TEXT,
                finished_at TEXT,
                error_message TEXT,
                FOREIGN KEY (pipeline_id) REFERENCES pipelines(id) ON DELETE CASCADE
            );
            "#,
            r#"
            CREATE TABLE IF NOT EXISTS pipeline_steps (
                id TEXT PRIMARY KEY NOT NULL,
                run_id TEXT NOT NULL,
                step_key TEXT NOT NULL,
                step_name TEXT NOT NULL,
                kind TEXT NOT NULL DEFAULT 'job',
                status TEXT NOT NULL,
                job_id TEXT,
                attempt INTEGER NOT NULL DEFAULT 0,
                max_retries INTEGER NOT NULL DEFAULT 0,
                outputs_json TEXT NOT NULL DEFAULT '{}',
                approval_note TEXT,
                approved_by_id TEXT,
                approved_by_name TEXT,
                started_at TEXT,
                finished_at TEXT,
                error_message TEXT,
                UNIQUE(run_id, step_key),
                FOREIGN KEY (run_id) REFERENCES pipeline_runs(id) ON DELETE CASCADE
            );
            "#,
            r#"
            CREATE TABLE IF NOT EXISTS pipeline_artifacts (
                id TEXT PRIMARY KEY NOT NULL,
                run_id TEXT NOT NULL,
                step_key TEXT NOT NULL,
                job_id TEXT,
                name TEXT NOT NULL,
                content_type TEXT NOT NULL,
                size_bytes INTEGER NOT NULL DEFAULT 0,
                sha256 TEXT NOT NULL,
                storage_kind TEXT NOT NULL DEFAULT 'local',
                storage_uri TEXT NOT NULL,
                metadata_json TEXT NOT NULL DEFAULT '{}',
                created_at TEXT NOT NULL,
                FOREIGN KEY (run_id) REFERENCES pipeline_runs(id) ON DELETE CASCADE
            );
            "#,
            "CREATE INDEX IF NOT EXISTS idx_pipelines_schedule ON pipelines(schedule_enabled, next_run_at);",
            "CREATE INDEX IF NOT EXISTS idx_pipeline_runs_pipeline ON pipeline_runs(pipeline_id, created_at DESC);",
            "CREATE INDEX IF NOT EXISTS idx_pipeline_runs_created_at ON pipeline_runs(created_at DESC);",
            "CREATE INDEX IF NOT EXISTS idx_pipeline_steps_run_id ON pipeline_steps(run_id);",
            "CREATE INDEX IF NOT EXISTS idx_pipeline_artifacts_run_id ON pipeline_artifacts(run_id, step_key);",
        ] {
            sqlx::query(ddl).execute(&mut *tx).await.map_err(|e| {
                BurlError::Store(format!("sqlite migration 7 failed: {e}"))
            })?;
        }

        record_sqlite_migration(&mut tx, 7, "0007_pipelines_artifacts_triggers").await?;
        tx.commit()
            .await
            .map_err(|e| BurlError::Store(format!("commit sqlite migration 7 failed: {e}")))?;
        info!(version = 7, name = "0007_pipelines_artifacts_triggers", "applied SQLite schema migration");
    }

    if !applied.contains(&8) {
        let mut tx = pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|e| BurlError::Store(format!("begin sqlite migration 8 failed: {e}")))?;

        let job_cols = sqlite_table_columns(&mut tx, "jobs").await?;
        if !job_cols.contains("runtime_plugin_id") {
            sqlx::query("ALTER TABLE jobs ADD COLUMN runtime_plugin_id TEXT")
                .execute(&mut *tx)
                .await
                .map_err(|e| {
                    BurlError::Store(format!("sqlite migration 8 (jobs.runtime_plugin_id) failed: {e}"))
                })?;
        }

        record_sqlite_migration(&mut tx, 8, "0008_runtime_plugins").await?;
        tx.commit()
            .await
            .map_err(|e| BurlError::Store(format!("commit sqlite migration 8 failed: {e}")))?;
        info!(version = 8, name = "0008_runtime_plugins", "applied SQLite schema migration");
    }

    if !applied.contains(&9) {
        let mut tx = pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|e| BurlError::Store(format!("begin sqlite migration 9 failed: {e}")))?;

        for ddl in [
            r#"
            CREATE TABLE IF NOT EXISTS job_turn_checkpoints (
                job_id TEXT NOT NULL,
                turn INTEGER NOT NULL,
                checkpoint_json TEXT NOT NULL,
                git_head_sha TEXT,
                git_tree_sha TEXT,
                input_tokens INTEGER NOT NULL DEFAULT 0,
                output_tokens INTEGER NOT NULL DEFAULT 0,
                estimated_cost_usd REAL,
                summary TEXT,
                created_at TEXT NOT NULL,
                PRIMARY KEY (job_id, turn),
                FOREIGN KEY (job_id) REFERENCES jobs(id) ON DELETE CASCADE
            );
            "#,
            "CREATE INDEX IF NOT EXISTS idx_job_turn_checkpoints_job ON job_turn_checkpoints(job_id, turn ASC);",
        ] {
            sqlx::query(ddl).execute(&mut *tx).await.map_err(|e| {
                BurlError::Store(format!("sqlite migration 9 failed: {e}"))
            })?;
        }

        record_sqlite_migration(&mut tx, 9, "0009_turn_checkpoints").await?;
        tx.commit()
            .await
            .map_err(|e| BurlError::Store(format!("commit sqlite migration 9 failed: {e}")))?;
        info!(version = 9, name = "0009_turn_checkpoints", "applied SQLite schema migration");
    }

    if !applied.contains(&10) {
        let mut tx = pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|e| BurlError::Store(format!("begin sqlite migration 10 failed: {e}")))?;

        let job_cols = sqlite_table_columns(&mut tx, "jobs").await?;
        if !job_cols.contains("comparison_id") {
            sqlx::query("ALTER TABLE jobs ADD COLUMN comparison_id TEXT")
                .execute(&mut *tx)
                .await
                .map_err(|e| {
                    BurlError::Store(format!("sqlite migration 10 (jobs.comparison_id) failed: {e}"))
                })?;
        }

        for ddl in [
            "CREATE INDEX IF NOT EXISTS idx_jobs_comparison_id ON jobs(comparison_id);",
            r#"
            CREATE TABLE IF NOT EXISTS job_comparisons (
                id TEXT PRIMARY KEY NOT NULL,
                title TEXT NOT NULL,
                prompt TEXT NOT NULL,
                repo_path TEXT NOT NULL,
                base_branch TEXT,
                winner_job_id TEXT,
                created_by TEXT,
                created_by_name TEXT,
                visibility TEXT NOT NULL DEFAULT 'shared',
                created_at TEXT NOT NULL,
                resolved_at TEXT
            );
            "#,
            "CREATE INDEX IF NOT EXISTS idx_job_comparisons_created ON job_comparisons(created_at DESC);",
        ] {
            sqlx::query(ddl).execute(&mut *tx).await.map_err(|e| {
                BurlError::Store(format!("sqlite migration 10 failed: {e}"))
            })?;
        }

        record_sqlite_migration(&mut tx, 10, "0010_job_comparisons").await?;
        tx.commit()
            .await
            .map_err(|e| BurlError::Store(format!("commit sqlite migration 10 failed: {e}")))?;
        info!(version = 10, name = "0010_job_comparisons", "applied SQLite schema migration");
    }

    if !applied.contains(&11) {
        let mut tx = pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|e| BurlError::Store(format!("begin sqlite migration 11 failed: {e}")))?;

        let step_cols = sqlite_table_columns(&mut tx, "pipeline_steps").await?;
        if !step_cols.contains("step_order") {
            sqlx::query("ALTER TABLE pipeline_steps ADD COLUMN step_order INTEGER NOT NULL DEFAULT 0")
                .execute(&mut *tx)
                .await
                .map_err(|e| {
                    BurlError::Store(format!("sqlite migration 11 (pipeline_steps.step_order) failed: {e}"))
                })?;
        }

        for ddl in [
            "CREATE UNIQUE INDEX IF NOT EXISTS idx_job_command_runs_job_chain_seq ON job_command_runs(job_id, chain_seq);",
            "CREATE UNIQUE INDEX IF NOT EXISTS idx_job_file_changes_job_chain_seq ON job_file_changes(job_id, chain_seq);",
            "CREATE UNIQUE INDEX IF NOT EXISTS idx_users_username_lower ON users(lower(username));",
            "CREATE INDEX IF NOT EXISTS idx_pipeline_steps_job_id ON pipeline_steps(job_id);",
        ] {
            sqlx::query(ddl).execute(&mut *tx).await.map_err(|e| {
                BurlError::Store(format!("sqlite migration 11 failed: {e}"))
            })?;
        }

        record_sqlite_migration(&mut tx, 11, "0011_security_integrity_indexes").await?;
        tx.commit()
            .await
            .map_err(|e| BurlError::Store(format!("commit sqlite migration 11 failed: {e}")))?;
        info!(version = 11, name = "0011_security_integrity_indexes", "applied SQLite schema migration");
    }

    if !applied.contains(&12) {
        let mut tx = pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|e| BurlError::Store(format!("begin sqlite migration 12 failed: {e}")))?;

        let job_cols = sqlite_table_columns(&mut tx, "jobs").await?;
        if !job_cols.contains("project_id") {
            sqlx::query("ALTER TABLE jobs ADD COLUMN project_id TEXT")
                .execute(&mut *tx)
                .await
                .map_err(|e| {
                    BurlError::Store(format!("sqlite migration 12 (jobs.project_id) failed: {e}"))
                })?;
        }
        if !job_cols.contains("task_id") {
            sqlx::query("ALTER TABLE jobs ADD COLUMN task_id TEXT")
                .execute(&mut *tx)
                .await
                .map_err(|e| {
                    BurlError::Store(format!("sqlite migration 12 (jobs.task_id) failed: {e}"))
                })?;
        }

        let pipe_cols = sqlite_table_columns(&mut tx, "pipelines").await?;
        if !pipe_cols.contains("project_id") {
            sqlx::query("ALTER TABLE pipelines ADD COLUMN project_id TEXT")
                .execute(&mut *tx)
                .await
                .map_err(|e| {
                    BurlError::Store(format!(
                        "sqlite migration 12 (pipelines.project_id) failed: {e}"
                    ))
                })?;
        }

        let cmp_cols = sqlite_table_columns(&mut tx, "job_comparisons").await?;
        if !cmp_cols.contains("project_id") {
            sqlx::query("ALTER TABLE job_comparisons ADD COLUMN project_id TEXT")
                .execute(&mut *tx)
                .await
                .map_err(|e| {
                    BurlError::Store(format!(
                        "sqlite migration 12 (job_comparisons.project_id) failed: {e}"
                    ))
                })?;
        }

        for ddl in [
            r#"
            CREATE TABLE IF NOT EXISTS projects (
                id TEXT PRIMARY KEY NOT NULL,
                slug TEXT NOT NULL UNIQUE,
                name TEXT NOT NULL,
                description TEXT,
                source_kind TEXT NOT NULL DEFAULT 'upload',
                repo_url TEXT,
                default_branch TEXT,
                workspace_path TEXT NOT NULL,
                visibility TEXT NOT NULL DEFAULT 'shared',
                created_by TEXT,
                created_by_name TEXT,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            "#,
            r#"
            CREATE TABLE IF NOT EXISTS project_tasks (
                id TEXT PRIMARY KEY NOT NULL,
                project_id TEXT NOT NULL,
                title TEXT NOT NULL,
                description TEXT NOT NULL DEFAULT '',
                status TEXT NOT NULL DEFAULT 'todo',
                priority TEXT NOT NULL DEFAULT 'medium',
                labels_json TEXT NOT NULL DEFAULT '[]',
                default_agent TEXT,
                default_model TEXT,
                base_branch TEXT,
                latest_job_id TEXT,
                created_by TEXT,
                created_by_name TEXT,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            "#,
            "CREATE INDEX IF NOT EXISTS idx_projects_updated ON projects(updated_at DESC);",
            "CREATE INDEX IF NOT EXISTS idx_project_tasks_project ON project_tasks(project_id, updated_at DESC);",
            "CREATE INDEX IF NOT EXISTS idx_jobs_project_id ON jobs(project_id);",
            "CREATE INDEX IF NOT EXISTS idx_jobs_task_id ON jobs(task_id);",
            "CREATE INDEX IF NOT EXISTS idx_pipelines_project_id ON pipelines(project_id);",
            "CREATE INDEX IF NOT EXISTS idx_job_comparisons_project_id ON job_comparisons(project_id);",
        ] {
            sqlx::query(ddl).execute(&mut *tx).await.map_err(|e| {
                BurlError::Store(format!("sqlite migration 12 failed: {e}"))
            })?;
        }

        record_sqlite_migration(&mut tx, 12, "0012_projects_and_tasks").await?;
        tx.commit()
            .await
            .map_err(|e| BurlError::Store(format!("commit sqlite migration 12 failed: {e}")))?;
        info!(version = 12, name = "0012_projects_and_tasks", "applied SQLite schema migration");
    }

    if !applied.contains(&13) {
        let mut tx = pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|e| BurlError::Store(format!("begin sqlite migration 13 failed: {e}")))?;

        let user_cols = sqlite_table_columns(&mut tx, "users").await?;
        if !user_cols.contains("password_hash") {
            sqlx::query("ALTER TABLE users ADD COLUMN password_hash TEXT")
                .execute(&mut *tx)
                .await
                .map_err(|e| {
                    BurlError::Store(format!("sqlite migration 13 (users.password_hash) failed: {e}"))
                })?;
        }
        if !user_cols.contains("auth_source") {
            sqlx::query("ALTER TABLE users ADD COLUMN auth_source TEXT NOT NULL DEFAULT 'local'")
                .execute(&mut *tx)
                .await
                .map_err(|e| {
                    BurlError::Store(format!("sqlite migration 13 (users.auth_source) failed: {e}"))
                })?;
        }
        if !user_cols.contains("ldap_dn") {
            sqlx::query("ALTER TABLE users ADD COLUMN ldap_dn TEXT")
                .execute(&mut *tx)
                .await
                .map_err(|e| {
                    BurlError::Store(format!("sqlite migration 13 (users.ldap_dn) failed: {e}"))
                })?;
        }

        for stmt in [
            "UPDATE users SET auth_source = 'oidc' WHERE oidc_subject IS NOT NULL AND auth_source = 'local';",
            "CREATE UNIQUE INDEX IF NOT EXISTS idx_users_ldap_dn ON users(ldap_dn) WHERE ldap_dn IS NOT NULL;",
            "CREATE INDEX IF NOT EXISTS idx_users_email_lower ON users(lower(email)) WHERE email IS NOT NULL;",
        ] {
            sqlx::query(stmt).execute(&mut *tx).await.map_err(|e| {
                BurlError::Store(format!("sqlite migration 13 failed: {e}"))
            })?;
        }

        record_sqlite_migration(&mut tx, 13, "0013_local_passwords_and_ldap").await?;
        tx.commit()
            .await
            .map_err(|e| BurlError::Store(format!("commit sqlite migration 13 failed: {e}")))?;
        info!(version = 13, name = "0013_local_passwords_and_ldap", "applied SQLite schema migration");
    }

    if !applied.contains(&14) {
        let mut tx = pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|e| BurlError::Store(format!("begin sqlite migration 14 failed: {e}")))?;

        let job_cols = sqlite_table_columns(&mut tx, "jobs").await?;
        if !job_cols.contains("runner_tags_json") {
            sqlx::query("ALTER TABLE jobs ADD COLUMN runner_tags_json TEXT NOT NULL DEFAULT '[]'")
                .execute(&mut *tx)
                .await
                .map_err(|e| {
                    BurlError::Store(format!("sqlite migration 14 (jobs.runner_tags_json) failed: {e}"))
                })?;
        }
        if !job_cols.contains("assigned_node_id") {
            sqlx::query("ALTER TABLE jobs ADD COLUMN assigned_node_id TEXT")
                .execute(&mut *tx)
                .await
                .map_err(|e| {
                    BurlError::Store(format!("sqlite migration 14 (jobs.assigned_node_id) failed: {e}"))
                })?;
        }
        if !job_cols.contains("assigned_node_name") {
            sqlx::query("ALTER TABLE jobs ADD COLUMN assigned_node_name TEXT")
                .execute(&mut *tx)
                .await
                .map_err(|e| {
                    BurlError::Store(format!("sqlite migration 14 (jobs.assigned_node_name) failed: {e}"))
                })?;
        }

        for ddl in [
            r#"
            CREATE TABLE IF NOT EXISTS runner_nodes (
                id TEXT PRIMARY KEY NOT NULL,
                name TEXT NOT NULL UNIQUE,
                token_prefix TEXT NOT NULL,
                token_hash TEXT NOT NULL UNIQUE,
                tags_json TEXT NOT NULL DEFAULT '[]',
                executor TEXT NOT NULL DEFAULT 'local',
                max_concurrency INTEGER NOT NULL DEFAULT 4,
                draining INTEGER NOT NULL DEFAULT 0,
                os TEXT,
                arch TEXT,
                hostname TEXT,
                version TEXT,
                container_cli TEXT,
                available_agents_json TEXT NOT NULL DEFAULT '[]',
                last_heartbeat_at TEXT,
                created_at TEXT NOT NULL
            );
            "#,
            "CREATE INDEX IF NOT EXISTS idx_jobs_assigned_node ON jobs(assigned_node_id);",
        ] {
            sqlx::query(ddl).execute(&mut *tx).await.map_err(|e| {
                BurlError::Store(format!("sqlite migration 14 failed: {e}"))
            })?;
        }

        record_sqlite_migration(&mut tx, 14, "0014_remote_runner_nodes").await?;
        tx.commit()
            .await
            .map_err(|e| BurlError::Store(format!("commit sqlite migration 14 failed: {e}")))?;
        info!(version = 14, name = "0014_remote_runner_nodes", "applied SQLite schema migration");
    }

    if !applied.contains(&15) {
        let mut tx = pool
            .begin()
            .await
            .map_err(|e| BurlError::Store(format!("begin sqlite migration 15 failed: {e}")))?;

        let job_cols: HashSet<String> = sqlx::query("PRAGMA table_info(jobs)")
            .fetch_all(&mut *tx)
            .await
            .map_err(|e| BurlError::Store(format!("sqlite pragma table_info(jobs) failed: {e}")))?
            .into_iter()
            .map(|r| r.get::<String, _>("name"))
            .collect();

        if !job_cols.contains("queue") {
            sqlx::query("ALTER TABLE jobs ADD COLUMN queue TEXT")
                .execute(&mut *tx)
                .await
                .map_err(|e| {
                    BurlError::Store(format!("sqlite migration 15 (jobs.queue) failed: {e}"))
                })?;
        }

        let node_cols: HashSet<String> = sqlx::query("PRAGMA table_info(runner_nodes)")
            .fetch_all(&mut *tx)
            .await
            .map_err(|e| {
                BurlError::Store(format!("sqlite pragma table_info(runner_nodes) failed: {e}"))
            })?
            .into_iter()
            .map(|r| r.get::<String, _>("name"))
            .collect();

        if !node_cols.contains("assigned_queues_json") {
            sqlx::query(
                "ALTER TABLE runner_nodes ADD COLUMN assigned_queues_json TEXT NOT NULL DEFAULT '[]'",
            )
            .execute(&mut *tx)
            .await
            .map_err(|e| {
                BurlError::Store(format!(
                    "sqlite migration 15 (runner_nodes.assigned_queues_json) failed: {e}"
                ))
            })?;
        }
        if !node_cols.contains("assigned_users_json") {
            sqlx::query(
                "ALTER TABLE runner_nodes ADD COLUMN assigned_users_json TEXT NOT NULL DEFAULT '[]'",
            )
            .execute(&mut *tx)
            .await
            .map_err(|e| {
                BurlError::Store(format!(
                    "sqlite migration 15 (runner_nodes.assigned_users_json) failed: {e}"
                ))
            })?;
        }

        sqlx::query("CREATE INDEX IF NOT EXISTS idx_jobs_queue ON jobs(queue);")
            .execute(&mut *tx)
            .await
            .map_err(|e| BurlError::Store(format!("sqlite migration 15 index failed: {e}")))?;

        record_sqlite_migration(&mut tx, 15, "0015_node_user_queue_assignments").await?;
        tx.commit()
            .await
            .map_err(|e| BurlError::Store(format!("commit sqlite migration 15 failed: {e}")))?;
        info!(
            version = 15,
            name = "0015_node_user_queue_assignments",
            "applied SQLite schema migration"
        );
    }

    if !applied.contains(&16) {
        let mut tx = pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|e| BurlError::Store(format!("begin sqlite migration 16 failed: {e}")))?;

        let job_cols = sqlite_table_columns(&mut tx, "jobs").await?;
        if !job_cols.contains("thinking_token_budget") {
            sqlx::query("ALTER TABLE jobs ADD COLUMN thinking_token_budget INTEGER")
                .execute(&mut *tx)
                .await
                .map_err(|e| {
                    BurlError::Store(format!(
                        "sqlite migration 16 (jobs.thinking_token_budget) failed: {e}"
                    ))
                })?;
        }
        let tpl_cols = sqlite_table_columns(&mut tx, "user_templates").await?;
        if !tpl_cols.contains("thinking_token_budget") {
            sqlx::query("ALTER TABLE user_templates ADD COLUMN thinking_token_budget INTEGER")
                .execute(&mut *tx)
                .await
                .map_err(|e| {
                    BurlError::Store(format!(
                        "sqlite migration 16 (user_templates.thinking_token_budget) failed: {e}"
                    ))
                })?;
        }

        record_sqlite_migration(&mut tx, 16, "0016_thinking_token_budget").await?;
        tx.commit()
            .await
            .map_err(|e| BurlError::Store(format!("commit sqlite migration 16 failed: {e}")))?;
        info!(
            version = 16,
            name = "0016_thinking_token_budget",
            "applied SQLite schema migration"
        );
    }

    if !applied.contains(&17) {
        let mut tx = pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|e| BurlError::Store(format!("begin sqlite migration 17 failed: {e}")))?;

        let job_cols = sqlite_table_columns(&mut tx, "jobs").await?;
        if !job_cols.contains("orchestrator_model") {
            sqlx::query("ALTER TABLE jobs ADD COLUMN orchestrator_model TEXT")
                .execute(&mut *tx)
                .await
                .map_err(|e| {
                    BurlError::Store(format!(
                        "sqlite migration 17 (jobs.orchestrator_model) failed: {e}"
                    ))
                })?;
        }
        if !job_cols.contains("orchestrator_thinking_token_budget") {
            sqlx::query("ALTER TABLE jobs ADD COLUMN orchestrator_thinking_token_budget INTEGER")
                .execute(&mut *tx)
                .await
                .map_err(|e| {
                    BurlError::Store(format!(
                        "sqlite migration 17 (jobs.orchestrator_thinking_token_budget) failed: {e}"
                    ))
                })?;
        }

        let tpl_cols = sqlite_table_columns(&mut tx, "user_templates").await?;
        if !tpl_cols.contains("orchestrator_model") {
            sqlx::query("ALTER TABLE user_templates ADD COLUMN orchestrator_model TEXT")
                .execute(&mut *tx)
                .await
                .map_err(|e| {
                    BurlError::Store(format!(
                        "sqlite migration 17 (user_templates.orchestrator_model) failed: {e}"
                    ))
                })?;
        }
        if !tpl_cols.contains("orchestrator_thinking_token_budget") {
            sqlx::query(
                "ALTER TABLE user_templates ADD COLUMN orchestrator_thinking_token_budget INTEGER",
            )
            .execute(&mut *tx)
            .await
            .map_err(|e| {
                BurlError::Store(format!(
                    "sqlite migration 17 (user_templates.orchestrator_thinking_token_budget) failed: {e}"
                ))
            })?;
        }

        record_sqlite_migration(&mut tx, 17, "0017_orchestrator_model").await?;
        tx.commit()
            .await
            .map_err(|e| BurlError::Store(format!("commit sqlite migration 17 failed: {e}")))?;
        info!(
            version = 17,
            name = "0017_orchestrator_model",
            "applied SQLite schema migration"
        );
    }

    if !applied.contains(&18) {
        let mut tx = pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|e| BurlError::Store(format!("begin sqlite migration 18 failed: {e}")))?;

        let job_cols = sqlite_table_columns(&mut tx, "jobs").await?;
        if !job_cols.contains("system_prompt") {
            sqlx::query("ALTER TABLE jobs ADD COLUMN system_prompt TEXT")
                .execute(&mut *tx)
                .await
                .map_err(|e| {
                    BurlError::Store(format!("sqlite migration 18 (jobs.system_prompt) failed: {e}"))
                })?;
        }
        if !job_cols.contains("system_prompt_replace") {
            sqlx::query(
                "ALTER TABLE jobs ADD COLUMN system_prompt_replace INTEGER NOT NULL DEFAULT 0",
            )
            .execute(&mut *tx)
            .await
            .map_err(|e| {
                BurlError::Store(format!(
                    "sqlite migration 18 (jobs.system_prompt_replace) failed: {e}"
                ))
            })?;
        }

        let tpl_cols = sqlite_table_columns(&mut tx, "user_templates").await?;
        if !tpl_cols.contains("system_prompt") {
            sqlx::query("ALTER TABLE user_templates ADD COLUMN system_prompt TEXT")
                .execute(&mut *tx)
                .await
                .map_err(|e| {
                    BurlError::Store(format!(
                        "sqlite migration 18 (user_templates.system_prompt) failed: {e}"
                    ))
                })?;
        }
        if !tpl_cols.contains("system_prompt_replace") {
            sqlx::query(
                "ALTER TABLE user_templates ADD COLUMN system_prompt_replace INTEGER NOT NULL DEFAULT 0",
            )
            .execute(&mut *tx)
            .await
            .map_err(|e| {
                BurlError::Store(format!(
                    "sqlite migration 18 (user_templates.system_prompt_replace) failed: {e}"
                ))
            })?;
        }

        record_sqlite_migration(&mut tx, 18, "0018_system_prompt").await?;
        tx.commit()
            .await
            .map_err(|e| BurlError::Store(format!("commit sqlite migration 18 failed: {e}")))?;
        info!(
            version = 18,
            name = "0018_system_prompt",
            "applied SQLite schema migration"
        );
    }

    if !applied.contains(&19) {
        let mut tx = pool
            .begin()
            .await
            .map_err(|e| BurlError::Store(format!("begin sqlite migration 19 failed: {e}")))?;

        let job_cols = sqlite_table_columns(&mut tx, "jobs").await?;
        for (col, ddl) in [
            (
                "auto_spawn_jobs",
                "ALTER TABLE jobs ADD COLUMN auto_spawn_jobs INTEGER NOT NULL DEFAULT 0",
            ),
            (
                "auto_spawn_max_depth",
                "ALTER TABLE jobs ADD COLUMN auto_spawn_max_depth INTEGER",
            ),
            (
                "auto_spawn_max_children",
                "ALTER TABLE jobs ADD COLUMN auto_spawn_max_children INTEGER",
            ),
            (
                "parent_job_id",
                "ALTER TABLE jobs ADD COLUMN parent_job_id TEXT",
            ),
            (
                "spawn_depth",
                "ALTER TABLE jobs ADD COLUMN spawn_depth INTEGER NOT NULL DEFAULT 0",
            ),
            (
                "applied_to_project_at",
                "ALTER TABLE jobs ADD COLUMN applied_to_project_at TEXT",
            ),
            (
                "applied_commit_sha",
                "ALTER TABLE jobs ADD COLUMN applied_commit_sha TEXT",
            ),
        ] {
            if !job_cols.contains(col) {
                sqlx::query(ddl).execute(&mut *tx).await.map_err(|e| {
                    BurlError::Store(format!("sqlite migration 19 (jobs.{col}) failed: {e}"))
                })?;
            }
        }
        sqlx::query("CREATE INDEX IF NOT EXISTS idx_jobs_parent_job_id ON jobs(parent_job_id)")
            .execute(&mut *tx)
            .await
            .map_err(|e| {
                BurlError::Store(format!(
                    "sqlite migration 19 (idx_jobs_parent_job_id) failed: {e}"
                ))
            })?;

        let tpl_cols = sqlite_table_columns(&mut tx, "user_templates").await?;
        for (col, ddl) in [
            (
                "auto_spawn_jobs",
                "ALTER TABLE user_templates ADD COLUMN auto_spawn_jobs INTEGER NOT NULL DEFAULT 0",
            ),
            (
                "auto_spawn_max_depth",
                "ALTER TABLE user_templates ADD COLUMN auto_spawn_max_depth INTEGER",
            ),
            (
                "auto_spawn_max_children",
                "ALTER TABLE user_templates ADD COLUMN auto_spawn_max_children INTEGER",
            ),
        ] {
            if !tpl_cols.contains(col) {
                sqlx::query(ddl).execute(&mut *tx).await.map_err(|e| {
                    BurlError::Store(format!(
                        "sqlite migration 19 (user_templates.{col}) failed: {e}"
                    ))
                })?;
            }
        }

        record_sqlite_migration(&mut tx, 19, "0019_auto_spawn_jobs").await?;
        tx.commit()
            .await
            .map_err(|e| BurlError::Store(format!("commit sqlite migration 19 failed: {e}")))?;
        info!(
            version = 19,
            name = "0019_auto_spawn_jobs",
            "applied SQLite schema migration"
        );
    }

    list_sqlite_migrations(pool).await
}

async fn record_sqlite_migration(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    version: i64,
    name: &str,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO schema_migrations (version, name, applied_at) VALUES (?1, ?2, ?3)",
    )
    .bind(version)
    .bind(name)
    .bind(Utc::now().to_rfc3339())
    .execute(&mut **tx)
    .await
    .map_err(|e| BurlError::Store(format!("record sqlite migration {version} failed: {e}")))?;
    Ok(())
}

pub async fn list_postgres_migrations(pool: &PgPool) -> Result<Vec<AppliedMigration>> {
    let rows = sqlx::query(
        "SELECT version, name, applied_at FROM schema_migrations ORDER BY version ASC",
    )
    .fetch_all(pool)
    .await
    .map_err(|e| BurlError::Store(format!("list postgres schema_migrations failed: {e}")))?;

    Ok(rows
        .into_iter()
        .map(|r| AppliedMigration {
            version: r.get("version"),
            name: r.get("name"),
            applied_at: r.get("applied_at"),
        })
        .collect())
}

/// Runs numbered, transactional PostgreSQL schema migrations tracked in `schema_migrations`.
/// Uses a PostgreSQL transaction-scoped advisory lock so concurrently starting HA replicas
/// serialize schema upgrades without lock/DDL conflicts.
pub async fn run_postgres_migrations(pool: &PgPool) -> Result<Vec<AppliedMigration>> {
    let mut tx = pool
        .begin()
        .await
        .map_err(|e| BurlError::Store(format!("begin postgres migration tx failed: {e}")))?;

    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(PG_MIGRATION_ADVISORY_LOCK_KEY)
        .execute(&mut *tx)
        .await
        .map_err(|e| BurlError::Store(format!("acquire postgres migration lock failed: {e}")))?;

    sqlx::query(
        r#"
        CREATE TABLE IF NOT EXISTS schema_migrations (
            version BIGINT PRIMARY KEY NOT NULL,
            name TEXT NOT NULL,
            applied_at TEXT NOT NULL
        )
        "#,
    )
    .execute(&mut *tx)
    .await
    .map_err(|e| BurlError::Store(format!("init postgres schema_migrations failed: {e}")))?;

    let rows = sqlx::query("SELECT version FROM schema_migrations")
        .fetch_all(&mut *tx)
        .await
        .map_err(|e| BurlError::Store(format!("read postgres schema_migrations failed: {e}")))?;
    let applied: HashSet<i64> = rows.into_iter().map(|r| r.get::<i64, _>("version")).collect();

    if !applied.contains(&1) {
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
                last_seq BIGINT NOT NULL DEFAULT 0
            )
            "#,
        )
        .execute(&mut *tx)
        .await
        .map_err(|e| BurlError::Store(format!("postgres migration 1 (jobs) failed: {e}")))?;

        sqlx::query(
            r#"
            CREATE TABLE IF NOT EXISTS job_events (
                job_id TEXT NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
                seq BIGINT NOT NULL,
                ts TEXT NOT NULL,
                payload TEXT NOT NULL,
                PRIMARY KEY (job_id, seq)
            )
            "#,
        )
        .execute(&mut *tx)
        .await
        .map_err(|e| BurlError::Store(format!("postgres migration 1 (job_events) failed: {e}")))?;

        sqlx::query("CREATE INDEX IF NOT EXISTS idx_jobs_created_at ON jobs(created_at DESC)")
            .execute(&mut *tx)
            .await
            .map_err(|e| BurlError::Store(format!("postgres migration 1 (index) failed: {e}")))?;

        record_pg_migration(&mut tx, 1, "0001_initial_jobs_and_events").await?;
        info!(version = 1, name = "0001_initial_jobs_and_events", "applied PostgreSQL schema migration");
    }

    if !applied.contains(&2) {
        for ddl in [
            "ALTER TABLE jobs ADD COLUMN IF NOT EXISTS turns INTEGER NOT NULL DEFAULT 0",
            "ALTER TABLE jobs ADD COLUMN IF NOT EXISTS input_tokens BIGINT NOT NULL DEFAULT 0",
            "ALTER TABLE jobs ADD COLUMN IF NOT EXISTS output_tokens BIGINT NOT NULL DEFAULT 0",
            "ALTER TABLE jobs ADD COLUMN IF NOT EXISTS estimated_cost_usd DOUBLE PRECISION",
            "ALTER TABLE jobs ADD COLUMN IF NOT EXISTS checkpoint_json TEXT",
        ] {
            sqlx::query(ddl).execute(&mut *tx).await.map_err(|e| {
                BurlError::Store(format!("postgres migration 2 failed: {e}"))
            })?;
        }
        record_pg_migration(&mut tx, 2, "0002_telemetry_and_checkpoints").await?;
        info!(version = 2, name = "0002_telemetry_and_checkpoints", "applied PostgreSQL schema migration");
    }

    if !applied.contains(&3) {
        for ddl in [
            "ALTER TABLE jobs ADD COLUMN IF NOT EXISTS require_approval BOOLEAN NOT NULL DEFAULT FALSE",
            "ALTER TABLE jobs ADD COLUMN IF NOT EXISTS max_turns INTEGER",
            "ALTER TABLE jobs ADD COLUMN IF NOT EXISTS max_cost_usd DOUBLE PRECISION",
            "CREATE INDEX IF NOT EXISTS idx_jobs_status_created_at ON jobs(status, created_at DESC)",
            "CREATE INDEX IF NOT EXISTS idx_jobs_finished_at ON jobs(finished_at)",
        ] {
            sqlx::query(ddl).execute(&mut *tx).await.map_err(|e| {
                BurlError::Store(format!("postgres migration 3 failed: {e}"))
            })?;
        }
        record_pg_migration(&mut tx, 3, "0003_guardrails_and_indexes").await?;
        info!(version = 3, name = "0003_guardrails_and_indexes", "applied PostgreSQL schema migration");
    }

    if !applied.contains(&4) {
        sqlx::query(
            r#"
            CREATE TABLE IF NOT EXISTS settings_records (
                namespace TEXT NOT NULL,
                record_key TEXT NOT NULL,
                value_json TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                PRIMARY KEY (namespace, record_key)
            )
            "#,
        )
        .execute(&mut *tx)
        .await
        .map_err(|e| BurlError::Store(format!("postgres migration 4 (settings_records) failed: {e}")))?;
        record_pg_migration(&mut tx, 4, "0004_settings_records").await?;
        info!(version = 4, name = "0004_settings_records", "applied PostgreSQL schema migration");
    }

    if !applied.contains(&5) {
        sqlx::query(
            r#"
            CREATE TABLE IF NOT EXISTS job_command_runs (
                id TEXT PRIMARY KEY NOT NULL,
                job_id TEXT NOT NULL,
                job_title TEXT NOT NULL,
                repo_path TEXT NOT NULL,
                agent TEXT NOT NULL,
                chain_seq BIGINT NOT NULL,
                event_seq BIGINT,
                turn INTEGER,
                tool_call_id TEXT,
                tool_name TEXT NOT NULL,
                command TEXT NOT NULL,
                working_dir TEXT,
                started_at TEXT NOT NULL,
                finished_at TEXT,
                duration_ms BIGINT,
                exit_code INTEGER,
                output_excerpt TEXT,
                approval_outcome TEXT NOT NULL,
                policy_action TEXT,
                policy_rule TEXT,
                prev_hash TEXT NOT NULL,
                entry_hash TEXT NOT NULL
            )
            "#,
        )
        .execute(&mut *tx)
        .await
        .map_err(|e| BurlError::Store(format!("postgres migration 5 (job_command_runs) failed: {e}")))?;

        sqlx::query(
            r#"
            CREATE TABLE IF NOT EXISTS job_file_changes (
                id TEXT PRIMARY KEY NOT NULL,
                job_id TEXT NOT NULL,
                job_title TEXT NOT NULL,
                repo_path TEXT NOT NULL,
                agent TEXT NOT NULL,
                chain_seq BIGINT NOT NULL,
                event_seq BIGINT,
                turn INTEGER,
                tool_call_id TEXT,
                source TEXT NOT NULL,
                change_kind TEXT NOT NULL,
                path TEXT NOT NULL,
                old_path TEXT,
                before_sha256 TEXT,
                after_sha256 TEXT,
                added_lines INTEGER NOT NULL DEFAULT 0,
                removed_lines INTEGER NOT NULL DEFAULT 0,
                diff_patch TEXT,
                approval_outcome TEXT NOT NULL,
                policy_action TEXT,
                policy_rule TEXT,
                created_at TEXT NOT NULL,
                prev_hash TEXT NOT NULL,
                entry_hash TEXT NOT NULL
            )
            "#,
        )
        .execute(&mut *tx)
        .await
        .map_err(|e| BurlError::Store(format!("postgres migration 5 (job_file_changes) failed: {e}")))?;

        for idx in [
            "CREATE INDEX IF NOT EXISTS idx_cmd_runs_job_chain ON job_command_runs(job_id, chain_seq)",
            "CREATE INDEX IF NOT EXISTS idx_cmd_runs_started ON job_command_runs(started_at DESC)",
            "CREATE INDEX IF NOT EXISTS idx_cmd_runs_repo ON job_command_runs(repo_path)",
            "CREATE INDEX IF NOT EXISTS idx_file_changes_job_chain ON job_file_changes(job_id, chain_seq)",
            "CREATE INDEX IF NOT EXISTS idx_file_changes_created ON job_file_changes(created_at DESC)",
            "CREATE INDEX IF NOT EXISTS idx_file_changes_repo ON job_file_changes(repo_path)",
        ] {
            sqlx::query(idx)
                .execute(&mut *tx)
                .await
                .map_err(|e| BurlError::Store(format!("postgres migration 5 (index) failed: {e}")))?;
        }

        record_pg_migration(&mut tx, 5, "0005_audit_trail").await?;
        info!(version = 5, name = "0005_audit_trail", "applied PostgreSQL schema migration");
    }

    if !applied.contains(&6) {
        for ddl in [
            "ALTER TABLE jobs ADD COLUMN IF NOT EXISTS created_by TEXT",
            "ALTER TABLE jobs ADD COLUMN IF NOT EXISTS created_by_name TEXT",
            "ALTER TABLE jobs ADD COLUMN IF NOT EXISTS visibility TEXT NOT NULL DEFAULT 'shared'",
            "ALTER TABLE job_command_runs ADD COLUMN IF NOT EXISTS actor_id TEXT",
            "ALTER TABLE job_command_runs ADD COLUMN IF NOT EXISTS actor_name TEXT",
            "ALTER TABLE job_file_changes ADD COLUMN IF NOT EXISTS actor_id TEXT",
            "ALTER TABLE job_file_changes ADD COLUMN IF NOT EXISTS actor_name TEXT",
            r#"
            CREATE TABLE IF NOT EXISTS users (
                id TEXT PRIMARY KEY NOT NULL,
                username TEXT NOT NULL UNIQUE,
                display_name TEXT NOT NULL,
                email TEXT,
                avatar_url TEXT,
                role TEXT NOT NULL,
                oidc_subject TEXT,
                oidc_issuer TEXT,
                disabled BOOLEAN NOT NULL DEFAULT FALSE,
                created_at TEXT NOT NULL,
                last_login_at TEXT,
                UNIQUE(oidc_issuer, oidc_subject)
            )
            "#,
            r#"
            CREATE TABLE IF NOT EXISTS sessions (
                id TEXT PRIMARY KEY NOT NULL,
                user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                token_hash TEXT NOT NULL UNIQUE,
                created_at TEXT NOT NULL,
                expires_at TEXT NOT NULL,
                last_seen_at TEXT NOT NULL,
                user_agent TEXT,
                ip_address TEXT
            )
            "#,
            r#"
            CREATE TABLE IF NOT EXISTS api_tokens (
                id TEXT PRIMARY KEY NOT NULL,
                user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                name TEXT NOT NULL,
                token_prefix TEXT NOT NULL,
                token_hash TEXT NOT NULL UNIQUE,
                scopes_json TEXT NOT NULL DEFAULT '[]',
                created_at TEXT NOT NULL,
                expires_at TEXT,
                last_used_at TEXT,
                revoked_at TEXT
            )
            "#,
            r#"
            CREATE TABLE IF NOT EXISTS audit_events (
                id TEXT PRIMARY KEY NOT NULL,
                ts TEXT NOT NULL,
                actor_id TEXT,
                actor_name TEXT,
                actor_role TEXT,
                action TEXT NOT NULL,
                target_type TEXT,
                target_id TEXT,
                summary TEXT NOT NULL,
                metadata_json TEXT NOT NULL DEFAULT '{}',
                ip_address TEXT
            )
            "#,
            r#"
            CREATE TABLE IF NOT EXISTS user_templates (
                id TEXT NOT NULL,
                user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                name TEXT NOT NULL,
                description TEXT,
                agent TEXT NOT NULL,
                prompt TEXT NOT NULL,
                model TEXT,
                require_approval BOOLEAN NOT NULL DEFAULT FALSE,
                max_turns INTEGER,
                max_cost_usd DOUBLE PRECISION,
                visibility TEXT NOT NULL DEFAULT 'shared',
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                PRIMARY KEY (user_id, id)
            )
            "#,
            "CREATE INDEX IF NOT EXISTS idx_jobs_created_by ON jobs(created_by, created_at DESC)",
            "CREATE INDEX IF NOT EXISTS idx_sessions_user_id ON sessions(user_id)",
            "CREATE INDEX IF NOT EXISTS idx_sessions_expires_at ON sessions(expires_at)",
            "CREATE INDEX IF NOT EXISTS idx_api_tokens_user_id ON api_tokens(user_id)",
            "CREATE INDEX IF NOT EXISTS idx_audit_events_ts ON audit_events(ts DESC)",
            "CREATE INDEX IF NOT EXISTS idx_audit_events_action ON audit_events(action)",
        ] {
            sqlx::query(ddl).execute(&mut *tx).await.map_err(|e| {
                BurlError::Store(format!("postgres migration 6 failed: {e}"))
            })?;
        }

        record_pg_migration(&mut tx, 6, "0006_multi_user_rbac").await?;
        info!(version = 6, name = "0006_multi_user_rbac", "applied PostgreSQL schema migration");
    }

    if !applied.contains(&7) {
        for ddl in [
            r#"
            CREATE TABLE IF NOT EXISTS pipelines (
                id TEXT PRIMARY KEY NOT NULL,
                name TEXT NOT NULL,
                description TEXT,
                repo_path TEXT,
                base_branch TEXT,
                source_path TEXT,
                definition_json TEXT NOT NULL,
                yaml_source TEXT,
                schedule_cron TEXT,
                schedule_enabled BOOLEAN NOT NULL DEFAULT FALSE,
                next_run_at TEXT,
                webhook_enabled BOOLEAN NOT NULL DEFAULT FALSE,
                webhook_secret_enc TEXT,
                visibility TEXT NOT NULL DEFAULT 'shared',
                created_by TEXT,
                created_by_name TEXT,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                last_run_at TEXT
            )
            "#,
            r#"
            CREATE TABLE IF NOT EXISTS pipeline_runs (
                id TEXT PRIMARY KEY NOT NULL,
                pipeline_id TEXT NOT NULL REFERENCES pipelines(id) ON DELETE CASCADE,
                pipeline_name TEXT NOT NULL,
                status TEXT NOT NULL,
                trigger_kind TEXT NOT NULL,
                trigger_actor TEXT,
                trigger_payload_json TEXT,
                inputs_json TEXT NOT NULL DEFAULT '{}',
                visibility TEXT NOT NULL DEFAULT 'shared',
                created_by TEXT,
                created_by_name TEXT,
                created_at TEXT NOT NULL,
                started_at TEXT,
                finished_at TEXT,
                error_message TEXT
            )
            "#,
            r#"
            CREATE TABLE IF NOT EXISTS pipeline_steps (
                id TEXT PRIMARY KEY NOT NULL,
                run_id TEXT NOT NULL REFERENCES pipeline_runs(id) ON DELETE CASCADE,
                step_key TEXT NOT NULL,
                step_name TEXT NOT NULL,
                kind TEXT NOT NULL DEFAULT 'job',
                status TEXT NOT NULL,
                job_id TEXT,
                attempt INTEGER NOT NULL DEFAULT 0,
                max_retries INTEGER NOT NULL DEFAULT 0,
                outputs_json TEXT NOT NULL DEFAULT '{}',
                approval_note TEXT,
                approved_by_id TEXT,
                approved_by_name TEXT,
                started_at TEXT,
                finished_at TEXT,
                error_message TEXT,
                UNIQUE(run_id, step_key)
            )
            "#,
            r#"
            CREATE TABLE IF NOT EXISTS pipeline_artifacts (
                id TEXT PRIMARY KEY NOT NULL,
                run_id TEXT NOT NULL REFERENCES pipeline_runs(id) ON DELETE CASCADE,
                step_key TEXT NOT NULL,
                job_id TEXT,
                name TEXT NOT NULL,
                content_type TEXT NOT NULL,
                size_bytes BIGINT NOT NULL DEFAULT 0,
                sha256 TEXT NOT NULL,
                storage_kind TEXT NOT NULL DEFAULT 'local',
                storage_uri TEXT NOT NULL,
                metadata_json TEXT NOT NULL DEFAULT '{}',
                created_at TEXT NOT NULL
            )
            "#,
            "CREATE INDEX IF NOT EXISTS idx_pipelines_schedule ON pipelines(schedule_enabled, next_run_at)",
            "CREATE INDEX IF NOT EXISTS idx_pipeline_runs_pipeline ON pipeline_runs(pipeline_id, created_at DESC)",
            "CREATE INDEX IF NOT EXISTS idx_pipeline_runs_created_at ON pipeline_runs(created_at DESC)",
            "CREATE INDEX IF NOT EXISTS idx_pipeline_steps_run_id ON pipeline_steps(run_id)",
            "CREATE INDEX IF NOT EXISTS idx_pipeline_artifacts_run_id ON pipeline_artifacts(run_id, step_key)",
        ] {
            sqlx::query(ddl).execute(&mut *tx).await.map_err(|e| {
                BurlError::Store(format!("postgres migration 7 failed: {e}"))
            })?;
        }

        record_pg_migration(&mut tx, 7, "0007_pipelines_artifacts_triggers").await?;
        info!(version = 7, name = "0007_pipelines_artifacts_triggers", "applied PostgreSQL schema migration");
    }

    if !applied.contains(&8) {
        sqlx::query("ALTER TABLE jobs ADD COLUMN IF NOT EXISTS runtime_plugin_id TEXT")
            .execute(&mut *tx)
            .await
            .map_err(|e| BurlError::Store(format!("postgres migration 8 failed: {e}")))?;
        record_pg_migration(&mut tx, 8, "0008_runtime_plugins").await?;
        info!(version = 8, name = "0008_runtime_plugins", "applied PostgreSQL schema migration");
    }

    if !applied.contains(&9) {
        for ddl in [
            r#"
            CREATE TABLE IF NOT EXISTS job_turn_checkpoints (
                job_id TEXT NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
                turn INTEGER NOT NULL,
                checkpoint_json TEXT NOT NULL,
                git_head_sha TEXT,
                git_tree_sha TEXT,
                input_tokens BIGINT NOT NULL DEFAULT 0,
                output_tokens BIGINT NOT NULL DEFAULT 0,
                estimated_cost_usd DOUBLE PRECISION,
                summary TEXT,
                created_at TEXT NOT NULL,
                PRIMARY KEY (job_id, turn)
            )
            "#,
            "CREATE INDEX IF NOT EXISTS idx_job_turn_checkpoints_job ON job_turn_checkpoints(job_id, turn ASC)",
        ] {
            sqlx::query(ddl).execute(&mut *tx).await.map_err(|e| {
                BurlError::Store(format!("postgres migration 9 failed: {e}"))
            })?;
        }
        record_pg_migration(&mut tx, 9, "0009_turn_checkpoints").await?;
        info!(version = 9, name = "0009_turn_checkpoints", "applied PostgreSQL schema migration");
    }

    if !applied.contains(&10) {
        for ddl in [
            "ALTER TABLE jobs ADD COLUMN IF NOT EXISTS comparison_id TEXT",
            "CREATE INDEX IF NOT EXISTS idx_jobs_comparison_id ON jobs(comparison_id)",
            r#"
            CREATE TABLE IF NOT EXISTS job_comparisons (
                id TEXT PRIMARY KEY NOT NULL,
                title TEXT NOT NULL,
                prompt TEXT NOT NULL,
                repo_path TEXT NOT NULL,
                base_branch TEXT,
                winner_job_id TEXT,
                created_by TEXT,
                created_by_name TEXT,
                visibility TEXT NOT NULL DEFAULT 'shared',
                created_at TEXT NOT NULL,
                resolved_at TEXT
            )
            "#,
            "CREATE INDEX IF NOT EXISTS idx_job_comparisons_created ON job_comparisons(created_at DESC)",
        ] {
            sqlx::query(ddl).execute(&mut *tx).await.map_err(|e| {
                BurlError::Store(format!("postgres migration 10 failed: {e}"))
            })?;
        }
        record_pg_migration(&mut tx, 10, "0010_job_comparisons").await?;
        info!(version = 10, name = "0010_job_comparisons", "applied PostgreSQL schema migration");
    }

    if !applied.contains(&11) {
        for ddl in [
            "ALTER TABLE pipeline_steps ADD COLUMN IF NOT EXISTS step_order INTEGER NOT NULL DEFAULT 0",
            "CREATE UNIQUE INDEX IF NOT EXISTS idx_job_command_runs_job_chain_seq ON job_command_runs(job_id, chain_seq)",
            "CREATE UNIQUE INDEX IF NOT EXISTS idx_job_file_changes_job_chain_seq ON job_file_changes(job_id, chain_seq)",
            "CREATE UNIQUE INDEX IF NOT EXISTS idx_users_username_lower ON users(lower(username))",
            "CREATE INDEX IF NOT EXISTS idx_pipeline_steps_job_id ON pipeline_steps(job_id)",
        ] {
            sqlx::query(ddl).execute(&mut *tx).await.map_err(|e| {
                BurlError::Store(format!("postgres migration 11 failed: {e}"))
            })?;
        }
        record_pg_migration(&mut tx, 11, "0011_security_integrity_indexes").await?;
        info!(version = 11, name = "0011_security_integrity_indexes", "applied PostgreSQL schema migration");
    }

    if !applied.contains(&12) {
        for ddl in [
            "ALTER TABLE jobs ADD COLUMN IF NOT EXISTS project_id TEXT",
            "ALTER TABLE jobs ADD COLUMN IF NOT EXISTS task_id TEXT",
            "ALTER TABLE pipelines ADD COLUMN IF NOT EXISTS project_id TEXT",
            "ALTER TABLE job_comparisons ADD COLUMN IF NOT EXISTS project_id TEXT",
            r#"
            CREATE TABLE IF NOT EXISTS projects (
                id TEXT PRIMARY KEY NOT NULL,
                slug TEXT NOT NULL UNIQUE,
                name TEXT NOT NULL,
                description TEXT,
                source_kind TEXT NOT NULL DEFAULT 'upload',
                repo_url TEXT,
                default_branch TEXT,
                workspace_path TEXT NOT NULL,
                visibility TEXT NOT NULL DEFAULT 'shared',
                created_by TEXT,
                created_by_name TEXT,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            )
            "#,
            r#"
            CREATE TABLE IF NOT EXISTS project_tasks (
                id TEXT PRIMARY KEY NOT NULL,
                project_id TEXT NOT NULL,
                title TEXT NOT NULL,
                description TEXT NOT NULL DEFAULT '',
                status TEXT NOT NULL DEFAULT 'todo',
                priority TEXT NOT NULL DEFAULT 'medium',
                labels_json TEXT NOT NULL DEFAULT '[]',
                default_agent TEXT,
                default_model TEXT,
                base_branch TEXT,
                latest_job_id TEXT,
                created_by TEXT,
                created_by_name TEXT,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            )
            "#,
            "CREATE INDEX IF NOT EXISTS idx_projects_updated ON projects(updated_at DESC)",
            "CREATE INDEX IF NOT EXISTS idx_project_tasks_project ON project_tasks(project_id, updated_at DESC)",
            "CREATE INDEX IF NOT EXISTS idx_jobs_project_id ON jobs(project_id)",
            "CREATE INDEX IF NOT EXISTS idx_jobs_task_id ON jobs(task_id)",
            "CREATE INDEX IF NOT EXISTS idx_pipelines_project_id ON pipelines(project_id)",
            "CREATE INDEX IF NOT EXISTS idx_job_comparisons_project_id ON job_comparisons(project_id)",
        ] {
            sqlx::query(ddl).execute(&mut *tx).await.map_err(|e| {
                BurlError::Store(format!("postgres migration 12 failed: {e}"))
            })?;
        }
        record_pg_migration(&mut tx, 12, "0012_projects_and_tasks").await?;
        info!(version = 12, name = "0012_projects_and_tasks", "applied PostgreSQL schema migration");
    }

    if !applied.contains(&13) {
        for ddl in [
            "ALTER TABLE users ADD COLUMN IF NOT EXISTS password_hash TEXT",
            "ALTER TABLE users ADD COLUMN IF NOT EXISTS auth_source TEXT NOT NULL DEFAULT 'local'",
            "ALTER TABLE users ADD COLUMN IF NOT EXISTS ldap_dn TEXT",
            "UPDATE users SET auth_source = 'oidc' WHERE oidc_subject IS NOT NULL AND auth_source = 'local'",
            "CREATE UNIQUE INDEX IF NOT EXISTS idx_users_ldap_dn ON users(ldap_dn) WHERE ldap_dn IS NOT NULL",
            "CREATE INDEX IF NOT EXISTS idx_users_email_lower ON users(lower(email)) WHERE email IS NOT NULL",
        ] {
            sqlx::query(ddl).execute(&mut *tx).await.map_err(|e| {
                BurlError::Store(format!("postgres migration 13 failed: {e}"))
            })?;
        }
        record_pg_migration(&mut tx, 13, "0013_local_passwords_and_ldap").await?;
        info!(version = 13, name = "0013_local_passwords_and_ldap", "applied PostgreSQL schema migration");
    }

    if !applied.contains(&14) {
        for ddl in [
            "ALTER TABLE jobs ADD COLUMN IF NOT EXISTS runner_tags_json TEXT NOT NULL DEFAULT '[]'",
            "ALTER TABLE jobs ADD COLUMN IF NOT EXISTS assigned_node_id TEXT",
            "ALTER TABLE jobs ADD COLUMN IF NOT EXISTS assigned_node_name TEXT",
            r#"
            CREATE TABLE IF NOT EXISTS runner_nodes (
                id TEXT PRIMARY KEY NOT NULL,
                name TEXT NOT NULL UNIQUE,
                token_prefix TEXT NOT NULL,
                token_hash TEXT NOT NULL UNIQUE,
                tags_json TEXT NOT NULL DEFAULT '[]',
                executor TEXT NOT NULL DEFAULT 'local',
                max_concurrency INTEGER NOT NULL DEFAULT 4,
                draining BOOLEAN NOT NULL DEFAULT FALSE,
                os TEXT,
                arch TEXT,
                hostname TEXT,
                version TEXT,
                container_cli TEXT,
                available_agents_json TEXT NOT NULL DEFAULT '[]',
                last_heartbeat_at TEXT,
                created_at TEXT NOT NULL
            )
            "#,
            "CREATE INDEX IF NOT EXISTS idx_jobs_assigned_node ON jobs(assigned_node_id)",
        ] {
            sqlx::query(ddl).execute(&mut *tx).await.map_err(|e| {
                BurlError::Store(format!("postgres migration 14 failed: {e}"))
            })?;
        }
        record_pg_migration(&mut tx, 14, "0014_remote_runner_nodes").await?;
        info!(version = 14, name = "0014_remote_runner_nodes", "applied PostgreSQL schema migration");
    }

    if !applied.contains(&15) {
        for ddl in [
            "ALTER TABLE jobs ADD COLUMN IF NOT EXISTS queue TEXT",
            "ALTER TABLE runner_nodes ADD COLUMN IF NOT EXISTS assigned_queues_json TEXT NOT NULL DEFAULT '[]'",
            "ALTER TABLE runner_nodes ADD COLUMN IF NOT EXISTS assigned_users_json TEXT NOT NULL DEFAULT '[]'",
            "CREATE INDEX IF NOT EXISTS idx_jobs_queue ON jobs(queue)",
        ] {
            sqlx::query(ddl).execute(&mut *tx).await.map_err(|e| {
                BurlError::Store(format!("postgres migration 15 failed: {e}"))
            })?;
        }
        record_pg_migration(&mut tx, 15, "0015_node_user_queue_assignments").await?;
        info!(
            version = 15,
            name = "0015_node_user_queue_assignments",
            "applied PostgreSQL schema migration"
        );
    }

    if !applied.contains(&16) {
        for ddl in [
            "ALTER TABLE jobs ADD COLUMN IF NOT EXISTS thinking_token_budget INTEGER",
            "ALTER TABLE user_templates ADD COLUMN IF NOT EXISTS thinking_token_budget INTEGER",
        ] {
            sqlx::query(ddl).execute(&mut *tx).await.map_err(|e| {
                BurlError::Store(format!("postgres migration 16 failed: {e}"))
            })?;
        }
        record_pg_migration(&mut tx, 16, "0016_thinking_token_budget").await?;
        info!(
            version = 16,
            name = "0016_thinking_token_budget",
            "applied PostgreSQL schema migration"
        );
    }

    if !applied.contains(&17) {
        for ddl in [
            "ALTER TABLE jobs ADD COLUMN IF NOT EXISTS orchestrator_model TEXT",
            "ALTER TABLE jobs ADD COLUMN IF NOT EXISTS orchestrator_thinking_token_budget INTEGER",
            "ALTER TABLE user_templates ADD COLUMN IF NOT EXISTS orchestrator_model TEXT",
            "ALTER TABLE user_templates ADD COLUMN IF NOT EXISTS orchestrator_thinking_token_budget INTEGER",
        ] {
            sqlx::query(ddl).execute(&mut *tx).await.map_err(|e| {
                BurlError::Store(format!("postgres migration 17 failed: {e}"))
            })?;
        }
        record_pg_migration(&mut tx, 17, "0017_orchestrator_model").await?;
        info!(
            version = 17,
            name = "0017_orchestrator_model",
            "applied PostgreSQL schema migration"
        );
    }

    if !applied.contains(&18) {
        for ddl in [
            "ALTER TABLE jobs ADD COLUMN IF NOT EXISTS system_prompt TEXT",
            "ALTER TABLE jobs ADD COLUMN IF NOT EXISTS system_prompt_replace BOOLEAN NOT NULL DEFAULT FALSE",
            "ALTER TABLE user_templates ADD COLUMN IF NOT EXISTS system_prompt TEXT",
            "ALTER TABLE user_templates ADD COLUMN IF NOT EXISTS system_prompt_replace BOOLEAN NOT NULL DEFAULT FALSE",
        ] {
            sqlx::query(ddl).execute(&mut *tx).await.map_err(|e| {
                BurlError::Store(format!("postgres migration 18 failed: {e}"))
            })?;
        }
        record_pg_migration(&mut tx, 18, "0018_system_prompt").await?;
        info!(
            version = 18,
            name = "0018_system_prompt",
            "applied PostgreSQL schema migration"
        );
    }

    if !applied.contains(&19) {
        for ddl in [
            "ALTER TABLE jobs ADD COLUMN IF NOT EXISTS auto_spawn_jobs BOOLEAN NOT NULL DEFAULT FALSE",
            "ALTER TABLE jobs ADD COLUMN IF NOT EXISTS auto_spawn_max_depth INTEGER",
            "ALTER TABLE jobs ADD COLUMN IF NOT EXISTS auto_spawn_max_children INTEGER",
            "ALTER TABLE jobs ADD COLUMN IF NOT EXISTS parent_job_id TEXT",
            "ALTER TABLE jobs ADD COLUMN IF NOT EXISTS spawn_depth INTEGER NOT NULL DEFAULT 0",
            "ALTER TABLE jobs ADD COLUMN IF NOT EXISTS applied_to_project_at TEXT",
            "ALTER TABLE jobs ADD COLUMN IF NOT EXISTS applied_commit_sha TEXT",
            "CREATE INDEX IF NOT EXISTS idx_jobs_parent_job_id ON jobs(parent_job_id)",
            "ALTER TABLE user_templates ADD COLUMN IF NOT EXISTS auto_spawn_jobs BOOLEAN NOT NULL DEFAULT FALSE",
            "ALTER TABLE user_templates ADD COLUMN IF NOT EXISTS auto_spawn_max_depth INTEGER",
            "ALTER TABLE user_templates ADD COLUMN IF NOT EXISTS auto_spawn_max_children INTEGER",
        ] {
            sqlx::query(ddl).execute(&mut *tx).await.map_err(|e| {
                BurlError::Store(format!("postgres migration 19 failed: {e}"))
            })?;
        }
        record_pg_migration(&mut tx, 19, "0019_auto_spawn_jobs").await?;
        info!(
            version = 19,
            name = "0019_auto_spawn_jobs",
            "applied PostgreSQL schema migration"
        );
    }

    tx.commit()
        .await
        .map_err(|e| BurlError::Store(format!("commit postgres migrations failed: {e}")))?;

    list_postgres_migrations(pool).await
}

async fn record_pg_migration(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    version: i64,
    name: &str,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO schema_migrations (version, name, applied_at) VALUES ($1, $2, $3)",
    )
    .bind(version)
    .bind(name)
    .bind(Utc::now().to_rfc3339())
    .execute(&mut **tx)
    .await
    .map_err(|e| BurlError::Store(format!("record postgres migration {version} failed: {e}")))?;
    Ok(())
}
