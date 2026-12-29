export type JobStatus =
  | "queued"
  | "provisioning"
  | "running"
  | "waiting_for_input"
  | "paused"
  | "succeeded"
  | "failed"
  | "cancelled";

export type AgentKind =
  | "claude-code"
  | "opencode"
  | "pi"
  | "antigravity"
  | "acp"
  | "native"
  | "custom-shell"
  | "plugin";

export interface AgentPresetInfo {
  kind: AgentKind;
  display_name: string;
  description: string;
  default_binary: string;
  resolved_binary: string | null;
  available: boolean;
  supports_model: boolean;
  plugin_id?: string | null;
  protocol?: string | null;
  source?: string | null;
}

export interface Job {
  id: string;
  title: string;
  prompt: string;
  agent: AgentKind;
  runtime_plugin_id?: string | null;
  repo_path: string;
  base_branch: string | null;
  worktree_branch: string | null;
  workspace_path: string | null;
  command_override: string | null;
  model: string | null;
  status: JobStatus;
  exit_code: number | null;
  error_message: string | null;
  created_at: string;
  started_at: string | null;
  finished_at: string | null;
  last_seq: number;
  turns: number;
  input_tokens: number;
  output_tokens: number;
  estimated_cost_usd: number | null;
  has_checkpoint: boolean;
  require_approval: boolean;
  max_turns: number | null;
  max_cost_usd: number | null;
  thinking_token_budget?: number | null;
  orchestrator_model?: string | null;
  orchestrator_thinking_token_budget?: number | null;
  system_prompt?: string | null;
  system_prompt_replace?: boolean;
  created_by?: string | null;
  created_by_name?: string | null;
  visibility?: JobVisibility;
  comparison_id?: string | null;
  project_id?: string | null;
  task_id?: string | null;
  runner_tags?: string[];
  queue?: string | null;
  assigned_node_id?: string | null;
  assigned_node_name?: string | null;
  auto_spawn_jobs?: boolean;
  auto_spawn_max_depth?: number | null;
  auto_spawn_max_children?: number | null;
  parent_job_id?: string | null;
  spawn_depth?: number;
  applied_to_project_at?: string | null;
  applied_commit_sha?: string | null;
}

export interface TurnCheckpointInfo {
  job_id: string;
  turn: number;
  git_head_sha?: string | null;
  git_tree_sha?: string | null;
  input_tokens: number;
  output_tokens: number;
  estimated_cost_usd?: number | null;
  summary?: string | null;
  created_at: string;
}

export interface RewindJobRequest {
  turn: number;
  restore_workspace?: boolean;
  prompt?: string | null;
}

export interface DiffReviewComment {
  id: string;
  file: string;
  line: number;
  side: "new" | "old";
  codeLine: string;
  note: string;
}

export interface CreateJobRequest {
  title?: string;
  prompt: string;
  agent: AgentKind;
  runtime_plugin_id?: string;
  repo_path?: string;
  base_branch?: string;
  command_override?: string;
  model?: string;
  require_approval?: boolean;
  max_turns?: number;
  max_cost_usd?: number;
  thinking_token_budget?: number;
  orchestrator_model?: string;
  orchestrator_thinking_token_budget?: number;
  system_prompt?: string;
  system_prompt_replace?: boolean;
  visibility?: JobVisibility;
  project_id?: string;
  task_id?: string;
  runner_tags?: string[];
  queue?: string;
  auto_spawn_jobs?: boolean;
  auto_spawn_max_depth?: number;
  auto_spawn_max_children?: number;
}

export interface AutoSpawnConfig {
  default_enabled: boolean;
  default_max_depth: number;
  default_max_children: number;
  hard_max_depth: number;
  hard_max_children: number;
  auto_spawn_on_completion: boolean;
  auto_spawn_next_project_task: boolean;
  auto_commit_to_branch: boolean;
}

export type SlurmTransport = "local" | "ssh";

export interface SlurmClusterConfigPublic {
  enabled: boolean;
  transport: SlurmTransport;
  ssh_host?: string | null;
  ssh_port: number;
  ssh_user?: string | null;
  has_ssh_private_key: boolean;
  remote_workdir?: string | null;
  partition?: string | null;
  account?: string | null;
  qos?: string | null;
  time_limit?: string | null;
  mem?: string | null;
  cpus?: number | null;
  gpus?: string | null;
  gres?: string | null;
  container_image?: string | null;
  container_runtime?: string | null;
  extra_sbatch_args: string[];
  allowed_partitions: string[];
  sbatch_bin: string;
  squeue_bin: string;
  sacct_bin: string;
  scancel_bin: string;
  sinfo_bin: string;
}

export interface UpsertSlurmClusterConfigRequest extends Omit<SlurmClusterConfigPublic, "has_ssh_private_key"> {
  ssh_private_key?: string;
  clear_ssh_private_key?: boolean;
}

export interface SlurmClusterTestResult {
  ok: boolean;
  transport: SlurmTransport;
  version?: string | null;
  partitions?: string | null;
  error?: string | null;
}

export interface PlanEntry {
  content: string;
  status: "pending" | "in_progress" | "completed";
  priority?: string;
}

