use crate::parse_dt;
use burl_core::{
    compute_command_entry_hash, compute_file_change_entry_hash, path_glob_match, AgentKind,
    ApprovalOutcome, AuditQueryFilter, BurlError, FileChangeKind, JobCommandRun, JobFileChange,
    NewCommandRun, NewFileChange, PolicyAction, Result, AUDIT_GENESIS_HASH,
};
use chrono::{DateTime, Utc};
use sqlx::{PgPool, Postgres, Row, Sqlite, SqlitePool, Transaction};
use std::str::FromStr;
use uuid::Uuid;

fn pg_job_audit_lock_key(job_id: Uuid) -> i64 {
    let bytes = job_id.as_bytes();
    let hi = i64::from_be_bytes([
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
    ]);
    hi ^ 0x5A3C_91E7_4B2D_1005
}

async fn sqlite_chain_head(
    conn: &mut sqlx::SqliteConnection,
    job_id: &str,
) -> Result<(i64, String)> {
    let row = sqlx::query(
        r#"
        SELECT chain_seq, entry_hash FROM (
            SELECT chain_seq, entry_hash FROM job_command_runs WHERE job_id = ?1
            UNION ALL
            SELECT chain_seq, entry_hash FROM job_file_changes WHERE job_id = ?1
        )
        ORDER BY chain_seq DESC
        LIMIT 1
        "#,
    )
    .bind(job_id)
    .fetch_optional(&mut *conn)
    .await
    .map_err(|e| BurlError::Store(format!("sqlite read audit chain head failed: {e}")))?;

    Ok(match row {
        Some(r) => (
            r.get::<i64, _>("chain_seq"),
            r.get::<String, _>("entry_hash"),
        ),
        None => (0, AUDIT_GENESIS_HASH.to_string()),
    })
}

