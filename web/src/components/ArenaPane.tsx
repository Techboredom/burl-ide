import { useCallback, useEffect, useMemo, useState } from "react";
import {
  AlertCircle,
  CheckCircle2,
  ChevronDown,
  ChevronUp,
  Clock,
  Coins,
  Cpu,
  ExternalLink,
  FileCode2,
  GitBranch,
  GitCompare,
  Loader2,
  Plus,
  RefreshCw,
  Swords,
  Terminal,
  Trash2,
  Trophy,
  XCircle,
} from "lucide-react";
import { api } from "../api";
import {
  formatRelativeTime as formatRelativeTimeShared,
  formatSecondsDuration,
  formatTokens as formatTokenCount,
} from "../utils/format";
import type {
  AgentKind,
  AgentPresetInfo,
  ComparisonDetail,
  ComparisonVariantSpec,
  ComparisonVariantSummary,
  DiscoveredModel,
  JobStatus,
  JobVisibility,
  MeResponse,
  ProjectSummary,
  RepoSummary,
  ServerInfo,
} from "../types";

interface ArenaPaneProps {
  me: MeResponse | null;
  serverInfo: ServerInfo | null;
  agents: AgentPresetInfo[];
  projects?: ProjectSummary[];
  onOpenJob: (jobId: string, tab?: "diff") => void;
}

interface DraftVariant {
  key: string;
  selection: string; // e.g. "native", "claude-code", or "plugin:<id>"
  model: string;
  label: string;
}

function isJobActive(status: JobStatus): boolean {
  return (
    status === "queued" ||
    status === "provisioning" ||
    status === "running" ||
    status === "waiting_for_input" ||
    status === "paused"
  );
}

function formatDuration(secs?: number | null): string {
  return formatSecondsDuration(secs);
}

function formatTokens(input: number, output: number): string {
  return formatTokenCount(input + output);
}

function formatRelativeTime(iso: string): string {
  return formatRelativeTimeShared(iso, Date.now());
}

function statusPillClasses(status: JobStatus): string {
  switch (status) {
    case "succeeded":
      return "border-emerald-500/40 bg-emerald-500/15 text-emerald-300";
    case "failed":
      return "border-rose-500/40 bg-rose-500/15 text-rose-300";
    case "cancelled":
      return "border-zinc-700 bg-zinc-800/80 text-zinc-400";
    case "running":
    case "provisioning":
      return "border-amber-500/40 bg-amber-500/15 text-amber-300";
    case "waiting_for_input":
    case "paused":
      return "border-sky-500/40 bg-sky-500/15 text-sky-300";
    default:
      return "border-zinc-700 bg-zinc-900 text-zinc-300";
  }
}

function overallBadge(status: string): { label: string; cls: string } {
  switch (status) {
    case "resolved":
      return {
        label: "Winner Promoted",
        cls: "border-emerald-500/40 bg-emerald-500/15 text-emerald-300",
      };
    case "running":
      return {
        label: "Running",
        cls: "border-amber-500/40 bg-amber-500/15 text-amber-300",
      };
    case "failed":
      return {
        label: "All Failed",
        cls: "border-rose-500/40 bg-rose-500/15 text-rose-300",
      };
    default:
      return {
        label: "Ready to Compare",
        cls: "border-sky-500/40 bg-sky-500/15 text-sky-300",
      };
  }
}

function parseSelection(selection: string): { agent: AgentKind; runtime_plugin_id?: string } {
  if (selection.startsWith("plugin:")) {
    return {
      agent: "plugin",
      runtime_plugin_id: selection.slice("plugin:".length),
    };
  }
  return { agent: selection as AgentKind };
}

function makeDefaultVariants(models: DiscoveredModel[]): DraftVariant[] {
  const m1 = models[0]?.qualified_id ?? "";
  const m2 = models[1]?.qualified_id ?? "";
  return [
    { key: "v1", selection: "native", model: m1, label: m1 ? "" : "Variant A" },
    { key: "v2", selection: "native", model: m2, label: m2 ? "" : "Variant B" },
  ];
}

function DiffPreviewBlock({ diff }: { diff: string }) {
  if (!diff.trim()) {
    return (
      <div className="rounded-md border border-zinc-800 bg-zinc-950/80 px-3 py-4 text-center text-xs text-zinc-500">
        No uncommitted workspace diff found for this variant.
      </div>
    );
  }
  const lines = diff.split("\n");
  const capped = lines.slice(0, 260);
  const truncated = lines.length > capped.length;

  return (
    <div className="max-h-72 overflow-auto rounded-md border border-zinc-800 bg-zinc-950 font-mono text-[11px] leading-relaxed">
      {capped.map((line, i) => {
        let cls = "text-zinc-300";
        if (line.startsWith("+++") || line.startsWith("---")) {
          cls = "bg-zinc-900/90 text-zinc-400 font-semibold";
        } else if (line.startsWith("@@")) {
          cls = "bg-sky-500/10 text-sky-300";
        } else if (line.startsWith("+")) {
          cls = "bg-emerald-500/10 text-emerald-300";
        } else if (line.startsWith("-")) {
          cls = "bg-rose-500/10 text-rose-300";
        } else if (line.startsWith("diff --git")) {
          cls = "bg-zinc-900 text-amber-300 font-semibold border-t border-zinc-800";
        }
        return (
          <div key={i} className={`whitespace-pre px-2.5 py-0.5 ${cls}`}>
            {line || " "}
          </div>
        );
      })}
      {truncated && (
        <div className="border-t border-zinc-800 bg-zinc-900/80 px-2.5 py-1.5 text-[11px] text-zinc-400">
          Showing first {capped.length} of {lines.length} diff lines — click &ldquo;Open Diff&rdquo;
          for full review.
        </div>
      )}
    </div>
  );
}

