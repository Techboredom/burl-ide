use super::middleware::{extract_client_ip, require_create_jobs, require_system_admin};
use super::{attachment_response, ApiError, AppState};
use crate::auth::record_control_audit;
use crate::forge::UpsertForgeIntegrationRequest;
use crate::settings::{
    UpsertGitCredentialRequest, UpsertKnowledgeSourceRequest, UpsertMcpServerRequest,
    UpsertModelProviderRequest, UpsertPolicyRuleRequest, UpsertRuntimeConfigRequest,
    UpsertRuntimePluginRequest, WriteCliConfigRequest,
};
use axum::body::Bytes;
use axum::extract::connect_info::ConnectInfo;
use axum::extract::{Extension, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use burl_core::{
    csv_escape_safe, starter_runtime_plugins, ActorContext, AgentKind, AutoSpawnConfig, BurlError,
    JobQueueLimitsConfig, SpendLimitsConfig, UsageAnalyticsResponse,
};
use crate::settings::WorkspaceLocationConfig;
use burl_store::UsageAnalyticsFilter;
use chrono::{Duration as ChronoDuration, Utc};
use serde::Deserialize;
use std::net::SocketAddr;
use uuid::Uuid;

// ---------------------------------------------------------------------------
// Phase 7B & 9A: Settings (Git Credentials, Providers, Runtimes & Policies)
// ---------------------------------------------------------------------------

pub(super) async fn list_git_credentials(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let credentials = state
        .settings
        .list_git_credentials_for_actor(&actor)
        .await?;
    Ok(Json(serde_json::json!({ "credentials": credentials })))
}

pub(super) async fn upsert_git_credential(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Json(req): Json<UpsertGitCredentialRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_create_jobs(&actor)?;
    let owner = actor.user_id.map(|uid| (uid, actor.display_name.clone()));
    let credential = state
        .settings
        .upsert_git_credential_for_actor(req, owner, actor.role.can_manage_system())
        .await?;
    let ip = extract_client_ip(&state, &headers, Some(peer));
    record_control_audit(
        state.manager.store(),
        Some(&actor),
        "settings.git_credential_saved",
        Some("git_credential"),
        Some(&credential.id),
        format!(
            "Saved {} Git credential '{}' ({})",
            credential.scope, credential.name, credential.host
        ),
        serde_json::json!({ "scope": credential.scope, "host": credential.host }),
        ip,
    )
    .await;
    Ok(Json(serde_json::json!({ "credential": credential })))
}

pub(super) async fn delete_git_credential(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    state
        .settings
        .delete_git_credential_for_actor(&id, &actor)
        .await?;
    let ip = extract_client_ip(&state, &headers, Some(peer));
    record_control_audit(
        state.manager.store(),
        Some(&actor),
        "settings.git_credential_deleted",
        Some("git_credential"),
        Some(&id),
        format!("Deleted Git credential {id}"),
        serde_json::json!({}),
        ip,
    )
    .await;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn list_providers(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_system_admin(&actor)?;
    let providers = state.settings.list_providers().await?;
    Ok(Json(serde_json::json!({ "providers": providers })))
}

pub(super) async fn upsert_provider(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Json(req): Json<UpsertModelProviderRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_system_admin(&actor)?;
    let provider = state.settings.upsert_provider(req).await?;
    let ip = extract_client_ip(&state, &headers, Some(peer));
    record_control_audit(
        state.manager.store(),
        Some(&actor),
        "settings.provider_saved",
        Some("model_provider"),
        Some(&provider.id),
        format!("Saved model provider '{}'", provider.name),
        serde_json::json!({ "kind": provider.kind }),
        ip,
    )
    .await;
    Ok(Json(serde_json::json!({ "provider": provider })))
}

pub(super) async fn delete_provider(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    require_system_admin(&actor)?;
    state.settings.delete_provider(&id).await?;
    let ip = extract_client_ip(&state, &headers, Some(peer));
    record_control_audit(
        state.manager.store(),
        Some(&actor),
        "settings.provider_deleted",
        Some("model_provider"),
        Some(&id),
        format!("Deleted model provider '{id}'"),
        serde_json::json!({}),
        ip,
    )
    .await;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn test_provider(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_system_admin(&actor)?;
    let result = state.settings.test_provider(&id).await?;
    Ok(Json(serde_json::json!({ "result": result })))
}

pub(super) async fn discover_models(
    State(state): State<AppState>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let models = state.settings.discover_models().await?;
    Ok(Json(serde_json::json!({ "models": models })))
}

pub(super) async fn list_runtimes(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_system_admin(&actor)?;
    let runtimes = state.settings.list_runtime_configs().await?;
    let default_system_prompts: std::collections::BTreeMap<&'static str, &'static str> =
        burl_agent::native::builtin_system_prompt_profiles()
            .into_iter()
            .collect();
    Ok(Json(serde_json::json!({
        "runtimes": runtimes,
        "default_system_prompts": default_system_prompts,
    })))
}

pub(super) async fn upsert_runtime(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(kind_str): Path<String>,
    Json(req): Json<UpsertRuntimeConfigRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_system_admin(&actor)?;
    let kind: AgentKind = kind_str
        .trim()
        .to_ascii_lowercase()
        .parse()
        .map_err(|e: String| ApiError(BurlError::InvalidRequest(e)))?;
    let runtime = state.settings.upsert_runtime_config(kind, req).await?;
    Ok(Json(serde_json::json!({ "runtime": runtime })))
}

pub(super) async fn test_runtime(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(kind_str): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_system_admin(&actor)?;
    let kind: AgentKind = kind_str
        .trim()
        .to_ascii_lowercase()
        .parse()
        .map_err(|e: String| ApiError(BurlError::InvalidRequest(e)))?;
    let result = state.settings.test_runtime(kind).await?;
    Ok(Json(serde_json::json!({ "result": result })))
}

pub(super) async fn list_runtime_plugins(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_system_admin(&actor)?;
    let plugins = state.settings.list_runtime_plugins().await?;
    let starters = starter_runtime_plugins();
    Ok(Json(serde_json::json!({
        "plugins": plugins,
        "starters": starters,
    })))
}

pub(super) async fn upsert_runtime_plugin(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Json(req): Json<UpsertRuntimePluginRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_system_admin(&actor)?;
    let plugin = state.settings.upsert_runtime_plugin(req).await?;
    let ip = extract_client_ip(&state, &headers, Some(peer));
    record_control_audit(
        state.manager.store(),
        Some(&actor),
        "runtime_plugin.upsert",
        Some("runtime_plugin"),
        Some(&plugin.id),
        format!("Saved runtime plugin '{}' ({})", plugin.display_name, plugin.id),
        serde_json::json!({
            "display_name": plugin.display_name,
            "protocol": plugin.protocol,
            "binary": plugin.binary,
        }),
        ip,
    )
    .await;
    Ok(Json(serde_json::json!({ "plugin": plugin })))
}

pub(super) async fn delete_runtime_plugin(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_system_admin(&actor)?;
    let deleted = state.settings.delete_runtime_plugin(&id).await?;
    if deleted {
        let ip = extract_client_ip(&state, &headers, Some(peer));
        record_control_audit(
            state.manager.store(),
            Some(&actor),
            "runtime_plugin.delete",
            Some("runtime_plugin"),
            Some(&id),
            format!("Deleted runtime plugin '{id}'"),
            serde_json::json!({}),
            ip,
        )
        .await;
    }
    Ok(Json(serde_json::json!({ "deleted": deleted })))
}

pub(super) async fn test_runtime_plugin(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_system_admin(&actor)?;
    let result = state.settings.test_runtime_plugin(&id).await?;
    Ok(Json(serde_json::json!({ "result": result })))
}

pub(super) async fn read_cli_config(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(tool): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_system_admin(&actor)?;
    let config = state.settings.read_cli_config(&tool)?;
    Ok(Json(serde_json::json!({ "config": config })))
}

pub(super) async fn write_cli_config(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(tool): Path<String>,
    Json(req): Json<WriteCliConfigRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_system_admin(&actor)?;
    let config = state.settings.write_cli_config(&tool, &req.content)?;
    Ok(Json(serde_json::json!({ "config": config })))
}

pub(super) async fn sync_cli_config(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(tool): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_system_admin(&actor)?;
    let config = state.settings.sync_cli_config_from_providers(&tool).await?;
    Ok(Json(serde_json::json!({ "config": config })))
}

// ---------------------------------------------------------------------------
// Phase 8C: Command & Path Policy Guardrails
// ---------------------------------------------------------------------------

pub(super) async fn list_policies(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_system_admin(&actor)?;
    let rules = state.settings.list_policy_rules().await?;
    Ok(Json(serde_json::json!({ "rules": rules })))
}

pub(super) async fn upsert_policy(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Json(req): Json<UpsertPolicyRuleRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_system_admin(&actor)?;
    let rule = state.settings.upsert_policy_rule(req).await?;
    let ip = extract_client_ip(&state, &headers, Some(peer));
    record_control_audit(
        state.manager.store(),
        Some(&actor),
        "settings.policy_saved",
        Some("policy_rule"),
        Some(&rule.id),
        format!("Saved policy rule '{}'", rule.name),
        serde_json::json!({ "action": rule.action, "target": rule.target }),
        ip,
    )
    .await;
    Ok(Json(serde_json::json!({ "rule": rule })))
}

pub(super) async fn delete_policy(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    require_system_admin(&actor)?;
    state.settings.delete_policy_rule(&id).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn reset_policies(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_system_admin(&actor)?;
    let rules = state.settings.reset_default_policy_rules().await?;
    Ok(Json(serde_json::json!({ "rules": rules })))
}

// ---------------------------------------------------------------------------
// Phase 10C: MCP Servers & Knowledge Sources
// ---------------------------------------------------------------------------

pub(super) async fn list_mcp_servers(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
) -> Result<impl IntoResponse, ApiError> {
    require_system_admin(&actor)?;
    let servers = state.settings.list_mcp_servers().await?;
    Ok(Json(serde_json::json!({ "servers": servers })))
}

pub(super) async fn upsert_mcp_server(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Json(req): Json<UpsertMcpServerRequest>,
) -> Result<impl IntoResponse, ApiError> {
    require_system_admin(&actor)?;
    let server = state.settings.upsert_mcp_server(req).await?;
    let ip = extract_client_ip(&state, &headers, Some(peer));
    record_control_audit(
        state.manager.store(),
        Some(&actor),
        "settings.mcp_server_saved",
        Some("mcp_server"),
        Some(&server.id),
        format!("Saved MCP server '{}'", server.name),
        serde_json::json!({ "transport": server.transport }),
        ip,
    )
    .await;
    Ok(Json(serde_json::json!({ "server": server })))
}

pub(super) async fn delete_mcp_server(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    require_system_admin(&actor)?;
    let deleted = state.settings.delete_mcp_server(&id).await?;
    if deleted {
        let ip = extract_client_ip(&state, &headers, Some(peer));
        record_control_audit(
            state.manager.store(),
            Some(&actor),
            "settings.mcp_server_deleted",
            Some("mcp_server"),
            Some(&id),
            format!("Deleted MCP server '{id}'"),
            serde_json::json!({}),
            ip,
        )
        .await;
    }
    Ok(Json(serde_json::json!({ "deleted": deleted })))
}

pub(super) async fn test_mcp_server(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    require_system_admin(&actor)?;
    let result = state.settings.test_mcp_server(&id).await?;
    Ok(Json(result))
}

pub(super) async fn list_knowledge_sources(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
) -> Result<impl IntoResponse, ApiError> {
    require_system_admin(&actor)?;
    let sources = state.settings.list_knowledge_sources().await?;
    Ok(Json(serde_json::json!({ "sources": sources })))
}

pub(super) async fn upsert_knowledge_source(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Json(req): Json<UpsertKnowledgeSourceRequest>,
) -> Result<impl IntoResponse, ApiError> {
    require_system_admin(&actor)?;
    let source = state.settings.upsert_knowledge_source(req).await?;
    let ip = extract_client_ip(&state, &headers, Some(peer));
    record_control_audit(
        state.manager.store(),
        Some(&actor),
        "settings.knowledge_source_saved",
        Some("knowledge_source"),
        Some(&source.id),
        format!("Saved Knowledge Source '{}'", source.name),
        serde_json::json!({ "kind": source.kind }),
        ip,
    )
    .await;
    Ok(Json(serde_json::json!({ "source": source })))
}

pub(super) async fn delete_knowledge_source(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    require_system_admin(&actor)?;
    let deleted = state.settings.delete_knowledge_source(&id).await?;
    if deleted {
        let ip = extract_client_ip(&state, &headers, Some(peer));
        record_control_audit(
            state.manager.store(),
            Some(&actor),
            "settings.knowledge_source_deleted",
            Some("knowledge_source"),
            Some(&id),
            format!("Deleted Knowledge Source '{id}'"),
            serde_json::json!({}),
            ip,
        )
        .await;
    }
    Ok(Json(serde_json::json!({ "deleted": deleted })))
}

pub(super) async fn test_knowledge_source(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    require_system_admin(&actor)?;
    let result = state.settings.test_knowledge_source(&id).await?;
    Ok(Json(result))
}

// ---------------------------------------------------------------------------
// Native Forgejo / Gitea / GitHub / GitLab Integrations
// ---------------------------------------------------------------------------

pub(super) async fn list_forge_integrations(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
) -> Result<impl IntoResponse, ApiError> {
    require_system_admin(&actor)?;
    let integrations = state.forge.list_integrations().await?;
    Ok(Json(serde_json::json!({ "integrations": integrations })))
}

pub(super) async fn upsert_forge_integration(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Json(req): Json<UpsertForgeIntegrationRequest>,
) -> Result<impl IntoResponse, ApiError> {
    require_system_admin(&actor)?;
    let res = state.forge.upsert_integration(req).await?;
    let ip = extract_client_ip(&state, &headers, Some(peer));
    record_control_audit(
        state.manager.store(),
        Some(&actor),
        "forge.integration_upserted",
        Some("forge_integration"),
        Some(&res.integration.id),
        format!(
            "Saved {} webhook integration '{}'",
            res.integration.forge_kind.display_name(),
            res.integration.name
        ),
        serde_json::json!({
            "forge_kind": res.integration.forge_kind,
            "repo_path": res.integration.repo_path,
        }),
        ip,
    )
    .await;
    Ok((StatusCode::OK, Json(res)))
}

pub(super) async fn rotate_forge_integration_secret(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    require_system_admin(&actor)?;
    let (integration, webhook_secret) = state.forge.rotate_secret(&id).await?;
    let ip = extract_client_ip(&state, &headers, Some(peer));
    record_control_audit(
        state.manager.store(),
        Some(&actor),
        "forge.integration_secret_rotated",
        Some("forge_integration"),
        Some(&integration.id),
        format!("Rotated webhook secret for '{}'", integration.name),
        serde_json::json!({}),
        ip,
    )
    .await;
    Ok(Json(serde_json::json!({
        "integration": integration,
        "webhook_secret": webhook_secret,
    })))
}

pub(super) async fn delete_forge_integration(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    require_system_admin(&actor)?;
    let deleted = state.forge.delete_integration(&id).await?;
    let ip = extract_client_ip(&state, &headers, Some(peer));
    record_control_audit(
        state.manager.store(),
        Some(&actor),
        "forge.integration_deleted",
        Some("forge_integration"),
        Some(&id),
        format!("Deleted forge webhook integration '{id}'"),
        serde_json::json!({ "deleted": deleted }),
        ip,
    )
    .await;
    Ok(Json(serde_json::json!({ "deleted": deleted })))
}

pub(super) async fn trigger_forge_webhook(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    body: Bytes,
) -> Result<impl IntoResponse, ApiError> {
    let outcome = state.forge.handle_webhook(&id, &headers, &body).await?;
    if outcome.accepted {
        let ip = extract_client_ip(&state, &headers, Some(peer));
        record_control_audit(
            state.manager.store(),
            None,
            "forge.webhook_triggered",
            Some("job"),
            outcome.job_id.map(|j| j.to_string()).as_deref(),
            format!("Forge webhook '{id}' triggered job ({})", outcome.action),
            serde_json::json!({ "integration_id": id, "action": outcome.action }),
            ip,
        )
        .await;
        Ok((StatusCode::ACCEPTED, Json(outcome)))
    } else {
        Ok((StatusCode::OK, Json(outcome)))
    }
}

// ---------------------------------------------------------------------------
// Phase 19: Cost, Usage & Agent Analytics Dashboard + Spend Caps
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, Default)]
pub(super) struct UsageAnalyticsQueryParams {
    days: Option<u32>,
    repo: Option<String>,
    agent: Option<String>,
    model: Option<String>,
    user_id: Option<Uuid>,
}

async fn compute_usage_analytics(
    state: &AppState,
    actor: &ActorContext,
    q: &UsageAnalyticsQueryParams,
) -> Result<UsageAnalyticsResponse, ApiError> {
    let days = q.days.unwrap_or(30).clamp(1, 365);
    let until = Utc::now();
    let since = until - ChronoDuration::days(i64::from(days));
    let is_admin = actor.role.can_manage_system();
    let filter = UsageAnalyticsFilter {
        since,
        until,
        days,
        viewer_user_id: actor.user_id,
        is_admin,
        repo: q
            .repo
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string),
        agent: q
            .agent
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string),
        model: q
            .model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string),
        user_id: if is_admin { q.user_id } else { actor.user_id },
    };

    let buckets = state.manager.store().query_usage_analytics(&filter).await?;
    let monthly_spend = state.manager.get_monthly_spend_status(actor).await?;

    Ok(UsageAnalyticsResponse {
        days,
        since,
        until,
        totals: buckets.totals,
        daily: buckets.daily,
        by_user: buckets.by_user,
        by_repo: buckets.by_repo,
        by_agent: buckets.by_agent,
        by_model: buckets.by_model,
        monthly_spend,
    })
}