async fn pg_chain_head(tx: &mut Transaction<'_, Postgres>, job_id: &str) -> Result<(i64, String)> {
    let row = sqlx::query(
        r#"
        SELECT chain_seq, entry_hash FROM (
            SELECT chain_seq, entry_hash FROM job_command_runs WHERE job_id = $1
            UNION ALL
            SELECT chain_seq, entry_hash FROM job_file_changes WHERE job_id = $1
        ) AS combined
        ORDER BY chain_seq DESC
        LIMIT 1
        "#,
    )
    .bind(job_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(|e| BurlError::Store(format!("pg read audit chain head failed: {e}")))?;

    Ok(match row {
        Some(r) => (
            r.get::<i64, _>("chain_seq"),
            r.get::<String, _>("entry_hash"),
        ),
        None => (0, AUDIT_GENESIS_HASH.to_string()),
    })
}

pub async fn sqlite_append_command_run(
    pool: &SqlitePool,
    entry: NewCommandRun,
) -> Result<JobCommandRun> {
    let mut tx: Transaction<'_, Sqlite> = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|e| BurlError::Store(format!("begin immediate sqlite audit cmd failed: {e}")))?;

    let job_id_str = entry.job_id.to_string();
    let (prev_seq, prev_hash) = sqlite_chain_head(&mut tx, &job_id_str).await?;

    let mut rec = JobCommandRun {
        id: Uuid::new_v4(),
        job_id: entry.job_id,
        job_title: entry.job_title,
        repo_path: entry.repo_path,
        agent: entry.agent,
        chain_seq: prev_seq + 1,
        event_seq: entry.event_seq,
        turn: entry.turn,
        tool_call_id: entry.tool_call_id,
        tool_name: entry.tool_name,
        command: entry.command,
        working_dir: entry.working_dir,
        started_at: entry.started_at,
        finished_at: entry.finished_at,
        duration_ms: entry.duration_ms,
        exit_code: entry.exit_code,
        output_excerpt: entry.output_excerpt,
        approval_outcome: entry.approval_outcome,
        policy_action: entry.policy_action,
        policy_rule: entry.policy_rule,
        actor_id: entry.actor_id,
        actor_name: entry.actor_name,
        prev_hash,
        entry_hash: String::new(),
    };
    rec.entry_hash = compute_command_entry_hash(&rec);

    sqlx::query(
        r#"
        INSERT INTO job_command_runs (
            id, job_id, job_title, repo_path, agent, chain_seq, event_seq, turn,
            tool_call_id, tool_name, command, working_dir, started_at, finished_at,
            duration_ms, exit_code, output_excerpt, approval_outcome,
            policy_action, policy_rule, actor_id, actor_name, prev_hash, entry_hash
        ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8,
            ?9, ?10, ?11, ?12, ?13, ?14,
            ?15, ?16, ?17, ?18,
            ?19, ?20, ?21, ?22, ?23, ?24
        )
        "#,
    )
    .bind(rec.id.to_string())
    .bind(&job_id_str)
    .bind(&rec.job_title)
    .bind(&rec.repo_path)
    .bind(rec.agent.as_str())
    .bind(rec.chain_seq)
    .bind(rec.event_seq)
    .bind(rec.turn.map(|t| t as i64))
    .bind(&rec.tool_call_id)
    .bind(&rec.tool_name)
    .bind(&rec.command)
    .bind(&rec.working_dir)
    .bind(rec.started_at.to_rfc3339())
    .bind(rec.finished_at.map(|t| t.to_rfc3339()))
    .bind(rec.duration_ms)
    .bind(rec.exit_code)
    .bind(&rec.output_excerpt)
    .bind(rec.approval_outcome.as_str())
    .bind(rec.policy_action.map(|a| a.as_str()))
    .bind(&rec.policy_rule)
    .bind(rec.actor_id.map(|u| u.to_string()))
    .bind(&rec.actor_name)
    .bind(&rec.prev_hash)
    .bind(&rec.entry_hash)
    .execute(&mut *tx)
    .await
    .map_err(|e| BurlError::Store(format!("sqlite insert job_command_runs failed: {e}")))?;

    tx.commit()
        .await
        .map_err(|e| BurlError::Store(format!("commit sqlite audit cmd failed: {e}")))?;
    Ok(rec)
}

pub async fn sqlite_append_file_change(
    pool: &SqlitePool,
    entry: NewFileChange,
) -> Result<JobFileChange> {
    let mut tx: Transaction<'_, Sqlite> = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|e| BurlError::Store(format!("begin immediate sqlite audit file failed: {e}")))?;

    let job_id_str = entry.job_id.to_string();
    let (prev_seq, prev_hash) = sqlite_chain_head(&mut tx, &job_id_str).await?;

    let mut rec = JobFileChange {
        id: Uuid::new_v4(),
        job_id: entry.job_id,
        job_title: entry.job_title,
        repo_path: entry.repo_path,
        agent: entry.agent,
        chain_seq: prev_seq + 1,
        event_seq: entry.event_seq,
        turn: entry.turn,
        tool_call_id: entry.tool_call_id,
        source: entry.source,
        change_kind: entry.change_kind,
        path: entry.path,
        old_path: entry.old_path,
        before_sha256: entry.before_sha256,
        after_sha256: entry.after_sha256,
        added_lines: entry.added_lines,
        removed_lines: entry.removed_lines,
        diff_patch: entry.diff_patch,
        approval_outcome: entry.approval_outcome,
        policy_action: entry.policy_action,
        policy_rule: entry.policy_rule,
        actor_id: entry.actor_id,
        actor_name: entry.actor_name,
        created_at: entry.created_at,
        prev_hash,
        entry_hash: String::new(),
    };
    rec.entry_hash = compute_file_change_entry_hash(&rec);

    sqlx::query(
        r#"
        INSERT INTO job_file_changes (
            id, job_id, job_title, repo_path, agent, chain_seq, event_seq, turn,
            tool_call_id, source, change_kind, path, old_path,
            before_sha256, after_sha256, added_lines, removed_lines, diff_patch,
            approval_outcome, policy_action, policy_rule, actor_id, actor_name,
            created_at, prev_hash, entry_hash
        ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8,
            ?9, ?10, ?11, ?12, ?13,
            ?14, ?15, ?16, ?17, ?18,
            ?19, ?20, ?21, ?22, ?23,
            ?24, ?25, ?26
        )
        "#,
    )
    .bind(rec.id.to_string())
    .bind(&job_id_str)
    .bind(&rec.job_title)
    .bind(&rec.repo_path)
    .bind(rec.agent.as_str())
    .bind(rec.chain_seq)
    .bind(rec.event_seq)
    .bind(rec.turn.map(|t| t as i64))
    .bind(&rec.tool_call_id)
    .bind(&rec.source)
    .bind(rec.change_kind.as_str())
    .bind(&rec.path)
    .bind(&rec.old_path)
    .bind(&rec.before_sha256)
    .bind(&rec.after_sha256)
    .bind(rec.added_lines)
    .bind(rec.removed_lines)
    .bind(&rec.diff_patch)
    .bind(rec.approval_outcome.as_str())
    .bind(rec.policy_action.map(|a| a.as_str()))
    .bind(&rec.policy_rule)
    .bind(rec.actor_id.map(|u| u.to_string()))
    .bind(&rec.actor_name)
    .bind(rec.created_at.to_rfc3339())
    .bind(&rec.prev_hash)
    .bind(&rec.entry_hash)
    .execute(&mut *tx)
    .await
    .map_err(|e| BurlError::Store(format!("sqlite insert job_file_changes failed: {e}")))?;

    tx.commit()
        .await
        .map_err(|e| BurlError::Store(format!("commit sqlite audit file failed: {e}")))?;
    Ok(rec)
}

pub async fn pg_append_command_run(pool: &PgPool, entry: NewCommandRun) -> Result<JobCommandRun> {
    let mut tx = pool
        .begin()
        .await
        .map_err(|e| BurlError::Store(format!("begin pg audit cmd failed: {e}")))?;

    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(pg_job_audit_lock_key(entry.job_id))
        .execute(&mut *tx)
        .await
        .map_err(|e| BurlError::Store(format!("pg audit advisory lock failed: {e}")))?;

    let job_id_str = entry.job_id.to_string();
    let (prev_seq, prev_hash) = pg_chain_head(&mut tx, &job_id_str).await?;

    let mut rec = JobCommandRun {
        id: Uuid::new_v4(),
        job_id: entry.job_id,
        job_title: entry.job_title,
        repo_path: entry.repo_path,
        agent: entry.agent,
        chain_seq: prev_seq + 1,
        event_seq: entry.event_seq,
        turn: entry.turn,
        tool_call_id: entry.tool_call_id,
        tool_name: entry.tool_name,
        command: entry.command,
        working_dir: entry.working_dir,
        started_at: entry.started_at,
        finished_at: entry.finished_at,
        duration_ms: entry.duration_ms,
        exit_code: entry.exit_code,
        output_excerpt: entry.output_excerpt,
        approval_outcome: entry.approval_outcome,
        policy_action: entry.policy_action,
        policy_rule: entry.policy_rule,
        actor_id: entry.actor_id,
        actor_name: entry.actor_name,
        prev_hash,
        entry_hash: String::new(),
    };
    rec.entry_hash = compute_command_entry_hash(&rec);

    sqlx::query(
        r#"
        INSERT INTO job_command_runs (
            id, job_id, job_title, repo_path, agent, chain_seq, event_seq, turn,
            tool_call_id, tool_name, command, working_dir, started_at, finished_at,
            duration_ms, exit_code, output_excerpt, approval_outcome,
            policy_action, policy_rule, actor_id, actor_name, prev_hash, entry_hash
        ) VALUES (
            $1, $2, $3, $4, $5, $6, $7, $8,
            $9, $10, $11, $12, $13, $14,
            $15, $16, $17, $18,
            $19, $20, $21, $22, $23, $24
        )
        "#,
    )
    .bind(rec.id.to_string())
    .bind(&job_id_str)
    .bind(&rec.job_title)
    .bind(&rec.repo_path)
    .bind(rec.agent.as_str())
    .bind(rec.chain_seq)
    .bind(rec.event_seq)
    .bind(rec.turn.map(|t| t as i32))
    .bind(&rec.tool_call_id)
    .bind(&rec.tool_name)
    .bind(&rec.command)
    .bind(&rec.working_dir)
    .bind(rec.started_at.to_rfc3339())
    .bind(rec.finished_at.map(|t| t.to_rfc3339()))
    .bind(rec.duration_ms)
    .bind(rec.exit_code)
    .bind(&rec.output_excerpt)
    .bind(rec.approval_outcome.as_str())
    .bind(rec.policy_action.map(|a| a.as_str()))
    .bind(&rec.policy_rule)
    .bind(rec.actor_id.map(|u| u.to_string()))
    .bind(&rec.actor_name)
    .bind(&rec.prev_hash)
    .bind(&rec.entry_hash)
    .execute(&mut *tx)
    .await
    .map_err(|e| BurlError::Store(format!("pg insert job_command_runs failed: {e}")))?;

    tx.commit()
        .await
        .map_err(|e| BurlError::Store(format!("commit pg audit cmd failed: {e}")))?;
    Ok(rec)
}

pub async fn pg_append_file_change(pool: &PgPool, entry: NewFileChange) -> Result<JobFileChange> {
    let mut tx = pool
        .begin()
        .await
        .map_err(|e| BurlError::Store(format!("begin pg audit file failed: {e}")))?;

    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(pg_job_audit_lock_key(entry.job_id))
        .execute(&mut *tx)
        .await
        .map_err(|e| BurlError::Store(format!("pg audit advisory lock failed: {e}")))?;

    let job_id_str = entry.job_id.to_string();
    let (prev_seq, prev_hash) = pg_chain_head(&mut tx, &job_id_str).await?;

    let mut rec = JobFileChange {
        id: Uuid::new_v4(),
        job_id: entry.job_id,
        job_title: entry.job_title,
        repo_path: entry.repo_path,
        agent: entry.agent,
        chain_seq: prev_seq + 1,
        event_seq: entry.event_seq,
        turn: entry.turn,
        tool_call_id: entry.tool_call_id,
        source: entry.source,
        change_kind: entry.change_kind,
        path: entry.path,
        old_path: entry.old_path,
        before_sha256: entry.before_sha256,
        after_sha256: entry.after_sha256,
        added_lines: entry.added_lines,
        removed_lines: entry.removed_lines,
        diff_patch: entry.diff_patch,
        approval_outcome: entry.approval_outcome,
        policy_action: entry.policy_action,
        policy_rule: entry.policy_rule,
        actor_id: entry.actor_id,
        actor_name: entry.actor_name,
        created_at: entry.created_at,
        prev_hash,
        entry_hash: String::new(),
    };
    rec.entry_hash = compute_file_change_entry_hash(&rec);

    sqlx::query(
        r#"
        INSERT INTO job_file_changes (
            id, job_id, job_title, repo_path, agent, chain_seq, event_seq, turn,
            tool_call_id, source, change_kind, path, old_path,
            before_sha256, after_sha256, added_lines, removed_lines, diff_patch,
            approval_outcome, policy_action, policy_rule, actor_id, actor_name,
            created_at, prev_hash, entry_hash
        ) VALUES (
            $1, $2, $3, $4, $5, $6, $7, $8,
            $9, $10, $11, $12, $13,
            $14, $15, $16, $17, $18,
            $19, $20, $21, $22, $23,
            $24, $25, $26
        )
        "#,
    )
    .bind(rec.id.to_string())
    .bind(&job_id_str)
    .bind(&rec.job_title)
    .bind(&rec.repo_path)
    .bind(rec.agent.as_str())
    .bind(rec.chain_seq)
    .bind(rec.event_seq)
    .bind(rec.turn.map(|t| t as i32))
    .bind(&rec.tool_call_id)
    .bind(&rec.source)
    .bind(rec.change_kind.as_str())
    .bind(&rec.path)
    .bind(&rec.old_path)
    .bind(&rec.before_sha256)
    .bind(&rec.after_sha256)
    .bind(rec.added_lines)
    .bind(rec.removed_lines)
    .bind(&rec.diff_patch)
    .bind(rec.approval_outcome.as_str())
    .bind(rec.policy_action.map(|a| a.as_str()))
    .bind(&rec.policy_rule)
    .bind(rec.actor_id.map(|u| u.to_string()))
    .bind(&rec.actor_name)
    .bind(rec.created_at.to_rfc3339())
    .bind(&rec.prev_hash)
    .bind(&rec.entry_hash)
    .execute(&mut *tx)
    .await
    .map_err(|e| BurlError::Store(format!("pg insert job_file_changes failed: {e}")))?;

    tx.commit()
        .await
        .map_err(|e| BurlError::Store(format!("commit pg audit file failed: {e}")))?;
    Ok(rec)
}

fn filter_command_runs(mut rows: Vec<JobCommandRun>, f: &AuditQueryFilter) -> Vec<JobCommandRun> {
    rows.retain(|r| {
        if let Some(jid) = f.job_id {
            if r.job_id != jid {
                return false;
            }
        }
        if let Some(repo) = f.repo.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            if !r
                .repo_path
                .to_ascii_lowercase()
                .contains(&repo.to_ascii_lowercase())
            {
                return false;
            }
        }
        if let Some(agent) = f.agent {
            if r.agent != agent {
                return false;
            }
        }
        if let Some(cmd_q) = f
            .command
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let needle = cmd_q.to_ascii_lowercase();
            if !r.command.to_ascii_lowercase().contains(&needle)
                && !r.tool_name.to_ascii_lowercase().contains(&needle)
            {
                return false;
            }
        }
        if let Some(status) = f
            .exit_status
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            match status.to_ascii_lowercase().as_str() {
                "ok" | "success" => {
                    if r.exit_code != Some(0) {
                        return false;
                    }
                }
                "error" | "failed" => {
                    if r.exit_code.is_none_or(|c| c == 0) {
                        return false;
                    }
                }
                "denied" => {
                    if !matches!(
                        r.approval_outcome,
                        ApprovalOutcome::Denied | ApprovalOutcome::PolicyDenied
                    ) {
                        return false;
                    }
                }
                other => {
                    if let Ok(code) = other.parse::<i32>() {
                        if r.exit_code != Some(code) {
                            return false;
                        }
                    }
                }
            }
        }
        if let Some(since) = f.since {
            if r.started_at < since {
                return false;
            }
        }
        if let Some(until) = f.until {
            if r.started_at > until {
                return false;
            }
        }
        true
    });
    let limit = f.limit.unwrap_or(500).clamp(1, 5000) as usize;
    rows.truncate(limit);
    rows
}

