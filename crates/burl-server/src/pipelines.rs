use crate::artifacts::ArtifactStore;
use crate::manager::JobManager;
use crate::redact::SecretRedactor;
use crate::settings::SettingsService;
use burl_core::{
    constant_time_eq, is_blocked_child_env, render_step_prompt_for_agent, sha256_hex,
    topological_layers, validate_pipeline_definition, ActorContext, AgentKind, BurlError,
    CreateJobRequest, CronSchedule, EdgeCondition, EventPayload, JobStatus, JobVisibility,
    Pipeline, PipelineDefinition, PipelineRun, PipelineRunDetail, PipelineRunStatus,
    PipelineStepDef, PipelineStepKind, PipelineStepRun, PipelineStepStatus, PipelineTriggerKind,
    Result, Role,
};
use burl_store::JobStore;
use chrono::Utc;
use ring::hmac;
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{Mutex, Notify, RwLock, Semaphore};
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};
use uuid::Uuid;

const MAX_CONCURRENT_PIPELINE_STEPS: usize = 8;
const MAX_REPO_PIPELINE_YAML_BYTES: u64 = 512 * 1024;
const WEBHOOK_REPLAY_TTL: Duration = Duration::from_secs(15 * 60);
const MAX_WEBHOOK_REPLAY_ENTRIES: usize = 4096;

#[derive(Debug, Clone, Deserialize)]
pub struct UpsertPipelineRequest {
    #[serde(default)]
    pub yaml: Option<String>,
    #[serde(default)]
    pub definition: Option<PipelineDefinition>,
    #[serde(default)]
    pub schedule_enabled: Option<bool>,
    #[serde(default)]
    pub webhook_enabled: Option<bool>,
    #[serde(default)]
    pub repo_path: Option<String>,
    #[serde(default)]
    pub base_branch: Option<String>,
    #[serde(default)]
    pub visibility: Option<JobVisibility>,
    #[serde(default)]
    pub project_id: Option<Uuid>,
}