pub(super) async fn get_usage_analytics(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Query(query): Query<UsageAnalyticsQueryParams>,
) -> Result<Json<UsageAnalyticsResponse>, ApiError> {
    let report = compute_usage_analytics(&state, &actor, &query).await?;
    Ok(Json(report))
}

fn render_usage_analytics_csv(report: &UsageAnalyticsResponse) -> String {
    let mut out = String::from(
        "section,key,label,jobs,succeeded,failed,cancelled,success_rate_pct,input_tokens,output_tokens,cost_usd,avg_duration_secs\n",
    );

    for d in &report.daily {
        let terminal = d.succeeded + d.failed + d.cancelled;
        let sr = if terminal == 0 {
            0.0
        } else {
            (d.succeeded as f64 / terminal as f64) * 100.0
        };
        out.push_str(&format!(
            "daily,{},{},{},{},{},{},{:.2},{},{},{:.6},{}\n",
            csv_escape_safe(&d.day),
            csv_escape_safe(&d.day),
            d.jobs,
            d.succeeded,
            d.failed,
            d.cancelled,
            sr,
            d.input_tokens,
            d.output_tokens,
            d.cost_usd,
            d.avg_duration_secs
                .map(|v| format!("{v:.2}"))
                .unwrap_or_default()
        ));
    }

    let push_rows = |out: &mut String, section: &str, rows: &[burl_core::UsageBreakdownRow]| {
        for r in rows {
            out.push_str(&format!(
                "{},{},{},{},{},{},{},{:.2},{},{},{:.6},{}\n",
                section,
                csv_escape_safe(&r.key),
                csv_escape_safe(&r.label),
                r.jobs,
                r.succeeded,
                r.failed,
                r.cancelled,
                r.success_rate_pct,
                r.input_tokens,
                r.output_tokens,
                r.cost_usd,
                r.avg_duration_secs
                    .map(|v| format!("{v:.2}"))
                    .unwrap_or_default()
            ));
        }
    };

    push_rows(&mut out, "by_user", &report.by_user);
    push_rows(&mut out, "by_repo", &report.by_repo);
    push_rows(&mut out, "by_agent", &report.by_agent);
    push_rows(&mut out, "by_model", &report.by_model);
    out
}