fn filter_file_changes(mut rows: Vec<JobFileChange>, f: &AuditQueryFilter) -> Vec<JobFileChange> {
    rows.retain(|r| {
        if let Some(jid) = f.job_id {
            if r.job_id != jid {
                return false;
            }
        }
        if let Some(repo) = f.repo.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            if !r
                .repo_path
                .to_ascii_lowercase()
                .contains(&repo.to_ascii_lowercase())
            {
                return false;
            }
        }
        if let Some(agent) = f.agent {
            if r.agent != agent {
                return false;
            }
        }
        if let Some(glob) = f
            .path_glob
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let matched = if glob.contains('*') || glob.contains('?') {
                path_glob_match(glob, &r.path)
            } else {
                r.path
                    .to_ascii_lowercase()
                    .contains(&glob.to_ascii_lowercase())
            };
            if !matched {
                return false;
            }
        }
        if let Some(since) = f.since {
            if r.created_at < since {
                return false;
            }
        }
        if let Some(until) = f.until {
            if r.created_at > until {
                return false;
            }
        }
        true
    });
    let limit = f.limit.unwrap_or(500).clamp(1, 5000) as usize;
    rows.truncate(limit);
    rows
}

pub async fn sqlite_list_all_job_command_runs(
    pool: &SqlitePool,
    job_id: Uuid,
) -> Result<Vec<JobCommandRun>> {
    let rows = sqlx::query("SELECT * FROM job_command_runs WHERE job_id = ?1 ORDER BY chain_seq ASC")
        .bind(job_id.to_string())
        .fetch_all(pool)
        .await
        .map_err(|e| BurlError::Store(format!("sqlite list_all_job_command_runs failed: {e}")))?;
    rows.into_iter().map(sqlite_row_to_cmd).collect()
}

