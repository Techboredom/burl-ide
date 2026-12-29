use crate::{parse_dt, parse_uuid};
use burl_core::{
    AgentKind, ApiTokenPublic, BurlError, ControlPlaneAuditEvent, JobVisibility,
    NewControlPlaneAuditEvent, Result, Role, SessionRecord, User, UserJobTemplate,
};
use chrono::{DateTime, Utc};
use sqlx::{PgPool, Row, SqlitePool};
use std::str::FromStr;
use uuid::Uuid;

fn sanitize_username(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .to_ascii_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '@') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches('_');
    if trimmed.is_empty() {
        format!("user-{}", &Uuid::new_v4().to_string()[..8])
    } else {
        trimmed.chars().take(128).collect()
    }
}

fn sqlite_row_to_user(row: &sqlx::sqlite::SqliteRow) -> Result<User> {
    let id_str: String = row.get("id");
    let role_str: String = row.get("role");
    let created_str: String = row.get("created_at");
    let last_login_str: Option<String> = row.get("last_login_at");
    let disabled: i64 = row.get("disabled");
    let auth_source: String = row
        .try_get::<String, _>("auth_source")
        .unwrap_or_else(|_| "local".to_string());
    let ldap_dn: Option<String> = row.try_get("ldap_dn").ok().flatten();
    let has_password: bool = row
        .try_get::<Option<String>, _>("password_hash")
        .ok()
        .flatten()
        .is_some_and(|h| !h.trim().is_empty());
    Ok(User {
        id: parse_uuid(&id_str, "user")?,
        username: row.get("username"),
        display_name: row.get("display_name"),
        email: row.get("email"),
        avatar_url: row.get("avatar_url"),
        role: Role::from_str(&role_str).map_err(BurlError::Store)?,
        auth_source,
        oidc_subject: row.get("oidc_subject"),
        oidc_issuer: row.get("oidc_issuer"),
        ldap_dn,
        has_password,
        disabled: disabled != 0,
        created_at: parse_dt(&created_str)?,
        last_login_at: last_login_str.as_deref().map(parse_dt).transpose()?,
    })
}

fn pg_row_to_user(row: &sqlx::postgres::PgRow) -> Result<User> {
    let id_str: String = row.get("id");
    let role_str: String = row.get("role");
    let created_str: String = row.get("created_at");
    let last_login_str: Option<String> = row.get("last_login_at");
    let auth_source: String = row
        .try_get::<String, _>("auth_source")
        .unwrap_or_else(|_| "local".to_string());
    let ldap_dn: Option<String> = row.try_get("ldap_dn").ok().flatten();
    let has_password: bool = row
        .try_get::<Option<String>, _>("password_hash")
        .ok()
        .flatten()
        .is_some_and(|h| !h.trim().is_empty());
    Ok(User {
        id: parse_uuid(&id_str, "user")?,
        username: row.get("username"),
        display_name: row.get("display_name"),
        email: row.get("email"),
        avatar_url: row.get("avatar_url"),
        role: Role::from_str(&role_str).map_err(BurlError::Store)?,
        auth_source,
        oidc_subject: row.get("oidc_subject"),
        oidc_issuer: row.get("oidc_issuer"),
        ldap_dn,
        has_password,
        disabled: row.get("disabled"),
        created_at: parse_dt(&created_str)?,
        last_login_at: last_login_str.as_deref().map(parse_dt).transpose()?,
    })
}

fn sqlite_row_to_api_token(row: &sqlx::sqlite::SqliteRow) -> Result<ApiTokenPublic> {
    let id_str: String = row.get("id");
    let user_id_str: String = row.get("user_id");
    let scopes_json: String = row.get("scopes_json");
    let created_str: String = row.get("created_at");
    let expires_str: Option<String> = row.get("expires_at");
    let last_used_str: Option<String> = row.get("last_used_at");
    let revoked_str: Option<String> = row.get("revoked_at");
    let scopes: Vec<String> = serde_json::from_str(&scopes_json).unwrap_or_default();
    Ok(ApiTokenPublic {
        id: parse_uuid(&id_str, "api_token")?,
        user_id: parse_uuid(&user_id_str, "api_token.user_id")?,
        name: row.get("name"),
        token_prefix: row.get("token_prefix"),
        scopes,
        created_at: parse_dt(&created_str)?,
        expires_at: expires_str.as_deref().map(parse_dt).transpose()?,
        last_used_at: last_used_str.as_deref().map(parse_dt).transpose()?,
        revoked_at: revoked_str.as_deref().map(parse_dt).transpose()?,
    })
}

fn pg_row_to_api_token(row: &sqlx::postgres::PgRow) -> Result<ApiTokenPublic> {
    let id_str: String = row.get("id");
    let user_id_str: String = row.get("user_id");
    let scopes_json: String = row.get("scopes_json");
    let created_str: String = row.get("created_at");
    let expires_str: Option<String> = row.get("expires_at");
    let last_used_str: Option<String> = row.get("last_used_at");
    let revoked_str: Option<String> = row.get("revoked_at");
    let scopes: Vec<String> = serde_json::from_str(&scopes_json).unwrap_or_default();
    Ok(ApiTokenPublic {
        id: parse_uuid(&id_str, "api_token")?,
        user_id: parse_uuid(&user_id_str, "api_token.user_id")?,
        name: row.get("name"),
        token_prefix: row.get("token_prefix"),
        scopes,
        created_at: parse_dt(&created_str)?,
        expires_at: expires_str.as_deref().map(parse_dt).transpose()?,
        last_used_at: last_used_str.as_deref().map(parse_dt).transpose()?,
        revoked_at: revoked_str.as_deref().map(parse_dt).transpose()?,
    })
}

fn sqlite_row_to_audit_event(row: &sqlx::sqlite::SqliteRow) -> Result<ControlPlaneAuditEvent> {
    let id_str: String = row.get("id");
    let ts_str: String = row.get("ts");
    let actor_id_str: Option<String> = row.get("actor_id");
    let actor_role_str: Option<String> = row.get("actor_role");
    let metadata_json: String = row.get("metadata_json");
    Ok(ControlPlaneAuditEvent {
        id: parse_uuid(&id_str, "audit_event")?,
        ts: parse_dt(&ts_str)?,
        actor_id: actor_id_str
            .as_deref()
            .map(|s| parse_uuid(s, "audit_event.actor_id"))
            .transpose()?,
        actor_name: row.get("actor_name"),
        actor_role: actor_role_str
            .as_deref()
            .and_then(|s| Role::from_str(s).ok()),
        action: row.get("action"),
        target_type: row.get("target_type"),
        target_id: row.get("target_id"),
        summary: row.get("summary"),
        metadata: serde_json::from_str(&metadata_json).unwrap_or(serde_json::Value::Null),
        ip_address: row.get("ip_address"),
    })
}

fn pg_row_to_audit_event(row: &sqlx::postgres::PgRow) -> Result<ControlPlaneAuditEvent> {
    let id_str: String = row.get("id");
    let ts_str: String = row.get("ts");
    let actor_id_str: Option<String> = row.get("actor_id");
    let actor_role_str: Option<String> = row.get("actor_role");
    let metadata_json: String = row.get("metadata_json");
    Ok(ControlPlaneAuditEvent {
        id: parse_uuid(&id_str, "audit_event")?,
        ts: parse_dt(&ts_str)?,
        actor_id: actor_id_str
            .as_deref()
            .map(|s| parse_uuid(s, "audit_event.actor_id"))
            .transpose()?,
        actor_name: row.get("actor_name"),
        actor_role: actor_role_str
            .as_deref()
            .and_then(|s| Role::from_str(s).ok()),
        action: row.get("action"),
        target_type: row.get("target_type"),
        target_id: row.get("target_id"),
        summary: row.get("summary"),
        metadata: serde_json::from_str(&metadata_json).unwrap_or(serde_json::Value::Null),
        ip_address: row.get("ip_address"),
    })
}

fn sqlite_row_to_template(row: &sqlx::sqlite::SqliteRow) -> Result<UserJobTemplate> {
    let user_id_str: String = row.get("user_id");
    let agent_str: String = row.get("agent");
    let visibility_str: String = row.get("visibility");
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
    let created_str: String = row.get("created_at");
    let updated_str: String = row.get("updated_at");
    Ok(UserJobTemplate {
        id: row.get("id"),
        user_id: parse_uuid(&user_id_str, "user_template.user_id")?,
        name: row.get("name"),
        description: row.get("description"),
        agent: AgentKind::from_str(&agent_str).map_err(BurlError::Store)?,
        prompt: row.get("prompt"),
        model: row.get("model"),
        require_approval: require_approval != 0,
        max_turns: max_turns.and_then(|v| u32::try_from(v).ok()),
        max_cost_usd: row.get("max_cost_usd"),
        thinking_token_budget: thinking_token_budget.and_then(|v| u32::try_from(v).ok()),
        orchestrator_model,
        orchestrator_thinking_token_budget: orchestrator_thinking_token_budget
            .and_then(|v| u32::try_from(v).ok()),
        system_prompt,
        system_prompt_replace: system_prompt_replace != 0,
        auto_spawn_jobs: auto_spawn_jobs != 0,
        auto_spawn_max_depth: auto_spawn_max_depth.and_then(|v| u32::try_from(v).ok()),
        auto_spawn_max_children: auto_spawn_max_children.and_then(|v| u32::try_from(v).ok()),
        visibility: JobVisibility::from_str(&visibility_str).unwrap_or_default(),
        created_at: parse_dt(&created_str)?,
        updated_at: parse_dt(&updated_str)?,
    })
}

