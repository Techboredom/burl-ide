mod auth;
mod home;
mod jobs;
mod middleware;
mod nodes;
mod pipelines;
mod preview;
mod projects;
mod provider_auth;
mod settings;
mod workspace;
mod ws;

pub use preview::{preview_domain_dispatch_middleware, preview_port_router};

use crate::forge::ForgeService;
use crate::manager::JobManager;
use crate::metrics::Metrics;
use crate::oidc::OidcService;
use crate::pipelines::PipelineManager;
use crate::preview::{PreviewPolicy, PreviewTicketStore};
use crate::provider_auth::ProviderAuthService;
use crate::pty::PtyManager;
use crate::ratelimit::IpRateLimiter;
use crate::settings::SettingsService;
use crate::webpush::WebPushService;
use axum::extract::{DefaultBodyLimit, Extension, State};
use axum::http::{header, HeaderValue, StatusCode};
use axum::middleware as axum_middleware;
use axum::response::{IntoResponse, Response};
use axum::routing::{any, delete, get, patch, post, put};
use axum::{Json, Router};
use burl_core::{ActorContext, AgentKind, BurlError, DataLayout, JobVisibility, Role};
use burl_store::LATEST_SCHEMA_VERSION;
use serde::Serialize;
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

use crate::auth::PresenceTracker;
use middleware::{
    auth_middleware, auth_rate_limit_middleware, origin_and_host_guard, rate_limit_middleware,
    require_system_admin,
};

#[derive(Clone)]
pub struct AppState {
    pub manager: Arc<JobManager>,
    pub settings: Arc<SettingsService>,
    pub provider_auth: Arc<ProviderAuthService>,
    pub pty: Arc<PtyManager>,
    pub metrics: Arc<Metrics>,
    pub rate_limiter: Arc<IpRateLimiter>,
    pub auth_rate_limiter: Arc<IpRateLimiter>,
    pub shutting_down: Arc<AtomicBool>,
    pub shutdown_token: CancellationToken,
    pub metrics_public: bool,
    pub auth_token: Option<String>,
    pub trusted_auth_header: Option<String>,
    pub trusted_proxy_ips: Arc<Vec<IpAddr>>,
    pub allowed_origins: Arc<Vec<String>>,
    pub is_loopback_bind: bool,
    pub oidc: Option<Arc<OidcService>>,
    pub local_auth_enabled: bool,
    pub password_auth_active: Arc<AtomicBool>,
    pub presence: PresenceTracker,
    pub public_url: Option<String>,
    pub session_ttl_secs: i64,
    pub default_user_role: Role,
    pub pipelines: Arc<PipelineManager>,
    pub forge: Arc<ForgeService>,
    pub preview_policy: PreviewPolicy,
    pub preview_client: reqwest::Client,
    pub preview_tickets: Arc<PreviewTicketStore>,
    pub lsp_semaphore: Arc<tokio::sync::Semaphore>,
    pub webpush: Arc<WebPushService>,
    pub node_fleet: Arc<crate::nodes::NodeFleet>,
    pub slurm_cluster: Arc<crate::slurm_cluster::SlurmClusterService>,
    pub layout: Arc<DataLayout>,
    pub multi_user_mode: bool,
    pub default_visibility: JobVisibility,
    pub ephemeral_job_home: bool,
    pub disable_host_lsp: bool,
    pub max_user_storage_bytes: Option<u64>,
}

impl AppState {
    pub fn auth_required(&self) -> bool {
        self.auth_token.is_some()
            || self.trusted_auth_header.is_some()
            || self.oidc.is_some()
            || self.local_auth_enabled
            || self.password_auth_active.load(Ordering::Relaxed)
    }
}

pub(super) struct ApiError(pub(super) BurlError);

impl From<BurlError> for ApiError {
    fn from(value: BurlError) -> Self {
        Self(value)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let status = match &self.0 {
            BurlError::JobNotFound(_) | BurlError::NotFound(_) => StatusCode::NOT_FOUND,
            BurlError::InvalidRequest(_) => StatusCode::BAD_REQUEST,
            BurlError::InvalidState(_) => StatusCode::CONFLICT,
            BurlError::Unauthorized(_) => StatusCode::UNAUTHORIZED,
            BurlError::Forbidden(_) => StatusCode::FORBIDDEN,
            BurlError::RateLimited(_) => StatusCode::TOO_MANY_REQUESTS,
            BurlError::Agent(_) => StatusCode::BAD_REQUEST,
            BurlError::Runner(_) | BurlError::Store(_) | BurlError::Io(_) => {
                StatusCode::INTERNAL_SERVER_ERROR
            }
        };
        (
            status,
            Json(serde_json::json!({ "error": self.0.to_string() })),
        )
            .into_response()
    }
}

pub(super) fn attachment_response(
    content_type: &str,
    filename: &str,
    body: impl IntoResponse,
) -> Response {
    let mut resp = (StatusCode::OK, body).into_response();
    let ct = HeaderValue::from_str(content_type)
        .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream"));
    let clean_name: String = filename
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        .collect();
    let safe_name = if clean_name.is_empty() {
        "download.bin".to_string()
    } else {
        clean_name
    };
    let disp = HeaderValue::from_str(&format!("attachment; filename=\"{safe_name}\""))
        .unwrap_or_else(|_| HeaderValue::from_static("attachment"));
    resp.headers_mut().insert(header::CONTENT_TYPE, ct);
    resp.headers_mut().insert(header::CONTENT_DISPOSITION, disp);
    resp.headers_mut().insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    resp
}

