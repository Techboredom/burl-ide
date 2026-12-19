use crate::{parse_dt, parse_uuid};
use burl_core::{
    BurlError, Result, RunnerNode, RunnerNodeRuntimeUpdate, RunnerNodeStatus,
    UpdateRunnerNodeRequest,
};
use chrono::Utc;
use sqlx::{PgPool, Row, SqlitePool};
use uuid::Uuid;

fn parse_string_vec(raw: &str) -> Vec<String> {
    serde_json::from_str::<Vec<String>>(raw).unwrap_or_default()
}

fn sqlite_row_to_node(row: &sqlx::sqlite::SqliteRow) -> Result<RunnerNode> {
    let id_str: String = row.get("id");
    let tags_json: String = row.get("tags_json");
    let assigned_queues_json: String = row
        .try_get("assigned_queues_json")
        .unwrap_or_else(|_| "[]".to_string());
    let assigned_users_json: String = row
        .try_get("assigned_users_json")
        .unwrap_or_else(|_| "[]".to_string());
    let agents_json: String = row.get("available_agents_json");
    let max_conc: i64 = row.get("max_concurrency");
    let draining: i64 = row.get("draining");
    let created_str: String = row.get("created_at");
    let hb_str: Option<String> = row.get("last_heartbeat_at");
    Ok(RunnerNode {
        id: parse_uuid(&id_str, "runner_node")?,
        name: row.get("name"),
        token_prefix: row.get("token_prefix"),
        tags: parse_string_vec(&tags_json),
        assigned_queues: parse_string_vec(&assigned_queues_json),
        assigned_users: parse_string_vec(&assigned_users_json),
        executor: row.get("executor"),
        max_concurrency: max_conc.clamp(1, 256) as u32,
        draining: draining != 0,
        status: RunnerNodeStatus::Offline,
        active_jobs: 0,
        os: row.get("os"),
        arch: row.get("arch"),
        hostname: row.get("hostname"),
        version: row.get("version"),
        container_cli: row.get("container_cli"),
        available_agents: parse_string_vec(&agents_json),
        last_heartbeat_at: hb_str.as_deref().map(parse_dt).transpose()?,
        created_at: parse_dt(&created_str)?,
    })
}

fn pg_row_to_node(row: &sqlx::postgres::PgRow) -> Result<RunnerNode> {
    let id_str: String = row.get("id");
    let tags_json: String = row.get("tags_json");
    let assigned_queues_json: String = row
        .try_get("assigned_queues_json")
        .unwrap_or_else(|_| "[]".to_string());
    let assigned_users_json: String = row
        .try_get("assigned_users_json")
        .unwrap_or_else(|_| "[]".to_string());
    let agents_json: String = row.get("available_agents_json");
    let max_conc: i32 = row.get("max_concurrency");
    let draining: bool = row.get("draining");
    let created_str: String = row.get("created_at");
    let hb_str: Option<String> = row.get("last_heartbeat_at");
    Ok(RunnerNode {
        id: parse_uuid(&id_str, "runner_node")?,
        name: row.get("name"),
        token_prefix: row.get("token_prefix"),
        tags: parse_string_vec(&tags_json),
        assigned_queues: parse_string_vec(&assigned_queues_json),
        assigned_users: parse_string_vec(&assigned_users_json),
        executor: row.get("executor"),
        max_concurrency: max_conc.clamp(1, 256) as u32,
        draining,
        status: RunnerNodeStatus::Offline,
        active_jobs: 0,
        os: row.get("os"),
        arch: row.get("arch"),
        hostname: row.get("hostname"),
        version: row.get("version"),
        container_cli: row.get("container_cli"),
        available_agents: parse_string_vec(&agents_json),
        last_heartbeat_at: hb_str.as_deref().map(parse_dt).transpose()?,
        created_at: parse_dt(&created_str)?,
    })
}

// ---------------------------------------------------------------------------
// SQLite implementations
// ---------------------------------------------------------------------------