fn pg_row_to_template(row: &sqlx::postgres::PgRow) -> Result<UserJobTemplate> {
    let user_id_str: String = row.get("user_id");
    let agent_str: String = row.get("agent");
    let visibility_str: String = row.get("visibility");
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
    let created_str: String = row.get("created_at");
    let updated_str: String = row.get("updated_at");
    Ok(UserJobTemplate {
        id: row.get("id"),
        user_id: parse_uuid(&user_id_str, "user_template.user_id")?,
        name: row.get("name"),
        description: row.get("description"),
        agent: AgentKind::from_str(&agent_str).map_err(BurlError::Store)?,
        prompt: row.get("prompt"),
        model: row.get("model"),
        require_approval,
        max_turns: max_turns.and_then(|v| u32::try_from(v).ok()),
        max_cost_usd: row.get("max_cost_usd"),
        thinking_token_budget: thinking_token_budget.and_then(|v| u32::try_from(v).ok()),
        orchestrator_model,
        orchestrator_thinking_token_budget: orchestrator_thinking_token_budget
            .and_then(|v| u32::try_from(v).ok()),
        system_prompt,
        system_prompt_replace,
        auto_spawn_jobs,
        auto_spawn_max_depth: auto_spawn_max_depth.and_then(|v| u32::try_from(v).ok()),
        auto_spawn_max_children: auto_spawn_max_children.and_then(|v| u32::try_from(v).ok()),
        visibility: JobVisibility::from_str(&visibility_str).unwrap_or_default(),
        created_at: parse_dt(&created_str)?,
        updated_at: parse_dt(&updated_str)?,
    })
}

// ---------------------------------------------------------------------------
// SQLite implementations
// ---------------------------------------------------------------------------

pub async fn sqlite_create_user(pool: &SqlitePool, user: &User) -> Result<()> {
    sqlite_create_user_with_password(pool, user, None).await
}

pub async fn sqlite_create_user_with_password(
    pool: &SqlitePool,
    user: &User,
    password_hash: Option<&str>,
) -> Result<()> {
    let auth_source = if user.auth_source.trim().is_empty() {
        "local"
    } else {
        user.auth_source.as_str()
    };
    sqlx::query(
        r#"
        INSERT INTO users (
            id, username, display_name, email, avatar_url, role,
            auth_source, oidc_subject, oidc_issuer, ldap_dn, password_hash,
            disabled, created_at, last_login_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
        "#,
    )
    .bind(user.id.to_string())
    .bind(&user.username)
    .bind(&user.display_name)
    .bind(&user.email)
    .bind(&user.avatar_url)
    .bind(user.role.as_str())
    .bind(auth_source)
    .bind(&user.oidc_subject)
    .bind(&user.oidc_issuer)
    .bind(&user.ldap_dn)
    .bind(password_hash)
    .bind(if user.disabled { 1_i64 } else { 0_i64 })
    .bind(user.created_at.to_rfc3339())
    .bind(user.last_login_at.map(|t| t.to_rfc3339()))
    .execute(pool)
    .await
    .map_err(|e| BurlError::Store(format!("sqlite create_user failed: {e}")))?;
    Ok(())
}

pub async fn sqlite_get_user_credentials(
    pool: &SqlitePool,
    identifier: &str,
) -> Result<Option<(User, Option<String>)>> {
    let needle = identifier.trim();
    if needle.is_empty() {
        return Ok(None);
    }
    let row = sqlx::query(
        "SELECT * FROM users WHERE lower(username) = lower(?1) OR (email IS NOT NULL AND lower(email) = lower(?1)) LIMIT 1",
    )
    .bind(needle)
    .fetch_optional(pool)
    .await
    .map_err(|e| BurlError::Store(format!("sqlite get_user_credentials failed: {e}")))?;
    let Some(row) = row else {
        return Ok(None);
    };
    let password_hash: Option<String> = row.try_get("password_hash").ok().flatten();
    let user = sqlite_row_to_user(&row)?;
    Ok(Some((user, password_hash)))
}

pub async fn sqlite_set_user_password_hash(
    pool: &SqlitePool,
    id: Uuid,
    password_hash: Option<&str>,
) -> Result<User> {
    sqlx::query("UPDATE users SET password_hash = ?2 WHERE id = ?1")
        .bind(id.to_string())
        .bind(password_hash)
        .execute(pool)
        .await
        .map_err(|e| BurlError::Store(format!("sqlite set_user_password_hash failed: {e}")))?;
    sqlite_get_user(pool, id)
        .await?
        .ok_or_else(|| BurlError::NotFound(format!("user '{id}' not found")))
}

pub async fn sqlite_touch_user_last_login(pool: &SqlitePool, id: Uuid) -> Result<()> {
    sqlx::query("UPDATE users SET last_login_at = ?2 WHERE id = ?1")
        .bind(id.to_string())
        .bind(Utc::now().to_rfc3339())
        .execute(pool)
        .await
        .map_err(|e| BurlError::Store(format!("sqlite touch_user_last_login failed: {e}")))?;
    Ok(())
}

pub async fn sqlite_delete_user(pool: &SqlitePool, id: Uuid) -> Result<bool> {
    let res = sqlx::query("DELETE FROM users WHERE id = ?1")
        .bind(id.to_string())
        .execute(pool)
        .await
        .map_err(|e| BurlError::Store(format!("sqlite delete_user failed: {e}")))?;
    Ok(res.rows_affected() > 0)
}

pub async fn sqlite_has_password_users(pool: &SqlitePool) -> Result<bool> {
    let row = sqlx::query(
        "SELECT 1 FROM users WHERE password_hash IS NOT NULL AND password_hash != '' AND disabled = 0 LIMIT 1",
    )
    .fetch_optional(pool)
    .await
    .map_err(|e| BurlError::Store(format!("sqlite has_password_users failed: {e}")))?;
    Ok(row.is_some())
}

pub async fn sqlite_get_user(pool: &SqlitePool, id: Uuid) -> Result<Option<User>> {
    let row = sqlx::query("SELECT * FROM users WHERE id = ?1")
        .bind(id.to_string())
        .fetch_optional(pool)
        .await
        .map_err(|e| BurlError::Store(format!("sqlite get_user failed: {e}")))?;
    row.as_ref().map(sqlite_row_to_user).transpose()
}

pub async fn sqlite_get_user_by_username(
    pool: &SqlitePool,
    username: &str,
) -> Result<Option<User>> {
    let row = sqlx::query("SELECT * FROM users WHERE lower(username) = lower(?1)")
        .bind(username.trim())
        .fetch_optional(pool)
        .await
        .map_err(|e| BurlError::Store(format!("sqlite get_user_by_username failed: {e}")))?;
    row.as_ref().map(sqlite_row_to_user).transpose()
}

#[allow(dead_code)]
pub async fn sqlite_get_user_by_oidc(
    pool: &SqlitePool,
    issuer: &str,
    subject: &str,
) -> Result<Option<User>> {
    let row = sqlx::query("SELECT * FROM users WHERE oidc_issuer = ?1 AND oidc_subject = ?2")
        .bind(issuer)
        .bind(subject)
        .fetch_optional(pool)
        .await
        .map_err(|e| BurlError::Store(format!("sqlite get_user_by_oidc failed: {e}")))?;
    row.as_ref().map(sqlite_row_to_user).transpose()
}

pub async fn sqlite_list_users(pool: &SqlitePool) -> Result<Vec<User>> {
    let rows = sqlx::query("SELECT * FROM users ORDER BY created_at ASC")
        .fetch_all(pool)
        .await
        .map_err(|e| BurlError::Store(format!("sqlite list_users failed: {e}")))?;
    rows.iter().map(sqlite_row_to_user).collect()
}

pub async fn sqlite_update_user_role_and_status(
    pool: &SqlitePool,
    id: Uuid,
    role: Option<Role>,
    disabled: Option<bool>,
) -> Result<User> {
    let Some(existing) = sqlite_get_user(pool, id).await? else {
        return Err(BurlError::InvalidRequest(format!("user '{id}' not found")));
    };
    let next_role = role.unwrap_or(existing.role);
    let next_disabled = disabled.unwrap_or(existing.disabled);
    sqlx::query("UPDATE users SET role = ?2, disabled = ?3 WHERE id = ?1")
        .bind(id.to_string())
        .bind(next_role.as_str())
        .bind(if next_disabled { 1_i64 } else { 0_i64 })
        .execute(pool)
        .await
        .map_err(|e| BurlError::Store(format!("sqlite update_user failed: {e}")))?;

    sqlite_get_user(pool, id)
        .await?
        .ok_or_else(|| BurlError::InvalidRequest(format!("user '{id}' not found")))
}

#[allow(clippy::too_many_arguments)]
pub async fn sqlite_upsert_oidc_user(
    pool: &SqlitePool,
    issuer: &str,
    subject: &str,
    preferred_username: &str,
    display_name: &str,
    email: Option<&str>,
    avatar_url: Option<&str>,
    mapped_role: Option<Role>,
    default_role: Role,
) -> Result<User> {
    let now = Utc::now();
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|e| BurlError::Store(format!("begin sqlite upsert_oidc_user failed: {e}")))?;

    let existing_row =
        sqlx::query("SELECT * FROM users WHERE oidc_issuer = ?1 AND oidc_subject = ?2")
            .bind(issuer)
            .bind(subject)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|e| BurlError::Store(format!("sqlite lookup oidc user failed: {e}")))?;

    if let Some(row) = existing_row {
        let existing = sqlite_row_to_user(&row)?;
        let next_role = mapped_role.unwrap_or(existing.role);
        sqlx::query(
            r#"
            UPDATE users
            SET display_name = ?2,
                email = COALESCE(?3, email),
                avatar_url = COALESCE(?4, avatar_url),
                role = ?5,
                last_login_at = ?6
            WHERE id = ?1
            "#,
        )
        .bind(existing.id.to_string())
        .bind(display_name)
        .bind(email)
        .bind(avatar_url)
        .bind(next_role.as_str())
        .bind(now.to_rfc3339())
        .execute(&mut *tx)
        .await
        .map_err(|e| BurlError::Store(format!("sqlite update oidc user failed: {e}")))?;

        let updated_row = sqlx::query("SELECT * FROM users WHERE id = ?1")
            .bind(existing.id.to_string())
            .fetch_optional(&mut *tx)
            .await
            .map_err(|e| BurlError::Store(format!("sqlite refetch oidc user failed: {e}")))?
            .ok_or_else(|| BurlError::Store("updated oidc user disappeared".into()))?;
        let user = sqlite_row_to_user(&updated_row)?;
        tx.commit()
            .await
            .map_err(|e| BurlError::Store(format!("commit sqlite upsert_oidc_user failed: {e}")))?;
        return Ok(user);
    }

    let mut username = sanitize_username(preferred_username);
    let name_taken = sqlx::query("SELECT id FROM users WHERE lower(username) = lower(?1)")
        .bind(&username)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| BurlError::Store(format!("sqlite check oidc username failed: {e}")))?
        .is_some();
    if name_taken {
        username = format!("{username}-{}", &Uuid::new_v4().to_string()[..6]);
    }
    let user = User {
        id: Uuid::new_v4(),
        username,
        display_name: if display_name.trim().is_empty() {
            preferred_username.to_string()
        } else {
            display_name.trim().to_string()
        },
        email: email.map(|s| s.to_string()),
        avatar_url: avatar_url.map(|s| s.to_string()),
        role: mapped_role.unwrap_or(default_role),
        auth_source: "oidc".to_string(),
        oidc_subject: Some(subject.to_string()),
        oidc_issuer: Some(issuer.to_string()),
        ldap_dn: None,
        has_password: false,
        disabled: false,
        created_at: now,
        last_login_at: Some(now),
    };
    sqlx::query(
        r#"
        INSERT INTO users (
            id, username, display_name, email, avatar_url, role,
            auth_source, oidc_subject, oidc_issuer, disabled, created_at, last_login_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
        "#,
    )
    .bind(user.id.to_string())
    .bind(&user.username)
    .bind(&user.display_name)
    .bind(&user.email)
    .bind(&user.avatar_url)
    .bind(user.role.as_str())
    .bind(&user.auth_source)
    .bind(&user.oidc_subject)
    .bind(&user.oidc_issuer)
    .bind(if user.disabled { 1i64 } else { 0i64 })
    .bind(user.created_at.to_rfc3339())
    .bind(user.last_login_at.map(|t| t.to_rfc3339()))
    .execute(&mut *tx)
    .await
    .map_err(|e| BurlError::Store(format!("sqlite insert oidc user failed: {e}")))?;

    tx.commit()
        .await
        .map_err(|e| BurlError::Store(format!("commit sqlite upsert_oidc_user failed: {e}")))?;
    Ok(user)
}