export function ArenaPane({ me, serverInfo, agents, projects = [], onOpenJob }: ArenaPaneProps) {
  const [comparisons, setComparisons] = useState<ComparisonDetail[]>([]);
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [selectedDetail, setSelectedDetail] = useState<ComparisonDetail | null>(null);
  const [creating, setCreating] = useState(false);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [busyAction, setBusyAction] = useState<string | null>(null);

  // Form state
  const [repos, setRepos] = useState<RepoSummary[]>([]);
  const [models, setModels] = useState<DiscoveredModel[]>([]);
  const [title, setTitle] = useState("");
  const [prompt, setPrompt] = useState("");
  const [repoPath, setRepoPath] = useState(serverInfo?.default_repo_path ?? "");
  const [repoPathTouched, setRepoPathTouched] = useState(false);
  const [baseBranch, setBaseBranch] = useState("");
  const [projectId, setProjectId] = useState<string>("");
  const [maxTurns, setMaxTurns] = useState("");
  const [maxCostUsd, setMaxCostUsd] = useState("");
  const [thinkingTokenBudget, setThinkingTokenBudget] = useState("");
  const [requireApproval, setRequireApproval] = useState(false);
  const [visibility, setVisibility] = useState<JobVisibility>("shared");
  const [variants, setVariants] = useState<DraftVariant[]>(() => makeDefaultVariants([]));
  const [submitting, setSubmitting] = useState(false);

  // Winner & Diff Preview state
  const [cleanupLosers, setCleanupLosers] = useState(false);
  const [expandedDiffs, setExpandedDiffs] = useState<Record<string, boolean>>({});
  const [diffCache, setDiffCache] = useState<Record<string, { loading: boolean; diff?: string; error?: string }>>({});
  const [promptExpanded, setPromptExpanded] = useState(false);

  const canCreate = me?.permissions.can_create_jobs ?? true;

  useEffect(() => {
    if (!repoPathTouched && serverInfo?.default_repo_path) {
      setRepoPath(serverInfo.default_repo_path);
    }
  }, [serverInfo?.default_repo_path, repoPathTouched]);

  const loadList = useCallback(async () => {
    try {
      const list = await api.listComparisons();
      setComparisons(list);
      setSelectedId((prev) => {
        if (prev && list.some((c) => c.comparison.id === prev)) return prev;
        return list[0]?.comparison.id ?? null;
      });
      setError(null);
    } catch (e) {
      setError(e instanceof Error ? e.message : "Failed to load arena comparisons");
    } finally {
      setLoading(false);
    }
  }, []);

  const refreshSelected = useCallback(async (id: string) => {
    try {
      const detail = await api.getComparison(id);
      setSelectedDetail(detail);
      setComparisons((prev) =>
        prev.map((c) => (c.comparison.id === id ? detail : c))
      );
    } catch (e) {
      setError(e instanceof Error ? e.message : "Failed to refresh comparison");
    }
  }, []);

  useEffect(() => {
    loadList();
    api.listRepos().then(setRepos).catch(() => {});
    api
      .discoverModels()
      .then((discovered) => {
        setModels(discovered);
        setVariants((prev) => {
          const allEmpty = prev.every((v) => !v.model);
          if (allEmpty && discovered.length >= 2) {
            return makeDefaultVariants(discovered);
          }
          return prev;
        });
      })
      .catch(() => {});
  }, [loadList]);

  useEffect(() => {
    if (!selectedId) {
      setSelectedDetail(null);
      return;
    }
    const cached = comparisons.find((c) => c.comparison.id === selectedId);
    if (cached) {
      setSelectedDetail(cached);
    }
    refreshSelected(selectedId);
  }, [selectedId]); // eslint-disable-line react-hooks/exhaustive-deps

  const hasActiveVariant = useMemo(() => {
    return (
      selectedDetail?.variants.some((v) => isJobActive(v.job.status)) ?? false
    );
  }, [selectedDetail]);

  useEffect(() => {
    if (!selectedId || !hasActiveVariant || creating) return;
    const timer = window.setInterval(() => {
      refreshSelected(selectedId);
    }, 2500);
    return () => window.clearInterval(timer);
  }, [selectedId, hasActiveVariant, creating, refreshSelected]);

  const selectableAgents = useMemo(() => {
    if (agents.length > 0) {
      return agents.map((a) => ({
        value: a.plugin_id ? `plugin:${a.plugin_id}` : a.kind,
        label: a.plugin_id ? `${a.display_name} (Plugin)` : a.display_name,
        available: a.available,
        supportsModel: a.supports_model,
      }));
    }
    return [
      { value: "native", label: "Native Rust Agent", available: true, supportsModel: true },
      { value: "claude-code", label: "Claude Code", available: true, supportsModel: true },
      { value: "opencode", label: "OpenCode", available: true, supportsModel: true },
      { value: "pi", label: "Pi", available: true, supportsModel: true },
    ];
  }, [agents]);

  const handleAddVariant = () => {
    if (variants.length >= 4) return;
    const idx = variants.length;
    const nextModel = models[idx]?.qualified_id ?? "";
    setVariants((prev) => [
      ...prev,
      {
        key: `v-${Date.now()}-${idx}`,
        selection: "native",
        model: nextModel,
        label: nextModel ? "" : `Variant ${String.fromCharCode(65 + idx)}`,
      },
    ]);
  };

  const handleRemoveVariant = (key: string) => {
    if (variants.length <= 2) return;
    setVariants((prev) => prev.filter((v) => v.key !== key));
  };

  const applyPreset = (preset: "native-models" | "native-vs-cli" | "three-way") => {
    if (preset === "native-models") {
      setVariants([
        {
          key: "p1",
          selection: "native",
          model: models[0]?.qualified_id ?? "",
          label: models[0]?.id ?? "Model A",
        },
        {
          key: "p2",
          selection: "native",
          model: models[1]?.qualified_id ?? "",
          label: models[1]?.id ?? "Model B",
        },
      ]);
    } else if (preset === "native-vs-cli") {
      const cliAgent =
        selectableAgents.find(
          (a) => a.value !== "native" && a.value !== "custom-shell" && a.available
        )?.value ?? "claude-code";
      setVariants([
        {
          key: "p1",
          selection: "native",
          model: models[0]?.qualified_id ?? "",
          label: "Native Agent",
        },
        {
          key: "p2",
          selection: cliAgent,
          model: "",
          label: cliAgent.replace("plugin:", ""),
        },
      ]);
    } else {
      const alt =
        selectableAgents.find(
          (a) => a.value !== "native" && a.value !== "custom-shell" && a.available
        )?.value ?? "claude-code";
      setVariants([
        {
          key: "p1",
          selection: "native",
          model: models[0]?.qualified_id ?? "",
          label: models[0]?.id ?? "Native A",
        },
        {
          key: "p2",
          selection: "native",
          model: models[1]?.qualified_id ?? "",
          label: models[1]?.id ?? "Native B",
        },
        {
          key: "p3",
          selection: alt,
          model: "",
          label: alt.replace("plugin:", ""),
        },
      ]);
    }
  };

  const handleLaunchComparison = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!prompt.trim()) {
      setError("Please enter a prompt for the Arena run.");
      return;
    }
    setSubmitting(true);
    setError(null);
    try {
      const specs: ComparisonVariantSpec[] = variants.map((v) => {
        const parsed = parseSelection(v.selection);
        return {
          label: v.label.trim() || undefined,
          agent: parsed.agent,
          runtime_plugin_id: parsed.runtime_plugin_id,
          model: v.model.trim() || undefined,
        };
      });

      const defaultPath = serverInfo?.default_repo_path?.trim() ?? "";
      const explicitRepoPath =
        projectId || (!repoPathTouched && repoPath.trim() === defaultPath)
          ? undefined
          : repoPath.trim() || undefined;
      const created = await api.createComparison({
        title: title.trim() || undefined,
        prompt: prompt.trim(),
        repo_path: explicitRepoPath,
        base_branch: baseBranch.trim() || undefined,
        require_approval: requireApproval,
        max_turns: maxTurns.trim() ? Number(maxTurns) : undefined,
        max_cost_usd: maxCostUsd.trim() ? Number(maxCostUsd) : undefined,
        thinking_token_budget: thinkingTokenBudget.trim()
          ? Number.parseInt(thinkingTokenBudget.trim(), 10)
          : undefined,
        visibility,
        project_id: projectId || undefined,
        variants: specs,
      });

      setComparisons((prev) => [created, ...prev]);
      setSelectedId(created.comparison.id);
      setSelectedDetail(created);
      setCreating(false);
      setTitle("");
      setPrompt("");
      setExpandedDiffs({});
      setDiffCache({});
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to launch comparison");
    } finally {
      setSubmitting(false);
    }
  };

  const handlePromoteWinner = async (variant: ComparisonVariantSummary) => {
    if (!selectedDetail) return;
    setBusyAction(`promote:${variant.job.id}`);
    setError(null);
    try {
      const updated = await api.promoteComparisonWinner(selectedDetail.comparison.id, {
        winner_job_id: variant.job.id,
        cleanup_losers: cleanupLosers,
      });
      setSelectedDetail(updated);
      setComparisons((prev) =>
        prev.map((c) => (c.comparison.id === updated.comparison.id ? updated : c))
      );
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to promote winner");
    } finally {
      setBusyAction(null);
    }
  };

  const handleDeleteComparison = async (id: string, deleteJobs: boolean) => {
    setBusyAction(`delete:${id}`);
    setError(null);
    try {
      await api.deleteComparison(id, deleteJobs);
      const next = comparisons.filter((c) => c.comparison.id !== id);
      setComparisons(next);
      if (selectedId === id) {
        const fallback = next[0]?.comparison.id ?? null;
        setSelectedId(fallback);
        setSelectedDetail(next[0] ?? null);
      }
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to delete comparison");
    } finally {
      setBusyAction(null);
    }
  };

  const toggleInlineDiff = async (jobId: string) => {
    const nextOpen = !expandedDiffs[jobId];
    setExpandedDiffs((prev) => ({ ...prev, [jobId]: nextOpen }));
    if (!nextOpen) return;

    setDiffCache((prev) => ({
      ...prev,
      [jobId]: { ...prev[jobId], loading: true, error: undefined },
    }));
    try {
      const res = await api.gitDiff(jobId);
      setDiffCache((prev) => ({
        ...prev,
        [jobId]: { loading: false, diff: res.diff },
      }));
    } catch (err) {
      setDiffCache((prev) => ({
        ...prev,
        [jobId]: {
          loading: false,
          error: err instanceof Error ? err.message : "Failed to load diff",
        },
      }));
    }
  };

  return (
    <div className="flex min-h-0 flex-1 bg-zinc-950 text-zinc-100">
      {/* Left Sidebar: Comparison Runs */}
      <aside className="flex w-72 shrink-0 flex-col border-r border-zinc-800/90 bg-zinc-900/40">
        <div className="flex items-center justify-between border-b border-zinc-800/80 px-3.5 py-3">
          <div className="flex items-center gap-2">
            <Swords className="h-4 w-4 text-amber-400" />
            <h2 className="text-xs font-semibold uppercase tracking-wider text-zinc-200">
              Model Arena
            </h2>
          </div>
          {canCreate && (
            <button
              type="button"
              onClick={() => {
                setCreating(true);
                setError(null);
              }}
              className="inline-flex items-center gap-1 rounded-md bg-amber-500 px-2.5 py-1 text-xs font-semibold text-zinc-950 transition hover:bg-amber-400"
            >
              <Plus className="h-3.5 w-3.5" />
              <span>New</span>
            </button>
          )}
        </div>

        <div className="flex-1 overflow-y-auto p-2 space-y-1.5">
          {loading ? (
            <div className="flex items-center justify-center py-10 text-xs text-zinc-500">
              <Loader2 className="mr-2 h-4 w-4 animate-spin" />
              Loading runs…
            </div>
          ) : comparisons.length === 0 ? (
            <div className="rounded-lg border border-dashed border-zinc-800 p-4 text-center text-xs text-zinc-500">
              <Swords className="mx-auto mb-2 h-6 w-6 text-zinc-600" />
              <p className="font-medium text-zinc-300">No Arena runs yet</p>
              <p className="mt-1">
                Pit 2–4 models or agents against the same task in isolated worktrees and keep the
                best patch.
              </p>
            </div>
          ) : (
            comparisons.map((item) => {
              const isSelected = !creating && selectedId === item.comparison.id;
              const badge = overallBadge(item.overall_status);
              const winner = item.variants.find((v) => v.is_winner);
              return (
                <button
                  key={item.comparison.id}
                  type="button"
                  onClick={() => {
                    setCreating(false);
                    setSelectedId(item.comparison.id);
                    setSelectedDetail(item);
                    setExpandedDiffs({});
                  }}
                  className={`w-full rounded-lg border p-2.5 text-left transition ${
                    isSelected
                      ? "border-amber-500/50 bg-zinc-900 shadow-xs"
                      : "border-zinc-800/70 bg-zinc-950/50 hover:border-zinc-700 hover:bg-zinc-900/60"
                  }`}
                >
                  <div className="flex items-start justify-between gap-2">
                    <span className="line-clamp-1 text-xs font-semibold text-zinc-100">
                      {item.comparison.title}
                    </span>
                    <span className="shrink-0 text-[10px] text-zinc-500">
                      {formatRelativeTime(item.comparison.created_at)}
                    </span>
                  </div>
                  <div className="mt-1.5 flex flex-wrap items-center gap-1.5 text-[10px]">
                    <span className={`rounded border px-1.5 py-0.5 font-medium ${badge.cls}`}>
                      {badge.label}
                    </span>
                    <span className="rounded border border-zinc-800 bg-zinc-900 px-1.5 py-0.5 text-zinc-400">
                      {item.variants.length} variants
                    </span>
                  </div>
                  {winner && (
                    <div className="mt-1.5 flex items-center gap-1 text-[11px] text-emerald-300">
                      <Trophy className="h-3 w-3 shrink-0" />
                      <span className="truncate">{winner.variant_label}</span>
                    </div>
                  )}
                </button>
              );
            })
          )}
        </div>
      </aside>

      {/* Main Content Area */}
      <main className="flex min-w-0 flex-1 flex-col overflow-y-auto">
        {error && (
          <div className="mx-6 mt-4 flex items-center gap-2 rounded-lg border border-rose-500/40 bg-rose-500/10 px-3.5 py-2.5 text-xs text-rose-200">
            <AlertCircle className="h-4 w-4 shrink-0 text-rose-400" />
            <span className="flex-1">{error}</span>
            <button
              type="button"
              onClick={() => setError(null)}
              className="text-rose-300 hover:text-rose-100"
            >
              Dismiss
            </button>
          </div>
        )}

        {creating || (!selectedDetail && !loading) ? (
          /* New Arena Run Composer */
          <div className="mx-auto w-full max-w-4xl p-6">
            <div className="mb-5 flex flex-wrap items-center justify-between gap-3">
              <div>
                <h1 className="flex items-center gap-2 text-lg font-semibold text-zinc-100">
                  <Swords className="h-5 w-5 text-amber-400" />
                  Launch Parallel Best-of-N Arena Run
                </h1>
                <p className="mt-0.5 text-xs text-zinc-400">
                  Run 2–4 agents or models concurrently against the same repository and base branch
                  in separate isolated worktrees, compare diffs &amp; tests side-by-side, and promote
                  the winning branch.
                </p>
              </div>
              {comparisons.length > 0 && creating && (
                <button
                  type="button"
                  onClick={() => setCreating(false)}
                  className="rounded-md border border-zinc-800 bg-zinc-900 px-3 py-1.5 text-xs text-zinc-300 hover:border-zinc-700"
                >
                  Cancel
                </button>
              )}
            </div>

            <form onSubmit={handleLaunchComparison} className="space-y-5">
              <div className="rounded-xl border border-zinc-800/90 bg-zinc-900/50 p-4 space-y-4">
                <div>
                  <label className="mb-1 block text-xs font-medium text-zinc-300">
                    Task Prompt <span className="text-amber-400">*</span>
                  </label>
                  <textarea
                    rows={4}
                    required
                    value={prompt}
                    onChange={(e) => setPrompt(e.target.value)}
                    placeholder="Describe the feature, refactor, or bugfix every variant should solve independently…"
                    className="w-full rounded-lg border border-zinc-800 bg-zinc-950 px-3 py-2 text-sm text-zinc-100 placeholder-zinc-500 focus:border-amber-500/60 focus:outline-none"
                  />
                </div>

                <div className="grid grid-cols-1 gap-3 sm:grid-cols-3">
                  <div>
                    <label className="mb-1 block text-xs font-medium text-zinc-400">
                      Comparison Title (optional)
                    </label>
                    <input
                      type="text"
                      value={title}
                      onChange={(e) => setTitle(e.target.value)}
                      placeholder="Auto-derived from prompt"
                      className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 text-xs text-zinc-100 placeholder-zinc-500 focus:border-amber-500/60 focus:outline-none"
                    />
                  </div>
                  <div>
                    <label className="mb-1 block text-xs font-medium text-zinc-400">
                      {projects.length > 0 ? "Project / Repository" : "Repository Path / URL"}
                    </label>
                    {projects.length > 0 && (
                      <select
                        value={projectId}
                        onChange={(e) => {
                          const pid = e.target.value;
                          setProjectId(pid);
                          const proj = projects.find((p) => p.id === pid);
                          if (proj) {
                            setRepoPath(proj.workspace_path);
                            if (proj.default_branch) setBaseBranch(proj.default_branch);
                          }
                        }}
                        className="mb-1.5 w-full rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 text-xs text-zinc-100 focus:border-amber-500/60 focus:outline-none"
                      >
                        <option value="">Standalone Repository</option>
                        {projects.map((p) => (
                          <option key={p.id} value={p.id}>
                            Project: {p.name}
                          </option>
                        ))}
                      </select>
                    )}
                    {!projectId && (
                      <>
                    <input
                      type="text"
                      list="arena-repo-options"
                      value={repoPath}
                      onChange={(e) => {
                        setRepoPathTouched(true);
                        setRepoPath(e.target.value);
                      }}
                      placeholder={serverInfo?.default_repo_path ?? "/path/to/repo"}
                      className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 font-mono text-xs text-zinc-100 placeholder-zinc-500 focus:border-amber-500/60 focus:outline-none"
                    />
                    <datalist id="arena-repo-options">
                      {repos.map((r) => (
                        <option key={r.path} value={r.path}>
                          {r.name}
                        </option>
                      ))}
                    </datalist>
                      </>
                    )}
                  </div>
                  <div>
                    <label className="mb-1 block text-xs font-medium text-zinc-400">
                      Base Branch (optional)
                    </label>
                    <input
                      type="text"
                      value={baseBranch}
                      onChange={(e) => setBaseBranch(e.target.value)}
                      placeholder="HEAD / main"
                      className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 font-mono text-xs text-zinc-100 placeholder-zinc-500 focus:border-amber-500/60 focus:outline-none"
                    />
                  </div>
                </div>

                <div className="grid grid-cols-2 gap-3 sm:grid-cols-5">
                  <div>
                    <label className="mb-1 block text-xs font-medium text-zinc-400">
                      Max Turns
                    </label>
                    <input
                      type="number"
                      min={1}
                      value={maxTurns}
                      onChange={(e) => setMaxTurns(e.target.value)}
                      placeholder="Default"
                      className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 text-xs text-zinc-100 placeholder-zinc-500 focus:border-amber-500/60 focus:outline-none"
                    />
                  </div>
                  <div>
                    <label className="mb-1 block text-xs font-medium text-zinc-400">
                      Max Cost (USD)
                    </label>
                    <input
                      type="number"
                      min={0.01}
                      step={0.05}
                      value={maxCostUsd}
                      onChange={(e) => setMaxCostUsd(e.target.value)}
                      placeholder="Default"
                      className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 text-xs text-zinc-100 placeholder-zinc-500 focus:border-amber-500/60 focus:outline-none"
                    />
                  </div>
                  <div>
                    <label
                      className="mb-1 block text-xs font-medium text-zinc-400"
                      title="Per-turn reasoning/thinking token cap sent to vLLM / Anthropic / Claude Code"
                    >
                      Thinking Tokens
                    </label>
                    <input
                      type="number"
                      min={1}
                      step={256}
                      value={thinkingTokenBudget}
                      onChange={(e) => setThinkingTokenBudget(e.target.value)}
                      placeholder="Uncapped"
                      className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 text-xs text-zinc-100 placeholder-zinc-500 focus:border-amber-500/60 focus:outline-none"
                    />
                  </div>
                  <div>
                    <label className="mb-1 block text-xs font-medium text-zinc-400">
                      Visibility
                    </label>
                    <select
                      value={visibility}
                      onChange={(e) => setVisibility(e.target.value as JobVisibility)}
                      className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 text-xs text-zinc-100 focus:border-amber-500/60 focus:outline-none"
                    >
                      <option value="shared">Shared (Team)</option>
                      <option value="private">Private (Only Me)</option>
                    </select>
                  </div>
                  <div className="flex items-end pb-1">
                    <label className="inline-flex cursor-pointer items-center gap-2 text-xs text-zinc-300">
                      <input
                        type="checkbox"
                        checked={requireApproval}
                        onChange={(e) => setRequireApproval(e.target.checked)}
                        className="rounded border-zinc-700 bg-zinc-950 text-amber-500 focus:ring-amber-500"
                      />
                      Require Tool Approval
                    </label>
                  </div>
                </div>
              </div>

              {/* Variants Builder */}
              <div className="rounded-xl border border-zinc-800/90 bg-zinc-900/50 p-4 space-y-3">
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <div>
                    <h3 className="text-xs font-semibold uppercase tracking-wider text-zinc-200">
                      Competing Variants ({variants.length} / 4)
                    </h3>
                    <p className="text-[11px] text-zinc-500">
                      Each variant gets its own isolated git worktree/container and executes in
                      parallel.
                    </p>
                  </div>
                  <div className="flex flex-wrap items-center gap-1.5">
                    <button
                      type="button"
                      onClick={() => applyPreset("native-models")}
                      className="rounded border border-zinc-800 bg-zinc-950 px-2 py-1 text-[11px] text-zinc-300 hover:border-zinc-700"
                    >
                      2× Native Models
                    </button>
                    <button
                      type="button"
                      onClick={() => applyPreset("native-vs-cli")}
                      className="rounded border border-zinc-800 bg-zinc-950 px-2 py-1 text-[11px] text-zinc-300 hover:border-zinc-700"
                    >
                      Native vs CLI
                    </button>
                    <button
                      type="button"
                      onClick={() => applyPreset("three-way")}
                      className="rounded border border-zinc-800 bg-zinc-950 px-2 py-1 text-[11px] text-zinc-300 hover:border-zinc-700"
                    >
                      3-Way Bake-Off
                    </button>
                    {variants.length < 4 && (
                      <button
                        type="button"
                        onClick={handleAddVariant}
                        className="inline-flex items-center gap-1 rounded border border-amber-500/40 bg-amber-500/10 px-2 py-1 text-[11px] font-medium text-amber-300 hover:bg-amber-500/20"
                      >
                        <Plus className="h-3 w-3" />
                        Add Variant
                      </button>
                    )}
                  </div>
                </div>

                <datalist id="arena-model-options">
                  {models.map((m) => (
                    <option key={m.qualified_id} value={m.qualified_id}>
                      {m.provider_name} — {m.id}
                    </option>
                  ))}
                </datalist>

                <div className="grid grid-cols-1 gap-3 md:grid-cols-2">
                  {variants.map((v, idx) => (
                    <div
                      key={v.key}
                      className="rounded-lg border border-zinc-800 bg-zinc-950/80 p-3 space-y-2.5"
                    >
                      <div className="flex items-center justify-between">
                        <span className="text-xs font-semibold text-amber-300">
                          Variant #{idx + 1}
                        </span>
                        {variants.length > 2 && (
                          <button
                            type="button"
                            onClick={() => handleRemoveVariant(v.key)}
                            className="rounded p-1 text-zinc-500 hover:bg-zinc-900 hover:text-rose-400"
                            title="Remove variant"
                          >
                            <Trash2 className="h-3.5 w-3.5" />
                          </button>
                        )}
                      </div>

                      <div className="space-y-2">
                        <div>
                          <label className="mb-1 block text-[11px] text-zinc-400">
                            Agent / Runtime Plugin
                          </label>
                          <select
                            value={v.selection}
                            onChange={(e) =>
                              setVariants((prev) =>
                                prev.map((item) =>
                                  item.key === v.key
                                    ? { ...item, selection: e.target.value }
                                    : item
                                )
                              )
                            }
                            className="w-full rounded-md border border-zinc-800 bg-zinc-900 px-2.5 py-1.5 text-xs text-zinc-100 focus:border-amber-500/60 focus:outline-none"
                          >
                            {selectableAgents.map((opt) => (
                              <option key={opt.value} value={opt.value}>
                                {opt.label}
                                {!opt.available ? " (unavailable)" : ""}
                              </option>
                            ))}
                          </select>
                        </div>

                        <div className="grid grid-cols-2 gap-2">
                          <div>
                            <label className="mb-1 block text-[11px] text-zinc-400">
                              Model (optional)
                            </label>
                            <input
                              type="text"
                              list="arena-model-options"
                              value={v.model}
                              onChange={(e) =>
                                setVariants((prev) =>
                                  prev.map((item) =>
                                    item.key === v.key ? { ...item, model: e.target.value } : item
                                  )
                                )
                              }
                              placeholder="provider/model or default"
                              className="w-full rounded-md border border-zinc-800 bg-zinc-900 px-2 py-1.5 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-amber-500/60 focus:outline-none"
                            />
                          </div>
                          <div>
                            <label className="mb-1 block text-[11px] text-zinc-400">
                              Display Label
                            </label>
                            <input
                              type="text"
                              value={v.label}
                              onChange={(e) =>
                                setVariants((prev) =>
                                  prev.map((item) =>
                                    item.key === v.key ? { ...item, label: e.target.value } : item
                                  )
                                )
                              }
                              placeholder="Auto from model/agent"
                              className="w-full rounded-md border border-zinc-800 bg-zinc-900 px-2 py-1.5 text-xs text-zinc-100 placeholder-zinc-600 focus:border-amber-500/60 focus:outline-none"
                            />
                          </div>
                        </div>
                      </div>
                    </div>
                  ))}
                </div>
              </div>

              <div className="flex items-center justify-end gap-2">
                <button
                  type="submit"
                  disabled={submitting || !canCreate}
                  className="inline-flex items-center gap-2 rounded-lg bg-amber-500 px-4 py-2 text-xs font-semibold text-zinc-950 transition hover:bg-amber-400 disabled:opacity-50"
                >
                  {submitting ? (
                    <Loader2 className="h-4 w-4 animate-spin" />
                  ) : (
                    <Swords className="h-4 w-4" />
                  )}
                  <span>
                    {submitting
                      ? "Launching Variants…"
                      : `Launch ${variants.length} Parallel Variants`}
                  </span>
                </button>
              </div>
            </form>
          </div>
        ) : selectedDetail ? (
          /* Side-by-Side Comparison View */
          <div className="flex flex-1 flex-col p-6 space-y-5">
            {/* Header */}
            <div className="flex flex-wrap items-start justify-between gap-4 border-b border-zinc-800/80 pb-4">
              <div className="min-w-0 flex-1 space-y-1.5">
                <div className="flex flex-wrap items-center gap-2">
                  <h1 className="text-lg font-semibold text-zinc-100">
                    {selectedDetail.comparison.title}
                  </h1>
                  <span
                    className={`rounded border px-2 py-0.5 text-[11px] font-medium ${
                      overallBadge(selectedDetail.overall_status).cls
                    }`}
                  >
                    {overallBadge(selectedDetail.overall_status).label}
                  </span>
                </div>
                <div className="flex flex-wrap items-center gap-3 font-mono text-[11px] text-zinc-400">
                  <span>{selectedDetail.comparison.repo_path}</span>
                  {selectedDetail.comparison.base_branch && (
                    <span className="inline-flex items-center gap-1 text-zinc-300">
                      <GitBranch className="h-3 w-3 text-amber-400" />
                      {selectedDetail.comparison.base_branch}
                    </span>
                  )}
                  <span>{formatRelativeTime(selectedDetail.comparison.created_at)}</span>
                </div>
                <div className="pt-1">
                  <button
                    type="button"
                    onClick={() => setPromptExpanded((v) => !v)}
                    className="inline-flex items-center gap-1 text-xs text-zinc-400 hover:text-zinc-200"
                  >
                    {promptExpanded ? (
                      <ChevronUp className="h-3.5 w-3.5" />
                    ) : (
                      <ChevronDown className="h-3.5 w-3.5" />
                    )}
                    <span className={promptExpanded ? "" : "line-clamp-1 max-w-2xl text-left"}>
                      {selectedDetail.comparison.prompt}
                    </span>
                  </button>
                </div>
              </div>

              <div className="flex flex-wrap items-center gap-2">
                <label className="inline-flex cursor-pointer items-center gap-1.5 rounded-md border border-zinc-800 bg-zinc-900/70 px-2.5 py-1.5 text-xs text-zinc-300">
                  <input
                    type="checkbox"
                    checked={cleanupLosers}
                    onChange={(e) => setCleanupLosers(e.target.checked)}
                    className="rounded border-zinc-700 bg-zinc-950 text-amber-500"
                  />
                  <span>Clean up losing worktrees on promote</span>
                </label>

                <button
                  type="button"
                  onClick={() => refreshSelected(selectedDetail.comparison.id)}
                  className="inline-flex items-center gap-1.5 rounded-md border border-zinc-800 bg-zinc-900 px-2.5 py-1.5 text-xs text-zinc-300 hover:border-zinc-700"
                  title="Refresh variant telemetry & diff stats"
                >
                  <RefreshCw className={`h-3.5 w-3.5 ${hasActiveVariant ? "animate-spin" : ""}`} />
                  <span>Refresh</span>
                </button>

                <button
                  type="button"
                  disabled={busyAction === `delete:${selectedDetail.comparison.id}`}
                  onClick={() => {
                    if (
                      window.confirm(
                        "Delete this Arena comparison record? (Linked jobs will remain in your Jobs list.)"
                      )
                    ) {
                      handleDeleteComparison(selectedDetail.comparison.id, false);
                    }
                  }}
                  className="inline-flex items-center gap-1 rounded-md border border-zinc-800 bg-zinc-900 px-2.5 py-1.5 text-xs text-zinc-400 hover:border-rose-500/40 hover:text-rose-300"
                  title="Delete comparison record"
                >
                  <Trash2 className="h-3.5 w-3.5" />
                </button>
              </div>
            </div>

            {/* Side-by-Side Variant Cards */}
            <div className="grid grid-cols-1 gap-4 xl:grid-cols-2">
              {selectedDetail.variants.map((variant) => {
                const active = isJobActive(variant.job.status);
                const diffState = diffCache[variant.job.id];
                const diffOpen = !!expandedDiffs[variant.job.id];
                const commandsPassed = Math.max(0, variant.commands_total - variant.commands_failed);

                return (
                  <div
                    key={variant.job.id}
                    className={`flex flex-col rounded-xl border p-4 transition ${
                      variant.is_winner
                        ? "border-emerald-500/60 bg-emerald-950/15 shadow-md shadow-emerald-950/20"
                        : "border-zinc-800/90 bg-zinc-900/40"
                    }`}
                  >
                    {/* Card Header */}
                    <div className="flex flex-wrap items-start justify-between gap-2">
                      <div className="min-w-0 space-y-1">
                        <div className="flex flex-wrap items-center gap-2">
                          {variant.is_winner && (
                            <span className="inline-flex items-center gap-1 rounded-full border border-emerald-500/50 bg-emerald-500/20 px-2 py-0.5 text-[11px] font-semibold text-emerald-300">
                              <Trophy className="h-3 w-3" />
                              Winner
                            </span>
                          )}
                          <h3 className="truncate text-sm font-semibold text-zinc-100">
                            {variant.variant_label}
                          </h3>
                        </div>
                        <div className="flex flex-wrap items-center gap-1.5 text-[11px] text-zinc-400">
                          <span className="inline-flex items-center gap-1 rounded border border-zinc-800 bg-zinc-950 px-1.5 py-0.5 font-mono">
                            <Cpu className="h-3 w-3 text-amber-400" />
                            {variant.job.runtime_plugin_id ?? variant.job.agent}
                          </span>
                          {variant.job.model && (
                            <span className="rounded border border-zinc-800 bg-zinc-950 px-1.5 py-0.5 font-mono text-zinc-300">
                              {variant.job.model}
                            </span>
                          )}
                          {variant.job.worktree_branch && (
                            <span className="inline-flex items-center gap-1 rounded border border-zinc-800 bg-zinc-950 px-1.5 py-0.5 font-mono text-zinc-400">
                              <GitBranch className="h-3 w-3" />
                              {variant.job.worktree_branch}
                            </span>
                          )}
                        </div>
                      </div>

                      <span
                        className={`inline-flex items-center gap-1 rounded-full border px-2 py-0.5 text-[11px] font-medium capitalize ${statusPillClasses(
                          variant.job.status
                        )}`}
                      >
                        {active && <Loader2 className="h-3 w-3 animate-spin" />}
                        {variant.job.status === "succeeded" && (
                          <CheckCircle2 className="h-3 w-3" />
                        )}
                        {variant.job.status === "failed" && <XCircle className="h-3 w-3" />}
                        {variant.job.status.replace(/_/g, " ")}
                      </span>
                    </div>

                    {variant.job.error_message && (
                      <div className="mt-2.5 rounded-md border border-rose-500/30 bg-rose-500/10 px-2.5 py-1.5 text-[11px] text-rose-200">
                        {variant.job.error_message}
                      </div>
                    )}

                    {/* Telemetry & Diff Metrics Grid */}
                    <div className="mt-3.5 grid grid-cols-2 gap-2 sm:grid-cols-4">
                      <div className="rounded-lg border border-zinc-800/80 bg-zinc-950/70 p-2">
                        <div className="flex items-center gap-1 text-[10px] uppercase tracking-wider text-zinc-500">
                          <FileCode2 className="h-3 w-3" />
                          Diff
                        </div>
                        <div className="mt-1 font-mono text-xs font-semibold">
                          <span className="text-emerald-400">+{variant.added_lines}</span>{" "}
                          <span className="text-rose-400">-{variant.removed_lines}</span>
                        </div>
                        <div className="text-[10px] text-zinc-500">
                          {variant.files_changed} file{variant.files_changed === 1 ? "" : "s"}
                        </div>
                      </div>

                      <div className="rounded-lg border border-zinc-800/80 bg-zinc-950/70 p-2">
                        <div className="flex items-center gap-1 text-[10px] uppercase tracking-wider text-zinc-500">
                          <Terminal className="h-3 w-3" />
                          Commands
                        </div>
                        <div className="mt-1 font-mono text-xs font-semibold">
                          {variant.commands_total === 0 ? (
                            <span className="text-zinc-400">0 ran</span>
                          ) : variant.commands_failed === 0 ? (
                            <span className="text-emerald-400">
                              {commandsPassed}/{variant.commands_total} ok
                            </span>
                          ) : (
                            <span className="text-rose-400">
                              {variant.commands_failed} failed / {variant.commands_total}
                            </span>
                          )}
                        </div>
                        <div className="text-[10px] text-zinc-500">
                          {variant.last_command_exit_code != null
                            ? `last exit ${variant.last_command_exit_code}`
                            : variant.job.exit_code != null
                            ? `job exit ${variant.job.exit_code}`
                            : "—"}
                        </div>
                      </div>

                      <div className="rounded-lg border border-zinc-800/80 bg-zinc-950/70 p-2">
                        <div className="flex items-center gap-1 text-[10px] uppercase tracking-wider text-zinc-500">
                          <Clock className="h-3 w-3" />
                          Time
                        </div>
                        <div className="mt-1 font-mono text-xs font-semibold text-zinc-200">
                          {formatDuration(variant.duration_secs)}
                        </div>
                        <div className="text-[10px] text-zinc-500">
                          {variant.job.turns} turn{variant.job.turns === 1 ? "" : "s"}
                        </div>
                      </div>

                      <div className="rounded-lg border border-zinc-800/80 bg-zinc-950/70 p-2">
                        <div className="flex items-center gap-1 text-[10px] uppercase tracking-wider text-zinc-500">
                          <Coins className="h-3 w-3" />
                          Cost
                        </div>
                        <div className="mt-1 font-mono text-xs font-semibold text-zinc-200">
                          {variant.job.estimated_cost_usd != null
                            ? `$${variant.job.estimated_cost_usd.toFixed(4)}`
                            : "—"}
                        </div>
                        <div className="text-[10px] text-zinc-500">
                          {formatTokens(variant.job.input_tokens, variant.job.output_tokens)} tok
                        </div>
                      </div>
                    </div>

                    {/* Changed Files Chips */}
                    {variant.diff_files.length > 0 && (
                      <div className="mt-3 flex flex-wrap gap-1">
                        {variant.diff_files.slice(0, 6).map((file) => (
                          <span
                            key={file}
                            className="max-w-full truncate rounded border border-zinc-800 bg-zinc-950 px-1.5 py-0.5 font-mono text-[10px] text-zinc-300"
                          >
                            {file}
                          </span>
                        ))}
                        {variant.diff_files.length > 6 && (
                          <span className="rounded border border-zinc-800 bg-zinc-950 px-1.5 py-0.5 text-[10px] text-zinc-500">
                            +{variant.diff_files.length - 6} more
                          </span>
                        )}
                      </div>
                    )}

                    {/* Expandable Inline Diff Preview */}
                    {diffOpen && (
                      <div className="mt-3">
                        {diffState?.loading ? (
                          <div className="flex items-center gap-2 rounded-md border border-zinc-800 bg-zinc-950 px-3 py-4 text-xs text-zinc-400">
                            <Loader2 className="h-3.5 w-3.5 animate-spin" />
                            Loading patch diff…
                          </div>
                        ) : diffState?.error ? (
                          <div className="rounded-md border border-rose-500/30 bg-rose-500/10 px-3 py-2 text-xs text-rose-200">
                            {diffState.error}
                          </div>
                        ) : (
                          <DiffPreviewBlock diff={diffState?.diff ?? ""} />
                        )}
                      </div>
                    )}

                    {/* Footer Actions */}
                    <div className="mt-4 flex flex-wrap items-center justify-between gap-2 border-t border-zinc-800/80 pt-3">
                      <div className="flex flex-wrap items-center gap-1.5">
                        <button
                          type="button"
                          onClick={() => toggleInlineDiff(variant.job.id)}
                          className="inline-flex items-center gap-1 rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 text-xs text-zinc-300 hover:border-zinc-700 hover:text-zinc-100"
                        >
                          <GitCompare className="h-3.5 w-3.5 text-amber-400" />
                          <span>{diffOpen ? "Hide Diff" : "Preview Diff"}</span>
                        </button>
                        <button
                          type="button"
                          onClick={() => onOpenJob(variant.job.id)}
                          className="inline-flex items-center gap-1 rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 text-xs text-zinc-300 hover:border-zinc-700 hover:text-zinc-100"
                        >
                          <ExternalLink className="h-3.5 w-3.5" />
                          <span>Open in IDE</span>
                        </button>
                        <button
                          type="button"
                          onClick={() => onOpenJob(variant.job.id, "diff")}
                          className="inline-flex items-center gap-1 rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 text-xs text-zinc-300 hover:border-zinc-700 hover:text-zinc-100"
                        >
                          <span>Full Diff</span>
                        </button>
                      </div>

                      <button
                        type="button"
                        disabled={
                          variant.is_winner ||
                          busyAction === `promote:${variant.job.id}`
                        }
                        onClick={() => handlePromoteWinner(variant)}
                        className={`inline-flex items-center gap-1.5 rounded-md px-3 py-1.5 text-xs font-semibold transition ${
                          variant.is_winner
                            ? "border border-emerald-500/40 bg-emerald-500/15 text-emerald-300 cursor-default"
                            : "bg-emerald-500 text-zinc-950 hover:bg-emerald-400 disabled:opacity-50"
                        }`}
                      >
                        {busyAction === `promote:${variant.job.id}` ? (
                          <Loader2 className="h-3.5 w-3.5 animate-spin" />
                        ) : (
                          <Trophy className="h-3.5 w-3.5" />
                        )}
                        <span>{variant.is_winner ? "Promoted Winner" : "Keep Winner"}</span>
                      </button>
                    </div>
                  </div>
                );
              })}
            </div>
          </div>
        ) : null}
      </main>
    </div>
  );
}
