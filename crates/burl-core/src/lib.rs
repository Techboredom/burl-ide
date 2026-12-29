pub mod analytics;
pub mod audit;
pub mod error;
pub mod event;
pub mod identity;
pub mod job;
pub mod layout;
pub mod node;
pub mod pipeline;
pub mod plugin;
pub mod project;
pub mod queue;
pub mod runner;
pub mod security;
pub mod slurm;
pub mod webpush;

pub use analytics::{
    utc_month_start, DailyUsagePoint, MonthlySpendStatus, SpendLimitsConfig,
    UsageAnalyticsBuckets, UsageAnalyticsResponse, UsageBreakdownRow, UsageTotals,
};
pub use audit::{
    compute_command_entry_hash, compute_file_change_entry_hash, default_policy_rules,
    path_glob_match, sha256_hex, verify_job_audit_chain, ApprovalOutcome, AuditChainVerification,
    AuditQueryFilter, FileChangeKind, JobAuditSummary, JobCommandRun, JobFileChange, NewCommandRun,
    NewFileChange, PolicyAction, PolicyDecision, PolicyEngine, PolicyRule, PolicyTarget,
    AUDIT_GENESIS_HASH,
};
pub use error::{BurlError, Result};
pub use event::{
    DashboardEvent, EventPayload, JobEvent, NoticeLevel, OutputStream, PlanEntry, PlanEntryStatus,
};
pub use identity::{
    ActorContext, ApiTokenPublic, AuthMethod, ControlPlaneAuditEvent, NewControlPlaneAuditEvent,
    PresenceParticipant, Role, SessionRecord, User, UserJobTemplate,
};
pub use job::{
    AgentKind, AgentPresetInfo, ApprovalDecisionRequest, AutoSpawnConfig, ComparisonDetail,
    ComparisonVariantSpec, ComparisonVariantSummary, CreateComparisonRequest, CreateJobRequest,
    Job, JobComparison, JobStatus, JobVisibility, PromoteWinnerRequest, ResumeJobRequest,
    RewindJobRequest, SpawnChildJobRequest, SpawnChildJobResponse, SteerJobRequest,
    TurnCheckpointInfo,
};
pub use layout::{
    ensure_private_dir, is_sensitive_home_credential_path, move_managed_dir,
    prepare_home_subdirs, DataLayout, LayoutMigrationReport, ManagedPathOwner, UserPurgeReport,
};
pub use node::{
    node_allows_user, node_matches_assignment, node_matches_queue, node_matches_required_tags,
    normalize_assigned_users, normalize_queue_list, normalize_queue_name, normalize_runner_tags,
    CreateRunnerNodeRequest, NodeToServer, RunnerNode, RunnerNodeRuntimeUpdate, RunnerNodeStatus,
    ServerToNode, UpdateRunnerNodeRequest, DEFAULT_QUEUE_NAME,
};
pub use pipeline::{
    render_step_prompt, render_step_prompt_for_agent, starter_pipeline_templates,
    topological_layers, validate_pipeline_definition, ArtifactStorageKind, CronSchedule,
    EdgeCondition, KnowledgeSourceKind, KnowledgeSourcePublic, McpServerPublic,
    McpServerRuntimeConfig, McpTransport, Pipeline, PipelineArtifact, PipelineDefinition,
    PipelineRun, PipelineRunDetail, PipelineRunStatus, PipelineStarterTemplate, PipelineStepDef,
    PipelineStepKind, PipelineStepRun, PipelineStepStatus, PipelineTriggerKind, StepDependency,
    StepResources,
};
pub use plugin::{
    starter_runtime_plugins, validate_runtime_plugin, validate_runtime_plugin_id, RuntimePluginDef,
    RuntimePluginProtocol, RuntimePluginPublic, StreamJsonMapping,
};
pub use project::{
    ApplyJobToProjectRequest, ApplyJobToProjectResponse, CreateProjectRequest,
    CreateProjectTaskRequest, LaunchTaskJobRequest, Project, ProjectJobCounts, ProjectSourceKind,
    ProjectStats, ProjectSummary, ProjectTask, ProjectTaskCounts, ProjectTaskPriority,
    ProjectTaskStatus, UpdateProjectRequest, UpdateProjectTaskRequest, UploadProjectFilesRequest,
    UploadProjectFilesResponse, UploadedProjectFile,
};
pub use queue::{JobQueueLimitsConfig, JobQueueStatus, QueueUsageSummary, UserQueueUsage};
pub use runner::{
    detect_podman_runtime_mode, podman_global_args, resolve_container_exec_image,
    resolve_container_host_path, resolve_docker_host_path, AuthTerminalSpec, ContainerExecResult,
    ContainerExecSpec, DetectedPort, ExecOutput, JobRunner, LaunchSpec, OutputChunk,
    PodmanRuntimeMode, PreviewEndpoint, RecoveredJob, RecoveredJobState, RemoteTerminal, RunSpec,
    RunningProcess, WorkspaceHandle,
};
pub use security::{
    constant_time_eq, csv_escape_safe, hex_encode, is_allowed_launch_env, is_blocked_child_env,
    is_blocked_ssrf_hostname, is_blocked_ssrf_ip, is_blocked_ssrf_v4, is_blocked_ssrf_v6,
    is_burl_worker_launch, is_cloud_metadata_ip, is_control_plane_secret_env,
    normalize_lexical_rel_path, path_contains_git_component, percent_encode_component,
    scrub_std_command_env, shell_single_quote, validate_auth_subpath,
    validate_container_image_ref, validate_env_key, validate_git_ref_name, validate_model_name,
    CONTROL_PLANE_SECRET_ENVS, DANGEROUS_CHILD_ENV_VARS,
};
pub use slurm::{
    classify_slurm_state, validate_slurm_job_id, validate_slurm_value, SlurmClusterConfigPublic,
    SlurmClusterTestResult, SlurmJobLogsResponse, SlurmSubmitRequest, SlurmSubmittedJobInfo,
    SlurmTransport, UpsertSlurmClusterConfigRequest,
};
pub use webpush::{
    CreatePushSubscriptionRequest, PushSubscriptionKeys, PushSubscriptionPublic,
    PushSubscriptionsResponse, TestWebPushResponse,
};

/// Installs the `ring` crypto provider for `rustls` once per process.
/// Safe to call multiple times (no-op after the first initialization).
/// Intentionally uses `ring` to keep multi-arch builds free of `aws-lc-sys` C/CMake dependencies.
#[allow(deprecated)]
pub fn init_tls_provider() {
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}