export type EventPayload =
  | {
      kind: "status_changed";
      from: JobStatus | null;
      to: JobStatus;
      message?: string;
    }
  | {
      kind: "raw_output";
      stream: "stdout" | "stderr";
      text: string;
    }
  | {
      kind: "agent_message";
      role: string;
      text: string;
    }
  | {
      kind: "agent_message_delta";
      message_id?: string | null;
      role: string;
      delta: string;
    }
  | {
      kind: "thinking";
      text: string;
    }
  | {
      kind: "plan_updated";
      entries: PlanEntry[];
    }
  | {
      kind: "tool_call_started";
      call_id?: string;
      tool: string;
      input: unknown;
      /** Set when this tool call originates from a read-only sub-agent delegated by spawn_subagent; carries the sub-agent's task label. */
      subagent?: string | null;
    }
  | {
      kind: "tool_call_finished";
      call_id?: string;
      tool: string | null;
      output?: string;
      is_error: boolean;
      /** Set when this tool call originates from a read-only sub-agent delegated by spawn_subagent; carries the sub-agent's task label. */
      subagent?: string | null;
    }
  | {
      kind: "approval_requested";
      request_id: string;
      tool: string;
      title: string;
      input: unknown;
    }
  | {
      kind: "approval_resolved";
      request_id: string;
      approved: boolean;
      note?: string;
      actor_id?: string | null;
      actor_name?: string | null;
    }
  | {
      kind: "steering_injected";
      message: string;
      actor_id?: string | null;
      actor_name?: string | null;
    }
  | {
      kind: "usage_updated";
      turn: number;
      input_tokens: number;
      output_tokens: number;
      total_tokens: number;
      estimated_cost_usd?: number | null;
    }
  | {
      kind: "system_notice";
      level: "info" | "warn" | "error";
      message: string;
    };

export interface JobEvent {
  job_id: string;
  seq: number;
  ts: string;
  payload: EventPayload;
}

export type JobStreamFrame =
  | { type: "event"; event: JobEvent }
  | { type: "replay_complete"; last_seq: number }
  | { type: "presence"; participants: PresenceParticipant[] };

export type DashboardMessage =
  | { kind: "snapshot"; jobs: Job[] }
  | { kind: "job_created"; job: Job }
  | { kind: "job_updated"; job: Job }
  | { kind: "job_deleted"; job_id: string };

export interface HealthInfo {
  status: string;
  version: string;
  auth_required: boolean;
  oidc_enabled?: boolean;
  oidc_provider_name?: string | null;
  local_auth_enabled?: boolean;
  ldap_enabled?: boolean;
  password_login_enabled?: boolean;
  db_ok?: boolean;
  shutting_down?: boolean;
}

export interface ServerInfo {
  version: string;
  default_repo_path: string;
  startup_default_repo_path?: string;
  runner: string;
  store: string;
  notifications_enabled: boolean;
  max_concurrent_jobs: number;
  max_concurrent_jobs_per_user?: number | null;
  max_queued_jobs_per_user?: number | null;
  fair_scheduling?: boolean;
  active_jobs_count?: number;
  queued_jobs_count?: number;
  default_max_turns: number | null;
  default_max_cost_usd: number | null;
  schema_version?: number;
  max_job_age_secs?: number | null;
  max_audit_age_secs?: number | null;
  audit_webhook_enabled?: boolean;
  max_jobs?: number | null;
  rate_limit_rps?: number;
  k8s_pvc_mounted?: boolean;
  encryption_source?: string;
  multi_user?: boolean;
  oidc_enabled?: boolean;
  oidc_provider_name?: string | null;
  local_auth_enabled?: boolean;
  ldap_enabled?: boolean;
  password_login_enabled?: boolean;
  artifact_storage_kind?: string;
  preview_enabled?: boolean;
  preview_isolation_mode?: PreviewIsolationMode;
  preview_domain?: string | null;
  preview_port?: number | null;
  connected_nodes?: number;
  local_sandbox?: string;
  multi_user_mode?: boolean;
  default_visibility?: JobVisibility;
  ephemeral_job_home?: boolean;
  max_user_storage_mb?: number | null;
}

export interface UserHomeStorageInfo {
  home_enabled: boolean;
  ephemeral_job_home: boolean;
  mount_path: string;
  scope: "personal" | "shared";
  used_bytes: number;
  file_count: number;
  total_used_bytes: number;
  quota_bytes?: number | null;
  multi_user_mode: boolean;
  local_sandbox: string;
  runner: string;
  default_visibility: string;
}

export interface HomeFilesResponse {
  scope: "personal" | "shared";
  mount_path: string;
  path: string;
  entries: FileEntry[];
}

export type PreviewIsolationMode = "domain" | "port" | "sandboxed";

export interface PreviewTicketResponse {
  mode: PreviewIsolationMode;
  url: string;
  ticket: string | null;
}

export interface DetectedPort {
  port: number;
  process?: string | null;
  pid?: number | null;
  address?: string | null;
  source: "job_process" | "terminal_pty" | "pod" | "localhost" | string;
}

export interface JobPortsResponse {
  ports: DetectedPort[];
  preview_enabled: boolean;
  isolation_mode?: PreviewIsolationMode;
  runner: string;
}

export interface FileEntry {
  name: string;
  path: string;
  is_dir: boolean;
  size: number;
}

export interface FileContentResponse {
  path: string;
  content: string;
  size: number;
  is_binary: boolean;
}

export interface WorkspaceSearchMatch {
  path: string;
  line: number;
  text: string;
}

export interface WorkspaceSearchResponse {
  query: string;
  matches: WorkspaceSearchMatch[];
  truncated: boolean;
}

export interface GitChangedFile {
  path: string;
  status: string;
  staged: boolean;
  unstaged: boolean;
}

export interface GitStatusResponse {
  is_git_repo: boolean;
  branch: string | null;
  clean: boolean;
  files: GitChangedFile[];
}

export interface GitDiffResponse {
  is_git_repo: boolean;
  path: string | null;
  diff: string;
}

export interface GitActionResponse {
  ok: boolean;
  output: string;
}

export type ForgeKind = "forgejo" | "github" | "gitlab";

export interface ForgeRemoteInfo {
  is_git_repo: boolean;
  remote_url: string | null;
  forge_kind: ForgeKind | null;
  host: string | null;
  api_origin: string | null;
  owner: string | null;
  repo: string | null;
  head_branch: string | null;
  default_base: string | null;
  has_api_token: boolean;
  gh_fallback_available: boolean;
}