pub async fn sqlite_list_all_job_file_changes(
    pool: &SqlitePool,
    job_id: Uuid,
) -> Result<Vec<JobFileChange>> {
    let rows = sqlx::query("SELECT * FROM job_file_changes WHERE job_id = ?1 ORDER BY chain_seq ASC")
        .bind(job_id.to_string())
        .fetch_all(pool)
        .await
        .map_err(|e| BurlError::Store(format!("sqlite list_all_job_file_changes failed: {e}")))?;
    rows.into_iter().map(sqlite_row_to_fc).collect()
}

pub async fn sqlite_list_command_runs(
    pool: &SqlitePool,
    filter: &AuditQueryFilter,
) -> Result<Vec<JobCommandRun>> {
    let mut qb: sqlx::QueryBuilder<Sqlite> =
        sqlx::QueryBuilder::new("SELECT * FROM job_command_runs WHERE 1=1");
    if let Some(jid) = filter.job_id {
        qb.push(" AND job_id = ").push_bind(jid.to_string());
    }
    if let Some(agent) = filter.agent {
        qb.push(" AND agent = ").push_bind(agent.as_str().to_string());
    }
    if let Some(repo) = filter.repo.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        qb.push(" AND lower(repo_path) LIKE ")
            .push_bind(format!("%{}%", repo.to_ascii_lowercase()));
    }
    if let Some(since) = filter.since {
        qb.push(" AND started_at >= ").push_bind(since.to_rfc3339());
    }
    if let Some(until) = filter.until {
        qb.push(" AND started_at <= ").push_bind(until.to_rfc3339());
    }
    if filter.job_id.is_some() {
        qb.push(" ORDER BY chain_seq ASC");
    } else {
        qb.push(" ORDER BY started_at DESC LIMIT 5000");
    }
    let rows = qb
        .build()
        .fetch_all(pool)
        .await
        .map_err(|e| BurlError::Store(format!("sqlite list_command_runs failed: {e}")))?;

    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        out.push(sqlite_row_to_cmd(row)?);
    }
    Ok(filter_command_runs(out, filter))
}