pub(super) async fn export_usage_analytics_csv(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Query(query): Query<UsageAnalyticsQueryParams>,
) -> Result<Response, ApiError> {
    let report = compute_usage_analytics(&state, &actor, &query).await?;
    let csv = render_usage_analytics_csv(&report);
    let filename = format!("burl-usage-analytics-{}d.csv", report.days);
    Ok(attachment_response(
        "text/csv; charset=utf-8",
        &filename,
        csv,
    ))
}

pub(super) async fn get_spend_limits(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let mut limits = state.settings.get_spend_limits().await?;
    // Non-admins only see their own spend override, never other users' UUIDs or limits.
    if !actor.role.can_manage_system() {
        let my_key = actor.user_id.map(|u| u.to_string());
        limits
            .per_user_monthly_usd
            .retain(|k, _| my_key.as_deref() == Some(k.as_str()));
    }
    let status = state.manager.get_monthly_spend_status(&actor).await?;
    Ok(Json(serde_json::json!({
        "limits": limits,
        "status": status,
    })))
}

pub(super) async fn update_spend_limits(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Json(req): Json<SpendLimitsConfig>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_system_admin(&actor)?;
    let saved = state.settings.set_spend_limits(req).await?;
    let status = state.manager.get_monthly_spend_status(&actor).await?;
    let ip = extract_client_ip(&state, &headers, Some(peer));
    record_control_audit(
        state.manager.store(),
        Some(&actor),
        "settings.spend_limits_updated",
        Some("spend_limits"),
        Some("config"),
        format!(
            "Updated monthly USD spend limits (global={:?}, default_user={:?}, overrides={})",
            saved.global_monthly_usd,
            saved.default_user_monthly_usd,
            saved.per_user_monthly_usd.len()
        ),
        serde_json::json!({
            "global_monthly_usd": saved.global_monthly_usd,
            "default_user_monthly_usd": saved.default_user_monthly_usd,
            "overrides_count": saved.per_user_monthly_usd.len(),
            "warn_threshold_pct": saved.warn_threshold_pct,
        }),
        ip,
    )
    .await;
    Ok(Json(serde_json::json!({
        "limits": saved,
        "status": status,
    })))
}

