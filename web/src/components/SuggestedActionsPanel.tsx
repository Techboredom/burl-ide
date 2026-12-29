import { useEffect, useMemo, useState } from "react";
import {
  ArrowUpRight,
  BookmarkPlus,
  Check,
  ChevronDown,
  ChevronRight,
  FolderKanban,
  Loader2,
  Play,
  SlidersHorizontal,
  Sparkles,
  Square,
  CheckSquare,
} from "lucide-react";
import { api } from "../api";
import type {
  AgentKind,
  CreateJobRequest,
  Job,
  JobEvent,
  JobVisibility,
  ProjectSummary,
} from "../types";
import {
  extractSuggestedActions,
  type SuggestedAction,
} from "../utils/suggestedActions";

export interface SuggestedJobDraft {
  title: string;
  prompt: string;
  projectId: string | null;
  repoPath: string;
  baseBranch: string | null;
  agent: AgentKind;
  runtimePluginId: string | null;
  model: string | null;
  requireApproval: boolean;
  visibility: JobVisibility;
  /** Carried over when re-running a failed/edited job (max turns). */
  maxTurns?: number | null;
  /** Carried over when re-running a failed/edited job (max USD). */
  maxCostUsd?: number | null;
  /** Carried over when re-running a failed/edited job (per-turn thinking token budget). */
  thinkingTokenBudget?: number | null;
  /** Carried over when re-running a failed/edited job (Native orchestrator model). */
  orchestratorModel?: string | null;
  /** Carried over when re-running a failed/edited job (orchestrator thinking token budget). */
  orchestratorThinkingTokenBudget?: number | null;
  /** Carried over when re-running a failed/edited job (Native custom system prompt). */
  systemPrompt?: string | null;
  /** Carried over when re-running a failed/edited job (replace vs append system prompt). */
  systemPromptReplace?: boolean;
  /** Carried over when re-running a failed/edited job (runner tags). */
  runnerTags?: string[] | null;
  /** Carried over when re-running a failed/edited job (queue name). */
  queueName?: string | null;
  /** Carried over when re-running a failed/edited job linked to a project task. */
  taskId?: string | null;
  /** Carried over when re-running a failed/edited custom-shell/ACP/binary-override job. */
  commandOverride?: string | null;
  /** Carried over when re-running a job with Auto-Create Jobs enabled. */
  autoSpawnJobs?: boolean;
  autoSpawnMaxDepth?: number | null;
  autoSpawnMaxChildren?: number | null;
}

interface Props {
  job: Job;
  events: JobEvent[];
  projects: ProjectSummary[];
  canCreateJobs: boolean;
  onJobSpawned: (newJob: Job, projectId: string | null) => void;
  onTasksChanged: () => void;
  onOpenJob: (jobId: string) => void;
  onCustomizeDraft: (draft: SuggestedJobDraft) => void;
}

const PRIORITY_STYLES: Record<SuggestedAction["priority"], string> = {
  urgent: "border-rose-500/60 bg-rose-950/70 text-rose-200",
  high: "border-amber-500/60 bg-amber-950/70 text-amber-200",
  medium: "border-zinc-600 bg-zinc-900/80 text-zinc-300",
  low: "border-zinc-700 bg-zinc-900/70 text-zinc-400",
};