fn metrics_subrouter(state: &AppState) -> Router<AppState> {
    let mut r = Router::new().route("/metrics", get(prometheus_metrics));
    if !state.metrics_public {
        r = r.route_layer(axum_middleware::from_fn_with_state(
            state.clone(),
            auth_middleware,
        ));
    }
    r.route_layer(axum_middleware::from_fn_with_state(
        state.clone(),
        rate_limit_middleware,
    ))
}

/// Prometheus `/metrics` router (mounted at root `/metrics` as well as `/api/v1/metrics`).
/// Requires authentication when auth is enabled unless `--metrics-public` is set, and is
/// always protected by Host/Origin and rate-limiting middleware.
pub fn metrics_router(state: AppState) -> Router {
    metrics_subrouter(&state)
        .route_layer(axum_middleware::from_fn_with_state(
            state.clone(),
            origin_and_host_guard,
        ))
        .with_state(state)
}

pub fn router(state: AppState) -> Router {
    let auth_public = Router::new()
        .route("/auth/oidc/login", get(auth::oidc_login))
        .route("/auth/oidc/callback", get(auth::oidc_callback))
        .route("/auth/login", post(auth::password_login))
        .route("/auth/token-login", post(auth::token_login))
        .route("/auth/logout", post(auth::logout))
        .route(
            "/webhooks/pipelines/{id}",
            post(pipelines::trigger_pipeline_webhook),
        )
        .route(
            "/webhooks/forge/{id}",
            post(settings::trigger_forge_webhook),
        )
        .route("/worker/jobs/{id}/bridge", get(ws::worker_bridge_ws))
        .route(
            "/worker/jobs/{id}/container-exec",
            post(ws::worker_container_exec),
        )
        .route(
            "/worker/jobs/{id}/spawn-job",
            post(ws::worker_spawn_job),
        )
        .route(
            "/worker/jobs/{id}/slurm/submit",
            post(ws::worker_slurm_submit),
        )
        .route(
            "/worker/jobs/{id}/slurm/jobs",
            get(ws::worker_slurm_list),
        )
        .route(
            "/worker/jobs/{id}/slurm/{slurm_job_id}/status",
            get(ws::worker_slurm_status),
        )
        .route(
            "/worker/jobs/{id}/slurm/{slurm_job_id}/logs",
            get(ws::worker_slurm_logs),
        )
        .route(
            "/worker/jobs/{id}/slurm/{slurm_job_id}/cancel",
            post(ws::worker_slurm_cancel),
        )
        .route("/nodes/connect", get(nodes::node_connect_ws))
        .route(
            "/nodes/jobs/{id}/bundle",
            get(nodes::download_job_bundle)
                .post(nodes::upload_job_bundle)
                .layer(DefaultBodyLimit::max(256 * 1024 * 1024)),
        )
        .route_layer(axum_middleware::from_fn_with_state(
            state.clone(),
            auth_rate_limit_middleware,
        ));

    let protected = Router::new()
        .route("/info", get(server_info))
        .route("/me", get(auth::get_me))
        .route("/me/storage", get(home::get_my_storage))
        .route("/me/home/files", get(home::list_home_files))
        .route(
            "/me/home/file",
            get(home::read_home_file)
                .put(home::write_home_file)
                .delete(home::delete_home_file),
        )
        .route("/me/home/mkdir", post(home::mkdir_home))
        .route("/me/home/rename", post(home::rename_home_path))
        .route("/me/password", post(auth::change_my_password))
        .route(
            "/me/tokens",
            get(auth::list_my_tokens).post(auth::create_my_token),
        )
        .route("/me/tokens/{id}", delete(auth::revoke_my_token))
        .route(
            "/me/templates",
            get(auth::list_my_templates).post(auth::upsert_my_template),
        )
        .route("/me/templates/{id}", delete(auth::delete_my_template))
        .route(
            "/me/push-subscriptions",
            get(auth::list_my_push_subscriptions).post(auth::upsert_my_push_subscription),
        )
        .route(
            "/me/push-subscriptions/test",
            post(auth::test_my_push_subscriptions),
        )
        .route(
            "/me/push-subscriptions/{id}",
            delete(auth::delete_my_push_subscription),
        )
        .route("/users", get(auth::list_users).post(auth::create_user))
        .route("/users/{id}", delete(auth::delete_user))
        .route("/users/{id}/role", patch(auth::update_user_role))
        .route("/users/{id}/password", put(auth::admin_set_user_password))
        .route(
            "/settings/ldap",
            get(auth::get_ldap_settings).put(auth::upsert_ldap_settings),
        )
        .route("/settings/ldap/test", post(auth::test_ldap_settings))
        .route("/audit/events", get(auth::list_control_plane_audit_events))
        .route("/nodes", get(nodes::list_nodes).post(nodes::create_node))
        .route(
            "/nodes/{id}",
            patch(nodes::update_node).delete(nodes::delete_node),
        )
        .route("/notifications/test", post(test_notifications))
        .route("/agents", get(list_agents))
        .route("/jobs", get(jobs::list_jobs).post(jobs::create_job))
        .route("/jobs/{id}", get(jobs::get_job).delete(jobs::delete_job))
        .route("/jobs/{id}/presence", get(jobs::get_job_presence))
        .route("/jobs/{id}/cancel", post(jobs::cancel_job))
        .route("/jobs/{id}/retry", post(jobs::retry_job))
        .route("/jobs/{id}/resume", post(jobs::resume_job))
        .route("/jobs/{id}/checkpoints", get(jobs::list_job_checkpoints))
        .route("/jobs/{id}/rewind", post(jobs::rewind_job))
        .route("/jobs/{id}/pause", post(jobs::pause_job))
        .route("/jobs/{id}/unpause", post(jobs::unpause_job))
        .route("/jobs/{id}/steer", post(jobs::steer_job))
        .route(
            "/jobs/{id}/approvals/{request_id}",
            post(jobs::resolve_approval),
        )
        .route("/jobs/{id}/events", get(ws::list_job_events))
        .route("/jobs/{id}/audit", get(jobs::get_job_audit))
        .route("/jobs/{id}/audit/export", get(jobs::export_job_audit))
        .route("/audit/commands", get(jobs::list_audit_commands))
        .route("/audit/changes", get(jobs::list_audit_changes))
        .route("/audit/export", get(jobs::export_global_audit))
        .route("/jobs/{id}/stream", get(ws::job_stream_ws))
        .route("/jobs/{id}/files", get(workspace::list_files))
        .route("/jobs/{id}/files/index", get(workspace::list_file_index))
        .route("/jobs/{id}/files/search", get(workspace::search_files))
        .route("/jobs/{id}/files/mkdir", post(workspace::mkdir_workspace))
        .route(
            "/jobs/{id}/files/rename",
            post(workspace::rename_workspace_path),
        )
        .route(
            "/jobs/{id}/file",
            get(workspace::read_file)
                .put(workspace::write_file)
                .delete(workspace::delete_workspace_file),
        )
        .route("/jobs/{id}/git/status", get(workspace::git_status))
        .route("/jobs/{id}/git/diff", get(workspace::git_diff))
        .route("/jobs/{id}/git/stage", post(workspace::git_stage))
        .route("/jobs/{id}/git/unstage", post(workspace::git_unstage))
        .route("/jobs/{id}/git/discard", post(workspace::git_discard))
        .route("/jobs/{id}/git/branches", get(workspace::git_branches))
        .route("/jobs/{id}/git/checkout", post(workspace::git_checkout))
        .route("/jobs/{id}/git/fetch", post(workspace::git_fetch))
        .route("/jobs/{id}/git/pull", post(workspace::git_pull))
        .route("/jobs/{id}/git/log", get(workspace::git_log))
        .route("/jobs/{id}/git/commit", post(workspace::git_commit))
        .route("/jobs/{id}/git/push", post(workspace::git_push))
        .route("/jobs/{id}/git/pr", post(workspace::git_create_pr))
        .route("/jobs/{id}/git/forge", get(workspace::git_forge_info))
        .route("/repos", get(workspace::list_repos))
        .route("/repos/clone", post(workspace::clone_repo))
        .route("/repos/{repo_id}", delete(workspace::delete_repo))
        .route("/repos/{repo_id}/files", get(workspace::repo_list_files))
        .route(
            "/repos/{repo_id}/files/index",
            get(workspace::repo_list_file_index),
        )
        .route(
            "/repos/{repo_id}/files/search",
            get(workspace::repo_search_files),
        )
        .route("/repos/{repo_id}/files/mkdir", post(workspace::repo_mkdir))
        .route(
            "/repos/{repo_id}/files/rename",
            post(workspace::repo_rename_path),
        )
        .route(
            "/repos/{repo_id}/file",
            get(workspace::repo_read_file)
                .put(workspace::repo_write_file)
                .delete(workspace::repo_delete_file),
        )
        .route(
            "/repos/{repo_id}/git/status",
            get(workspace::repo_git_status),
        )
        .route("/repos/{repo_id}/git/diff", get(workspace::repo_git_diff))
        .route(
            "/repos/{repo_id}/git/stage",
            post(workspace::repo_git_stage),
        )
        .route(
            "/repos/{repo_id}/git/unstage",
            post(workspace::repo_git_unstage),
        )
        .route(
            "/repos/{repo_id}/git/discard",
            post(workspace::repo_git_discard),
        )
        .route(
            "/repos/{repo_id}/git/branches",
            get(workspace::repo_git_branches),
        )
        .route(
            "/repos/{repo_id}/git/checkout",
            post(workspace::repo_git_checkout),
        )
        .route(
            "/repos/{repo_id}/git/fetch",
            post(workspace::repo_git_fetch),
        )
        .route("/repos/{repo_id}/git/pull", post(workspace::repo_git_pull))
        .route("/repos/{repo_id}/git/log", get(workspace::repo_git_log))
        .route(
            "/repos/{repo_id}/git/commit",
            post(workspace::repo_git_commit),
        )
        .route("/repos/{repo_id}/git/push", post(workspace::repo_git_push))
        .route("/repos/{repo_id}/git/pr", post(workspace::repo_git_create_pr))
        .route(
            "/repos/{repo_id}/git/forge",
            get(workspace::repo_git_forge_info),
        )
        .route(
            "/repos/{repo_id}/lsp/status",
            get(workspace::repo_lsp_status),
        )
        .route(
            "/repos/{repo_id}/lsp/{language}",
            get(workspace::repo_lsp_ws),
        )
        .route(
            "/projects",
            get(projects::list_projects)
                .post(projects::create_project)
                .layer(DefaultBodyLimit::max(72 * 1024 * 1024)),
        )
        .route(
            "/projects/{id}",
            get(projects::get_project)
                .patch(projects::update_project)
                .delete(projects::delete_project),
        )
        .route(
            "/projects/{id}/files/upload",
            post(projects::upload_project_files).layer(DefaultBodyLimit::max(72 * 1024 * 1024)),
        )
        .route(
            "/projects/{id}/jobs/{job_id}/apply",
            post(projects::apply_job_to_project),
        )
        .route(
            "/projects/{id}/tasks",
            get(projects::list_project_tasks).post(projects::create_project_task),
        )
        .route(
            "/projects/{id}/tasks/{task_id}",
            patch(projects::update_project_task).delete(projects::delete_project_task),
        )
        .route(
            "/projects/{id}/tasks/{task_id}/launch",
            post(projects::launch_project_task_job),
        )
        .route("/projects/{id}/files", get(projects::project_list_files))
        .route(
            "/projects/{id}/files/index",
            get(projects::project_list_file_index),
        )
        .route(
            "/projects/{id}/files/search",
            get(projects::project_search_files),
        )
        .route(
            "/projects/{id}/files/mkdir",
            post(projects::project_mkdir),
        )
        .route(
            "/projects/{id}/files/rename",
            post(projects::project_rename_path),
        )
        .route(
            "/projects/{id}/file",
            get(projects::project_read_file)
                .put(projects::project_write_file)
                .delete(projects::project_delete_file),
        )
        .route(
            "/projects/{id}/git/status",
            get(projects::project_git_status),
        )
        .route("/projects/{id}/git/diff", get(projects::project_git_diff))
        .route(
            "/projects/{id}/git/stage",
            post(projects::project_git_stage),
        )
        .route(
            "/projects/{id}/git/unstage",
            post(projects::project_git_unstage),
        )
        .route(
            "/projects/{id}/git/discard",
            post(projects::project_git_discard),
        )
        .route(
            "/projects/{id}/git/branches",
            get(projects::project_git_branches),
        )
        .route(
            "/projects/{id}/git/checkout",
            post(projects::project_git_checkout),
        )
        .route(
            "/projects/{id}/git/fetch",
            post(projects::project_git_fetch),
        )
        .route("/projects/{id}/git/pull", post(projects::project_git_pull))
        .route("/projects/{id}/git/log", get(projects::project_git_log))
        .route(
            "/projects/{id}/git/commit",
            post(projects::project_git_commit),
        )
        .route("/projects/{id}/git/push", post(projects::project_git_push))
        .route(
            "/projects/{id}/git/pr",
            post(projects::project_git_create_pr),
        )
        .route(
            "/projects/{id}/git/forge",
            get(projects::project_git_forge_info),
        )
        .route(
            "/projects/{id}/lsp/status",
            get(projects::project_lsp_status),
        )
        .route(
            "/projects/{id}/lsp/{language}",
            get(projects::project_lsp_ws),
        )
        .route("/models", get(settings::discover_models))
        .route(
            "/settings/git-credentials",
            get(settings::list_git_credentials).post(settings::upsert_git_credential),
        )
        .route(
            "/settings/git-credentials/{id}",
            delete(settings::delete_git_credential),
        )
        .route(
            "/settings/providers",
            get(settings::list_providers).post(settings::upsert_provider),
        )
        .route(
            "/settings/providers/{id}",
            delete(settings::delete_provider),
        )
        .route(
            "/settings/providers/{id}/test",
            post(settings::test_provider),
        )
        .route(
            "/settings/provider-accounts",
            get(provider_auth::list_provider_accounts),
        )
        .route(
            "/settings/provider-accounts/{provider}",
            delete(provider_auth::delete_provider_account),
        )
        .route(
            "/settings/provider-accounts/{provider}/oauth/start",
            post(provider_auth::start_provider_oauth),
        )
        .route(
            "/settings/provider-accounts/oauth/{flow_id}/poll",
            post(provider_auth::poll_provider_oauth),
        )
        .route(
            "/settings/provider-accounts/oauth/{flow_id}/complete",
            post(provider_auth::complete_provider_oauth),
        )
        .route(
            "/settings/provider-accounts/{provider}/import",
            post(provider_auth::import_provider_account),
        )
        .route(
            "/settings/provider-accounts/{provider}/sync",
            post(provider_auth::sync_provider_account),
        )
        .route(
            "/settings/provider-accounts/{provider}/cli-login/ws",
            get(provider_auth::cli_login_ws),
        )
        .route("/settings/runtimes", get(settings::list_runtimes))
        .route("/settings/runtimes/{kind}", put(settings::upsert_runtime))
        .route(
            "/settings/runtimes/{kind}/test",
            post(settings::test_runtime),
        )
        .route(
            "/settings/runtime-plugins",
            get(settings::list_runtime_plugins).post(settings::upsert_runtime_plugin),
        )
        .route(
            "/settings/runtime-plugins/{id}",
            delete(settings::delete_runtime_plugin),
        )
        .route(
            "/settings/runtime-plugins/{id}/test",
            post(settings::test_runtime_plugin),
        )
        .route(
            "/settings/cli-config/{tool}",
            get(settings::read_cli_config).put(settings::write_cli_config),
        )
        .route(
            "/settings/cli-config/{tool}/sync",
            post(settings::sync_cli_config),
        )
        .route(
            "/settings/policies",
            get(settings::list_policies).post(settings::upsert_policy),
        )
        .route("/settings/policies/reset", post(settings::reset_policies))
        .route("/settings/policies/{id}", delete(settings::delete_policy))
        .route(
            "/settings/mcp-servers",
            get(settings::list_mcp_servers).post(settings::upsert_mcp_server),
        )
        .route(
            "/settings/mcp-servers/{id}",
            delete(settings::delete_mcp_server),
        )
        .route(
            "/settings/mcp-servers/{id}/test",
            post(settings::test_mcp_server),
        )
        .route(
            "/settings/knowledge-sources",
            get(settings::list_knowledge_sources).post(settings::upsert_knowledge_source),
        )
        .route(
            "/settings/knowledge-sources/{id}",
            delete(settings::delete_knowledge_source),
        )
        .route(
            "/settings/knowledge-sources/{id}/test",
            post(settings::test_knowledge_source),
        )
        .route(
            "/forge/integrations",
            get(settings::list_forge_integrations).post(settings::upsert_forge_integration),
        )
        .route(
            "/forge/integrations/{id}",
            delete(settings::delete_forge_integration),
        )
        .route(
            "/forge/integrations/{id}/rotate",
            post(settings::rotate_forge_integration_secret),
        )
        .route("/pipelines/templates", get(pipelines::list_pipeline_templates))
        .route("/pipelines/import", post(pipelines::import_repo_pipelines))
        .route(
            "/pipelines",
            get(pipelines::list_pipelines).post(pipelines::create_pipeline),
        )
        .route(
            "/pipelines/{id}",
            get(pipelines::get_pipeline)
                .put(pipelines::update_pipeline)
                .delete(pipelines::delete_pipeline),
        )
        .route(
            "/pipelines/{id}/webhook/rotate",
            post(pipelines::rotate_pipeline_webhook),
        )
        .route(
            "/pipelines/{id}/runs",
            get(pipelines::list_runs_for_pipeline).post(pipelines::trigger_pipeline_run),
        )
        .route("/pipeline-runs", get(pipelines::list_all_pipeline_runs))
        .route(
            "/pipeline-runs/{run_id}",
            get(pipelines::get_pipeline_run_detail),
        )
        .route(
            "/pipeline-runs/{run_id}/cancel",
            post(pipelines::cancel_pipeline_run),
        )
        .route(
            "/pipeline-runs/{run_id}/steps/{step_key}/approve",
            post(pipelines::approve_pipeline_step),
        )
        .route(
            "/pipeline-runs/{run_id}/artifacts",
            get(pipelines::list_pipeline_run_artifacts),
        )
        .route(
            "/artifacts/{artifact_id}/download",
            get(pipelines::download_pipeline_artifact),
        )
        .route("/jobs/{id}/ports", get(preview::list_job_ports))
        .route(
            "/jobs/{id}/preview/{port}/ticket",
            post(preview::create_preview_ticket),
        )
        .route("/jobs/{id}/preview/{port}", any(preview::preview_proxy_root))
        .route("/jobs/{id}/preview/{port}/", any(preview::preview_proxy_slash))
        .route(
            "/jobs/{id}/preview/{port}/{*path}",
            any(preview::preview_proxy_path),
        )
        .route("/jobs/{id}/lsp/status", get(workspace::get_job_lsp_status))
        .route("/jobs/{id}/lsp/{language}", get(workspace::job_lsp_ws))
        .route(
            "/comparisons",
            get(jobs::list_comparisons).post(jobs::create_comparison),
        )
        .route(
            "/comparisons/{id}",
            get(jobs::get_comparison).delete(jobs::delete_comparison),
        )
        .route(
            "/comparisons/{id}/promote",
            post(jobs::promote_comparison_winner),
        )
        .route("/analytics/usage", get(settings::get_usage_analytics))
        .route(
            "/analytics/usage/export",
            get(settings::export_usage_analytics_csv),
        )
        .route(
            "/settings/spend-limits",
            get(settings::get_spend_limits).put(settings::update_spend_limits),
        )
        .route(
            "/settings/job-limits",
            get(settings::get_job_limits).put(settings::update_job_limits),
        )
        .route(
            "/settings/workspace",
            get(settings::get_workspace_location).put(settings::update_workspace_location),
        )
        .route(
            "/settings/auto-spawn",
            get(settings::get_auto_spawn_settings).put(settings::update_auto_spawn_settings),
        )
        .route(
            "/settings/slurm",
            get(settings::get_slurm_settings).put(settings::update_slurm_settings),
        )
        .route(
            "/settings/slurm/test",
            post(settings::test_slurm_settings),
        )
        .route("/jobs/{id}/terminal", get(ws::terminal_ws))
        .route("/stream", get(ws::dashboard_stream_ws))
        .route_layer(axum_middleware::from_fn_with_state(
            state.clone(),
            auth_middleware,
        ))
        .route_layer(axum_middleware::from_fn_with_state(
            state.clone(),
            rate_limit_middleware,
        ));

    Router::new()
        .route("/health", get(health))
        .route("/health/live", get(health_live))
        .route("/health/ready", get(health_ready))
        .merge(metrics_subrouter(&state))
        .merge(auth_public)
        .merge(protected)
        .route_layer(axum_middleware::from_fn_with_state(
            state.clone(),
            origin_and_host_guard,
        ))
        .with_state(state)
}