pub async fn sqlite_create_runner_node(
    pool: &SqlitePool,
    node: &RunnerNode,
    token_hash: &str,
) -> Result<()> {
    let tags_json = serde_json::to_string(&node.tags).unwrap_or_else(|_| "[]".into());
    let queues_json = serde_json::to_string(&node.assigned_queues).unwrap_or_else(|_| "[]".into());
    let users_json = serde_json::to_string(&node.assigned_users).unwrap_or_else(|_| "[]".into());
    let agents_json = serde_json::to_string(&node.available_agents).unwrap_or_else(|_| "[]".into());
    sqlx::query(
        r#"
        INSERT INTO runner_nodes (
            id, name, token_prefix, token_hash, tags_json, assigned_queues_json, assigned_users_json,
            executor, max_concurrency, draining, os, arch, hostname, version, container_cli,
            available_agents_json, last_heartbeat_at, created_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)
        "#,
    )
    .bind(node.id.to_string())
    .bind(&node.name)
    .bind(&node.token_prefix)
    .bind(token_hash)
    .bind(&tags_json)
    .bind(&queues_json)
    .bind(&users_json)
    .bind(&node.executor)
    .bind(node.max_concurrency as i64)
    .bind(if node.draining { 1_i64 } else { 0_i64 })
    .bind(&node.os)
    .bind(&node.arch)
    .bind(&node.hostname)
    .bind(&node.version)
    .bind(&node.container_cli)
    .bind(&agents_json)
    .bind(node.last_heartbeat_at.map(|t| t.to_rfc3339()))
    .bind(node.created_at.to_rfc3339())
    .execute(pool)
    .await
    .map_err(|e| BurlError::Store(format!("sqlite create_runner_node failed: {e}")))?;
    Ok(())
}

pub async fn sqlite_list_runner_nodes(pool: &SqlitePool) -> Result<Vec<RunnerNode>> {
    let rows = sqlx::query("SELECT * FROM runner_nodes ORDER BY created_at ASC")
        .fetch_all(pool)
        .await
        .map_err(|e| BurlError::Store(format!("sqlite list_runner_nodes failed: {e}")))?;
    rows.iter().map(sqlite_row_to_node).collect()
}

pub async fn sqlite_get_runner_node(pool: &SqlitePool, id: Uuid) -> Result<Option<RunnerNode>> {
    let row = sqlx::query("SELECT * FROM runner_nodes WHERE id = ?1")
        .bind(id.to_string())
        .fetch_optional(pool)
        .await
        .map_err(|e| BurlError::Store(format!("sqlite get_runner_node failed: {e}")))?;
    row.as_ref().map(sqlite_row_to_node).transpose()
}

pub async fn sqlite_resolve_runner_node_by_token_hash(
    pool: &SqlitePool,
    token_hash: &str,
) -> Result<Option<RunnerNode>> {
    let row = sqlx::query("SELECT * FROM runner_nodes WHERE token_hash = ?1")
        .bind(token_hash)
        .fetch_optional(pool)
        .await
        .map_err(|e| BurlError::Store(format!("sqlite resolve_runner_node failed: {e}")))?;
    row.as_ref().map(sqlite_row_to_node).transpose()
}

pub async fn sqlite_update_runner_node(
    pool: &SqlitePool,
    id: Uuid,
    req: &UpdateRunnerNodeRequest,
) -> Result<RunnerNode> {
    let Some(existing) = sqlite_get_runner_node(pool, id).await? else {
        return Err(BurlError::NotFound(format!("runner node '{id}' not found")));
    };
    let next_name = req
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&existing.name)
        .to_string();
    let next_tags = req.tags.clone().unwrap_or(existing.tags);
    let next_queues = req
        .assigned_queues
        .clone()
        .unwrap_or(existing.assigned_queues);
    let next_users = req
        .assigned_users
        .clone()
        .unwrap_or(existing.assigned_users);
    let next_max = req
        .max_concurrency
        .unwrap_or(existing.max_concurrency)
        .clamp(1, 256);
    let next_draining = req.draining.unwrap_or(existing.draining);
    let tags_json = serde_json::to_string(&next_tags).unwrap_or_else(|_| "[]".into());
    let queues_json = serde_json::to_string(&next_queues).unwrap_or_else(|_| "[]".into());
    let users_json = serde_json::to_string(&next_users).unwrap_or_else(|_| "[]".into());
    sqlx::query(
        "UPDATE runner_nodes SET name = ?2, tags_json = ?3, assigned_queues_json = ?4, assigned_users_json = ?5, max_concurrency = ?6, draining = ?7 WHERE id = ?1",
    )
    .bind(id.to_string())
    .bind(&next_name)
    .bind(&tags_json)
    .bind(&queues_json)
    .bind(&users_json)
    .bind(next_max as i64)
    .bind(if next_draining { 1_i64 } else { 0_i64 })
    .execute(pool)
    .await
    .map_err(|e| BurlError::Store(format!("sqlite update_runner_node failed: {e}")))?;
    sqlite_get_runner_node(pool, id)
        .await?
        .ok_or_else(|| BurlError::NotFound(format!("runner node '{id}' not found")))
}

