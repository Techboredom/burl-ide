use crate::{parse_dt, parse_uuid};
use burl_core::{
    ArtifactStorageKind, BurlError, CronSchedule, JobVisibility, Pipeline, PipelineArtifact, PipelineDefinition,
    PipelineRun, PipelineRunStatus, PipelineStepKind, PipelineStepRun, PipelineStepStatus,
    PipelineTriggerKind, Result,
};
use chrono::{DateTime, Utc};
use sqlx::{PgPool, Row, SqlitePool};
use std::collections::HashMap;
use uuid::Uuid;

fn parse_opt_dt(raw: Option<String>) -> Result<Option<DateTime<Utc>>> {
    raw.map(|s| parse_dt(&s)).transpose()
}

fn parse_opt_uuid(raw: Option<String>, label: &str) -> Result<Option<Uuid>> {
    raw.map(|s| parse_uuid(&s, label)).transpose()
}

fn sqlite_row_to_pipeline(row: &sqlx::sqlite::SqliteRow) -> Result<(Pipeline, Option<String>)> {
    let def_raw: String = row.get("definition_json");
    let definition: PipelineDefinition = serde_json::from_str(&def_raw)
        .map_err(|e| BurlError::Store(format!("corrupt pipeline definition_json: {e}")))?;
    let webhook_secret_enc: Option<String> = row.get("webhook_secret_enc");
    let schedule_enabled: i64 = row.get("schedule_enabled");
    let webhook_enabled: i64 = row.get("webhook_enabled");
    let vis_raw: String = row.get("visibility");
    let pipeline = Pipeline {
        id: parse_uuid(&row.get::<String, _>("id"), "pipeline")?,
        name: row.get("name"),
        description: row.get("description"),
        repo_path: row.get("repo_path"),
        base_branch: row.get("base_branch"),
        source_path: row.get("source_path"),
        definition,
        yaml_source: row.get("yaml_source"),
        schedule_cron: row.get("schedule_cron"),
        schedule_enabled: schedule_enabled != 0,
        next_run_at: parse_opt_dt(row.get("next_run_at"))?,
        webhook_enabled: webhook_enabled != 0,
        webhook_secret_configured: webhook_secret_enc.as_deref().is_some_and(|s| !s.is_empty()),
        visibility: vis_raw.parse::<JobVisibility>().unwrap_or_default(),
        created_by: parse_opt_uuid(row.get("created_by"), "pipeline.created_by")?,
        created_by_name: row.get("created_by_name"),
        created_at: parse_dt(&row.get::<String, _>("created_at"))?,
        updated_at: parse_dt(&row.get::<String, _>("updated_at"))?,
        last_run_at: parse_opt_dt(row.get("last_run_at"))?,
        project_id: parse_opt_uuid(
            row.try_get::<Option<String>, _>("project_id").ok().flatten(),
            "pipeline.project_id",
        )?,
    };
    Ok((pipeline, webhook_secret_enc))
}

fn pg_row_to_pipeline(row: &sqlx::postgres::PgRow) -> Result<(Pipeline, Option<String>)> {
    let def_raw: String = row.get("definition_json");
    let definition: PipelineDefinition = serde_json::from_str(&def_raw)
        .map_err(|e| BurlError::Store(format!("corrupt pipeline definition_json: {e}")))?;
    let webhook_secret_enc: Option<String> = row.get("webhook_secret_enc");
    let schedule_enabled: bool = row.get("schedule_enabled");
    let webhook_enabled: bool = row.get("webhook_enabled");
    let vis_raw: String = row.get("visibility");
    let pipeline = Pipeline {
        id: parse_uuid(&row.get::<String, _>("id"), "pipeline")?,
        name: row.get("name"),
        description: row.get("description"),
        repo_path: row.get("repo_path"),
        base_branch: row.get("base_branch"),
        source_path: row.get("source_path"),
        definition,
        yaml_source: row.get("yaml_source"),
        schedule_cron: row.get("schedule_cron"),
        schedule_enabled,
        next_run_at: parse_opt_dt(row.get("next_run_at"))?,
        webhook_enabled,
        webhook_secret_configured: webhook_secret_enc.as_deref().is_some_and(|s| !s.is_empty()),
        visibility: vis_raw.parse::<JobVisibility>().unwrap_or_default(),
        created_by: parse_opt_uuid(row.get("created_by"), "pipeline.created_by")?,
        created_by_name: row.get("created_by_name"),
        created_at: parse_dt(&row.get::<String, _>("created_at"))?,
        updated_at: parse_dt(&row.get::<String, _>("updated_at"))?,
        last_run_at: parse_opt_dt(row.get("last_run_at"))?,
        project_id: parse_opt_uuid(
            row.try_get::<Option<String>, _>("project_id").ok().flatten(),
            "pipeline.project_id",
        )?,
    };
    Ok((pipeline, webhook_secret_enc))
}

#[allow(clippy::too_many_arguments)]
fn parse_run_fields(
    id: String,
    pipeline_id: String,
    pipeline_name: String,
    status: String,
    trigger_kind: String,
    trigger_actor: Option<String>,
    trigger_payload_json: Option<String>,
    inputs_json: String,
    visibility: String,
    created_by: Option<String>,
    created_by_name: Option<String>,
    created_at: String,
    started_at: Option<String>,
    finished_at: Option<String>,
    error_message: Option<String>,
) -> Result<PipelineRun> {
    let inputs: HashMap<String, String> = serde_json::from_str(&inputs_json).unwrap_or_default();
    let trigger_payload = trigger_payload_json
        .as_deref()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok());
    Ok(PipelineRun {
        id: parse_uuid(&id, "pipeline_run")?,
        pipeline_id: parse_uuid(&pipeline_id, "pipeline_run.pipeline_id")?,
        pipeline_name,
        status: PipelineRunStatus::from_db_str(&status),
        trigger_kind: PipelineTriggerKind::from_db_str(&trigger_kind),
        trigger_actor,
        trigger_payload,
        inputs,
        visibility: visibility.parse::<JobVisibility>().unwrap_or_default(),
        created_by: parse_opt_uuid(created_by, "pipeline_run.created_by")?,
        created_by_name,
        created_at: parse_dt(&created_at)?,
        started_at: parse_opt_dt(started_at)?,
        finished_at: parse_opt_dt(finished_at)?,
        error_message,
    })
}

fn sqlite_row_to_run(row: &sqlx::sqlite::SqliteRow) -> Result<PipelineRun> {
    parse_run_fields(
        row.get("id"),
        row.get("pipeline_id"),
        row.get("pipeline_name"),
        row.get("status"),
        row.get("trigger_kind"),
        row.get("trigger_actor"),
        row.get("trigger_payload_json"),
        row.get("inputs_json"),
        row.get("visibility"),
        row.get("created_by"),
        row.get("created_by_name"),
        row.get("created_at"),
        row.get("started_at"),
        row.get("finished_at"),
        row.get("error_message"),
    )
}

