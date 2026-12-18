use burl_core::{BurlError, JobComparison, JobVisibility, Result};
use chrono::{DateTime, Utc};
use sqlx::{PgPool, Row, SqlitePool};
use std::str::FromStr;
use uuid::Uuid;

pub async fn sqlite_create_comparison(pool: &SqlitePool, cmp: &JobComparison) -> Result<()> {
    sqlx::query(
        r#"
        INSERT INTO job_comparisons (
            id, title, prompt, repo_path, base_branch, winner_job_id,
            created_by, created_by_name, visibility, created_at, resolved_at, project_id
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
        "#,
    )
    .bind(cmp.id.to_string())
    .bind(&cmp.title)
    .bind(&cmp.prompt)
    .bind(&cmp.repo_path)
    .bind(&cmp.base_branch)
    .bind(cmp.winner_job_id.map(|u| u.to_string()))
    .bind(cmp.created_by.map(|u| u.to_string()))
    .bind(&cmp.created_by_name)
    .bind(cmp.visibility.as_str())
    .bind(cmp.created_at.to_rfc3339())
    .bind(cmp.resolved_at.map(|t| t.to_rfc3339()))
    .bind(cmp.project_id.map(|u| u.to_string()))
    .execute(pool)
    .await
    .map_err(|e| BurlError::Store(format!("sqlite create_comparison failed: {e}")))?;
    Ok(())
}

pub async fn sqlite_get_comparison(pool: &SqlitePool, id: Uuid) -> Result<Option<JobComparison>> {
    let row = sqlx::query(
        r#"
        SELECT id, title, prompt, repo_path, base_branch, winner_job_id,
               created_by, created_by_name, visibility, created_at, resolved_at, project_id
        FROM job_comparisons
        WHERE id = ?1
        "#,
    )
    .bind(id.to_string())
    .fetch_optional(pool)
    .await
    .map_err(|e| BurlError::Store(format!("sqlite get_comparison failed: {e}")))?;
    row.map(sqlite_row_to_comparison).transpose()
}

pub async fn sqlite_list_comparisons(pool: &SqlitePool) -> Result<Vec<JobComparison>> {
    let rows = sqlx::query(
        r#"
        SELECT id, title, prompt, repo_path, base_branch, winner_job_id,
               created_by, created_by_name, visibility, created_at, resolved_at, project_id
        FROM job_comparisons
        ORDER BY created_at DESC
        "#,
    )
    .fetch_all(pool)
    .await
    .map_err(|e| BurlError::Store(format!("sqlite list_comparisons failed: {e}")))?;
    rows.into_iter().map(sqlite_row_to_comparison).collect()
}

pub async fn sqlite_set_comparison_winner(
    pool: &SqlitePool,
    id: Uuid,
    winner_job_id: Uuid,
) -> Result<Option<JobComparison>> {
    let now = Utc::now().to_rfc3339();
    let res = sqlx::query(
        r#"
        UPDATE job_comparisons
        SET winner_job_id = ?2, resolved_at = ?3
        WHERE id = ?1
        "#,
    )
    .bind(id.to_string())
    .bind(winner_job_id.to_string())
    .bind(now)
    .execute(pool)
    .await
    .map_err(|e| BurlError::Store(format!("sqlite set_comparison_winner failed: {e}")))?;
    if res.rows_affected() == 0 {
        return Ok(None);
    }
    sqlite_get_comparison(pool, id).await
}

pub async fn sqlite_delete_comparison(pool: &SqlitePool, id: Uuid) -> Result<bool> {
    let res = sqlx::query("DELETE FROM job_comparisons WHERE id = ?1")
        .bind(id.to_string())
        .execute(pool)
        .await
        .map_err(|e| BurlError::Store(format!("sqlite delete_comparison failed: {e}")))?;
    Ok(res.rows_affected() > 0)
}

pub async fn pg_create_comparison(pool: &PgPool, cmp: &JobComparison) -> Result<()> {
    sqlx::query(
        r#"
        INSERT INTO job_comparisons (
            id, title, prompt, repo_path, base_branch, winner_job_id,
            created_by, created_by_name, visibility, created_at, resolved_at, project_id
        ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)
        "#,
    )
    .bind(cmp.id.to_string())
    .bind(&cmp.title)
    .bind(&cmp.prompt)
    .bind(&cmp.repo_path)
    .bind(&cmp.base_branch)
    .bind(cmp.winner_job_id.map(|u| u.to_string()))
    .bind(cmp.created_by.map(|u| u.to_string()))
    .bind(&cmp.created_by_name)
    .bind(cmp.visibility.as_str())
    .bind(cmp.created_at.to_rfc3339())
    .bind(cmp.resolved_at.map(|t| t.to_rfc3339()))
    .bind(cmp.project_id.map(|u| u.to_string()))
    .execute(pool)
    .await
    .map_err(|e| BurlError::Store(format!("postgres create_comparison failed: {e}")))?;
    Ok(())
}

pub async fn pg_get_comparison(pool: &PgPool, id: Uuid) -> Result<Option<JobComparison>> {
    let row = sqlx::query(
        r#"
        SELECT id, title, prompt, repo_path, base_branch, winner_job_id,
               created_by, created_by_name, visibility, created_at, resolved_at, project_id
        FROM job_comparisons
        WHERE id = $1
        "#,
    )
    .bind(id.to_string())
    .fetch_optional(pool)
    .await
    .map_err(|e| BurlError::Store(format!("postgres get_comparison failed: {e}")))?;
    row.map(pg_row_to_comparison).transpose()
}

pub async fn pg_list_comparisons(pool: &PgPool) -> Result<Vec<JobComparison>> {
    let rows = sqlx::query(
        r#"
        SELECT id, title, prompt, repo_path, base_branch, winner_job_id,
               created_by, created_by_name, visibility, created_at, resolved_at, project_id
        FROM job_comparisons
        ORDER BY created_at DESC
        "#,
    )
    .fetch_all(pool)
    .await
    .map_err(|e| BurlError::Store(format!("postgres list_comparisons failed: {e}")))?;
    rows.into_iter().map(pg_row_to_comparison).collect()
}

pub async fn pg_set_comparison_winner(
    pool: &PgPool,
    id: Uuid,
    winner_job_id: Uuid,
) -> Result<Option<JobComparison>> {
    let now = Utc::now().to_rfc3339();
    let res = sqlx::query(
        r#"
        UPDATE job_comparisons
        SET winner_job_id = $2, resolved_at = $3
        WHERE id = $1
        "#,
    )
    .bind(id.to_string())
    .bind(winner_job_id.to_string())
    .bind(now)
    .execute(pool)
    .await
    .map_err(|e| BurlError::Store(format!("postgres set_comparison_winner failed: {e}")))?;
    if res.rows_affected() == 0 {
        return Ok(None);
    }
    pg_get_comparison(pool, id).await
}

pub async fn pg_delete_comparison(pool: &PgPool, id: Uuid) -> Result<bool> {
    let res = sqlx::query("DELETE FROM job_comparisons WHERE id = $1")
        .bind(id.to_string())
        .execute(pool)
        .await
        .map_err(|e| BurlError::Store(format!("postgres delete_comparison failed: {e}")))?;
    Ok(res.rows_affected() > 0)
}

fn parse_dt(raw: &str) -> Result<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(raw)
        .map(|d| d.with_timezone(&Utc))
        .map_err(|e| BurlError::Store(format!("invalid rfc3339 timestamp '{raw}': {e}")))
}

