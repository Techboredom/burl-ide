import { useEffect, useRef, useState, type FormEvent } from "react";
import {
  Bookmark,
  CheckCircle2,
  FolderGit2,
  FolderKanban,
  GitBranchPlus,
  GitFork,
  Globe,
  Loader2,
  Lock,
  Play,
  Server,
  ShieldAlert,
  Sparkles,
  Tag,
  X,
  XCircle,
} from "lucide-react";
import { api } from "../api";
import type {
  AgentKind,
  AgentPresetInfo,
  AutoSpawnConfig,
  CreateJobRequest,
  DiscoveredModel,
  GitCredentialPublic,
  JobVisibility,
  NativeSystemPromptDefaults,
  ProjectSummary,
  ProjectTask,
  RepoSummary,
  RunnerNode,
} from "../types";
import type { JobTemplate } from "../utils/templates";
import { BurlMark } from "./BurlBrand";
import type { SuggestedJobDraft } from "./SuggestedActionsPanel";

interface Props {
  open: boolean;
  agents: AgentPresetInfo[];
  defaultRepoPath: string;
  defaultVisibility?: JobVisibility;
  defaultMaxTurns?: number | null;
  defaultMaxCostUsd?: number | null;
  templates: JobTemplate[];
  initialTemplate?: JobTemplate | null;
  initialDraft?: SuggestedJobDraft | null;
  initialRepoPath?: string | null;
  initialBaseBranch?: string | null;
  projects?: ProjectSummary[];
  initialProjectId?: string | null;
  initialTask?: ProjectTask | null;
  onSaveTemplate: (tpl: Omit<JobTemplate, "id">) => void;
  onClose: () => void;
  onSubmit: (req: CreateJobRequest) => Promise<void>;
}