fn pg_row_to_run(row: &sqlx::postgres::PgRow) -> Result<PipelineRun> {
    parse_run_fields(
        row.get("id"),
        row.get("pipeline_id"),
        row.get("pipeline_name"),
        row.get("status"),
        row.get("trigger_kind"),
        row.get("trigger_actor"),
        row.get("trigger_payload_json"),
        row.get("inputs_json"),
        row.get("visibility"),
        row.get("created_by"),
        row.get("created_by_name"),
        row.get("created_at"),
        row.get("started_at"),
        row.get("finished_at"),
        row.get("error_message"),
    )
}

#[allow(clippy::too_many_arguments)]
fn parse_step_fields(
    id: String,
    run_id: String,
    step_key: String,
    step_name: String,
    kind: String,
    status: String,
    job_id: Option<String>,
    attempt: i64,
    max_retries: i64,
    outputs_json: String,
    approval_note: Option<String>,
    approved_by_id: Option<String>,
    approved_by_name: Option<String>,
    started_at: Option<String>,
    finished_at: Option<String>,
    error_message: Option<String>,
) -> Result<PipelineStepRun> {
    let outputs = serde_json::from_str(&outputs_json)
        .unwrap_or_else(|_| serde_json::Value::Object(Default::default()));
    Ok(PipelineStepRun {
        id: parse_uuid(&id, "pipeline_step")?,
        run_id: parse_uuid(&run_id, "pipeline_step.run_id")?,
        step_key,
        step_name,
        kind: PipelineStepKind::from_db_str(&kind),
        status: PipelineStepStatus::from_db_str(&status),
        job_id: parse_opt_uuid(job_id, "pipeline_step.job_id")?,
        attempt: attempt.max(0) as u32,
        max_retries: max_retries.max(0) as u32,
        outputs,
        approval_note,
        approved_by_id: parse_opt_uuid(approved_by_id, "pipeline_step.approved_by_id")?,
        approved_by_name,
        started_at: parse_opt_dt(started_at)?,
        finished_at: parse_opt_dt(finished_at)?,
        error_message,
    })
}

fn sqlite_row_to_step(row: &sqlx::sqlite::SqliteRow) -> Result<PipelineStepRun> {
    parse_step_fields(
        row.get("id"),
        row.get("run_id"),
        row.get("step_key"),
        row.get("step_name"),
        row.get("kind"),
        row.get("status"),
        row.get("job_id"),
        row.get("attempt"),
        row.get("max_retries"),
        row.get("outputs_json"),
        row.get("approval_note"),
        row.get("approved_by_id"),
        row.get("approved_by_name"),
        row.get("started_at"),
        row.get("finished_at"),
        row.get("error_message"),
    )
}

fn pg_row_to_step(row: &sqlx::postgres::PgRow) -> Result<PipelineStepRun> {
    parse_step_fields(
        row.get("id"),
        row.get("run_id"),
        row.get("step_key"),
        row.get("step_name"),
        row.get("kind"),
        row.get("status"),
        row.get("job_id"),
        row.get::<i32, _>("attempt") as i64,
        row.get::<i32, _>("max_retries") as i64,
        row.get("outputs_json"),
        row.get("approval_note"),
        row.get("approved_by_id"),
        row.get("approved_by_name"),
        row.get("started_at"),
        row.get("finished_at"),
        row.get("error_message"),
    )
}

#[allow(clippy::too_many_arguments)]
fn parse_artifact_fields(
    id: String,
    run_id: String,
    step_key: String,
    job_id: Option<String>,
    name: String,
    content_type: String,
    size_bytes: i64,
    sha256: String,
    storage_kind: String,
    storage_uri: String,
    metadata_json: String,
    created_at: String,
) -> Result<PipelineArtifact> {
    let metadata = serde_json::from_str(&metadata_json)
        .unwrap_or_else(|_| serde_json::Value::Object(Default::default()));
    Ok(PipelineArtifact {
        id: parse_uuid(&id, "pipeline_artifact")?,
        run_id: parse_uuid(&run_id, "pipeline_artifact.run_id")?,
        step_key,
        job_id: parse_opt_uuid(job_id, "pipeline_artifact.job_id")?,
        name,
        content_type,
        size_bytes: size_bytes.max(0) as u64,
        sha256,
        storage_kind: ArtifactStorageKind::from_db_str(&storage_kind),
        storage_uri,
        metadata,
        created_at: parse_dt(&created_at)?,
    })
}

fn sqlite_row_to_artifact(row: &sqlx::sqlite::SqliteRow) -> Result<PipelineArtifact> {
    parse_artifact_fields(
        row.get("id"),
        row.get("run_id"),
        row.get("step_key"),
        row.get("job_id"),
        row.get("name"),
        row.get("content_type"),
        row.get("size_bytes"),
        row.get("sha256"),
        row.get("storage_kind"),
        row.get("storage_uri"),
        row.get("metadata_json"),
        row.get("created_at"),
    )
}

fn pg_row_to_artifact(row: &sqlx::postgres::PgRow) -> Result<PipelineArtifact> {
    parse_artifact_fields(
        row.get("id"),
        row.get("run_id"),
        row.get("step_key"),
        row.get("job_id"),
        row.get("name"),
        row.get("content_type"),
        row.get("size_bytes"),
        row.get("sha256"),
        row.get("storage_kind"),
        row.get("storage_uri"),
        row.get("metadata_json"),
        row.get("created_at"),
    )
}

// ======================= SQLite Implementations =======================