export interface GitCreatePrResponse {
  ok: boolean;
  url: string | null;
  output: string;
  provider?: string | null;
}

export interface GitBranchesResponse {
  is_git_repo: boolean;
  current: string | null;
  branches: string[];
}

export interface GitLogEntry {
  hash: string;
  short_hash: string;
  author: string;
  date: string;
  subject: string;
}

export interface GitLogResponse {
  is_git_repo: boolean;
  commits: GitLogEntry[];
}

// --- Phase 7B: Managed Repositories & Settings ---

export interface RepoSummary {
  id: string;
  name: string;
  path: string;
  remote_url: string | null;
  branch: string | null;
  source: "cached" | "local" | string;
}

export type GitCredentialKind = "https_token" | "ssh_key";

export interface GitCredentialPublic {
  id: string;
  name: string;
  host: string;
  kind: GitCredentialKind;
  username: string | null;
  has_secret: boolean;
  created_at: string;
  owner_user_id?: string | null;
  owner_name?: string | null;
  scope?: "personal" | "global" | string;
}

export interface UpsertGitCredentialRequest {
  id?: string;
  name: string;
  host: string;
  kind: GitCredentialKind;
  username?: string;
  secret?: string;
  personal?: boolean;
}

export type ModelProviderKind =
  | "ollama"
  | "lm-studio"
  | "vllm"
  | "bifrost"
  | "litellm"
  | "aws-bedrock"
  | "azure-foundry"
  | "vertex-ai"
  | "openai-compatible"
  | "anthropic";

export interface ModelProviderPublic {
  id: string;
  name: string;
  kind: ModelProviderKind;
  base_url: string;
  default_model: string | null;
  has_api_key: boolean;
  is_default: boolean;
  created_at: string;
}

export interface UpsertModelProviderRequest {
  id?: string;
  name: string;
  kind: ModelProviderKind;
  base_url: string;
  api_key?: string;
  default_model?: string;
  is_default?: boolean;
}

export interface ProviderTestResult {
  ok: boolean;
  latency_ms: number;
  models: string[];
  error: string | null;
}

export interface DiscoveredModel {
  id: string;
  provider_id: string;
  provider_name: string;
  provider_kind: ModelProviderKind;
  qualified_id: string;
}

export interface NativeSystemPromptDefaults {
  profile: string;
  custom_prompt?: string | null;
  replace_default: boolean;
  effective_prompt: string;
  builtin_prompts: Record<string, string>;
}

export interface RuntimeConfigPublic {
  kind: AgentKind;
  binary_path: string | null;
  default_model: string | null;
  orchestrator_model?: string | null;
  orchestrator_thinking_token_budget?: number | null;
  system_prompt_profile?: string | null;
  system_prompt?: string | null;
  system_prompt_replace?: boolean;
  extra_args: string[];
  env_vars: Record<string, string>;
  secret_env_keys: string[];
  updated_at: string | null;
}

export interface UpsertRuntimeConfigRequest {
  binary_path?: string | null;
  default_model?: string | null;
  orchestrator_model?: string | null;
  orchestrator_thinking_token_budget?: number | null;
  system_prompt_profile?: string | null;
  system_prompt?: string | null;
  system_prompt_replace?: boolean;
  extra_args: string[];
  env_vars: Record<string, string>;
  secret_env_vars: Record<string, string>;
  remove_secret_keys: string[];
}

export interface RuntimeTestResult {
  ok: boolean;
  kind: AgentKind;
  binary: string | null;
  version_output: string | null;
  error: string | null;
}

export interface CliConfigFileResponse {
  tool: string;
  path: string;
  exists: boolean;
  content: string;
}

// --- Phase 8: Agent Change & Command Audit Trail + Policies ---

export type ApprovalOutcome = "auto" | "approved" | "denied" | "policy_denied";

export type FileChangeKind = "created" | "modified" | "deleted" | "renamed";

export type PolicyAction = "allow" | "require_approval" | "deny";

export type PolicyTarget = "command" | "path";

export interface PolicyRule {
  id: string;
  name: string;
  target: PolicyTarget;
  pattern: string;
  action: PolicyAction;
  enabled: boolean;
  description?: string | null;
}

export interface UpsertPolicyRuleRequest {
  id?: string;
  name: string;
  target: PolicyTarget;
  pattern: string;
  action: PolicyAction;
  enabled?: boolean;
  description?: string;
}

export interface JobCommandRun {
  id: string;
  job_id: string;
  job_title: string;
  repo_path: string;
  agent: AgentKind;
  chain_seq: number;
  event_seq?: number | null;
  turn?: number | null;
  tool_call_id?: string | null;
  tool_name: string;
  command: string;
  working_dir?: string | null;
  started_at: string;
  finished_at?: string | null;
  duration_ms?: number | null;
  exit_code?: number | null;
  output_excerpt?: string | null;
  approval_outcome: ApprovalOutcome;
  policy_action?: PolicyAction | null;
  policy_rule?: string | null;
  actor_id?: string | null;
  actor_name?: string | null;
  prev_hash: string;
  entry_hash: string;
}

export interface JobFileChange {
  id: string;
  job_id: string;
  job_title: string;
  repo_path: string;
  agent: AgentKind;
  chain_seq: number;
  event_seq?: number | null;
  turn?: number | null;
  tool_call_id?: string | null;
  source: string;
  change_kind: FileChangeKind;
  path: string;
  old_path?: string | null;
  before_sha256?: string | null;
  after_sha256?: string | null;
  added_lines: number;
  removed_lines: number;
  diff_patch?: string | null;
  approval_outcome: ApprovalOutcome;
  policy_action?: PolicyAction | null;
  policy_rule?: string | null;
  created_at: string;
  actor_id?: string | null;
  actor_name?: string | null;
  prev_hash: string;
  entry_hash: string;
}

