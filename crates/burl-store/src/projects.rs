use burl_core::{
    AgentKind, BurlError, JobVisibility, Project, ProjectSourceKind, ProjectTask,
    ProjectTaskPriority, ProjectTaskStatus, Result,
};
use chrono::{DateTime, Utc};
use sqlx::{PgPool, Row, SqlitePool};
use std::str::FromStr;
use uuid::Uuid;

// ---------------------------------------------------------------------------
// Projects — SQLite
// ---------------------------------------------------------------------------

pub async fn sqlite_create_project(pool: &SqlitePool, project: &Project) -> Result<()> {
    sqlx::query(
        r#"
        INSERT INTO projects (
            id, slug, name, description, source_kind, repo_url, default_branch,
            workspace_path, visibility, created_by, created_by_name, created_at, updated_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
        "#,
    )
    .bind(project.id.to_string())
    .bind(&project.slug)
    .bind(&project.name)
    .bind(&project.description)
    .bind(project.source_kind.as_str())
    .bind(&project.repo_url)
    .bind(&project.default_branch)
    .bind(&project.workspace_path)
    .bind(project.visibility.as_str())
    .bind(project.created_by.map(|u| u.to_string()))
    .bind(&project.created_by_name)
    .bind(project.created_at.to_rfc3339())
    .bind(project.updated_at.to_rfc3339())
    .execute(pool)
    .await
    .map_err(|e| BurlError::Store(format!("sqlite create_project failed: {e}")))?;
    Ok(())
}

pub async fn sqlite_get_project(pool: &SqlitePool, id: Uuid) -> Result<Option<Project>> {
    let row = sqlx::query(
        r#"
        SELECT id, slug, name, description, source_kind, repo_url, default_branch,
               workspace_path, visibility, created_by, created_by_name, created_at, updated_at
        FROM projects
        WHERE id = ?1
        "#,
    )
    .bind(id.to_string())
    .fetch_optional(pool)
    .await
    .map_err(|e| BurlError::Store(format!("sqlite get_project failed: {e}")))?;
    row.map(sqlite_row_to_project).transpose()
}

pub async fn sqlite_get_project_by_slug(pool: &SqlitePool, slug: &str) -> Result<Option<Project>> {
    let row = sqlx::query(
        r#"
        SELECT id, slug, name, description, source_kind, repo_url, default_branch,
               workspace_path, visibility, created_by, created_by_name, created_at, updated_at
        FROM projects
        WHERE slug = ?1
        "#,
    )
    .bind(slug)
    .fetch_optional(pool)
    .await
    .map_err(|e| BurlError::Store(format!("sqlite get_project_by_slug failed: {e}")))?;
    row.map(sqlite_row_to_project).transpose()
}

pub async fn sqlite_list_projects(pool: &SqlitePool) -> Result<Vec<Project>> {
    let rows = sqlx::query(
        r#"
        SELECT id, slug, name, description, source_kind, repo_url, default_branch,
               workspace_path, visibility, created_by, created_by_name, created_at, updated_at
        FROM projects
        ORDER BY updated_at DESC, created_at DESC
        "#,
    )
    .fetch_all(pool)
    .await
    .map_err(|e| BurlError::Store(format!("sqlite list_projects failed: {e}")))?;
    rows.into_iter().map(sqlite_row_to_project).collect()
}

pub async fn sqlite_update_project(pool: &SqlitePool, project: &Project) -> Result<Option<Project>> {
    let res = sqlx::query(
        r#"
        UPDATE projects
        SET name = ?2, description = ?3, default_branch = ?4, visibility = ?5, updated_at = ?6
        WHERE id = ?1
        "#,
    )
    .bind(project.id.to_string())
    .bind(&project.name)
    .bind(&project.description)
    .bind(&project.default_branch)
    .bind(project.visibility.as_str())
    .bind(project.updated_at.to_rfc3339())
    .execute(pool)
    .await
    .map_err(|e| BurlError::Store(format!("sqlite update_project failed: {e}")))?;
    if res.rows_affected() == 0 {
        return Ok(None);
    }
    sqlite_get_project(pool, project.id).await
}

pub async fn sqlite_update_project_workspace_path(
    pool: &SqlitePool,
    id: Uuid,
    workspace_path: &str,
) -> Result<bool> {
    let res = sqlx::query("UPDATE projects SET workspace_path = ?2 WHERE id = ?1")
        .bind(id.to_string())
        .bind(workspace_path)
        .execute(pool)
        .await
        .map_err(|e| BurlError::Store(format!("sqlite update_project_workspace_path failed: {e}")))?;
    Ok(res.rows_affected() > 0)
}

pub async fn sqlite_touch_project(pool: &SqlitePool, id: Uuid) -> Result<()> {
    sqlx::query("UPDATE projects SET updated_at = ?2 WHERE id = ?1")
        .bind(id.to_string())
        .bind(Utc::now().to_rfc3339())
        .execute(pool)
        .await
        .map_err(|e| BurlError::Store(format!("sqlite touch_project failed: {e}")))?;
    Ok(())
}

pub async fn sqlite_delete_project(pool: &SqlitePool, id: Uuid) -> Result<bool> {
    let id_str = id.to_string();
    let mut tx = pool
        .begin()
        .await
        .map_err(|e| BurlError::Store(format!("sqlite delete_project begin failed: {e}")))?;

    sqlx::query("DELETE FROM project_tasks WHERE project_id = ?1")
        .bind(&id_str)
        .execute(&mut *tx)
        .await
        .map_err(|e| BurlError::Store(format!("sqlite delete project_tasks failed: {e}")))?;

    sqlx::query("UPDATE jobs SET project_id = NULL, task_id = NULL WHERE project_id = ?1")
        .bind(&id_str)
        .execute(&mut *tx)
        .await
        .map_err(|e| BurlError::Store(format!("sqlite unlink jobs failed: {e}")))?;

    sqlx::query("UPDATE pipelines SET project_id = NULL WHERE project_id = ?1")
        .bind(&id_str)
        .execute(&mut *tx)
        .await
        .map_err(|e| BurlError::Store(format!("sqlite unlink pipelines failed: {e}")))?;

    sqlx::query("UPDATE job_comparisons SET project_id = NULL WHERE project_id = ?1")
        .bind(&id_str)
        .execute(&mut *tx)
        .await
        .map_err(|e| BurlError::Store(format!("sqlite unlink comparisons failed: {e}")))?;

    let res = sqlx::query("DELETE FROM projects WHERE id = ?1")
        .bind(&id_str)
        .execute(&mut *tx)
        .await
        .map_err(|e| BurlError::Store(format!("sqlite delete_project failed: {e}")))?;

    tx.commit()
        .await
        .map_err(|e| BurlError::Store(format!("sqlite delete_project commit failed: {e}")))?;
    Ok(res.rows_affected() > 0)
}

// ---------------------------------------------------------------------------
// Project Tasks — SQLite
// ---------------------------------------------------------------------------

pub async fn sqlite_create_project_task(pool: &SqlitePool, task: &ProjectTask) -> Result<()> {
    let labels_json = serde_json::to_string(&task.labels)
        .map_err(|e| BurlError::Store(format!("serialize task labels failed: {e}")))?;
    sqlx::query(
        r#"
        INSERT INTO project_tasks (
            id, project_id, title, description, status, priority, labels_json,
            default_agent, default_model, base_branch, latest_job_id,
            created_by, created_by_name, created_at, updated_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)
        "#,
    )
    .bind(task.id.to_string())
    .bind(task.project_id.to_string())
    .bind(&task.title)
    .bind(&task.description)
    .bind(task.status.as_str())
    .bind(task.priority.as_str())
    .bind(labels_json)
    .bind(task.default_agent.map(|a| a.as_str().to_string()))
    .bind(&task.default_model)
    .bind(&task.base_branch)
    .bind(task.latest_job_id.map(|u| u.to_string()))
    .bind(task.created_by.map(|u| u.to_string()))
    .bind(&task.created_by_name)
    .bind(task.created_at.to_rfc3339())
    .bind(task.updated_at.to_rfc3339())
    .execute(pool)
    .await
    .map_err(|e| BurlError::Store(format!("sqlite create_project_task failed: {e}")))?;
    let _ = sqlite_touch_project(pool, task.project_id).await;
    Ok(())
}

pub async fn sqlite_get_project_task(pool: &SqlitePool, id: Uuid) -> Result<Option<ProjectTask>> {
    let row = sqlx::query(
        r#"
        SELECT id, project_id, title, description, status, priority, labels_json,
               default_agent, default_model, base_branch, latest_job_id,
               created_by, created_by_name, created_at, updated_at
        FROM project_tasks
        WHERE id = ?1
        "#,
    )
    .bind(id.to_string())
    .fetch_optional(pool)
    .await
    .map_err(|e| BurlError::Store(format!("sqlite get_project_task failed: {e}")))?;
    row.map(sqlite_row_to_task).transpose()
}

pub async fn sqlite_list_project_tasks(
    pool: &SqlitePool,
    project_id: Uuid,
) -> Result<Vec<ProjectTask>> {
    let rows = sqlx::query(
        r#"
        SELECT id, project_id, title, description, status, priority, labels_json,
               default_agent, default_model, base_branch, latest_job_id,
               created_by, created_by_name, created_at, updated_at
        FROM project_tasks
        WHERE project_id = ?1
        ORDER BY updated_at DESC, created_at DESC
        "#,
    )
    .bind(project_id.to_string())
    .fetch_all(pool)
    .await
    .map_err(|e| BurlError::Store(format!("sqlite list_project_tasks failed: {e}")))?;
    rows.into_iter().map(sqlite_row_to_task).collect()
}

pub async fn sqlite_list_all_project_tasks(pool: &SqlitePool) -> Result<Vec<ProjectTask>> {
    let rows = sqlx::query(
        r#"
        SELECT id, project_id, title, description, status, priority, labels_json,
               default_agent, default_model, base_branch, latest_job_id,
               created_by, created_by_name, created_at, updated_at
        FROM project_tasks
        ORDER BY updated_at DESC, created_at DESC
        "#,
    )
    .fetch_all(pool)
    .await
    .map_err(|e| BurlError::Store(format!("sqlite list_all_project_tasks failed: {e}")))?;
    rows.into_iter().map(sqlite_row_to_task).collect()
}

pub async fn sqlite_update_project_task(
    pool: &SqlitePool,
    task: &ProjectTask,
) -> Result<Option<ProjectTask>> {
    let labels_json = serde_json::to_string(&task.labels)
        .map_err(|e| BurlError::Store(format!("serialize task labels failed: {e}")))?;
    let res = sqlx::query(
        r#"
        UPDATE project_tasks
        SET title = ?2, description = ?3, status = ?4, priority = ?5, labels_json = ?6,
            default_agent = ?7, default_model = ?8, base_branch = ?9,
            latest_job_id = ?10, updated_at = ?11
        WHERE id = ?1
        "#,
    )
    .bind(task.id.to_string())
    .bind(&task.title)
    .bind(&task.description)
    .bind(task.status.as_str())
    .bind(task.priority.as_str())
    .bind(labels_json)
    .bind(task.default_agent.map(|a| a.as_str().to_string()))
    .bind(&task.default_model)
    .bind(&task.base_branch)
    .bind(task.latest_job_id.map(|u| u.to_string()))
    .bind(task.updated_at.to_rfc3339())
    .execute(pool)
    .await
    .map_err(|e| BurlError::Store(format!("sqlite update_project_task failed: {e}")))?;
    if res.rows_affected() == 0 {
        return Ok(None);
    }
    let _ = sqlite_touch_project(pool, task.project_id).await;
    sqlite_get_project_task(pool, task.id).await
}

pub async fn sqlite_delete_project_task(pool: &SqlitePool, id: Uuid) -> Result<bool> {
    let id_str = id.to_string();
    let mut tx = pool
        .begin()
        .await
        .map_err(|e| BurlError::Store(format!("sqlite delete_project_task begin failed: {e}")))?;
    sqlx::query("UPDATE jobs SET task_id = NULL WHERE task_id = ?1")
        .bind(&id_str)
        .execute(&mut *tx)
        .await
        .map_err(|e| BurlError::Store(format!("sqlite unlink task jobs failed: {e}")))?;
    let res = sqlx::query("DELETE FROM project_tasks WHERE id = ?1")
        .bind(&id_str)
        .execute(&mut *tx)
        .await
        .map_err(|e| BurlError::Store(format!("sqlite delete_project_task failed: {e}")))?;
    tx.commit()
        .await
        .map_err(|e| BurlError::Store(format!("sqlite delete_project_task commit failed: {e}")))?;
    Ok(res.rows_affected() > 0)
}

// ---------------------------------------------------------------------------
// Projects — PostgreSQL
// ---------------------------------------------------------------------------

pub async fn pg_create_project(pool: &PgPool, project: &Project) -> Result<()> {
    sqlx::query(
        r#"
        INSERT INTO projects (
            id, slug, name, description, source_kind, repo_url, default_branch,
            workspace_path, visibility, created_by, created_by_name, created_at, updated_at
        ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)
        "#,
    )
    .bind(project.id.to_string())
    .bind(&project.slug)
    .bind(&project.name)
    .bind(&project.description)
    .bind(project.source_kind.as_str())
    .bind(&project.repo_url)
    .bind(&project.default_branch)
    .bind(&project.workspace_path)
    .bind(project.visibility.as_str())
    .bind(project.created_by.map(|u| u.to_string()))
    .bind(&project.created_by_name)
    .bind(project.created_at.to_rfc3339())
    .bind(project.updated_at.to_rfc3339())
    .execute(pool)
    .await
    .map_err(|e| BurlError::Store(format!("postgres create_project failed: {e}")))?;
    Ok(())
}

pub async fn pg_get_project(pool: &PgPool, id: Uuid) -> Result<Option<Project>> {
    let row = sqlx::query(
        r#"
        SELECT id, slug, name, description, source_kind, repo_url, default_branch,
               workspace_path, visibility, created_by, created_by_name, created_at, updated_at
        FROM projects
        WHERE id = $1
        "#,
    )
    .bind(id.to_string())
    .fetch_optional(pool)
    .await
    .map_err(|e| BurlError::Store(format!("postgres get_project failed: {e}")))?;
    row.map(pg_row_to_project).transpose()
}

pub async fn pg_get_project_by_slug(pool: &PgPool, slug: &str) -> Result<Option<Project>> {
    let row = sqlx::query(
        r#"
        SELECT id, slug, name, description, source_kind, repo_url, default_branch,
               workspace_path, visibility, created_by, created_by_name, created_at, updated_at
        FROM projects
        WHERE slug = $1
        "#,
    )
    .bind(slug)
    .fetch_optional(pool)
    .await
    .map_err(|e| BurlError::Store(format!("postgres get_project_by_slug failed: {e}")))?;
    row.map(pg_row_to_project).transpose()
}

pub async fn pg_list_projects(pool: &PgPool) -> Result<Vec<Project>> {
    let rows = sqlx::query(
        r#"
        SELECT id, slug, name, description, source_kind, repo_url, default_branch,
               workspace_path, visibility, created_by, created_by_name, created_at, updated_at
        FROM projects
        ORDER BY updated_at DESC, created_at DESC
        "#,
    )
    .fetch_all(pool)
    .await
    .map_err(|e| BurlError::Store(format!("postgres list_projects failed: {e}")))?;
    rows.into_iter().map(pg_row_to_project).collect()
}

pub async fn pg_update_project(pool: &PgPool, project: &Project) -> Result<Option<Project>> {
    let res = sqlx::query(
        r#"
        UPDATE projects
        SET name = $2, description = $3, default_branch = $4, visibility = $5, updated_at = $6
        WHERE id = $1
        "#,
    )
    .bind(project.id.to_string())
    .bind(&project.name)
    .bind(&project.description)
    .bind(&project.default_branch)
    .bind(project.visibility.as_str())
    .bind(project.updated_at.to_rfc3339())
    .execute(pool)
    .await
    .map_err(|e| BurlError::Store(format!("postgres update_project failed: {e}")))?;
    if res.rows_affected() == 0 {
        return Ok(None);
    }
    pg_get_project(pool, project.id).await
}

pub async fn pg_update_project_workspace_path(
    pool: &PgPool,
    id: Uuid,
    workspace_path: &str,
) -> Result<bool> {
    let res = sqlx::query("UPDATE projects SET workspace_path = $2 WHERE id = $1")
        .bind(id.to_string())
        .bind(workspace_path)
        .execute(pool)
        .await
        .map_err(|e| BurlError::Store(format!("postgres update_project_workspace_path failed: {e}")))?;
    Ok(res.rows_affected() > 0)
}

pub async fn pg_touch_project(pool: &PgPool, id: Uuid) -> Result<()> {
    sqlx::query("UPDATE projects SET updated_at = $2 WHERE id = $1")
        .bind(id.to_string())
        .bind(Utc::now().to_rfc3339())
        .execute(pool)
        .await
        .map_err(|e| BurlError::Store(format!("postgres touch_project failed: {e}")))?;
    Ok(())
}

pub async fn pg_delete_project(pool: &PgPool, id: Uuid) -> Result<bool> {
    let id_str = id.to_string();
    let mut tx = pool
        .begin()
        .await
        .map_err(|e| BurlError::Store(format!("postgres delete_project begin failed: {e}")))?;

    sqlx::query("DELETE FROM project_tasks WHERE project_id = $1")
        .bind(&id_str)
        .execute(&mut *tx)
        .await
        .map_err(|e| BurlError::Store(format!("postgres delete project_tasks failed: {e}")))?;

    sqlx::query("UPDATE jobs SET project_id = NULL, task_id = NULL WHERE project_id = $1")
        .bind(&id_str)
        .execute(&mut *tx)
        .await
        .map_err(|e| BurlError::Store(format!("postgres unlink jobs failed: {e}")))?;

    sqlx::query("UPDATE pipelines SET project_id = NULL WHERE project_id = $1")
        .bind(&id_str)
        .execute(&mut *tx)
        .await
        .map_err(|e| BurlError::Store(format!("postgres unlink pipelines failed: {e}")))?;

    sqlx::query("UPDATE job_comparisons SET project_id = NULL WHERE project_id = $1")
        .bind(&id_str)
        .execute(&mut *tx)
        .await
        .map_err(|e| BurlError::Store(format!("postgres unlink comparisons failed: {e}")))?;

    let res = sqlx::query("DELETE FROM projects WHERE id = $1")
        .bind(&id_str)
        .execute(&mut *tx)
        .await
        .map_err(|e| BurlError::Store(format!("postgres delete_project failed: {e}")))?;

    tx.commit()
        .await
        .map_err(|e| BurlError::Store(format!("postgres delete_project commit failed: {e}")))?;
    Ok(res.rows_affected() > 0)
}

// ---------------------------------------------------------------------------
// Project Tasks — PostgreSQL
// ---------------------------------------------------------------------------

pub async fn pg_create_project_task(pool: &PgPool, task: &ProjectTask) -> Result<()> {
    let labels_json = serde_json::to_string(&task.labels)
        .map_err(|e| BurlError::Store(format!("serialize task labels failed: {e}")))?;
    sqlx::query(
        r#"
        INSERT INTO project_tasks (
            id, project_id, title, description, status, priority, labels_json,
            default_agent, default_model, base_branch, latest_job_id,
            created_by, created_by_name, created_at, updated_at
        ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15)
        "#,
    )
    .bind(task.id.to_string())
    .bind(task.project_id.to_string())
    .bind(&task.title)
    .bind(&task.description)
    .bind(task.status.as_str())
    .bind(task.priority.as_str())
    .bind(labels_json)
    .bind(task.default_agent.map(|a| a.as_str().to_string()))
    .bind(&task.default_model)
    .bind(&task.base_branch)
    .bind(task.latest_job_id.map(|u| u.to_string()))
    .bind(task.created_by.map(|u| u.to_string()))
    .bind(&task.created_by_name)
    .bind(task.created_at.to_rfc3339())
    .bind(task.updated_at.to_rfc3339())
    .execute(pool)
    .await
    .map_err(|e| BurlError::Store(format!("postgres create_project_task failed: {e}")))?;
    let _ = pg_touch_project(pool, task.project_id).await;
    Ok(())
}

pub async fn pg_get_project_task(pool: &PgPool, id: Uuid) -> Result<Option<ProjectTask>> {
    let row = sqlx::query(
        r#"
        SELECT id, project_id, title, description, status, priority, labels_json,
               default_agent, default_model, base_branch, latest_job_id,
               created_by, created_by_name, created_at, updated_at
        FROM project_tasks
        WHERE id = $1
        "#,
    )
    .bind(id.to_string())
    .fetch_optional(pool)
    .await
    .map_err(|e| BurlError::Store(format!("postgres get_project_task failed: {e}")))?;
    row.map(pg_row_to_task).transpose()
}

pub async fn pg_list_project_tasks(
    pool: &PgPool,
    project_id: Uuid,
) -> Result<Vec<ProjectTask>> {
    let rows = sqlx::query(
        r#"
        SELECT id, project_id, title, description, status, priority, labels_json,
               default_agent, default_model, base_branch, latest_job_id,
               created_by, created_by_name, created_at, updated_at
        FROM project_tasks
        WHERE project_id = $1
        ORDER BY updated_at DESC, created_at DESC
        "#,
    )
    .bind(project_id.to_string())
    .fetch_all(pool)
    .await
    .map_err(|e| BurlError::Store(format!("postgres list_project_tasks failed: {e}")))?;
    rows.into_iter().map(pg_row_to_task).collect()
}

pub async fn pg_list_all_project_tasks(pool: &PgPool) -> Result<Vec<ProjectTask>> {
    let rows = sqlx::query(
        r#"
        SELECT id, project_id, title, description, status, priority, labels_json,
               default_agent, default_model, base_branch, latest_job_id,
               created_by, created_by_name, created_at, updated_at
        FROM project_tasks
        ORDER BY updated_at DESC, created_at DESC
        "#,
    )
    .fetch_all(pool)
    .await
    .map_err(|e| BurlError::Store(format!("postgres list_all_project_tasks failed: {e}")))?;
    rows.into_iter().map(pg_row_to_task).collect()
}

pub async fn pg_update_project_task(
    pool: &PgPool,
    task: &ProjectTask,
) -> Result<Option<ProjectTask>> {
    let labels_json = serde_json::to_string(&task.labels)
        .map_err(|e| BurlError::Store(format!("serialize task labels failed: {e}")))?;
    let res = sqlx::query(
        r#"
        UPDATE project_tasks
        SET title = $2, description = $3, status = $4, priority = $5, labels_json = $6,
            default_agent = $7, default_model = $8, base_branch = $9,
            latest_job_id = $10, updated_at = $11
        WHERE id = $1
        "#,
    )
    .bind(task.id.to_string())
    .bind(&task.title)
    .bind(&task.description)
    .bind(task.status.as_str())
    .bind(task.priority.as_str())
    .bind(labels_json)
    .bind(task.default_agent.map(|a| a.as_str().to_string()))
    .bind(&task.default_model)
    .bind(&task.base_branch)
    .bind(task.latest_job_id.map(|u| u.to_string()))
    .bind(task.updated_at.to_rfc3339())
    .execute(pool)
    .await
    .map_err(|e| BurlError::Store(format!("postgres update_project_task failed: {e}")))?;
    if res.rows_affected() == 0 {
        return Ok(None);
    }
    let _ = pg_touch_project(pool, task.project_id).await;
    pg_get_project_task(pool, task.id).await
}

pub async fn pg_delete_project_task(pool: &PgPool, id: Uuid) -> Result<bool> {
    let id_str = id.to_string();
    let mut tx = pool
        .begin()
        .await
        .map_err(|e| BurlError::Store(format!("postgres delete_project_task begin failed: {e}")))?;
    sqlx::query("UPDATE jobs SET task_id = NULL WHERE task_id = $1")
        .bind(&id_str)
        .execute(&mut *tx)
        .await
        .map_err(|e| BurlError::Store(format!("postgres unlink task jobs failed: {e}")))?;
    let res = sqlx::query("DELETE FROM project_tasks WHERE id = $1")
        .bind(&id_str)
        .execute(&mut *tx)
        .await
        .map_err(|e| BurlError::Store(format!("postgres delete_project_task failed: {e}")))?;
    tx.commit()
        .await
        .map_err(|e| BurlError::Store(format!("postgres delete_project_task commit failed: {e}")))?;
    Ok(res.rows_affected() > 0)
}

// ---------------------------------------------------------------------------
// Row Mappers
// ---------------------------------------------------------------------------

fn parse_dt(raw: &str) -> Result<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(raw)
        .map(|d| d.with_timezone(&Utc))
        .map_err(|e| BurlError::Store(format!("invalid rfc3339 timestamp '{raw}': {e}")))
}

