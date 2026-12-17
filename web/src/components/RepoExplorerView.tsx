import { useCallback, useEffect, useState, type FormEvent } from "react";
import {
  Code2,
  Download,
  FileDiff,
  FolderGit2,
  GitBranch,
  KeyRound,
  Loader2,
  Play,
  Plus,
  RefreshCw,
  Trash2,
  X,
} from "lucide-react";
import { api } from "../api";
import type { GitCredentialPublic, MeResponse, RepoSummary } from "../types";
import { CodeExplorerPane } from "./CodeExplorerPane";
import { GitDiffPane } from "./GitDiffPane";

interface Props {
  me: MeResponse | null;
  onLaunchJob: (repoPath: string, baseBranch?: string | null) => void;
  onOpenGitAuthSettings: () => void;
}

type RepoIdeTab = "code" | "diff";

export function RepoExplorerView({ me, onLaunchJob, onOpenGitAuthSettings }: Props) {
  const canWrite = me?.permissions.can_create_jobs ?? true;

  const [repos, setRepos] = useState<RepoSummary[]>([]);
  const [selectedRepoId, setSelectedRepoId] = useState<string | null>(null);
  const [activeTab, setActiveTab] = useState<RepoIdeTab>("code");
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);

  // Clone form state
  const [cloneOpen, setCloneOpen] = useState(false);
  const [cloneUrl, setCloneUrl] = useState("");
  const [cloneName, setCloneName] = useState("");
  const [cloneCredId, setCloneCredId] = useState("");
  const [gitCreds, setGitCreds] = useState<GitCredentialPublic[]>([]);
  const [cloning, setCloning] = useState(false);

  // Per-repo actions
  const [pulling, setPulling] = useState(false);
  const [confirmDeleteId, setConfirmDeleteId] = useState<string | null>(null);
  const [deletingId, setDeletingId] = useState<string | null>(null);
  const [gitRefreshNonce, setGitRefreshNonce] = useState(0);

  const loadRepos = useCallback(async (preferredId?: string | null) => {
    setLoading(true);
    setError(null);
    try {
      const list = await api.listRepos();
      setRepos(list);
      setSelectedRepoId((prev) => {
        const target = preferredId ?? prev;
        if (target && list.some((r) => r.id === target)) {
          return target;
        }
        return list[0]?.id ?? null;
      });
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to load shared repositories");
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    void loadRepos();
  }, [loadRepos]);

  useEffect(() => {
    if (!cloneOpen && repos.length > 0) return;
    void api
      .listGitCredentials()
      .then(setGitCreds)
      .catch(() => {});
  }, [cloneOpen, repos.length]);

  const selectedRepo = repos.find((r) => r.id === selectedRepoId) ?? null;

  const handleCloneSubmit = async (e: FormEvent) => {
    e.preventDefault();
    const url = cloneUrl.trim();
    if (!url || !canWrite) return;
    setCloning(true);
    setError(null);
    setNotice(null);
    try {
      const cloned = await api.cloneRepo({
        url,
        name: cloneName.trim() || undefined,
        credential_id: cloneCredId || undefined,
      });
      setCloneUrl("");
      setCloneName("");
      setCloneOpen(false);
      setNotice(`Cloned ${cloned.name} into shared storage`);
      await loadRepos(cloned.id);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Clone failed");
    } finally {
      setCloning(false);
    }
  };

  const handlePull = async () => {
    if (!selectedRepo || !canWrite) return;
    setPulling(true);
    setError(null);
    setNotice(null);
    try {
      const res = await api.gitPull({ kind: "repo", id: selectedRepo.id });
      setNotice(res.output || `Pulled latest changes for ${selectedRepo.name}`);
      setGitRefreshNonce((n) => n + 1);
      await loadRepos(selectedRepo.id);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Git pull failed");
    } finally {
      setPulling(false);
    }
  };

  const handleDeleteRepo = async (repoId: string) => {
    if (!canWrite) return;
    setDeletingId(repoId);
    setError(null);
    setNotice(null);
    try {
      await api.deleteRepo(repoId);
      setConfirmDeleteId(null);
      setNotice(`Removed '${repoId}' from shared storage`);
      await loadRepos(selectedRepoId === repoId ? null : selectedRepoId);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to remove repository");
    } finally {
      setDeletingId(null);
    }
  };

  const renderCloneForm = (compact: boolean) => (
    <form
      onSubmit={(e) => void handleCloneSubmit(e)}
      className={
        compact
          ? "space-y-2 border-b border-zinc-800/80 bg-zinc-950/70 p-2.5"
          : "w-full max-w-lg space-y-3 rounded-xl border border-zinc-800 bg-zinc-900/70 p-5 text-left"
      }
    >
      <div className="flex items-center justify-between">
        <span className="text-xs font-semibold text-zinc-200">Clone Repository to Shared Storage</span>
        {compact && (
          <button
            type="button"
            onClick={() => setCloneOpen(false)}
            className="rounded p-0.5 text-zinc-500 hover:bg-zinc-800 hover:text-zinc-200"
          >
            <X className="h-3.5 w-3.5" />
          </button>
        )}
      </div>

      <input
        type="text"
        required
        value={cloneUrl}
        onChange={(e) => setCloneUrl(e.target.value)}
        placeholder="https://github.com/org/repo.git or ssh://git@host/org/repo.git"
        className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 font-mono text-xs text-zinc-100 placeholder-zinc-500 focus:border-amber-500/70 focus:outline-none"
      />

      <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
        <input
          type="text"
          value={cloneName}
          onChange={(e) => setCloneName(e.target.value)}
          placeholder="Folder name (optional)"
          className="rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 text-xs text-zinc-200 placeholder-zinc-500 focus:border-amber-500/70 focus:outline-none"
        />
        <select
          value={cloneCredId}
          onChange={(e) => setCloneCredId(e.target.value)}
          className="rounded-md border border-zinc-800 bg-zinc-950 px-2 py-1.5 text-xs text-zinc-200 focus:border-amber-500/70 focus:outline-none"
        >
          <option value="">Auto-match Git credential</option>
          {gitCreds.map((c) => (
            <option key={c.id} value={c.id}>
              {c.name} ({c.host})
            </option>
          ))}
        </select>
      </div>

      <div className="flex items-center justify-between gap-2 pt-0.5">
        <button
          type="button"
          onClick={onOpenGitAuthSettings}
          className="inline-flex items-center gap-1 text-[11px] text-zinc-400 hover:text-amber-300"
        >
          <KeyRound className="h-3 w-3" />
          Manage Git Auth
        </button>
        <button
          type="submit"
          disabled={cloning || !cloneUrl.trim()}
          className="inline-flex items-center gap-1.5 rounded-md bg-amber-500 px-3 py-1.5 text-xs font-semibold text-zinc-950 hover:bg-amber-400 disabled:opacity-50"
        >
          {cloning ? <Loader2 className="h-3.5 w-3.5 animate-spin" /> : <Plus className="h-3.5 w-3.5" />}
          {cloning ? "Cloning…" : "Clone Repo"}
        </button>
      </div>
    </form>
  );

  return (
    <div className="flex min-h-0 flex-1 flex-col lg:flex-row overflow-hidden bg-zinc-950">
      {/* Repositories Sidebar */}
      <aside className="flex max-h-56 shrink-0 flex-col border-b border-zinc-800/90 bg-zinc-900/40 lg:max-h-none lg:w-72 lg:border-b-0 lg:border-r">
        <div className="flex items-center justify-between border-b border-zinc-800/80 px-3 py-2.5">
          <div className="flex items-center gap-2">
            <FolderGit2 className="h-4 w-4 text-amber-400" />
            <span className="text-xs font-semibold text-zinc-100">Repositories</span>
            <span className="rounded bg-zinc-800 px-1.5 py-0.5 font-mono text-[10px] text-zinc-400">
              {repos.length}
            </span>
          </div>
          <div className="flex items-center gap-1">
            {canWrite && (
              <button
                type="button"
                onClick={() => setCloneOpen((v) => !v)}
                className={`inline-flex items-center gap-1 rounded-md px-2 py-1 text-[11px] font-semibold transition ${
                  cloneOpen
                    ? "bg-amber-500/20 text-amber-300"
                    : "bg-amber-500 text-zinc-950 hover:bg-amber-400"
                }`}
                title="Clone a repository into shared storage"
              >
                <Plus className="h-3 w-3" />
                Clone
              </button>
            )}
            <button
              type="button"
              onClick={() => void loadRepos()}
              className="rounded p-1 text-zinc-400 hover:bg-zinc-800 hover:text-zinc-100"
              title="Refresh repositories"
            >
              <RefreshCw className={`h-3.5 w-3.5 ${loading ? "animate-spin" : ""}`} />
            </button>
          </div>
        </div>

        {cloneOpen && canWrite && renderCloneForm(true)}

        <div className="flex-1 overflow-y-auto p-2 space-y-1">
          {loading && repos.length === 0 ? (
            <div className="flex items-center justify-center gap-2 py-8 text-xs text-zinc-500">
              <Loader2 className="h-3.5 w-3.5 animate-spin" />
              Loading repositories…
            </div>
          ) : repos.length === 0 ? (
            <div className="px-3 py-6 text-center text-xs text-zinc-500">
              No repositories in shared storage yet. Clone one to browse and edit files before
              launching a job.
            </div>
          ) : (
            repos.map((repo) => {
              const isSelected = repo.id === selectedRepoId;
              const isConfirmDel = confirmDeleteId === repo.id;
              return (
                <div
                  key={repo.id}
                  onClick={() => setSelectedRepoId(repo.id)}
                  className={`group cursor-pointer rounded-lg border p-2.5 transition ${
                    isSelected
                      ? "border-amber-500/60 bg-zinc-800/80"
                      : "border-transparent bg-zinc-900/50 hover:border-zinc-800 hover:bg-zinc-900"
                  }`}
                >
                  <div className="flex items-start justify-between gap-2">
                    <div className="min-w-0 flex-1">
                      <div className="truncate font-mono text-xs font-semibold text-zinc-100">
                        {repo.name}
                      </div>
                      <div className="mt-1 flex flex-wrap items-center gap-1.5 text-[10.5px]">
                        {repo.branch && (
                          <span className="inline-flex items-center gap-0.5 rounded bg-sky-950/60 px-1.5 py-0.5 font-mono text-sky-300">
                            <GitBranch className="h-2.5 w-2.5" />
                            {repo.branch}
                          </span>
                        )}
                        <span className="rounded bg-zinc-800/90 px-1.5 py-0.5 text-[10px] text-zinc-400">
                          {repo.source === "cached" ? "shared" : repo.source}
                        </span>
                      </div>
                    </div>

                    {canWrite && repo.source === "cached" && (
                      <div
                        className="flex shrink-0 items-center gap-1"
                        onClick={(e) => e.stopPropagation()}
                      >
                        {isConfirmDel ? (
                          <>
                            <button
                              type="button"
                              disabled={deletingId === repo.id}
                              onClick={() => void handleDeleteRepo(repo.id)}
                              className="rounded bg-rose-600 px-1.5 py-0.5 text-[10px] font-semibold text-white hover:bg-rose-500 disabled:opacity-50"
                            >
                              {deletingId === repo.id ? "…" : "Remove"}
                            </button>
                            <button
                              type="button"
                              onClick={() => setConfirmDeleteId(null)}
                              className="rounded p-0.5 text-zinc-400 hover:bg-zinc-700"
                            >
                              <X className="h-3 w-3" />
                            </button>
                          </>
                        ) : (
                          <button
                            type="button"
                            onClick={() => setConfirmDeleteId(repo.id)}
                            className="hidden rounded p-1 text-zinc-500 hover:bg-rose-950/70 hover:text-rose-300 group-hover:block"
                            title="Remove cached repository from shared storage"
                          >
                            <Trash2 className="h-3.5 w-3.5" />
                          </button>
                        )}
                      </div>
                    )}
                  </div>

                  {repo.remote_url && (
                    <div className="mt-1.5 truncate font-mono text-[10px] text-zinc-500">
                      {repo.remote_url}
                    </div>
                  )}
                </div>
              );
            })
          )}
        </div>
      </aside>

      {/* Main Standalone IDE Area */}
      <main className="flex min-h-0 min-w-0 flex-1 flex-col">
        {error && (
          <div className="flex items-center justify-between border-b border-rose-900/60 bg-rose-950/40 px-4 py-2 text-xs text-rose-200">
            <span>{error}</span>
            <button type="button" onClick={() => setError(null)} className="text-rose-300 hover:text-white">
              <X className="h-3.5 w-3.5" />
            </button>
          </div>
        )}
        {notice && (
          <div className="flex items-center justify-between border-b border-emerald-900/60 bg-emerald-950/30 px-4 py-1.5 text-xs text-emerald-200">
            <span className="truncate font-mono">{notice}</span>
            <button type="button" onClick={() => setNotice(null)} className="text-emerald-300 hover:text-white">
              <X className="h-3.5 w-3.5" />
            </button>
          </div>
        )}

        {!selectedRepo ? (
          <div className="flex flex-1 flex-col items-center justify-center gap-4 p-8 text-center">
            <FolderGit2 className="h-10 w-10 text-amber-400/70" />
            <div>
              <h2 className="text-base font-semibold text-zinc-100">
                Browse &amp; Edit Shared Repositories
              </h2>
              <p className="mt-1 max-w-md text-xs text-zinc-400">
                Clone any Git repository into Burl&apos;s shared storage to browse files, search
                code, make edits, and manage branches before launching an agent job.
              </p>
            </div>
            {canWrite ? (
              renderCloneForm(false)
            ) : (
              <p className="text-xs text-zinc-500">
                Ask a Developer or Admin to clone a repository into shared storage.
              </p>
            )}
          </div>
        ) : (
          <>
            {/* Selected Repo Header */}
            <div className="flex flex-wrap items-center justify-between gap-2 border-b border-zinc-800/90 bg-zinc-900/40 px-4 py-2.5">
              <div className="flex min-w-0 items-center gap-2.5">
                <FolderGit2 className="h-4 w-4 shrink-0 text-amber-400" />
                <div className="min-w-0">
                  <div className="flex flex-wrap items-center gap-2">
                    <h1 className="truncate font-mono text-sm font-semibold text-zinc-100">
                      {selectedRepo.name}
                    </h1>
                    {selectedRepo.branch && (
                      <span className="inline-flex items-center gap-1 rounded-full border border-sky-800/60 bg-sky-950/50 px-2 py-0.5 font-mono text-[10.5px] text-sky-300">
                        <GitBranch className="h-3 w-3" />
                        {selectedRepo.branch}
                      </span>
                    )}
                    {!canWrite && (
                      <span className="rounded bg-zinc-800 px-1.5 py-0.5 text-[10px] text-zinc-400">
                        Read-only
                      </span>
                    )}
                  </div>
                  {selectedRepo.remote_url && (
                    <p className="truncate font-mono text-[11px] text-zinc-500">
                      {selectedRepo.remote_url}
                    </p>
                  )}
                </div>
              </div>

              <div className="flex flex-wrap items-center gap-2">
                <div className="inline-flex rounded-lg border border-zinc-800 bg-zinc-950 p-0.5 text-xs">
                  <button
                    type="button"
                    onClick={() => setActiveTab("code")}
                    className={`inline-flex items-center gap-1.5 rounded-md px-2.5 py-1 font-medium transition ${
                      activeTab === "code"
                        ? "bg-zinc-800 text-amber-300"
                        : "text-zinc-400 hover:text-zinc-200"
                    }`}
                  >
                    <Code2 className="h-3.5 w-3.5" />
                    Code
                  </button>
                  <button
                    type="button"
                    onClick={() => setActiveTab("diff")}
                    className={`inline-flex items-center gap-1.5 rounded-md px-2.5 py-1 font-medium transition ${
                      activeTab === "diff"
                        ? "bg-zinc-800 text-amber-300"
                        : "text-zinc-400 hover:text-zinc-200"
                    }`}
                  >
                    <FileDiff className="h-3.5 w-3.5" />
                    Git &amp; Diff
                  </button>
                </div>

                {canWrite && (
                  <button
                    type="button"
                    disabled={pulling}
                    onClick={() => void handlePull()}
                    className="inline-flex items-center gap-1.5 rounded-lg border border-zinc-700 bg-zinc-900 px-2.5 py-1.5 text-xs font-medium text-zinc-200 hover:bg-zinc-800 disabled:opacity-50"
                    title="git pull --ff-only"
                  >
                    {pulling ? (
                      <Loader2 className="h-3.5 w-3.5 animate-spin" />
                    ) : (
                      <Download className="h-3.5 w-3.5" />
                    )}
                    Pull
                  </button>
                )}

                {canWrite && (
                  <button
                    type="button"
                    onClick={() =>
                      onLaunchJob(selectedRepo.remote_url ?? selectedRepo.path, selectedRepo.branch)
                    }
                    className="inline-flex items-center gap-1.5 rounded-lg bg-amber-500 px-3 py-1.5 text-xs font-semibold text-zinc-950 hover:bg-amber-400"
                  >
                    <Play className="h-3.5 w-3.5" />
                    Launch Job
                  </button>
                )}
              </div>
            </div>

            {/* Code / Git Pane */}
            <div className="flex min-h-0 flex-1 overflow-hidden">
              {activeTab === "code" ? (
                <CodeExplorerPane repoId={selectedRepo.id} readOnly={!canWrite} />
              ) : (
                <GitDiffPane
                  repoId={selectedRepo.id}
                  jobTitle={selectedRepo.name}
                  readOnly={!canWrite}
                  refreshNonce={gitRefreshNonce}
                />
              )}
            </div>
          </>
        )}
      </main>
    </div>
  );
}
