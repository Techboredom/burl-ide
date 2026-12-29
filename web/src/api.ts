import type {
  ActorContext,
  AgentKind,
  AgentPresetInfo,
  ApiTokenPublic,
  ApplyJobToProjectRequest,
  ApplyJobToProjectResponse,
  AuditQueryParams,
  CliConfigFileResponse,
  ComparisonDetail,
  ControlPlaneAuditEvent,
  CreateComparisonRequest,
  CreateApiTokenRequest,
  CreateApiTokenResponse,
  CreateJobRequest,
  CreateProjectRequest,
  CreateProjectTaskRequest,
  CreatePushSubscriptionRequest,
  CreateRunnerNodeRequest,
  CreateRunnerNodeResponse,
  CreateUserRequest,
  CreateUserResponse,
  DiscoveredModel,
  FileContentResponse,
  FileEntry,
  GitActionResponse,
  GitBranchesResponse,
  ForgeIntegrationPublic,
  ForgeKind,
  ForgeRemoteInfo,
  GitCreatePrResponse,
  UpsertForgeIntegrationRequest,
  UpsertForgeIntegrationResponse,
  GitCredentialPublic,
  GitDiffResponse,
  GitLogResponse,
  GitStatusResponse,
  HealthInfo,
  HomeFilesResponse,
  Job,
  JobAuditSummary,
  JobPortsResponse,
  JobCommandRun,
  JobFileChange,
  MeResponse,
  ModelProviderPublic,
  PolicyRule,
  PreviewTicketResponse,
  PromoteWinnerRequest,
  ProviderTestResult,
  PushSubscriptionPublic,
  PushSubscriptionsResponse,
  RepoSummary,
  Role,
  RunnerNode,
  RuntimeConfigPublic,
  RuntimePluginDef,
  RuntimePluginPublic,
  RuntimePluginTestResult,
  RuntimeTestResult,
  UpsertRuntimePluginRequest,
  RewindJobRequest,
  ServerInfo,
  JobLimitsResponse,
  JobQueueLimitsConfig,
  AutoSpawnConfig,
  SlurmClusterConfigPublic,
  UpsertSlurmClusterConfigRequest,
  SlurmClusterTestResult,
  SpendLimitsConfig,
  SpendLimitsResponse,
  TestWebPushResponse,
  TurnCheckpointInfo,
  UsageAnalyticsQuery,
  WorkspaceLocationConfig,
  UsageAnalyticsResponse,
  UpsertGitCredentialRequest,
  UpsertModelProviderRequest,
  UpsertPolicyRuleRequest,
  UpsertRuntimeConfigRequest,
  UserHomeStorageInfo,
  UserJobTemplate,
  UserRecord,
  ImportProviderAccountRequest,
  IntegrationTestResult,
  KnowledgeSourcePublic,
  McpServerPublic,
  Pipeline,
  PipelineRun,
  PipelineRunDetail,
  PipelineStarterTemplate,
  PipelineStepRun,
  PollProviderOAuthResponse,
  ProjectDetailResponse,
  ProjectSummary,
  ProjectTask,
  ProviderAccountPublic,
  ProviderAccountsListResponse,
  ProviderAuthKind,
  StartProviderOAuthResponse,
  LaunchTaskJobRequest,
  LdapConfigPublic,
  LdapTestResult,
  UpdateProjectRequest,
  UpdateProjectTaskRequest,
  UpdateRunnerNodeRequest,
  UploadProjectFilesRequest,
  UploadProjectFilesResponse,
  UpsertKnowledgeSourceRequest,
  UpsertLdapConfigRequest,
  UpsertMcpServerRequest,
  UpsertPipelineRequest,
  UpsertPipelineResponse,
  WorkspaceSearchResponse,
} from "./types";

// Security: browser sessions rely strictly on the HttpOnly `burl_session` cookie.
// Purge any legacy token left in localStorage from pre-1.1 builds.
try {
  localStorage.removeItem("burl_auth_token");
} catch {
  // ignore storage access errors
}

function enc(segment: string): string {
  return encodeURIComponent(segment);
}

async function authedFetch(
  path: string,
  init: RequestInit | undefined,
  errorPrefix: string
): Promise<Response> {
  const headers = new Headers(init?.headers);
  if (init?.body && !headers.has("Content-Type")) {
    headers.set("Content-Type", "application/json");
  }

  const res = await fetch(path, { ...init, headers, credentials: "include" });
  if (res.status === 401) {
    // Only dispatch session-expired for auth-middleware 401s on non-credential endpoints
    // (never for login/token-login or /me/password wrong-password responses).
    const isCredentialPath =
      path.startsWith("/api/v1/auth/") || path === "/api/v1/me/password";
    const sessionHeader = res.headers.get("x-burl-session");
    const authRequired = res.headers.get("x-burl-auth-required");
    const isMiddlewareAuthFailure =
      sessionHeader === "expired" || authRequired === "1";
    if (!isCredentialPath && isMiddlewareAuthFailure && typeof window !== "undefined") {
      try {
        window.dispatchEvent(
          new CustomEvent("burl:session-expired", {
            detail: { path, staleCookie: sessionHeader === "expired" },
          })
        );
      } catch {
        // ignore event dispatch errors
      }
    }
    throw new UnauthorizedError();
  }
  if (!res.ok) {
    let msg = `${errorPrefix} (${res.status})`;
    try {
      const body = (await res.json()) as { error?: string };
      if (body.error) msg = body.error;
    } catch {
      // ignore non-json error bodies
    }
    throw new Error(msg);
  }
  return res;
}

export function triggerBlobDownload(blob: Blob, filename: string): void {
  const url = URL.createObjectURL(blob);
  const a = document.createElement("a");
  a.href = url;
  a.download = filename;
  document.body.appendChild(a);
  a.click();
  document.body.removeChild(a);
  URL.revokeObjectURL(url);
}

async function apiFetch<T>(path: string, init?: RequestInit): Promise<T> {
  const res = await authedFetch(path, init, "Request failed");
  if (res.status === 204) {
    return undefined as T;
  }
  return (await res.json()) as T;
}

async function apiDownload(path: string, fallbackFilename: string): Promise<void> {
  const res = await authedFetch(path, undefined, "Export failed");
  const disp = res.headers.get("Content-Disposition") ?? "";
  const match = disp.match(/filename="([^"]+)"/);
  const filename = match ? match[1] : fallbackFilename;
  triggerBlobDownload(await res.blob(), filename);
}

function buildAuditQueryParams(params?: AuditQueryParams, format?: "json" | "jsonl" | "csv"): string {
  const q = new URLSearchParams();
  if (format) q.set("format", format);
  if (params?.job_id?.trim()) q.set("job_id", params.job_id.trim());
  if (params?.repo?.trim()) q.set("repo", params.repo.trim());
  if (params?.agent) q.set("agent", params.agent);
  if (params?.path_glob?.trim()) q.set("path_glob", params.path_glob.trim());
  if (params?.command?.trim()) q.set("command", params.command.trim());
  if (params?.exit_status) q.set("exit_status", params.exit_status);
  if (params?.since?.trim()) q.set("since", params.since.trim());
  if (params?.until?.trim()) q.set("until", params.until.trim());
  if (params?.limit) q.set("limit", String(params.limit));
  const s = q.toString();
  return s ? `?${s}` : "";
}

