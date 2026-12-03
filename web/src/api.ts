import type {
  AgentPresetInfo,
  CreateJobRequest,
  FileContentResponse,
  FileEntry,
  GitActionResponse,
  GitCreatePrResponse,
  GitDiffResponse,
  GitStatusResponse,
  HealthInfo,
  Job,
  ServerInfo,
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
  listFiles: async (id: string, path = "."): Promise<FileEntry[]> => {
    const q = new URLSearchParams({ path });
    const res = await apiFetch<{ entries: FileEntry[] }>(`/api/v1/jobs/${id}/files?${q}`);
    return res.entries;
  },
  fileIndex: async (id: string): Promise<string[]> => {
    const res = await apiFetch<{ files: string[] }>(`/api/v1/jobs/${id}/files/index`);
    return res.files;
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
  gitStatus: (id: string): Promise<GitStatusResponse> =>
    apiFetch<GitStatusResponse>(`/api/v1/jobs/${id}/git/status`),
  gitDiff: (id: string, path?: string): Promise<GitDiffResponse> => {
    const q = path ? `?${new URLSearchParams({ path })}` : "";
    return apiFetch<GitDiffResponse>(`/api/v1/jobs/${id}/git/diff${q}`);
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
};