pub(super) async fn get_workspace_location(
    State(state): State<AppState>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let cfg = state.settings.get_workspace_location().await?;
    Ok(Json(serde_json::json!({
        "workspace_location": cfg,
    })))
}

pub(super) async fn update_workspace_location(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Json(req): Json<WorkspaceLocationConfig>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_system_admin(&actor)?;
    let previous = state
        .settings
        .get_workspace_location()
        .await
        .ok()
        .and_then(|c| c.default_workspace);
    let saved = state.settings.set_workspace_location(req).await?;
    let ip = extract_client_ip(&state, &headers, Some(peer));
    record_control_audit(
        state.manager.store(),
        Some(&actor),
        "settings.workspace_location_updated",
        Some("workspace_location"),
        Some("config"),
        "Updated default workspace location".to_string(),
        serde_json::json!({
            "previous_default_workspace": previous,
            "default_workspace": saved.default_workspace,
        }),
        ip,
    )
    .await;
    Ok(Json(serde_json::json!({
        "workspace_location": saved,
    })))
}

pub(super) async fn get_job_limits(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let mut limits = state.settings.get_job_limits().await?;
    let mut status = state.manager.job_queue_status(Some(&actor));
    // Non-admins only see their own per-user overrides and queues they are authorized to use,
    // never other users' UUIDs/caps or private exclusive queue names.
    if !actor.role.can_manage_system() {
        let my_uid = actor.user_id.map(|u| u.to_string());
        let my_uname = actor.username.as_str();
        let matches_me = |k: &str| {
            my_uid
                .as_deref()
                .is_some_and(|u| k.eq_ignore_ascii_case(u))
                || k.eq_ignore_ascii_case(my_uname)
        };
        limits.per_user_max_concurrent.retain(|k, _| matches_me(k));
        limits.per_user_max_queued.retain(|k, _| matches_me(k));

        let mut visible_queues: std::collections::HashSet<String> =
            std::collections::HashSet::new();
        visible_queues.insert(burl_core::DEFAULT_QUEUE_NAME.to_string());
        for u in &status.users {
            if let Some(ref q) = u.queue {
                visible_queues.insert(q.to_ascii_lowercase());
            }
        }
        if let Ok(nodes) = state.manager.store().list_runner_nodes().await {
            for n in nodes {
                if burl_core::node_allows_user(
                    &n.assigned_users,
                    actor.user_id,
                    Some(&actor.username),
                ) {
                    for q in n.assigned_queues {
                        if let Some(norm) = burl_core::normalize_queue_name(&q) {
                            visible_queues.insert(norm);
                        }
                    }
                }
            }
        }
        limits
            .per_queue_max_concurrent
            .retain(|q, _| visible_queues.contains(&q.to_ascii_lowercase()));
        limits
            .per_queue_user_max_concurrent
            .retain(|q, _| visible_queues.contains(&q.to_ascii_lowercase()));
        status
            .queues
            .retain(|q| visible_queues.contains(&q.queue.to_ascii_lowercase()));
    }
    Ok(Json(serde_json::json!({
        "limits": limits,
        "status": status,
    })))
}