#[derive(Debug, Clone, Serialize)]
pub struct UpsertPipelineResponse {
    pub pipeline: Pipeline,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub webhook_secret: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct TriggerPipelineRunRequest {
    #[serde(default)]
    pub inputs: HashMap<String, String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ApprovePipelineStepRequest {
    pub approved: bool,
    #[serde(default)]
    pub note: Option<String>,
}

#[derive(Debug, Clone)]
struct StepApprovalDecision {
    approved: bool,
    note: Option<String>,
    actor_id: Option<Uuid>,
    actor_name: String,
}

struct ActiveRunHandle {
    cancel: CancellationToken,
    wake: Arc<Notify>,
    approvals: Mutex<HashMap<String, StepApprovalDecision>>,
    active_job_ids: Mutex<HashSet<Uuid>>,
}

pub struct PipelineManager {
    store: JobStore,
    jobs: Arc<JobManager>,
    settings: Arc<SettingsService>,
    artifacts: Arc<ArtifactStore>,
    redactor: Arc<SecretRedactor>,
    active_runs: RwLock<HashMap<Uuid, Arc<ActiveRunHandle>>>,
    webhook_replay_cache: std::sync::Mutex<HashMap<String, Instant>>,
}

impl PipelineManager {
    pub fn new(
        store: JobStore,
        jobs: Arc<JobManager>,
        settings: Arc<SettingsService>,
        artifacts: Arc<ArtifactStore>,
        redactor: Arc<SecretRedactor>,
    ) -> Arc<Self> {
        Arc::new(Self {
            store,
            jobs,
            settings,
            artifacts,
            redactor,
            active_runs: RwLock::new(HashMap::new()),
            webhook_replay_cache: std::sync::Mutex::new(HashMap::new()),
        })
    }

    fn record_webhook_delivery(&self, key: String) -> bool {
        let now = Instant::now();
        let mut cache = self
            .webhook_replay_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        cache.retain(|_, exp| *exp > now);
        if cache.contains_key(&key) {
            return false;
        }
        if cache.len() >= MAX_WEBHOOK_REPLAY_ENTRIES {
            if let Some(oldest) = cache
                .iter()
                .min_by_key(|(_, exp)| **exp)
                .map(|(k, _)| k.clone())
            {
                cache.remove(&oldest);
            }
        }
        cache.insert(key, now + WEBHOOK_REPLAY_TTL);
        true
    }

    async fn resolve_automated_trigger_actor(
        &self,
        pipeline: &Pipeline,
        username_fallback: &str,
        display_name: String,
    ) -> Result<ActorContext> {
        let role = if let Some(uid) = pipeline.created_by {
            let Some(user) = self.store.get_user(uid).await? else {
                return Err(BurlError::Forbidden(
                    "pipeline owner account no longer exists; automated trigger aborted".to_string(),
                ));
            };
            if user.disabled {
                return Err(BurlError::Forbidden(
                    "pipeline owner account is disabled; automated trigger aborted".to_string(),
                ));
            }
            if !user.role.can_create_jobs() {
                return Err(BurlError::Forbidden(format!(
                    "pipeline owner role '{}' cannot execute jobs",
                    user.role
                )));
            }
            user.role
        } else {
            Role::Developer
        };

        Ok(ActorContext {
            user_id: pipeline.created_by,
            username: username_fallback.to_string(),
            display_name,
            email: None,
            avatar_url: None,
            role,
            auth_method: burl_core::AuthMethod::Loopback,
            scopes: None,
        })
    }

    pub fn artifacts(&self) -> &Arc<ArtifactStore> {
        &self.artifacts
    }

    pub async fn reconcile_on_startup(&self) -> Result<()> {
        if !self.store.is_cluster_backed() {
            let count = self
                .store
                .mark_interrupted_pipeline_runs(
                    "Marked interrupted on server startup (previous process terminated)",
                )
                .await?;
            if count > 0 {
                warn!(
                    count,
                    "marked stale active pipeline runs as interrupted on startup"
                );
            }
        }
        Ok(())
    }

    pub fn spawn_cron_scheduler(self: &Arc<Self>, shutdown: CancellationToken) {
        let mgr = Arc::clone(self);
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(30));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    _ = shutdown.cancelled() => {
                        info!("pipeline cron scheduler shutting down");
                        break;
                    }
                    _ = interval.tick() => {
                        if let Err(e) = mgr.tick_scheduled_pipelines().await {
                            warn!(error = %e, "pipeline cron tick failed");
                        }
                    }
                }
            }
        });
    }

    async fn tick_scheduled_pipelines(self: &Arc<Self>) -> Result<()> {
        let now = Utc::now();
        let due = self.store.claim_due_scheduled_pipelines(now).await?;
        for pipeline in due {
            let actor = match self
                .resolve_automated_trigger_actor(
                    &pipeline,
                    "cron-scheduler",
                    "Cron Scheduler".to_string(),
                )
                .await
            {
                Ok(a) => a,
                Err(e) => {
                    warn!(pipeline_id = %pipeline.id, error = %e, "skipping scheduled pipeline run");
                    continue;
                }
            };
            info!(pipeline_id = %pipeline.id, name = %pipeline.name, "triggering scheduled pipeline run");
            if let Err(e) = self
                .trigger_run(
                    pipeline.id,
                    PipelineTriggerKind::Cron,
                    &actor,
                    HashMap::new(),
                    Some(serde_json::json!({
                        "schedule_cron": pipeline.schedule_cron,
                        "scheduled_at": now.to_rfc3339(),
                    })),
                )
                .await
            {
                warn!(pipeline_id = %pipeline.id, error = %e, "scheduled pipeline trigger failed");
            }
        }
        Ok(())
    }

    pub async fn list_pipelines(&self) -> Result<Vec<Pipeline>> {
        self.store.list_pipelines().await
    }

    pub async fn get_pipeline(&self, id: Uuid) -> Result<Option<Pipeline>> {
        Ok(self.store.get_pipeline(id).await?.map(|(p, _)| p))
    }

    pub async fn create_pipeline(
        &self,
        req: UpsertPipelineRequest,
        actor: &ActorContext,
    ) -> Result<UpsertPipelineResponse> {
        let (mut def, yaml_source) = parse_definition_from_req(&req)?;
        apply_req_overrides(&mut def, &req);
        enforce_pipeline_step_privileges(&def, actor)?;

        let now = Utc::now();
        let (schedule_cron, schedule_enabled, next_run_at) =
            compute_schedule_fields(def.schedule_cron.as_deref(), req.schedule_enabled, None, now);

        let webhook_enabled = req.webhook_enabled.unwrap_or(def.webhook_enabled);
        def.webhook_enabled = webhook_enabled;
        let (webhook_secret_plain, webhook_secret_enc) = if webhook_enabled {
            let plain = generate_webhook_secret()?;
            self.redactor.register_secret(&plain);
            let enc = self.settings.encrypt_secret(&plain)?;
            (Some(plain), Some(enc))
        } else {
            (None, None)
        };

        let pipeline = Pipeline {
            id: Uuid::new_v4(),
            name: def.name.clone(),
            description: def.description.clone(),
            repo_path: def.repo_path.clone(),
            base_branch: def.base_branch.clone(),
            source_path: None,
            definition: def,
            yaml_source,
            schedule_cron,
            schedule_enabled,
            next_run_at,
            webhook_enabled,
            webhook_secret_configured: webhook_secret_enc.is_some(),
            visibility: req.visibility.unwrap_or(JobVisibility::Shared),
            created_by: actor.user_id,
            created_by_name: Some(actor.display_name.clone()),
            created_at: now,
            updated_at: now,
            last_run_at: None,
            project_id: req.project_id,
        };

        self.store
            .upsert_pipeline(&pipeline, Some(webhook_secret_enc.as_deref()))
            .await?;

        Ok(UpsertPipelineResponse {
            pipeline,
            webhook_secret: webhook_secret_plain,
        })
    }

    pub async fn update_pipeline(
        &self,
        id: Uuid,
        req: UpsertPipelineRequest,
        actor: &ActorContext,
    ) -> Result<UpsertPipelineResponse> {
        let (existing, existing_secret_enc) = self
            .store
            .get_pipeline(id)
            .await?
            .ok_or_else(|| BurlError::NotFound(format!("pipeline '{id}' not found")))?;

        let (mut def, yaml_source) = parse_definition_from_req(&req)?;
        apply_req_overrides(&mut def, &req);
        enforce_pipeline_step_privileges(&def, actor)?;

        let now = Utc::now();
        let (schedule_cron, schedule_enabled, next_run_at) = compute_schedule_fields(
            def.schedule_cron.as_deref(),
            req.schedule_enabled,
            Some(existing.schedule_enabled),
            now,
        );

        let webhook_enabled = req.webhook_enabled.unwrap_or(def.webhook_enabled);
        def.webhook_enabled = webhook_enabled;
        let (new_plain, secret_update) = if webhook_enabled && existing_secret_enc.is_none() {
            let plain = generate_webhook_secret()?;
            self.redactor.register_secret(&plain);
            let enc = self.settings.encrypt_secret(&plain)?;
            (Some(plain), Some(Some(enc)))
        } else {
            (None, None)
        };

        let updated = Pipeline {
            id: existing.id,
            name: def.name.clone(),
            description: def.description.clone(),
            repo_path: def.repo_path.clone(),
            base_branch: def.base_branch.clone(),
            source_path: existing.source_path,
            definition: def,
            yaml_source: yaml_source.or(existing.yaml_source),
            schedule_cron,
            schedule_enabled,
            next_run_at,
            webhook_enabled,
            webhook_secret_configured: existing_secret_enc.is_some() || new_plain.is_some(),
            visibility: req.visibility.unwrap_or(existing.visibility),
            created_by: existing.created_by,
            created_by_name: existing.created_by_name,
            created_at: existing.created_at,
            updated_at: now,
            last_run_at: existing.last_run_at,
            project_id: req.project_id.or(existing.project_id),
        };

        let secret_arg = secret_update.as_ref().map(|opt| opt.as_deref());
        self.store.upsert_pipeline(&updated, secret_arg).await?;

        Ok(UpsertPipelineResponse {
            pipeline: updated,
            webhook_secret: new_plain,
        })
    }

    pub async fn rotate_webhook_secret(&self, id: Uuid) -> Result<(Pipeline, String)> {
        let (mut existing, _) = self
            .store
            .get_pipeline(id)
            .await?
            .ok_or_else(|| BurlError::InvalidRequest(format!("pipeline '{id}' not found")))?;
        let plain = generate_webhook_secret()?;
        self.redactor.register_secret(&plain);
        let enc = self.settings.encrypt_secret(&plain)?;
        existing.webhook_enabled = true;
        existing.webhook_secret_configured = true;
        existing.definition.webhook_enabled = true;
        existing.updated_at = Utc::now();
        self.store
            .upsert_pipeline(&existing, Some(Some(enc.as_str())))
            .await?;
        Ok((existing, plain))
    }

    pub async fn delete_pipeline(&self, id: Uuid) -> Result<bool> {
        self.store.delete_pipeline(id).await
    }

    /// Scans `<repo_path>/.burl/pipelines/*.yaml` & `*.yml` and upserts valid definitions.
    pub async fn import_repo_pipelines(
        &self,
        repo_path: &str,
        actor: &ActorContext,
    ) -> Result<Vec<Pipeline>> {
        let trimmed = repo_path.trim();
        let repo_root = if trimmed.is_empty() {
            self.jobs.effective_default_repo_path().await
        } else {
            PathBuf::from(trimmed)
        };
        let canon_repo = std::fs::canonicalize(&repo_root).map_err(|_| {
            BurlError::InvalidRequest(format!(
                "repository path '{}' does not exist",
                repo_root.display()
            ))
        })?;
        // Respect --allowed-repo-roots if configured
        let allowed = self.jobs.allowed_repo_roots();
        if !allowed.is_empty() {
            let repos_root = std::fs::canonicalize(self.jobs.repos_dir())
                .unwrap_or_else(|_| self.jobs.repos_dir().clone());
            if !canon_repo.starts_with(&repos_root)
                && !allowed.iter().any(|r| canon_repo.starts_with(r))
            {
                return Err(BurlError::Forbidden(
                    "repository path is outside configured --allowed-repo-roots".to_string(),
                ));
            }
        }

        let pipelines_dir = canon_repo.join(".burl").join("pipelines");
        let dir_meta = match std::fs::symlink_metadata(&pipelines_dir) {
            Ok(m) => m,
            Err(_) => return Ok(Vec::new()),
        };
        if dir_meta.file_type().is_symlink() || !dir_meta.is_dir() {
            return Err(BurlError::Forbidden(
                ".burl/pipelines must be a regular directory inside the repository".to_string(),
            ));
        }
        let canon_pipelines_dir = std::fs::canonicalize(&pipelines_dir)?;
        if !canon_pipelines_dir.starts_with(&canon_repo) {
            return Err(BurlError::Forbidden(
                ".burl/pipelines escapes the repository root".to_string(),
            ));
        }

        let mut imported = Vec::new();
        let repo_str = canon_repo.display().to_string();
        let entries = std::fs::read_dir(&canon_pipelines_dir)?;
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.file_type().is_symlink() || !meta.is_file() {
                continue;
            }
            if meta.len() > MAX_REPO_PIPELINE_YAML_BYTES {
                return Err(BurlError::InvalidRequest(format!(
                    "pipeline file '{}' exceeds max size ({} bytes)",
                    path.display(),
                    MAX_REPO_PIPELINE_YAML_BYTES
                )));
            }
            let Ok(canon_file) = std::fs::canonicalize(&path) else {
                continue;
            };
            if !canon_file.starts_with(&canon_pipelines_dir) {
                continue;
            }
            let ext = canon_file
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            if ext != "yaml" && ext != "yml" {
                continue;
            }
            let raw_yaml = std::fs::read_to_string(&canon_file)?;
            let mut def = PipelineDefinition::from_yaml(&raw_yaml)?;
            enforce_pipeline_step_privileges(&def, actor)?;
            if def.repo_path.is_none() {
                def.repo_path = Some(repo_str.clone());
            }
            let rel_source = canon_file
                .strip_prefix(&canon_repo)
                .unwrap_or(&canon_file)
                .to_string_lossy()
                .replace('\\', "/");

            let existing = self
                .store
                .find_pipeline_by_source(&repo_str, &rel_source)
                .await?;
            if let Some(ref ex) = existing {
                if !actor.role.can_write_job(actor.owns_job(ex.created_by)) {
                    return Err(BurlError::Forbidden(format!(
                        "role '{}' cannot overwrite pipeline '{}' owned by another user",
                        actor.role, ex.name
                    )));
                }
            }
            let now = Utc::now();
            let (schedule_cron, schedule_enabled, next_run_at) = compute_schedule_fields(
                def.schedule_cron.as_deref(),
                existing.as_ref().map(|e| e.schedule_enabled),
                None,
                now,
            );

            let (id, created_at, last_run_at, existing_wh_cfg) = match &existing {
                Some(e) => (
                    e.id,
                    e.created_at,
                    e.last_run_at,
                    e.webhook_secret_configured,
                ),
                None => (Uuid::new_v4(), now, None, false),
            };

            let secret_to_set = if def.webhook_enabled && !existing_wh_cfg {
                let plain = generate_webhook_secret()?;
                self.redactor.register_secret(&plain);
                Some(self.settings.encrypt_secret(&plain)?)
            } else {
                None
            };

            let pipeline = Pipeline {
                id,
                name: def.name.clone(),
                description: def.description.clone(),
                repo_path: def.repo_path.clone(),
                base_branch: def.base_branch.clone(),
                source_path: Some(rel_source),
                visibility: def.visibility,
                webhook_enabled: def.webhook_enabled,
                webhook_secret_configured: existing_wh_cfg || secret_to_set.is_some(),
                definition: def,
                yaml_source: Some(raw_yaml),
                schedule_cron,
                schedule_enabled,
                next_run_at,
                created_by: existing
                    .as_ref()
                    .and_then(|e| e.created_by)
                    .or(actor.user_id),
                created_by_name: existing
                    .as_ref()
                    .and_then(|e| e.created_by_name.clone())
                    .or_else(|| Some(actor.display_name.clone())),
                created_at,
                updated_at: now,
                last_run_at,
                project_id: existing.as_ref().and_then(|e| e.project_id),
            };

            let secret_arg = secret_to_set.as_deref().map(Some);
            self.store.upsert_pipeline(&pipeline, secret_arg).await?;
            imported.push(pipeline);
        }

        Ok(imported)
    }

    pub async fn list_runs(
        &self,
        pipeline_id: Option<Uuid>,
        limit: usize,
    ) -> Result<Vec<PipelineRun>> {
        self.store.list_pipeline_runs(pipeline_id, limit).await
    }

    pub async fn get_run_detail(&self, run_id: Uuid) -> Result<Option<PipelineRunDetail>> {
        let Some(run) = self.store.get_pipeline_run(run_id).await? else {
            return Ok(None);
        };
        let pipeline = self
            .store
            .get_pipeline(run.pipeline_id)
            .await?
            .map(|(p, _)| p);
        let steps = self.store.list_pipeline_steps(run_id).await?;
        let artifacts = self.store.list_pipeline_artifacts(run_id, None).await?;
        let layers = pipeline
            .as_ref()
            .and_then(|p| topological_layers(&p.definition).ok())
            .unwrap_or_else(|| vec![steps.iter().map(|s| s.step_key.clone()).collect()]);

        Ok(Some(PipelineRunDetail {
            run,
            pipeline,
            steps,
            artifacts,
            layers,
        }))
    }

    pub async fn verify_and_trigger_webhook(
        self: &Arc<Self>,
        pipeline_id: Uuid,
        raw_body: &[u8],
        sig_header: Option<&str>,
        delivery_header: Option<&str>,
        event_header: Option<&str>,
    ) -> Result<PipelineRunDetail> {
        let (pipeline, secret_enc) =
            self.store.get_pipeline(pipeline_id).await?.ok_or_else(|| {
                BurlError::NotFound(format!("pipeline '{pipeline_id}' not found"))
            })?;

        if !pipeline.webhook_enabled {
            return Err(BurlError::Forbidden(
                "webhook trigger is disabled for this pipeline".to_string(),
            ));
        }

        let Some(enc) = secret_enc.as_deref() else {
            return Err(BurlError::Unauthorized(
                "pipeline webhook secret is not configured".to_string(),
            ));
        };
        let expected_secret = self.settings.decrypt_secret(enc)?;

        let sig = sig_header
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                BurlError::Unauthorized(
                    "missing required HMAC-SHA256 webhook signature (X-Burl-Signature-256 / X-Hub-Signature-256)"
                        .to_string(),
                )
            })?;

        if !verify_hmac_sha256_signature(&expected_secret, raw_body, sig) {
            return Err(BurlError::Unauthorized(
                "invalid webhook HMAC-SHA256 signature".to_string(),
            ));
        }

        let replay_key = if let Some(deliv) = delivery_header.map(str::trim).filter(|s| !s.is_empty()) {
            format!("{pipeline_id}:id:{deliv}")
        } else {
            let mut material = Vec::with_capacity(sig.len() + raw_body.len() + 1);
            material.extend_from_slice(sig.as_bytes());
            material.push(0);
            material.extend_from_slice(raw_body);
            format!("{pipeline_id}:sig:{}", sha256_hex(&material))
        };
        if !self.record_webhook_delivery(replay_key) {
            return Err(BurlError::InvalidState(
                "duplicate or replayed webhook delivery rejected".to_string(),
            ));
        }

        let payload: serde_json::Value = if raw_body.is_empty() {
            serde_json::json!({})
        } else {
            serde_json::from_slice(raw_body)
                .unwrap_or_else(|_| serde_json::json!({ "raw": String::from_utf8_lossy(raw_body) }))
        };

        let mut inputs = HashMap::new();
        if let Some(ev) = event_header.map(str::trim).filter(|s| !s.is_empty()) {
            inputs.insert("webhook_event".to_string(), ev.to_string());
        }
        if let Some(r) = payload.get("ref").and_then(|v| v.as_str()) {
            inputs.insert("git_ref".to_string(), r.to_string());
        }
        if let Some(issue) = payload.get("issue") {
            if let Some(t) = issue.get("title").and_then(|v| v.as_str()) {
                inputs.insert("issue_title".to_string(), t.to_string());
            }
            if let Some(b) = issue.get("body").and_then(|v| v.as_str()) {
                inputs.insert("issue_body".to_string(), b.to_string());
            }
        }
        if let Some(explicit_inputs) = payload.get("inputs").and_then(|v| v.as_object()) {
            for (k, v) in explicit_inputs {
                let s = match v {
                    serde_json::Value::String(st) => st.clone(),
                    other => other.to_string(),
                };
                inputs.insert(k.clone(), s);
            }
        }

        let actor = self
            .resolve_automated_trigger_actor(
                &pipeline,
                "webhook",
                format!("Webhook ({})", event_header.unwrap_or("trigger")),
            )
            .await?;

        self.trigger_run(
            pipeline_id,
            PipelineTriggerKind::Webhook,
            &actor,
            inputs,
            Some(payload),
        )
        .await
    }

    pub async fn trigger_run(
        self: &Arc<Self>,
        pipeline_id: Uuid,
        trigger_kind: PipelineTriggerKind,
        actor: &ActorContext,
        inputs: HashMap<String, String>,
        trigger_payload: Option<serde_json::Value>,
    ) -> Result<PipelineRunDetail> {
        let (pipeline, _) = self.store.get_pipeline(pipeline_id).await?.ok_or_else(|| {
            BurlError::InvalidRequest(format!("pipeline '{pipeline_id}' not found"))
        })?;

        let layers = topological_layers(&pipeline.definition)?;
        let now = Utc::now();
        let run_id = Uuid::new_v4();

        let mut merged_inputs = pipeline.definition.default_inputs.clone();
        for (k, v) in inputs {
            merged_inputs.insert(k, v);
        }

        let run = PipelineRun {
            id: run_id,
            pipeline_id: pipeline.id,
            pipeline_name: pipeline.name.clone(),
            status: PipelineRunStatus::Running,
            trigger_kind,
            trigger_actor: Some(actor.display_name.clone()),
            trigger_payload,
            inputs: merged_inputs,
            visibility: pipeline.visibility,
            created_by: actor.user_id.or(pipeline.created_by),
            created_by_name: Some(actor.display_name.clone()),
            created_at: now,
            started_at: Some(now),
            finished_at: None,
            error_message: None,
        };

        let steps: Vec<PipelineStepRun> = pipeline
            .definition
            .steps
            .iter()
            .map(|s| PipelineStepRun {
                id: Uuid::new_v4(),
                run_id,
                step_key: s.key.clone(),
                step_name: s.name.clone(),
                kind: s.kind,
                status: PipelineStepStatus::Pending,
                job_id: None,
                attempt: 0,
                max_retries: s.max_retries,
                outputs: serde_json::json!({}),
                approval_note: None,
                approved_by_id: None,
                approved_by_name: None,
                started_at: None,
                finished_at: None,
                error_message: None,
            })
            .collect();

        self.store.create_pipeline_run(&run, &steps).await?;

        let handle = Arc::new(ActiveRunHandle {
            cancel: CancellationToken::new(),
            wake: Arc::new(Notify::new()),
            approvals: Mutex::new(HashMap::new()),
            active_job_ids: Mutex::new(HashSet::new()),
        });
        self.active_runs
            .write()
            .await
            .insert(run_id, Arc::clone(&handle));

        let mgr = Arc::clone(self);
        let pipeline_clone = pipeline.clone();
        let run_clone = run.clone();
        let steps_clone = steps.clone();
        let actor_clone = actor.clone();
        tokio::spawn(async move {
            mgr.execute_run(pipeline_clone, run_clone, steps_clone, actor_clone, handle)
                .await;
        });

        Ok(PipelineRunDetail {
            run,
            pipeline: Some(pipeline),
            steps,
            artifacts: Vec::new(),
            layers,
        })
    }

    pub async fn resolve_approval(
        &self,
        run_id: Uuid,
        step_key: &str,
        req: ApprovePipelineStepRequest,
        actor: &ActorContext,
    ) -> Result<PipelineStepRun> {
        let steps = self.store.list_pipeline_steps(run_id).await?;
        let Some(mut step) = steps.into_iter().find(|s| s.step_key == step_key) else {
            return Err(BurlError::InvalidRequest(format!(
                "step '{step_key}' not found in pipeline run '{run_id}'"
            )));
        };
        if step.kind != PipelineStepKind::Approval {
            return Err(BurlError::InvalidRequest(format!(
                "step '{step_key}' is not an approval gate"
            )));
        }
        if step.status != PipelineStepStatus::WaitingForApproval {
            return Err(BurlError::InvalidState(format!(
                "approval gate '{step_key}' is in status '{}'",
                step.status.as_str()
            )));
        }

        let decision = StepApprovalDecision {
            approved: req.approved,
            note: req.note.clone().filter(|s| !s.trim().is_empty()),
            actor_id: actor.user_id,
            actor_name: actor.display_name.clone(),
        };

        step.status = if req.approved {
            PipelineStepStatus::Succeeded
        } else {
            PipelineStepStatus::Failed
        };
        step.approval_note = req.note;
        step.approved_by_id = actor.user_id;
        step.approved_by_name = Some(actor.display_name.clone());

        if let Some(handle) = self.active_runs.read().await.get(&run_id).cloned() {
            handle
                .approvals
                .lock()
                .await
                .insert(step_key.to_string(), decision);
            handle.wake.notify_waiters();
        } else {
            // Fallback if run coordinator is no longer in memory
            step.finished_at = Some(Utc::now());
            self.store.update_pipeline_step(&step).await?;
        }
        Ok(step)
    }

    pub async fn cancel_run(&self, run_id: Uuid) -> Result<PipelineRun> {
        let mut run = self.store.get_pipeline_run(run_id).await?.ok_or_else(|| {
            BurlError::InvalidRequest(format!("pipeline run '{run_id}' not found"))
        })?;
        if run.status.is_terminal() {
            return Ok(run);
        }

        if let Some(handle) = self.active_runs.read().await.get(&run_id).cloned() {
            handle.cancel.cancel();
            handle.wake.notify_waiters();
            let active_jobs: Vec<Uuid> =
                handle.active_job_ids.lock().await.iter().copied().collect();
            for jid in active_jobs {
                let _ = self.jobs.cancel_job(jid).await;
            }
        }

        let now = Utc::now();
        self.store
            .update_pipeline_run_status(
                run_id,
                PipelineRunStatus::Cancelled,
                None,
                Some(now),
                Some("Cancelled by user"),
            )
            .await?;
        run.status = PipelineRunStatus::Cancelled;
        run.finished_at = Some(now);
        run.error_message = Some("Cancelled by user".to_string());
        Ok(run)
    }

    async fn execute_run(
        self: Arc<Self>,
        pipeline: Pipeline,
        run: PipelineRun,
        initial_steps: Vec<PipelineStepRun>,
        actor: ActorContext,
        handle: Arc<ActiveRunHandle>,
    ) {
        let run_id = run.id;

        let state = Arc::new(Mutex::new(
            initial_steps
                .into_iter()
                .map(|s| (s.step_key.clone(), s))
                .collect::<HashMap<String, PipelineStepRun>>(),
        ));
        let in_flight = Arc::new(Mutex::new(HashSet::<String>::new()));
        let step_semaphore = Arc::new(Semaphore::new(MAX_CONCURRENT_PIPELINE_STEPS));

        loop {
            if handle.cancel.is_cancelled() {
                let to_persist: Vec<PipelineStepRun> = {
                    let mut guard = state.lock().await;
                    let now = Utc::now();
                    let mut updates = Vec::new();
                    for step in guard.values_mut() {
                        if !step.status.is_terminal() {
                            step.status = PipelineStepStatus::Cancelled;
                            step.finished_at = Some(now);
                            step.error_message = Some("Cancelled".to_string());
                            updates.push(step.clone());
                        }
                    }
                    updates
                };
                for step in &to_persist {
                    let _ = self.store.update_pipeline_step(step).await;
                }
                break;
            }

            // 1. Apply any resolved approval gate decisions
            let pending_decisions: Vec<(String, StepApprovalDecision)> = {
                let mut ap = handle.approvals.lock().await;
                ap.drain().collect()
            };
            let mut approval_updates = Vec::new();
            if !pending_decisions.is_empty() {
                let mut guard = state.lock().await;
                for (sk, dec) in pending_decisions {
                    if let Some(step) = guard.get_mut(&sk) {
                        if step.status == PipelineStepStatus::WaitingForApproval {
                            let now = Utc::now();
                            step.status = if dec.approved {
                                PipelineStepStatus::Succeeded
                            } else {
                                PipelineStepStatus::Failed
                            };
                            step.approval_note = dec.note.clone();
                            step.approved_by_id = dec.actor_id;
                            step.approved_by_name = Some(dec.actor_name.clone());
                            step.finished_at = Some(now);
                            step.outputs = serde_json::json!({
                                "approved": dec.approved,
                                "approved_by": dec.actor_name,
                                "note": dec.note,
                            });
                            if !dec.approved {
                                step.error_message = Some(
                                    dec.note
                                        .unwrap_or_else(|| "Approval gate denied".to_string()),
                                );
                            }
                            approval_updates.push(step.clone());
                        }
                    }
                }
            }
            for step in &approval_updates {
                let _ = self.store.update_pipeline_step(step).await;
            }

            // 2. Evaluate Pending steps: skip unsatisfied edges, collect ready steps
            let mut to_launch: Vec<PipelineStepDef> = Vec::new();
            let mut progressed = false;
            let mut step_updates: Vec<PipelineStepRun> = Vec::new();
            {
                let mut guard = state.lock().await;
                let snapshot: HashMap<String, PipelineStepStatus> =
                    guard.iter().map(|(k, v)| (k.clone(), v.status)).collect();

                for step_def in &pipeline.definition.steps {
                    let Some(step_run) = guard.get_mut(&step_def.key) else {
                        continue;
                    };
                    if step_run.status != PipelineStepStatus::Pending {
                        continue;
                    }

                    let mut all_deps_terminal = true;
                    let mut all_deps_satisfied = true;
                    for dep in &step_def.depends_on {
                        let dep_status = snapshot
                            .get(&dep.step)
                            .copied()
                            .unwrap_or(PipelineStepStatus::Pending);
                        if !dep_status.is_terminal() {
                            all_deps_terminal = false;
                            break;
                        }
                        let satisfied = match dep.condition {
                            EdgeCondition::OnSuccess => dep_status == PipelineStepStatus::Succeeded,
                            EdgeCondition::OnFailure => dep_status == PipelineStepStatus::Failed,
                            EdgeCondition::Always => matches!(
                                dep_status,
                                PipelineStepStatus::Succeeded
                                    | PipelineStepStatus::Failed
                                    | PipelineStepStatus::Skipped
                            ),
                        };
                        if !satisfied {
                            all_deps_satisfied = false;
                        }
                    }

                    if !all_deps_terminal {
                        continue;
                    }

                    if !all_deps_satisfied {
                        let now = Utc::now();
                        step_run.status = PipelineStepStatus::Skipped;
                        step_run.finished_at = Some(now);
                        step_updates.push(step_run.clone());
                        progressed = true;
                        continue;
                    }

                    // Step is ready!
                    if step_def.kind == PipelineStepKind::Approval {
                        step_run.status = PipelineStepStatus::WaitingForApproval;
                        step_run.started_at = Some(Utc::now());
                        step_updates.push(step_run.clone());
                        progressed = true;
                    } else {
                        step_run.status = PipelineStepStatus::Running;
                        step_run.started_at = Some(Utc::now());
                        step_updates.push(step_run.clone());
                        to_launch.push(step_def.clone());
                        progressed = true;
                    }
                }
            }
            for step in &step_updates {
                let _ = self.store.update_pipeline_step(step).await;
            }

            // 3. Launch ready Job steps in parallel (bounded fan-out!)
            for step_def in to_launch {
                in_flight.lock().await.insert(step_def.key.clone());
                let mgr = Arc::clone(&self);
                let pipeline_c = pipeline.clone();
                let run_c = run.clone();
                let actor_c = actor.clone();
                let state_c = Arc::clone(&state);
                let in_flight_c = Arc::clone(&in_flight);
                let handle_c = Arc::clone(&handle);
                let sem_c = Arc::clone(&step_semaphore);
                tokio::spawn(async move {
                    let permit = tokio::select! {
                        _ = handle_c.cancel.cancelled() => None,
                        p = sem_c.acquire_owned() => p.ok(),
                    };
                    if let Some(_permit) = permit {
                        if !handle_c.cancel.is_cancelled() {
                            mgr.execute_job_step(
                                pipeline_c,
                                run_c,
                                step_def.clone(),
                                actor_c,
                                state_c,
                                handle_c.clone(),
                            )
                            .await;
                        }
                    }
                    in_flight_c.lock().await.remove(&step_def.key);
                    handle_c.wake.notify_waiters();
                });
            }

            // 4. Recompute aggregate run status / check termination
            let (any_waiting_approval, any_non_terminal, any_failed, running_count) = {
                let guard = state.lock().await;
                let waiting = guard
                    .values()
                    .any(|s| s.status == PipelineStepStatus::WaitingForApproval);
                let non_term = guard.values().any(|s| !s.status.is_terminal());
                let failed = guard
                    .values()
                    .any(|s| s.status == PipelineStepStatus::Failed);
                let in_f = in_flight.lock().await.len();
                (waiting, non_term, failed, in_f)
            };

            if !any_non_terminal && running_count == 0 {
                let final_status = if handle.cancel.is_cancelled() {
                    PipelineRunStatus::Cancelled
                } else if any_failed {
                    PipelineRunStatus::Failed
                } else {
                    PipelineRunStatus::Succeeded
                };
                let err_msg = if final_status == PipelineRunStatus::Failed {
                    Some("One or more pipeline steps failed".to_string())
                } else {
                    None
                };
                let _ = self
                    .store
                    .update_pipeline_run_status(
                        run_id,
                        final_status,
                        None,
                        Some(Utc::now()),
                        err_msg.as_deref(),
                    )
                    .await;
                break;
            }

            let target_run_status = if any_waiting_approval && running_count == 0 {
                PipelineRunStatus::WaitingForApproval
            } else {
                PipelineRunStatus::Running
            };
            let _ = self
                .store
                .update_pipeline_run_status(run_id, target_run_status, None, None, None)
                .await;

            if progressed {
                // Re-evaluate immediately in case skipped steps unlocked downstream `always` edges
                continue;
            }

            tokio::select! {
                _ = handle.cancel.cancelled() => {},
                _ = handle.wake.notified() => {},
                _ = tokio::time::sleep(std::time::Duration::from_secs(2)) => {},
            }
        }

        if handle.cancel.is_cancelled() {
            let _ = self
                .store
                .update_pipeline_run_status(
                    run_id,
                    PipelineRunStatus::Cancelled,
                    None,
                    Some(Utc::now()),
                    Some("Cancelled by user"),
                )
                .await;
        }

        self.active_runs.write().await.remove(&run_id);
        info!(run_id = %run_id, pipeline = %pipeline.name, "pipeline run finished");
    }

    async fn execute_job_step(
        &self,
        pipeline: Pipeline,
        run: PipelineRun,
        step_def: PipelineStepDef,
        actor: ActorContext,
        state: Arc<Mutex<HashMap<String, PipelineStepRun>>>,
        handle: Arc<ActiveRunHandle>,
    ) {
        let run_id = run.id;
        let max_attempts = step_def.max_retries.saturating_add(1);

        // Snapshot upstream outputs & artifacts before running
        let upstream_outputs: HashMap<String, serde_json::Value> = {
            let guard = state.lock().await;
            guard
                .iter()
                .filter(|(_, s)| s.status == PipelineStepStatus::Succeeded)
                .map(|(k, s)| (k.clone(), s.outputs.clone()))
                .collect()
        };
        let upstream_artifacts = self
            .store
            .list_pipeline_artifacts(run_id, None)
            .await
            .unwrap_or_default();

        if let Err(e) = self
            .artifacts
            .prepare_step_dirs(
                run_id,
                &step_def.key,
                &upstream_outputs,
                &upstream_artifacts,
                &step_def.input_artifacts,
            )
            .await
        {
            self.fail_step(
                &state,
                &step_def.key,
                format!("prepare artifact dirs failed: {e}"),
            )
            .await;
            return;
        }

        // Merge pipeline + step MCP & Knowledge Source references
        let mut mcp_refs = pipeline.definition.mcp_servers.clone();
        mcp_refs.extend(step_def.mcp_servers.iter().cloned());
        let mut ks_refs = pipeline.definition.knowledge_sources.clone();
        ks_refs.extend(step_def.knowledge_sources.iter().cloned());
        let mut step_env = self
            .settings
            .resolve_pipeline_integrations_env(&mcp_refs, &ks_refs)
            .await
            .unwrap_or_default();

        for (k, v) in &step_def.env {
            if !is_blocked_child_env(k) {
                step_env.insert(k.clone(), v.clone());
            }
        }
        // Pass pipeline inputs safely as BURL_INPUT_<KEY> environment variables
        for (k, v) in &run.inputs {
            let suffix: String = k
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() {
                        c.to_ascii_uppercase()
                    } else {
                        '_'
                    }
                })
                .take(64)
                .collect();
            if !suffix.is_empty() {
                let env_key = format!("BURL_INPUT_{suffix}");
                if !is_blocked_child_env(&env_key) {
                    step_env.insert(env_key, v.clone());
                }
            }
        }
        step_env.insert("BURL_PIPELINE_ID".to_string(), pipeline.id.to_string());
        step_env.insert("BURL_PIPELINE_RUN_ID".to_string(), run_id.to_string());
        step_env.insert("BURL_PIPELINE_STEP_KEY".to_string(), step_def.key.clone());
        step_env.insert(
            "BURL_ARTIFACT_DIR".to_string(),
            self.artifacts
                .step_output_dir(run_id, &step_def.key)
                .display()
                .to_string(),
        );
        step_env.insert(
            "BURL_STEP_OUTPUT_FILE".to_string(),
            self.artifacts
                .step_output_json_path(run_id, &step_def.key)
                .display()
                .to_string(),
        );
        step_env.insert(
            "BURL_UPSTREAM_OUTPUTS_FILE".to_string(),
            self.artifacts
                .upstream_outputs_path(run_id, &step_def.key)
                .display()
                .to_string(),
        );
        step_env.insert(
            "BURL_UPSTREAM_ARTIFACTS_DIR".to_string(),
            self.artifacts
                .upstream_artifacts_dir(run_id, &step_def.key)
                .display()
                .to_string(),
        );
        step_env.insert(
            "BURL_INPUT_ARTIFACTS_DIR".to_string(),
            self.artifacts
                .upstream_artifacts_dir(run_id, &step_def.key)
                .display()
                .to_string(),
        );
        if let Some(img) = &step_def.container_image {
            step_env.insert("BURL_K8S_STEP_IMAGE".to_string(), img.clone());
        }
        if let Some(res) = &step_def.resources {
            if let Some(v) = &res.cpu_request {
                step_env.insert("BURL_K8S_STEP_CPU_REQUEST".to_string(), v.clone());
            }
            if let Some(v) = &res.cpu_limit {
                step_env.insert("BURL_K8S_STEP_CPU_LIMIT".to_string(), v.clone());
            }
            if let Some(v) = &res.memory_request {
                step_env.insert("BURL_K8S_STEP_MEMORY_REQUEST".to_string(), v.clone());
            }
            if let Some(v) = &res.memory_limit {
                step_env.insert("BURL_K8S_STEP_MEMORY_LIMIT".to_string(), v.clone());
            }
        }

        let rendered_prompt = render_step_prompt_for_agent(
            step_def.agent,
            &step_def.prompt,
            run_id,
            &run.inputs,
            &upstream_outputs,
            run.trigger_payload.as_ref(),
        );

        let repo_path = step_def
            .repo_path
            .clone()
            .or_else(|| pipeline.repo_path.clone());
        let base_branch = step_def
            .base_branch
            .clone()
            .or_else(|| pipeline.base_branch.clone());

        let mut last_error: Option<String> = None;

        for attempt in 1..=max_attempts {
            if handle.cancel.is_cancelled() {
                return;
            }

            let job_req = CreateJobRequest {
                title: Some(format!("[{}] {}", pipeline.name, step_def.name)),
                prompt: rendered_prompt.clone(),
                agent: step_def.agent,
                runtime_plugin_id: step_def.runtime_plugin_id.clone(),
                repo_path: repo_path.clone(),
                base_branch: base_branch.clone(),
                command_override: step_def.command_override.clone(),
                model: step_def.model.clone(),
                require_approval: step_def.require_approval,
                max_turns: step_def.max_turns,
                max_cost_usd: step_def.max_cost_usd,
                thinking_token_budget: step_def.thinking_token_budget,
                orchestrator_model: step_def.orchestrator_model.clone(),
                orchestrator_thinking_token_budget: step_def.orchestrator_thinking_token_budget,
                system_prompt: None,
                system_prompt_replace: false,
                visibility: Some(run.visibility),
                project_id: pipeline.project_id,
                task_id: None,
                runner_tags: Vec::new(),
                queue: None,
                auto_spawn_jobs: Some(false),
                auto_spawn_max_depth: None,
                auto_spawn_max_children: None,
            };

            let created_job = match self
                .jobs
                .create_and_start_job_with_env(job_req, &actor, step_env.clone())
                .await
            {
                Ok(j) => j,
                Err(e) => {
                    let is_rate_limited = matches!(e, BurlError::RateLimited(_));
                    last_error = Some(format!(
                        "failed to launch step job (attempt {attempt}): {e}"
                    ));
                    if is_rate_limited {
                        tokio::select! {
                            _ = handle.cancel.cancelled() => {
                                return;
                            }
                            _ = tokio::time::sleep(std::time::Duration::from_secs(5)) => {}
                        }
                    }
                    continue;
                }
            };

            let job_id = created_job.id;
            handle.active_job_ids.lock().await.insert(job_id);
            let step_snapshot = {
                let mut guard = state.lock().await;
                guard.get_mut(&step_def.key).map(|s| {
                    s.attempt = attempt;
                    s.job_id = Some(job_id);
                    s.status = PipelineStepStatus::Running;
                    s.clone()
                })
            };
            if let Some(s) = step_snapshot {
                let _ = self.store.update_pipeline_step(&s).await;
            }

            let final_job = self.wait_for_job_terminal(job_id, &handle.cancel).await;
            handle.active_job_ids.lock().await.remove(&job_id);

            let ws_path = final_job
                .as_ref()
                .and_then(|j| j.workspace_path.as_deref())
                .map(Path::new);

            // Always harvest outputs & artifacts (even on failure for diagnostics!)
            let (outputs, harvested) = self
                .artifacts
                .harvest_step_outputs(
                    run_id,
                    &step_def.key,
                    Some(job_id),
                    ws_path,
                    &step_def.output_artifacts,
                    &self.redactor,
                )
                .await
                .unwrap_or_else(|_| (serde_json::json!({}), Vec::new()));

            for art in &harvested {
                let _ = self.store.create_pipeline_artifact(art).await;
            }

            match final_job.map(|j| (j.status, j.error_message)) {
                Some((JobStatus::Succeeded, _)) => {
                    let snap = {
                        let mut guard = state.lock().await;
                        guard.get_mut(&step_def.key).map(|s| {
                            s.status = PipelineStepStatus::Succeeded;
                            s.outputs = outputs;
                            s.finished_at = Some(Utc::now());
                            s.error_message = None;
                            s.clone()
                        })
                    };
                    if let Some(s) = snap {
                        let _ = self.store.update_pipeline_step(&s).await;
                    }
                    return;
                }
                Some((JobStatus::Cancelled, err)) => {
                    let snap = {
                        let mut guard = state.lock().await;
                        guard.get_mut(&step_def.key).map(|s| {
                            s.status = PipelineStepStatus::Cancelled;
                            s.outputs = outputs;
                            s.finished_at = Some(Utc::now());
                            s.error_message = err.or_else(|| Some("Cancelled".to_string()));
                            s.clone()
                        })
                    };
                    if let Some(s) = snap {
                        let _ = self.store.update_pipeline_step(&s).await;
                    }
                    return;
                }
                other => {
                    let err_text = other
                        .and_then(|(_, e)| e)
                        .unwrap_or_else(|| format!("step job failed on attempt {attempt}"));
                    last_error = Some(err_text);
                    if attempt < max_attempts && !handle.cancel.is_cancelled() {
                        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                    } else {
                        let snap = {
                            let mut guard = state.lock().await;
                            guard.get_mut(&step_def.key).map(|s| {
                                s.status = PipelineStepStatus::Failed;
                                s.outputs = outputs;
                                s.finished_at = Some(Utc::now());
                                s.error_message = last_error.clone();
                                s.clone()
                            })
                        };
                        if let Some(s) = snap {
                            let _ = self.store.update_pipeline_step(&s).await;
                        }
                        return;
                    }
                }
            }
        }

        self.fail_step(
            &state,
            &step_def.key,
            last_error.unwrap_or_else(|| "step failed".to_string()),
        )
        .await;
    }

    async fn fail_step(
        &self,
        state: &Arc<Mutex<HashMap<String, PipelineStepRun>>>,
        step_key: &str,
        message: String,
    ) {
        let snap = {
            let mut guard = state.lock().await;
            guard.get_mut(step_key).map(|s| {
                s.status = PipelineStepStatus::Failed;
                s.finished_at = Some(Utc::now());
                s.error_message = Some(message);
                s.clone()
            })
        };
        if let Some(s) = snap {
            let _ = self.store.update_pipeline_step(&s).await;
        }
    }

    async fn wait_for_job_terminal(
        &self,
        job_id: Uuid,
        cancel: &CancellationToken,
    ) -> Option<burl_core::Job> {
        let mut rx = self.jobs.subscribe_job(job_id).await;
        loop {
            if let Ok(Some(job)) = self.store.get_job(job_id).await {
                if job.status.is_terminal() {
                    return Some(job);
                }
            }
            tokio::select! {
                _ = cancel.cancelled() => {
                    let _ = self.jobs.cancel_job(job_id).await;
                    return self.store.get_job(job_id).await.ok().flatten();
                }
                msg = rx.recv() => {
                    if let Ok(ev) = msg {
                        if let EventPayload::StatusChanged { to, .. } = ev.payload {
                            if to.is_terminal() {
                                // `emit_event` runs right before `update_job_status` commits; wait
                                // briefly for the DB row to reflect the terminal status before returning.
                                for _ in 0..50 {
                                    if let Ok(Some(job)) = self.store.get_job(job_id).await {
                                        if job.status.is_terminal() {
                                            return Some(job);
                                        }
                                    }
                                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                                }
                            }
                        }
                    }
                }
                _ = tokio::time::sleep(std::time::Duration::from_millis(500)) => {}
            }
        }
    }
}

