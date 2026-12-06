import type {
  AgentKind,
  AgentPresetInfo,
  CliConfigFileResponse,
  CreateJobRequest,
  DiscoveredModel,
  FileContentResponse,
  FileEntry,
  GitActionResponse,
  GitBranchesResponse,
  GitCreatePrResponse,
  GitCredentialPublic,
  GitDiffResponse,
  GitLogResponse,
  GitStatusResponse,
  HealthInfo,
  Job,
  ModelProviderPublic,
  ProviderTestResult,
  RepoSummary,
  RuntimeConfigPublic,
  RuntimeTestResult,
  ServerInfo,
  UpsertGitCredentialRequest,
  UpsertModelProviderRequest,
  UpsertRuntimeConfigRequest,
  WorkspaceSearchResponse,
} from "./types";

const TOKEN_STORAGE_KEY = "burl_auth_token";

export function getStoredToken(): string {
  return localStorage.getItem(TOKEN_STORAGE_KEY) ?? "";
}

export function setStoredToken(token: string): void {
  if (token.trim()) {
    localStorage.setItem(TOKEN_STORAGE_KEY, token.trim());
  } else {
    localStorage.removeItem(TOKEN_STORAGE_KEY);
  }
}

async function apiFetch<T>(path: string, init?: RequestInit): Promise<T> {
  const token = getStoredToken();
  const headers = new Headers(init?.headers);
  if (init?.body && !headers.has("Content-Type")) {
    headers.set("Content-Type", "application/json");
  }
  if (token) {
    headers.set("Authorization", `Bearer ${token}`);
  }

  const res = await fetch(path, { ...init, headers });
  if (res.status === 401) {
    throw new UnauthorizedError();
  }
  if (!res.ok) {
    let msg = `Request failed (${res.status})`;
    try {
      const body = (await res.json()) as { error?: string };
      if (body.error) msg = body.error;
    } catch {
      // ignore non-json error bodies
    }
    throw new Error(msg);
  }
  if (res.status === 204) {
    return undefined as T;
  }
  return (await res.json()) as T;
}

export class UnauthorizedError extends Error {
  constructor() {
    super("Authentication required");
    this.name = "UnauthorizedError";
  }
}