pub async fn sqlite_upsert_pipeline(
    pool: &SqlitePool,
    pipeline: &Pipeline,
    webhook_secret_enc: Option<Option<&str>>,
) -> Result<()> {
    let def_json = serde_json::to_string(&pipeline.definition)
        .map_err(|e| BurlError::Store(format!("serialize pipeline definition failed: {e}")))?;

    let (update_secret_flag, secret_val): (i64, Option<String>) = match webhook_secret_enc {
        Some(explicit) => (1, explicit.map(ToString::to_string)),
        None => (0, None),
    };

    sqlx::query(
        r#"
        INSERT INTO pipelines (
            id, name, description, repo_path, base_branch, source_path,
            definition_json, yaml_source, schedule_cron, schedule_enabled, next_run_at,
            webhook_enabled, webhook_secret_enc, visibility,
            created_by, created_by_name, created_at, updated_at, last_run_at, project_id
        ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6,
            ?7, ?8, ?9, ?10, ?11,
            ?12, ?13, ?14,
            ?15, ?16, ?17, ?18, ?19, ?21
        )
        ON CONFLICT(id) DO UPDATE SET
            name = excluded.name,
            description = excluded.description,
            repo_path = excluded.repo_path,
            base_branch = excluded.base_branch,
            source_path = excluded.source_path,
            definition_json = excluded.definition_json,
            yaml_source = excluded.yaml_source,
            schedule_cron = excluded.schedule_cron,
            schedule_enabled = excluded.schedule_enabled,
            next_run_at = excluded.next_run_at,
            webhook_enabled = excluded.webhook_enabled,
            webhook_secret_enc = CASE WHEN ?20 = 1 THEN excluded.webhook_secret_enc ELSE pipelines.webhook_secret_enc END,
            visibility = excluded.visibility,
            updated_at = excluded.updated_at,
            last_run_at = COALESCE(excluded.last_run_at, pipelines.last_run_at),
            project_id = excluded.project_id
        "#,
    )
    .bind(pipeline.id.to_string())
    .bind(&pipeline.name)
    .bind(&pipeline.description)
    .bind(&pipeline.repo_path)
    .bind(&pipeline.base_branch)
    .bind(&pipeline.source_path)
    .bind(def_json)
    .bind(&pipeline.yaml_source)
    .bind(&pipeline.schedule_cron)
    .bind(if pipeline.schedule_enabled {
        1i64
    } else {
        0i64
    })
    .bind(pipeline.next_run_at.map(|d| d.to_rfc3339()))
    .bind(if pipeline.webhook_enabled { 1i64 } else { 0i64 })
    .bind(secret_val)
    .bind(pipeline.visibility.as_str())
    .bind(pipeline.created_by.map(|u| u.to_string()))
    .bind(&pipeline.created_by_name)
    .bind(pipeline.created_at.to_rfc3339())
    .bind(pipeline.updated_at.to_rfc3339())
    .bind(pipeline.last_run_at.map(|d| d.to_rfc3339()))
    .bind(update_secret_flag)
    .bind(pipeline.project_id.map(|u| u.to_string()))
    .execute(pool)
    .await
    .map_err(|e| BurlError::Store(format!("upsert pipeline failed: {e}")))?;

    Ok(())
}

pub async fn sqlite_get_pipeline(
    pool: &SqlitePool,
    id: Uuid,
) -> Result<Option<(Pipeline, Option<String>)>> {
    let row = sqlx::query("SELECT * FROM pipelines WHERE id = ?1")
        .bind(id.to_string())
        .fetch_optional(pool)
        .await
        .map_err(|e| BurlError::Store(format!("get pipeline failed: {e}")))?;
    row.as_ref().map(sqlite_row_to_pipeline).transpose()
}

pub async fn sqlite_find_pipeline_by_source(
    pool: &SqlitePool,
    repo_path: &str,
    source_path: &str,
) -> Result<Option<Pipeline>> {
    let row =
        sqlx::query("SELECT * FROM pipelines WHERE repo_path = ?1 AND source_path = ?2 LIMIT 1")
            .bind(repo_path)
            .bind(source_path)
            .fetch_optional(pool)
            .await
            .map_err(|e| BurlError::Store(format!("find pipeline by source failed: {e}")))?;
    Ok(row
        .as_ref()
        .map(sqlite_row_to_pipeline)
        .transpose()?
        .map(|(p, _)| p))
}

pub async fn sqlite_list_pipelines(pool: &SqlitePool) -> Result<Vec<Pipeline>> {
    let rows = sqlx::query("SELECT * FROM pipelines ORDER BY updated_at DESC")
        .fetch_all(pool)
        .await
        .map_err(|e| BurlError::Store(format!("list pipelines failed: {e}")))?;
    let mut out = Vec::with_capacity(rows.len());
    for r in &rows {
        out.push(sqlite_row_to_pipeline(r)?.0);
    }
    Ok(out)
}

pub async fn sqlite_list_due_scheduled_pipelines(
    pool: &SqlitePool,
    now: DateTime<Utc>,
) -> Result<Vec<Pipeline>> {
    let rows = sqlx::query(
        "SELECT * FROM pipelines WHERE schedule_enabled = 1 AND next_run_at IS NOT NULL AND next_run_at <= ?1 ORDER BY next_run_at ASC",
    )
    .bind(now.to_rfc3339())
    .fetch_all(pool)
    .await
    .map_err(|e| BurlError::Store(format!("list due pipelines failed: {e}")))?;
    let mut out = Vec::with_capacity(rows.len());
    for r in &rows {
        out.push(sqlite_row_to_pipeline(r)?.0);
    }
    Ok(out)
}

/// Atomically claims due scheduled pipelines in a single `BEGIN IMMEDIATE` transaction
/// and advances each pipeline's `next_run_at` before releasing the lock.
pub async fn sqlite_claim_due_scheduled_pipelines(
    pool: &SqlitePool,
    now: DateTime<Utc>,
) -> Result<Vec<Pipeline>> {
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|e| BurlError::Store(format!("begin claim due pipelines failed: {e}")))?;
    let now_str = now.to_rfc3339();
    let rows = sqlx::query(
        "SELECT * FROM pipelines WHERE schedule_enabled = 1 AND next_run_at IS NOT NULL AND next_run_at <= ?1 ORDER BY next_run_at ASC",
    )
    .bind(&now_str)
    .fetch_all(&mut *tx)
    .await
    .map_err(|e| BurlError::Store(format!("claim due pipelines select failed: {e}")))?;

    let mut out = Vec::with_capacity(rows.len());
    for r in &rows {
        let mut p = sqlite_row_to_pipeline(r)?.0;
        let next_run = p
            .schedule_cron
            .as_deref()
            .and_then(|expr| CronSchedule::parse(expr).ok())
            .and_then(|sched| sched.next_after(now));
        sqlx::query("UPDATE pipelines SET last_run_at = ?1, next_run_at = ?2 WHERE id = ?3")
            .bind(&now_str)
            .bind(next_run.map(|d| d.to_rfc3339()))
            .bind(p.id.to_string())
            .execute(&mut *tx)
            .await
            .map_err(|e| BurlError::Store(format!("claim due pipeline update failed: {e}")))?;
        p.last_run_at = Some(now);
        p.next_run_at = next_run;
        out.push(p);
    }

    tx.commit()
        .await
        .map_err(|e| BurlError::Store(format!("commit claim due pipelines failed: {e}")))?;
    Ok(out)
}