fn enforce_pipeline_step_privileges(def: &PipelineDefinition, actor: &ActorContext) -> Result<()> {
    if actor.role.can_manage_system() {
        return Ok(());
    }
    for step in &def.steps {
        if step.agent == AgentKind::CustomShell {
            return Err(BurlError::Forbidden(format!(
                "step '{}': custom-shell steps require Admin or Operator role",
                step.key
            )));
        }
        if step
            .command_override
            .as_deref()
            .map(str::trim)
            .is_some_and(|s| !s.is_empty())
        {
            return Err(BurlError::Forbidden(format!(
                "step '{}': command_override requires Admin or Operator role",
                step.key
            )));
        }
    }
    Ok(())
}

fn parse_definition_from_req(
    req: &UpsertPipelineRequest,
) -> Result<(PipelineDefinition, Option<String>)> {
    if let Some(yaml) = req.yaml.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let def = PipelineDefinition::from_yaml(yaml)?;
        return Ok((def, Some(yaml.to_string())));
    }
    if let Some(mut def) = req.definition.clone() {
        def.normalize();
        validate_pipeline_definition(&def)?;
        let yaml = def.to_yaml().ok();
        return Ok((def, yaml));
    }
    Err(BurlError::InvalidRequest(
        "request must include either 'yaml' or 'definition'".to_string(),
    ))
}

