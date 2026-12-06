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
  | "custom-shell";

export interface AgentPresetInfo {
  kind: AgentKind;
  display_name: string;
  description: string;
  default_binary: string;
  resolved_binary: string | null;
  available: boolean;
  supports_model: boolean;
}

export interface Job {
  id: string;
  title: string;
  prompt: string;
  agent: AgentKind;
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
}

export interface CreateJobRequest {
  title?: string;
  prompt: string;
  agent: AgentKind;
  repo_path?: string;
  base_branch?: string;
  command_override?: string;
  model?: string;
  require_approval?: boolean;
  max_turns?: number;
  max_cost_usd?: number;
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
    }
  | {
      kind: "tool_call_finished";
      call_id?: string;
      tool: string | null;
      output?: string;
      is_error: boolean;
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
    }
  | {
      kind: "steering_injected";
      message: string;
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
  | { type: "replay_complete"; last_seq: number };

export type DashboardMessage =
  | { kind: "snapshot"; jobs: Job[] }
  | { kind: "job_created"; job: Job }
  | { kind: "job_updated"; job: Job }
  | { kind: "job_deleted"; job_id: string };

export interface HealthInfo {
  status: string;
  version: string;
  auth_required: boolean;
  db_ok?: boolean;
  shutting_down?: boolean;
}

export interface ServerInfo {
  version: string;
  default_repo_path: string;
  runner: string;
  store: string;
  notifications_enabled: boolean;
  max_concurrent_jobs: number;
  default_max_turns: number | null;
  default_max_cost_usd: number | null;
  schema_version?: number;
  max_job_age_secs?: number | null;
  max_jobs?: number | null;
  rate_limit_rps?: number;
  k8s_pvc_mounted?: boolean;
  encryption_source?: string;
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

export interface GitCreatePrResponse {
  ok: boolean;
  url: string | null;
  output: string;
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
}

export interface UpsertGitCredentialRequest {
  id?: string;
  name: string;
  host: string;
  kind: GitCredentialKind;
  username?: string;
  secret?: string;
}

export type ModelProviderKind =
  | "ollama"
  | "lm-studio"
  | "vllm"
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

export interface RuntimeConfigPublic {
  kind: AgentKind;
  binary_path: string | null;
  default_model: string | null;
  extra_args: string[];
  env_vars: Record<string, string>;
  secret_env_keys: string[];
  updated_at: string | null;
}

export interface UpsertRuntimeConfigRequest {
  binary_path?: string | null;
  default_model?: string | null;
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

export function isActiveStatus(status: JobStatus): boolean {
  return (
    status === "queued" ||
    status === "provisioning" ||
    status === "running" ||
    status === "waiting_for_input" ||
    status === "paused"
  );
}