pub async fn sqlite_list_file_changes(
    pool: &SqlitePool,
    filter: &AuditQueryFilter,
) -> Result<Vec<JobFileChange>> {
    let mut qb: sqlx::QueryBuilder<Sqlite> =
        sqlx::QueryBuilder::new("SELECT * FROM job_file_changes WHERE 1=1");
    if let Some(jid) = filter.job_id {
        qb.push(" AND job_id = ").push_bind(jid.to_string());
    }
    if let Some(agent) = filter.agent {
        qb.push(" AND agent = ").push_bind(agent.as_str().to_string());
    }
    if let Some(repo) = filter.repo.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        qb.push(" AND lower(repo_path) LIKE ")
            .push_bind(format!("%{}%", repo.to_ascii_lowercase()));
    }
    if let Some(since) = filter.since {
        qb.push(" AND created_at >= ").push_bind(since.to_rfc3339());
    }
    if let Some(until) = filter.until {
        qb.push(" AND created_at <= ").push_bind(until.to_rfc3339());
    }
    if filter.job_id.is_some() {
        qb.push(" ORDER BY chain_seq ASC");
    } else {
        qb.push(" ORDER BY created_at DESC LIMIT 5000");
    }
    let rows = qb
        .build()
        .fetch_all(pool)
        .await
        .map_err(|e| BurlError::Store(format!("sqlite list_file_changes failed: {e}")))?;

    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        out.push(sqlite_row_to_fc(row)?);
    }
    Ok(filter_file_changes(out, filter))
}

/// Prunes audit records on whole-job boundaries inside a transaction so no active or
/// partially-expired job ever has its SHA-256 hash chain broken mid-sequence.
pub async fn sqlite_prune_audit_records_before(
    pool: &SqlitePool,
    cutoff: DateTime<Utc>,
) -> Result<u64> {
    let cutoff_str = cutoff.to_rfc3339();
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|e| BurlError::Store(format!("begin sqlite audit prune failed: {e}")))?;

    let job_rows = sqlx::query(
        r#"
        SELECT job_id FROM (
            SELECT job_id, started_at AS ts FROM job_command_runs
            UNION ALL
            SELECT job_id, created_at AS ts FROM job_file_changes
        )
        GROUP BY job_id
        HAVING MAX(ts) < ?1
        "#,
    )
    .bind(&cutoff_str)
    .fetch_all(&mut *tx)
    .await
    .map_err(|e| BurlError::Store(format!("sqlite find expired audit jobs failed: {e}")))?;

    let mut deleted = 0u64;
    for row in job_rows {
        let jid: String = row.get("job_id");
        let r1 = sqlx::query("DELETE FROM job_command_runs WHERE job_id = ?1")
            .bind(&jid)
            .execute(&mut *tx)
            .await
            .map_err(|e| BurlError::Store(format!("sqlite prune job_command_runs failed: {e}")))?;
        let r2 = sqlx::query("DELETE FROM job_file_changes WHERE job_id = ?1")
            .bind(&jid)
            .execute(&mut *tx)
            .await
            .map_err(|e| BurlError::Store(format!("sqlite prune job_file_changes failed: {e}")))?;
        deleted += r1.rows_affected() + r2.rows_affected();
    }

    tx.commit()
        .await
        .map_err(|e| BurlError::Store(format!("commit sqlite audit prune failed: {e}")))?;
    Ok(deleted)
}