export class UnauthorizedError extends Error {
  constructor() {
    super("Authentication required");
    this.name = "UnauthorizedError";
  }
}

export function buildPreviewUrl(jobId: string, port: number, rawPath = "/"): string {
  const basePath = `/api/v1/jobs/${enc(jobId)}/preview/${Math.trunc(port)}/`;
  const trimmed = rawPath.trim();
  if (!trimmed || trimmed === "/") {
    return basePath;
  }
  const rel = trimmed.replace(/^\/+/, "");
  try {
    const base = new URL(basePath, "https://burl.invalid");
    const resolved = new URL(rel, base);
    if (resolved.origin !== base.origin || !resolved.pathname.startsWith(basePath)) {
      return basePath;
    }
    return `${resolved.pathname}${resolved.search}${resolved.hash}`;
  } catch {
    return basePath;
  }
}

export type WorkspaceScope =
  | { kind: "job"; id: string }
  | { kind: "repo"; id: string }
  | { kind: "project"; id: string };

export function workspaceBasePath(target: string | WorkspaceScope): string {
  if (typeof target === "string") {
    return `/api/v1/jobs/${enc(target)}`;
  }
  if (target.kind === "repo") {
    return `/api/v1/repos/${enc(target.id)}`;
  }
  if (target.kind === "project") {
    return `/api/v1/projects/${enc(target.id)}`;
  }
  return `/api/v1/jobs/${enc(target.id)}`;
}

export function buildWsUrl(path: string, params?: Record<string, string | number>): string {
  const proto = window.location.protocol === "https:" ? "wss:" : "ws:";
  const url = new URL(`${proto}//${window.location.host}${path}`);
  if (params) {
    for (const [k, v] of Object.entries(params)) {
      url.searchParams.set(k, String(v));
    }
  }
  return url.toString();
}