pub async fn sqlite_update_runner_node_runtime(
    pool: &SqlitePool,
    id: Uuid,
    rt: &RunnerNodeRuntimeUpdate,
) -> Result<RunnerNode> {
    let Some(existing) = sqlite_get_runner_node(pool, id).await? else {
        return Err(BurlError::NotFound(format!("runner node '{id}' not found")));
    };
    let tags = match &rt.tags {
        Some(extra) if !extra.is_empty() => {
            let mut merged = existing.tags.clone();
            for t in extra {
                if !merged.iter().any(|x| x.eq_ignore_ascii_case(t)) {
                    merged.push(t.clone());
                }
            }
            merged
        }
        _ => existing.tags.clone(),
    };
    let tags_json = serde_json::to_string(&tags).unwrap_or_else(|_| "[]".into());
    let agents_json = serde_json::to_string(&rt.available_agents).unwrap_or_else(|_| "[]".into());
    let max_conc = rt
        .max_concurrency
        .unwrap_or(existing.max_concurrency)
        .clamp(1, 256);
    let now = Utc::now().to_rfc3339();
    sqlx::query(
        r#"
        UPDATE runner_nodes
        SET executor = ?2, os = ?3, arch = ?4, hostname = ?5, version = ?6,
            container_cli = ?7, available_agents_json = ?8, tags_json = ?9,
            max_concurrency = ?10, last_heartbeat_at = ?11
        WHERE id = ?1
        "#,
    )
    .bind(id.to_string())
    .bind(&rt.executor)
    .bind(&rt.os)
    .bind(&rt.arch)
    .bind(&rt.hostname)
    .bind(&rt.version)
    .bind(&rt.container_cli)
    .bind(&agents_json)
    .bind(&tags_json)
    .bind(max_conc as i64)
    .bind(&now)
    .execute(pool)
    .await
    .map_err(|e| BurlError::Store(format!("sqlite update_runner_node_runtime failed: {e}")))?;
    sqlite_get_runner_node(pool, id)
        .await?
        .ok_or_else(|| BurlError::NotFound(format!("runner node '{id}' not found")))
}

pub async fn sqlite_touch_runner_node_heartbeat(pool: &SqlitePool, id: Uuid) -> Result<()> {
    sqlx::query("UPDATE runner_nodes SET last_heartbeat_at = ?2 WHERE id = ?1")
        .bind(id.to_string())
        .bind(Utc::now().to_rfc3339())
        .execute(pool)
        .await
        .map_err(|e| BurlError::Store(format!("sqlite touch_runner_node_heartbeat failed: {e}")))?;
    Ok(())
}

pub async fn sqlite_delete_runner_node(pool: &SqlitePool, id: Uuid) -> Result<bool> {
    let res = sqlx::query("DELETE FROM runner_nodes WHERE id = ?1")
        .bind(id.to_string())
        .execute(pool)
        .await
        .map_err(|e| BurlError::Store(format!("sqlite delete_runner_node failed: {e}")))?;
    Ok(res.rows_affected() > 0)
}

pub async fn sqlite_set_job_assigned_node(
    pool: &SqlitePool,
    job_id: Uuid,
    node_id: Option<Uuid>,
    node_name: Option<&str>,
) -> Result<()> {
    sqlx::query("UPDATE jobs SET assigned_node_id = ?2, assigned_node_name = ?3 WHERE id = ?1")
        .bind(job_id.to_string())
        .bind(node_id.map(|u| u.to_string()))
        .bind(node_name)
        .execute(pool)
        .await
        .map_err(|e| BurlError::Store(format!("sqlite set_job_assigned_node failed: {e}")))?;
    Ok(())
}

// ---------------------------------------------------------------------------
// PostgreSQL implementations
// ---------------------------------------------------------------------------