pub async fn pg_list_all_job_command_runs(
    pool: &PgPool,
    job_id: Uuid,
) -> Result<Vec<JobCommandRun>> {
    let rows = sqlx::query("SELECT * FROM job_command_runs WHERE job_id = $1 ORDER BY chain_seq ASC")
        .bind(job_id.to_string())
        .fetch_all(pool)
        .await
        .map_err(|e| BurlError::Store(format!("pg list_all_job_command_runs failed: {e}")))?;
    rows.into_iter().map(pg_row_to_cmd).collect()
}

pub async fn pg_list_all_job_file_changes(
    pool: &PgPool,
    job_id: Uuid,
) -> Result<Vec<JobFileChange>> {
    let rows = sqlx::query("SELECT * FROM job_file_changes WHERE job_id = $1 ORDER BY chain_seq ASC")
        .bind(job_id.to_string())
        .fetch_all(pool)
        .await
        .map_err(|e| BurlError::Store(format!("pg list_all_job_file_changes failed: {e}")))?;
    rows.into_iter().map(pg_row_to_fc).collect()
}

pub async fn pg_list_command_runs(
    pool: &PgPool,
    filter: &AuditQueryFilter,
) -> Result<Vec<JobCommandRun>> {
    let mut qb: sqlx::QueryBuilder<Postgres> =
        sqlx::QueryBuilder::new("SELECT * FROM job_command_runs WHERE 1=1");
    if let Some(jid) = filter.job_id {
        qb.push(" AND job_id = ").push_bind(jid.to_string());
    }
    if let Some(agent) = filter.agent {
        qb.push(" AND agent = ").push_bind(agent.as_str().to_string());
    }
    if let Some(repo) = filter.repo.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        qb.push(" AND lower(repo_path) LIKE ")
            .push_bind(format!("%{}%", repo.to_ascii_lowercase()));
    }
    if let Some(since) = filter.since {
        qb.push(" AND started_at >= ").push_bind(since.to_rfc3339());
    }
    if let Some(until) = filter.until {
        qb.push(" AND started_at <= ").push_bind(until.to_rfc3339());
    }
    if filter.job_id.is_some() {
        qb.push(" ORDER BY chain_seq ASC");
    } else {
        qb.push(" ORDER BY started_at DESC LIMIT 5000");
    }
    let rows = qb
        .build()
        .fetch_all(pool)
        .await
        .map_err(|e| BurlError::Store(format!("pg list_command_runs failed: {e}")))?;

    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        out.push(pg_row_to_cmd(row)?);
    }
    Ok(filter_command_runs(out, filter))
}

pub async fn pg_list_file_changes(
    pool: &PgPool,
    filter: &AuditQueryFilter,
) -> Result<Vec<JobFileChange>> {
    let mut qb: sqlx::QueryBuilder<Postgres> =
        sqlx::QueryBuilder::new("SELECT * FROM job_file_changes WHERE 1=1");
    if let Some(jid) = filter.job_id {
        qb.push(" AND job_id = ").push_bind(jid.to_string());
    }
    if let Some(agent) = filter.agent {
        qb.push(" AND agent = ").push_bind(agent.as_str().to_string());
    }
    if let Some(repo) = filter.repo.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        qb.push(" AND lower(repo_path) LIKE ")
            .push_bind(format!("%{}%", repo.to_ascii_lowercase()));
    }
    if let Some(since) = filter.since {
        qb.push(" AND created_at >= ").push_bind(since.to_rfc3339());
    }
    if let Some(until) = filter.until {
        qb.push(" AND created_at <= ").push_bind(until.to_rfc3339());
    }
    if filter.job_id.is_some() {
        qb.push(" ORDER BY chain_seq ASC");
    } else {
        qb.push(" ORDER BY created_at DESC LIMIT 5000");
    }
    let rows = qb
        .build()
        .fetch_all(pool)
        .await
        .map_err(|e| BurlError::Store(format!("pg list_file_changes failed: {e}")))?;

    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        out.push(pg_row_to_fc(row)?);
    }
    Ok(filter_file_changes(out, filter))
}