fn parse_opt_uuid(raw: Option<String>) -> Option<Uuid> {
    raw.and_then(|s| Uuid::parse_str(s.trim()).ok())
}

fn sqlite_row_to_comparison(row: sqlx::sqlite::SqliteRow) -> Result<JobComparison> {
    let id_str: String = row.get("id");
    let vis_str: String = row.get("visibility");
    let created_str: String = row.get("created_at");
    let resolved_str: Option<String> = row.get("resolved_at");
    Ok(JobComparison {
        id: Uuid::parse_str(&id_str)
            .map_err(|e| BurlError::Store(format!("invalid comparison uuid: {e}")))?,
        title: row.get("title"),
        prompt: row.get("prompt"),
        repo_path: row.get("repo_path"),
        base_branch: row.get("base_branch"),
        winner_job_id: parse_opt_uuid(row.get("winner_job_id")),
        created_by: parse_opt_uuid(row.get("created_by")),
        created_by_name: row.get("created_by_name"),
        visibility: JobVisibility::from_str(&vis_str).unwrap_or_default(),
        created_at: parse_dt(&created_str)?,
        resolved_at: resolved_str.as_deref().map(parse_dt).transpose()?,
        project_id: parse_opt_uuid(row.try_get("project_id").ok().flatten()),
    })
}

fn pg_row_to_comparison(row: sqlx::postgres::PgRow) -> Result<JobComparison> {
    let id_str: String = row.get("id");
    let vis_str: String = row.get("visibility");
    let created_str: String = row.get("created_at");
    let resolved_str: Option<String> = row.get("resolved_at");
    Ok(JobComparison {
        id: Uuid::parse_str(&id_str)
            .map_err(|e| BurlError::Store(format!("invalid comparison uuid: {e}")))?,
        title: row.get("title"),
        prompt: row.get("prompt"),
        repo_path: row.get("repo_path"),
        base_branch: row.get("base_branch"),
        winner_job_id: parse_opt_uuid(row.get("winner_job_id")),
        created_by: parse_opt_uuid(row.get("created_by")),
        created_by_name: row.get("created_by_name"),
        visibility: JobVisibility::from_str(&vis_str).unwrap_or_default(),
        created_at: parse_dt(&created_str)?,
        resolved_at: resolved_str.as_deref().map(parse_dt).transpose()?,
        project_id: parse_opt_uuid(row.try_get("project_id").ok().flatten()),
    })
}