fn parse_opt_uuid(raw: Option<String>) -> Option<Uuid> {
    raw.and_then(|s| Uuid::parse_str(s.trim()).ok())
}

fn parse_labels(raw: &str) -> Vec<String> {
    serde_json::from_str::<Vec<String>>(raw).unwrap_or_default()
}

fn parse_opt_agent(raw: Option<String>) -> Option<AgentKind> {
    raw.and_then(|s| AgentKind::from_str(s.trim()).ok())
}

fn sqlite_row_to_project(row: sqlx::sqlite::SqliteRow) -> Result<Project> {
    let id_str: String = row.get("id");
    let source_str: String = row.get("source_kind");
    let vis_str: String = row.get("visibility");
    let created_str: String = row.get("created_at");
    let updated_str: String = row.get("updated_at");
    Ok(Project {
        id: Uuid::parse_str(&id_str)
            .map_err(|e| BurlError::Store(format!("invalid project uuid: {e}")))?,
        slug: row.get("slug"),
        name: row.get("name"),
        description: row.get("description"),
        source_kind: ProjectSourceKind::from_str(&source_str).unwrap_or_default(),
        repo_url: row.get("repo_url"),
        default_branch: row.get("default_branch"),
        workspace_path: row.get("workspace_path"),
        visibility: JobVisibility::from_str(&vis_str).unwrap_or_default(),
        created_by: parse_opt_uuid(row.get("created_by")),
        created_by_name: row.get("created_by_name"),
        created_at: parse_dt(&created_str)?,
        updated_at: parse_dt(&updated_str)?,
    })
}