pub async fn pg_prune_audit_records_before(pool: &PgPool, cutoff: DateTime<Utc>) -> Result<u64> {
    let cutoff_str = cutoff.to_rfc3339();
    let mut tx = pool
        .begin()
        .await
        .map_err(|e| BurlError::Store(format!("begin pg audit prune failed: {e}")))?;

    let job_rows = sqlx::query(
        r#"
        SELECT job_id FROM (
            SELECT job_id, started_at AS ts FROM job_command_runs
            UNION ALL
            SELECT job_id, created_at AS ts FROM job_file_changes
        ) AS combined
        GROUP BY job_id
        HAVING MAX(ts) < $1
        "#,
    )
    .bind(&cutoff_str)
    .fetch_all(&mut *tx)
    .await
    .map_err(|e| BurlError::Store(format!("pg find expired audit jobs failed: {e}")))?;

    let mut deleted = 0u64;
    for row in job_rows {
        let jid: String = row.get("job_id");
        let r1 = sqlx::query("DELETE FROM job_command_runs WHERE job_id = $1")
            .bind(&jid)
            .execute(&mut *tx)
            .await
            .map_err(|e| BurlError::Store(format!("pg prune job_command_runs failed: {e}")))?;
        let r2 = sqlx::query("DELETE FROM job_file_changes WHERE job_id = $1")
            .bind(&jid)
            .execute(&mut *tx)
            .await
            .map_err(|e| BurlError::Store(format!("pg prune job_file_changes failed: {e}")))?;
        deleted += r1.rows_affected() + r2.rows_affected();
    }

    tx.commit()
        .await
        .map_err(|e| BurlError::Store(format!("commit pg audit prune failed: {e}")))?;
    Ok(deleted)
}

fn sqlite_row_to_cmd(row: sqlx::sqlite::SqliteRow) -> Result<JobCommandRun> {
    let id_str: String = row.get("id");
    let job_id_str: String = row.get("job_id");
    let agent_str: String = row.get("agent");
    let started_str: String = row.get("started_at");
    let finished_str: Option<String> = row.get("finished_at");
    let turn: Option<i64> = row.get("turn");
    let approval_str: String = row.get("approval_outcome");
    let policy_action_str: Option<String> = row.get("policy_action");

    Ok(JobCommandRun {
        id: Uuid::parse_str(&id_str)
            .map_err(|e| BurlError::Store(format!("invalid audit cmd uuid: {e}")))?,
        job_id: Uuid::parse_str(&job_id_str)
            .map_err(|e| BurlError::Store(format!("invalid audit job uuid: {e}")))?,
        job_title: row.get("job_title"),
        repo_path: row.get("repo_path"),
        agent: AgentKind::from_str(&agent_str).map_err(BurlError::Store)?,
        chain_seq: row.get("chain_seq"),
        event_seq: row.get("event_seq"),
        turn: turn.and_then(|v| u32::try_from(v).ok()),
        tool_call_id: row.get("tool_call_id"),
        tool_name: row.get("tool_name"),
        command: row.get("command"),
        working_dir: row.get("working_dir"),
        started_at: parse_dt(&started_str)?,
        finished_at: finished_str.as_deref().map(parse_dt).transpose()?,
        duration_ms: row.get("duration_ms"),
        exit_code: row.get("exit_code"),
        output_excerpt: row.get("output_excerpt"),
        approval_outcome: ApprovalOutcome::parse(&approval_str),
        policy_action: policy_action_str.as_deref().and_then(PolicyAction::parse),
        policy_rule: row.get("policy_rule"),
        actor_id: row.try_get::<Option<String>, _>("actor_id").ok().flatten().and_then(|s| Uuid::parse_str(&s).ok()),
        actor_name: row.try_get::<Option<String>, _>("actor_name").ok().flatten(),
        prev_hash: row.get("prev_hash"),
        entry_hash: row.get("entry_hash"),
    })
}

fn sqlite_row_to_fc(row: sqlx::sqlite::SqliteRow) -> Result<JobFileChange> {
    let id_str: String = row.get("id");
    let job_id_str: String = row.get("job_id");
    let agent_str: String = row.get("agent");
    let kind_str: String = row.get("change_kind");
    let created_str: String = row.get("created_at");
    let turn: Option<i64> = row.get("turn");
    let approval_str: String = row.get("approval_outcome");
    let policy_action_str: Option<String> = row.get("policy_action");

    Ok(JobFileChange {
        id: Uuid::parse_str(&id_str)
            .map_err(|e| BurlError::Store(format!("invalid audit file uuid: {e}")))?,
        job_id: Uuid::parse_str(&job_id_str)
            .map_err(|e| BurlError::Store(format!("invalid audit job uuid: {e}")))?,
        job_title: row.get("job_title"),
        repo_path: row.get("repo_path"),
        agent: AgentKind::from_str(&agent_str).map_err(BurlError::Store)?,
        chain_seq: row.get("chain_seq"),
        event_seq: row.get("event_seq"),
        turn: turn.and_then(|v| u32::try_from(v).ok()),
        tool_call_id: row.get("tool_call_id"),
        source: row.get("source"),
        change_kind: FileChangeKind::parse(&kind_str),
        path: row.get("path"),
        old_path: row.get("old_path"),
        before_sha256: row.get("before_sha256"),
        after_sha256: row.get("after_sha256"),
        added_lines: row.get("added_lines"),
        removed_lines: row.get("removed_lines"),
        diff_patch: row.get("diff_patch"),
        approval_outcome: ApprovalOutcome::parse(&approval_str),
        policy_action: policy_action_str.as_deref().and_then(PolicyAction::parse),
        policy_rule: row.get("policy_rule"),
        actor_id: row.try_get::<Option<String>, _>("actor_id").ok().flatten().and_then(|s| Uuid::parse_str(&s).ok()),
        actor_name: row.try_get::<Option<String>, _>("actor_name").ok().flatten(),
        created_at: parse_dt(&created_str)?,
        prev_hash: row.get("prev_hash"),
        entry_hash: row.get("entry_hash"),
    })
}