export function SuggestedActionsPanel({
  job,
  events,
  projects,
  canCreateJobs,
  onJobSpawned,
  onTasksChanged,
  onOpenJob,
  onCustomizeDraft,
}: Props) {
  const actions = useMemo(() => extractSuggestedActions(events, job), [events, job]);

  // Default to the parent job's project, or a project matching its repo_path if standalone.
  const defaultProjectId = useMemo(() => {
    if (job.project_id && projects.some((p) => p.id === job.project_id)) {
      return job.project_id;
    }
    const matching = projects.find(
      (p) => p.workspace_path === job.repo_path || job.repo_path.startsWith(`${p.workspace_path}/`)
    );
    return matching?.id ?? "";
  }, [job.project_id, job.repo_path, projects]);

  const [collapsed, setCollapsed] = useState(false);
  const [targetProjectId, setTargetProjectId] = useState<string>(defaultProjectId);
  const [trackAsTask, setTrackAsTask] = useState<boolean>(true);
  const [selectedIds, setSelectedIds] = useState<Set<string>>(() => new Set());
  const [expandedIds, setExpandedIds] = useState<Set<string>>(() => new Set());
  const [busyIds, setBusyIds] = useState<Set<string>>(() => new Set());
  const [batchBusy, setBatchBusy] = useState(false);
  const [spawnedJobs, setSpawnedJobs] = useState<Record<string, Job>>({});
  const [savedTasks, setSavedTasks] = useState<Record<string, string>>({});
  const [error, setError] = useState<string | null>(null);

  // Reset per-job UI state when switching jobs
  useEffect(() => {
    setTargetProjectId(defaultProjectId);
    setSelectedIds(new Set());
    setExpandedIds(new Set());
    setBusyIds(new Set());
    setSpawnedJobs({});
    setSavedTasks({});
    setError(null);
    setCollapsed(false);
  }, [job.id, defaultProjectId]);

  if (actions.length === 0 || !canCreateJobs) {
    return null;
  }

  const selectedProject = projects.find((p) => p.id === targetProjectId) ?? null;

  const toggleSelect = (id: string) => {
    setSelectedIds((prev) => {
      const next = new Set(prev);
      if (next.has(id)) next.delete(id);
      else next.add(id);
      return next;
    });
  };

  const toggleExpand = (id: string) => {
    setExpandedIds((prev) => {
      const next = new Set(prev);
      if (next.has(id)) next.delete(id);
      else next.add(id);
      return next;
    });
  };

  const unspawnedActions = actions.filter((a) => !spawnedJobs[a.id]);
  const unsavedTaskActions = actions.filter((a) => !savedTasks[a.id] && !spawnedJobs[a.id]);
  const allUnspawnedSelected =
    unspawnedActions.length > 0 && unspawnedActions.every((a) => selectedIds.has(a.id));

  const toggleSelectAll = () => {
    if (allUnspawnedSelected) {
      setSelectedIds(new Set());
    } else {
      setSelectedIds(new Set(unspawnedActions.map((a) => a.id)));
    }
  };

  const buildDraft = (action: SuggestedAction): SuggestedJobDraft => {
    const repoPath = selectedProject ? selectedProject.workspace_path : job.repo_path;
    const baseBranch = selectedProject?.default_branch ?? job.base_branch ?? null;
    return {
      title: action.title,
      prompt: action.prompt,
      projectId: selectedProject ? selectedProject.id : null,
      repoPath,
      baseBranch,
      agent: job.agent,
      runtimePluginId: job.runtime_plugin_id ?? null,
      model: job.model ?? null,
      requireApproval: job.require_approval,
      visibility: job.visibility ?? "shared",
      thinkingTokenBudget: job.thinking_token_budget ?? null,
      orchestratorModel: job.orchestrator_model ?? null,
      orchestratorThinkingTokenBudget: job.orchestrator_thinking_token_budget ?? null,
      systemPrompt: job.system_prompt ?? null,
      systemPromptReplace: job.system_prompt_replace ?? false,
    };
  };

  const runActionAsJob = async (action: SuggestedAction): Promise<Job | null> => {
    setError(null);
    setBusyIds((prev) => new Set(prev).add(action.id));
    try {
      const draft = buildDraft(action);
      let createdJob: Job;

      if (selectedProject && trackAsTask) {
        let taskId = savedTasks[action.id];
        if (!taskId) {
          const task = await api.createProjectTask(selectedProject.id, {
            title: action.title,
            description: action.description,
            priority: action.priority,
            labels: ["suggested-action"],
            default_agent: draft.agent,
            default_model: draft.model ?? undefined,
            base_branch: draft.baseBranch ?? undefined,
          });
          taskId = task.id;
          setSavedTasks((prev) => ({ ...prev, [action.id]: task.id }));
        }
        const res = await api.launchProjectTaskJob(selectedProject.id, taskId, {
          agent: draft.agent,
          runtime_plugin_id: draft.runtimePluginId ?? undefined,
          model: draft.model ?? undefined,
          prompt: draft.prompt,
          base_branch: draft.baseBranch ?? undefined,
          require_approval: draft.requireApproval,
          thinking_token_budget: draft.thinkingTokenBudget ?? undefined,
          orchestrator_model: draft.orchestratorModel ?? undefined,
          orchestrator_thinking_token_budget: draft.orchestratorThinkingTokenBudget ?? undefined,
          visibility: draft.visibility,
        });
        createdJob = res.job;
        onTasksChanged();
      } else {
        const req: CreateJobRequest = {
          title: draft.title,
          prompt: draft.prompt,
          agent: draft.agent,
          runtime_plugin_id: draft.runtimePluginId ?? undefined,
          model: draft.model ?? undefined,
          repo_path: draft.repoPath,
          base_branch: draft.baseBranch ?? undefined,
          project_id: selectedProject ? selectedProject.id : undefined,
          require_approval: draft.requireApproval,
          thinking_token_budget: draft.thinkingTokenBudget ?? undefined,
          orchestrator_model: draft.orchestratorModel ?? undefined,
          orchestrator_thinking_token_budget: draft.orchestratorThinkingTokenBudget ?? undefined,
          visibility: draft.visibility,
        };
        createdJob = await api.createJob(req);
      }

      setSpawnedJobs((prev) => ({ ...prev, [action.id]: createdJob }));
      setSelectedIds((prev) => {
        const next = new Set(prev);
        next.delete(action.id);
        return next;
      });
      onJobSpawned(createdJob, selectedProject ? selectedProject.id : null);
      return createdJob;
    } catch (err) {
      setError(err instanceof Error ? err.message : `Failed to start job for "${action.title}"`);
      return null;
    } finally {
      setBusyIds((prev) => {
        const next = new Set(prev);
        next.delete(action.id);
        return next;
      });
    }
  };

  const saveActionAsTask = async (action: SuggestedAction): Promise<boolean> => {
    if (!selectedProject) return false;
    setError(null);
    setBusyIds((prev) => new Set(prev).add(action.id));
    try {
      const draft = buildDraft(action);
      const task = await api.createProjectTask(selectedProject.id, {
        title: action.title,
        description: action.description,
        priority: action.priority,
        labels: ["suggested-action"],
        default_agent: draft.agent,
        default_model: draft.model ?? undefined,
        base_branch: draft.baseBranch ?? undefined,
      });
      setSavedTasks((prev) => ({ ...prev, [action.id]: task.id }));
      onTasksChanged();
      return true;
    } catch (err) {
      setError(err instanceof Error ? err.message : `Failed to save task "${action.title}"`);
      return false;
    } finally {
      setBusyIds((prev) => {
        const next = new Set(prev);
        next.delete(action.id);
        return next;
      });
    }
  };

  const selectedActions = actions.filter((a) => selectedIds.has(a.id));

  const handleBatchRun = async () => {
    if (selectedActions.length === 0) return;
    setBatchBusy(true);
    setError(null);
    try {
      for (const action of selectedActions) {
        if (!spawnedJobs[action.id]) {
          await runActionAsJob(action);
        }
      }
    } finally {
      setBatchBusy(false);
    }
  };

  const handleBatchSaveTasks = async () => {
    if (!selectedProject || selectedActions.length === 0) return;
    setBatchBusy(true);
    setError(null);
    try {
      for (const action of selectedActions) {
        if (!savedTasks[action.id]) {
          const ok = await saveActionAsTask(action);
          if (!ok) break;
        }
      }
      setSelectedIds(new Set());
    } finally {
      setBatchBusy(false);
    }
  };

  const handleAddAllTasks = async () => {
    if (!selectedProject || unsavedTaskActions.length === 0) return;
    setBatchBusy(true);
    setError(null);
    try {
      for (const action of unsavedTaskActions) {
        if (!savedTasks[action.id] && !spawnedJobs[action.id]) {
          const ok = await saveActionAsTask(action);
          if (!ok) break;
        }
      }
    } finally {
      setBatchBusy(false);
    }
  };

  return (
    <div className="border-t-2 border-amber-500/50 bg-gradient-to-b from-amber-950/40 via-amber-950/25 to-zinc-900/90 shadow-[0_-10px_30px_-15px_rgba(245,158,11,0.35)]">
      {/* Header Bar */}
      <div className="flex flex-wrap items-center justify-between gap-2 border-b border-amber-500/20 bg-gradient-to-r from-amber-500/15 via-amber-500/5 to-transparent px-4 py-2.5">
        <button
          type="button"
          onClick={() => setCollapsed((v) => !v)}
          className="inline-flex items-center gap-2 rounded-md px-1.5 py-1 text-sm font-bold uppercase tracking-wide text-amber-200 hover:bg-amber-500/10 hover:text-amber-100"
        >
          {collapsed ? (
            <ChevronRight className="h-4 w-4" />
          ) : (
            <ChevronDown className="h-4 w-4" />
          )}
          <Sparkles className="h-4 w-4 text-amber-400" />
          <span>Suggested Actions</span>
          <span className="rounded-full border border-amber-500/50 bg-amber-500 px-2 py-0.5 text-[11px] font-bold text-zinc-950">
            {actions.length}
          </span>
        </button>

        <div className="flex flex-wrap items-center gap-2 text-[11px]">
          {/* Project attachment selector */}
          <label className="inline-flex items-center gap-1.5 text-zinc-400">
            <FolderKanban className="h-3.5 w-3.5 text-indigo-400" />
            <span className="hidden sm:inline">Project:</span>
            <select
              value={targetProjectId}
              onChange={(e) => setTargetProjectId(e.target.value)}
              className="max-w-[170px] rounded-md border border-zinc-700/90 bg-zinc-950 px-2 py-1 text-[11px] text-zinc-100 focus:border-indigo-500 focus:outline-none"
              title="Attach spawned jobs and tasks to a project"
            >
              <option value="">Standalone (no project)</option>
              {projects.map((p) => (
                <option key={p.id} value={p.id}>
                  {p.name}
                </option>
              ))}
            </select>
          </label>

          {selectedProject && !collapsed && (
            <label
              className="inline-flex cursor-pointer items-center gap-1 text-zinc-400 hover:text-zinc-200"
              title="Also create a linked task in the project's task board when running a job"
            >
              <input
                type="checkbox"
                checked={trackAsTask}
                onChange={(e) => setTrackAsTask(e.target.checked)}
                className="h-3 w-3 rounded border-zinc-700 bg-zinc-950 accent-indigo-500"
              />
              <span>Track as task</span>
            </label>
          )}

          {!collapsed && unspawnedActions.length > 0 && (selectedProject || projects.length > 0) && (
            unsavedTaskActions.length > 0 ? (
              <button
                type="button"
                disabled={!selectedProject || batchBusy || busyIds.size > 0}
                onClick={() => void handleAddAllTasks()}
                className="inline-flex items-center gap-1 rounded-md border border-amber-500/50 bg-amber-500/15 px-2.5 py-1 text-[11px] font-semibold text-amber-200 hover:bg-amber-500/25 disabled:cursor-not-allowed disabled:opacity-50"
                title={
                  selectedProject
                    ? `Add all ${unsavedTaskActions.length} unsaved suggestions to "${selectedProject.name}" tasks`
                    : "Select a project to add all suggestions to its task board"
                }
              >
                {batchBusy ? (
                  <Loader2 className="h-3 w-3 animate-spin" />
                ) : (
                  <BookmarkPlus className="h-3 w-3" />
                )}
                Add All ({unsavedTaskActions.length})
              </button>
            ) : selectedProject && Object.keys(savedTasks).length > 0 ? (
              <span className="inline-flex items-center gap-1 rounded-md border border-indigo-500/35 bg-indigo-950/40 px-2 py-0.5 text-[10.5px] text-indigo-300">
                <Check className="h-3 w-3" />
                All added
              </span>
            ) : null
          )}

          {!collapsed && unspawnedActions.length > 1 && (
            <button
              type="button"
              onClick={toggleSelectAll}
              className="rounded border border-zinc-700/80 bg-zinc-950 px-2 py-0.5 text-[11px] text-zinc-300 hover:border-zinc-600 hover:text-white"
            >
              {allUnspawnedSelected ? "Clear" : "Select all"}
            </button>
          )}
        </div>
      </div>

      {/* Batch Action Bar */}
      {!collapsed && selectedActions.length > 0 && (
        <div className="flex flex-wrap items-center justify-between gap-2 border-t border-amber-500/20 bg-gradient-to-r from-amber-500/15 via-amber-500/10 to-transparent px-4 py-2 text-xs">
          <span className="text-amber-200">
            <span className="font-bold">{selectedActions.length}</span> selected
            {selectedProject ? (
              <span className="text-amber-300/80"> · attaching to {selectedProject.name}</span>
            ) : null}
          </span>
          <div className="flex items-center gap-2">
            {selectedProject && (
              <button
                type="button"
                disabled={batchBusy}
                onClick={() => void handleBatchSaveTasks()}
                className="inline-flex items-center gap-1.5 rounded-md border border-amber-500/50 bg-amber-500/15 px-3 py-1.5 text-xs font-semibold text-amber-200 hover:bg-amber-500/25 disabled:opacity-50"
              >
                {batchBusy ? (
                  <Loader2 className="h-3.5 w-3.5 animate-spin" />
                ) : (
                  <BookmarkPlus className="h-3.5 w-3.5" />
                )}
                Add {selectedActions.length} to Tasks
              </button>
            )}
            <button
              type="button"
              disabled={batchBusy}
              onClick={() => void handleBatchRun()}
              className="inline-flex items-center gap-1.5 rounded-md bg-amber-500 px-3.5 py-1.5 text-xs font-bold text-zinc-950 shadow-lg shadow-amber-500/25 hover:bg-amber-400 disabled:opacity-50"
            >
              {batchBusy ? (
                <Loader2 className="h-3.5 w-3.5 animate-spin" />
              ) : (
                <Play className="h-3.5 w-3.5 fill-current" />
              )}
              Run {selectedActions.length} {selectedActions.length === 1 ? "Job" : "Jobs"}
            </button>
          </div>
        </div>
      )}

      {/* Action List */}
      {!collapsed && (
        <div className="max-h-56 divide-y divide-zinc-800/70 overflow-y-auto border-t border-zinc-800/80">
          {actions.map((action) => {
            const spawned = spawnedJobs[action.id];
            const savedTaskId = savedTasks[action.id];
            const isBusy = busyIds.has(action.id);
            const isSelected = selectedIds.has(action.id);
            const isExpanded = expandedIds.has(action.id);
            const hasExtraDetails =
              action.description.trim() !== action.title.trim() &&
              action.description.trim().length > 0;

            return (
              <div
                key={action.id}
                className={`flex items-start justify-between gap-2.5 px-4 py-2 text-xs transition ${
                  isSelected ? "bg-indigo-950/20" : "hover:bg-zinc-900/60"
                }`}
              >
                <div className="flex min-w-0 flex-1 items-start gap-2">
                  <button
                    type="button"
                    disabled={Boolean(spawned) || isBusy}
                    onClick={() => toggleSelect(action.id)}
                    className="mt-0.5 shrink-0 text-zinc-400 hover:text-indigo-300 disabled:opacity-40"
                    title={isSelected ? "Deselect" : "Select for batch launch"}
                  >
                    {isSelected ? (
                      <CheckSquare className="h-3.5 w-3.5 text-indigo-400" />
                    ) : (
                      <Square className="h-3.5 w-3.5" />
                    )}
                  </button>

                  <div className="min-w-0 flex-1">
                    <div className="flex flex-wrap items-center gap-1.5">
                      <button
                        type="button"
                        onClick={() => hasExtraDetails && toggleExpand(action.id)}
                        className={`text-left font-medium text-zinc-100 ${
                          hasExtraDetails ? "hover:text-amber-300" : "cursor-default"
                        }`}
                      >
                        {action.title}
                      </button>
                      {action.priority !== "medium" && (
                        <span
                          className={`rounded border px-1.5 py-0.2 text-[10px] font-medium uppercase ${PRIORITY_STYLES[action.priority]}`}
                        >
                          {action.priority}
                        </span>
                      )}
                    </div>
                    {hasExtraDetails && (
                      <p
                        onClick={() => toggleExpand(action.id)}
                        className={`mt-0.5 cursor-pointer text-[11px] text-zinc-400 ${
                          isExpanded ? "whitespace-pre-wrap" : "line-clamp-1"
                        }`}
                      >
                        {action.description}
                      </p>
                    )}
                  </div>
                </div>

                {/* Per-item quick actions */}
                <div className="flex shrink-0 items-center gap-1.5">
                  {spawned ? (
                    <button
                      type="button"
                      onClick={() => onOpenJob(spawned.id)}
                      className="inline-flex items-center gap-1 rounded-md border border-emerald-500/40 bg-emerald-950/50 px-2 py-1 text-[11px] font-medium text-emerald-300 hover:bg-emerald-900/50"
                      title={`Open job "${spawned.title}"`}
                    >
                      <Check className="h-3 w-3" />
                      Open Job
                      <ArrowUpRight className="h-3 w-3" />
                    </button>
                  ) : (
                    <>
                      {selectedProject &&
                        (savedTaskId ? (
                          <span className="inline-flex items-center gap-1 rounded-md border border-indigo-500/35 bg-indigo-950/40 px-2 py-1 text-[10.5px] text-indigo-300">
                            <Check className="h-3 w-3" />
                            Task saved
                          </span>
                        ) : (
                          <button
                            type="button"
                            disabled={isBusy || batchBusy}
                            onClick={() => void saveActionAsTask(action)}
                            className="inline-flex items-center gap-1 rounded-md border border-zinc-700/80 bg-zinc-950 px-2 py-1 text-[11px] text-zinc-300 hover:border-indigo-500/60 hover:text-indigo-200 disabled:opacity-50"
                            title={`Save to "${selectedProject.name}" task backlog`}
                          >
                            <BookmarkPlus className="h-3 w-3" />
                            <span className="hidden md:inline">Task</span>
                          </button>
                        ))}
                      <button
                        type="button"
                        disabled={isBusy || batchBusy}
                        onClick={() => onCustomizeDraft(buildDraft(action))}
                        className="inline-flex items-center gap-1 rounded-md border border-zinc-700/80 bg-zinc-950 px-2 py-1 text-[11px] text-zinc-300 hover:border-zinc-500 hover:text-white disabled:opacity-50"
                        title="Customize prompt, agent, model, or branch before launching"
                      >
                        <SlidersHorizontal className="h-3 w-3" />
                      </button>
                      <button
                        type="button"
                        disabled={isBusy || batchBusy}
                        onClick={() => void runActionAsJob(action)}
                        className="inline-flex items-center gap-1.5 rounded-md bg-amber-500 px-3 py-1.5 text-xs font-bold text-zinc-950 shadow-md shadow-amber-500/20 hover:bg-amber-400 disabled:opacity-50"
                        title={
                          selectedProject
                            ? `Launch follow-up job attached to "${selectedProject.name}"`
                            : "Launch follow-up job"
                        }
                      >
                        {isBusy ? (
                          <Loader2 className="h-3 w-3 animate-spin" />
                        ) : (
                          <Play className="h-3 w-3 fill-current" />
                        )}
                        Run Job
                      </button>
                    </>
                  )}
                </div>
              </div>
            );
          })}
        </div>
      )}

      {error && (
        <div className="border-t border-rose-500/30 bg-rose-950/40 px-4 py-1.5 text-[11px] text-rose-300">
          {error}
        </div>
      )}
    </div>
  );
}
