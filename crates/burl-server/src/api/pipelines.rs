use super::middleware::{extract_client_ip, require_create_jobs};
use super::{attachment_response, ApiError, AppState};
use crate::auth::record_control_audit;
use crate::pipelines::{
    ApprovePipelineStepRequest, TriggerPipelineRunRequest, UpsertPipelineRequest,
};
use axum::body::Bytes;
use axum::extract::connect_info::ConnectInfo;
use axum::extract::{Extension, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use burl_core::{starter_pipeline_templates, ActorContext, BurlError, PipelineTriggerKind};
use serde::Deserialize;
use std::collections::HashSet;
use std::net::SocketAddr;
use uuid::Uuid;

// ---------------------------------------------------------------------------
// Phase 10: Pipelines (DAGs), Artifacts & Triggers
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub(super) struct ImportPipelinesRequest {
    #[serde(default)]
    repo_path: String,
}

#[derive(Debug, Deserialize)]
pub(super) struct ListPipelineRunsQuery {
    #[serde(default)]
    pipeline_id: Option<Uuid>,
    #[serde(default)]
    limit: Option<usize>,
}

async fn load_pipeline_for_view(
    state: &AppState,
    actor: &ActorContext,
    id: Uuid,
) -> Result<burl_core::Pipeline, ApiError> {
    let pipeline = state
        .pipelines
        .get_pipeline(id)
        .await?
        .ok_or_else(|| BurlError::NotFound(format!("pipeline '{id}' not found")))?;
    if !actor
        .role
        .can_view_job(pipeline.visibility, actor.owns_job(pipeline.created_by))
    {
        return Err(ApiError(BurlError::Forbidden(
            "you do not have permission to access this private pipeline".to_string(),
        )));
    }
    Ok(pipeline)
}

async fn load_pipeline_for_write(
    state: &AppState,
    actor: &ActorContext,
    id: Uuid,
) -> Result<burl_core::Pipeline, ApiError> {
    let pipeline = state
        .pipelines
        .get_pipeline(id)
        .await?
        .ok_or_else(|| BurlError::NotFound(format!("pipeline '{id}' not found")))?;
    if !actor
        .role
        .can_write_job(actor.owns_job(pipeline.created_by))
    {
        return Err(ApiError(BurlError::Forbidden(
            "you do not have permission to modify this pipeline".to_string(),
        )));
    }
    Ok(pipeline)
}

async fn load_pipeline_run_for_view(
    state: &AppState,
    actor: &ActorContext,
    run_id: Uuid,
) -> Result<burl_core::PipelineRun, ApiError> {
    let run = state
        .manager
        .store()
        .get_pipeline_run(run_id)
        .await?
        .ok_or_else(|| BurlError::NotFound(format!("pipeline run '{run_id}' not found")))?;
    if !actor
        .role
        .can_view_job(run.visibility, actor.owns_job(run.created_by))
    {
        return Err(ApiError(BurlError::Forbidden(
            "you do not have permission to view this private pipeline run".to_string(),
        )));
    }
    // Also verify visibility of the parent pipeline if it still exists (H-04 defense-in-depth).
    if let Some(pipeline) = state.pipelines.get_pipeline(run.pipeline_id).await? {
        if !actor
            .role
            .can_view_job(pipeline.visibility, actor.owns_job(pipeline.created_by))
        {
            return Err(ApiError(BurlError::Forbidden(
                "you do not have permission to view runs of this private pipeline".to_string(),
            )));
        }
    }
    Ok(run)
}

async fn load_pipeline_run_for_approve_or_halt(
    state: &AppState,
    actor: &ActorContext,
    run_id: Uuid,
) -> Result<burl_core::PipelineRun, ApiError> {
    let run = load_pipeline_run_for_view(state, actor, run_id).await?;
    if !actor
        .role
        .can_approve_or_halt_job(run.visibility, actor.owns_job(run.created_by))
    {
        return Err(ApiError(BurlError::Forbidden(
            "you do not have permission to approve or halt this pipeline run".to_string(),
        )));
    }
    Ok(run)
}

pub(super) async fn list_pipeline_templates() -> impl IntoResponse {
    Json(serde_json::json!({
        "templates": starter_pipeline_templates(),
    }))
}

pub(super) async fn list_pipelines(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
) -> Result<impl IntoResponse, ApiError> {
    let all = state.pipelines.list_pipelines().await?;
    let visible: Vec<_> = all
        .into_iter()
        .filter(|p| actor.role.can_view_job(p.visibility, actor.owns_job(p.created_by)))
        .collect();
    Ok(Json(serde_json::json!({ "pipelines": visible })))
}

pub(super) async fn get_pipeline(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
) -> Result<impl IntoResponse, ApiError> {
    let pipeline = load_pipeline_for_view(&state, &actor, id).await?;
    let layers = burl_core::topological_layers(&pipeline.definition).unwrap_or_default();
    Ok(Json(serde_json::json!({
        "pipeline": pipeline,
        "layers": layers,
    })))
}

pub(super) async fn create_pipeline(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Json(req): Json<UpsertPipelineRequest>,
) -> Result<impl IntoResponse, ApiError> {
    require_create_jobs(&actor)?;
    let res = state.pipelines.create_pipeline(req, &actor).await?;
    let ip = extract_client_ip(&state, &headers, Some(peer));
    record_control_audit(
        state.manager.store(),
        Some(&actor),
        "pipeline.created",
        Some("pipeline"),
        Some(&res.pipeline.id.to_string()),
        format!("Created pipeline '{}'", res.pipeline.name),
        serde_json::json!({
            "steps": res.pipeline.definition.steps.len(),
            "schedule_cron": res.pipeline.schedule_cron,
            "webhook_enabled": res.pipeline.webhook_enabled,
        }),
        ip,
    )
    .await;
    Ok((StatusCode::CREATED, Json(res)))
}

pub(super) async fn update_pipeline(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(id): Path<Uuid>,
    Json(req): Json<UpsertPipelineRequest>,
) -> Result<impl IntoResponse, ApiError> {
    let _existing = load_pipeline_for_write(&state, &actor, id).await?;
    let res = state.pipelines.update_pipeline(id, req, &actor).await?;
    let ip = extract_client_ip(&state, &headers, Some(peer));
    record_control_audit(
        state.manager.store(),
        Some(&actor),
        "pipeline.updated",
        Some("pipeline"),
        Some(&id.to_string()),
        format!("Updated pipeline '{}'", res.pipeline.name),
        serde_json::json!({ "steps": res.pipeline.definition.steps.len() }),
        ip,
    )
    .await;
    Ok(Json(res))
}

pub(super) async fn delete_pipeline(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(id): Path<Uuid>,
) -> Result<impl IntoResponse, ApiError> {
    let existing = load_pipeline_for_write(&state, &actor, id).await?;
    let deleted = state.pipelines.delete_pipeline(id).await?;
    if deleted {
        let ip = extract_client_ip(&state, &headers, Some(peer));
        record_control_audit(
            state.manager.store(),
            Some(&actor),
            "pipeline.deleted",
            Some("pipeline"),
            Some(&id.to_string()),
            format!("Deleted pipeline '{}'", existing.name),
            serde_json::json!({}),
            ip,
        )
        .await;
    }
    Ok(Json(serde_json::json!({ "deleted": deleted })))
}

pub(super) async fn import_repo_pipelines(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Json(req): Json<ImportPipelinesRequest>,
) -> Result<impl IntoResponse, ApiError> {
    require_create_jobs(&actor)?;
    let imported = state
        .pipelines
        .import_repo_pipelines(&req.repo_path, &actor)
        .await?;
    let ip = extract_client_ip(&state, &headers, Some(peer));
    record_control_audit(
        state.manager.store(),
        Some(&actor),
        "pipeline.imported",
        Some("repo"),
        Some(&req.repo_path),
        format!("Imported {} pipeline(s) from .burl/pipelines", imported.len()),
        serde_json::json!({ "count": imported.len() }),
        ip,
    )
    .await;
    Ok(Json(serde_json::json!({ "pipelines": imported })))
}

pub(super) async fn rotate_pipeline_webhook(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(id): Path<Uuid>,
) -> Result<impl IntoResponse, ApiError> {
    let _existing = load_pipeline_for_write(&state, &actor, id).await?;
    let (pipeline, webhook_secret) = state.pipelines.rotate_webhook_secret(id).await?;
    let ip = extract_client_ip(&state, &headers, Some(peer));
    record_control_audit(
        state.manager.store(),
        Some(&actor),
        "pipeline.webhook_rotated",
        Some("pipeline"),
        Some(&id.to_string()),
        format!("Rotated inbound webhook secret for '{}'", pipeline.name),
        serde_json::json!({}),
        ip,
    )
    .await;
    Ok(Json(serde_json::json!({
        "pipeline": pipeline,
        "webhook_secret": webhook_secret,
    })))
}

pub(super) async fn trigger_pipeline_webhook(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    body: Bytes,
) -> Result<impl IntoResponse, ApiError> {
    let sig = headers
        .get("x-hub-signature-256")
        .or_else(|| headers.get("x-burl-signature-256"))
        .and_then(|v| v.to_str().ok());
    let delivery = headers
        .get("x-burl-delivery")
        .or_else(|| headers.get("x-github-delivery"))
        .and_then(|v| v.to_str().ok());
    let event = headers
        .get("x-github-event")
        .or_else(|| headers.get("x-burl-event"))
        .and_then(|v| v.to_str().ok());

    let detail = state
        .pipelines
        .verify_and_trigger_webhook(id, &body, sig, delivery, event)
        .await?;
    let ip = extract_client_ip(&state, &headers, Some(peer));
    record_control_audit(
        state.manager.store(),
        None,
        "pipeline.webhook_triggered",
        Some("pipeline_run"),
        Some(&detail.run.id.to_string()),
        format!("Webhook triggered pipeline '{}'", detail.run.pipeline_name),
        serde_json::json!({ "pipeline_id": id, "event": event }),
        ip,
    )
    .await;
    Ok((StatusCode::ACCEPTED, Json(detail)))
}

pub(super) async fn list_runs_for_pipeline(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
) -> Result<impl IntoResponse, ApiError> {
    let _pipeline = load_pipeline_for_view(&state, &actor, id).await?;
    let runs = state.pipelines.list_runs(Some(id), 50).await?;
    let visible: Vec<_> = runs
        .into_iter()
        .filter(|r| actor.role.can_view_job(r.visibility, actor.owns_job(r.created_by)))
        .collect();
    Ok(Json(serde_json::json!({ "runs": visible })))
}

pub(super) async fn trigger_pipeline_run(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(id): Path<Uuid>,
    body: Option<Json<TriggerPipelineRunRequest>>,
) -> Result<impl IntoResponse, ApiError> {
    require_create_jobs(&actor)?;
    let pipeline = load_pipeline_for_view(&state, &actor, id).await?;
    let req = body.map(|Json(v)| v).unwrap_or_default();
    let detail = state
        .pipelines
        .trigger_run(id, PipelineTriggerKind::Manual, &actor, req.inputs, None)
        .await?;
    let ip = extract_client_ip(&state, &headers, Some(peer));
    record_control_audit(
        state.manager.store(),
        Some(&actor),
        "pipeline.run_triggered",
        Some("pipeline_run"),
        Some(&detail.run.id.to_string()),
        format!("Triggered pipeline '{}'", pipeline.name),
        serde_json::json!({ "pipeline_id": id }),
        ip,
    )
    .await;
    Ok((StatusCode::CREATED, Json(detail)))
}

pub(super) async fn list_all_pipeline_runs(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Query(q): Query<ListPipelineRunsQuery>,
) -> Result<impl IntoResponse, ApiError> {
    if let Some(pid) = q.pipeline_id {
        let _ = load_pipeline_for_view(&state, &actor, pid).await?;
    }
    let runs = state
        .pipelines
        .list_runs(q.pipeline_id, q.limit.unwrap_or(50))
        .await?;

    // Build set of hidden private pipeline IDs so runs of another user's private pipeline are never leaked (H-04).
    let hidden_pipelines: HashSet<Uuid> = if actor.role.can_manage_system() {
        HashSet::new()
    } else {
        state
            .pipelines
            .list_pipelines()
            .await?
            .into_iter()
            .filter(|p| !actor.role.can_view_job(p.visibility, actor.owns_job(p.created_by)))
            .map(|p| p.id)
            .collect()
    };

    let visible: Vec<_> = runs
        .into_iter()
        .filter(|r| {
            !hidden_pipelines.contains(&r.pipeline_id)
                && actor
                    .role
                    .can_view_job(r.visibility, actor.owns_job(r.created_by))
        })
        .collect();
    Ok(Json(serde_json::json!({ "runs": visible })))
}

pub(super) async fn get_pipeline_run_detail(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(run_id): Path<Uuid>,
) -> Result<impl IntoResponse, ApiError> {
    let _run = load_pipeline_run_for_view(&state, &actor, run_id).await?;
    let detail = state
        .pipelines
        .get_run_detail(run_id)
        .await?
        .ok_or_else(|| BurlError::NotFound(format!("pipeline run '{run_id}' not found")))?;
    Ok(Json(detail))
}

pub(super) async fn cancel_pipeline_run(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(run_id): Path<Uuid>,
) -> Result<impl IntoResponse, ApiError> {
    let _run = load_pipeline_run_for_approve_or_halt(&state, &actor, run_id).await?;
    let run = state.pipelines.cancel_run(run_id).await?;
    let ip = extract_client_ip(&state, &headers, Some(peer));
    record_control_audit(
        state.manager.store(),
        Some(&actor),
        "pipeline.run_cancelled",
        Some("pipeline_run"),
        Some(&run_id.to_string()),
        format!("Cancelled pipeline run for '{}'", run.pipeline_name),
        serde_json::json!({}),
        ip,
    )
    .await;
    Ok(Json(serde_json::json!({ "run": run })))
}

pub(super) async fn approve_pipeline_step(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path((run_id, step_key)): Path<(Uuid, String)>,
    Json(req): Json<ApprovePipelineStepRequest>,
) -> Result<impl IntoResponse, ApiError> {
    let run = load_pipeline_run_for_approve_or_halt(&state, &actor, run_id).await?;
    let approved = req.approved;
    let step = state
        .pipelines
        .resolve_approval(run_id, &step_key, req, &actor)
        .await?;
    let ip = extract_client_ip(&state, &headers, Some(peer));
    record_control_audit(
        state.manager.store(),
        Some(&actor),
        if approved {
            "pipeline.step_approved"
        } else {
            "pipeline.step_denied"
        },
        Some("pipeline_step"),
        Some(&format!("{run_id}:{step_key}")),
        format!(
            "{} approval gate '{}' on pipeline '{}'",
            if approved { "Approved" } else { "Denied" },
            step_key,
            run.pipeline_name
        ),
        serde_json::json!({ "run_id": run_id, "step_key": step_key, "approved": approved }),
        ip,
    )
    .await;
    Ok(Json(serde_json::json!({ "step": step })))
}

pub(super) async fn list_pipeline_run_artifacts(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(run_id): Path<Uuid>,
) -> Result<impl IntoResponse, ApiError> {
    let _run = load_pipeline_run_for_view(&state, &actor, run_id).await?;
    let artifacts = state
        .manager
        .store()
        .list_pipeline_artifacts(run_id, None)
        .await?;
    Ok(Json(serde_json::json!({ "artifacts": artifacts })))
}

pub(super) async fn download_pipeline_artifact(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(artifact_id): Path<Uuid>,
) -> Result<Response, ApiError> {
    let art = state
        .manager
        .store()
        .get_pipeline_artifact(artifact_id)
        .await?
        .ok_or_else(|| BurlError::NotFound(format!("artifact '{artifact_id}' not found")))?;
    let _run = load_pipeline_run_for_view(&state, &actor, art.run_id).await?;
    let bytes = state.pipelines.artifacts().read_artifact_bytes(&art).await?;
    let safe_filename: String = art
        .name
        .rsplit('/')
        .next()
        .unwrap_or("artifact.bin")
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        .collect();
    let filename = if safe_filename.is_empty() {
        "artifact.bin".to_string()
    } else {
        safe_filename
    };
    Ok(attachment_response(&art.content_type, &filename, bytes))
}