fn pg_row_to_cmd(row: sqlx::postgres::PgRow) -> Result<JobCommandRun> {
    let id_str: String = row.get("id");
    let job_id_str: String = row.get("job_id");
    let agent_str: String = row.get("agent");
    let started_str: String = row.get("started_at");
    let finished_str: Option<String> = row.get("finished_at");
    let turn: Option<i32> = row.get("turn");
    let approval_str: String = row.get("approval_outcome");
    let policy_action_str: Option<String> = row.get("policy_action");

    Ok(JobCommandRun {
        id: Uuid::parse_str(&id_str)
            .map_err(|e| BurlError::Store(format!("invalid audit cmd uuid: {e}")))?,
        job_id: Uuid::parse_str(&job_id_str)
            .map_err(|e| BurlError::Store(format!("invalid audit job uuid: {e}")))?,
        job_title: row.get("job_title"),
        repo_path: row.get("repo_path"),
        agent: AgentKind::from_str(&agent_str).map_err(BurlError::Store)?,
        chain_seq: row.get("chain_seq"),
        event_seq: row.get("event_seq"),
        turn: turn.and_then(|v| u32::try_from(v).ok()),
        tool_call_id: row.get("tool_call_id"),
        tool_name: row.get("tool_name"),
        command: row.get("command"),
        working_dir: row.get("working_dir"),
        started_at: parse_dt(&started_str)?,
        finished_at: finished_str.as_deref().map(parse_dt).transpose()?,
        duration_ms: row.get("duration_ms"),
        exit_code: row.get("exit_code"),
        output_excerpt: row.get("output_excerpt"),
        approval_outcome: ApprovalOutcome::parse(&approval_str),
        policy_action: policy_action_str.as_deref().and_then(PolicyAction::parse),
        policy_rule: row.get("policy_rule"),
        actor_id: row.try_get::<Option<String>, _>("actor_id").ok().flatten().and_then(|s| Uuid::parse_str(&s).ok()),
        actor_name: row.try_get::<Option<String>, _>("actor_name").ok().flatten(),
        prev_hash: row.get("prev_hash"),
        entry_hash: row.get("entry_hash"),
    })
}

fn pg_row_to_fc(row: sqlx::postgres::PgRow) -> Result<JobFileChange> {
    let id_str: String = row.get("id");
    let job_id_str: String = row.get("job_id");
    let agent_str: String = row.get("agent");
    let kind_str: String = row.get("change_kind");
    let created_str: String = row.get("created_at");
    let turn: Option<i32> = row.get("turn");
    let approval_str: String = row.get("approval_outcome");
    let policy_action_str: Option<String> = row.get("policy_action");

    Ok(JobFileChange {
        id: Uuid::parse_str(&id_str)
            .map_err(|e| BurlError::Store(format!("invalid audit file uuid: {e}")))?,
        job_id: Uuid::parse_str(&job_id_str)
            .map_err(|e| BurlError::Store(format!("invalid audit job uuid: {e}")))?,
        job_title: row.get("job_title"),
        repo_path: row.get("repo_path"),
        agent: AgentKind::from_str(&agent_str).map_err(BurlError::Store)?,
        chain_seq: row.get("chain_seq"),
        event_seq: row.get("event_seq"),
        turn: turn.and_then(|v| u32::try_from(v).ok()),
        tool_call_id: row.get("tool_call_id"),
        source: row.get("source"),
        change_kind: FileChangeKind::parse(&kind_str),
        path: row.get("path"),
        old_path: row.get("old_path"),
        before_sha256: row.get("before_sha256"),
        after_sha256: row.get("after_sha256"),
        added_lines: row.get("added_lines"),
        removed_lines: row.get("removed_lines"),
        diff_patch: row.get("diff_patch"),
        approval_outcome: ApprovalOutcome::parse(&approval_str),
        policy_action: policy_action_str.as_deref().and_then(PolicyAction::parse),
        policy_rule: row.get("policy_rule"),
        actor_id: row.try_get::<Option<String>, _>("actor_id").ok().flatten().and_then(|s| Uuid::parse_str(&s).ok()),
        actor_name: row.try_get::<Option<String>, _>("actor_name").ok().flatten(),
        created_at: parse_dt(&created_str)?,
        prev_hash: row.get("prev_hash"),
        entry_hash: row.get("entry_hash"),
    })
}