pub async fn sqlite_update_pipeline_schedule_run(
    pool: &SqlitePool,
    id: Uuid,
    last_run_at: DateTime<Utc>,
    next_run_at: Option<DateTime<Utc>>,
) -> Result<()> {
    sqlx::query("UPDATE pipelines SET last_run_at = ?1, next_run_at = ?2 WHERE id = ?3")
        .bind(last_run_at.to_rfc3339())
        .bind(next_run_at.map(|d| d.to_rfc3339()))
        .bind(id.to_string())
        .execute(pool)
        .await
        .map_err(|e| BurlError::Store(format!("update pipeline schedule failed: {e}")))?;
    Ok(())
}

pub async fn sqlite_delete_pipeline(pool: &SqlitePool, id: Uuid) -> Result<bool> {
    let res = sqlx::query("DELETE FROM pipelines WHERE id = ?1")
        .bind(id.to_string())
        .execute(pool)
        .await
        .map_err(|e| BurlError::Store(format!("delete pipeline failed: {e}")))?;
    Ok(res.rows_affected() > 0)
}

pub async fn sqlite_create_pipeline_run(
    pool: &SqlitePool,
    run: &PipelineRun,
    steps: &[PipelineStepRun],
) -> Result<()> {
    let mut tx = pool
        .begin()
        .await
        .map_err(|e| BurlError::Store(format!("begin create_pipeline_run failed: {e}")))?;

    let inputs_json = serde_json::to_string(&run.inputs).unwrap_or_else(|_| "{}".to_string());
    let payload_json = run
        .trigger_payload
        .as_ref()
        .and_then(|v| serde_json::to_string(v).ok());

    sqlx::query(
        r#"
        INSERT INTO pipeline_runs (
            id, pipeline_id, pipeline_name, status, trigger_kind, trigger_actor,
            trigger_payload_json, inputs_json, visibility, created_by, created_by_name,
            created_at, started_at, finished_at, error_message
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)
        "#,
    )
    .bind(run.id.to_string())
    .bind(run.pipeline_id.to_string())
    .bind(&run.pipeline_name)
    .bind(run.status.as_str())
    .bind(run.trigger_kind.as_str())
    .bind(&run.trigger_actor)
    .bind(payload_json)
    .bind(inputs_json)
    .bind(run.visibility.as_str())
    .bind(run.created_by.map(|u| u.to_string()))
    .bind(&run.created_by_name)
    .bind(run.created_at.to_rfc3339())
    .bind(run.started_at.map(|d| d.to_rfc3339()))
    .bind(run.finished_at.map(|d| d.to_rfc3339()))
    .bind(&run.error_message)
    .execute(&mut *tx)
    .await
    .map_err(|e| BurlError::Store(format!("insert pipeline_run failed: {e}")))?;

    for (step_order, step) in steps.iter().enumerate() {
        let outputs_json =
            serde_json::to_string(&step.outputs).unwrap_or_else(|_| "{}".to_string());
        sqlx::query(
            r#"
            INSERT INTO pipeline_steps (
                id, run_id, step_key, step_name, kind, status, job_id,
                attempt, max_retries, outputs_json, approval_note,
                approved_by_id, approved_by_name, started_at, finished_at, error_message, step_order
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)
            "#,
        )
        .bind(step.id.to_string())
        .bind(step.run_id.to_string())
        .bind(&step.step_key)
        .bind(&step.step_name)
        .bind(step.kind.as_str())
        .bind(step.status.as_str())
        .bind(step.job_id.map(|u| u.to_string()))
        .bind(step.attempt as i64)
        .bind(step.max_retries as i64)
        .bind(outputs_json)
        .bind(&step.approval_note)
        .bind(step.approved_by_id.map(|u| u.to_string()))
        .bind(&step.approved_by_name)
        .bind(step.started_at.map(|d| d.to_rfc3339()))
        .bind(step.finished_at.map(|d| d.to_rfc3339()))
        .bind(&step.error_message)
        .bind(step_order as i64)
        .execute(&mut *tx)
        .await
        .map_err(|e| BurlError::Store(format!("insert pipeline_step failed: {e}")))?;
    }

    sqlx::query("UPDATE pipelines SET last_run_at = ?1 WHERE id = ?2")
        .bind(run.created_at.to_rfc3339())
        .bind(run.pipeline_id.to_string())
        .execute(&mut *tx)
        .await
        .map_err(|e| BurlError::Store(format!("touch pipeline last_run_at failed: {e}")))?;

    tx.commit()
        .await
        .map_err(|e| BurlError::Store(format!("commit create_pipeline_run failed: {e}")))?;
    Ok(())
}

pub async fn sqlite_get_pipeline_run(
    pool: &SqlitePool,
    run_id: Uuid,
) -> Result<Option<PipelineRun>> {
    let row = sqlx::query("SELECT * FROM pipeline_runs WHERE id = ?1")
        .bind(run_id.to_string())
        .fetch_optional(pool)
        .await
        .map_err(|e| BurlError::Store(format!("get pipeline_run failed: {e}")))?;
    row.as_ref().map(sqlite_row_to_run).transpose()
}

pub async fn sqlite_list_pipeline_runs(
    pool: &SqlitePool,
    pipeline_id: Option<Uuid>,
    limit: usize,
) -> Result<Vec<PipelineRun>> {
    let limit_i64 = limit.clamp(1, 500) as i64;
    let rows = if let Some(pid) = pipeline_id {
        sqlx::query(
            "SELECT * FROM pipeline_runs WHERE pipeline_id = ?1 ORDER BY created_at DESC LIMIT ?2",
        )
        .bind(pid.to_string())
        .bind(limit_i64)
        .fetch_all(pool)
        .await
    } else {
        sqlx::query("SELECT * FROM pipeline_runs ORDER BY created_at DESC LIMIT ?1")
            .bind(limit_i64)
            .fetch_all(pool)
            .await
    }
    .map_err(|e| BurlError::Store(format!("list pipeline_runs failed: {e}")))?;

    rows.iter().map(sqlite_row_to_run).collect()
}

pub async fn sqlite_update_pipeline_run_status(
    pool: &SqlitePool,
    run_id: Uuid,
    status: PipelineRunStatus,
    started_at: Option<DateTime<Utc>>,
    finished_at: Option<DateTime<Utc>>,
    error_message: Option<&str>,
) -> Result<()> {
    sqlx::query(
        r#"
        UPDATE pipeline_runs
        SET status = ?1,
            started_at = COALESCE(?2, started_at),
            finished_at = COALESCE(?3, finished_at),
            error_message = COALESCE(?4, error_message)
        WHERE id = ?5
        "#,
    )
    .bind(status.as_str())
    .bind(started_at.map(|d| d.to_rfc3339()))
    .bind(finished_at.map(|d| d.to_rfc3339()))
    .bind(error_message)
    .bind(run_id.to_string())
    .execute(pool)
    .await
    .map_err(|e| BurlError::Store(format!("update pipeline_run status failed: {e}")))?;
    Ok(())
}