export interface AuditChainVerification {
  valid: boolean;
  total_entries: number;
  head_hash?: string | null;
  broken_at_seq?: number | null;
  error?: string | null;
}

export interface JobAuditSummary {
  job_id: string;
  commands: JobCommandRun[];
  file_changes: JobFileChange[];
  chain: AuditChainVerification;
}

export interface AuditQueryParams {
  job_id?: string;
  repo?: string;
  agent?: AgentKind | "";
  path_glob?: string;
  command?: string;
  exit_status?: "" | "ok" | "error" | "denied";
  since?: string;
  until?: string;
  limit?: number;
}

export function isActiveStatus(status: JobStatus): boolean {
  return (
    status === "queued" ||
    status === "provisioning" ||
    status === "running" ||
    status === "waiting_for_input" ||
    status === "paused"
  );
}

// --- Phase 9: Multi-User Identity, RBAC, Sessions & OIDC SSO ---

export type Role = "viewer" | "approver" | "developer" | "operator" | "admin";

export type JobVisibility = "shared" | "private";

export type AuthMethod =
  | "loopback"
  | "static_token"
  | "trusted_proxy"
  | "session_cookie"
  | "api_token";

export interface ActorContext {
  user_id?: string | null;
  username: string;
  display_name: string;
  email?: string | null;
  avatar_url?: string | null;
  role: Role;
  auth_method: AuthMethod;
}

export interface MePermissions {
  can_create_jobs: boolean;
  can_manage_system: boolean;
  can_manage_users: boolean;
}

export interface MeResponse {
  user: ActorContext;
  auth_source?: "local" | "ldap" | "oidc" | string;
  has_password?: boolean;
  permissions: MePermissions;
  auth_required: boolean;
  oidc_enabled: boolean;
  oidc_provider_name?: string | null;
  local_auth_enabled?: boolean;
  ldap_enabled?: boolean;
  password_login_enabled?: boolean;
}

export interface UserRecord {
  id: string;
  username: string;
  display_name: string;
  email?: string | null;
  avatar_url?: string | null;
  role: Role;
  auth_source?: "local" | "ldap" | "oidc" | string;
  oidc_subject?: string | null;
  oidc_issuer?: string | null;
  ldap_dn?: string | null;
  has_password?: boolean;
  disabled: boolean;
  created_at: string;
  last_login_at?: string | null;
}

export interface ApiTokenPublic {
  id: string;
  user_id: string;
  name: string;
  token_prefix: string;
  scopes: string[];
  created_at: string;
  expires_at?: string | null;
  last_used_at?: string | null;
  revoked_at?: string | null;
}

export interface CreateApiTokenRequest {
  name: string;
  scopes?: string[];
  expires_in_days?: number;
}

export interface CreateApiTokenResponse {
  token: ApiTokenPublic;
  plaintext: string;
}

export interface CreateUserRequest {
  username: string;
  display_name?: string;
  email?: string;
  role: Role;
  password?: string;
  create_pat?: boolean;
  pat_name?: string;
}

export interface LdapConfigPublic {
  enabled: boolean;
  source: "settings" | "env" | "none" | string;
  url: string;
  start_tls: boolean;
  insecure_skip_verify: boolean;
  has_ca_cert: boolean;
  bind_dn?: string | null;
  has_bind_password: boolean;
  user_base_dn: string;
  user_filter: string;
  user_dn_template?: string | null;
  username_attr: string;
  display_name_attr: string;
  email_attr: string;
  group_attr: string;
  group_base_dn?: string | null;
  group_filter: string;
  admin_groups: string[];
  operator_groups: string[];
  developer_groups: string[];
  approver_groups: string[];
  viewer_groups: string[];
  default_role: Role;
}

export interface UpsertLdapConfigRequest {
  enabled: boolean;
  url: string;
  start_tls: boolean;
  insecure_skip_verify: boolean;
  ca_cert_pem?: string | null;
  clear_ca_cert?: boolean;
  bind_dn?: string | null;
  bind_password?: string | null;
  clear_bind_password?: boolean;
  user_base_dn: string;
  user_filter: string;
  user_dn_template?: string | null;
  username_attr: string;
  display_name_attr: string;
  email_attr: string;
  group_attr: string;
  group_base_dn?: string | null;
  group_filter: string;
  admin_groups: string[];
  operator_groups: string[];
  developer_groups: string[];
  approver_groups: string[];
  viewer_groups: string[];
  default_role?: Role;
}

export interface LdapTestResult {
  ok: boolean;
  latency_ms: number;
  message: string;
  user_dn?: string | null;
  username?: string | null;
  display_name?: string | null;
  email?: string | null;
  groups: string[];
  mapped_role?: Role | null;
}

export interface CreateUserResponse {
  user: UserRecord;
  pat: CreateApiTokenResponse | null;
}

export interface ControlPlaneAuditEvent {
  id: string;
  ts: string;
  actor_id?: string | null;
  actor_name?: string | null;
  actor_role?: Role | null;
  action: string;
  target_type?: string | null;
  target_id?: string | null;
  summary: string;
  metadata?: Record<string, unknown>;
  ip_address?: string | null;
}

export interface UserJobTemplate {
  id: string;
  user_id: string;
  name: string;
  description?: string | null;
  agent: AgentKind;
  prompt: string;
  model?: string | null;
  require_approval: boolean;
  max_turns?: number | null;
  max_cost_usd?: number | null;
  thinking_token_budget?: number | null;
  orchestrator_model?: string | null;
  orchestrator_thinking_token_budget?: number | null;
  system_prompt?: string | null;
  system_prompt_replace?: boolean;
  auto_spawn_jobs?: boolean;
  auto_spawn_max_depth?: number | null;
  auto_spawn_max_children?: number | null;
  visibility: JobVisibility;
  created_at: string;
  updated_at: string;
}