#[allow(clippy::too_many_arguments)]
pub async fn sqlite_upsert_ldap_user(
    pool: &SqlitePool,
    ldap_dn: &str,
    preferred_username: &str,
    display_name: &str,
    email: Option<&str>,
    mapped_role: Option<Role>,
    default_role: Role,
) -> Result<User> {
    let now = Utc::now();
    let dn_clean = ldap_dn.trim();
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|e| BurlError::Store(format!("begin sqlite upsert_ldap_user failed: {e}")))?;

    let existing_row = sqlx::query("SELECT * FROM users WHERE lower(ldap_dn) = lower(?1)")
        .bind(dn_clean)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| BurlError::Store(format!("sqlite lookup ldap user failed: {e}")))?;

    if let Some(row) = existing_row {
        let existing = sqlite_row_to_user(&row)?;
        let next_role = mapped_role.unwrap_or(existing.role);
        let next_display = if display_name.trim().is_empty() {
            existing.display_name.clone()
        } else {
            display_name.trim().to_string()
        };
        sqlx::query(
            r#"
            UPDATE users
            SET display_name = ?2,
                email = COALESCE(?3, email),
                role = ?4,
                ldap_dn = ?5,
                last_login_at = ?6
            WHERE id = ?1
            "#,
        )
        .bind(existing.id.to_string())
        .bind(&next_display)
        .bind(email)
        .bind(next_role.as_str())
        .bind(dn_clean)
        .bind(now.to_rfc3339())
        .execute(&mut *tx)
        .await
        .map_err(|e| BurlError::Store(format!("sqlite update ldap user failed: {e}")))?;

        let updated_row = sqlx::query("SELECT * FROM users WHERE id = ?1")
            .bind(existing.id.to_string())
            .fetch_optional(&mut *tx)
            .await
            .map_err(|e| BurlError::Store(format!("sqlite refetch ldap user failed: {e}")))?
            .ok_or_else(|| BurlError::Store("updated ldap user disappeared".into()))?;
        let user = sqlite_row_to_user(&updated_row)?;
        tx.commit()
            .await
            .map_err(|e| BurlError::Store(format!("commit sqlite upsert_ldap_user failed: {e}")))?;
        return Ok(user);
    }

    let mut username = sanitize_username(preferred_username);
    let name_taken = sqlx::query("SELECT id FROM users WHERE lower(username) = lower(?1)")
        .bind(&username)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| BurlError::Store(format!("sqlite check ldap username failed: {e}")))?
        .is_some();
    if name_taken {
        username = format!("{username}-{}", &Uuid::new_v4().to_string()[..6]);
    }

    let user = User {
        id: Uuid::new_v4(),
        username,
        display_name: if display_name.trim().is_empty() {
            preferred_username.to_string()
        } else {
            display_name.trim().to_string()
        },
        email: email.map(|s| s.to_string()),
        avatar_url: None,
        role: mapped_role.unwrap_or(default_role),
        auth_source: "ldap".to_string(),
        oidc_subject: None,
        oidc_issuer: None,
        ldap_dn: Some(dn_clean.to_string()),
        has_password: false,
        disabled: false,
        created_at: now,
        last_login_at: Some(now),
    };
    sqlx::query(
        r#"
        INSERT INTO users (
            id, username, display_name, email, avatar_url, role,
            auth_source, ldap_dn, disabled, created_at, last_login_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
        "#,
    )
    .bind(user.id.to_string())
    .bind(&user.username)
    .bind(&user.display_name)
    .bind(&user.email)
    .bind(&user.avatar_url)
    .bind(user.role.as_str())
    .bind(&user.auth_source)
    .bind(&user.ldap_dn)
    .bind(0_i64)
    .bind(user.created_at.to_rfc3339())
    .bind(user.last_login_at.map(|t| t.to_rfc3339()))
    .execute(&mut *tx)
    .await
    .map_err(|e| BurlError::Store(format!("sqlite insert ldap user failed: {e}")))?;

    tx.commit()
        .await
        .map_err(|e| BurlError::Store(format!("commit sqlite upsert_ldap_user failed: {e}")))?;
    Ok(user)
}

pub async fn sqlite_ensure_local_user(
    pool: &SqlitePool,
    username: &str,
    display_name: &str,
    email: Option<&str>,
    default_role: Role,
) -> Result<User> {
    let uname = sanitize_username(username);
    if let Some(existing) = sqlite_get_user_by_username(pool, &uname).await? {
        return Ok(existing);
    }
    let now = Utc::now();
    let user = User {
        id: Uuid::new_v4(),
        username: uname.clone(),
        display_name: if display_name.trim().is_empty() {
            uname.clone()
        } else {
            display_name.trim().to_string()
        },
        email: email.map(|s| s.to_string()),
        avatar_url: None,
        role: default_role,
        auth_source: "local".to_string(),
        oidc_subject: None,
        oidc_issuer: None,
        ldap_dn: None,
        has_password: false,
        disabled: false,
        created_at: now,
        last_login_at: Some(now),
    };
    match sqlite_create_user(pool, &user).await {
        Ok(()) => Ok(user),
        Err(_) => sqlite_get_user_by_username(pool, &uname)
            .await?
            .ok_or_else(|| BurlError::Store(format!("failed to ensure user '{uname}'"))),
    }
}

