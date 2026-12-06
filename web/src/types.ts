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

export function isActiveStatus(status: JobStatus): boolean {
  return (
    status === "queued" ||
    status === "provisioning" ||
    status === "running" ||
    status === "waiting_for_input" ||
    status === "paused"
  );
}