// ---------------------------------------------------------------------------
// Health, Metrics & Server Info
// ---------------------------------------------------------------------------

#[derive(Serialize)]
struct HealthResponse {
    status: &'static str,
    version: &'static str,
    auth_required: bool,
    oidc_enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    oidc_provider_name: Option<String>,
    local_auth_enabled: bool,
    ldap_enabled: bool,
    password_login_enabled: bool,
    db_ok: bool,
    shutting_down: bool,
}

async fn ping_store_with_timeout(state: &AppState) -> bool {
    tokio::time::timeout(Duration::from_secs(3), state.manager.store().ping())
        .await
        .map(|res| res.is_ok())
        .unwrap_or(false)
}

async fn health(State(state): State<AppState>) -> (StatusCode, Json<HealthResponse>) {
    let shutting_down = state.shutting_down.load(Ordering::SeqCst);
    let db_ok = ping_store_with_timeout(&state).await;
    let healthy = !shutting_down && db_ok;
    let code = if healthy {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    let ldap_enabled = if db_ok {
        state.settings.ldap_enabled().await
    } else {
        false
    };
    let has_pw_users = if db_ok {
        state.manager.store().has_password_users().await.unwrap_or(false)
    } else {
        false
    };
    let local_auth_enabled = state.local_auth_enabled || has_pw_users;
    let password_login_enabled = local_auth_enabled || ldap_enabled;
    if password_login_enabled {
        state.password_auth_active.store(true, Ordering::Relaxed);
    }
    (
        code,
        Json(HealthResponse {
            status: if healthy { "ok" } else { "unhealthy" },
            version: env!("CARGO_PKG_VERSION"),
            auth_required: state.auth_required(),
            oidc_enabled: state.oidc.is_some(),
            oidc_provider_name: state
                .oidc
                .as_ref()
                .map(|o| o.config().provider_name.clone()),
            local_auth_enabled,
            ldap_enabled,
            password_login_enabled,
            db_ok,
            shutting_down,
        }),
    )
}

async fn health_live() -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "status": "ok",
        "version": env!("CARGO_PKG_VERSION"),
    }))
}