pub async fn sqlite_create_session(pool: &SqlitePool, session: &SessionRecord) -> Result<()> {
    sqlx::query(
        r#"
        INSERT INTO sessions (
            id, user_id, token_hash, created_at, expires_at, last_seen_at, user_agent, ip_address
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
        "#,
    )
    .bind(session.id.to_string())
    .bind(session.user_id.to_string())
    .bind(&session.token_hash)
    .bind(session.created_at.to_rfc3339())
    .bind(session.expires_at.to_rfc3339())
    .bind(session.last_seen_at.to_rfc3339())
    .bind(&session.user_agent)
    .bind(&session.ip_address)
    .execute(pool)
    .await
    .map_err(|e| BurlError::Store(format!("sqlite create_session failed: {e}")))?;
    Ok(())
}

pub async fn sqlite_resolve_session_by_hash(
    pool: &SqlitePool,
    token_hash: &str,
) -> Result<Option<(SessionRecord, User)>> {
    let row = sqlx::query(
        r#"
        SELECT
            s.id AS s_id, s.user_id AS s_user_id, s.token_hash AS s_token_hash,
            s.created_at AS s_created_at, s.expires_at AS s_expires_at,
            s.last_seen_at AS s_last_seen_at, s.user_agent AS s_user_agent, s.ip_address AS s_ip_address,
            u.id, u.username, u.display_name, u.email, u.avatar_url, u.role,
            u.auth_source, u.oidc_subject, u.oidc_issuer, u.ldap_dn, u.password_hash,
            u.disabled, u.created_at, u.last_login_at
        FROM sessions s
        JOIN users u ON u.id = s.user_id
        WHERE s.token_hash = ?1
        "#,
    )
    .bind(token_hash)
    .fetch_optional(pool)
    .await
    .map_err(|e| BurlError::Store(format!("sqlite resolve_session failed: {e}")))?;

    let Some(row) = row else {
        return Ok(None);
    };

    let s_id: String = row.get("s_id");
    let s_uid: String = row.get("s_user_id");
    let s_created: String = row.get("s_created_at");
    let s_expires: String = row.get("s_expires_at");
    let s_seen: String = row.get("s_last_seen_at");
    let expires_at = parse_dt(&s_expires)?;
    let now = Utc::now();
    if expires_at <= now {
        let _ = sqlite_delete_session_by_hash(pool, token_hash).await;
        return Ok(None);
    }

    let user = sqlite_row_to_user(&row)?;
    if user.disabled {
        return Ok(None);
    }

    let last_seen_at = parse_dt(&s_seen)?;
    if (now - last_seen_at).num_seconds() >= 60 {
        let _ = sqlx::query("UPDATE sessions SET last_seen_at = ?2 WHERE id = ?1")
            .bind(&s_id)
            .bind(now.to_rfc3339())
            .execute(pool)
            .await;
    }

    let session = SessionRecord {
        id: parse_uuid(&s_id, "session")?,
        user_id: parse_uuid(&s_uid, "session.user_id")?,
        token_hash: row.get("s_token_hash"),
        created_at: parse_dt(&s_created)?,
        expires_at,
        last_seen_at,
        user_agent: row.get("s_user_agent"),
        ip_address: row.get("s_ip_address"),
    };
    Ok(Some((session, user)))
}

pub async fn sqlite_delete_session_by_hash(pool: &SqlitePool, token_hash: &str) -> Result<bool> {
    let res = sqlx::query("DELETE FROM sessions WHERE token_hash = ?1")
        .bind(token_hash)
        .execute(pool)
        .await
        .map_err(|e| BurlError::Store(format!("sqlite delete_session failed: {e}")))?;
    Ok(res.rows_affected() > 0)
}

pub async fn sqlite_delete_user_sessions(pool: &SqlitePool, user_id: Uuid) -> Result<u64> {
    let res = sqlx::query("DELETE FROM sessions WHERE user_id = ?1")
        .bind(user_id.to_string())
        .execute(pool)
        .await
        .map_err(|e| BurlError::Store(format!("sqlite delete_user_sessions failed: {e}")))?;
    Ok(res.rows_affected())
}

pub async fn sqlite_prune_expired_sessions(pool: &SqlitePool, now: DateTime<Utc>) -> Result<u64> {
    let res = sqlx::query("DELETE FROM sessions WHERE expires_at <= ?1")
        .bind(now.to_rfc3339())
        .execute(pool)
        .await
        .map_err(|e| BurlError::Store(format!("sqlite prune_expired_sessions failed: {e}")))?;
    Ok(res.rows_affected())
}

#[allow(clippy::too_many_arguments)]
pub async fn sqlite_create_api_token(
    pool: &SqlitePool,
    id: Uuid,
    user_id: Uuid,
    name: &str,
    token_prefix: &str,
    token_hash: &str,
    scopes: &[String],
    expires_at: Option<DateTime<Utc>>,
) -> Result<ApiTokenPublic> {
    let now = Utc::now();
    let scopes_json = serde_json::to_string(scopes).unwrap_or_else(|_| "[]".into());
    sqlx::query(
        r#"
        INSERT INTO api_tokens (
            id, user_id, name, token_prefix, token_hash, scopes_json, created_at, expires_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
        "#,
    )
    .bind(id.to_string())
    .bind(user_id.to_string())
    .bind(name)
    .bind(token_prefix)
    .bind(token_hash)
    .bind(&scopes_json)
    .bind(now.to_rfc3339())
    .bind(expires_at.map(|t| t.to_rfc3339()))
    .execute(pool)
    .await
    .map_err(|e| BurlError::Store(format!("sqlite create_api_token failed: {e}")))?;

    Ok(ApiTokenPublic {
        id,
        user_id,
        name: name.to_string(),
        token_prefix: token_prefix.to_string(),
        scopes: scopes.to_vec(),
        created_at: now,
        expires_at,
        last_used_at: None,
        revoked_at: None,
    })
}

pub async fn sqlite_list_user_api_tokens(
    pool: &SqlitePool,
    user_id: Uuid,
) -> Result<Vec<ApiTokenPublic>> {
    let rows = sqlx::query("SELECT * FROM api_tokens WHERE user_id = ?1 ORDER BY created_at DESC")
        .bind(user_id.to_string())
        .fetch_all(pool)
        .await
        .map_err(|e| BurlError::Store(format!("sqlite list_user_api_tokens failed: {e}")))?;
    rows.iter().map(sqlite_row_to_api_token).collect()
}

pub async fn sqlite_resolve_api_token_by_hash(
    pool: &SqlitePool,
    token_hash: &str,
) -> Result<Option<(ApiTokenPublic, User)>> {
    let row = sqlx::query(
        r#"
        SELECT
            t.id AS t_id, t.user_id AS t_user_id, t.name AS t_name,
            t.token_prefix AS t_prefix, t.scopes_json AS t_scopes_json,
            t.created_at AS t_created_at, t.expires_at AS t_expires_at,
            t.last_used_at AS t_last_used_at, t.revoked_at AS t_revoked_at,
            u.id, u.username, u.display_name, u.email, u.avatar_url, u.role,
            u.auth_source, u.oidc_subject, u.oidc_issuer, u.ldap_dn, u.password_hash,
            u.disabled, u.created_at, u.last_login_at
        FROM api_tokens t
        JOIN users u ON u.id = t.user_id
        WHERE t.token_hash = ?1
        "#,
    )
    .bind(token_hash)
    .fetch_optional(pool)
    .await
    .map_err(|e| BurlError::Store(format!("sqlite resolve_api_token failed: {e}")))?;

    let Some(row) = row else {
        return Ok(None);
    };

    let revoked_str: Option<String> = row.get("t_revoked_at");
    if revoked_str.is_some() {
        return Ok(None);
    }
    let expires_str: Option<String> = row.get("t_expires_at");
    let expires_at = expires_str.as_deref().map(parse_dt).transpose()?;
    let now = Utc::now();
    if let Some(exp) = expires_at {
        if exp <= now {
            return Ok(None);
        }
    }
    let user = sqlite_row_to_user(&row)?;
    if user.disabled {
        return Ok(None);
    }

    let t_id: String = row.get("t_id");
    let t_uid: String = row.get("t_user_id");
    let scopes_json: String = row.get("t_scopes_json");
    let created_str: String = row.get("t_created_at");
    let last_used_str: Option<String> = row.get("t_last_used_at");
    let last_used_at = last_used_str.as_deref().map(parse_dt).transpose()?;

    if last_used_at.is_none_or(|prev| (now - prev).num_seconds() >= 60) {
        let _ = sqlx::query("UPDATE api_tokens SET last_used_at = ?2 WHERE id = ?1")
            .bind(&t_id)
            .bind(now.to_rfc3339())
            .execute(pool)
            .await;
    }

    let tok = ApiTokenPublic {
        id: parse_uuid(&t_id, "api_token")?,
        user_id: parse_uuid(&t_uid, "api_token.user_id")?,
        name: row.get("t_name"),
        token_prefix: row.get("t_prefix"),
        scopes: serde_json::from_str(&scopes_json).unwrap_or_default(),
        created_at: parse_dt(&created_str)?,
        expires_at,
        last_used_at,
        revoked_at: None,
    };
    Ok(Some((tok, user)))
}

pub async fn sqlite_revoke_api_token(
    pool: &SqlitePool,
    token_id: Uuid,
    owner_filter: Option<Uuid>,
) -> Result<bool> {
    let now = Utc::now().to_rfc3339();
    let res = if let Some(owner) = owner_filter {
        sqlx::query(
            "UPDATE api_tokens SET revoked_at = ?2 WHERE id = ?1 AND user_id = ?3 AND revoked_at IS NULL",
        )
        .bind(token_id.to_string())
        .bind(&now)
        .bind(owner.to_string())
        .execute(pool)
        .await
    } else {
        sqlx::query(
            "UPDATE api_tokens SET revoked_at = ?2 WHERE id = ?1 AND revoked_at IS NULL",
        )
        .bind(token_id.to_string())
        .bind(&now)
        .execute(pool)
        .await
    }
    .map_err(|e| BurlError::Store(format!("sqlite revoke_api_token failed: {e}")))?;
    Ok(res.rows_affected() > 0)
}

pub async fn sqlite_append_audit_event(
    pool: &SqlitePool,
    entry: NewControlPlaneAuditEvent,
) -> Result<ControlPlaneAuditEvent> {
    let ev = ControlPlaneAuditEvent {
        id: Uuid::new_v4(),
        ts: Utc::now(),
        actor_id: entry.actor_id,
        actor_name: entry.actor_name,
        actor_role: entry.actor_role,
        action: entry.action,
        target_type: entry.target_type,
        target_id: entry.target_id,
        summary: entry.summary,
        metadata: entry.metadata,
        ip_address: entry.ip_address,
    };
    let meta_json = serde_json::to_string(&ev.metadata).unwrap_or_else(|_| "{}".into());
    sqlx::query(
        r#"
        INSERT INTO audit_events (
            id, ts, actor_id, actor_name, actor_role, action,
            target_type, target_id, summary, metadata_json, ip_address
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
        "#,
    )
    .bind(ev.id.to_string())
    .bind(ev.ts.to_rfc3339())
    .bind(ev.actor_id.map(|u| u.to_string()))
    .bind(&ev.actor_name)
    .bind(ev.actor_role.map(|r| r.as_str()))
    .bind(&ev.action)
    .bind(&ev.target_type)
    .bind(&ev.target_id)
    .bind(&ev.summary)
    .bind(&meta_json)
    .bind(&ev.ip_address)
    .execute(pool)
    .await
    .map_err(|e| BurlError::Store(format!("sqlite append_audit_event failed: {e}")))?;
    Ok(ev)
}

pub async fn sqlite_list_audit_events(
    pool: &SqlitePool,
    action: Option<&str>,
    actor: Option<&str>,
    limit: i64,
) -> Result<Vec<ControlPlaneAuditEvent>> {
    let capped = limit.clamp(1, 2000);
    let mut qb: sqlx::QueryBuilder<sqlx::Sqlite> =
        sqlx::QueryBuilder::new("SELECT * FROM audit_events WHERE 1=1");
    if let Some(a) = action.map(str::trim).filter(|s| !s.is_empty()) {
        qb.push(" AND lower(action) LIKE ")
            .push_bind(format!("%{}%", a.to_ascii_lowercase()));
    }
    if let Some(ac) = actor.map(str::trim).filter(|s| !s.is_empty()) {
        qb.push(" AND lower(COALESCE(actor_name, '')) LIKE ")
            .push_bind(format!("%{}%", ac.to_ascii_lowercase()));
    }
    qb.push(" ORDER BY ts DESC LIMIT ").push_bind(capped);
    let rows = qb
        .build()
        .fetch_all(pool)
        .await
        .map_err(|e| BurlError::Store(format!("sqlite list_audit_events failed: {e}")))?;

    let mut out = Vec::with_capacity(rows.len());
    for r in &rows {
        out.push(sqlite_row_to_audit_event(r)?);
    }
    Ok(out)
}

pub async fn sqlite_list_user_templates(
    pool: &SqlitePool,
    user_id: Uuid,
) -> Result<Vec<UserJobTemplate>> {
    let rows =
        sqlx::query("SELECT * FROM user_templates WHERE user_id = ?1 ORDER BY updated_at DESC")
            .bind(user_id.to_string())
            .fetch_all(pool)
            .await
            .map_err(|e| BurlError::Store(format!("sqlite list_user_templates failed: {e}")))?;
    rows.iter().map(sqlite_row_to_template).collect()
}

pub async fn sqlite_upsert_user_template(
    pool: &SqlitePool,
    tpl: &UserJobTemplate,
) -> Result<UserJobTemplate> {
    sqlx::query(
        r#"
        INSERT INTO user_templates (
            id, user_id, name, description, agent, prompt, model,
            require_approval, max_turns, max_cost_usd, thinking_token_budget,
            orchestrator_model, orchestrator_thinking_token_budget,
            system_prompt, system_prompt_replace, auto_spawn_jobs, auto_spawn_max_depth, auto_spawn_max_children,
            visibility, created_at, updated_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21)
        ON CONFLICT(user_id, id) DO UPDATE SET
            name = excluded.name,
            description = excluded.description,
            agent = excluded.agent,
            prompt = excluded.prompt,
            model = excluded.model,
            require_approval = excluded.require_approval,
            max_turns = excluded.max_turns,
            max_cost_usd = excluded.max_cost_usd,
            thinking_token_budget = excluded.thinking_token_budget,
            orchestrator_model = excluded.orchestrator_model,
            orchestrator_thinking_token_budget = excluded.orchestrator_thinking_token_budget,
            system_prompt = excluded.system_prompt,
            system_prompt_replace = excluded.system_prompt_replace,
            auto_spawn_jobs = excluded.auto_spawn_jobs,
            auto_spawn_max_depth = excluded.auto_spawn_max_depth,
            auto_spawn_max_children = excluded.auto_spawn_max_children,
            visibility = excluded.visibility,
            updated_at = excluded.updated_at
        "#,
    )
    .bind(&tpl.id)
    .bind(tpl.user_id.to_string())
    .bind(&tpl.name)
    .bind(&tpl.description)
    .bind(tpl.agent.as_str())
    .bind(&tpl.prompt)
    .bind(&tpl.model)
    .bind(if tpl.require_approval { 1_i64 } else { 0_i64 })
    .bind(tpl.max_turns.map(|v| v as i64))
    .bind(tpl.max_cost_usd)
    .bind(tpl.thinking_token_budget.map(|v| v as i64))
    .bind(&tpl.orchestrator_model)
    .bind(tpl.orchestrator_thinking_token_budget.map(|v| v as i64))
    .bind(&tpl.system_prompt)
    .bind(if tpl.system_prompt_replace { 1_i64 } else { 0_i64 })
    .bind(if tpl.auto_spawn_jobs { 1_i64 } else { 0_i64 })
    .bind(tpl.auto_spawn_max_depth.map(|v| v as i64))
    .bind(tpl.auto_spawn_max_children.map(|v| v as i64))
    .bind(tpl.visibility.as_str())
    .bind(tpl.created_at.to_rfc3339())
    .bind(tpl.updated_at.to_rfc3339())
    .execute(pool)
    .await
    .map_err(|e| BurlError::Store(format!("sqlite upsert_user_template failed: {e}")))?;
    Ok(tpl.clone())
}

pub async fn sqlite_delete_user_template(
    pool: &SqlitePool,
    user_id: Uuid,
    template_id: &str,
) -> Result<bool> {
    let res = sqlx::query("DELETE FROM user_templates WHERE user_id = ?1 AND id = ?2")
        .bind(user_id.to_string())
        .bind(template_id)
        .execute(pool)
        .await
        .map_err(|e| BurlError::Store(format!("sqlite delete_user_template failed: {e}")))?;
    Ok(res.rows_affected() > 0)
}

// ---------------------------------------------------------------------------
// PostgreSQL implementations
// ---------------------------------------------------------------------------

pub async fn pg_create_user(pool: &PgPool, user: &User) -> Result<()> {
    pg_create_user_with_password(pool, user, None).await
}

pub async fn pg_create_user_with_password(
    pool: &PgPool,
    user: &User,
    password_hash: Option<&str>,
) -> Result<()> {
    let auth_source = if user.auth_source.trim().is_empty() {
        "local"
    } else {
        user.auth_source.as_str()
    };
    sqlx::query(
        r#"
        INSERT INTO users (
            id, username, display_name, email, avatar_url, role,
            auth_source, oidc_subject, oidc_issuer, ldap_dn, password_hash,
            disabled, created_at, last_login_at
        ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14)
        "#,
    )
    .bind(user.id.to_string())
    .bind(&user.username)
    .bind(&user.display_name)
    .bind(&user.email)
    .bind(&user.avatar_url)
    .bind(user.role.as_str())
    .bind(auth_source)
    .bind(&user.oidc_subject)
    .bind(&user.oidc_issuer)
    .bind(&user.ldap_dn)
    .bind(password_hash)
    .bind(user.disabled)
    .bind(user.created_at.to_rfc3339())
    .bind(user.last_login_at.map(|t| t.to_rfc3339()))
    .execute(pool)
    .await
    .map_err(|e| BurlError::Store(format!("pg create_user failed: {e}")))?;
    Ok(())
}

pub async fn pg_get_user_credentials(
    pool: &PgPool,
    identifier: &str,
) -> Result<Option<(User, Option<String>)>> {
    let needle = identifier.trim();
    if needle.is_empty() {
        return Ok(None);
    }
    let row = sqlx::query(
        "SELECT * FROM users WHERE lower(username) = lower($1) OR (email IS NOT NULL AND lower(email) = lower($1)) LIMIT 1",
    )
    .bind(needle)
    .fetch_optional(pool)
    .await
    .map_err(|e| BurlError::Store(format!("pg get_user_credentials failed: {e}")))?;
    let Some(row) = row else {
        return Ok(None);
    };
    let password_hash: Option<String> = row.try_get("password_hash").ok().flatten();
    let user = pg_row_to_user(&row)?;
    Ok(Some((user, password_hash)))
}

pub async fn pg_set_user_password_hash(
    pool: &PgPool,
    id: Uuid,
    password_hash: Option<&str>,
) -> Result<User> {
    sqlx::query("UPDATE users SET password_hash = $2 WHERE id = $1")
        .bind(id.to_string())
        .bind(password_hash)
        .execute(pool)
        .await
        .map_err(|e| BurlError::Store(format!("pg set_user_password_hash failed: {e}")))?;
    pg_get_user(pool, id)
        .await?
        .ok_or_else(|| BurlError::NotFound(format!("user '{id}' not found")))
}

pub async fn pg_touch_user_last_login(pool: &PgPool, id: Uuid) -> Result<()> {
    sqlx::query("UPDATE users SET last_login_at = $2 WHERE id = $1")
        .bind(id.to_string())
        .bind(Utc::now().to_rfc3339())
        .execute(pool)
        .await
        .map_err(|e| BurlError::Store(format!("pg touch_user_last_login failed: {e}")))?;
    Ok(())
}

pub async fn pg_delete_user(pool: &PgPool, id: Uuid) -> Result<bool> {
    let res = sqlx::query("DELETE FROM users WHERE id = $1")
        .bind(id.to_string())
        .execute(pool)
        .await
        .map_err(|e| BurlError::Store(format!("pg delete_user failed: {e}")))?;
    Ok(res.rows_affected() > 0)
}

pub async fn pg_has_password_users(pool: &PgPool) -> Result<bool> {
    let row = sqlx::query(
        "SELECT 1 FROM users WHERE password_hash IS NOT NULL AND password_hash != '' AND disabled = FALSE LIMIT 1",
    )
    .fetch_optional(pool)
    .await
    .map_err(|e| BurlError::Store(format!("pg has_password_users failed: {e}")))?;
    Ok(row.is_some())
}

pub async fn pg_get_user(pool: &PgPool, id: Uuid) -> Result<Option<User>> {
    let row = sqlx::query("SELECT * FROM users WHERE id = $1")
        .bind(id.to_string())
        .fetch_optional(pool)
        .await
        .map_err(|e| BurlError::Store(format!("pg get_user failed: {e}")))?;
    row.as_ref().map(pg_row_to_user).transpose()
}

pub async fn pg_get_user_by_username(pool: &PgPool, username: &str) -> Result<Option<User>> {
    let row = sqlx::query("SELECT * FROM users WHERE lower(username) = lower($1)")
        .bind(username.trim())
        .fetch_optional(pool)
        .await
        .map_err(|e| BurlError::Store(format!("pg get_user_by_username failed: {e}")))?;
    row.as_ref().map(pg_row_to_user).transpose()
}

#[allow(dead_code)]
pub async fn pg_get_user_by_oidc(
    pool: &PgPool,
    issuer: &str,
    subject: &str,
) -> Result<Option<User>> {
    let row = sqlx::query("SELECT * FROM users WHERE oidc_issuer = $1 AND oidc_subject = $2")
        .bind(issuer)
        .bind(subject)
        .fetch_optional(pool)
        .await
        .map_err(|e| BurlError::Store(format!("pg get_user_by_oidc failed: {e}")))?;
    row.as_ref().map(pg_row_to_user).transpose()
}

pub async fn pg_list_users(pool: &PgPool) -> Result<Vec<User>> {
    let rows = sqlx::query("SELECT * FROM users ORDER BY created_at ASC")
        .fetch_all(pool)
        .await
        .map_err(|e| BurlError::Store(format!("pg list_users failed: {e}")))?;
    rows.iter().map(pg_row_to_user).collect()
}

pub async fn pg_update_user_role_and_status(
    pool: &PgPool,
    id: Uuid,
    role: Option<Role>,
    disabled: Option<bool>,
) -> Result<User> {
    let Some(existing) = pg_get_user(pool, id).await? else {
        return Err(BurlError::InvalidRequest(format!("user '{id}' not found")));
    };
    let next_role = role.unwrap_or(existing.role);
    let next_disabled = disabled.unwrap_or(existing.disabled);
    sqlx::query("UPDATE users SET role = $2, disabled = $3 WHERE id = $1")
        .bind(id.to_string())
        .bind(next_role.as_str())
        .bind(next_disabled)
        .execute(pool)
        .await
        .map_err(|e| BurlError::Store(format!("pg update_user failed: {e}")))?;
    pg_get_user(pool, id)
        .await?
        .ok_or_else(|| BurlError::InvalidRequest(format!("user '{id}' not found")))
}

fn pg_oidc_lock_key(issuer: &str, subject: &str) -> i64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in issuer.as_bytes().iter().chain(b"|").chain(subject.as_bytes()) {
        h ^= *b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    (h as i64) ^ 0x4F49_4443_5553_4552_i64
}

#[allow(clippy::too_many_arguments)]
pub async fn pg_upsert_oidc_user(
    pool: &PgPool,
    issuer: &str,
    subject: &str,
    preferred_username: &str,
    display_name: &str,
    email: Option<&str>,
    avatar_url: Option<&str>,
    mapped_role: Option<Role>,
    default_role: Role,
) -> Result<User> {
    let now = Utc::now();
    let mut tx = pool
        .begin()
        .await
        .map_err(|e| BurlError::Store(format!("begin pg upsert_oidc_user failed: {e}")))?;

    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(pg_oidc_lock_key(issuer, subject))
        .execute(&mut *tx)
        .await
        .map_err(|e| BurlError::Store(format!("pg oidc advisory lock failed: {e}")))?;

    let existing_row =
        sqlx::query("SELECT * FROM users WHERE oidc_issuer = $1 AND oidc_subject = $2")
            .bind(issuer)
            .bind(subject)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|e| BurlError::Store(format!("pg lookup oidc user failed: {e}")))?;

    if let Some(row) = existing_row {
        let existing = pg_row_to_user(&row)?;
        let next_role = mapped_role.unwrap_or(existing.role);
        sqlx::query(
            r#"
            UPDATE users
            SET display_name = $2,
                email = COALESCE($3, email),
                avatar_url = COALESCE($4, avatar_url),
                role = $5,
                last_login_at = $6
            WHERE id = $1
            "#,
        )
        .bind(existing.id.to_string())
        .bind(display_name)
        .bind(email)
        .bind(avatar_url)
        .bind(next_role.as_str())
        .bind(now.to_rfc3339())
        .execute(&mut *tx)
        .await
        .map_err(|e| BurlError::Store(format!("pg update oidc user failed: {e}")))?;

        let updated_row = sqlx::query("SELECT * FROM users WHERE id = $1")
            .bind(existing.id.to_string())
            .fetch_optional(&mut *tx)
            .await
            .map_err(|e| BurlError::Store(format!("pg refetch oidc user failed: {e}")))?
            .ok_or_else(|| BurlError::Store("updated oidc user disappeared".into()))?;
        let user = pg_row_to_user(&updated_row)?;
        tx.commit()
            .await
            .map_err(|e| BurlError::Store(format!("commit pg upsert_oidc_user failed: {e}")))?;
        return Ok(user);
    }

    let mut username = sanitize_username(preferred_username);
    let name_taken = sqlx::query("SELECT id FROM users WHERE lower(username) = lower($1)")
        .bind(&username)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| BurlError::Store(format!("pg check oidc username failed: {e}")))?
        .is_some();
    if name_taken {
        username = format!("{username}-{}", &Uuid::new_v4().to_string()[..6]);
    }
    let user = User {
        id: Uuid::new_v4(),
        username,
        display_name: if display_name.trim().is_empty() {
            preferred_username.to_string()
        } else {
            display_name.trim().to_string()
        },
        email: email.map(|s| s.to_string()),
        avatar_url: avatar_url.map(|s| s.to_string()),
        role: mapped_role.unwrap_or(default_role),
        auth_source: "oidc".to_string(),
        oidc_subject: Some(subject.to_string()),
        oidc_issuer: Some(issuer.to_string()),
        ldap_dn: None,
        has_password: false,
        disabled: false,
        created_at: now,
        last_login_at: Some(now),
    };
    sqlx::query(
        r#"
        INSERT INTO users (
            id, username, display_name, email, avatar_url, role,
            auth_source, oidc_subject, oidc_issuer, disabled, created_at, last_login_at
        ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)
        "#,
    )
    .bind(user.id.to_string())
    .bind(&user.username)
    .bind(&user.display_name)
    .bind(&user.email)
    .bind(&user.avatar_url)
    .bind(user.role.as_str())
    .bind(&user.auth_source)
    .bind(&user.oidc_subject)
    .bind(&user.oidc_issuer)
    .bind(user.disabled)
    .bind(user.created_at.to_rfc3339())
    .bind(user.last_login_at.map(|t| t.to_rfc3339()))
    .execute(&mut *tx)
    .await
    .map_err(|e| BurlError::Store(format!("pg insert oidc user failed: {e}")))?;

    tx.commit()
        .await
        .map_err(|e| BurlError::Store(format!("commit pg upsert_oidc_user failed: {e}")))?;
    Ok(user)
}

#[allow(clippy::too_many_arguments)]
pub async fn pg_upsert_ldap_user(
    pool: &PgPool,
    ldap_dn: &str,
    preferred_username: &str,
    display_name: &str,
    email: Option<&str>,
    mapped_role: Option<Role>,
    default_role: Role,
) -> Result<User> {
    let now = Utc::now();
    let dn_clean = ldap_dn.trim();
    let mut tx = pool
        .begin()
        .await
        .map_err(|e| BurlError::Store(format!("begin pg upsert_ldap_user failed: {e}")))?;

    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(pg_oidc_lock_key("ldap", &dn_clean.to_ascii_lowercase()))
        .execute(&mut *tx)
        .await
        .map_err(|e| BurlError::Store(format!("pg ldap advisory lock failed: {e}")))?;

    let existing_row = sqlx::query("SELECT * FROM users WHERE lower(ldap_dn) = lower($1)")
        .bind(dn_clean)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| BurlError::Store(format!("pg lookup ldap user failed: {e}")))?;

    if let Some(row) = existing_row {
        let existing = pg_row_to_user(&row)?;
        let next_role = mapped_role.unwrap_or(existing.role);
        let next_display = if display_name.trim().is_empty() {
            existing.display_name.clone()
        } else {
            display_name.trim().to_string()
        };
        sqlx::query(
            r#"
            UPDATE users
            SET display_name = $2,
                email = COALESCE($3, email),
                role = $4,
                ldap_dn = $5,
                last_login_at = $6
            WHERE id = $1
            "#,
        )
        .bind(existing.id.to_string())
        .bind(&next_display)
        .bind(email)
        .bind(next_role.as_str())
        .bind(dn_clean)
        .bind(now.to_rfc3339())
        .execute(&mut *tx)
        .await
        .map_err(|e| BurlError::Store(format!("pg update ldap user failed: {e}")))?;

        let updated_row = sqlx::query("SELECT * FROM users WHERE id = $1")
            .bind(existing.id.to_string())
            .fetch_optional(&mut *tx)
            .await
            .map_err(|e| BurlError::Store(format!("pg refetch ldap user failed: {e}")))?
            .ok_or_else(|| BurlError::Store("updated ldap user disappeared".into()))?;
        let user = pg_row_to_user(&updated_row)?;
        tx.commit()
            .await
            .map_err(|e| BurlError::Store(format!("commit pg upsert_ldap_user failed: {e}")))?;
        return Ok(user);
    }

    let mut username = sanitize_username(preferred_username);
    let name_taken = sqlx::query("SELECT id FROM users WHERE lower(username) = lower($1)")
        .bind(&username)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| BurlError::Store(format!("pg check ldap username failed: {e}")))?
        .is_some();
    if name_taken {
        username = format!("{username}-{}", &Uuid::new_v4().to_string()[..6]);
    }

    let user = User {
        id: Uuid::new_v4(),
        username,
        display_name: if display_name.trim().is_empty() {
            preferred_username.to_string()
        } else {
            display_name.trim().to_string()
        },
        email: email.map(|s| s.to_string()),
        avatar_url: None,
        role: mapped_role.unwrap_or(default_role),
        auth_source: "ldap".to_string(),
        oidc_subject: None,
        oidc_issuer: None,
        ldap_dn: Some(dn_clean.to_string()),
        has_password: false,
        disabled: false,
        created_at: now,
        last_login_at: Some(now),
    };
    sqlx::query(
        r#"
        INSERT INTO users (
            id, username, display_name, email, avatar_url, role,
            auth_source, ldap_dn, disabled, created_at, last_login_at
        ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)
        "#,
    )
    .bind(user.id.to_string())
    .bind(&user.username)
    .bind(&user.display_name)
    .bind(&user.email)
    .bind(&user.avatar_url)
    .bind(user.role.as_str())
    .bind(&user.auth_source)
    .bind(&user.ldap_dn)
    .bind(false)
    .bind(user.created_at.to_rfc3339())
    .bind(user.last_login_at.map(|t| t.to_rfc3339()))
    .execute(&mut *tx)
    .await
    .map_err(|e| BurlError::Store(format!("pg insert ldap user failed: {e}")))?;

    tx.commit()
        .await
        .map_err(|e| BurlError::Store(format!("commit pg upsert_ldap_user failed: {e}")))?;
    Ok(user)
}