pub(super) async fn update_job_limits(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Json(req): Json<JobQueueLimitsConfig>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_system_admin(&actor)?;
    let saved = state.settings.set_job_limits(req).await?;
    state.manager.apply_job_limits(saved.clone());
    // Broadcast to peer replicas in HA PostgreSQL deployments so all pods apply live limits.
    let _ = state
        .manager
        .store()
        .publish_control_command(&burl_store::ControlCommand::JobLimitsUpdated)
        .await;
    let status = state.manager.job_queue_status(Some(&actor));
    let ip = extract_client_ip(&state, &headers, Some(peer));
    record_control_audit(
        state.manager.store(),
        Some(&actor),
        "settings.job_limits_updated",
        Some("job_limits"),
        Some("config"),
        format!(
            "Updated job concurrency & fair-use queue limits (global={:?}, default_user={:?}, default_queued={:?}, fair={})",
            saved.global_max_concurrent,
            saved.default_user_max_concurrent,
            saved.default_user_max_queued,
            saved.fair_scheduling
        ),
        serde_json::json!({
            "global_max_concurrent": saved.global_max_concurrent,
            "default_user_max_concurrent": saved.default_user_max_concurrent,
            "per_user_max_concurrent_count": saved.per_user_max_concurrent.len(),
            "default_user_max_queued": saved.default_user_max_queued,
            "per_user_max_queued_count": saved.per_user_max_queued.len(),
            "fair_scheduling": saved.fair_scheduling,
        }),
        ip,
    )
    .await;
    Ok(Json(serde_json::json!({
        "limits": saved,
        "status": status,
    })))
}