async fn health_ready(State(state): State<AppState>) -> (StatusCode, Json<serde_json::Value>) {
    let shutting_down = state.shutting_down.load(Ordering::SeqCst);
    if shutting_down {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({
                "status": "draining",
                "db_ok": false,
                "shutting_down": true,
            })),
        );
    }

    let db_ok = ping_store_with_timeout(&state).await;
    if db_ok {
        (
            StatusCode::OK,
            Json(serde_json::json!({
                "status": "ready",
                "db_ok": true,
                "shutting_down": false,
            })),
        )
    } else {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({
                "status": "not_ready",
                "db_ok": false,
                "shutting_down": false,
            })),
        )
    }
}

async fn prometheus_metrics(State(state): State<AppState>) -> Result<Response, ApiError> {
    let snapshot = state.manager.store().metrics_snapshot().await?;
    let schema_version = state
        .manager
        .store()
        .applied_migrations()
        .await
        .ok()
        .and_then(|v| v.last().map(|m| m.version))
        .unwrap_or(LATEST_SCHEMA_VERSION);

    let body = state.metrics.render_prometheus(
        &snapshot,
        schema_version,
        state.manager.runner_name(),
        state.manager.store().backend_name(),
    );
    let mut resp = (StatusCode::OK, body).into_response();
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; version=0.0.4; charset=utf-8"),
    );
    Ok(resp)
}