pub async fn pg_create_runner_node(
    pool: &PgPool,
    node: &RunnerNode,
    token_hash: &str,
) -> Result<()> {
    let tags_json = serde_json::to_string(&node.tags).unwrap_or_else(|_| "[]".into());
    let queues_json = serde_json::to_string(&node.assigned_queues).unwrap_or_else(|_| "[]".into());
    let users_json = serde_json::to_string(&node.assigned_users).unwrap_or_else(|_| "[]".into());
    let agents_json = serde_json::to_string(&node.available_agents).unwrap_or_else(|_| "[]".into());
    sqlx::query(
        r#"
        INSERT INTO runner_nodes (
            id, name, token_prefix, token_hash, tags_json, assigned_queues_json, assigned_users_json,
            executor, max_concurrency, draining, os, arch, hostname, version, container_cli,
            available_agents_json, last_heartbeat_at, created_at
        ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18)
        "#,
    )
    .bind(node.id.to_string())
    .bind(&node.name)
    .bind(&node.token_prefix)
    .bind(token_hash)
    .bind(&tags_json)
    .bind(&queues_json)
    .bind(&users_json)
    .bind(&node.executor)
    .bind(node.max_concurrency as i32)
    .bind(node.draining)
    .bind(&node.os)
    .bind(&node.arch)
    .bind(&node.hostname)
    .bind(&node.version)
    .bind(&node.container_cli)
    .bind(&agents_json)
    .bind(node.last_heartbeat_at.map(|t| t.to_rfc3339()))
    .bind(node.created_at.to_rfc3339())
    .execute(pool)
    .await
    .map_err(|e| BurlError::Store(format!("pg create_runner_node failed: {e}")))?;
    Ok(())
}

pub async fn pg_list_runner_nodes(pool: &PgPool) -> Result<Vec<RunnerNode>> {
    let rows = sqlx::query("SELECT * FROM runner_nodes ORDER BY created_at ASC")
        .fetch_all(pool)
        .await
        .map_err(|e| BurlError::Store(format!("pg list_runner_nodes failed: {e}")))?;
    rows.iter().map(pg_row_to_node).collect()
}

pub async fn pg_get_runner_node(pool: &PgPool, id: Uuid) -> Result<Option<RunnerNode>> {
    let row = sqlx::query("SELECT * FROM runner_nodes WHERE id = $1")
        .bind(id.to_string())
        .fetch_optional(pool)
        .await
        .map_err(|e| BurlError::Store(format!("pg get_runner_node failed: {e}")))?;
    row.as_ref().map(pg_row_to_node).transpose()
}

pub async fn pg_resolve_runner_node_by_token_hash(
    pool: &PgPool,
    token_hash: &str,
) -> Result<Option<RunnerNode>> {
    let row = sqlx::query("SELECT * FROM runner_nodes WHERE token_hash = $1")
        .bind(token_hash)
        .fetch_optional(pool)
        .await
        .map_err(|e| BurlError::Store(format!("pg resolve_runner_node failed: {e}")))?;
    row.as_ref().map(pg_row_to_node).transpose()
}

pub async fn pg_update_runner_node(
    pool: &PgPool,
    id: Uuid,
    req: &UpdateRunnerNodeRequest,
) -> Result<RunnerNode> {
    let Some(existing) = pg_get_runner_node(pool, id).await? else {
        return Err(BurlError::NotFound(format!("runner node '{id}' not found")));
    };
    let next_name = req
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&existing.name)
        .to_string();
    let next_tags = req.tags.clone().unwrap_or(existing.tags);
    let next_queues = req
        .assigned_queues
        .clone()
        .unwrap_or(existing.assigned_queues);
    let next_users = req
        .assigned_users
        .clone()
        .unwrap_or(existing.assigned_users);
    let next_max = req
        .max_concurrency
        .unwrap_or(existing.max_concurrency)
        .clamp(1, 256);
    let next_draining = req.draining.unwrap_or(existing.draining);
    let tags_json = serde_json::to_string(&next_tags).unwrap_or_else(|_| "[]".into());
    let queues_json = serde_json::to_string(&next_queues).unwrap_or_else(|_| "[]".into());
    let users_json = serde_json::to_string(&next_users).unwrap_or_else(|_| "[]".into());
    sqlx::query(
        "UPDATE runner_nodes SET name = $2, tags_json = $3, assigned_queues_json = $4, assigned_users_json = $5, max_concurrency = $6, draining = $7 WHERE id = $1",
    )
    .bind(id.to_string())
    .bind(&next_name)
    .bind(&tags_json)
    .bind(&queues_json)
    .bind(&users_json)
    .bind(next_max as i32)
    .bind(next_draining)
    .execute(pool)
    .await
    .map_err(|e| BurlError::Store(format!("pg update_runner_node failed: {e}")))?;
    pg_get_runner_node(pool, id)
        .await?
        .ok_or_else(|| BurlError::NotFound(format!("runner node '{id}' not found")))
}