export interface PresenceParticipant {
  connection_id: string;
  user_id: string;
  display_name: string;
  role: Role;
  surface: "stream" | "terminal" | string;
  connected_at: string;
}

// --- Phase 10: Job Pipelines (DAGs), Artifacts, Triggers & MCP / Knowledge ---

export type PipelineStepKind = "job" | "approval";

export type EdgeCondition = "on_success" | "on_failure" | "always";

export interface StepDependency {
  step: string;
  condition: EdgeCondition;
}

export interface StepResources {
  cpu_request?: string | null;
  cpu_limit?: string | null;
  memory_request?: string | null;
  memory_limit?: string | null;
}

export interface PipelineStepDef {
  key: string;
  name: string;
  kind: PipelineStepKind;
  depends_on: StepDependency[];
  agent: AgentKind;
  prompt: string;
  repo_path?: string | null;
  base_branch?: string | null;
  model?: string | null;
  command_override?: string | null;
  require_approval: boolean;
  max_turns?: number | null;
  max_cost_usd?: number | null;
  thinking_token_budget?: number | null;
  orchestrator_model?: string | null;
  orchestrator_thinking_token_budget?: number | null;
  max_retries: number;
  container_image?: string | null;
  resources?: StepResources | null;
  env: Record<string, string>;
  input_artifacts: string[];
  output_artifacts: string[];
  mcp_servers: string[];
  knowledge_sources: string[];
  approval_message?: string | null;
}

export interface PipelineDefinition {
  name: string;
  description?: string | null;
  repo_path?: string | null;
  base_branch?: string | null;
  visibility: JobVisibility;
  schedule_cron?: string | null;
  webhook_enabled: boolean;
  default_inputs: Record<string, string>;
  mcp_servers: string[];
  knowledge_sources: string[];
  steps: PipelineStepDef[];
}

export interface Pipeline {
  id: string;
  name: string;
  description?: string | null;
  repo_path?: string | null;
  base_branch?: string | null;
  source_path?: string | null;
  definition: PipelineDefinition;
  yaml_source?: string | null;
  schedule_cron?: string | null;
  schedule_enabled: boolean;
  next_run_at?: string | null;
  webhook_enabled: boolean;
  webhook_secret_configured: boolean;
  visibility: JobVisibility;
  created_by?: string | null;
  created_by_name?: string | null;
  created_at: string;
  updated_at: string;
  last_run_at?: string | null;
  project_id?: string | null;
}

export interface UpsertPipelineRequest {
  yaml?: string;
  definition?: PipelineDefinition;
  schedule_enabled?: boolean;
  webhook_enabled?: boolean;
  repo_path?: string;
  base_branch?: string;
  visibility?: JobVisibility;
  project_id?: string | null;
}

export interface UpsertPipelineResponse {
  pipeline: Pipeline;
  webhook_secret?: string | null;
}

export type PipelineRunStatus =
  | "pending"
  | "running"
  | "waiting_for_approval"
  | "succeeded"
  | "failed"
  | "cancelled";

export type PipelineStepStatus =
  | "pending"
  | "running"
  | "waiting_for_approval"
  | "succeeded"
  | "failed"
  | "skipped"
  | "cancelled";

export type PipelineTriggerKind = "manual" | "cron" | "webhook" | "repo_sync";

export interface PipelineRun {
  id: string;
  pipeline_id: string;
  pipeline_name: string;
  status: PipelineRunStatus;
  trigger_kind: PipelineTriggerKind;
  trigger_actor?: string | null;
  trigger_payload?: unknown;
  inputs: Record<string, string>;
  visibility: JobVisibility;
  created_by?: string | null;
  created_by_name?: string | null;
  created_at: string;
  started_at?: string | null;
  finished_at?: string | null;
  error_message?: string | null;
}

export interface PipelineStepRun {
  id: string;
  run_id: string;
  step_key: string;
  step_name: string;
  kind: PipelineStepKind;
  status: PipelineStepStatus;
  job_id?: string | null;
  attempt: number;
  max_retries: number;
  outputs: Record<string, unknown>;
  approval_note?: string | null;
  approved_by_id?: string | null;
  approved_by_name?: string | null;
  started_at?: string | null;
  finished_at?: string | null;
  error_message?: string | null;
}

export type ArtifactStorageKind = "local" | "pvc" | "s3";

export interface PipelineArtifact {
  id: string;
  run_id: string;
  step_key: string;
  job_id?: string | null;
  name: string;
  content_type: string;
  size_bytes: number;
  sha256: string;
  storage_kind: ArtifactStorageKind;
  storage_uri: string;
  metadata: unknown;
  created_at: string;
}

export interface PipelineRunDetail {
  run: PipelineRun;
  pipeline?: Pipeline | null;
  steps: PipelineStepRun[];
  artifacts: PipelineArtifact[];
  layers: string[][];
}

export interface PipelineStarterTemplate {
  id: string;
  name: string;
  category: string;
  description: string;
  yaml: string;
  definition: PipelineDefinition;
}

export type McpTransport = "stdio" | "sse" | "streamable_http";

export interface McpServerPublic {
  id: string;
  name: string;
  description?: string | null;
  transport: McpTransport;
  command?: string | null;
  args: string[];
  url?: string | null;
  env: Record<string, string>;
  secret_env_keys: string[];
  has_auth_header: boolean;
  enabled: boolean;
  created_at: string;
  updated_at: string;
}

export interface UpsertMcpServerRequest {
  id?: string;
  name: string;
  description?: string;
  transport: McpTransport;
  command?: string;
  args?: string[];
  url?: string;
  env?: Record<string, string>;
  secret_env?: Record<string, string>;
  remove_secret_env_keys?: string[];
  auth_header?: string;
  clear_auth_header?: boolean;
  enabled?: boolean;
}