#[derive(Serialize)]
struct ServerInfoResponse {
    version: &'static str,
    default_repo_path: String,
    startup_default_repo_path: String,
    runner: &'static str,
    store: &'static str,
    notifications_enabled: bool,
    max_concurrent_jobs: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_concurrent_jobs_per_user: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_queued_jobs_per_user: Option<usize>,
    fair_scheduling: bool,
    active_jobs_count: usize,
    queued_jobs_count: usize,
    default_max_turns: Option<u32>,
    default_max_cost_usd: Option<f64>,
    schema_version: i64,
    max_job_age_secs: Option<u64>,
    max_audit_age_secs: Option<u64>,
    audit_webhook_enabled: bool,
    max_jobs: Option<usize>,
    rate_limit_rps: f64,
    k8s_pvc_mounted: bool,
    encryption_source: &'static str,
    multi_user: bool,
    oidc_enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    oidc_provider_name: Option<String>,
    local_auth_enabled: bool,
    ldap_enabled: bool,
    password_login_enabled: bool,
    artifact_storage_kind: &'static str,
    preview_enabled: bool,
    preview_isolation_mode: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    preview_domain: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    preview_port: Option<u16>,
    connected_nodes: usize,
    local_sandbox: &'static str,
    multi_user_mode: bool,
    default_visibility: &'static str,
    ephemeral_job_home: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_user_storage_mb: Option<u64>,
}