fn compute_schedule_fields(
    raw_cron: Option<&str>,
    explicit_enabled: Option<bool>,
    existing_enabled: Option<bool>,
    now: chrono::DateTime<Utc>,
) -> (Option<String>, bool, Option<chrono::DateTime<Utc>>) {
    let schedule_cron = raw_cron
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let schedule_enabled = explicit_enabled.unwrap_or_else(|| match existing_enabled {
        Some(prev) => prev && schedule_cron.is_some(),
        None => schedule_cron.is_some(),
    });
    let next_run_at = if schedule_enabled {
        schedule_cron
            .as_deref()
            .and_then(|c| CronSchedule::parse(c).ok())
            .and_then(|s| s.next_after(now))
    } else {
        None
    };
    (schedule_cron, schedule_enabled, next_run_at)
}

fn apply_req_overrides(def: &mut PipelineDefinition, req: &UpsertPipelineRequest) {
    if let Some(rp) = req
        .repo_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        def.repo_path = Some(rp.to_string());
    }
    if let Some(bb) = req
        .base_branch
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        def.base_branch = Some(bb.to_string());
    }
    if let Some(vis) = req.visibility {
        def.visibility = vis;
    }
}

fn generate_webhook_secret() -> Result<String> {
    let rng = SystemRandom::new();
    let mut bytes = [0u8; 24];
    rng.fill(&mut bytes)
        .map_err(|_| BurlError::Store("failed to generate random webhook secret".to_string()))?;
    let mut hex = String::with_capacity(48);
    for b in bytes {
        hex.push_str(&format!("{:02x}", b));
    }
    Ok(format!("burl_whsec_{hex}"))
}