export type KnowledgeSourceKind =
  | "pgvector"
  | "qdrant"
  | "weaviate"
  | "docs_mcp"
  | "http_search"
  | "local_docs";

export interface KnowledgeSourcePublic {
  id: string;
  name: string;
  description?: string | null;
  kind: KnowledgeSourceKind;
  endpoint?: string | null;
  collection_or_index?: string | null;
  embedding_model?: string | null;
  mcp_server_id?: string | null;
  has_api_key: boolean;
  config: Record<string, unknown>;
  enabled: boolean;
  created_at: string;
  updated_at: string;
}

export interface UpsertKnowledgeSourceRequest {
  id?: string;
  name: string;
  description?: string;
  kind: KnowledgeSourceKind;
  endpoint?: string;
  collection_or_index?: string;
  embedding_model?: string;
  mcp_server_id?: string;
  api_key?: string;
  clear_api_key?: boolean;
  config?: Record<string, unknown>;
  enabled?: boolean;
}

export interface IntegrationTestResult {
  ok: boolean;
  latency_ms: number;
  message: string;
}

// --- Milestone 1: Native Forgejo / Gitea / GitHub / GitLab Integrations ---

export interface ForgeIntegrationPublic {
  id: string;
  name: string;
  forge_kind: ForgeKind;
  repo_path: string;
  api_base_url?: string | null;
  trigger_mention: string;
  trigger_label: string;
  trigger_on_ci_failure: boolean;
  post_comments: boolean;
  agent: AgentKind;
  model?: string | null;
  base_branch?: string | null;
  enabled: boolean;
  has_secret: boolean;
  webhook_path: string;
  created_at: string;
  updated_at: string;
}

export interface UpsertForgeIntegrationRequest {
  id?: string;
  name: string;
  forge_kind: ForgeKind;
  repo_path: string;
  api_base_url?: string;
  trigger_mention?: string;
  trigger_label?: string;
  trigger_on_ci_failure?: boolean;
  post_comments?: boolean;
  agent?: AgentKind;
  model?: string;
  base_branch?: string;
  enabled?: boolean;
}

export interface UpsertForgeIntegrationResponse {
  integration: ForgeIntegrationPublic;
  webhook_secret?: string | null;
}

// ---------------------------------------------------------------------------
// Phase 13: Pluggable Agent Runtimes
// ---------------------------------------------------------------------------

export type RuntimePluginProtocol = "stream-json" | "acp" | "plain-text";

export interface StreamJsonMapping {
  type_field?: string | null;
  text_delta_types?: string[];
  text_field?: string | null;
  assistant_types?: string[];
  tool_use_types?: string[];
  tool_name_field?: string | null;
  tool_input_field?: string | null;
  tool_result_types?: string[];
  tool_output_field?: string | null;
  error_types?: string[];
  usage_input_field?: string | null;
  usage_output_field?: string | null;
  cost_field?: string | null;
}

export interface RuntimePluginDef {
  id: string;
  display_name: string;
  description: string;
  protocol: RuntimePluginProtocol;
  binary: string;
  args_template: string[];
  model_flag?: string | null;
  max_turns_flag?: string | null;
  version_args: string[];
  supports_model: boolean;
  default_model?: string | null;
  k8s_image?: string | null;
  env_vars: Record<string, string>;
  stream_json?: StreamJsonMapping | null;
  enabled: boolean;
}

export interface RuntimePluginPublic extends RuntimePluginDef {
  secret_env_keys: string[];
  source: string;
  available: boolean;
  resolved_binary: string | null;
  updated_at?: string | null;
}

export interface UpsertRuntimePluginRequest {
  manifest?: string;
  plugin?: RuntimePluginDef;
  secret_env_vars?: Record<string, string>;
  remove_secret_keys?: string[];
}

export interface RuntimePluginTestResult {
  ok: boolean;
  id: string;
  binary: string | null;
  version_output: string | null;
  error: string | null;
}

// --- Phase 18: Parallel "Best-of-N" / Model Arena Comparisons ---

export interface ComparisonVariantSpec {
  label?: string;
  agent: AgentKind;
  runtime_plugin_id?: string;
  model?: string;
  command_override?: string;
}

export interface CreateComparisonRequest {
  title?: string;
  prompt: string;
  repo_path?: string;
  base_branch?: string;
  require_approval?: boolean;
  max_turns?: number;
  max_cost_usd?: number;
  thinking_token_budget?: number;
  orchestrator_model?: string;
  orchestrator_thinking_token_budget?: number;
  visibility?: JobVisibility;
  project_id?: string;
  variants: ComparisonVariantSpec[];
}

export interface JobComparison {
  id: string;
  title: string;
  prompt: string;
  repo_path: string;
  base_branch?: string | null;
  winner_job_id?: string | null;
  created_by?: string | null;
  created_by_name?: string | null;
  visibility?: JobVisibility;
  created_at: string;
  resolved_at?: string | null;
  project_id?: string | null;
}

export interface ComparisonVariantSummary {
  job: Job;
  variant_label: string;
  duration_secs?: number | null;
  files_changed: number;
  added_lines: number;
  removed_lines: number;
  diff_files: string[];
  commands_total: number;
  commands_failed: number;
  last_command_exit_code?: number | null;
  is_winner: boolean;
}

export interface ComparisonDetail {
  comparison: JobComparison;
  variants: ComparisonVariantSummary[];
  overall_status: "running" | "ready" | "resolved" | "failed" | string;
}

export interface PromoteWinnerRequest {
  winner_job_id: string;
  cleanup_losers?: boolean;
}

// --- Phase 19: Cost, Usage & Agent Analytics Dashboard + Spend Caps ---

export interface SpendLimitsConfig {
  global_monthly_usd?: number | null;
  default_user_monthly_usd?: number | null;
  per_user_monthly_usd: Record<string, number>;
  warn_threshold_pct: number;
}