async fn server_info(State(state): State<AppState>) -> Json<ServerInfoResponse> {
    let schema_version = state
        .manager
        .store()
        .applied_migrations()
        .await
        .ok()
        .and_then(|v| v.last().map(|m| m.version))
        .unwrap_or(LATEST_SCHEMA_VERSION);

    let ldap_enabled = state.settings.ldap_enabled().await;
    let has_pw_users = state.manager.store().has_password_users().await.unwrap_or(false);
    let local_auth_enabled = state.local_auth_enabled || has_pw_users;
    let queue_snap = state.manager.job_queue_status(None);
    let effective_default_path = state.manager.effective_default_repo_path().await;

    Json(ServerInfoResponse {
        version: env!("CARGO_PKG_VERSION"),
        default_repo_path: effective_default_path.display().to_string(),
        startup_default_repo_path: state
            .manager
            .startup_default_repo_path()
            .display()
            .to_string(),
        runner: state.manager.runner_name(),
        store: state.manager.store().backend_name(),
        notifications_enabled: state.manager.notifier().is_enabled(),
        max_concurrent_jobs: state.manager.max_concurrent_jobs(),
        max_concurrent_jobs_per_user: state.manager.max_concurrent_jobs_per_user(),
        max_queued_jobs_per_user: state.manager.max_queued_jobs_per_user(),
        fair_scheduling: state.manager.fair_scheduling(),
        active_jobs_count: queue_snap.active_total,
        queued_jobs_count: queue_snap.queued_total,
        default_max_turns: state.manager.default_max_turns(),
        default_max_cost_usd: state.manager.default_max_cost_usd(),
        schema_version,
        max_job_age_secs: state.manager.max_job_age_secs(),
        max_audit_age_secs: state.manager.max_audit_age_secs(),
        audit_webhook_enabled: state.manager.audit().webhook_enabled(),
        max_jobs: state.manager.max_jobs(),
        rate_limit_rps: state.rate_limiter.rps(),
        k8s_pvc_mounted: state.manager.k8s_pvc_mounted(),
        encryption_source: state.settings.encryption_source(),
        multi_user: true,
        oidc_enabled: state.oidc.is_some(),
        oidc_provider_name: state
            .oidc
            .as_ref()
            .map(|o| o.config().provider_name.clone()),
        local_auth_enabled,
        ldap_enabled,
        password_login_enabled: local_auth_enabled || ldap_enabled,
        artifact_storage_kind: state.pipelines.artifacts().storage_kind().as_str(),
        preview_enabled: state.preview_policy.enabled,
        preview_isolation_mode: state.preview_policy.isolation_mode(),
        preview_domain: state.preview_policy.preview_domain.clone(),
        preview_port: state.preview_policy.preview_port,
        connected_nodes: state.node_fleet.connected_node_count().await,
        local_sandbox: state.manager.local_sandbox_kind(),
        multi_user_mode: state.multi_user_mode,
        default_visibility: state.default_visibility.as_str(),
        ephemeral_job_home: state.ephemeral_job_home,
        max_user_storage_mb: state.max_user_storage_bytes.map(|b| b / (1024 * 1024)),
    })
}