export const api = {
  health: () => apiFetch<HealthInfo>("/api/v1/health"),
  info: () => apiFetch<ServerInfo>("/api/v1/info"),
  testNotifications: () =>
    apiFetch<{ ok: boolean; delivered: string[] }>("/api/v1/notifications/test", {
      method: "POST",
    }),
  agents: async (): Promise<AgentPresetInfo[]> => {
    const res = await apiFetch<{ agents: AgentPresetInfo[] }>("/api/v1/agents");
    return res.agents;
  },
  agentsWithDefaults: async (): Promise<{
    agents: AgentPresetInfo[];
    native_system_prompt?: import("./types").NativeSystemPromptDefaults;
  }> => {
    return apiFetch<{
      agents: AgentPresetInfo[];
      native_system_prompt?: import("./types").NativeSystemPromptDefaults;
    }>("/api/v1/agents");
  },
  createJob: async (req: CreateJobRequest): Promise<Job> => {
    const res = await apiFetch<{ job: Job }>("/api/v1/jobs", {
      method: "POST",
      body: JSON.stringify(req),
    });
    return res.job;
  },
  cancelJob: async (id: string): Promise<Job> => {
    const res = await apiFetch<{ job: Job }>(`/api/v1/jobs/${enc(id)}/cancel`, {
      method: "POST",
    });
    return res.job;
  },
  retryJob: async (id: string): Promise<Job> => {
    const res = await apiFetch<{ job: Job }>(`/api/v1/jobs/${enc(id)}/retry`, {
      method: "POST",
    });
    return res.job;
  },
  resumeJob: async (id: string, prompt?: string): Promise<Job> => {
    const res = await apiFetch<{ job: Job }>(`/api/v1/jobs/${enc(id)}/resume`, {
      method: "POST",
      body: JSON.stringify({ prompt: prompt?.trim() || null }),
    });
    return res.job;
  },
  listJobCheckpoints: async (id: string): Promise<TurnCheckpointInfo[]> => {
    const res = await apiFetch<{ checkpoints: TurnCheckpointInfo[] }>(
      `/api/v1/jobs/${enc(id)}/checkpoints`
    );
    return res.checkpoints;
  },
  rewindJob: async (id: string, req: RewindJobRequest): Promise<Job> => {
    const res = await apiFetch<{ job: Job }>(`/api/v1/jobs/${enc(id)}/rewind`, {
      method: "POST",
      body: JSON.stringify({
        turn: req.turn,
        restore_workspace: req.restore_workspace ?? true,
        prompt: req.prompt?.trim() || null,
      }),
    });
    return res.job;
  },
  pauseJob: async (id: string): Promise<Job> => {
    const res = await apiFetch<{ job: Job }>(`/api/v1/jobs/${enc(id)}/pause`, {
      method: "POST",
    });
    return res.job;
  },
  unpauseJob: async (id: string): Promise<Job> => {
    const res = await apiFetch<{ job: Job }>(`/api/v1/jobs/${enc(id)}/unpause`, {
      method: "POST",
    });
    return res.job;
  },
  steerJob: async (id: string, message: string): Promise<Job> => {
    const res = await apiFetch<{ job: Job }>(`/api/v1/jobs/${enc(id)}/steer`, {
      method: "POST",
      body: JSON.stringify({ message }),
    });
    return res.job;
  },
  resolveApproval: async (
    id: string,
    requestId: string,
    approved: boolean,
    note?: string
  ): Promise<Job> => {
    const res = await apiFetch<{ job: Job }>(
      `/api/v1/jobs/${enc(id)}/approvals/${enc(requestId)}`,
      {
        method: "POST",
        body: JSON.stringify({ approved, note: note?.trim() || null }),
      }
    );
    return res.job;
  },
  deleteJob: (id: string) =>
    apiFetch<void>(`/api/v1/jobs/${enc(id)}`, {
      method: "DELETE",
    }),
  listJobPorts: (id: string) => apiFetch<JobPortsResponse>(`/api/v1/jobs/${enc(id)}/ports`),
  createPreviewTicket: (id: string, port: number): Promise<PreviewTicketResponse> =>
    apiFetch<PreviewTicketResponse>(`/api/v1/jobs/${enc(id)}/preview/${Math.trunc(port)}/ticket`, {
      method: "POST",
    }),

  // --- Workspace Files & Search ---
  listFiles: async (target: string | WorkspaceScope, path = "."): Promise<FileEntry[]> => {
    const q = new URLSearchParams({ path });
    const res = await apiFetch<{ entries: FileEntry[] }>(`${workspaceBasePath(target)}/files?${q}`);
    return res.entries;
  },
  fileIndex: async (target: string | WorkspaceScope): Promise<string[]> => {
    const res = await apiFetch<{ files: string[] }>(`${workspaceBasePath(target)}/files/index`);
    return res.files;
  },
  searchFiles: (
    target: string | WorkspaceScope,
    query: string,
    limit = 200
  ): Promise<WorkspaceSearchResponse> => {
    const q = new URLSearchParams({ q: query, limit: String(limit) });
    return apiFetch<WorkspaceSearchResponse>(`${workspaceBasePath(target)}/files/search?${q}`);
  },
  readFile: (target: string | WorkspaceScope, path: string): Promise<FileContentResponse> => {
    const q = new URLSearchParams({ path });
    return apiFetch<FileContentResponse>(`${workspaceBasePath(target)}/file?${q}`);
  },
  writeFile: (
    target: string | WorkspaceScope,
    path: string,
    content: string
  ): Promise<{ ok: boolean }> =>
    apiFetch<{ ok: boolean }>(`${workspaceBasePath(target)}/file`, {
      method: "PUT",
      body: JSON.stringify({ path, content }),
    }),
  createDirectory: (
    target: string | WorkspaceScope,
    path: string
  ): Promise<{ ok: boolean; path: string }> =>
    apiFetch<{ ok: boolean; path: string }>(`${workspaceBasePath(target)}/files/mkdir`, {
      method: "POST",
      body: JSON.stringify({ path }),
    }),
  renamePath: (
    target: string | WorkspaceScope,
    from: string,
    to: string
  ): Promise<{ ok: boolean }> =>
    apiFetch<{ ok: boolean }>(`${workspaceBasePath(target)}/files/rename`, {
      method: "POST",
      body: JSON.stringify({ from, to }),
    }),
  deletePath: (target: string | WorkspaceScope, path: string): Promise<{ ok: boolean }> => {
    const q = new URLSearchParams({ path });
    return apiFetch<{ ok: boolean }>(`${workspaceBasePath(target)}/file?${q}`, {
      method: "DELETE",
    });
  },

  // --- Git Operations ---
  gitStatus: (target: string | WorkspaceScope): Promise<GitStatusResponse> =>
    apiFetch<GitStatusResponse>(`${workspaceBasePath(target)}/git/status`),
  gitDiff: (target: string | WorkspaceScope, path?: string): Promise<GitDiffResponse> => {
    const q = path ? `?${new URLSearchParams({ path })}` : "";
    return apiFetch<GitDiffResponse>(`${workspaceBasePath(target)}/git/diff${q}`);
  },
  gitStage: (
    target: string | WorkspaceScope,
    path?: string,
    all = false
  ): Promise<GitActionResponse> =>
    apiFetch<GitActionResponse>(`${workspaceBasePath(target)}/git/stage`, {
      method: "POST",
      body: JSON.stringify({ path: path ?? null, all }),
    }),
  gitUnstage: (
    target: string | WorkspaceScope,
    path?: string,
    all = false
  ): Promise<GitActionResponse> =>
    apiFetch<GitActionResponse>(`${workspaceBasePath(target)}/git/unstage`, {
      method: "POST",
      body: JSON.stringify({ path: path ?? null, all }),
    }),
  gitDiscard: (target: string | WorkspaceScope, path: string): Promise<GitActionResponse> =>
    apiFetch<GitActionResponse>(`${workspaceBasePath(target)}/git/discard`, {
      method: "POST",
      body: JSON.stringify({ path }),
    }),
  gitBranches: (target: string | WorkspaceScope): Promise<GitBranchesResponse> =>
    apiFetch<GitBranchesResponse>(`${workspaceBasePath(target)}/git/branches`),
  gitCheckout: (
    target: string | WorkspaceScope,
    branch: string,
    create = false
  ): Promise<GitActionResponse> =>
    apiFetch<GitActionResponse>(`${workspaceBasePath(target)}/git/checkout`, {
      method: "POST",
      body: JSON.stringify({ branch, create }),
    }),
  gitFetch: (target: string | WorkspaceScope): Promise<GitActionResponse> =>
    apiFetch<GitActionResponse>(`${workspaceBasePath(target)}/git/fetch`, {
      method: "POST",
    }),
  gitPull: (target: string | WorkspaceScope): Promise<GitActionResponse> =>
    apiFetch<GitActionResponse>(`${workspaceBasePath(target)}/git/pull`, {
      method: "POST",
    }),
  gitLog: (target: string | WorkspaceScope, limit = 30): Promise<GitLogResponse> => {
    const q = new URLSearchParams({ limit: String(limit) });
    return apiFetch<GitLogResponse>(`${workspaceBasePath(target)}/git/log?${q}`);
  },
  gitCommit: (
    target: string | WorkspaceScope,
    message: string,
    stageAll = true
  ): Promise<GitActionResponse> =>
    apiFetch<GitActionResponse>(`${workspaceBasePath(target)}/git/commit`, {
      method: "POST",
      body: JSON.stringify({ message, stage_all: stageAll }),
    }),
  gitPush: (target: string | WorkspaceScope): Promise<GitActionResponse> =>
    apiFetch<GitActionResponse>(`${workspaceBasePath(target)}/git/push`, {
      method: "POST",
    }),
  gitForgeInfo: (target: string | WorkspaceScope): Promise<ForgeRemoteInfo> =>
    apiFetch<ForgeRemoteInfo>(`${workspaceBasePath(target)}/git/forge`),
  gitCreatePr: (
    target: string | WorkspaceScope,
    payload: {
      title: string;
      body?: string;
      base?: string;
      draft?: boolean;
      forge_kind?: ForgeKind;
    }
  ): Promise<GitCreatePrResponse> =>
    apiFetch<GitCreatePrResponse>(`${workspaceBasePath(target)}/git/pr`, {
      method: "POST",
      body: JSON.stringify(payload),
    }),

  // --- Managed Repositories ---
  listRepos: async (): Promise<RepoSummary[]> => {
    const res = await apiFetch<{ repos: RepoSummary[] }>("/api/v1/repos");
    return res.repos;
  },
  cloneRepo: async (payload: {
    url: string;
    name?: string;
    credential_id?: string;
  }): Promise<RepoSummary> => {
    const res = await apiFetch<{ repo: RepoSummary }>("/api/v1/repos/clone", {
      method: "POST",
      body: JSON.stringify(payload),
    });
    return res.repo;
  },
  deleteRepo: (repoId: string): Promise<void> =>
    apiFetch<void>(`/api/v1/repos/${enc(repoId)}`, {
      method: "DELETE",
    }),

  // --- Settings: Git Credentials ---
  listGitCredentials: async (): Promise<GitCredentialPublic[]> => {
    const res = await apiFetch<{ credentials: GitCredentialPublic[] }>(
      "/api/v1/settings/git-credentials"
    );
    return res.credentials;
  },
  upsertGitCredential: async (req: UpsertGitCredentialRequest): Promise<GitCredentialPublic> => {
    const res = await apiFetch<{ credential: GitCredentialPublic }>(
      "/api/v1/settings/git-credentials",
      {
        method: "POST",
        body: JSON.stringify(req),
      }
    );
    return res.credential;
  },
  deleteGitCredential: (id: string) =>
    apiFetch<void>(`/api/v1/settings/git-credentials/${encodeURIComponent(id)}`, {
      method: "DELETE",
    }),

  // --- Settings: Model Providers & Model Discovery ---
  listProviders: async (): Promise<ModelProviderPublic[]> => {
    const res = await apiFetch<{ providers: ModelProviderPublic[] }>("/api/v1/settings/providers");
    return res.providers;
  },
  upsertProvider: async (req: UpsertModelProviderRequest): Promise<ModelProviderPublic> => {
    const res = await apiFetch<{ provider: ModelProviderPublic }>("/api/v1/settings/providers", {
      method: "POST",
      body: JSON.stringify(req),
    });
    return res.provider;
  },
  deleteProvider: (id: string) =>
    apiFetch<void>(`/api/v1/settings/providers/${encodeURIComponent(id)}`, {
      method: "DELETE",
    }),
  testProvider: async (id: string): Promise<ProviderTestResult> => {
    const res = await apiFetch<{ result: ProviderTestResult }>(
      `/api/v1/settings/providers/${encodeURIComponent(id)}/test`,
      { method: "POST" }
    );
    return res.result;
  },
  discoverModels: async (): Promise<DiscoveredModel[]> => {
    const res = await apiFetch<{ models: DiscoveredModel[] }>("/api/v1/models");
    return res.models;
  },

  // --- Settings: External CLI Runtimes & OpenCode/Pi Config ---
  listRuntimes: async (): Promise<RuntimeConfigPublic[]> => {
    const res = await apiFetch<{ runtimes: RuntimeConfigPublic[] }>("/api/v1/settings/runtimes");
    return res.runtimes;
  },
  listRuntimesWithPrompts: async (): Promise<{
    runtimes: RuntimeConfigPublic[];
    default_system_prompts: Record<string, string>;
  }> => {
    const res = await apiFetch<{
      runtimes: RuntimeConfigPublic[];
      default_system_prompts?: Record<string, string>;
    }>("/api/v1/settings/runtimes");
    return {
      runtimes: res.runtimes,
      default_system_prompts: res.default_system_prompts ?? {},
    };
  },
  upsertRuntime: async (
    kind: AgentKind,
    req: UpsertRuntimeConfigRequest
  ): Promise<RuntimeConfigPublic> => {
    const res = await apiFetch<{ runtime: RuntimeConfigPublic }>(
      `/api/v1/settings/runtimes/${encodeURIComponent(kind)}`,
      {
        method: "PUT",
        body: JSON.stringify(req),
      }
    );
    return res.runtime;
  },
  testRuntime: async (kind: AgentKind): Promise<RuntimeTestResult> => {
    const res = await apiFetch<{ result: RuntimeTestResult }>(
      `/api/v1/settings/runtimes/${encodeURIComponent(kind)}/test`,
      { method: "POST" }
    );
    return res.result;
  },
  listRuntimePlugins: async (): Promise<{
    plugins: RuntimePluginPublic[];
    starters: RuntimePluginDef[];
  }> => {
    return apiFetch<{ plugins: RuntimePluginPublic[]; starters: RuntimePluginDef[] }>(
      "/api/v1/settings/runtime-plugins"
    );
  },
  upsertRuntimePlugin: async (
    req: UpsertRuntimePluginRequest
  ): Promise<RuntimePluginPublic> => {
    const res = await apiFetch<{ plugin: RuntimePluginPublic }>(
      "/api/v1/settings/runtime-plugins",
      {
        method: "POST",
        body: JSON.stringify(req),
      }
    );
    return res.plugin;
  },
  deleteRuntimePlugin: async (id: string): Promise<boolean> => {
    const res = await apiFetch<{ deleted: boolean }>(
      `/api/v1/settings/runtime-plugins/${encodeURIComponent(id)}`,
      { method: "DELETE" }
    );
    return res.deleted;
  },
  testRuntimePlugin: async (id: string): Promise<RuntimePluginTestResult> => {
    const res = await apiFetch<{ result: RuntimePluginTestResult }>(
      `/api/v1/settings/runtime-plugins/${encodeURIComponent(id)}/test`,
      { method: "POST" }
    );
    return res.result;
  },
  readCliConfig: async (tool: "opencode" | "pi"): Promise<CliConfigFileResponse> => {
    const res = await apiFetch<{ config: CliConfigFileResponse }>(
      `/api/v1/settings/cli-config/${tool}`
    );
    return res.config;
  },
  writeCliConfig: async (
    tool: "opencode" | "pi",
    content: string
  ): Promise<CliConfigFileResponse> => {
    const res = await apiFetch<{ config: CliConfigFileResponse }>(
      `/api/v1/settings/cli-config/${tool}`,
      {
        method: "PUT",
        body: JSON.stringify({ content }),
      }
    );
    return res.config;
  },
  syncCliConfig: async (tool: "opencode" | "pi"): Promise<CliConfigFileResponse> => {
    const res = await apiFetch<{ config: CliConfigFileResponse }>(
      `/api/v1/settings/cli-config/${tool}/sync`,
      { method: "POST" }
    );
    return res.config;
  },

  // --- Phase 8: Audit Trail & Compliance Export ---
  jobAudit: (id: string): Promise<JobAuditSummary> =>
    apiFetch<JobAuditSummary>(`/api/v1/jobs/${enc(id)}/audit`),
  downloadJobAuditExport: (id: string, format: "json" | "jsonl" | "csv"): Promise<void> =>
    apiDownload(
      `/api/v1/jobs/${enc(id)}/audit/export?format=${enc(format)}`,
      `burl-audit-job-${id.slice(0, 8)}.${format}`
    ),
  listAuditCommands: async (params?: AuditQueryParams): Promise<JobCommandRun[]> => {
    const res = await apiFetch<{ commands: JobCommandRun[] }>(
      `/api/v1/audit/commands${buildAuditQueryParams(params)}`
    );
    return res.commands;
  },
  listAuditChanges: async (params?: AuditQueryParams): Promise<JobFileChange[]> => {
    const res = await apiFetch<{ file_changes: JobFileChange[] }>(
      `/api/v1/audit/changes${buildAuditQueryParams(params)}`
    );
    return res.file_changes;
  },
  downloadGlobalAuditExport: (
    format: "json" | "jsonl" | "csv",
    params?: AuditQueryParams
  ): Promise<void> =>
    apiDownload(
      `/api/v1/audit/export${buildAuditQueryParams(params, format)}`,
      `burl-audit-ledger.${format}`
    ),

  // --- Phase 8C: Command & Path Policy Guardrails ---
  listPolicies: async (): Promise<PolicyRule[]> => {
    const res = await apiFetch<{ rules: PolicyRule[] }>("/api/v1/settings/policies");
    return res.rules;
  },
  upsertPolicy: async (req: UpsertPolicyRuleRequest): Promise<PolicyRule> => {
    const res = await apiFetch<{ rule: PolicyRule }>("/api/v1/settings/policies", {
      method: "POST",
      body: JSON.stringify(req),
    });
    return res.rule;
  },
  deletePolicy: (id: string) =>
    apiFetch<void>(`/api/v1/settings/policies/${encodeURIComponent(id)}`, {
      method: "DELETE",
    }),
  resetPolicies: async (): Promise<PolicyRule[]> => {
    const res = await apiFetch<{ rules: PolicyRule[] }>("/api/v1/settings/policies/reset", {
      method: "POST",
    });
    return res.rules;
  },

  // --- Phase 9: Multi-User Identity, Sessions, PATs, Templates, RBAC & Audit ---
  me: () => apiFetch<MeResponse>("/api/v1/me"),
  tokenLogin: async (token: string): Promise<ActorContext> => {
    const res = await apiFetch<{ user: ActorContext }>("/api/v1/auth/token-login", {
      method: "POST",
      body: JSON.stringify({ token }),
    });
    return res.user;
  },
  passwordLogin: async (username: string, password: string): Promise<ActorContext> => {
    const res = await apiFetch<{ user: ActorContext }>("/api/v1/auth/login", {
      method: "POST",
      body: JSON.stringify({ username, password }),
    });
    return res.user;
  },
  changeMyPassword: (current_password: string, new_password: string) =>
    apiFetch<{ ok: boolean }>("/api/v1/me/password", {
      method: "POST",
      body: JSON.stringify({ current_password, new_password }),
    }),
  logout: () =>
    apiFetch<{ ok: boolean }>("/api/v1/auth/logout", {
      method: "POST",
    }),
  listMyTokens: async (): Promise<ApiTokenPublic[]> => {
    const res = await apiFetch<{ tokens: ApiTokenPublic[] }>("/api/v1/me/tokens");
    return res.tokens;
  },
  createMyToken: (req: CreateApiTokenRequest): Promise<CreateApiTokenResponse> =>
    apiFetch<CreateApiTokenResponse>("/api/v1/me/tokens", {
      method: "POST",
      body: JSON.stringify(req),
    }),
  revokeMyToken: (id: string) =>
    apiFetch<void>(`/api/v1/me/tokens/${encodeURIComponent(id)}`, {
      method: "DELETE",
    }),
  listMyTemplates: async (): Promise<UserJobTemplate[]> => {
    const res = await apiFetch<{ templates: UserJobTemplate[] }>("/api/v1/me/templates");
    return res.templates;
  },
  upsertMyTemplate: async (tpl: {
    id?: string;
    name: string;
    description?: string | null;
    agent: AgentKind;
    prompt: string;
    model?: string | null;
    require_approval?: boolean;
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
    visibility?: "shared" | "private";
  }): Promise<UserJobTemplate> => {
    const res = await apiFetch<{ template: UserJobTemplate }>("/api/v1/me/templates", {
      method: "POST",
      body: JSON.stringify(tpl),
    });
    return res.template;
  },
  deleteMyTemplate: (id: string) =>
    apiFetch<void>(`/api/v1/me/templates/${encodeURIComponent(id)}`, {
      method: "DELETE",
    }),
  listUsers: async (): Promise<UserRecord[]> => {
    const res = await apiFetch<{ users: UserRecord[] }>("/api/v1/users");
    return res.users;
  },
  createUser: (req: CreateUserRequest): Promise<CreateUserResponse> =>
    apiFetch<CreateUserResponse>("/api/v1/users", {
      method: "POST",
      body: JSON.stringify(req),
    }),
  updateUserRole: async (
    id: string,
    payload: { role?: Role; disabled?: boolean }
  ): Promise<UserRecord> => {
    const res = await apiFetch<{ user: UserRecord }>(
      `/api/v1/users/${encodeURIComponent(id)}/role`,
      {
        method: "PATCH",
        body: JSON.stringify(payload),
      }
    );
    return res.user;
  },
  adminSetUserPassword: async (
    id: string,
    payload: { password?: string; clear?: boolean }
  ): Promise<UserRecord> => {
    const res = await apiFetch<{ user: UserRecord }>(
      `/api/v1/users/${encodeURIComponent(id)}/password`,
      {
        method: "PUT",
        body: JSON.stringify(payload),
      }
    );
    return res.user;
  },
  deleteUser: (id: string, purgeData = false) =>
    apiFetch<void>(
      `/api/v1/users/${encodeURIComponent(id)}${purgeData ? "?purge_data=true" : ""}`,
      {
        method: "DELETE",
      }
    ),
  getLdapSettings: async (): Promise<LdapConfigPublic> => {
    const res = await apiFetch<{ ldap: LdapConfigPublic }>("/api/v1/settings/ldap");
    return res.ldap;
  },
  upsertLdapSettings: async (req: UpsertLdapConfigRequest): Promise<LdapConfigPublic> => {
    const res = await apiFetch<{ ldap: LdapConfigPublic }>("/api/v1/settings/ldap", {
      method: "PUT",
      body: JSON.stringify(req),
    });
    return res.ldap;
  },
  testLdapSettings: async (req: {
    config?: UpsertLdapConfigRequest;
    test_username?: string;
  }): Promise<LdapTestResult> => {
    const res = await apiFetch<{ result: LdapTestResult }>("/api/v1/settings/ldap/test", {
      method: "POST",
      body: JSON.stringify(req),
    });
    return res.result;
  },
  listControlPlaneAuditEvents: async (params?: {
    action?: string;
    actor?: string;
    limit?: number;
  }): Promise<ControlPlaneAuditEvent[]> => {
    const q = new URLSearchParams();
    if (params?.action?.trim()) q.set("action", params.action.trim());
    if (params?.actor?.trim()) q.set("actor", params.actor.trim());
    if (params?.limit) q.set("limit", String(params.limit));
    const qs = q.toString();
    const res = await apiFetch<{ events: ControlPlaneAuditEvent[] }>(
      `/api/v1/audit/events${qs ? `?${qs}` : ""}`
    );
    return res.events;
  },

  // --- Phase 10: Pipelines (DAGs), Artifacts, Triggers & MCP / Knowledge ---
  listPipelineTemplates: async (): Promise<PipelineStarterTemplate[]> => {
    const res = await apiFetch<{ templates: PipelineStarterTemplate[] }>(
      "/api/v1/pipelines/templates"
    );
    return res.templates;
  },
  listPipelines: async (): Promise<Pipeline[]> => {
    const res = await apiFetch<{ pipelines: Pipeline[] }>("/api/v1/pipelines");
    return res.pipelines;
  },
  createPipeline: (req: UpsertPipelineRequest): Promise<UpsertPipelineResponse> =>
    apiFetch<UpsertPipelineResponse>("/api/v1/pipelines", {
      method: "POST",
      body: JSON.stringify(req),
    }),
  updatePipeline: (id: string, req: UpsertPipelineRequest): Promise<UpsertPipelineResponse> =>
    apiFetch<UpsertPipelineResponse>(`/api/v1/pipelines/${enc(id)}`, {
      method: "PUT",
      body: JSON.stringify(req),
    }),
  deletePipeline: (id: string): Promise<{ deleted: boolean }> =>
    apiFetch<{ deleted: boolean }>(`/api/v1/pipelines/${enc(id)}`, {
      method: "DELETE",
    }),
  importRepoPipelines: async (repoPath: string): Promise<Pipeline[]> => {
    const res = await apiFetch<{ pipelines: Pipeline[] }>("/api/v1/pipelines/import", {
      method: "POST",
      body: JSON.stringify({ repo_path: repoPath }),
    });
    return res.pipelines;
  },
  rotatePipelineWebhook: (id: string): Promise<{ pipeline: Pipeline; webhook_secret: string }> =>
    apiFetch<{ pipeline: Pipeline; webhook_secret: string }>(
      `/api/v1/pipelines/${enc(id)}/webhook/rotate`,
      { method: "POST" }
    ),
  listRunsForPipeline: async (pipelineId: string): Promise<PipelineRun[]> => {
    const res = await apiFetch<{ runs: PipelineRun[] }>(`/api/v1/pipelines/${enc(pipelineId)}/runs`);
    return res.runs;
  },
  triggerPipelineRun: (
    pipelineId: string,
    inputs?: Record<string, string>
  ): Promise<PipelineRunDetail> =>
    apiFetch<PipelineRunDetail>(`/api/v1/pipelines/${enc(pipelineId)}/runs`, {
      method: "POST",
      body: JSON.stringify({ inputs: inputs ?? {} }),
    }),
  getPipelineRunDetail: (runId: string): Promise<PipelineRunDetail> =>
    apiFetch<PipelineRunDetail>(`/api/v1/pipeline-runs/${enc(runId)}`),
  cancelPipelineRun: async (runId: string): Promise<PipelineRun> => {
    const res = await apiFetch<{ run: PipelineRun }>(`/api/v1/pipeline-runs/${enc(runId)}/cancel`, {
      method: "POST",
    });
    return res.run;
  },
  approvePipelineStep: async (
    runId: string,
    stepKey: string,
    approved: boolean,
    note?: string
  ): Promise<PipelineStepRun> => {
    const res = await apiFetch<{ step: PipelineStepRun }>(
      `/api/v1/pipeline-runs/${enc(runId)}/steps/${enc(stepKey)}/approve`,
      {
        method: "POST",
        body: JSON.stringify({ approved, note: note?.trim() || null }),
      }
    );
    return res.step;
  },
  downloadPipelineArtifact: (artifactId: string, fallbackName: string): Promise<void> =>
    apiDownload(`/api/v1/artifacts/${enc(artifactId)}/download`, fallbackName),

  // --- Phase 17B: Per-Workspace LSP Status ---
  getLspStatus: (
    target: string | WorkspaceScope
  ): Promise<{
    supported: boolean;
    servers: Array<{
      language: "rust" | "typescript" | "python" | "go";
      available: boolean;
      server_name: string;
      binary?: string;
    }>;
  }> => apiFetch(`${workspaceBasePath(target)}/lsp/status`),

  // --- Phase 10C: MCP Servers & Knowledge Sources ---
  listMcpServers: async (): Promise<McpServerPublic[]> => {
    const res = await apiFetch<{ servers: McpServerPublic[] }>("/api/v1/settings/mcp-servers");
    return res.servers;
  },
  upsertMcpServer: async (req: UpsertMcpServerRequest): Promise<McpServerPublic> => {
    const res = await apiFetch<{ server: McpServerPublic }>("/api/v1/settings/mcp-servers", {
      method: "POST",
      body: JSON.stringify(req),
    });
    return res.server;
  },
  deleteMcpServer: (id: string): Promise<{ deleted: boolean }> =>
    apiFetch<{ deleted: boolean }>(`/api/v1/settings/mcp-servers/${encodeURIComponent(id)}`, {
      method: "DELETE",
    }),
  testMcpServer: (id: string): Promise<IntegrationTestResult> =>
    apiFetch<IntegrationTestResult>(
      `/api/v1/settings/mcp-servers/${encodeURIComponent(id)}/test`,
      { method: "POST" }
    ),
  listKnowledgeSources: async (): Promise<KnowledgeSourcePublic[]> => {
    const res = await apiFetch<{ sources: KnowledgeSourcePublic[] }>(
      "/api/v1/settings/knowledge-sources"
    );
    return res.sources;
  },
  upsertKnowledgeSource: async (
    req: UpsertKnowledgeSourceRequest
  ): Promise<KnowledgeSourcePublic> => {
    const res = await apiFetch<{ source: KnowledgeSourcePublic }>(
      "/api/v1/settings/knowledge-sources",
      {
        method: "POST",
        body: JSON.stringify(req),
      }
    );
    return res.source;
  },
  deleteKnowledgeSource: (id: string): Promise<{ deleted: boolean }> =>
    apiFetch<{ deleted: boolean }>(
      `/api/v1/settings/knowledge-sources/${encodeURIComponent(id)}`,
      { method: "DELETE" }
    ),
  testKnowledgeSource: (id: string): Promise<IntegrationTestResult> =>
    apiFetch<IntegrationTestResult>(
      `/api/v1/settings/knowledge-sources/${encodeURIComponent(id)}/test`,
      { method: "POST" }
    ),

  // --- Milestone 1: Forge Webhook Integrations ---
  listForgeIntegrations: async (): Promise<ForgeIntegrationPublic[]> => {
    const res = await apiFetch<{ integrations: ForgeIntegrationPublic[] }>(
      "/api/v1/forge/integrations"
    );
    return res.integrations;
  },
  upsertForgeIntegration: (
    req: UpsertForgeIntegrationRequest
  ): Promise<UpsertForgeIntegrationResponse> =>
    apiFetch<UpsertForgeIntegrationResponse>("/api/v1/forge/integrations", {
      method: "POST",
      body: JSON.stringify(req),
    }),
  rotateForgeIntegrationSecret: (
    id: string
  ): Promise<{ integration: ForgeIntegrationPublic; webhook_secret: string }> =>
    apiFetch<{ integration: ForgeIntegrationPublic; webhook_secret: string }>(
      `/api/v1/forge/integrations/${encodeURIComponent(id)}/rotate`,
      { method: "POST" }
    ),
  deleteForgeIntegration: (id: string): Promise<{ deleted: boolean }> =>
    apiFetch<{ deleted: boolean }>(`/api/v1/forge/integrations/${encodeURIComponent(id)}`, {
      method: "DELETE",
    }),

  // --- Phase 18: Parallel "Best-of-N" / Model Arena Comparisons ---
  listComparisons: async (): Promise<ComparisonDetail[]> => {
    const res = await apiFetch<{ comparisons: ComparisonDetail[] }>("/api/v1/comparisons");
    return res.comparisons;
  },
  createComparison: (req: CreateComparisonRequest): Promise<ComparisonDetail> =>
    apiFetch<ComparisonDetail>("/api/v1/comparisons", {
      method: "POST",
      body: JSON.stringify(req),
    }),
  getComparison: (id: string): Promise<ComparisonDetail> =>
    apiFetch<ComparisonDetail>(`/api/v1/comparisons/${encodeURIComponent(id)}`),
  promoteComparisonWinner: (
    id: string,
    req: PromoteWinnerRequest
  ): Promise<ComparisonDetail> =>
    apiFetch<ComparisonDetail>(`/api/v1/comparisons/${encodeURIComponent(id)}/promote`, {
      method: "POST",
      body: JSON.stringify(req),
    }),
  deleteComparison: (id: string, deleteJobs = false): Promise<{ deleted: boolean }> =>
    apiFetch<{ deleted: boolean }>(
      `/api/v1/comparisons/${encodeURIComponent(id)}${deleteJobs ? "?delete_jobs=true" : ""}`,
      { method: "DELETE" }
    ),

  // --- Phase 19: Cost, Usage & Agent Analytics Dashboard + Spend Caps ---
  usageAnalytics: (query?: UsageAnalyticsQuery): Promise<UsageAnalyticsResponse> => {
    const params = new URLSearchParams();
    if (query?.days) params.set("days", String(query.days));
    if (query?.repo) params.set("repo", query.repo);
    if (query?.agent) params.set("agent", query.agent);
    if (query?.model) params.set("model", query.model);
    if (query?.user_id) params.set("user_id", query.user_id);
    const qs = params.toString();
    return apiFetch<UsageAnalyticsResponse>(`/api/v1/analytics/usage${qs ? `?${qs}` : ""}`);
  },
  downloadUsageAnalyticsCsv: (query?: UsageAnalyticsQuery): Promise<void> => {
    const params = new URLSearchParams();
    if (query?.days) params.set("days", String(query.days));
    if (query?.repo) params.set("repo", query.repo);
    if (query?.agent) params.set("agent", query.agent);
    if (query?.model) params.set("model", query.model);
    if (query?.user_id) params.set("user_id", query.user_id);
    const qs = params.toString();
    const days = query?.days ?? 30;
    return apiDownload(
      `/api/v1/analytics/usage/export${qs ? `?${qs}` : ""}`,
      `burl-usage-analytics-${days}d.csv`
    );
  },
  getSpendLimits: (): Promise<SpendLimitsResponse> =>
    apiFetch<SpendLimitsResponse>("/api/v1/settings/spend-limits"),
  updateSpendLimits: (cfg: SpendLimitsConfig): Promise<SpendLimitsResponse> =>
    apiFetch<SpendLimitsResponse>("/api/v1/settings/spend-limits", {
      method: "PUT",
      body: JSON.stringify(cfg),
    }),
  getJobLimits: (): Promise<JobLimitsResponse> =>
    apiFetch<JobLimitsResponse>("/api/v1/settings/job-limits"),
  updateJobLimits: (cfg: JobQueueLimitsConfig): Promise<JobLimitsResponse> =>
    apiFetch<JobLimitsResponse>("/api/v1/settings/job-limits", {
      method: "PUT",
      body: JSON.stringify(cfg),
    }),
  getWorkspaceLocation: async (): Promise<{ workspace_location: WorkspaceLocationConfig }> =>
    apiFetch<{ workspace_location: WorkspaceLocationConfig }>(
      "/api/v1/settings/workspace"
    ),
  updateWorkspaceLocation: async (
    cfg: WorkspaceLocationConfig
  ): Promise<{ workspace_location: WorkspaceLocationConfig }> =>
    apiFetch<{ workspace_location: WorkspaceLocationConfig }>(
      "/api/v1/settings/workspace",
      {
        method: "PUT",
        body: JSON.stringify(cfg),
      }
    ),
  getAutoSpawnSettings: (): Promise<{ config: AutoSpawnConfig }> =>
    apiFetch<{ config: AutoSpawnConfig }>("/api/v1/settings/auto-spawn"),
  updateAutoSpawnSettings: (
    cfg: AutoSpawnConfig
  ): Promise<{ config: AutoSpawnConfig }> =>
    apiFetch<{ config: AutoSpawnConfig }>("/api/v1/settings/auto-spawn", {
      method: "PUT",
      body: JSON.stringify(cfg),
    }),
  getSlurmSettings: (): Promise<{ config: SlurmClusterConfigPublic }> =>
    apiFetch<{ config: SlurmClusterConfigPublic }>("/api/v1/settings/slurm"),
  updateSlurmSettings: (
    cfg: UpsertSlurmClusterConfigRequest
  ): Promise<{ config: SlurmClusterConfigPublic }> =>
    apiFetch<{ config: SlurmClusterConfigPublic }>("/api/v1/settings/slurm", {
      method: "PUT",
      body: JSON.stringify(cfg),
    }),
  testSlurmSettings: (): Promise<SlurmClusterTestResult> =>
    apiFetch<SlurmClusterTestResult>("/api/v1/settings/slurm/test", {
      method: "POST",
    }),

  // --- Phase 20: PWA & Mobile Web Push Subscriptions (VAPID) ---
  listMyPushSubscriptions: (): Promise<PushSubscriptionsResponse> =>
    apiFetch<PushSubscriptionsResponse>("/api/v1/me/push-subscriptions"),
  upsertMyPushSubscription: async (
    req: CreatePushSubscriptionRequest
  ): Promise<PushSubscriptionPublic> => {
    const res = await apiFetch<{ subscription: PushSubscriptionPublic }>(
      "/api/v1/me/push-subscriptions",
      {
        method: "POST",
        body: JSON.stringify(req),
      }
    );
    return res.subscription;
  },
  deleteMyPushSubscription: (id: string): Promise<{ deleted: boolean }> =>
    apiFetch<{ deleted: boolean }>(
      `/api/v1/me/push-subscriptions/${encodeURIComponent(id)}`,
      { method: "DELETE" }
    ),
  testMyPushSubscriptions: (): Promise<TestWebPushResponse> =>
    apiFetch<TestWebPushResponse>("/api/v1/me/push-subscriptions/test", {
      method: "POST",
    }),

  // --- Provider Subscription Accounts & Shared CLI Auth Storage ---
  listProviderAccounts: (personal = false): Promise<ProviderAccountsListResponse> =>
    apiFetch<ProviderAccountsListResponse>(
      `/api/v1/settings/provider-accounts?personal=${personal ? "true" : "false"}`
    ),
  startProviderOAuth: async (
    provider: ProviderAuthKind,
    personal: boolean
  ): Promise<StartProviderOAuthResponse> => {
    const res = await apiFetch<{ flow: StartProviderOAuthResponse }>(
      `/api/v1/settings/provider-accounts/${enc(provider)}/oauth/start`,
      {
        method: "POST",
        body: JSON.stringify({ personal }),
      }
    );
    return res.flow;
  },
  pollProviderOAuth: (flowId: string): Promise<PollProviderOAuthResponse> =>
    apiFetch<PollProviderOAuthResponse>(
      `/api/v1/settings/provider-accounts/oauth/${enc(flowId)}/poll`,
      { method: "POST" }
    ),
  completeProviderOAuth: async (
    flowId: string,
    code: string
  ): Promise<ProviderAccountPublic> => {
    const res = await apiFetch<{ account: ProviderAccountPublic }>(
      `/api/v1/settings/provider-accounts/oauth/${enc(flowId)}/complete`,
      {
        method: "POST",
        body: JSON.stringify({ code }),
      }
    );
    return res.account;
  },
  importProviderAccount: async (
    provider: ProviderAuthKind,
    req: ImportProviderAccountRequest
  ): Promise<ProviderAccountPublic> => {
    const res = await apiFetch<{ account: ProviderAccountPublic }>(
      `/api/v1/settings/provider-accounts/${enc(provider)}/import`,
      {
        method: "POST",
        body: JSON.stringify(req),
      }
    );
    return res.account;
  },
  syncProviderAccount: async (
    provider: ProviderAuthKind,
    personal: boolean
  ): Promise<ProviderAccountPublic> => {
    const res = await apiFetch<{ account: ProviderAccountPublic }>(
      `/api/v1/settings/provider-accounts/${enc(provider)}/sync`,
      {
        method: "POST",
        body: JSON.stringify({ personal }),
      }
    );
    return res.account;
  },
  deleteProviderAccount: (provider: ProviderAuthKind, personal: boolean): Promise<void> =>
    apiFetch<void>(
      `/api/v1/settings/provider-accounts/${enc(provider)}?personal=${personal ? "true" : "false"}`,
      { method: "DELETE" }
    ),

  // --- Projects & Tasks ---

  listProjects: async (): Promise<ProjectSummary[]> => {
    const res = await apiFetch<{ projects: ProjectSummary[] }>("/api/v1/projects");
    return res.projects;
  },
  createProject: async (req: CreateProjectRequest): Promise<ProjectSummary> => {
    const res = await apiFetch<{ project: ProjectSummary }>("/api/v1/projects", {
      method: "POST",
      body: JSON.stringify(req),
    });
    return res.project;
  },
  getProject: (id: string): Promise<ProjectDetailResponse> =>
    apiFetch<ProjectDetailResponse>(`/api/v1/projects/${enc(id)}`),
  updateProject: async (id: string, req: UpdateProjectRequest): Promise<ProjectSummary> => {
    const res = await apiFetch<{ project: ProjectSummary }>(`/api/v1/projects/${enc(id)}`, {
      method: "PATCH",
      body: JSON.stringify(req),
    });
    return res.project;
  },
  deleteProject: (id: string, deleteFiles = true): Promise<void> =>
    apiFetch<void>(
      `/api/v1/projects/${enc(id)}?delete_files=${deleteFiles ? "true" : "false"}`,
      { method: "DELETE" }
    ),
  uploadProjectFiles: (
    id: string,
    req: UploadProjectFilesRequest
  ): Promise<UploadProjectFilesResponse> =>
    apiFetch<UploadProjectFilesResponse>(`/api/v1/projects/${enc(id)}/files/upload`, {
      method: "POST",
      body: JSON.stringify(req),
    }),
  applyJobToProject: (
    projectId: string,
    jobId: string,
    req: ApplyJobToProjectRequest
  ): Promise<ApplyJobToProjectResponse> =>
    apiFetch<ApplyJobToProjectResponse>(
      `/api/v1/projects/${enc(projectId)}/jobs/${enc(jobId)}/apply`,
      {
        method: "POST",
        body: JSON.stringify(req),
      }
    ),
  listProjectTasks: async (projectId: string): Promise<ProjectTask[]> => {
    const res = await apiFetch<{ tasks: ProjectTask[] }>(
      `/api/v1/projects/${enc(projectId)}/tasks`
    );
    return res.tasks;
  },
  createProjectTask: async (
    projectId: string,
    req: CreateProjectTaskRequest
  ): Promise<ProjectTask> => {
    const res = await apiFetch<{ task: ProjectTask }>(
      `/api/v1/projects/${enc(projectId)}/tasks`,
      {
        method: "POST",
        body: JSON.stringify(req),
      }
    );
    return res.task;
  },
  updateProjectTask: async (
    projectId: string,
    taskId: string,
    req: UpdateProjectTaskRequest
  ): Promise<ProjectTask> => {
    const res = await apiFetch<{ task: ProjectTask }>(
      `/api/v1/projects/${enc(projectId)}/tasks/${enc(taskId)}`,
      {
        method: "PATCH",
        body: JSON.stringify(req),
      }
    );
    return res.task;
  },
  deleteProjectTask: (projectId: string, taskId: string): Promise<void> =>
    apiFetch<void>(`/api/v1/projects/${enc(projectId)}/tasks/${enc(taskId)}`, {
      method: "DELETE",
    }),
  launchProjectTaskJob: (
    projectId: string,
    taskId: string,
    req: LaunchTaskJobRequest = {}
  ): Promise<{ job: Job; task?: ProjectTask | null }> =>
    apiFetch<{ job: Job; task?: ProjectTask | null }>(
      `/api/v1/projects/${enc(projectId)}/tasks/${enc(taskId)}/launch`,
      {
        method: "POST",
        body: JSON.stringify(req),
      }
    ),

  // --- Remote Compute Nodes (`burl node`) ---
  listRunnerNodes: async (): Promise<RunnerNode[]> => {
    const res = await apiFetch<{ nodes: RunnerNode[] }>("/api/v1/nodes");
    return res.nodes;
  },
  createRunnerNode: (req: CreateRunnerNodeRequest): Promise<CreateRunnerNodeResponse> =>
    apiFetch<CreateRunnerNodeResponse>("/api/v1/nodes", {
      method: "POST",
      body: JSON.stringify(req),
    }),
  updateRunnerNode: async (id: string, req: UpdateRunnerNodeRequest): Promise<RunnerNode> => {
    const res = await apiFetch<{ node: RunnerNode }>(`/api/v1/nodes/${enc(id)}`, {
      method: "PATCH",
      body: JSON.stringify(req),
    });
    return res.node;
  },
  deleteRunnerNode: (id: string): Promise<{ deleted: boolean; id: string }> =>
    apiFetch<{ deleted: boolean; id: string }>(`/api/v1/nodes/${enc(id)}`, {
      method: "DELETE",
    }),

  // --- Virtual Home Drive (`/api/v1/me/home`) ---
  getMyStorage: (): Promise<UserHomeStorageInfo> =>
    apiFetch<UserHomeStorageInfo>("/api/v1/me/storage"),
  listHomeFiles: (path = "."): Promise<HomeFilesResponse> =>
    apiFetch<HomeFilesResponse>(`/api/v1/me/home/files?path=${enc(path)}`),
  readHomeFile: (path: string): Promise<FileContentResponse> =>
    apiFetch<FileContentResponse>(`/api/v1/me/home/file?path=${enc(path)}`),
  writeHomeFile: (path: string, content: string): Promise<{ ok: boolean; path: string }> =>
    apiFetch<{ ok: boolean; path: string }>("/api/v1/me/home/file", {
      method: "PUT",
      body: JSON.stringify({ path, content }),
    }),
  mkdirHome: (path: string): Promise<{ ok: boolean; path: string }> =>
    apiFetch<{ ok: boolean; path: string }>("/api/v1/me/home/mkdir", {
      method: "POST",
      body: JSON.stringify({ path }),
    }),
  renameHomePath: (from: string, to: string): Promise<{ ok: boolean; from: string; to: string }> =>
    apiFetch<{ ok: boolean; from: string; to: string }>("/api/v1/me/home/rename", {
      method: "POST",
      body: JSON.stringify({ from, to }),
    }),
  deleteHomeFile: (path: string): Promise<{ ok: boolean; path: string }> =>
    apiFetch<{ ok: boolean; path: string }>(`/api/v1/me/home/file?path=${enc(path)}`, {
      method: "DELETE",
    }),
};