pub fn verify_hmac_sha256_signature(secret: &str, body: &[u8], header_value: &str) -> bool {
    let provided_hex = header_value
        .trim()
        .strip_prefix("sha256=")
        .unwrap_or(header_value.trim());
    let key = hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes());
    let tag = hmac::sign(&key, body);
    let mut expected_hex = String::with_capacity(64);
    for b in tag.as_ref() {
        expected_hex.push_str(&format!("{:02x}", b));
    }
    constant_time_eq(
        provided_hex.to_ascii_lowercase().as_bytes(),
        expected_hex.as_bytes(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verifies_hmac_sha256_webhook_signatures_in_constant_time() {
        let secret = "burl_whsec_test_secret";
        let body = br#"{"event":"push","ref":"refs/heads/main"}"#;
        let key = hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes());
        let tag = hmac::sign(&key, body);
        let hex: String = tag.as_ref().iter().map(|b| format!("{:02x}", b)).collect();

        assert!(verify_hmac_sha256_signature(
            secret,
            body,
            &format!("sha256={hex}")
        ));
        assert!(verify_hmac_sha256_signature(secret, body, &hex));
        assert!(!verify_hmac_sha256_signature(
            secret,
            b"tampered",
            &format!("sha256={hex}")
        ));
        assert!(!verify_hmac_sha256_signature(
            "wrong",
            body,
            &format!("sha256={hex}")
        ));
    }
}