export interface MonthlySpendStatus {
  month: string;
  global_spent_usd: number;
  global_limit_usd?: number | null;
  global_pct?: number | null;
  user_spent_usd: number;
  user_limit_usd?: number | null;
  user_pct?: number | null;
  warn_threshold_pct: number;
  global_exceeded: boolean;
  user_exceeded: boolean;
}

export interface UsageTotals {
  total_jobs: number;
  active_jobs: number;
  succeeded_jobs: number;
  failed_jobs: number;
  cancelled_jobs: number;
  success_rate_pct: number;
  total_turns: number;
  input_tokens: number;
  output_tokens: number;
  total_tokens: number;
  total_cost_usd: number;
  avg_cost_per_job_usd: number;
  avg_duration_secs?: number | null;
}

export interface DailyUsagePoint {
  day: string;
  jobs: number;
  succeeded: number;
  failed: number;
  cancelled: number;
  input_tokens: number;
  output_tokens: number;
  cost_usd: number;
  avg_duration_secs?: number | null;
}

export interface UsageBreakdownRow {
  key: string;
  label: string;
  jobs: number;
  succeeded: number;
  failed: number;
  cancelled: number;
  success_rate_pct: number;
  input_tokens: number;
  output_tokens: number;
  cost_usd: number;
  avg_duration_secs?: number | null;
}

export interface UsageAnalyticsResponse {
  days: number;
  since: string;
  until: string;
  totals: UsageTotals;
  daily: DailyUsagePoint[];
  by_user: UsageBreakdownRow[];
  by_repo: UsageBreakdownRow[];
  by_agent: UsageBreakdownRow[];
  by_model: UsageBreakdownRow[];
  monthly_spend: MonthlySpendStatus;
}

export interface UsageAnalyticsQuery {
  days?: number;
  repo?: string;
  agent?: string;
  model?: string;
  user_id?: string;
}

export interface SpendLimitsResponse {
  limits: SpendLimitsConfig;
  status: MonthlySpendStatus;
}

export interface WorkspaceLocationConfig {
  /** Runtime-configured default workspace directory for jobs/projects, if set. */
  default_workspace: string | null;
}

export interface JobQueueLimitsConfig {
  global_max_concurrent?: number | null;
  default_user_max_concurrent?: number | null;
  per_user_max_concurrent: Record<string, number>;
  default_user_max_queued?: number | null;
  per_user_max_queued: Record<string, number>;
  per_queue_max_concurrent: Record<string, number>;
  per_queue_user_max_concurrent: Record<string, number>;
  fair_scheduling: boolean;
}

export interface QueueUsageSummary {
  queue: string;
  active_jobs: number;
  queued_jobs: number;
  max_concurrent_limit?: number | null;
  per_user_max_concurrent_limit?: number | null;
}

export interface UserQueueUsage {
  owner_key: string;
  display_name?: string | null;
  queue?: string | null;
  active_jobs: number;
  queued_jobs: number;
  max_concurrent_limit?: number | null;
  max_queued_limit?: number | null;
}

export interface JobQueueStatus {
  active_total: number;
  queued_total: number;
  effective_global_max_concurrent?: number | null;
  effective_default_user_max_concurrent?: number | null;
  effective_default_user_max_queued?: number | null;
  fair_scheduling: boolean;
  queues: QueueUsageSummary[];
  users: UserQueueUsage[];
}

export interface JobLimitsResponse {
  limits: JobQueueLimitsConfig;
  status: JobQueueStatus;
}

// --- Phase 20: PWA & Mobile Web Push Notifications (VAPID) ---

export interface PushSubscriptionKeys {
  p256dh: string;
  auth: string;
}

export interface CreatePushSubscriptionRequest {
  endpoint: string;
  keys: PushSubscriptionKeys;
  device_label?: string;
  notify_completed?: boolean;
  notify_failed?: boolean;
  notify_approval?: boolean;
}

export interface PushSubscriptionPublic {
  id: string;
  user_id?: string | null;
  endpoint: string;
  endpoint_host: string;
  device_label?: string | null;
  notify_completed: boolean;
  notify_failed: boolean;
  notify_approval: boolean;
  created_at: string;
  last_sent_at?: string | null;
}

export interface PushSubscriptionsResponse {
  vapid_public_key: string;
  subscriptions: PushSubscriptionPublic[];
}

export interface TestWebPushResponse {
  sent: number;
  failed: number;
  pruned: number;
  errors?: string[];
}

// --- Provider Account Subscription Logins & Shared CLI Auth Storage ---

export type ProviderAuthKind =
  | "claude"
  | "openai"
  | "google"
  | "antigravity"
  | "opencode"
  | "pi"
  | "github-copilot";

export type ProviderAuthMethod =
  | "oauth_device"
  | "oauth_pkce"
  | "oauth_token"
  | "credentials_json"
  | "cli_login";

export interface ProviderAccountPublic {
  id: string;
  provider: ProviderAuthKind;
  display_name: string;
  description: string;
  cli_clients: string[];
  scope: "shared" | "personal" | string;
  owner_user_id?: string | null;
  owner_name?: string | null;
  connected: boolean;
  auth_method?: ProviderAuthMethod | null;
  account_label?: string | null;
  subscription_type?: string | null;
  expires_at?: string | null;
  expired: boolean;
  storage_paths: string[];
  has_env_token: boolean;
  supports_web_oauth: boolean;
  web_oauth_kind?: "device_code" | "pkce_code_paste" | null;
  supports_token_paste: boolean;
  token_hint?: string | null;
  json_import_hint: string;
  cli_login_command: string;
  cli_available: boolean;
  updated_at?: string | null;
}

export interface ProviderAccountsListResponse {
  storage_dir: string;
  storage_kind: string;
  runner: string;
  k8s_pvc_configured: boolean;
  can_manage_shared: boolean;
  accounts: ProviderAccountPublic[];
}