pub async fn sqlite_mark_interrupted_pipeline_runs(
    pool: &SqlitePool,
    message: &str,
) -> Result<u64> {
    let now = Utc::now().to_rfc3339();
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|e| BurlError::Store(format!("begin mark interrupted pipeline_runs failed: {e}")))?;
    let res = sqlx::query(
        r#"
        UPDATE pipeline_runs
        SET status = 'failed', finished_at = ?1, error_message = ?2
        WHERE status IN ('pending', 'running', 'waiting_for_approval')
        "#,
    )
    .bind(&now)
    .bind(message)
    .execute(&mut *tx)
    .await
    .map_err(|e| BurlError::Store(format!("mark interrupted pipeline_runs failed: {e}")))?;
    sqlx::query(
        r#"
        UPDATE pipeline_steps
        SET status = 'cancelled', finished_at = ?1, error_message = ?2
        WHERE status IN ('pending', 'running', 'waiting_for_approval')
        "#,
    )
    .bind(&now)
    .bind(message)
    .execute(&mut *tx)
    .await
    .map_err(|e| BurlError::Store(format!("mark interrupted pipeline_steps failed: {e}")))?;
    tx.commit()
        .await
        .map_err(|e| BurlError::Store(format!("commit mark interrupted pipeline_runs failed: {e}")))?;
    Ok(res.rows_affected())
}

pub async fn sqlite_list_pipeline_steps(
    pool: &SqlitePool,
    run_id: Uuid,
) -> Result<Vec<PipelineStepRun>> {
    let rows = sqlx::query("SELECT * FROM pipeline_steps WHERE run_id = ?1 ORDER BY step_order ASC, id ASC")
        .bind(run_id.to_string())
        .fetch_all(pool)
        .await
        .map_err(|e| BurlError::Store(format!("list pipeline_steps failed: {e}")))?;
    rows.iter().map(sqlite_row_to_step).collect()
}

pub async fn sqlite_update_pipeline_step(pool: &SqlitePool, step: &PipelineStepRun) -> Result<()> {
    let outputs_json = serde_json::to_string(&step.outputs).unwrap_or_else(|_| "{}".to_string());
    sqlx::query(
        r#"
        UPDATE pipeline_steps
        SET status = ?1,
            job_id = ?2,
            attempt = ?3,
            outputs_json = ?4,
            approval_note = ?5,
            approved_by_id = ?6,
            approved_by_name = ?7,
            started_at = ?8,
            finished_at = ?9,
            error_message = ?10
        WHERE run_id = ?11 AND step_key = ?12
        "#,
    )
    .bind(step.status.as_str())
    .bind(step.job_id.map(|u| u.to_string()))
    .bind(step.attempt as i64)
    .bind(outputs_json)
    .bind(&step.approval_note)
    .bind(step.approved_by_id.map(|u| u.to_string()))
    .bind(&step.approved_by_name)
    .bind(step.started_at.map(|d| d.to_rfc3339()))
    .bind(step.finished_at.map(|d| d.to_rfc3339()))
    .bind(&step.error_message)
    .bind(step.run_id.to_string())
    .bind(&step.step_key)
    .execute(pool)
    .await
    .map_err(|e| BurlError::Store(format!("update pipeline_step failed: {e}")))?;
    Ok(())
}