pub async fn pg_ensure_local_user(
    pool: &PgPool,
    username: &str,
    display_name: &str,
    email: Option<&str>,
    default_role: Role,
) -> Result<User> {
    let uname = sanitize_username(username);
    if let Some(existing) = pg_get_user_by_username(pool, &uname).await? {
        return Ok(existing);
    }
    let now = Utc::now();
    let user = User {
        id: Uuid::new_v4(),
        username: uname.clone(),
        display_name: if display_name.trim().is_empty() {
            uname.clone()
        } else {
            display_name.trim().to_string()
        },
        email: email.map(|s| s.to_string()),
        avatar_url: None,
        role: default_role,
        auth_source: "local".to_string(),
        oidc_subject: None,
        oidc_issuer: None,
        ldap_dn: None,
        has_password: false,
        disabled: false,
        created_at: now,
        last_login_at: Some(now),
    };
    match pg_create_user(pool, &user).await {
        Ok(()) => Ok(user),
        Err(_) => pg_get_user_by_username(pool, &uname)
            .await?
            .ok_or_else(|| BurlError::Store(format!("failed to ensure user '{uname}'"))),
    }
}

pub async fn pg_create_session(pool: &PgPool, session: &SessionRecord) -> Result<()> {
    sqlx::query(
        r#"
        INSERT INTO sessions (
            id, user_id, token_hash, created_at, expires_at, last_seen_at, user_agent, ip_address
        ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
        "#,
    )
    .bind(session.id.to_string())
    .bind(session.user_id.to_string())
    .bind(&session.token_hash)
    .bind(session.created_at.to_rfc3339())
    .bind(session.expires_at.to_rfc3339())
    .bind(session.last_seen_at.to_rfc3339())
    .bind(&session.user_agent)
    .bind(&session.ip_address)
    .execute(pool)
    .await
    .map_err(|e| BurlError::Store(format!("pg create_session failed: {e}")))?;
    Ok(())
}

pub async fn pg_resolve_session_by_hash(
    pool: &PgPool,
    token_hash: &str,
) -> Result<Option<(SessionRecord, User)>> {
    let row = sqlx::query(
        r#"
        SELECT
            s.id AS s_id, s.user_id AS s_user_id, s.token_hash AS s_token_hash,
            s.created_at AS s_created_at, s.expires_at AS s_expires_at,
            s.last_seen_at AS s_last_seen_at, s.user_agent AS s_user_agent, s.ip_address AS s_ip_address,
            u.id, u.username, u.display_name, u.email, u.avatar_url, u.role,
            u.auth_source, u.oidc_subject, u.oidc_issuer, u.ldap_dn, u.password_hash,
            u.disabled, u.created_at, u.last_login_at
        FROM sessions s
        JOIN users u ON u.id = s.user_id
        WHERE s.token_hash = $1
        "#,
    )
    .bind(token_hash)
    .fetch_optional(pool)
    .await
    .map_err(|e| BurlError::Store(format!("pg resolve_session failed: {e}")))?;

    let Some(row) = row else {
        return Ok(None);
    };

    let s_id: String = row.get("s_id");
    let s_uid: String = row.get("s_user_id");
    let s_created: String = row.get("s_created_at");
    let s_expires: String = row.get("s_expires_at");
    let s_seen: String = row.get("s_last_seen_at");
    let expires_at = parse_dt(&s_expires)?;
    let now = Utc::now();
    if expires_at <= now {
        let _ = pg_delete_session_by_hash(pool, token_hash).await;
        return Ok(None);
    }

    let user = pg_row_to_user(&row)?;
    if user.disabled {
        return Ok(None);
    }

    let last_seen_at = parse_dt(&s_seen)?;
    if (now - last_seen_at).num_seconds() >= 60 {
        let _ = sqlx::query("UPDATE sessions SET last_seen_at = $2 WHERE id = $1")
            .bind(&s_id)
            .bind(now.to_rfc3339())
            .execute(pool)
            .await;
    }

    let session = SessionRecord {
        id: parse_uuid(&s_id, "session")?,
        user_id: parse_uuid(&s_uid, "session.user_id")?,
        token_hash: row.get("s_token_hash"),
        created_at: parse_dt(&s_created)?,
        expires_at,
        last_seen_at,
        user_agent: row.get("s_user_agent"),
        ip_address: row.get("s_ip_address"),
    };
    Ok(Some((session, user)))
}

pub async fn pg_delete_session_by_hash(pool: &PgPool, token_hash: &str) -> Result<bool> {
    let res = sqlx::query("DELETE FROM sessions WHERE token_hash = $1")
        .bind(token_hash)
        .execute(pool)
        .await
        .map_err(|e| BurlError::Store(format!("pg delete_session failed: {e}")))?;
    Ok(res.rows_affected() > 0)
}

pub async fn pg_delete_user_sessions(pool: &PgPool, user_id: Uuid) -> Result<u64> {
    let res = sqlx::query("DELETE FROM sessions WHERE user_id = $1")
        .bind(user_id.to_string())
        .execute(pool)
        .await
        .map_err(|e| BurlError::Store(format!("pg delete_user_sessions failed: {e}")))?;
    Ok(res.rows_affected())
}

pub async fn pg_prune_expired_sessions(pool: &PgPool, now: DateTime<Utc>) -> Result<u64> {
    let res = sqlx::query("DELETE FROM sessions WHERE expires_at <= $1")
        .bind(now.to_rfc3339())
        .execute(pool)
        .await
        .map_err(|e| BurlError::Store(format!("pg prune_expired_sessions failed: {e}")))?;
    Ok(res.rows_affected())
}

#[allow(clippy::too_many_arguments)]
pub async fn pg_create_api_token(
    pool: &PgPool,
    id: Uuid,
    user_id: Uuid,
    name: &str,
    token_prefix: &str,
    token_hash: &str,
    scopes: &[String],
    expires_at: Option<DateTime<Utc>>,
) -> Result<ApiTokenPublic> {
    let now = Utc::now();
    let scopes_json = serde_json::to_string(scopes).unwrap_or_else(|_| "[]".into());
    sqlx::query(
        r#"
        INSERT INTO api_tokens (
            id, user_id, name, token_prefix, token_hash, scopes_json, created_at, expires_at
        ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
        "#,
    )
    .bind(id.to_string())
    .bind(user_id.to_string())
    .bind(name)
    .bind(token_prefix)
    .bind(token_hash)
    .bind(&scopes_json)
    .bind(now.to_rfc3339())
    .bind(expires_at.map(|t| t.to_rfc3339()))
    .execute(pool)
    .await
    .map_err(|e| BurlError::Store(format!("pg create_api_token failed: {e}")))?;

    Ok(ApiTokenPublic {
        id,
        user_id,
        name: name.to_string(),
        token_prefix: token_prefix.to_string(),
        scopes: scopes.to_vec(),
        created_at: now,
        expires_at,
        last_used_at: None,
        revoked_at: None,
    })
}

pub async fn pg_list_user_api_tokens(pool: &PgPool, user_id: Uuid) -> Result<Vec<ApiTokenPublic>> {
    let rows = sqlx::query("SELECT * FROM api_tokens WHERE user_id = $1 ORDER BY created_at DESC")
        .bind(user_id.to_string())
        .fetch_all(pool)
        .await
        .map_err(|e| BurlError::Store(format!("pg list_user_api_tokens failed: {e}")))?;
    rows.iter().map(pg_row_to_api_token).collect()
}

pub async fn pg_resolve_api_token_by_hash(
    pool: &PgPool,
    token_hash: &str,
) -> Result<Option<(ApiTokenPublic, User)>> {
    let row = sqlx::query(
        r#"
        SELECT
            t.id AS t_id, t.user_id AS t_user_id, t.name AS t_name,
            t.token_prefix AS t_prefix, t.scopes_json AS t_scopes_json,
            t.created_at AS t_created_at, t.expires_at AS t_expires_at,
            t.last_used_at AS t_last_used_at, t.revoked_at AS t_revoked_at,
            u.id, u.username, u.display_name, u.email, u.avatar_url, u.role,
            u.auth_source, u.oidc_subject, u.oidc_issuer, u.ldap_dn, u.password_hash,
            u.disabled, u.created_at, u.last_login_at
        FROM api_tokens t
        JOIN users u ON u.id = t.user_id
        WHERE t.token_hash = $1
        "#,
    )
    .bind(token_hash)
    .fetch_optional(pool)
    .await
    .map_err(|e| BurlError::Store(format!("pg resolve_api_token failed: {e}")))?;

    let Some(row) = row else {
        return Ok(None);
    };

    let revoked_str: Option<String> = row.get("t_revoked_at");
    if revoked_str.is_some() {
        return Ok(None);
    }
    let expires_str: Option<String> = row.get("t_expires_at");
    let expires_at = expires_str.as_deref().map(parse_dt).transpose()?;
    let now = Utc::now();
    if let Some(exp) = expires_at {
        if exp <= now {
            return Ok(None);
        }
    }
    let user = pg_row_to_user(&row)?;
    if user.disabled {
        return Ok(None);
    }

    let t_id: String = row.get("t_id");
    let t_uid: String = row.get("t_user_id");
    let scopes_json: String = row.get("t_scopes_json");
    let created_str: String = row.get("t_created_at");
    let last_used_str: Option<String> = row.get("t_last_used_at");
    let last_used_at = last_used_str.as_deref().map(parse_dt).transpose()?;

    if last_used_at.is_none_or(|prev| (now - prev).num_seconds() >= 60) {
        let _ = sqlx::query("UPDATE api_tokens SET last_used_at = $2 WHERE id = $1")
            .bind(&t_id)
            .bind(now.to_rfc3339())
            .execute(pool)
            .await;
    }

    let tok = ApiTokenPublic {
        id: parse_uuid(&t_id, "api_token")?,
        user_id: parse_uuid(&t_uid, "api_token.user_id")?,
        name: row.get("t_name"),
        token_prefix: row.get("t_prefix"),
        scopes: serde_json::from_str(&scopes_json).unwrap_or_default(),
        created_at: parse_dt(&created_str)?,
        expires_at,
        last_used_at,
        revoked_at: None,
    };
    Ok(Some((tok, user)))
}

pub async fn pg_revoke_api_token(
    pool: &PgPool,
    token_id: Uuid,
    owner_filter: Option<Uuid>,
) -> Result<bool> {
    let now = Utc::now().to_rfc3339();
    let res = if let Some(owner) = owner_filter {
        sqlx::query(
            "UPDATE api_tokens SET revoked_at = $2 WHERE id = $1 AND user_id = $3 AND revoked_at IS NULL",
        )
        .bind(token_id.to_string())
        .bind(&now)
        .bind(owner.to_string())
        .execute(pool)
        .await
    } else {
        sqlx::query("UPDATE api_tokens SET revoked_at = $2 WHERE id = $1 AND revoked_at IS NULL")
            .bind(token_id.to_string())
            .bind(&now)
            .execute(pool)
            .await
    }
    .map_err(|e| BurlError::Store(format!("pg revoke_api_token failed: {e}")))?;
    Ok(res.rows_affected() > 0)
}

pub async fn pg_append_audit_event(
    pool: &PgPool,
    entry: NewControlPlaneAuditEvent,
) -> Result<ControlPlaneAuditEvent> {
    let ev = ControlPlaneAuditEvent {
        id: Uuid::new_v4(),
        ts: Utc::now(),
        actor_id: entry.actor_id,
        actor_name: entry.actor_name,
        actor_role: entry.actor_role,
        action: entry.action,
        target_type: entry.target_type,
        target_id: entry.target_id,
        summary: entry.summary,
        metadata: entry.metadata,
        ip_address: entry.ip_address,
    };
    let meta_json = serde_json::to_string(&ev.metadata).unwrap_or_else(|_| "{}".into());
    sqlx::query(
        r#"
        INSERT INTO audit_events (
            id, ts, actor_id, actor_name, actor_role, action,
            target_type, target_id, summary, metadata_json, ip_address
        ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)
        "#,
    )
    .bind(ev.id.to_string())
    .bind(ev.ts.to_rfc3339())
    .bind(ev.actor_id.map(|u| u.to_string()))
    .bind(&ev.actor_name)
    .bind(ev.actor_role.map(|r| r.as_str()))
    .bind(&ev.action)
    .bind(&ev.target_type)
    .bind(&ev.target_id)
    .bind(&ev.summary)
    .bind(&meta_json)
    .bind(&ev.ip_address)
    .execute(pool)
    .await
    .map_err(|e| BurlError::Store(format!("pg append_audit_event failed: {e}")))?;
    Ok(ev)
}

pub async fn pg_list_audit_events(
    pool: &PgPool,
    action: Option<&str>,
    actor: Option<&str>,
    limit: i64,
) -> Result<Vec<ControlPlaneAuditEvent>> {
    let capped = limit.clamp(1, 2000);
    let mut qb: sqlx::QueryBuilder<sqlx::Postgres> =
        sqlx::QueryBuilder::new("SELECT * FROM audit_events WHERE 1=1");
    if let Some(a) = action.map(str::trim).filter(|s| !s.is_empty()) {
        qb.push(" AND lower(action) LIKE ")
            .push_bind(format!("%{}%", a.to_ascii_lowercase()));
    }
    if let Some(ac) = actor.map(str::trim).filter(|s| !s.is_empty()) {
        qb.push(" AND lower(COALESCE(actor_name, '')) LIKE ")
            .push_bind(format!("%{}%", ac.to_ascii_lowercase()));
    }
    qb.push(" ORDER BY ts DESC LIMIT ").push_bind(capped);
    let rows = qb
        .build()
        .fetch_all(pool)
        .await
        .map_err(|e| BurlError::Store(format!("pg list_audit_events failed: {e}")))?;

    let mut out = Vec::with_capacity(rows.len());
    for r in &rows {
        out.push(pg_row_to_audit_event(r)?);
    }
    Ok(out)
}

pub async fn pg_list_user_templates(pool: &PgPool, user_id: Uuid) -> Result<Vec<UserJobTemplate>> {
    let rows =
        sqlx::query("SELECT * FROM user_templates WHERE user_id = $1 ORDER BY updated_at DESC")
            .bind(user_id.to_string())
            .fetch_all(pool)
            .await
            .map_err(|e| BurlError::Store(format!("pg list_user_templates failed: {e}")))?;
    rows.iter().map(pg_row_to_template).collect()
}

pub async fn pg_upsert_user_template(
    pool: &PgPool,
    tpl: &UserJobTemplate,
) -> Result<UserJobTemplate> {
    sqlx::query(
        r#"
        INSERT INTO user_templates (
            id, user_id, name, description, agent, prompt, model,
            require_approval, max_turns, max_cost_usd, thinking_token_budget,
            orchestrator_model, orchestrator_thinking_token_budget,
            system_prompt, system_prompt_replace, auto_spawn_jobs, auto_spawn_max_depth, auto_spawn_max_children,
            visibility, created_at, updated_at
        ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, $19, $20, $21)
        ON CONFLICT (user_id, id) DO UPDATE SET
            name = EXCLUDED.name,
            description = EXCLUDED.description,
            agent = EXCLUDED.agent,
            prompt = EXCLUDED.prompt,
            model = EXCLUDED.model,
            require_approval = EXCLUDED.require_approval,
            max_turns = EXCLUDED.max_turns,
            max_cost_usd = EXCLUDED.max_cost_usd,
            thinking_token_budget = EXCLUDED.thinking_token_budget,
            orchestrator_model = EXCLUDED.orchestrator_model,
            orchestrator_thinking_token_budget = EXCLUDED.orchestrator_thinking_token_budget,
            system_prompt = EXCLUDED.system_prompt,
            system_prompt_replace = EXCLUDED.system_prompt_replace,
            auto_spawn_jobs = EXCLUDED.auto_spawn_jobs,
            auto_spawn_max_depth = EXCLUDED.auto_spawn_max_depth,
            auto_spawn_max_children = EXCLUDED.auto_spawn_max_children,
            visibility = EXCLUDED.visibility,
            updated_at = EXCLUDED.updated_at
        "#,
    )
    .bind(&tpl.id)
    .bind(tpl.user_id.to_string())
    .bind(&tpl.name)
    .bind(&tpl.description)
    .bind(tpl.agent.as_str())
    .bind(&tpl.prompt)
    .bind(&tpl.model)
    .bind(tpl.require_approval)
    .bind(tpl.max_turns.map(|v| v as i32))
    .bind(tpl.max_cost_usd)
    .bind(tpl.thinking_token_budget.map(|v| v as i32))
    .bind(&tpl.orchestrator_model)
    .bind(tpl.orchestrator_thinking_token_budget.map(|v| v as i32))
    .bind(&tpl.system_prompt)
    .bind(tpl.system_prompt_replace)
    .bind(tpl.auto_spawn_jobs)
    .bind(tpl.auto_spawn_max_depth.map(|v| v as i32))
    .bind(tpl.auto_spawn_max_children.map(|v| v as i32))
    .bind(tpl.visibility.as_str())
    .bind(tpl.created_at.to_rfc3339())
    .bind(tpl.updated_at.to_rfc3339())
    .execute(pool)
    .await
    .map_err(|e| BurlError::Store(format!("pg upsert_user_template failed: {e}")))?;
    Ok(tpl.clone())
}

pub async fn pg_delete_user_template(
    pool: &PgPool,
    user_id: Uuid,
    template_id: &str,
) -> Result<bool> {
    let res = sqlx::query("DELETE FROM user_templates WHERE user_id = $1 AND id = $2")
        .bind(user_id.to_string())
        .bind(template_id)
        .execute(pool)
        .await
        .map_err(|e| BurlError::Store(format!("pg delete_user_template failed: {e}")))?;
    Ok(res.rows_affected() > 0)
}