async fn test_notifications(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_system_admin(&actor)?;
    match state.manager.notifier().send_test_ping().await {
        Ok(channels) => Ok(Json(serde_json::json!({
            "ok": true,
            "delivered": channels,
        }))),
        Err(msg) => Err(ApiError(BurlError::InvalidRequest(msg))),
    }
}

async fn list_agents(State(state): State<AppState>) -> Json<serde_json::Value> {
    let mut presets = burl_agent::list_presets();
    let runtime_cfgs = state
        .settings
        .list_runtime_configs()
        .await
        .unwrap_or_default();
    let native_routing = state.settings.resolve_native_routing(None, None).await;

    for preset in &mut presets {
        if preset.kind == AgentKind::Native {
            if let Some(ref rt) = native_routing {
                preset.available = true;
                let mut label = if let Some(ref orch) = rt.orchestrator_provider {
                    format!(
                        "Orchestrator: {} → Worker: {}",
                        orch.model, rt.primary.model
                    )
                } else {
                    format!("{:?} · {}", rt.primary.provider, rt.primary.model)
                };
                if !rt.fallbacks.is_empty() {
                    label.push_str(&format!(" (+{} fallback)", rt.fallbacks.len()));
                }
                if let Some(ref fast) = rt.fast_provider {
                    label.push_str(&format!(" · fast: {}", fast.model));
                }
                preset.resolved_binary = Some(label);
            }
        } else if let Some(rc) = runtime_cfgs.iter().find(|c| c.kind == preset.kind) {
            if let Some(ref bin) = rc.binary_path {
                if preset.kind == AgentKind::Acp {
                    if let Some((prog, args)) = burl_agent::acp::resolve_acp_command(Some(bin)) {
                        preset.available = true;
                        preset.resolved_binary = Some(if args.is_empty() {
                            prog
                        } else {
                            format!("{prog} {}", args.join(" "))
                        });
                    }
                } else if let Some(found) = burl_agent::resolve_binary(preset.kind, Some(bin)) {
                    preset.available = true;
                    preset.resolved_binary = Some(found.display().to_string());
                }
            }
        }
    }

    for (plugin_def, source) in state.settings.list_enabled_runtime_plugin_defs().await {
        presets.push(burl_agent::plugin::plugin_to_preset_info(
            &plugin_def,
            &source,
        ));
    }

    let native_rt = runtime_cfgs.iter().find(|c| c.kind == AgentKind::Native);
    let active_profile = native_rt
        .and_then(|c| c.system_prompt_profile.as_deref())
        .or_else(|| {
            native_routing
                .as_ref()
                .and_then(|r| r.system_prompt_profile.as_deref())
        })
        .unwrap_or("default")
        .to_string();
    let custom_default = native_rt
        .and_then(|c| c.system_prompt.clone())
        .or_else(|| {
            native_routing
                .as_ref()
                .and_then(|r| r.custom_system_prompt.clone())
        });
    let replace_default = native_rt
        .map(|c| c.system_prompt_replace)
        .unwrap_or_else(|| native_routing.as_ref().is_some_and(|r| r.system_prompt_replace));
    let builtin_prompt = burl_agent::native::default_system_prompt_for_profile(&active_profile);
    let effective_default_prompt = match custom_default.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(custom) if replace_default => custom.to_string(),
        Some(custom) => format!("{builtin_prompt}\n\n## Custom Instructions\n{custom}"),
        None => builtin_prompt.to_string(),
    };
    let builtin_system_prompts: std::collections::BTreeMap<&'static str, &'static str> =
        burl_agent::native::builtin_system_prompt_profiles()
            .into_iter()
            .collect();

    Json(serde_json::json!({
        "agents": presets,
        "native_system_prompt": {
            "profile": active_profile,
            "custom_prompt": custom_default,
            "replace_default": replace_default,
            "effective_prompt": effective_default_prompt,
            "builtin_prompts": builtin_system_prompts,
        },
    }))
}

#[cfg(test)]
mod tests {
    use super::auth::sanitize_return_to;
    use super::middleware::{
        check_actor_scope, is_loopback_authority, origin_is_allowed,
        should_enforce_loopback_host_guard,
    };
    use axum::http::Method;
    use burl_core::{ActorContext, AuthMethod, Role, User};
    use chrono::Utc;
    use uuid::Uuid;