export interface StartProviderOAuthResponse {
  flow_id: string;
  provider: ProviderAuthKind;
  scope: string;
  kind: "device_code" | "pkce_code_paste" | string;
  verification_uri?: string | null;
  user_code?: string | null;
  authorize_url?: string | null;
  interval_secs?: number | null;
  expires_in_secs?: number | null;
  instructions: string;
}

export interface PollProviderOAuthResponse {
  status: "pending" | "completed" | "expired" | "error" | string;
  account?: ProviderAccountPublic | null;
  error?: string | null;
}

export interface ImportProviderAccountRequest {
  personal: boolean;
  mode: "token" | "json";
  token?: string;
  credentials_json?: string;
  account_label?: string;
}

// --- Projects & Tasks ---

export type ProjectSourceKind = "upload" | "git_clone" | "local_path";
export type ProjectTaskStatus = "todo" | "in_progress" | "blocked" | "done";
export type ProjectTaskPriority = "low" | "medium" | "high" | "urgent";

export interface ProjectTaskCounts {
  todo: number;
  in_progress: number;
  blocked: number;
  done: number;
  total: number;
}

export interface ProjectJobCounts {
  active: number;
  succeeded: number;
  failed: number;
  total: number;
}

export interface ProjectStats {
  tasks: ProjectTaskCounts;
  jobs: ProjectJobCounts;
  pipeline_count: number;
  comparison_count: number;
}

export interface ProjectSummary {
  id: string;
  slug: string;
  name: string;
  description?: string | null;
  source_kind: ProjectSourceKind;
  repo_url?: string | null;
  default_branch?: string | null;
  workspace_path: string;
  visibility: JobVisibility;
  created_by?: string | null;
  created_by_name?: string | null;
  created_at: string;
  updated_at: string;
  stats: ProjectStats;
}

export interface ProjectTask {
  id: string;
  project_id: string;
  title: string;
  description: string;
  status: ProjectTaskStatus;
  priority: ProjectTaskPriority;
  labels: string[];
  default_agent?: AgentKind | null;
  default_model?: string | null;
  base_branch?: string | null;
  latest_job_id?: string | null;
  created_by?: string | null;
  created_by_name?: string | null;
  created_at: string;
  updated_at: string;
}

export interface ProjectDetailResponse {
  project: ProjectSummary;
  tasks: ProjectTask[];
  jobs: Job[];
  pipelines: Pipeline[];
  comparisons: JobComparison[];
}

export interface UploadedProjectFile {
  path: string;
  content_base64: string;
}

export interface CreateProjectRequest {
  name: string;
  description?: string;
  source_kind: ProjectSourceKind;
  repo_url?: string;
  credential_id?: string;
  local_path?: string;
  default_branch?: string;
  visibility?: JobVisibility;
  files?: UploadedProjectFile[];
}

export interface UpdateProjectRequest {
  name?: string;
  description?: string;
  default_branch?: string;
  visibility?: JobVisibility;
}

export interface UploadProjectFilesRequest {
  files: UploadedProjectFile[];
  auto_commit?: boolean;
  commit_message?: string;
}

export interface UploadProjectFilesResponse {
  uploaded_count: number;
  total_bytes: number;
  commit_sha?: string | null;
  files: string[];
}

export interface CreateProjectTaskRequest {
  title: string;
  description?: string;
  status?: ProjectTaskStatus;
  priority?: ProjectTaskPriority;
  labels?: string[];
  default_agent?: AgentKind | null;
  default_model?: string | null;
  base_branch?: string | null;
}

export interface UpdateProjectTaskRequest {
  title?: string;
  description?: string;
  status?: ProjectTaskStatus;
  priority?: ProjectTaskPriority;
  labels?: string[];
  default_agent?: AgentKind | null;
  default_model?: string | null;
  base_branch?: string | null;
}

export interface LaunchTaskJobRequest {
  agent?: AgentKind;
  runtime_plugin_id?: string;
  model?: string;
  prompt?: string;
  base_branch?: string;
  command_override?: string;
  require_approval?: boolean;
  max_turns?: number;
  max_cost_usd?: number;
  thinking_token_budget?: number;
  orchestrator_model?: string;
  orchestrator_thinking_token_budget?: number;
  visibility?: JobVisibility;
}

export interface ApplyJobToProjectRequest {
  target_branch?: string;
  commit_message?: string;
  squash?: boolean;
  commit_uncommitted?: boolean;
  mark_task_done?: boolean;
}

export interface ApplyJobToProjectResponse {
  ok: boolean;
  target_branch: string;
  source_branch?: string | null;
  commit_sha?: string | null;
  summary: string;
  task_marked_done: boolean;
}

export type RunnerNodeStatus = "online" | "draining" | "offline";

export interface RunnerNode {
  id: string;
  name: string;
  token_prefix: string;
  tags: string[];
  assigned_queues?: string[];
  assigned_users?: string[];
  executor: string;
  max_concurrency: number;
  draining: boolean;
  status: RunnerNodeStatus;
  active_jobs: number;
  os?: string | null;
  arch?: string | null;
  hostname?: string | null;
  version?: string | null;
  container_cli?: string | null;
  available_agents: string[];
  last_heartbeat_at?: string | null;
  created_at: string;
}

export interface CreateRunnerNodeRequest {
  name: string;
  tags?: string[];
  assigned_queues?: string[];
  assigned_users?: string[];
  max_concurrency?: number;
}

export interface CreateRunnerNodeResponse {
  node: RunnerNode;
  token: string;
}

export interface UpdateRunnerNodeRequest {
  name?: string;
  tags?: string[];
  assigned_queues?: string[];
  assigned_users?: string[];
  max_concurrency?: number;
  draining?: boolean;
}