fn pg_row_to_project(row: sqlx::postgres::PgRow) -> Result<Project> {
    let id_str: String = row.get("id");
    let source_str: String = row.get("source_kind");
    let vis_str: String = row.get("visibility");
    let created_str: String = row.get("created_at");
    let updated_str: String = row.get("updated_at");
    Ok(Project {
        id: Uuid::parse_str(&id_str)
            .map_err(|e| BurlError::Store(format!("invalid project uuid: {e}")))?,
        slug: row.get("slug"),
        name: row.get("name"),
        description: row.get("description"),
        source_kind: ProjectSourceKind::from_str(&source_str).unwrap_or_default(),
        repo_url: row.get("repo_url"),
        default_branch: row.get("default_branch"),
        workspace_path: row.get("workspace_path"),
        visibility: JobVisibility::from_str(&vis_str).unwrap_or_default(),
        created_by: parse_opt_uuid(row.get("created_by")),
        created_by_name: row.get("created_by_name"),
        created_at: parse_dt(&created_str)?,
        updated_at: parse_dt(&updated_str)?,
    })
}

fn sqlite_row_to_task(row: sqlx::sqlite::SqliteRow) -> Result<ProjectTask> {
    let id_str: String = row.get("id");
    let proj_str: String = row.get("project_id");
    let status_str: String = row.get("status");
    let prio_str: String = row.get("priority");
    let labels_json: String = row.get("labels_json");
    let created_str: String = row.get("created_at");
    let updated_str: String = row.get("updated_at");
    Ok(ProjectTask {
        id: Uuid::parse_str(&id_str)
            .map_err(|e| BurlError::Store(format!("invalid task uuid: {e}")))?,
        project_id: Uuid::parse_str(&proj_str)
            .map_err(|e| BurlError::Store(format!("invalid task project_id uuid: {e}")))?,
        title: row.get("title"),
        description: row.get("description"),
        status: ProjectTaskStatus::from_str(&status_str).unwrap_or_default(),
        priority: ProjectTaskPriority::from_str(&prio_str).unwrap_or_default(),
        labels: parse_labels(&labels_json),
        default_agent: parse_opt_agent(row.get("default_agent")),
        default_model: row.get("default_model"),
        base_branch: row.get("base_branch"),
        latest_job_id: parse_opt_uuid(row.get("latest_job_id")),
        created_by: parse_opt_uuid(row.get("created_by")),
        created_by_name: row.get("created_by_name"),
        created_at: parse_dt(&created_str)?,
        updated_at: parse_dt(&updated_str)?,
    })
}