export function buildWsUrl(path: string, params?: Record<string, string | number>): string {
  const proto = window.location.protocol === "https:" ? "wss:" : "ws:";
  const url = new URL(`${proto}//${window.location.host}${path}`);
  if (params) {
    for (const [k, v] of Object.entries(params)) {
      url.searchParams.set(k, String(v));
    }
  }
  const token = getStoredToken();
  if (token) {
    url.searchParams.set("token", token);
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
  listJobs: async (): Promise<Job[]> => {
    const res = await apiFetch<{ jobs: Job[] }>("/api/v1/jobs");
    return res.jobs;
  },
  createJob: async (req: CreateJobRequest): Promise<Job> => {
    const res = await apiFetch<{ job: Job }>("/api/v1/jobs", {
      method: "POST",
      body: JSON.stringify(req),
    });
    return res.job;
  },
  cancelJob: async (id: string): Promise<Job> => {
    const res = await apiFetch<{ job: Job }>(`/api/v1/jobs/${id}/cancel`, {
      method: "POST",
    });
    return res.job;
  },
  retryJob: async (id: string): Promise<Job> => {
    const res = await apiFetch<{ job: Job }>(`/api/v1/jobs/${id}/retry`, {
      method: "POST",
    });
    return res.job;
  },
  resumeJob: async (id: string, prompt?: string): Promise<Job> => {
    const res = await apiFetch<{ job: Job }>(`/api/v1/jobs/${id}/resume`, {
      method: "POST",
      body: JSON.stringify({ prompt: prompt?.trim() || null }),
    });
    return res.job;
  },
  pauseJob: async (id: string): Promise<Job> => {
    const res = await apiFetch<{ job: Job }>(`/api/v1/jobs/${id}/pause`, {
      method: "POST",
    });
    return res.job;
  },
  unpauseJob: async (id: string): Promise<Job> => {
    const res = await apiFetch<{ job: Job }>(`/api/v1/jobs/${id}/unpause`, {
      method: "POST",
    });
    return res.job;
  },
  steerJob: async (id: string, message: string): Promise<Job> => {
    const res = await apiFetch<{ job: Job }>(`/api/v1/jobs/${id}/steer`, {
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
      `/api/v1/jobs/${id}/approvals/${encodeURIComponent(requestId)}`,
      {
        method: "POST",
        body: JSON.stringify({ approved, note: note?.trim() || null }),
      }
    );
    return res.job;
  },
  deleteJob: (id: string) =>
    apiFetch<void>(`/api/v1/jobs/${id}`, {
      method: "DELETE",
    }),

  // --- Workspace Files & Search ---
  listFiles: async (id: string, path = "."): Promise<FileEntry[]> => {
    const q = new URLSearchParams({ path });
    const res = await apiFetch<{ entries: FileEntry[] }>(`/api/v1/jobs/${id}/files?${q}`);
    return res.entries;
  },
  fileIndex: async (id: string): Promise<string[]> => {
    const res = await apiFetch<{ files: string[] }>(`/api/v1/jobs/${id}/files/index`);
    return res.files;
  },
  searchFiles: (id: string, query: string, limit = 200): Promise<WorkspaceSearchResponse> => {
    const q = new URLSearchParams({ q: query, limit: String(limit) });
    return apiFetch<WorkspaceSearchResponse>(`/api/v1/jobs/${id}/files/search?${q}`);
  },
  readFile: (id: string, path: string): Promise<FileContentResponse> => {
    const q = new URLSearchParams({ path });
    return apiFetch<FileContentResponse>(`/api/v1/jobs/${id}/file?${q}`);
  },
  writeFile: (id: string, path: string, content: string): Promise<{ ok: boolean }> =>
    apiFetch<{ ok: boolean }>(`/api/v1/jobs/${id}/file`, {
      method: "PUT",
      body: JSON.stringify({ path, content }),
    }),
  createDirectory: (id: string, path: string): Promise<{ ok: boolean; path: string }> =>
    apiFetch<{ ok: boolean; path: string }>(`/api/v1/jobs/${id}/files/mkdir`, {
      method: "POST",
      body: JSON.stringify({ path }),
    }),
  renamePath: (id: string, from: string, to: string): Promise<{ ok: boolean }> =>
    apiFetch<{ ok: boolean }>(`/api/v1/jobs/${id}/files/rename`, {
      method: "POST",
      body: JSON.stringify({ from, to }),
    }),
  deletePath: (id: string, path: string): Promise<{ ok: boolean }> => {
    const q = new URLSearchParams({ path });
    return apiFetch<{ ok: boolean }>(`/api/v1/jobs/${id}/file?${q}`, {
      method: "DELETE",
    });
  },

  // --- Git Operations ---
  gitStatus: (id: string): Promise<GitStatusResponse> =>
    apiFetch<GitStatusResponse>(`/api/v1/jobs/${id}/git/status`),
  gitDiff: (id: string, path?: string): Promise<GitDiffResponse> => {
    const q = path ? `?${new URLSearchParams({ path })}` : "";
    return apiFetch<GitDiffResponse>(`/api/v1/jobs/${id}/git/diff${q}`);
  },
  gitStage: (id: string, path?: string, all = false): Promise<GitActionResponse> =>
    apiFetch<GitActionResponse>(`/api/v1/jobs/${id}/git/stage`, {
      method: "POST",
      body: JSON.stringify({ path: path ?? null, all }),
    }),
  gitUnstage: (id: string, path?: string, all = false): Promise<GitActionResponse> =>
    apiFetch<GitActionResponse>(`/api/v1/jobs/${id}/git/unstage`, {
      method: "POST",
      body: JSON.stringify({ path: path ?? null, all }),
    }),
  gitDiscard: (id: string, path: string): Promise<GitActionResponse> =>
    apiFetch<GitActionResponse>(`/api/v1/jobs/${id}/git/discard`, {
      method: "POST",
      body: JSON.stringify({ path }),
    }),
  gitBranches: (id: string): Promise<GitBranchesResponse> =>
    apiFetch<GitBranchesResponse>(`/api/v1/jobs/${id}/git/branches`),
  gitCheckout: (id: string, branch: string, create = false): Promise<GitActionResponse> =>
    apiFetch<GitActionResponse>(`/api/v1/jobs/${id}/git/checkout`, {
      method: "POST",
      body: JSON.stringify({ branch, create }),
    }),
  gitFetch: (id: string): Promise<GitActionResponse> =>
    apiFetch<GitActionResponse>(`/api/v1/jobs/${id}/git/fetch`, {
      method: "POST",
    }),
  gitPull: (id: string): Promise<GitActionResponse> =>
    apiFetch<GitActionResponse>(`/api/v1/jobs/${id}/git/pull`, {
      method: "POST",
    }),
  gitLog: (id: string, limit = 30): Promise<GitLogResponse> => {
    const q = new URLSearchParams({ limit: String(limit) });
    return apiFetch<GitLogResponse>(`/api/v1/jobs/${id}/git/log?${q}`);
  },
  gitCommit: (id: string, message: string, stageAll = true): Promise<GitActionResponse> =>
    apiFetch<GitActionResponse>(`/api/v1/jobs/${id}/git/commit`, {
      method: "POST",
      body: JSON.stringify({ message, stage_all: stageAll }),
    }),
  gitPush: (id: string): Promise<GitActionResponse> =>
    apiFetch<GitActionResponse>(`/api/v1/jobs/${id}/git/push`, {
      method: "POST",
    }),
  gitCreatePr: (
    id: string,
    payload: { title: string; body?: string; base?: string; draft?: boolean }
  ): Promise<GitCreatePrResponse> =>
    apiFetch<GitCreatePrResponse>(`/api/v1/jobs/${id}/git/pr`, {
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
};