    #[test]
    fn loopback_authority_check_handles_ports_and_rejects_rebind_domains() {
        assert!(is_loopback_authority("127.0.0.1:3080"));
        assert!(is_loopback_authority("localhost:3080"));
        assert!(is_loopback_authority("[::1]:3080"));
        assert!(is_loopback_authority("localhost"));

        assert!(!is_loopback_authority("evil-rebind.example.com:3080"));
        assert!(!is_loopback_authority("127.0.0.1.evil.com:3080"));
    }

    #[test]
    fn loopback_host_guard_disabled_when_auth_configured() {
        assert!(should_enforce_loopback_host_guard(
            true, false, false, false
        ));
        assert!(!should_enforce_loopback_host_guard(
            true, true, false, false
        ));
        assert!(!should_enforce_loopback_host_guard(
            true, false, true, false
        ));
        assert!(!should_enforce_loopback_host_guard(
            true, false, false, true
        ));
        assert!(!should_enforce_loopback_host_guard(
            false, false, false, false
        ));
    }

    #[test]
    fn origin_validation_blocks_cross_site_null_and_cross_port_loopback() {
        let allow: Vec<String> = vec!["https://burl.corp.internal".to_string()];

        // Same-origin (exact host+port match) & explicit allowlist are permitted
        assert!(origin_is_allowed(
            "http://127.0.0.1:3080",
            Some("127.0.0.1:3080"),
            &allow,
        ));
        assert!(origin_is_allowed(
            "https://burl.corp.internal",
            Some("10.0.0.5:3080"),
            &allow,
        ));

        // Cross-port loopback is rejected unless explicitly in allowed_origins (H-03)
        assert!(!origin_is_allowed(
            "http://localhost:5173",
            Some("127.0.0.1:3080"),
            &allow,
        ));
        assert!(!origin_is_allowed(
            "http://127.0.0.1:3081",
            Some("127.0.0.1:3080"),
            &allow,
        ));

        // Explicit dev allowlist permits Vite dev server
        let dev_allow = vec!["http://localhost:5173".to_string()];
        assert!(origin_is_allowed(
            "http://localhost:5173",
            Some("127.0.0.1:3080"),
            &dev_allow,
        ));

        // Drive-by external, malformed, and sandboxed `null` origins blocked
        assert!(!origin_is_allowed(
            "https://evil.example",
            Some("127.0.0.1:3080"),
            &allow,
        ));
        assert!(!origin_is_allowed("null", Some("127.0.0.1:3080"), &allow));
        assert!(!origin_is_allowed(
            "http://127.0.0.1:3080/evil",
            Some("127.0.0.1:3080"),
            &allow,
        ));
    }

    #[test]
    fn sanitize_return_to_rejects_open_redirects_and_api_paths() {
        assert_eq!(sanitize_return_to(None), "/");
        assert_eq!(sanitize_return_to(Some("/")), "/");
        assert_eq!(sanitize_return_to(Some("/jobs/123")), "/jobs/123");
        assert_eq!(sanitize_return_to(Some("//evil.example")), "/");
        assert_eq!(sanitize_return_to(Some("/\\evil.example")), "/");
        assert_eq!(sanitize_return_to(Some("https://evil.example")), "/");
        assert_eq!(sanitize_return_to(Some("/api/v1/auth/logout")), "/");
        assert_eq!(sanitize_return_to(Some("/jobs\r\nSet-Cookie: a=b")), "/");
        assert_eq!(sanitize_return_to(Some("/../etc/passwd")), "/");
    }

    #[test]
    fn pat_scope_enforcement_blocks_unscoped_mutations_and_admin_endpoints() {
        let user = User {
            id: Uuid::new_v4(),
            username: "alice".to_string(),
            display_name: "Alice".to_string(),
            email: None,
            avatar_url: None,
            role: Role::Admin,
            auth_source: "local".to_string(),
            oidc_subject: None,
            oidc_issuer: None,
            ldap_dn: None,
            has_password: false,
            disabled: false,
            created_at: Utc::now(),
            last_login_at: None,
        };

        let read_only = ActorContext::from_user_with_scopes(
            &user,
            AuthMethod::ApiToken,
            vec!["jobs:read".to_string()],
        );
        assert!(check_actor_scope(&read_only, &Method::GET, "/jobs").is_ok());
        assert!(check_actor_scope(&read_only, &Method::POST, "/jobs").is_err());
        assert!(check_actor_scope(&read_only, &Method::GET, "/jobs/123/terminal").is_err());
        assert!(check_actor_scope(&read_only, &Method::GET, "/users").is_err());
        assert!(check_actor_scope(&read_only, &Method::POST, "/me/tokens").is_err());

        let jobs_rw = ActorContext::from_user_with_scopes(
            &user,
            AuthMethod::ApiToken,
            vec!["jobs:write".to_string()],
        );
        assert!(check_actor_scope(&jobs_rw, &Method::GET, "/jobs").is_ok());
        assert!(check_actor_scope(&jobs_rw, &Method::POST, "/jobs").is_ok());
        assert!(check_actor_scope(&jobs_rw, &Method::GET, "/jobs/123/terminal").is_ok());
        assert!(check_actor_scope(&jobs_rw, &Method::GET, "/users").is_err());

        let full_session = ActorContext::from_user(&user, AuthMethod::SessionCookie);
        assert!(check_actor_scope(&full_session, &Method::POST, "/users").is_ok());
    }
}