fn pg_row_to_task(row: sqlx::postgres::PgRow) -> Result<ProjectTask> {
    let id_str: String = row.get("id");
    let proj_str: String = row.get("project_id");
    let status_str: String = row.get("status");
    let prio_str: String = row.get("priority");
    let labels_json: String = row.get("labels_json");
    let created_str: String = row.get("created_at");
    let updated_str: String = row.get("updated_at");
    Ok(ProjectTask {
        id: Uuid::parse_str(&id_str)
            .map_err(|e| BurlError::Store(format!("invalid task uuid: {e}")))?,
        project_id: Uuid::parse_str(&proj_str)
            .map_err(|e| BurlError::Store(format!("invalid task project_id uuid: {e}")))?,
        title: row.get("title"),
        description: row.get("description"),
        status: ProjectTaskStatus::from_str(&status_str).unwrap_or_default(),
        priority: ProjectTaskPriority::from_str(&prio_str).unwrap_or_default(),
        labels: parse_labels(&labels_json),
        default_agent: parse_opt_agent(row.get("default_agent")),
        default_model: row.get("default_model"),
        base_branch: row.get("base_branch"),
        latest_job_id: parse_opt_uuid(row.get("latest_job_id")),
        created_by: parse_opt_uuid(row.get("created_by")),
        created_by_name: row.get("created_by_name"),
        created_at: parse_dt(&created_str)?,
        updated_at: parse_dt(&updated_str)?,
    })
}