pub async fn pg_update_runner_node_runtime(
    pool: &PgPool,
    id: Uuid,
    rt: &RunnerNodeRuntimeUpdate,
) -> Result<RunnerNode> {
    let Some(existing) = pg_get_runner_node(pool, id).await? else {
        return Err(BurlError::NotFound(format!("runner node '{id}' not found")));
    };
    let tags = match &rt.tags {
        Some(extra) if !extra.is_empty() => {
            let mut merged = existing.tags.clone();
            for t in extra {
                if !merged.iter().any(|x| x.eq_ignore_ascii_case(t)) {
                    merged.push(t.clone());
                }
            }
            merged
        }
        _ => existing.tags.clone(),
    };
    let tags_json = serde_json::to_string(&tags).unwrap_or_else(|_| "[]".into());
    let agents_json = serde_json::to_string(&rt.available_agents).unwrap_or_else(|_| "[]".into());
    let max_conc = rt
        .max_concurrency
        .unwrap_or(existing.max_concurrency)
        .clamp(1, 256);
    let now = Utc::now().to_rfc3339();
    sqlx::query(
        r#"
        UPDATE runner_nodes
        SET executor = $2, os = $3, arch = $4, hostname = $5, version = $6,
            container_cli = $7, available_agents_json = $8, tags_json = $9,
            max_concurrency = $10, last_heartbeat_at = $11
        WHERE id = $1
        "#,
    )
    .bind(id.to_string())
    .bind(&rt.executor)
    .bind(&rt.os)
    .bind(&rt.arch)
    .bind(&rt.hostname)
    .bind(&rt.version)
    .bind(&rt.container_cli)
    .bind(&agents_json)
    .bind(&tags_json)
    .bind(max_conc as i32)
    .bind(&now)
    .execute(pool)
    .await
    .map_err(|e| BurlError::Store(format!("pg update_runner_node_runtime failed: {e}")))?;
    pg_get_runner_node(pool, id)
        .await?
        .ok_or_else(|| BurlError::NotFound(format!("runner node '{id}' not found")))
}

pub async fn pg_touch_runner_node_heartbeat(pool: &PgPool, id: Uuid) -> Result<()> {
    sqlx::query("UPDATE runner_nodes SET last_heartbeat_at = $2 WHERE id = $1")
        .bind(id.to_string())
        .bind(Utc::now().to_rfc3339())
        .execute(pool)
        .await
        .map_err(|e| BurlError::Store(format!("pg touch_runner_node_heartbeat failed: {e}")))?;
    Ok(())
}

pub async fn pg_delete_runner_node(pool: &PgPool, id: Uuid) -> Result<bool> {
    let res = sqlx::query("DELETE FROM runner_nodes WHERE id = $1")
        .bind(id.to_string())
        .execute(pool)
        .await
        .map_err(|e| BurlError::Store(format!("pg delete_runner_node failed: {e}")))?;
    Ok(res.rows_affected() > 0)
}

pub async fn pg_set_job_assigned_node(
    pool: &PgPool,
    job_id: Uuid,
    node_id: Option<Uuid>,
    node_name: Option<&str>,
) -> Result<()> {
    sqlx::query("UPDATE jobs SET assigned_node_id = $2, assigned_node_name = $3 WHERE id = $1")
        .bind(job_id.to_string())
        .bind(node_id.map(|u| u.to_string()))
        .bind(node_name)
        .execute(pool)
        .await
        .map_err(|e| BurlError::Store(format!("pg set_job_assigned_node failed: {e}")))?;
    Ok(())
}