pub(super) async fn get_auto_spawn_settings(
    State(state): State<AppState>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let config = state.settings.get_auto_spawn_config().await?;
    Ok(Json(serde_json::json!({ "config": config })))
}

pub(super) async fn update_auto_spawn_settings(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Json(req): Json<AutoSpawnConfig>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_system_admin(&actor)?;
    let saved = state.settings.set_auto_spawn_config(req).await?;
    let ip = extract_client_ip(&state, &headers, Some(peer));
    record_control_audit(
        state.manager.store(),
        Some(&actor),
        "settings.auto_spawn_updated",
        Some("auto_spawn"),
        Some("config"),
        format!(
            "Updated auto-create jobs settings (default_enabled={}, default_depth={}, default_children={}, hard_depth={}, hard_children={}, on_completion={}, next_project_task={})",
            saved.default_enabled,
            saved.default_max_depth,
            saved.default_max_children,
            saved.hard_max_depth,
            saved.hard_max_children,
            saved.auto_spawn_on_completion,
            saved.auto_spawn_next_project_task
        ),
        serde_json::json!({ "config": saved }),
        ip,
    )
    .await;
    Ok(Json(serde_json::json!({ "config": saved })))
}

pub(super) async fn get_slurm_settings(
    State(state): State<AppState>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let resolved = state.slurm_cluster.effective_config().await?;
    Ok(Json(serde_json::json!({ "config": resolved.public })))
}

pub(super) async fn update_slurm_settings(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Json(req): Json<burl_core::UpsertSlurmClusterConfigRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_system_admin(&actor)?;
    let saved = state.settings.set_slurm_cluster_config(req).await?;
    let ip = extract_client_ip(&state, &headers, Some(peer));
    record_control_audit(
        state.manager.store(),
        Some(&actor),
        "settings.slurm_updated",
        Some("slurm_cluster"),
        Some("config"),
        format!(
            "Updated SLURM cluster connector settings (enabled={}, transport={:?}, partition={:?})",
            saved.enabled, saved.transport, saved.partition
        ),
        serde_json::json!({
            "enabled": saved.enabled,
            "transport": saved.transport,
            "ssh_host": saved.ssh_host,
            "partition": saved.partition,
        }),
        ip,
    )
    .await;
    Ok(Json(serde_json::json!({ "config": saved })))
}

pub(super) async fn test_slurm_settings(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
) -> Result<Json<burl_core::SlurmClusterTestResult>, ApiError> {
    require_system_admin(&actor)?;
    let res = state.slurm_cluster.test_connection().await?;
    Ok(Json(res))
}