pub async fn sqlite_create_pipeline_artifact(
    pool: &SqlitePool,
    artifact: &PipelineArtifact,
) -> Result<()> {
    let meta_json = serde_json::to_string(&artifact.metadata).unwrap_or_else(|_| "{}".to_string());
    sqlx::query(
        r#"
        INSERT INTO pipeline_artifacts (
            id, run_id, step_key, job_id, name, content_type,
            size_bytes, sha256, storage_kind, storage_uri, metadata_json, created_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
        "#,
    )
    .bind(artifact.id.to_string())
    .bind(artifact.run_id.to_string())
    .bind(&artifact.step_key)
    .bind(artifact.job_id.map(|u| u.to_string()))
    .bind(&artifact.name)
    .bind(&artifact.content_type)
    .bind(artifact.size_bytes as i64)
    .bind(&artifact.sha256)
    .bind(artifact.storage_kind.as_str())
    .bind(&artifact.storage_uri)
    .bind(meta_json)
    .bind(artifact.created_at.to_rfc3339())
    .execute(pool)
    .await
    .map_err(|e| BurlError::Store(format!("insert pipeline_artifact failed: {e}")))?;
    Ok(())
}

pub async fn sqlite_list_pipeline_artifacts(
    pool: &SqlitePool,
    run_id: Uuid,
    step_key: Option<&str>,
) -> Result<Vec<PipelineArtifact>> {
    let rows = if let Some(sk) = step_key {
        sqlx::query(
            "SELECT * FROM pipeline_artifacts WHERE run_id = ?1 AND step_key = ?2 ORDER BY created_at ASC",
        )
        .bind(run_id.to_string())
        .bind(sk)
        .fetch_all(pool)
        .await
    } else {
        sqlx::query("SELECT * FROM pipeline_artifacts WHERE run_id = ?1 ORDER BY created_at ASC")
            .bind(run_id.to_string())
            .fetch_all(pool)
            .await
    }
    .map_err(|e| BurlError::Store(format!("list pipeline_artifacts failed: {e}")))?;

    rows.iter().map(sqlite_row_to_artifact).collect()
}

pub async fn sqlite_get_pipeline_artifact(
    pool: &SqlitePool,
    artifact_id: Uuid,
) -> Result<Option<PipelineArtifact>> {
    let row = sqlx::query("SELECT * FROM pipeline_artifacts WHERE id = ?1")
        .bind(artifact_id.to_string())
        .fetch_optional(pool)
        .await
        .map_err(|e| BurlError::Store(format!("get pipeline_artifact failed: {e}")))?;
    row.as_ref().map(sqlite_row_to_artifact).transpose()
}

// ======================= PostgreSQL Implementations =======================

pub async fn pg_upsert_pipeline(
    pool: &PgPool,
    pipeline: &Pipeline,
    webhook_secret_enc: Option<Option<&str>>,
) -> Result<()> {
    let def_json = serde_json::to_string(&pipeline.definition)
        .map_err(|e| BurlError::Store(format!("serialize pipeline definition failed: {e}")))?;

    let (update_secret_flag, secret_val): (bool, Option<String>) = match webhook_secret_enc {
        Some(explicit) => (true, explicit.map(ToString::to_string)),
        None => (false, None),
    };

    sqlx::query(
        r#"
        INSERT INTO pipelines (
            id, name, description, repo_path, base_branch, source_path,
            definition_json, yaml_source, schedule_cron, schedule_enabled, next_run_at,
            webhook_enabled, webhook_secret_enc, visibility,
            created_by, created_by_name, created_at, updated_at, last_run_at, project_id
        ) VALUES (
            $1, $2, $3, $4, $5, $6,
            $7, $8, $9, $10, $11,
            $12, $13, $14,
            $15, $16, $17, $18, $19, $21
        )
        ON CONFLICT(id) DO UPDATE SET
            name = EXCLUDED.name,
            description = EXCLUDED.description,
            repo_path = EXCLUDED.repo_path,
            base_branch = EXCLUDED.base_branch,
            source_path = EXCLUDED.source_path,
            definition_json = EXCLUDED.definition_json,
            yaml_source = EXCLUDED.yaml_source,
            schedule_cron = EXCLUDED.schedule_cron,
            schedule_enabled = EXCLUDED.schedule_enabled,
            next_run_at = EXCLUDED.next_run_at,
            webhook_enabled = EXCLUDED.webhook_enabled,
            webhook_secret_enc = CASE WHEN $20 THEN EXCLUDED.webhook_secret_enc ELSE pipelines.webhook_secret_enc END,
            visibility = EXCLUDED.visibility,
            updated_at = EXCLUDED.updated_at,
            last_run_at = COALESCE(EXCLUDED.last_run_at, pipelines.last_run_at),
            project_id = EXCLUDED.project_id
        "#,
    )
    .bind(pipeline.id.to_string())
    .bind(&pipeline.name)
    .bind(&pipeline.description)
    .bind(&pipeline.repo_path)
    .bind(&pipeline.base_branch)
    .bind(&pipeline.source_path)
    .bind(def_json)
    .bind(&pipeline.yaml_source)
    .bind(&pipeline.schedule_cron)
    .bind(pipeline.schedule_enabled)
    .bind(pipeline.next_run_at.map(|d| d.to_rfc3339()))
    .bind(pipeline.webhook_enabled)
    .bind(secret_val)
    .bind(pipeline.visibility.as_str())
    .bind(pipeline.created_by.map(|u| u.to_string()))
    .bind(&pipeline.created_by_name)
    .bind(pipeline.created_at.to_rfc3339())
    .bind(pipeline.updated_at.to_rfc3339())
    .bind(pipeline.last_run_at.map(|d| d.to_rfc3339()))
    .bind(update_secret_flag)
    .bind(pipeline.project_id.map(|u| u.to_string()))
    .execute(pool)
    .await
    .map_err(|e| BurlError::Store(format!("pg upsert pipeline failed: {e}")))?;

    Ok(())
}

pub async fn pg_get_pipeline(
    pool: &PgPool,
    id: Uuid,
) -> Result<Option<(Pipeline, Option<String>)>> {
    let row = sqlx::query("SELECT * FROM pipelines WHERE id = $1")
        .bind(id.to_string())
        .fetch_optional(pool)
        .await
        .map_err(|e| BurlError::Store(format!("pg get pipeline failed: {e}")))?;
    row.as_ref().map(pg_row_to_pipeline).transpose()
}

pub async fn pg_find_pipeline_by_source(
    pool: &PgPool,
    repo_path: &str,
    source_path: &str,
) -> Result<Option<Pipeline>> {
    let row =
        sqlx::query("SELECT * FROM pipelines WHERE repo_path = $1 AND source_path = $2 LIMIT 1")
            .bind(repo_path)
            .bind(source_path)
            .fetch_optional(pool)
            .await
            .map_err(|e| BurlError::Store(format!("pg find pipeline by source failed: {e}")))?;
    Ok(row
        .as_ref()
        .map(pg_row_to_pipeline)
        .transpose()?
        .map(|(p, _)| p))
}

pub async fn pg_list_pipelines(pool: &PgPool) -> Result<Vec<Pipeline>> {
    let rows = sqlx::query("SELECT * FROM pipelines ORDER BY updated_at DESC")
        .fetch_all(pool)
        .await
        .map_err(|e| BurlError::Store(format!("pg list pipelines failed: {e}")))?;
    let mut out = Vec::with_capacity(rows.len());
    for r in &rows {
        out.push(pg_row_to_pipeline(r)?.0);
    }
    Ok(out)
}

pub async fn pg_list_due_scheduled_pipelines(
    pool: &PgPool,
    now: DateTime<Utc>,
) -> Result<Vec<Pipeline>> {
    let rows = sqlx::query(
        "SELECT * FROM pipelines WHERE schedule_enabled = TRUE AND next_run_at IS NOT NULL AND next_run_at <= $1 ORDER BY next_run_at ASC",
    )
    .bind(now.to_rfc3339())
    .fetch_all(pool)
    .await
    .map_err(|e| BurlError::Store(format!("pg list due pipelines failed: {e}")))?;
    let mut out = Vec::with_capacity(rows.len());
    for r in &rows {
        out.push(pg_row_to_pipeline(r)?.0);
    }
    Ok(out)
}

/// Atomically claims due scheduled pipelines across HA replicas using `FOR UPDATE SKIP LOCKED`
/// and advances `next_run_at` before committing so no cron schedule double-fires.
pub async fn pg_claim_due_scheduled_pipelines(
    pool: &PgPool,
    now: DateTime<Utc>,
) -> Result<Vec<Pipeline>> {
    let mut tx = pool
        .begin()
        .await
        .map_err(|e| BurlError::Store(format!("pg begin claim due pipelines failed: {e}")))?;
    let now_str = now.to_rfc3339();
    let rows = sqlx::query(
        "SELECT * FROM pipelines WHERE schedule_enabled = TRUE AND next_run_at IS NOT NULL AND next_run_at <= $1 ORDER BY next_run_at ASC FOR UPDATE SKIP LOCKED",
    )
    .bind(&now_str)
    .fetch_all(&mut *tx)
    .await
    .map_err(|e| BurlError::Store(format!("pg claim due pipelines select failed: {e}")))?;

    let mut out = Vec::with_capacity(rows.len());
    for r in &rows {
        let mut p = pg_row_to_pipeline(r)?.0;
        let next_run = p
            .schedule_cron
            .as_deref()
            .and_then(|expr| CronSchedule::parse(expr).ok())
            .and_then(|sched| sched.next_after(now));
        sqlx::query("UPDATE pipelines SET last_run_at = $1, next_run_at = $2 WHERE id = $3")
            .bind(&now_str)
            .bind(next_run.map(|d| d.to_rfc3339()))
            .bind(p.id.to_string())
            .execute(&mut *tx)
            .await
            .map_err(|e| BurlError::Store(format!("pg claim due pipeline update failed: {e}")))?;
        p.last_run_at = Some(now);
        p.next_run_at = next_run;
        out.push(p);
    }

    tx.commit()
        .await
        .map_err(|e| BurlError::Store(format!("pg commit claim due pipelines failed: {e}")))?;
    Ok(out)
}

pub async fn pg_update_pipeline_schedule_run(
    pool: &PgPool,
    id: Uuid,
    last_run_at: DateTime<Utc>,
    next_run_at: Option<DateTime<Utc>>,
) -> Result<()> {
    sqlx::query("UPDATE pipelines SET last_run_at = $1, next_run_at = $2 WHERE id = $3")
        .bind(last_run_at.to_rfc3339())
        .bind(next_run_at.map(|d| d.to_rfc3339()))
        .bind(id.to_string())
        .execute(pool)
        .await
        .map_err(|e| BurlError::Store(format!("pg update pipeline schedule failed: {e}")))?;
    Ok(())
}

pub async fn pg_delete_pipeline(pool: &PgPool, id: Uuid) -> Result<bool> {
    let res = sqlx::query("DELETE FROM pipelines WHERE id = $1")
        .bind(id.to_string())
        .execute(pool)
        .await
        .map_err(|e| BurlError::Store(format!("pg delete pipeline failed: {e}")))?;
    Ok(res.rows_affected() > 0)
}

pub async fn pg_create_pipeline_run(
    pool: &PgPool,
    run: &PipelineRun,
    steps: &[PipelineStepRun],
) -> Result<()> {
    let mut tx = pool
        .begin()
        .await
        .map_err(|e| BurlError::Store(format!("pg begin create_pipeline_run failed: {e}")))?;

    let inputs_json = serde_json::to_string(&run.inputs).unwrap_or_else(|_| "{}".to_string());
    let payload_json = run
        .trigger_payload
        .as_ref()
        .and_then(|v| serde_json::to_string(v).ok());

    sqlx::query(
        r#"
        INSERT INTO pipeline_runs (
            id, pipeline_id, pipeline_name, status, trigger_kind, trigger_actor,
            trigger_payload_json, inputs_json, visibility, created_by, created_by_name,
            created_at, started_at, finished_at, error_message
        ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15)
        "#,
    )
    .bind(run.id.to_string())
    .bind(run.pipeline_id.to_string())
    .bind(&run.pipeline_name)
    .bind(run.status.as_str())
    .bind(run.trigger_kind.as_str())
    .bind(&run.trigger_actor)
    .bind(payload_json)
    .bind(inputs_json)
    .bind(run.visibility.as_str())
    .bind(run.created_by.map(|u| u.to_string()))
    .bind(&run.created_by_name)
    .bind(run.created_at.to_rfc3339())
    .bind(run.started_at.map(|d| d.to_rfc3339()))
    .bind(run.finished_at.map(|d| d.to_rfc3339()))
    .bind(&run.error_message)
    .execute(&mut *tx)
    .await
    .map_err(|e| BurlError::Store(format!("pg insert pipeline_run failed: {e}")))?;

    for (step_order, step) in steps.iter().enumerate() {
        let outputs_json =
            serde_json::to_string(&step.outputs).unwrap_or_else(|_| "{}".to_string());
        sqlx::query(
            r#"
            INSERT INTO pipeline_steps (
                id, run_id, step_key, step_name, kind, status, job_id,
                attempt, max_retries, outputs_json, approval_note,
                approved_by_id, approved_by_name, started_at, finished_at, error_message, step_order
            ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17)
            "#,
        )
        .bind(step.id.to_string())
        .bind(step.run_id.to_string())
        .bind(&step.step_key)
        .bind(&step.step_name)
        .bind(step.kind.as_str())
        .bind(step.status.as_str())
        .bind(step.job_id.map(|u| u.to_string()))
        .bind(step.attempt as i32)
        .bind(step.max_retries as i32)
        .bind(outputs_json)
        .bind(&step.approval_note)
        .bind(step.approved_by_id.map(|u| u.to_string()))
        .bind(&step.approved_by_name)
        .bind(step.started_at.map(|d| d.to_rfc3339()))
        .bind(step.finished_at.map(|d| d.to_rfc3339()))
        .bind(&step.error_message)
        .bind(step_order as i32)
        .execute(&mut *tx)
        .await
        .map_err(|e| BurlError::Store(format!("pg insert pipeline_step failed: {e}")))?;
    }

    sqlx::query("UPDATE pipelines SET last_run_at = $1 WHERE id = $2")
        .bind(run.created_at.to_rfc3339())
        .bind(run.pipeline_id.to_string())
        .execute(&mut *tx)
        .await
        .map_err(|e| BurlError::Store(format!("pg touch pipeline last_run_at failed: {e}")))?;

    tx.commit()
        .await
        .map_err(|e| BurlError::Store(format!("pg commit create_pipeline_run failed: {e}")))?;
    Ok(())
}

pub async fn pg_get_pipeline_run(pool: &PgPool, run_id: Uuid) -> Result<Option<PipelineRun>> {
    let row = sqlx::query("SELECT * FROM pipeline_runs WHERE id = $1")
        .bind(run_id.to_string())
        .fetch_optional(pool)
        .await
        .map_err(|e| BurlError::Store(format!("pg get pipeline_run failed: {e}")))?;
    row.as_ref().map(pg_row_to_run).transpose()
}

pub async fn pg_list_pipeline_runs(
    pool: &PgPool,
    pipeline_id: Option<Uuid>,
    limit: usize,
) -> Result<Vec<PipelineRun>> {
    let limit_i64 = limit.clamp(1, 500) as i64;
    let rows = if let Some(pid) = pipeline_id {
        sqlx::query(
            "SELECT * FROM pipeline_runs WHERE pipeline_id = $1 ORDER BY created_at DESC LIMIT $2",
        )
        .bind(pid.to_string())
        .bind(limit_i64)
        .fetch_all(pool)
        .await
    } else {
        sqlx::query("SELECT * FROM pipeline_runs ORDER BY created_at DESC LIMIT $1")
            .bind(limit_i64)
            .fetch_all(pool)
            .await
    }
    .map_err(|e| BurlError::Store(format!("pg list pipeline_runs failed: {e}")))?;

    rows.iter().map(pg_row_to_run).collect()
}

pub async fn pg_update_pipeline_run_status(
    pool: &PgPool,
    run_id: Uuid,
    status: PipelineRunStatus,
    started_at: Option<DateTime<Utc>>,
    finished_at: Option<DateTime<Utc>>,
    error_message: Option<&str>,
) -> Result<()> {
    sqlx::query(
        r#"
        UPDATE pipeline_runs
        SET status = $1,
            started_at = COALESCE($2, started_at),
            finished_at = COALESCE($3, finished_at),
            error_message = COALESCE($4, error_message)
        WHERE id = $5
        "#,
    )
    .bind(status.as_str())
    .bind(started_at.map(|d| d.to_rfc3339()))
    .bind(finished_at.map(|d| d.to_rfc3339()))
    .bind(error_message)
    .bind(run_id.to_string())
    .execute(pool)
    .await
    .map_err(|e| BurlError::Store(format!("pg update pipeline_run status failed: {e}")))?;
    Ok(())
}

pub async fn pg_mark_interrupted_pipeline_runs(pool: &PgPool, message: &str) -> Result<u64> {
    let now = Utc::now().to_rfc3339();
    let mut tx = pool
        .begin()
        .await
        .map_err(|e| BurlError::Store(format!("pg begin mark interrupted pipeline_runs failed: {e}")))?;
    let res = sqlx::query(
        r#"
        UPDATE pipeline_runs
        SET status = 'failed', finished_at = $1, error_message = $2
        WHERE status IN ('pending', 'running', 'waiting_for_approval')
        "#,
    )
    .bind(&now)
    .bind(message)
    .execute(&mut *tx)
    .await
    .map_err(|e| BurlError::Store(format!("pg mark interrupted pipeline_runs failed: {e}")))?;
    sqlx::query(
        r#"
        UPDATE pipeline_steps
        SET status = 'cancelled', finished_at = $1, error_message = $2
        WHERE status IN ('pending', 'running', 'waiting_for_approval')
        "#,
    )
    .bind(&now)
    .bind(message)
    .execute(&mut *tx)
    .await
    .map_err(|e| BurlError::Store(format!("pg mark interrupted pipeline_steps failed: {e}")))?;
    tx.commit()
        .await
        .map_err(|e| BurlError::Store(format!("pg commit mark interrupted pipeline_runs failed: {e}")))?;
    Ok(res.rows_affected())
}

pub async fn pg_list_pipeline_steps(pool: &PgPool, run_id: Uuid) -> Result<Vec<PipelineStepRun>> {
    let rows = sqlx::query("SELECT * FROM pipeline_steps WHERE run_id = $1 ORDER BY step_order ASC, id ASC")
        .bind(run_id.to_string())
        .fetch_all(pool)
        .await
        .map_err(|e| BurlError::Store(format!("pg list pipeline_steps failed: {e}")))?;
    rows.iter().map(pg_row_to_step).collect()
}

pub async fn pg_update_pipeline_step(pool: &PgPool, step: &PipelineStepRun) -> Result<()> {
    let outputs_json = serde_json::to_string(&step.outputs).unwrap_or_else(|_| "{}".to_string());
    sqlx::query(
        r#"
        UPDATE pipeline_steps
        SET status = $1,
            job_id = $2,
            attempt = $3,
            outputs_json = $4,
            approval_note = $5,
            approved_by_id = $6,
            approved_by_name = $7,
            started_at = $8,
            finished_at = $9,
            error_message = $10
        WHERE run_id = $11 AND step_key = $12
        "#,
    )
    .bind(step.status.as_str())
    .bind(step.job_id.map(|u| u.to_string()))
    .bind(step.attempt as i32)
    .bind(outputs_json)
    .bind(&step.approval_note)
    .bind(step.approved_by_id.map(|u| u.to_string()))
    .bind(&step.approved_by_name)
    .bind(step.started_at.map(|d| d.to_rfc3339()))
    .bind(step.finished_at.map(|d| d.to_rfc3339()))
    .bind(&step.error_message)
    .bind(step.run_id.to_string())
    .bind(&step.step_key)
    .execute(pool)
    .await
    .map_err(|e| BurlError::Store(format!("pg update pipeline_step failed: {e}")))?;
    Ok(())
}

pub async fn pg_create_pipeline_artifact(pool: &PgPool, artifact: &PipelineArtifact) -> Result<()> {
    let meta_json = serde_json::to_string(&artifact.metadata).unwrap_or_else(|_| "{}".to_string());
    sqlx::query(
        r#"
        INSERT INTO pipeline_artifacts (
            id, run_id, step_key, job_id, name, content_type,
            size_bytes, sha256, storage_kind, storage_uri, metadata_json, created_at
        ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)
        "#,
    )
    .bind(artifact.id.to_string())
    .bind(artifact.run_id.to_string())
    .bind(&artifact.step_key)
    .bind(artifact.job_id.map(|u| u.to_string()))
    .bind(&artifact.name)
    .bind(&artifact.content_type)
    .bind(artifact.size_bytes as i64)
    .bind(&artifact.sha256)
    .bind(artifact.storage_kind.as_str())
    .bind(&artifact.storage_uri)
    .bind(meta_json)
    .bind(artifact.created_at.to_rfc3339())
    .execute(pool)
    .await
    .map_err(|e| BurlError::Store(format!("pg insert pipeline_artifact failed: {e}")))?;
    Ok(())
}

pub async fn pg_list_pipeline_artifacts(
    pool: &PgPool,
    run_id: Uuid,
    step_key: Option<&str>,
) -> Result<Vec<PipelineArtifact>> {
    let rows = if let Some(sk) = step_key {
        sqlx::query(
            "SELECT * FROM pipeline_artifacts WHERE run_id = $1 AND step_key = $2 ORDER BY created_at ASC",
        )
        .bind(run_id.to_string())
        .bind(sk)
        .fetch_all(pool)
        .await
    } else {
        sqlx::query("SELECT * FROM pipeline_artifacts WHERE run_id = $1 ORDER BY created_at ASC")
            .bind(run_id.to_string())
            .fetch_all(pool)
            .await
    }
    .map_err(|e| BurlError::Store(format!("pg list pipeline_artifacts failed: {e}")))?;

    rows.iter().map(pg_row_to_artifact).collect()
}

pub async fn pg_get_pipeline_artifact(
    pool: &PgPool,
    artifact_id: Uuid,
) -> Result<Option<PipelineArtifact>> {
    let row = sqlx::query("SELECT * FROM pipeline_artifacts WHERE id = $1")
        .bind(artifact_id.to_string())
        .fetch_optional(pool)
        .await
        .map_err(|e| BurlError::Store(format!("pg get pipeline_artifact failed: {e}")))?;
    row.as_ref().map(pg_row_to_artifact).transpose()
}