export function NewJobModal({
  open,
  agents,
  defaultRepoPath,
  defaultVisibility = "shared",
  defaultMaxTurns,
  defaultMaxCostUsd,
  templates,
  initialTemplate,
  initialDraft,
  initialRepoPath,
  initialBaseBranch,
  projects = [],
  initialProjectId,
  initialTask,
  onSaveTemplate,
  onClose,
  onSubmit,
}: Props) {
  const defaultAgent: AgentKind =
    agents.find((a) => a.available && a.kind !== "custom-shell")?.kind ?? "custom-shell";

  const [agent, setAgent] = useState<AgentKind>(defaultAgent);
  const [runtimePluginId, setRuntimePluginId] = useState<string | null>(null);
  const [title, setTitle] = useState("");
  const [prompt, setPrompt] = useState("");
  const [repoPath, setRepoPath] = useState(defaultRepoPath);
  const [baseBranch, setBaseBranch] = useState("");
  const [projectId, setProjectId] = useState<string>("");
  const [taskId, setTaskId] = useState<string>("");
  const [projectTasks, setProjectTasks] = useState<ProjectTask[]>([]);
  const [model, setModel] = useState("");
  const [commandOverride, setCommandOverride] = useState("");
  const [maxTurns, setMaxTurns] = useState("");
  const [maxCostUsd, setMaxCostUsd] = useState("");
  const [thinkingTokenBudget, setThinkingTokenBudget] = useState("");
  const [orchestratorModel, setOrchestratorModel] = useState("");
  const [orchestratorThinkingBudget, setOrchestratorThinkingBudget] = useState("");
  const [customOrchestratorOpen, setCustomOrchestratorOpen] = useState(false);
  const [systemPrompt, setSystemPrompt] = useState("");
  const [systemPromptReplace, setSystemPromptReplace] = useState(false);
  const [systemPromptOpen, setSystemPromptOpen] = useState(false);
  const [nativePromptDefaults, setNativePromptDefaults] =
    useState<NativeSystemPromptDefaults | null>(null);
  const [requireApproval, setRequireApproval] = useState(false);
  const [autoSpawnJobs, setAutoSpawnJobs] = useState(false);
  const [autoSpawnMaxDepth, setAutoSpawnMaxDepth] = useState("");
  const [autoSpawnMaxChildren, setAutoSpawnMaxChildren] = useState("");
  const [autoSpawnDefaults, setAutoSpawnDefaults] = useState<AutoSpawnConfig | null>(null);
  const autoSpawnTouchedRef = useRef(false);
  const [visibility, setVisibility] = useState<JobVisibility>(defaultVisibility);
  const [runnerTagsRaw, setRunnerTagsRaw] = useState("");
  const [queueName, setQueueName] = useState("");
  const [runnerNodes, setRunnerNodes] = useState<RunnerNode[]>([]);
  const [submitting, setSubmitting] = useState(false);
  const [savedNotice, setSavedNotice] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  // Phase 7B: Discovered repos, inline clone panel, and live discovered models
  const [repos, setRepos] = useState<RepoSummary[]>([]);
  const [discoveredModels, setDiscoveredModels] = useState<DiscoveredModel[]>([]);
  const [nativeDefaultModel, setNativeDefaultModel] = useState<string | null>(null);
  const [nativeDefaultOrchestratorModel, setNativeDefaultOrchestratorModel] = useState<string | null>(null);
  const [nativeDefaultOrchestratorThinking, setNativeDefaultOrchestratorThinking] = useState<number | null>(null);
  const [customModelOpen, setCustomModelOpen] = useState(false);
  const [gitCreds, setGitCreds] = useState<GitCredentialPublic[]>([]);
  const [cloneOpen, setCloneOpen] = useState(false);
  const [cloneUrl, setCloneUrl] = useState("");
  const [cloneName, setCloneName] = useState("");
  const [cloneCredId, setCloneCredId] = useState("");
  const [cloning, setCloning] = useState(false);
  const [cloneError, setCloneError] = useState<string | null>(null);

  const projectsRef = useRef(projects);
  projectsRef.current = projects;
  const wasOpenRef = useRef(false);
  const modelTouchedRef = useRef(false);
  const repoPathTouchedRef = useRef(false);

  const applyTemplate = (tpl: JobTemplate) => {
    modelTouchedRef.current = true;
    setAgent(tpl.agent);
    setRuntimePluginId(null);
    setTitle(tpl.name);
    setPrompt(tpl.prompt);
    setModel(tpl.model ?? "");
    setCustomModelOpen(false);
    setMaxTurns(tpl.max_turns ? String(tpl.max_turns) : "");
    setMaxCostUsd(tpl.max_cost_usd ? String(tpl.max_cost_usd) : "");
    setThinkingTokenBudget(tpl.thinking_token_budget ? String(tpl.thinking_token_budget) : "");
    setOrchestratorModel(tpl.orchestrator_model ?? "");
    setCustomOrchestratorOpen(false);
    setOrchestratorThinkingBudget(
      tpl.orchestrator_thinking_token_budget
        ? String(tpl.orchestrator_thinking_token_budget)
        : ""
    );
    setSystemPrompt(tpl.system_prompt ?? "");
    setSystemPromptReplace(Boolean(tpl.system_prompt_replace));
    setSystemPromptOpen(Boolean(tpl.system_prompt?.trim()));
    setRequireApproval(Boolean(tpl.require_approval));
    autoSpawnTouchedRef.current = true;
    setAutoSpawnJobs(Boolean(tpl.auto_spawn_jobs));
    setAutoSpawnMaxDepth(
      tpl.auto_spawn_max_depth !== undefined && tpl.auto_spawn_max_depth !== null
        ? String(tpl.auto_spawn_max_depth)
        : ""
    );
    setAutoSpawnMaxChildren(
      tpl.auto_spawn_max_children !== undefined && tpl.auto_spawn_max_children !== null
        ? String(tpl.auto_spawn_max_children)
        : ""
    );
    setVisibility(tpl.visibility ?? "shared");
  };

  useEffect(() => {
    if (open && initialTemplate) {
      applyTemplate(initialTemplate);
    }
  }, [open, initialTemplate]);

  // Keep repoPath synced to the latest server default when untouched on a fresh form.
  useEffect(() => {
    if (!repoPathTouchedRef.current && !initialRepoPath && !initialDraft && !initialProjectId) {
      setRepoPath(defaultRepoPath);
    }
  }, [defaultRepoPath, initialRepoPath, initialDraft, initialProjectId]);

  useEffect(() => {
    if (!open) {
      wasOpenRef.current = false;
      return;
    }
    const justOpened = !wasOpenRef.current;
    wasOpenRef.current = true;

    const hasSeed = Boolean(
      initialTemplate || initialDraft || initialTask || initialProjectId || initialRepoPath
    );
    if (justOpened && !hasSeed) {
      // Fresh plain open: reset any stale fields left over from a cancelled draft/Edit & Retry.
      modelTouchedRef.current = false;
      repoPathTouchedRef.current = false;
      setAgent(defaultAgent);
      setRuntimePluginId(null);
      setTitle("");
      setPrompt("");
      setRepoPath(defaultRepoPath);
      setBaseBranch("");
      setProjectId("");
      setTaskId("");
      setModel("");
      setCustomModelOpen(false);
      setCommandOverride("");
      setMaxTurns("");
      setMaxCostUsd("");
      setThinkingTokenBudget("");
      setOrchestratorModel("");
      setCustomOrchestratorOpen(false);
      setOrchestratorThinkingBudget("");
      setSystemPrompt("");
      setSystemPromptReplace(false);
      setSystemPromptOpen(false);
      setRequireApproval(false);
      autoSpawnTouchedRef.current = false;
      setAutoSpawnJobs(Boolean(autoSpawnDefaults?.default_enabled));
      setAutoSpawnMaxDepth("");
      setAutoSpawnMaxChildren("");
      setVisibility("shared");
      setRunnerTagsRaw("");
      setQueueName("");
      setError(null);
      return;
    }

    if (initialProjectId) {
      setProjectId(initialProjectId);
      const proj = projectsRef.current.find((p) => p.id === initialProjectId);
      if (proj) {
        repoPathTouchedRef.current = true;
        setRepoPath(proj.workspace_path);
        if (proj.default_branch) setBaseBranch(proj.default_branch);
      }
    } else if (initialProjectId === null) {
      setProjectId("");
    }
    if (initialTask) {
      setTaskId(initialTask.id);
      setTitle(initialTask.title);
      setPrompt(
        initialTask.description?.trim()
          ? `${initialTask.title}\n\n${initialTask.description}`
          : initialTask.title
      );
      if (initialTask.default_agent) setAgent(initialTask.default_agent);
      if (initialTask.default_model) {
        modelTouchedRef.current = true;
        setModel(initialTask.default_model);
      }
      if (initialTask.base_branch) setBaseBranch(initialTask.base_branch);
    } else if (initialTask === null && !initialDraft) {
      setTaskId("");
    }
    if (!initialDraft && !initialTemplate) {
      setVisibility(defaultVisibility);
    }
    if (initialRepoPath) {
      repoPathTouchedRef.current = true;
      setRepoPath(initialRepoPath);
    }
    if (initialBaseBranch !== undefined) {
      setBaseBranch(initialBaseBranch ?? "");
    }
    if (initialDraft) {
      modelTouchedRef.current = true;
      repoPathTouchedRef.current = true;
      setTitle(initialDraft.title);
      setPrompt(initialDraft.prompt);
      setAgent(initialDraft.agent);
      setRuntimePluginId(initialDraft.runtimePluginId ?? null);
      setModel(initialDraft.model ?? "");
      setCustomModelOpen(false);
      setRepoPath(initialDraft.repoPath);
      setBaseBranch(initialDraft.baseBranch ?? "");
      setProjectId(initialDraft.projectId ?? "");
      setTaskId(initialDraft.taskId ?? "");
      setCommandOverride(initialDraft.commandOverride ?? "");
      setRequireApproval(initialDraft.requireApproval);
      setVisibility(initialDraft.visibility);
      setMaxTurns(
        initialDraft.maxTurns !== undefined && initialDraft.maxTurns !== null
          ? String(initialDraft.maxTurns)
          : ""
      );
      setMaxCostUsd(
        initialDraft.maxCostUsd !== undefined && initialDraft.maxCostUsd !== null
          ? String(initialDraft.maxCostUsd)
          : ""
      );
      setThinkingTokenBudget(
        initialDraft.thinkingTokenBudget !== undefined && initialDraft.thinkingTokenBudget !== null
          ? String(initialDraft.thinkingTokenBudget)
          : ""
      );
      setOrchestratorModel(initialDraft.orchestratorModel ?? "");
      setCustomOrchestratorOpen(false);
      setOrchestratorThinkingBudget(
        initialDraft.orchestratorThinkingTokenBudget !== undefined &&
          initialDraft.orchestratorThinkingTokenBudget !== null
          ? String(initialDraft.orchestratorThinkingTokenBudget)
          : ""
      );
      setSystemPrompt(initialDraft.systemPrompt ?? "");
      setSystemPromptReplace(Boolean(initialDraft.systemPromptReplace));
      setSystemPromptOpen(Boolean(initialDraft.systemPrompt?.trim()));
      autoSpawnTouchedRef.current = initialDraft.autoSpawnJobs !== undefined;
      setAutoSpawnJobs(
        initialDraft.autoSpawnJobs !== undefined
          ? Boolean(initialDraft.autoSpawnJobs)
          : Boolean(autoSpawnDefaults?.default_enabled)
      );
      setAutoSpawnMaxDepth(
        initialDraft.autoSpawnMaxDepth !== undefined && initialDraft.autoSpawnMaxDepth !== null
          ? String(initialDraft.autoSpawnMaxDepth)
          : ""
      );
      setAutoSpawnMaxChildren(
        initialDraft.autoSpawnMaxChildren !== undefined &&
          initialDraft.autoSpawnMaxChildren !== null
          ? String(initialDraft.autoSpawnMaxChildren)
          : ""
      );
      setRunnerTagsRaw((initialDraft.runnerTags ?? []).join(", "));
      setQueueName(initialDraft.queueName ?? "");
      setError(null);
    }
  }, [
    open,
    defaultAgent,
    defaultRepoPath,
    initialTemplate,
    initialRepoPath,
    initialBaseBranch,
    initialProjectId,
    initialTask,
    initialDraft,
  ]);

  useEffect(() => {
    if (!open || !projectId) {
      setProjectTasks([]);
      return;
    }
    let cancelled = false;
    void api
      .listProjectTasks(projectId)
      .then((list) => {
        if (!cancelled) setProjectTasks(list);
      })
      .catch(() => {
        if (!cancelled) setProjectTasks([]);
      });
    return () => {
      cancelled = true;
    };
  }, [open, projectId]);

  useEffect(() => {
    if (!open) return;
    let cancelled = false;
    void Promise.all([
      api.listRepos().catch(() => []),
      api.discoverModels().catch(() => []),
      api.listGitCredentials().catch(() => []),
      api.listRunnerNodes().catch(() => []),
      api.listRuntimes().catch(() => []),
      api.agentsWithDefaults().catch(() => null),
      api.getAutoSpawnSettings().catch(() => null),
    ]).then(([repoList, modelList, credList, nodeList, runtimeList, agentsInfo, autoSpawnRes]) => {
      if (cancelled) return;
      setRepos(repoList);
      setDiscoveredModels(modelList);
      setGitCreds(credList);
      setRunnerNodes(nodeList);
      const nativeRuntime = runtimeList.find((r) => r.kind === "native");
      setNativeDefaultModel(nativeRuntime?.default_model?.trim() || null);
      setNativeDefaultOrchestratorModel(nativeRuntime?.orchestrator_model?.trim() || null);
      setNativeDefaultOrchestratorThinking(
        nativeRuntime?.orchestrator_thinking_token_budget ?? null
      );
      setNativePromptDefaults(agentsInfo?.native_system_prompt ?? null);
      const asCfg = autoSpawnRes?.config ?? null;
      setAutoSpawnDefaults(asCfg);
      if (asCfg && !autoSpawnTouchedRef.current && !initialTemplate && !initialDraft) {
        setAutoSpawnJobs(Boolean(asCfg.default_enabled));
      }
    });
    return () => {
      cancelled = true;
    };
  }, [open]);

  // Reliably preselect the configured native default model ONLY on a truly fresh open
  // (no draft, template, task, or explicit user choice including "Server default (auto)").
  // Kept above the early `if (!open) return null` to satisfy React's Rules of Hooks.
  useEffect(() => {
    if (
      !open ||
      agent !== "native" ||
      !nativeDefaultModel ||
      modelTouchedRef.current ||
      initialDraft ||
      initialTemplate ||
      initialTask
    ) {
      return;
    }
    setModel((cur) => (cur.trim() === "" ? nativeDefaultModel : cur));
    setCustomModelOpen(false);
  }, [open, agent, nativeDefaultModel, initialDraft, initialTemplate, initialTask]);

  if (!open) return null;

  const selectedPreset = agents.find((a) =>
    agent === "plugin"
      ? a.kind === "plugin" && a.plugin_id === runtimePluginId
      : a.kind === agent
  );
  const supportsHitl =
    agent === "native" ||
    agent === "acp" ||
    (agent === "plugin" && selectedPreset?.protocol === "acp");

  const handleCloneRepo = async () => {
    const trimmed = cloneUrl.trim();
    if (!trimmed) return;
    setCloning(true);
    setCloneError(null);
    try {
      const cloned = await api.cloneRepo({
        url: trimmed,
        name: cloneName.trim() || undefined,
        credential_id: cloneCredId || undefined,
      });
      setRepoPath(cloned.path);
      repoPathTouchedRef.current = true;
      setCloneUrl("");
      setCloneName("");
      setCloneOpen(false);
      setSavedNotice(`Cloned & selected "${cloned.name}"`);
      window.setTimeout(() => setSavedNotice(null), 2600);
      const refreshed = await api.listRepos().catch(() => repos);
      setRepos(refreshed);
    } catch (err) {
      setCloneError(err instanceof Error ? err.message : "Failed to clone repository");
    } finally {
      setCloning(false);
    }
  };

  const handleSaveAsTemplate = () => {
    if (!prompt.trim()) {
      setError("Enter a prompt before saving as a template.");
      return;
    }
    const name = title.trim() || prompt.trim().split("\n")[0].slice(0, 40);
    const parsedTurns = maxTurns.trim() ? Number.parseInt(maxTurns.trim(), 10) : undefined;
    const parsedCost = maxCostUsd.trim() ? Number.parseFloat(maxCostUsd.trim()) : undefined;
    const parsedThinking = thinkingTokenBudget.trim()
      ? Number.parseInt(thinkingTokenBudget.trim(), 10)
      : undefined;
    const parsedOrchThinking = orchestratorThinkingBudget.trim()
      ? Number.parseInt(orchestratorThinkingBudget.trim(), 10)
      : undefined;
    onSaveTemplate({
      name,
      agent,
      prompt: prompt.trim(),
      model: model.trim() || undefined,
      max_turns: parsedTurns && parsedTurns > 0 ? parsedTurns : undefined,
      max_cost_usd: parsedCost && parsedCost > 0 ? parsedCost : undefined,
      thinking_token_budget: parsedThinking && parsedThinking > 0 ? parsedThinking : undefined,
      orchestrator_model:
        agent === "native" && orchestratorModel.trim() ? orchestratorModel.trim() : undefined,
      orchestrator_thinking_token_budget:
        agent === "native" && parsedOrchThinking && parsedOrchThinking > 0
          ? parsedOrchThinking
          : undefined,
      system_prompt:
        agent === "native" && systemPrompt.trim() ? systemPrompt.trim() : undefined,
      system_prompt_replace:
        agent === "native" && systemPrompt.trim() ? systemPromptReplace : false,
      auto_spawn_jobs: autoSpawnJobs,
      auto_spawn_max_depth: autoSpawnMaxDepth.trim()
        ? Number.parseInt(autoSpawnMaxDepth.trim(), 10)
        : undefined,
      auto_spawn_max_children: autoSpawnMaxChildren.trim()
        ? Number.parseInt(autoSpawnMaxChildren.trim(), 10)
        : undefined,
      require_approval: supportsHitl ? requireApproval : false,
      visibility,
    });
    setError(null);
    setSavedNotice(`Saved template "${name}"`);
    window.setTimeout(() => setSavedNotice(null), 2200);
  };

  const handleSubmit = async (e: FormEvent) => {
    e.preventDefault();
    setError(null);
    if (!prompt.trim() && !commandOverride.trim()) {
      setError("Please enter a prompt or command.");
      return;
    }

    const parsedTurns = maxTurns.trim() ? Number.parseInt(maxTurns.trim(), 10) : undefined;
    if (parsedTurns !== undefined && (!Number.isFinite(parsedTurns) || parsedTurns <= 0)) {
      setError("Max Turns must be a positive integer.");
      return;
    }

    const parsedCost = maxCostUsd.trim() ? Number.parseFloat(maxCostUsd.trim()) : undefined;
    if (parsedCost !== undefined && (!Number.isFinite(parsedCost) || parsedCost <= 0)) {
      setError("Max Cost must be a positive USD amount.");
      return;
    }

    const parsedThinking = thinkingTokenBudget.trim()
      ? Number.parseInt(thinkingTokenBudget.trim(), 10)
      : undefined;
    if (
      parsedThinking !== undefined &&
      (!Number.isFinite(parsedThinking) || parsedThinking <= 0)
    ) {
      setError("Thinking Token Budget must be a positive integer.");
      return;
    }

    const parsedOrchThinking = orchestratorThinkingBudget.trim()
      ? Number.parseInt(orchestratorThinkingBudget.trim(), 10)
      : undefined;
    if (
      agent === "native" &&
      parsedOrchThinking !== undefined &&
      (!Number.isFinite(parsedOrchThinking) || parsedOrchThinking <= 0)
    ) {
      setError("Orchestrator Thinking Token Budget must be a positive integer.");
      return;
    }

    const parsedRunnerTags = runnerTagsRaw
      .split(/[,\s]+/)
      .map((t) => t.trim().toLowerCase())
      .filter((t, idx, arr) => t.length > 0 && arr.indexOf(t) === idx);

    const parsedAutoSpawnDepth = autoSpawnMaxDepth.trim()
      ? Number.parseInt(autoSpawnMaxDepth.trim(), 10)
      : undefined;
    if (
      parsedAutoSpawnDepth !== undefined &&
      (!Number.isFinite(parsedAutoSpawnDepth) || parsedAutoSpawnDepth < 0)
    ) {
      setError("Auto-Create Max Depth must be a non-negative integer.");
      return;
    }

    const parsedAutoSpawnChildren = autoSpawnMaxChildren.trim()
      ? Number.parseInt(autoSpawnMaxChildren.trim(), 10)
      : undefined;
    if (
      parsedAutoSpawnChildren !== undefined &&
      (!Number.isFinite(parsedAutoSpawnChildren) || parsedAutoSpawnChildren <= 0)
    ) {
      setError("Auto-Create Max Children must be a positive integer.");
      return;
    }

    const omitDefaultRepoPath =
      !projectId &&
      !repoPathTouchedRef.current &&
      !initialRepoPath &&
      !initialDraft &&
      repoPath.trim() === defaultRepoPath.trim();

    setSubmitting(true);
    try {
      await onSubmit({
        title: title.trim() || undefined,
        prompt: prompt.trim(),
        agent,
        runtime_plugin_id: agent === "plugin" ? runtimePluginId ?? undefined : undefined,
        repo_path: projectId || omitDefaultRepoPath ? undefined : repoPath.trim() || undefined,
        base_branch: baseBranch.trim() || undefined,
        model: model.trim() || undefined,
        command_override: commandOverride.trim() || undefined,
        require_approval: supportsHitl ? requireApproval : false,
        max_turns: parsedTurns,
        max_cost_usd: parsedCost,
        thinking_token_budget: parsedThinking,
        orchestrator_model:
          agent === "native" && orchestratorModel.trim() ? orchestratorModel.trim() : undefined,
        orchestrator_thinking_token_budget:
          agent === "native" ? parsedOrchThinking : undefined,
        system_prompt:
          agent === "native" && systemPrompt.trim() ? systemPrompt.trim() : undefined,
        system_prompt_replace:
          agent === "native" && systemPrompt.trim() ? systemPromptReplace : undefined,
        visibility,
        project_id: projectId || undefined,
        task_id: projectId && taskId ? taskId : undefined,
        runner_tags: parsedRunnerTags.length > 0 ? parsedRunnerTags : undefined,
        queue: queueName.trim() ? queueName.trim().toLowerCase() : undefined,
        auto_spawn_jobs: autoSpawnJobs,
        auto_spawn_max_depth: autoSpawnJobs ? parsedAutoSpawnDepth : undefined,
        auto_spawn_max_children: autoSpawnJobs ? parsedAutoSpawnChildren : undefined,
      });
      setTitle("");
      setPrompt("");
      setCommandOverride("");
      setMaxTurns("");
      setMaxCostUsd("");
      setThinkingTokenBudget("");
      setOrchestratorModel("");
      setCustomOrchestratorOpen(false);
      setOrchestratorThinkingBudget("");
      setSystemPrompt("");
      setSystemPromptReplace(false);
      setSystemPromptOpen(false);
      setRunnerTagsRaw("");
      setQueueName("");
      setRequireApproval(false);
      setVisibility("shared");
      onClose();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to create job");
    } finally {
      setSubmitting(false);
    }
  };

  const fillStreamingDemo = () => {
    setAgent("custom-shell");
    setRuntimePluginId(null);
    setTitle("Structured Agent Timeline Demo");
    setPrompt(
      `echo '{"type":"system","subtype":"init","message":"Starting simulated structured agent run"}'\n` +
        `sleep 1\n` +
        `echo '{"type":"assistant","message":{"content":[{"type":"thinking","thinking":"First I should inspect the repository structure and run a quick check on Cargo.toml."},{"type":"text","text":"### Inspecting Workspace\\nLet me check the project layout before summarizing findings."},{"type":"tool_use","id":"call_1","name":"list_dir","input":{"path":"."}}]}}'\n` +
        `sleep 1\n` +
        `echo '{"type":"tool_result","call_id":"call_1","tool":"list_dir","output":"Cargo.toml\\ncrates/\\nweb/\\nplan.md","is_error":false}'\n` +
        `sleep 0.5\n` +
        `echo '{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"## Summary\\n- Verified **Rust workspace** (\`crates/\`)\\n"}}}'\n` +
        `sleep 0.4\n` +
        `echo '{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"- Verified **React + Vite** frontend (\`web/\`)\\n\\n"}}}'\n` +
        `sleep 0.4\n` +
        `echo '{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"\`\`\`bash\\ncargo test --workspace\\n\`\`\`"}}}'\n` +
        `sleep 0.4\n` +
        `echo '{"type":"result","result":"## Summary\\n- Verified **Rust workspace** (\`crates/\`)\\n- Verified **React + Vite** frontend (\`web/\`)\\n\\n\`\`\`bash\\ncargo test --workspace\\n\`\`\`","num_turns":2,"total_cost_usd":0.012,"usage":{"input_tokens":2450,"output_tokens":380}}'`
    );
  };

  const overrideLabel =
    agent === "custom-shell"
      ? "Command Override"
      : agent === "acp"
        ? "ACP Command Override"
        : "Binary Path Override";

  const modelInList = discoveredModels.some((m) => m.qualified_id === model);
  const modelInConfigured = nativeDefaultModel !== null && model === nativeDefaultModel;
  const customModelActive =
    customModelOpen || (!!model && !modelInList && !modelInConfigured);
  const selectValue = customModelActive
    ? "__custom__"
    : model === ""
      ? "__auto__"
      : model;

  const handleModelSelect = (value: string) => {
    modelTouchedRef.current = true;
    if (value === "__auto__") {
      setModel("");
      setCustomModelOpen(false);
    } else if (value === "__custom__") {
      setCustomModelOpen(true);
    } else {
      setCustomModelOpen(false);
      setModel(value);
    }
  };

  const modelPlaceholder =
    agent === "native"
      ? discoveredModels[0]?.qualified_id ?? "ollama/qwen2.5-coder or claude-sonnet-4"
      : "default";

  const orchDisabled =
    orchestratorModel.trim().toLowerCase() === "off" ||
    orchestratorModel.trim().toLowerCase() === "none";
  const orchInList = discoveredModels.some((m) => m.qualified_id === orchestratorModel);
  const orchMatchesDefault =
    nativeDefaultOrchestratorModel !== null &&
    orchestratorModel === nativeDefaultOrchestratorModel;
  const customOrchActive =
    customOrchestratorOpen ||
    (!!orchestratorModel && !orchDisabled && !orchInList && !orchMatchesDefault);
  const orchSelectValue = customOrchActive
    ? "__custom__"
    : orchestratorModel === ""
      ? "__auto__"
      : orchDisabled
        ? "off"
        : orchestratorModel;
  const orchestratorActive =
    agent === "native" &&
    !orchDisabled &&
    (orchestratorModel.trim() !== "" || nativeDefaultOrchestratorModel !== null);

  const handleOrchestratorSelect = (value: string) => {
    if (value === "__auto__") {
      setOrchestratorModel("");
      setCustomOrchestratorOpen(false);
    } else if (value === "off") {
      setOrchestratorModel("off");
      setCustomOrchestratorOpen(false);
    } else if (value === "__custom__") {
      if (orchDisabled) setOrchestratorModel("");
      setCustomOrchestratorOpen(true);
    } else {
      setCustomOrchestratorOpen(false);
      setOrchestratorModel(value);
    }
  };

  return (
    <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/70 p-4 backdrop-blur-sm">
      <div
        role="dialog"
        aria-modal="true"
        aria-label="Launch Agentic Job"
        className="flex max-h-[92vh] w-full max-w-2xl flex-col overflow-hidden rounded-xl border border-zinc-800 bg-zinc-900 shadow-2xl"
      >
        {/* Header */}
        <div className="flex items-center justify-between border-b border-zinc-800 px-5 py-4">
          <div className="flex items-center gap-3">
            <BurlMark size={28} decorative />
            <div>
              <h2 className="text-base font-semibold text-zinc-100">Launch Agentic Job</h2>
              <p className="text-xs text-zinc-400">
                Runs in an isolated workspace with persistent reconnectable streaming, Web IDE & HITL controls.
              </p>
            </div>
          </div>
          <button
            type="button"
            onClick={onClose}
            className="rounded-lg p-1.5 text-zinc-400 hover:bg-zinc-800 hover:text-zinc-100"
          >
            <X className="h-4 w-4" />
          </button>
        </div>

        {/* Form */}
        <form onSubmit={handleSubmit} className="overflow-y-auto px-5 py-4 space-y-4">
          {/* Saved Templates Bar */}
          {templates.length > 0 && (
            <div className="flex flex-wrap items-center gap-1.5">
              <span className="inline-flex items-center gap-1 text-[11px] font-medium text-zinc-500 mr-1">
                <Bookmark className="h-3 w-3" />
                Templates:
              </span>
              {templates.map((tpl) => (
                <button
                  key={tpl.id}
                  type="button"
                  onClick={() => applyTemplate(tpl)}
                  className="rounded-full border border-zinc-800 bg-zinc-950 px-2.5 py-0.5 text-[11px] text-zinc-300 hover:border-amber-500/60 hover:text-amber-300 transition"
                >
                  {tpl.name}
                </button>
              ))}
            </div>
          )}

          {/* Agent Preset Grid */}
          <div>
            <div className="mb-2 flex items-center justify-between">
              <label className="text-xs font-medium uppercase tracking-wider text-zinc-400">
                Agent Runtime
              </label>
              <button
                type="button"
                onClick={fillStreamingDemo}
                className="inline-flex items-center gap-1 text-xs font-medium text-amber-400 hover:text-amber-300"
              >
                <Sparkles className="h-3.5 w-3.5" />
                Fill structured timeline demo
              </button>
            </div>
            <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
              {agents.map((preset) => {
                const key = preset.plugin_id ? `plugin:${preset.plugin_id}` : preset.kind;
                const selected =
                  preset.kind === "plugin"
                    ? agent === "plugin" && runtimePluginId === (preset.plugin_id ?? null)
                    : agent === preset.kind;
                return (
                  <button
                    key={key}
                    type="button"
                    onClick={() => {
                      setAgent(preset.kind);
                      setRuntimePluginId(preset.plugin_id ?? null);
                    }}
                    className={`flex flex-col items-start rounded-lg border p-3 text-left transition ${
                      selected
                        ? "border-amber-500/80 bg-amber-500/10"
                        : "border-zinc-800 bg-zinc-950/60 hover:border-zinc-700"
                    }`}
                  >
                    <div className="flex w-full items-center justify-between gap-2">
                      <span className="flex items-center gap-1.5 text-sm font-medium text-zinc-100">
                        {preset.display_name}
                        {preset.plugin_id && (
                          <span className="rounded border border-amber-500/30 bg-amber-500/10 px-1 py-0.5 font-mono text-[9px] font-normal uppercase text-amber-300">
                            {preset.protocol ?? "plugin"}
                          </span>
                        )}
                      </span>
                      {preset.available ? (
                        <span className="inline-flex items-center gap-1 text-[11px] text-emerald-400">
                          <CheckCircle2 className="h-3 w-3" />
                          Ready
                        </span>
                      ) : (
                        <span className="inline-flex items-center gap-1 text-[11px] text-zinc-500">
                          <XCircle className="h-3 w-3" />
                          {preset.kind === "native" ? "Add provider" : "Not on PATH"}
                        </span>
                      )}
                    </div>
                    <p className="mt-1 line-clamp-2 text-xs text-zinc-400">{preset.description}</p>
                    {preset.resolved_binary && (
                      <span className="mt-1.5 max-w-full truncate font-mono text-[10px] text-zinc-500">
                        {preset.resolved_binary}
                      </span>
                    )}
                  </button>
                );
              })}
            </div>
          </div>

          {/* Title & Repository Picker + Clone */}
          <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
            <div>
              <label className="mb-1 block text-xs font-medium text-zinc-400">
                Job Title <span className="text-zinc-600">(optional)</span>
              </label>
              <input
                type="text"
                value={title}
                onChange={(e) => setTitle(e.target.value)}
                placeholder="e.g. Refactor auth middleware"
                className="w-full rounded-lg border border-zinc-800 bg-zinc-950 px-3 py-2 text-sm text-zinc-100 placeholder-zinc-600 focus:border-amber-500/70 focus:outline-none"
              />
            </div>
            <div>
              <div className="mb-1 flex items-center justify-between">
                <label className="text-xs font-medium text-zinc-400">
                  {projectId ? "Project Workspace" : "Repository Path or Git URL"}
                </label>
                {!projectId && (
                  <button
                    type="button"
                    onClick={() => {
                      setCloneOpen((v) => !v);
                      setCloneError(null);
                    }}
                    className="inline-flex items-center gap-1 text-[11px] font-medium text-sky-400 hover:text-sky-300"
                  >
                    <GitBranchPlus className="h-3 w-3" />
                    {cloneOpen ? "Hide Clone" : "Clone URL"}
                  </button>
                )}
              </div>
              {projects.length > 0 && (
                <div className="mb-2 grid grid-cols-1 gap-2 sm:grid-cols-2">
                  <div className="relative">
                    <FolderKanban className="pointer-events-none absolute left-2.5 top-2.5 h-3.5 w-3.5 text-amber-400" />
                    <select
                      value={projectId}
                      onChange={(e) => {
                        const nextId = e.target.value;
                        setProjectId(nextId);
                        setTaskId("");
                        const proj = projects.find((p) => p.id === nextId);
                        if (proj) {
                          setRepoPath(proj.workspace_path);
                          if (proj.default_branch) setBaseBranch(proj.default_branch);
                        }
                      }}
                      className="w-full rounded-lg border border-zinc-800 bg-zinc-950 py-1.5 pl-8 pr-2.5 text-xs text-zinc-100 focus:border-amber-500/70 focus:outline-none"
                    >
                      <option value="">Standalone (No Project)</option>
                      {projects.map((p) => (
                        <option key={p.id} value={p.id}>
                          Project: {p.name}
                        </option>
                      ))}
                    </select>
                  </div>
                  {projectId && (
                    <select
                      value={taskId}
                      onChange={(e) => {
                        const nextTaskId = e.target.value;
                        setTaskId(nextTaskId);
                        const t = projectTasks.find((x) => x.id === nextTaskId);
                        if (t) {
                          if (!title.trim()) setTitle(t.title);
                          if (!prompt.trim()) {
                            setPrompt(
                              t.description?.trim() ? `${t.title}\n\n${t.description}` : t.title
                            );
                          }
                          if (t.default_agent) setAgent(t.default_agent);
                          if (t.default_model) setModel(t.default_model);
                          if (t.base_branch) setBaseBranch(t.base_branch);
                        }
                      }}
                      className="w-full rounded-lg border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 text-xs text-zinc-200 focus:border-amber-500/70 focus:outline-none"
                    >
                      <option value="">Link to Task (optional)</option>
                      {projectTasks.map((t) => (
                        <option key={t.id} value={t.id}>
                          [{t.status}] {t.title}
                        </option>
                      ))}
                    </select>
                  )}
                </div>
              )}
              {projectId ? (
                <div className="rounded-lg border border-amber-500/30 bg-amber-500/5 px-3 py-2 text-[11px] text-amber-200/90">
                  Job will run on an isolated branch seeded from this project&apos;s files. You can merge changes back from the Project or Job header.
                </div>
              ) : (
                <>
              <input
                type="text"
                list="burl-discovered-repos"
                value={repoPath}
                onChange={(e) => {
                  repoPathTouchedRef.current = true;
                  setRepoPath(e.target.value);
                }}
                placeholder={defaultRepoPath}
                className="w-full rounded-lg border border-zinc-800 bg-zinc-950 px-3 py-2 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-amber-500/70 focus:outline-none"
              />
              <datalist id="burl-discovered-repos">
                {repos.map((r) => (
                  <option key={r.path} value={r.path}>
                    {r.name} ({r.source}
                    {r.branch ? ` · ${r.branch}` : ""})
                  </option>
                ))}
              </datalist>
              {repos.length > 0 && (
                <div className="mt-1 flex flex-wrap gap-1">
                  {repos.slice(0, 4).map((r) => (
                    <button
                      key={r.path}
                      type="button"
                      onClick={() => {
                        repoPathTouchedRef.current = true;
                        setRepoPath(r.path);
                      }}
                      className={`inline-flex items-center gap-1 rounded border px-1.5 py-0.5 font-mono text-[10px] transition ${
                        repoPath === r.path
                          ? "border-amber-500/60 bg-amber-500/15 text-amber-300"
                          : "border-zinc-800 bg-zinc-950 text-zinc-400 hover:border-zinc-700 hover:text-zinc-200"
                      }`}
                      title={r.path}
                    >
                      <FolderGit2 className="h-2.5 w-2.5 shrink-0" />
                      <span className="max-w-[110px] truncate">{r.name}</span>
                    </button>
                  ))}
                </div>
              )}
                </>
              )}
            </div>
          </div>

          {/* Inline Clone Repository Panel */}
          {cloneOpen && (
            <div className="rounded-lg border border-sky-500/30 bg-sky-950/15 p-3 space-y-2.5">
              <div className="flex items-center justify-between">
                <span className="text-[11px] font-semibold uppercase tracking-wider text-sky-300">
                  Clone Remote Git Repository into Burl Cache
                </span>
                <button
                  type="button"
                  onClick={() => setCloneOpen(false)}
                  className="text-zinc-500 hover:text-zinc-200"
                >
                  <X className="h-3.5 w-3.5" />
                </button>
              </div>
              <div className="grid grid-cols-1 gap-2 sm:grid-cols-3">
                <input
                  type="text"
                  value={cloneUrl}
                  onChange={(e) => setCloneUrl(e.target.value)}
                  placeholder="https://github.com/org/repo.git or git@github.com:org/repo.git"
                  className="sm:col-span-2 rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-sky-500/60 focus:outline-none"
                />
                <input
                  type="text"
                  value={cloneName}
                  onChange={(e) => setCloneName(e.target.value)}
                  placeholder="folder name (optional)"
                  className="rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-sky-500/60 focus:outline-none"
                />
              </div>
              <div className="flex flex-wrap items-center justify-between gap-2">
                <select
                  value={cloneCredId}
                  onChange={(e) => setCloneCredId(e.target.value)}
                  className="rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1 text-xs text-zinc-300 focus:border-sky-500/60 focus:outline-none"
                >
                  <option value="">Auto-match saved Git credential by host</option>
                  {gitCreds.map((c) => (
                    <option key={c.id} value={c.id}>
                      {c.name} ({c.host} · {c.kind === "ssh_key" ? "SSH" : "HTTPS"})
                    </option>
                  ))}
                </select>
                <button
                  type="button"
                  disabled={cloning || !cloneUrl.trim()}
                  onClick={() => void handleCloneRepo()}
                  className="inline-flex items-center gap-1.5 rounded-md bg-sky-500 px-3 py-1 text-xs font-semibold text-zinc-950 hover:bg-sky-400 disabled:opacity-40"
                >
                  {cloning && <Loader2 className="h-3 w-3 animate-spin" />}
                  {cloning ? "Cloning…" : "Clone & Select"}
                </button>
              </div>
              {cloneError && <p className="text-xs text-rose-400">{cloneError}</p>}
            </div>
          )}

          {/* Branch & Model / Binary Override */}
          <div className="grid grid-cols-1 gap-3 sm:grid-cols-3">
            <div>
              <label className="mb-1 block text-xs font-medium text-zinc-400">
                Base Branch <span className="text-zinc-600">(default HEAD)</span>
              </label>
              <input
                type="text"
                value={baseBranch}
                onChange={(e) => setBaseBranch(e.target.value)}
                placeholder="main"
                className="w-full rounded-lg border border-zinc-800 bg-zinc-950 px-3 py-1.5 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-amber-500/70 focus:outline-none"
              />
            </div>
            {selectedPreset?.supports_model && (
              <div>
                <label
                  htmlFor="new-job-model"
                  className="mb-1 block text-xs font-medium text-zinc-400"
                >
                  {orchestratorActive ? "Worker Model" : "Model"}{" "}
                  {agent === "native" ? (
                    <span className="text-zinc-600">
                      ({discoveredModels.length > 0 ? `${discoveredModels.length} live` : "optional"}
                      {nativeDefaultModel ? " · default configured" : ""})
                    </span>
                  ) : (
                    <span className="text-zinc-600">(optional)</span>
                  )}
                </label>
                {agent === "native" ? (
                  <>
                    <select
                      id="new-job-model"
                      value={selectValue}
                      onChange={(e) => handleModelSelect(e.target.value)}
                      className="w-full rounded-lg border border-zinc-800 bg-zinc-950 px-3 py-1.5 font-mono text-xs text-zinc-100 focus:border-amber-500/70 focus:outline-none"
                    >
                      <option value="__auto__">Server default (auto)</option>
                      {nativeDefaultModel && (
                        <option value={nativeDefaultModel}>
                          {"● "}Configured default · {nativeDefaultModel}
                        </option>
                      )}
                      {discoveredModels.map((m) => (
                        <option key={`${m.provider_id}-${m.id}`} value={m.qualified_id}>
                          {m.provider_name} · {m.id}
                        </option>
                      ))}
                      <option value="__custom__">Custom model…</option>
                    </select>
                    {customModelActive ? (
                      <input
                        type="text"
                        value={model}
                        onChange={(e) => {
                          modelTouchedRef.current = true;
                          setModel(e.target.value);
                        }}
                        placeholder={modelPlaceholder}
                        className="mt-2 w-full rounded-lg border border-zinc-700 bg-zinc-950 px-3 py-1.5 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-amber-500/70 focus:outline-none"
                      />
                    ) : (
                      <p className="mt-1 text-[11px] text-zinc-500">
                        {model
                          ? "Model is sent with the job. Changes in Settings apply to future jobs."
                          : "Uses whatever the server resolves for this agent (Settings → Models)."}
                      </p>
                    )}
                  </>
                ) : (
                  <input
                    id="new-job-model"
                    type="text"
                    value={model}
                    onChange={(e) => {
                      modelTouchedRef.current = true;
                      setModel(e.target.value);
                    }}
                    placeholder={modelPlaceholder}
                    className="w-full rounded-lg border border-zinc-800 bg-zinc-950 px-3 py-1.5 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-amber-500/70 focus:outline-none"
                  />
                )}
              </div>
            )}
            {agent !== "native" && (
              <div className={selectedPreset?.supports_model ? "" : "sm:col-span-2"}>
                <label className="mb-1 block text-xs font-medium text-zinc-400">
                  {overrideLabel}
                </label>
                <input
                  type="text"
                  value={commandOverride}
                  onChange={(e) => setCommandOverride(e.target.value)}
                  placeholder={
                    selectedPreset?.resolved_binary ?? selectedPreset?.default_binary ?? ""
                  }
                  className="w-full rounded-lg border border-zinc-800 bg-zinc-950 px-3 py-1.5 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-amber-500/70 focus:outline-none"
                />
              </div>
            )}
          </div>

          {/* Native Orchestrator-Worker Mode (optional) */}
          {agent === "native" && (
            <div className="rounded-lg border border-violet-500/25 bg-violet-950/15 p-3 space-y-2.5">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <label
                  htmlFor="new-job-orchestrator"
                  className="text-xs font-medium text-violet-200"
                >
                  Orchestrator Model{" "}
                  <span className="font-normal text-zinc-400">
                    (optional · plans, delegates coding to worker &amp; reviews diffs)
                  </span>
                </label>
                {orchestratorActive && (
                  <span className="rounded-full border border-violet-500/40 bg-violet-500/15 px-2 py-0.5 font-mono text-[10px] text-violet-200">
                    Orchestrator → Worker
                  </span>
                )}
              </div>
              <div
                className={`grid grid-cols-1 gap-3 ${
                  orchestratorActive ? "sm:grid-cols-3" : ""
                }`}
              >
                <div className={orchestratorActive ? "sm:col-span-2" : ""}>
                  <select
                    id="new-job-orchestrator"
                    value={orchSelectValue}
                    onChange={(e) => handleOrchestratorSelect(e.target.value)}
                    className="w-full rounded-lg border border-zinc-800 bg-zinc-950 px-3 py-1.5 font-mono text-xs text-zinc-100 focus:border-violet-500/70 focus:outline-none"
                  >
                    {nativeDefaultOrchestratorModel ? (
                      <>
                        <option value="__auto__">
                          {"● "}Server default · {nativeDefaultOrchestratorModel}
                        </option>
                        <option value="off">Off (single-model mode)</option>
                      </>
                    ) : (
                      <option value="__auto__">Off (single-model mode)</option>
                    )}
                    {discoveredModels.map((m) => (
                      <option key={`orch-${m.provider_id}-${m.id}`} value={m.qualified_id}>
                        {m.provider_name} · {m.id}
                      </option>
                    ))}
                    <option value="__custom__">Custom orchestrator model…</option>
                  </select>
                  {customOrchActive && (
                    <input
                      type="text"
                      value={orchestratorModel}
                      onChange={(e) => setOrchestratorModel(e.target.value)}
                      placeholder="e.g. anthropic/claude-opus-4 or vllm/..."
                      className="mt-2 w-full rounded-lg border border-zinc-700 bg-zinc-950 px-3 py-1.5 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-violet-500/70 focus:outline-none"
                    />
                  )}
                </div>
                {orchestratorActive && (
                  <div>
                    <input
                      type="number"
                      min={1}
                      step={256}
                      value={orchestratorThinkingBudget}
                      onChange={(e) => setOrchestratorThinkingBudget(e.target.value)}
                      placeholder={
                        nativeDefaultOrchestratorThinking
                          ? `Orch think: ${nativeDefaultOrchestratorThinking}`
                          : "Orch think tok (optional)"
                      }
                      title="Optional per-turn thinking token budget for the Orchestrator model (inherits Worker Thinking Tokens if blank)"
                      className="w-full rounded-lg border border-zinc-800 bg-zinc-950 px-3 py-1.5 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-violet-500/70 focus:outline-none"
                    />
                  </div>
                )}
              </div>
            </div>
          )}

          {/* Per-Job System Prompt Override (Native Rust Agent) */}
          {agent === "native" && (
            <div className="rounded-lg border border-zinc-800 bg-zinc-950/70 p-3 space-y-2">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <button
                  type="button"
                  onClick={() => setSystemPromptOpen((v) => !v)}
                  className="flex items-center gap-2 text-left text-xs font-medium text-zinc-200 hover:text-amber-200"
                >
                  <Sparkles className="h-3.5 w-3.5 text-amber-400" />
                  <span>System Prompt Override</span>
                  <span className="rounded-full border border-zinc-700 bg-zinc-900 px-2 py-0.5 font-mono text-[10px] text-zinc-400">
                    {systemPrompt.trim()
                      ? systemPromptReplace
                        ? "Custom (Replace)"
                        : "Custom (Append)"
                      : `Inheriting default (${nativePromptDefaults?.profile ?? "default"})`}
                  </span>
                </button>
                <button
                  type="button"
                  onClick={() => setSystemPromptOpen((v) => !v)}
                  className="text-[11px] text-zinc-400 hover:text-zinc-200"
                >
                  {systemPromptOpen ? "Hide" : "Customize"}
                </button>
              </div>

              {systemPromptOpen && (
                <div className="space-y-2 pt-1 border-t border-zinc-800/80">
                  <div className="flex flex-wrap items-center justify-between gap-2">
                    <div className="inline-flex rounded-md border border-zinc-800 bg-zinc-900 p-0.5 text-[11px]">
                      <button
                        type="button"
                        onClick={() => setSystemPromptReplace(false)}
                        className={`rounded px-2.5 py-0.5 transition ${
                          !systemPromptReplace
                            ? "bg-amber-500/20 text-amber-200 font-medium"
                            : "text-zinc-400 hover:text-zinc-200"
                        }`}
                      >
                        Append to default
                      </button>
                      <button
                        type="button"
                        onClick={() => setSystemPromptReplace(true)}
                        className={`rounded px-2.5 py-0.5 transition ${
                          systemPromptReplace
                            ? "bg-amber-500/20 text-amber-200 font-medium"
                            : "text-zinc-400 hover:text-zinc-200"
                        }`}
                      >
                        Replace default
                      </button>
                    </div>
                    <div className="flex items-center gap-1.5">
                      {nativePromptDefaults?.effective_prompt && (
                        <button
                          type="button"
                          onClick={() => {
                            setSystemPrompt(nativePromptDefaults.effective_prompt);
                            setSystemPromptReplace(true);
                          }}
                          className="rounded border border-amber-500/40 bg-amber-500/10 px-2 py-0.5 text-[10px] text-amber-200 hover:bg-amber-500/20"
                          title="Load the active default prompt into this editor (Replace mode) so you can tweak it for this job"
                        >
                          Load default prompt
                        </button>
                      )}
                      {systemPrompt.trim() && (
                        <button
                          type="button"
                          onClick={() => {
                            setSystemPrompt("");
                            setSystemPromptReplace(false);
                          }}
                          className="rounded border border-zinc-700 bg-zinc-900 px-2 py-0.5 text-[10px] text-zinc-400 hover:text-rose-300"
                        >
                          Reset
                        </button>
                      )}
                    </div>
                  </div>
                  <textarea
                    rows={4}
                    value={systemPrompt}
                    onChange={(e) => setSystemPrompt(e.target.value)}
                    placeholder={
                      systemPromptReplace
                        ? "Full replacement system prompt for this job (click 'Load default prompt' to start from the server default)..."
                        : "Optional extra instructions for this job (appended to the Settings/built-in default prompt)..."
                    }
                    className="w-full rounded-lg border border-zinc-800 bg-zinc-950 px-3 py-2 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-amber-500/70 focus:outline-none"
                  />
                </div>
              )}
            </div>
          )}

          {/* Turn, Cost & Thinking Budgets */}
          <div className="grid grid-cols-1 gap-3 sm:grid-cols-3">
            <div>
              <label className="mb-1 block text-xs font-medium text-zinc-400">
                Max Turns <span className="text-zinc-600">(optional)</span>
              </label>
              <input
                type="number"
                min={1}
                step={1}
                value={maxTurns}
                onChange={(e) => setMaxTurns(e.target.value)}
                placeholder={
                  defaultMaxTurns ? `Server default: ${defaultMaxTurns}` : "Unlimited"
                }
                className="w-full rounded-lg border border-zinc-800 bg-zinc-950 px-3 py-1.5 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-amber-500/70 focus:outline-none"
              />
            </div>
            <div>
              <label className="mb-1 block text-xs font-medium text-zinc-400">
                Max Cost USD <span className="text-zinc-600">(optional)</span>
              </label>
              <input
                type="number"
                min={0.01}
                step="any"
                value={maxCostUsd}
                onChange={(e) => setMaxCostUsd(e.target.value)}
                placeholder={
                  defaultMaxCostUsd ? `Server default: $${defaultMaxCostUsd.toFixed(2)}` : "e.g. 2.00"
                }
                className="w-full rounded-lg border border-zinc-800 bg-zinc-950 px-3 py-1.5 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-amber-500/70 focus:outline-none"
              />
            </div>
            <div>
              <label
                className="mb-1 block text-xs font-medium text-zinc-400"
                title="Per-turn reasoning/thinking token cap sent to vLLM / Anthropic / Claude Code"
              >
                Thinking Tokens <span className="text-zinc-600">(optional)</span>
              </label>
              <input
                type="number"
                min={1}
                step={256}
                value={thinkingTokenBudget}
                onChange={(e) => setThinkingTokenBudget(e.target.value)}
                placeholder="Uncapped (e.g. 8192)"
                className="w-full rounded-lg border border-zinc-800 bg-zinc-950 px-3 py-1.5 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-amber-500/70 focus:outline-none"
              />
            </div>
          </div>

          {/* Execution Queue & Compute Node Target Tags */}
          <div className="rounded-lg border border-zinc-800 bg-zinc-950/70 p-3 space-y-2.5">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <label className="flex items-center gap-1.5 text-xs font-medium text-zinc-200">
                <Server className="h-3.5 w-3.5 text-sky-400" />
                Queue & Compute Node Targeting (Optional)
              </label>
              <span className="font-mono text-[10px] text-zinc-500">
                {runnerNodes.filter((n) => n.status === "online").length} online /{" "}
                {runnerNodes.length} accessible
              </span>
            </div>
            <div className="grid grid-cols-1 gap-2 sm:grid-cols-3">
              <div>
                <label className="mb-1 block text-[11px] text-zinc-400">Queue</label>
                <input
                  type="text"
                  value={queueName}
                  onChange={(e) => setQueueName(e.target.value)}
                  placeholder="default (or e.g. gpu, batch)"
                  className="w-full rounded-lg border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-amber-500/70 focus:outline-none"
                />
              </div>
              <div className="sm:col-span-2">
                <label className="mb-1 block text-[11px] text-zinc-400">Compute Node Tags</label>
                <input
                  type="text"
                  value={runnerTagsRaw}
                  onChange={(e) => setRunnerTagsRaw(e.target.value)}
                  placeholder="Leave blank for default, or e.g. gpu, rust, node:gpu-box-01"
                  className="w-full rounded-lg border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-amber-500/70 focus:outline-none"
                />
              </div>
            </div>
            {runnerNodes.length > 0 && (() => {
              const availableQueues = Array.from(
                new Set(runnerNodes.flatMap((n) => n.assigned_queues ?? []))
              ).sort();
              const selectedSet = new Set(
                runnerTagsRaw
                  .split(/[,\s]+/)
                  .map((t) => t.trim().toLowerCase())
                  .filter(Boolean)
              );
              const toggleTag = (tag: string) => {
                const next = new Set(selectedSet);
                if (next.has(tag)) next.delete(tag);
                else next.add(tag);
                setRunnerTagsRaw(Array.from(next).join(", "));
              };
              const availableTags = Array.from(
                new Set(
                  runnerNodes.flatMap((n) => [...n.tags, `node:${n.name.toLowerCase()}`])
                )
              ).slice(0, 16);
              return (
                <div className="space-y-1.5 pt-0.5">
                  {availableQueues.length > 0 && (
                    <div className="flex flex-wrap items-center gap-1.5">
                      <span className="font-mono text-[10px] text-zinc-500">queues:</span>
                      <button
                        type="button"
                        onClick={() => setQueueName("")}
                        className={`rounded-md border px-2 py-0.5 font-mono text-[10px] transition ${
                          !queueName.trim()
                            ? "border-indigo-500/70 bg-indigo-500/20 text-indigo-200"
                            : "border-zinc-800 bg-zinc-900 text-zinc-400 hover:border-zinc-700"
                        }`}
                      >
                        default
                      </button>
                      {availableQueues.map((q) => {
                        const active = queueName.trim().toLowerCase() === q;
                        return (
                          <button
                            key={q}
                            type="button"
                            onClick={() => setQueueName(active ? "" : q)}
                            className={`rounded-md border px-2 py-0.5 font-mono text-[10px] transition ${
                              active
                                ? "border-indigo-500/70 bg-indigo-500/20 text-indigo-200"
                                : "border-indigo-900/70 bg-indigo-950/30 text-indigo-300 hover:border-indigo-700"
                            }`}
                          >
                            {q}
                          </button>
                        );
                      })}
                    </div>
                  )}
                  <div className="flex flex-wrap items-center gap-1.5">
                    <Tag className="h-3 w-3 text-zinc-500" />
                    {availableTags.map((tag) => {
                      const active = selectedSet.has(tag);
                      const isPin = tag.startsWith("node:");
                      return (
                        <button
                          key={tag}
                          type="button"
                          onClick={() => toggleTag(tag)}
                          className={`rounded-md border px-2 py-0.5 font-mono text-[10px] transition ${
                            active
                              ? "border-amber-500/70 bg-amber-500/20 text-amber-200"
                              : isPin
                                ? "border-sky-900/70 bg-sky-950/30 text-sky-300 hover:border-sky-700"
                                : "border-zinc-800 bg-zinc-900 text-zinc-300 hover:border-zinc-700"
                          }`}
                        >
                          {tag}
                        </button>
                      );
                    })}
                  </div>
                </div>
              );
            })()}
          </div>

          {/* Job Visibility (Shared Team vs Private) */}
          <div className="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-zinc-800 bg-zinc-950/70 px-3 py-2.5">
            <div className="min-w-0">
              <div className="text-xs font-medium text-zinc-200">Job Visibility</div>
              <p className="text-[11px] text-zinc-500">
                {visibility === "private"
                  ? "Only you and Admin/Operator roles can view this job, files, and audit logs."
                  : "Visible to your team; Approvers can resolve HITL gates and halt if needed."}
              </p>
            </div>
            <div className="inline-flex rounded-lg border border-zinc-800 bg-zinc-900 p-0.5 text-[11px]">
              <button
                type="button"
                onClick={() => setVisibility("shared")}
                className={`inline-flex items-center gap-1 rounded-md px-2.5 py-1 font-medium transition ${
                  visibility === "shared"
                    ? "bg-amber-500/20 text-amber-300"
                    : "text-zinc-400 hover:text-zinc-200"
                }`}
              >
                <Globe className="h-3 w-3" />
                Shared
              </button>
              <button
                type="button"
                onClick={() => setVisibility("private")}
                className={`inline-flex items-center gap-1 rounded-md px-2.5 py-1 font-medium transition ${
                  visibility === "private"
                    ? "bg-violet-500/20 text-violet-300"
                    : "text-zinc-400 hover:text-zinc-200"
                }`}
              >
                <Lock className="h-3 w-3" />
                Private
              </button>
            </div>
          </div>

          {/* Human-in-the-Loop Approval Gate */}
          {supportsHitl && (
            <label className="flex cursor-pointer items-start gap-3 rounded-lg border border-zinc-800 bg-zinc-950/70 p-3 hover:border-zinc-700">
              <input
                type="checkbox"
                checked={requireApproval}
                onChange={(e) => setRequireApproval(e.target.checked)}
                className="mt-0.5 h-4 w-4 rounded border-zinc-700 bg-zinc-900 accent-amber-500"
              />
              <div className="min-w-0 flex-1">
                <div className="flex items-center gap-1.5 text-xs font-medium text-zinc-200">
                  <ShieldAlert className="h-3.5 w-3.5 text-amber-400" />
                  Require human approval before file edits & shell commands
                </div>
                <p className="mt-0.5 text-[11px] text-zinc-400">
                  Pauses the agent before mutating workspace files or running commands until you
                  approve or deny in the live dashboard.
                </p>
              </div>
            </label>
          )}

          {/* Auto-Create / Autonomous Job Spawning */}
          <div className="rounded-lg border border-zinc-800 bg-zinc-950/70 p-3">
            <label className="flex cursor-pointer items-start gap-3">
              <input
                type="checkbox"
                checked={autoSpawnJobs}
                onChange={(e) => {
                  autoSpawnTouchedRef.current = true;
                  setAutoSpawnJobs(e.target.checked);
                }}
                className="mt-0.5 h-4 w-4 rounded border-zinc-700 bg-zinc-900 accent-emerald-500"
              />
              <div className="min-w-0 flex-1">
                <div className="flex flex-wrap items-center gap-1.5 text-xs font-medium text-zinc-200">
                  <GitFork className="h-3.5 w-3.5 text-emerald-400" />
                  Auto-create follow-up &amp; child jobs
                  <span className="rounded-full bg-zinc-800 px-1.5 py-0.5 text-[10px] font-normal text-zinc-400">
                    depth cap {autoSpawnDefaults?.default_max_depth ?? 2} · max{" "}
                    {autoSpawnDefaults?.default_max_children ?? 3} children
                  </span>
                </div>
                <p className="mt-0.5 text-[11px] text-zinc-400">
                  Lets the agent spawn child jobs while running (<code>spawn_job</code> /{" "}
                  <code>burl spawn-job</code>) and automatically launches Suggested Actions or the
                  next Todo Project task when this job succeeds.
                </p>
              </div>
            </label>
            {autoSpawnJobs && (
              <div className="mt-2.5 grid grid-cols-2 gap-2.5 border-t border-zinc-800/80 pt-2.5 pl-7">
                <label className="space-y-1 text-[11px] text-zinc-400">
                  <span>
                    Max Spawn Depth (max {autoSpawnDefaults?.hard_max_depth ?? 5})
                  </span>
                  <input
                    type="number"
                    min={0}
                    max={autoSpawnDefaults?.hard_max_depth ?? 5}
                    value={autoSpawnMaxDepth}
                    onChange={(e) => setAutoSpawnMaxDepth(e.target.value)}
                    placeholder={`Default (${autoSpawnDefaults?.default_max_depth ?? 2})`}
                    className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-emerald-500/70 focus:outline-none"
                  />
                </label>
                <label className="space-y-1 text-[11px] text-zinc-400">
                  <span>
                    Max Children / Job (max {autoSpawnDefaults?.hard_max_children ?? 10})
                  </span>
                  <input
                    type="number"
                    min={1}
                    max={autoSpawnDefaults?.hard_max_children ?? 10}
                    value={autoSpawnMaxChildren}
                    onChange={(e) => setAutoSpawnMaxChildren(e.target.value)}
                    placeholder={`Default (${autoSpawnDefaults?.default_max_children ?? 3})`}
                    className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-emerald-500/70 focus:outline-none"
                  />
                </label>
              </div>
            )}
          </div>

          {/* Prompt / Script */}
          <div>
            <label className="mb-1 block text-xs font-medium text-zinc-400">
              {agent === "custom-shell" ? "Shell Script / Command" : "Task Prompt"}
            </label>
            <textarea
              rows={6}
              value={prompt}
              onChange={(e) => setPrompt(e.target.value)}
              placeholder={
                agent === "custom-shell"
                  ? "cargo test --workspace"
                  : "Describe the long-running coding task for the agent…"
              }
              className="w-full rounded-lg border border-zinc-800 bg-zinc-950 px-3 py-2 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-amber-500/70 focus:outline-none"
            />
          </div>

          {savedNotice && (
            <div className="rounded-lg border border-emerald-800/70 bg-emerald-950/40 px-3 py-2 text-xs text-emerald-200">
              {savedNotice}
            </div>
          )}

          {error && (
            <div className="rounded-lg border border-rose-800/80 bg-rose-950/50 px-3 py-2 text-xs text-rose-200">
              {error}
            </div>
          )}

          {/* Footer */}
          <div className="flex flex-wrap items-center justify-between gap-2 border-t border-zinc-800 pt-3">
            <button
              type="button"
              onClick={handleSaveAsTemplate}
              className="inline-flex items-center gap-1.5 rounded-lg border border-zinc-800 bg-zinc-950 px-3 py-2 text-xs font-medium text-zinc-300 hover:border-zinc-700 hover:text-zinc-100"
            >
              <Bookmark className="h-3.5 w-3.5 text-amber-400" />
              Save as Template
            </button>

            <div className="flex items-center gap-2">
              <button
                type="button"
                onClick={onClose}
                className="rounded-lg border border-zinc-700 px-3.5 py-2 text-xs font-medium text-zinc-300 hover:bg-zinc-800"
              >
                Cancel
              </button>
              <button
                type="submit"
                disabled={submitting}
                className="inline-flex items-center gap-1.5 rounded-lg bg-amber-500 px-4 py-2 text-xs font-semibold text-zinc-950 hover:bg-amber-400 disabled:opacity-50"
              >
                <Play className="h-3.5 w-3.5 fill-current" />
                {submitting ? "Launching…" : "Start Job"}
              </button>
            </div>
          </div>
        </form>
      </div>
    </div>
  );
}
