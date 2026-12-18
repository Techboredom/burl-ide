import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type FormEvent,
} from "react";
import {
  AlertCircle,
  ArrowUpRight,
  CalendarClock,
  Check,
  CheckCircle2,
  Clock,
  Copy,
  Cpu,
  Download,
  ExternalLink,
  FileCode2,
  FolderGit2,
  GitBranch,
  GitFork,
  KeyRound,
  Layers,
  Loader2,
  Lock,
  Package,
  Pencil,
  Play,
  Plug,
  Plus,
  RefreshCw,
  RotateCw,
  ShieldAlert,
  ShieldCheck,
  Sparkles,
  Square,
  Trash2,
  Webhook,
  X,
  XCircle,
} from "lucide-react";
import { api } from "../api";
import type {
  EdgeCondition,
  JobVisibility,
  MeResponse,
  Pipeline,
  PipelineArtifact,
  PipelineDefinition,
  PipelineRun,
  PipelineRunDetail,
  PipelineRunStatus,
  PipelineStarterTemplate,
  PipelineStepDef,
  PipelineStepRun,
  PipelineStepStatus,
  ProjectSummary,
  RepoSummary,
  ServerInfo,
} from "../types";
import { formatKeyValueLines, formatRelativeTime, parseKeyValueLines } from "../utils/format";

interface Props {
  me: MeResponse | null;
  serverInfo: ServerInfo | null;
  projects?: ProjectSummary[];
  onOpenJob: (jobId: string) => void;
  onOpenMcpSettings: () => void;
}

interface DagEdgePath {
  id: string;
  d: string;
  condition: EdgeCondition;
  active: boolean;
  midX: number;
  midY: number;
}

function isRunActive(status?: PipelineRunStatus | null): boolean {
  return status === "pending" || status === "running" || status === "waiting_for_approval";
}

function formatFutureTime(iso: string, nowMs: number): string {
  const ts = Date.parse(iso);
  if (Number.isNaN(ts)) return "";
  const diffSec = Math.floor((ts - nowMs) / 1000);
  if (diffSec <= 0) return "due now";
  if (diffSec < 60) return `in ${diffSec}s`;
  const mins = Math.floor(diffSec / 60);
  if (mins < 60) return `in ${mins}m`;
  const hrs = Math.floor(mins / 60);
  if (hrs < 24) return `in ${hrs}h ${mins % 60}m`;
  return `in ${Math.floor(hrs / 24)}d`;
}

function formatBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(2)} MB`;
}

function computeClientLayers(def: PipelineDefinition): string[][] {
  const depth = new Map<string, number>();
  const stepMap = new Map(def.steps.map((s) => [s.key, s]));

  const calc = (key: string, visiting = new Set<string>()): number => {
    const existing = depth.get(key);
    if (existing !== undefined) return existing;
    if (visiting.has(key)) return 0;
    visiting.add(key);
    const step = stepMap.get(key);
    if (!step || step.depends_on.length === 0) {
      depth.set(key, 0);
      return 0;
    }
    let maxD = 0;
    for (const dep of step.depends_on) {
      maxD = Math.max(maxD, calc(dep.step, visiting) + 1);
    }
    depth.set(key, maxD);
    return maxD;
  };

  let maxLayer = 0;
  for (const s of def.steps) {
    maxLayer = Math.max(maxLayer, calc(s.key));
  }
  const layers: string[][] = Array.from({ length: maxLayer + 1 }, () => []);
  for (const s of def.steps) {
    layers[depth.get(s.key) ?? 0].push(s.key);
  }
  return layers;
}

function statusPillClasses(status: PipelineRunStatus | PipelineStepStatus): string {
  switch (status) {
    case "running":
      return "border-sky-500/40 bg-sky-500/15 text-sky-300";
    case "waiting_for_approval":
      return "border-amber-500/40 bg-amber-500/15 text-amber-300";
    case "succeeded":
      return "border-emerald-500/40 bg-emerald-500/15 text-emerald-300";
    case "failed":
      return "border-rose-500/40 bg-rose-500/15 text-rose-300";
    case "skipped":
      return "border-zinc-700 bg-zinc-800/70 text-zinc-400";
    case "cancelled":
      return "border-zinc-700 bg-zinc-800/70 text-zinc-400";
    default:
      return "border-zinc-700 bg-zinc-900 text-zinc-400";
  }
}

function statusLabel(status: PipelineRunStatus | PipelineStepStatus): string {
  switch (status) {
    case "waiting_for_approval":
      return "approval needed";
    default:
      return status;
  }
}

export function PipelinesPane({
  me,
  serverInfo,
  projects = [],
  onOpenJob,
  onOpenMcpSettings,
}: Props) {
  const [pipelines, setPipelines] = useState<Pipeline[]>([]);
  const [templates, setTemplates] = useState<PipelineStarterTemplate[]>([]);
  const [repos, setRepos] = useState<RepoSummary[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [search, setSearch] = useState("");
  const [nowMs, setNowMs] = useState(() => Date.now());
  useEffect(() => {
    const id = window.setInterval(() => setNowMs(Date.now()), 15_000);
    return () => window.clearInterval(id);
  }, []);

  const [selectedPipelineId, setSelectedPipelineId] = useState<string | null>(null);
  const [runs, setRuns] = useState<PipelineRun[]>([]);
  const [selectedRunId, setSelectedRunId] = useState<string | null>(null);
  const [runDetail, setRunDetail] = useState<PipelineRunDetail | null>(null);
  const [selectedStepKey, setSelectedStepKey] = useState<string | null>(null);
  const [bottomTab, setBottomTab] = useState<"step" | "artifacts" | "yaml">("step");

  // One-time revealed webhook secret banner
  const [revealedSecret, setRevealedSecret] = useState<{
    pipelineId: string;
    secret: string;
  } | null>(null);
  const [copiedKey, setCopiedKey] = useState<string | null>(null);

  // Trigger run popover/bar
  const [runInputsOpen, setRunInputsOpen] = useState(false);
  const [runInputsText, setRunInputsText] = useState("");
  const [triggering, setTriggering] = useState(false);
  const [cancelling, setCancelling] = useState(false);

  // Approval gate note & busy state
  const [approvalNotes, setApprovalNotes] = useState<Record<string, string>>({});
  const [approvingStep, setApprovingStep] = useState<string | null>(null);

  // Create / Edit Modal
  const [editorOpen, setEditorOpen] = useState(false);
  const [editingPipeline, setEditingPipeline] = useState<Pipeline | null>(null);
  const [yamlDraft, setYamlDraft] = useState("");
  const [repoOverride, setRepoOverride] = useState("");
  const [branchOverride, setBranchOverride] = useState("");
  const [projectId, setProjectId] = useState<string>("");
  const [scheduleEnabled, setScheduleEnabled] = useState(true);
  const [webhookEnabled, setWebhookEnabled] = useState(false);
  const [visibility, setVisibility] = useState<JobVisibility>("shared");
  const [savingPipeline, setSavingPipeline] = useState(false);
  const [editorErr, setEditorErr] = useState<string | null>(null);

  // Import from repo modal
  const [importOpen, setImportOpen] = useState(false);
  const [importRepoPath, setImportRepoPath] = useState("");
  const [importing, setImporting] = useState(false);

  // DAG SVG edge geometry
  const graphContainerRef = useRef<HTMLDivElement | null>(null);
  const nodeRefs = useRef<Map<string, HTMLDivElement>>(new Map());
  const [edgePaths, setEdgePaths] = useState<DagEdgePath[]>([]);
  const [svgSize, setSvgSize] = useState<{ w: number; h: number }>({ w: 0, h: 0 });

  const userRole = me?.user.role ?? "admin";
  const currentUserId = me?.user.user_id ?? null;
  const canCreate = me ? me.permissions.can_create_jobs : true;

  const selectedPipeline = useMemo(
    () => pipelines.find((p) => p.id === selectedPipelineId) ?? null,
    [pipelines, selectedPipelineId]
  );

  const canWriteSelectedPipeline = useMemo(() => {
    if (!selectedPipeline) return false;
    if (userRole === "admin" || userRole === "operator") return true;
    if (userRole === "developer") {
      return !selectedPipeline.created_by || selectedPipeline.created_by === currentUserId;
    }
    return false;
  }, [selectedPipeline, userRole, currentUserId]);

  const canApproveOrCancelRun = useMemo(() => {
    if (!runDetail) return false;
    if (userRole === "admin" || userRole === "operator" || userRole === "approver") return true;
    if (userRole === "developer") {
      return !runDetail.run.created_by || runDetail.run.created_by === currentUserId;
    }
    return false;
  }, [runDetail, userRole, currentUserId]);

  const loadPipelinesAndMeta = useCallback(async () => {
    setLoading(true);
    setError(null);
    try {
      const [list, tpls, repoList] = await Promise.all([
        api.listPipelines(),
        api.listPipelineTemplates().catch(() => [] as PipelineStarterTemplate[]),
        api.listRepos().catch(() => [] as RepoSummary[]),
      ]);
      setPipelines(list);
      setTemplates(tpls);
      setRepos(repoList);
      setSelectedPipelineId((prev) => {
        if (prev && list.some((p) => p.id === prev)) return prev;
        return list[0]?.id ?? null;
      });
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to load pipelines");
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    void loadPipelinesAndMeta();
  }, [loadPipelinesAndMeta]);

  const loadRunsForSelected = useCallback(
    async (pipelineId: string, keepRunId?: string | null) => {
      try {
        const list = await api.listRunsForPipeline(pipelineId);
        setRuns(list);
        if (list.length === 0) {
          setSelectedRunId(null);
          setRunDetail(null);
          return;
        }
        const targetId =
          keepRunId && list.some((r) => r.id === keepRunId) ? keepRunId : list[0].id;
        setSelectedRunId(targetId);
        const detail = await api.getPipelineRunDetail(targetId);
        setRunDetail(detail);
      } catch (err) {
        setError(err instanceof Error ? err.message : "Failed to load pipeline runs");
      }
    },
    []
  );

  useEffect(() => {
    if (!selectedPipelineId) {
      setRuns([]);
      setSelectedRunId(null);
      setRunDetail(null);
      return;
    }
    setRunInputsOpen(false);
    const p = pipelines.find((x) => x.id === selectedPipelineId);
    setRunInputsText(formatKeyValueLines(p?.definition.default_inputs ?? {}));
    setSelectedStepKey(p?.definition.steps[0]?.key ?? null);
    void loadRunsForSelected(selectedPipelineId);
  }, [selectedPipelineId]);

  const refreshSelectedRun = useCallback(async () => {
    if (!selectedRunId) return;
    try {
      const detail = await api.getPipelineRunDetail(selectedRunId);
      setRunDetail(detail);
      setRuns((prev) => prev.map((r) => (r.id === detail.run.id ? detail.run : r)));
    } catch {
      // ignore transient poll errors
    }
  }, [selectedRunId]);

  // Live poll while active run is in progress
  useEffect(() => {
    if (!selectedRunId || !isRunActive(runDetail?.run.status)) return;
    const id = window.setInterval(() => {
      void refreshSelectedRun();
    }, 1500);
    return () => window.clearInterval(id);
  }, [selectedRunId, runDetail?.run.status, refreshSelectedRun]);

  const activeDefinition: PipelineDefinition | null =
    runDetail?.pipeline?.definition ?? selectedPipeline?.definition ?? null;

  const layers: string[][] = useMemo(() => {
    if (runDetail && runDetail.layers.length > 0) return runDetail.layers;
    if (activeDefinition) return computeClientLayers(activeDefinition);
    return [];
  }, [runDetail, activeDefinition]);

  const stepDefMap = useMemo(() => {
    const m = new Map<string, PipelineStepDef>();
    for (const s of activeDefinition?.steps ?? []) {
      m.set(s.key, s);
    }
    return m;
  }, [activeDefinition]);

  const stepRunMap = useMemo(() => {
    const m = new Map<string, PipelineStepRun>();
    for (const sr of runDetail?.steps ?? []) {
      m.set(sr.step_key, sr);
    }
    return m;
  }, [runDetail]);

  // Recompute SVG bezier dependency edges whenever layout/layers/steps change
  const recomputeEdges = useCallback(() => {
    const container = graphContainerRef.current;
    if (!container || !activeDefinition) {
      setEdgePaths([]);
      return;
    }
    const cRect = container.getBoundingClientRect();
    const scrollL = container.scrollLeft;
    const scrollT = container.scrollTop;
    setSvgSize({
      w: Math.max(container.scrollWidth, cRect.width),
      h: Math.max(container.scrollHeight, cRect.height),
    });

    const paths: DagEdgePath[] = [];
    for (const step of activeDefinition.steps) {
      const targetEl = nodeRefs.current.get(step.key);
      if (!targetEl) continue;
      const tRect = targetEl.getBoundingClientRect();
      const x2 = tRect.left - cRect.left + scrollL;
      const y2 = tRect.top - cRect.top + scrollT + tRect.height / 2;

      for (const dep of step.depends_on) {
        const srcEl = nodeRefs.current.get(dep.step);
        if (!srcEl) continue;
        const sRect = srcEl.getBoundingClientRect();
        const x1 = sRect.right - cRect.left + scrollL;
        const y1 = sRect.top - cRect.top + scrollT + sRect.height / 2;
        const dx = Math.max(28, Math.abs(x2 - x1) * 0.45);
        const d = `M ${x1} ${y1} C ${x1 + dx} ${y1}, ${x2 - dx} ${y2}, ${x2} ${y2}`;
        const srcStatus = stepRunMap.get(dep.step)?.status;
        const dstStatus = stepRunMap.get(step.key)?.status;
        const active =
          (dep.condition === "on_success" && srcStatus === "succeeded") ||
          (dep.condition === "on_failure" && srcStatus === "failed") ||
          (dep.condition === "always" &&
            (srcStatus === "succeeded" || srcStatus === "failed" || srcStatus === "skipped")) ||
          dstStatus === "running";
        paths.push({
          id: `${dep.step}->${step.key}`,
          d,
          condition: dep.condition,
          active,
          midX: (x1 + x2) / 2,
          midY: (y1 + y2) / 2,
        });
      }
    }
    setEdgePaths(paths);
  }, [activeDefinition, stepRunMap]);

  useLayoutEffect(() => {
    recomputeEdges();
    const el = graphContainerRef.current;
    if (!el || typeof ResizeObserver === "undefined") return;
    const ro = new ResizeObserver(() => recomputeEdges());
    ro.observe(el);
    return () => ro.disconnect();
  }, [recomputeEdges, layers, selectedRunId]);

  const copyText = (key: string, value: string) => {
    void navigator.clipboard.writeText(value);
    setCopiedKey(key);
    window.setTimeout(() => setCopiedKey((prev) => (prev === key ? null : prev)), 1600);
  };

  const openNewPipelineModal = (starter?: PipelineStarterTemplate) => {
    setEditingPipeline(null);
    const tpl = starter ?? templates[0];
    setYamlDraft(
      tpl?.yaml ??
        `name: New Pipeline
description: Multi-stage DAG pipeline
visibility: shared
steps:
  - key: step_one
    name: Step One
    kind: job
    agent: custom-shell
    prompt: |
      echo "Hello from Burl Pipeline"
`
    );
    setRepoOverride(serverInfo?.default_repo_path ?? "");
    setBranchOverride("");
    setProjectId("");
    setScheduleEnabled(Boolean(tpl?.definition.schedule_cron));
    setWebhookEnabled(Boolean(tpl?.definition.webhook_enabled));
    setVisibility(tpl?.definition.visibility ?? "shared");
    setEditorErr(null);
    setEditorOpen(true);
  };

  const openEditPipelineModal = (p: Pipeline) => {
    setEditingPipeline(p);
    setYamlDraft(p.yaml_source ?? "");
    setRepoOverride(p.repo_path ?? "");
    setBranchOverride(p.base_branch ?? "");
    setProjectId(p.project_id ?? "");
    setScheduleEnabled(p.schedule_enabled);
    setWebhookEnabled(p.webhook_enabled);
    setVisibility(p.visibility);
    setEditorErr(null);
    setEditorOpen(true);
  };

  const handleSavePipeline = async (e: FormEvent) => {
    e.preventDefault();
    setSavingPipeline(true);
    setEditorErr(null);
    try {
      const payload = {
        yaml: yamlDraft,
        repo_path: repoOverride.trim() || undefined,
        base_branch: branchOverride.trim() || undefined,
        schedule_enabled: scheduleEnabled,
        webhook_enabled: webhookEnabled,
        visibility,
        project_id: projectId || null,
      };
      const res = editingPipeline
        ? await api.updatePipeline(editingPipeline.id, payload)
        : await api.createPipeline(payload);

      if (res.webhook_secret) {
        setRevealedSecret({ pipelineId: res.pipeline.id, secret: res.webhook_secret });
      }
      setEditorOpen(false);
      setNotice(
        editingPipeline
          ? `Updated pipeline "${res.pipeline.name}"`
          : `Created pipeline "${res.pipeline.name}"`
      );
      await loadPipelinesAndMeta();
      setSelectedPipelineId(res.pipeline.id);
    } catch (err) {
      setEditorErr(err instanceof Error ? err.message : "Failed to save pipeline");
    } finally {
      setSavingPipeline(false);
    }
  };

  const handleDeletePipeline = async (p: Pipeline) => {
    if (!window.confirm(`Delete pipeline "${p.name}" and its run history?`)) return;
    setError(null);
    try {
      await api.deletePipeline(p.id);
      setNotice(`Deleted pipeline "${p.name}"`);
      if (revealedSecret?.pipelineId === p.id) setRevealedSecret(null);
      await loadPipelinesAndMeta();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to delete pipeline");
    }
  };

  const handleImportRepo = async (e: FormEvent) => {
    e.preventDefault();
    setImporting(true);
    setError(null);
    try {
      const target = importRepoPath.trim() || serverInfo?.default_repo_path || ".";
      const imported = await api.importRepoPipelines(target);
      setImportOpen(false);
      setNotice(
        imported.length > 0
          ? `Imported ${imported.length} pipeline(s) from .burl/pipelines/`
          : "No YAML files found in .burl/pipelines/ for that repository"
      );
      await loadPipelinesAndMeta();
      if (imported[0]) {
        setSelectedPipelineId(imported[0].id);
      }
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to import pipelines");
    } finally {
      setImporting(false);
    }
  };

  const handleTriggerRun = async () => {
    if (!selectedPipeline) return;
    setTriggering(true);
    setError(null);
    try {
      const inputs = parseKeyValueLines(runInputsText);
      const detail = await api.triggerPipelineRun(selectedPipeline.id, inputs);
      setRunInputsOpen(false);
      setRunDetail(detail);
      setSelectedRunId(detail.run.id);
      setRuns((prev) => [detail.run, ...prev.filter((r) => r.id !== detail.run.id)]);
      setNotice(`Started pipeline run ${detail.run.id.slice(0, 8)}`);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to start pipeline run");
    } finally {
      setTriggering(false);
    }
  };

  const handleCancelRun = async () => {
    if (!runDetail) return;
    setCancelling(true);
    setError(null);
    try {
      await api.cancelPipelineRun(runDetail.run.id);
      await refreshSelectedRun();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to cancel pipeline run");
    } finally {
      setCancelling(false);
    }
  };

  const handleApproveStep = async (stepKey: string, approved: boolean) => {
    if (!runDetail) return;
    setApprovingStep(stepKey);
    setError(null);
    try {
      await api.approvePipelineStep(runDetail.run.id, stepKey, approved, approvalNotes[stepKey]);
      await refreshSelectedRun();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to resolve approval gate");
    } finally {
      setApprovingStep(null);
    }
  };

  const handleRotateWebhook = async () => {
    if (!selectedPipeline) return;
    setError(null);
    try {
      const res = await api.rotatePipelineWebhook(selectedPipeline.id);
      setRevealedSecret({ pipelineId: res.pipeline.id, secret: res.webhook_secret });
      setPipelines((prev) => prev.map((p) => (p.id === res.pipeline.id ? res.pipeline : p)));
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to rotate webhook secret");
    }
  };

  const handleSelectRun = async (runId: string) => {
    setSelectedRunId(runId);
    try {
      const detail = await api.getPipelineRunDetail(runId);
      setRunDetail(detail);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to load run detail");
    }
  };

  const handleDownloadArtifact = async (art: PipelineArtifact) => {
    try {
      await api.downloadPipelineArtifact(art.id, art.name);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to download artifact");
    }
  };

  const filteredPipelines = useMemo(() => {
    const q = search.trim().toLowerCase();
    if (!q) return pipelines;
    return pipelines.filter(
      (p) =>
        p.name.toLowerCase().includes(q) ||
        (p.description ?? "").toLowerCase().includes(q) ||
        (p.source_path ?? "").toLowerCase().includes(q)
    );
  }, [pipelines, search]);

  const selectedStepDef = selectedStepKey ? stepDefMap.get(selectedStepKey) ?? null : null;
  const selectedStepRun = selectedStepKey ? stepRunMap.get(selectedStepKey) ?? null : null;
  const webhookUrl = selectedPipeline
    ? `${window.location.origin}/api/v1/webhooks/pipelines/${selectedPipeline.id}`
    : "";

  return (
    <div className="flex min-h-0 flex-1 overflow-hidden">
      {/* Left Sidebar: Pipelines list */}
      <aside className="flex w-72 shrink-0 flex-col border-r border-zinc-800/90 bg-zinc-900/60">
        <div className="space-y-2 border-b border-zinc-800/80 p-3">
          <div className="flex items-center justify-between">
            <div className="flex items-center gap-1.5 text-xs font-semibold text-zinc-200">
              <GitFork className="h-3.5 w-3.5 text-amber-400" />
              Pipelines ({pipelines.length})
            </div>
            <div className="flex items-center gap-1">
              <button
                type="button"
                onClick={onOpenMcpSettings}
                className="rounded-md border border-zinc-800 bg-zinc-950 p-1 text-zinc-400 hover:border-zinc-700 hover:text-amber-300"
                title="Configure MCP Servers & Knowledge Sources"
              >
                <Plug className="h-3.5 w-3.5" />
              </button>
              <button
                type="button"
                onClick={() => void loadPipelinesAndMeta()}
                className="rounded-md border border-zinc-800 bg-zinc-950 p-1 text-zinc-400 hover:border-zinc-700 hover:text-zinc-200"
                title="Refresh pipelines"
              >
                <RefreshCw className={`h-3.5 w-3.5 ${loading ? "animate-spin" : ""}`} />
              </button>
            </div>
          </div>

          <input
            value={search}
            onChange={(e) => setSearch(e.target.value)}
            placeholder="Filter pipelines..."
            className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 text-xs text-zinc-200 placeholder-zinc-500 outline-none focus:border-amber-400/70"
          />

          {canCreate && (
            <div className="flex items-center gap-1.5">
              <button
                type="button"
                onClick={() => openNewPipelineModal()}
                className="flex-1 inline-flex items-center justify-center gap-1.5 rounded-md bg-amber-400 px-2.5 py-1.5 text-xs font-semibold text-zinc-950 hover:bg-amber-300"
              >
                <Plus className="h-3.5 w-3.5" />
                New Pipeline
              </button>
              <button
                type="button"
                onClick={() => {
                  setImportRepoPath(serverInfo?.default_repo_path ?? "");
                  setImportOpen(true);
                }}
                className="inline-flex items-center gap-1 rounded-md border border-zinc-700 bg-zinc-950 px-2 py-1.5 text-[11px] font-medium text-zinc-300 hover:border-zinc-600 hover:text-zinc-100"
                title="Import .burl/pipelines/*.yaml from a Git repo"
              >
                <FolderGit2 className="h-3.5 w-3.5 text-amber-400" />
                Import
              </button>
            </div>
          )}
        </div>

        <div className="flex-1 overflow-y-auto p-2 space-y-1.5">
          {loading && pipelines.length === 0 ? (
            <div className="flex items-center justify-center py-8 text-xs text-zinc-500">
              <Loader2 className="mr-2 h-4 w-4 animate-spin" />
              Loading pipelines…
            </div>
          ) : filteredPipelines.length === 0 ? (
            <div className="rounded-lg border border-dashed border-zinc-800 p-4 text-center space-y-2">
              <p className="text-xs text-zinc-400">No pipelines yet.</p>
              <p className="text-[11px] text-zinc-500">
                Create one from a starter template (RAG, Issue-to-PR, Maintenance) or import{" "}
                <code className="text-zinc-300">.burl/pipelines/*.yaml</code>.
              </p>
            </div>
          ) : (
            filteredPipelines.map((p) => {
              const active = p.id === selectedPipelineId;
              return (
                <button
                  key={p.id}
                  type="button"
                  onClick={() => setSelectedPipelineId(p.id)}
                  className={`w-full rounded-lg border p-2.5 text-left transition ${
                    active
                      ? "border-amber-400/50 bg-zinc-800/80 shadow-xs"
                      : "border-zinc-800/80 bg-zinc-950/50 hover:border-zinc-700 hover:bg-zinc-900"
                  }`}
                >
                  <div className="flex items-center justify-between gap-1.5">
                    <span className="truncate text-xs font-semibold text-zinc-100">{p.name}</span>
                    {p.visibility === "private" && (
                      <Lock className="h-3 w-3 shrink-0 text-zinc-500" />
                    )}
                  </div>
                  {p.description && (
                    <p className="mt-0.5 line-clamp-2 text-[11px] text-zinc-400">{p.description}</p>
                  )}
                  <div className="mt-2 flex flex-wrap items-center gap-1.5 text-[10px] text-zinc-500">
                    <span className="inline-flex items-center gap-0.5 rounded bg-zinc-900 px-1.5 py-0.5 font-mono text-zinc-300">
                      <Layers className="h-2.5 w-2.5 text-amber-400" />
                      {p.definition.steps.length} stages
                    </span>
                    {p.schedule_cron && p.schedule_enabled && (
                      <span className="inline-flex items-center gap-0.5 rounded bg-sky-500/10 px-1.5 py-0.5 font-mono text-sky-300">
                        <CalendarClock className="h-2.5 w-2.5" />
                        {p.schedule_cron}
                      </span>
                    )}
                    {p.webhook_enabled && (
                      <span className="inline-flex items-center gap-0.5 rounded bg-emerald-500/10 px-1.5 py-0.5 text-emerald-300">
                        <Webhook className="h-2.5 w-2.5" />
                        hook
                      </span>
                    )}
                  </div>
                  {p.last_run_at && (
                    <div className="mt-1.5 text-[10px] text-zinc-500">
                      Last run {formatRelativeTime(p.last_run_at, nowMs)}
                    </div>
                  )}
                </button>
              );
            })
          )}
        </div>
      </aside>

      {/* Main Content Area */}
      <main className="flex min-w-0 flex-1 flex-col overflow-hidden bg-zinc-950">
        {(error || notice) && (
          <div className="border-b border-zinc-800 px-4 py-2 space-y-1.5">
            {error && (
              <div className="flex items-center justify-between gap-2 rounded-md border border-rose-500/30 bg-rose-500/10 px-3 py-1.5 text-xs text-rose-200">
                <span className="flex items-center gap-1.5">
                  <AlertCircle className="h-3.5 w-3.5 shrink-0" />
                  {error}
                </span>
                <button type="button" onClick={() => setError(null)}>
                  <X className="h-3.5 w-3.5" />
                </button>
              </div>
            )}
            {notice && (
              <div className="flex items-center justify-between gap-2 rounded-md border border-emerald-500/30 bg-emerald-500/10 px-3 py-1.5 text-xs text-emerald-200">
                <span className="flex items-center gap-1.5">
                  <CheckCircle2 className="h-3.5 w-3.5 shrink-0" />
                  {notice}
                </span>
                <button type="button" onClick={() => setNotice(null)}>
                  <X className="h-3.5 w-3.5" />
                </button>
              </div>
            )}
          </div>
        )}

        {!selectedPipeline ? (
          <div className="flex flex-1 flex-col items-center justify-center p-8 text-center">
            <div className="max-w-lg space-y-4">
              <div className="mx-auto flex h-12 w-12 items-center justify-center rounded-xl border border-amber-400/30 bg-amber-400/10 text-amber-400">
                <GitFork className="h-6 w-6" />
              </div>
              <h2 className="text-lg font-semibold text-zinc-100">
                Job Pipelines (DAGs), Artifacts & RAG Workflows
              </h2>
              <p className="text-xs leading-relaxed text-zinc-400">
                Compose multi-stage agentic jobs with parallel fan-out/fan-in, conditional edges (
                <code className="text-zinc-300">on_success</code> /{" "}
                <code className="text-zinc-300">on_failure</code> /{" "}
                <code className="text-zinc-300">always</code>), standalone Approval Gates,
                automatically staged Artifacts, UTC Cron schedules, HMAC-signed Webhooks, and
                wired MCP / Vector Knowledge Sources.
              </p>

              {templates.length > 0 && canCreate && (
                <div className="grid grid-cols-1 gap-2 pt-2 text-left sm:grid-cols-3">
                  {templates.map((tpl) => (
                    <button
                      key={tpl.id}
                      type="button"
                      onClick={() => openNewPipelineModal(tpl)}
                      className="rounded-lg border border-zinc-800 bg-zinc-900/70 p-3 hover:border-amber-400/50 hover:bg-zinc-900 transition space-y-1.5"
                    >
                      <span className="inline-flex items-center gap-1 rounded bg-amber-400/10 px-1.5 py-0.5 text-[10px] font-medium text-amber-300">
                        <Sparkles className="h-2.5 w-2.5" />
                        {tpl.category}
                      </span>
                      <div className="text-xs font-semibold text-zinc-100">{tpl.name}</div>
                      <p className="line-clamp-3 text-[11px] text-zinc-400">{tpl.description}</p>
                    </button>
                  ))}
                </div>
              )}
            </div>
          </div>
        ) : (
          <div className="flex min-h-0 flex-1 flex-col overflow-hidden">
            {/* Pipeline Header */}
            <div className="border-b border-zinc-800/90 bg-zinc-900/50 px-5 py-3.5 space-y-2.5">
              <div className="flex flex-wrap items-start justify-between gap-3">
                <div className="min-w-0 space-y-1">
                  <div className="flex flex-wrap items-center gap-2">
                    <h1 className="text-base font-semibold text-zinc-100">
                      {selectedPipeline.name}
                    </h1>
                    {selectedPipeline.source_path && (
                      <span className="inline-flex items-center gap-1 rounded border border-zinc-700 bg-zinc-950 px-2 py-0.5 font-mono text-[10px] text-zinc-400">
                        <FileCode2 className="h-3 w-3 text-amber-400" />
                        {selectedPipeline.source_path}
                      </span>
                    )}
                    {selectedPipeline.schedule_cron && (
                      <span
                        className={`inline-flex items-center gap-1 rounded border px-2 py-0.5 font-mono text-[10px] ${
                          selectedPipeline.schedule_enabled
                            ? "border-sky-500/30 bg-sky-500/10 text-sky-300"
                            : "border-zinc-700 bg-zinc-900 text-zinc-500"
                        }`}
                      >
                        <CalendarClock className="h-3 w-3" />
                        {selectedPipeline.schedule_cron} UTC
                        {selectedPipeline.next_run_at && selectedPipeline.schedule_enabled
                          ? ` · next ${formatFutureTime(selectedPipeline.next_run_at, nowMs)}`
                          : ""}
                      </span>
                    )}
                    {selectedPipeline.repo_path && (
                      <span className="inline-flex items-center gap-1 rounded border border-zinc-800 bg-zinc-950 px-2 py-0.5 font-mono text-[10px] text-zinc-400">
                        <GitBranch className="h-3 w-3" />
                        {selectedPipeline.repo_path}
                        {selectedPipeline.base_branch ? ` (${selectedPipeline.base_branch})` : ""}
                      </span>
                    )}
                  </div>
                  {selectedPipeline.description && (
                    <p className="text-xs text-zinc-400">{selectedPipeline.description}</p>
                  )}
                </div>

                <div className="flex shrink-0 flex-wrap items-center gap-1.5">
                  {canCreate && (
                    <>
                      <button
                        type="button"
                        onClick={() => void handleTriggerRun()}
                        disabled={triggering}
                        className="inline-flex items-center gap-1.5 rounded-md bg-amber-400 px-3 py-1.5 text-xs font-semibold text-zinc-950 hover:bg-amber-300 disabled:opacity-50"
                      >
                        {triggering ? (
                          <Loader2 className="h-3.5 w-3.5 animate-spin" />
                        ) : (
                          <Play className="h-3.5 w-3.5" />
                        )}
                        Run Now
                      </button>
                      <button
                        type="button"
                        onClick={() => setRunInputsOpen((v) => !v)}
                        className={`rounded-md border px-2.5 py-1.5 text-xs font-medium transition ${
                          runInputsOpen
                            ? "border-amber-400/50 bg-amber-400/10 text-amber-300"
                            : "border-zinc-700 bg-zinc-950 text-zinc-300 hover:bg-zinc-900"
                        }`}
                      >
                        Run with Inputs
                      </button>
                    </>
                  )}
                  {canWriteSelectedPipeline && (
                    <>
                      <button
                        type="button"
                        onClick={() => openEditPipelineModal(selectedPipeline)}
                        className="inline-flex items-center gap-1 rounded-md border border-zinc-700 bg-zinc-950 px-2.5 py-1.5 text-xs text-zinc-300 hover:bg-zinc-900"
                      >
                        <Pencil className="h-3.5 w-3.5" />
                        Edit YAML
                      </button>
                      <button
                        type="button"
                        onClick={() => void handleDeletePipeline(selectedPipeline)}
                        className="rounded-md border border-zinc-800 bg-zinc-950 p-1.5 text-zinc-400 hover:border-rose-500/40 hover:text-rose-300"
                        title="Delete pipeline"
                      >
                        <Trash2 className="h-3.5 w-3.5" />
                      </button>
                    </>
                  )}
                </div>
              </div>

              {/* Webhook info bar */}
              {selectedPipeline.webhook_enabled && (
                <div className="flex flex-wrap items-center justify-between gap-2 rounded-md border border-zinc-800 bg-zinc-950/70 px-3 py-1.5 text-[11px]">
                  <div className="flex min-w-0 items-center gap-2">
                    <Webhook className="h-3.5 w-3.5 shrink-0 text-emerald-400" />
                    <span className="text-zinc-400">Inbound Webhook:</span>
                    <code className="truncate font-mono text-zinc-200">{webhookUrl}</code>
                    <button
                      type="button"
                      onClick={() => copyText("webhook-url", webhookUrl)}
                      className="inline-flex items-center gap-1 rounded border border-zinc-700 px-1.5 py-0.5 text-[10px] text-zinc-300 hover:bg-zinc-800"
                    >
                      {copiedKey === "webhook-url" ? (
                        <Check className="h-2.5 w-2.5 text-emerald-400" />
                      ) : (
                        <Copy className="h-2.5 w-2.5" />
                      )}
                      Copy URL
                    </button>
                  </div>
                  {canWriteSelectedPipeline && (
                    <button
                      type="button"
                      onClick={() => void handleRotateWebhook()}
                      className="inline-flex items-center gap-1 rounded border border-zinc-700 px-2 py-0.5 text-[10px] text-zinc-300 hover:border-amber-400/40 hover:text-amber-300"
                    >
                      <RotateCw className="h-2.5 w-2.5" />
                      Rotate HMAC Secret
                    </button>
                  )}
                </div>
              )}

              {/* One-time webhook secret banner */}
              {revealedSecret && revealedSecret.pipelineId === selectedPipeline.id && (
                <div className="flex flex-wrap items-center justify-between gap-2 rounded-md border border-amber-400/40 bg-amber-400/10 px-3 py-2 text-xs text-amber-100">
                  <div className="space-y-0.5">
                    <div className="flex items-center gap-1.5 font-semibold text-amber-300">
                      <KeyRound className="h-3.5 w-3.5" />
                      Webhook HMAC Secret (shown once — copy now!)
                    </div>
                    <div className="font-mono text-[11px] break-all text-zinc-100">
                      {revealedSecret.secret}
                    </div>
                    <div className="text-[10px] text-amber-200/80">
                      Sign POST requests with{" "}
                      <code>X-Hub-Signature-256: sha256=&lt;hmac_sha256_hex&gt;</code>
                    </div>
                  </div>
                  <div className="flex items-center gap-1.5">
                    <button
                      type="button"
                      onClick={() => copyText("webhook-secret", revealedSecret.secret)}
                      className="inline-flex items-center gap-1 rounded bg-amber-400 px-2.5 py-1 text-[11px] font-semibold text-zinc-950 hover:bg-amber-300"
                    >
                      {copiedKey === "webhook-secret" ? (
                        <Check className="h-3 w-3" />
                      ) : (
                        <Copy className="h-3 w-3" />
                      )}
                      Copy Secret
                    </button>
                    <button
                      type="button"
                      onClick={() => setRevealedSecret(null)}
                      className="rounded p-1 text-amber-200 hover:bg-amber-400/20"
                    >
                      <X className="h-3.5 w-3.5" />
                    </button>
                  </div>
                </div>
              )}

              {/* Run with Inputs expandable bar */}
              {runInputsOpen && (
                <div className="rounded-md border border-zinc-800 bg-zinc-950 p-3 space-y-2">
                  <div className="flex items-center justify-between">
                    <span className="text-[11px] font-medium text-zinc-300">
                      Run Inputs (<code>KEY=VALUE</code> per line, interpolated via{" "}
                      <code className="text-amber-300">{"{{inputs.KEY}}"}</code>)
                    </span>
                    <button
                      type="button"
                      onClick={() => setRunInputsOpen(false)}
                      className="text-zinc-500 hover:text-zinc-300"
                    >
                      <X className="h-3.5 w-3.5" />
                    </button>
                  </div>
                  <textarea
                    rows={3}
                    value={runInputsText}
                    onChange={(e) => setRunInputsText(e.target.value)}
                    placeholder="docs_dir=docs&#10;eval_top_k=5"
                    className="w-full rounded border border-zinc-700 bg-zinc-900 px-2.5 py-1.5 font-mono text-xs text-zinc-100 outline-none focus:border-amber-400"
                  />
                  <div className="flex justify-end">
                    <button
                      type="button"
                      onClick={() => void handleTriggerRun()}
                      disabled={triggering}
                      className="inline-flex items-center gap-1.5 rounded-md bg-amber-400 px-3 py-1.5 text-xs font-semibold text-zinc-950 hover:bg-amber-300 disabled:opacity-50"
                    >
                      {triggering ? (
                        <Loader2 className="h-3.5 w-3.5 animate-spin" />
                      ) : (
                        <Play className="h-3.5 w-3.5" />
                      )}
                      Launch Run
                    </button>
                  </div>
                </div>
              )}

              {/* Run Switcher Strip */}
              <div className="flex flex-wrap items-center justify-between gap-2 pt-0.5">
                <div className="flex flex-wrap items-center gap-2 text-xs">
                  <span className="text-[11px] font-medium text-zinc-400">Run History:</span>
                  {runs.length === 0 ? (
                    <span className="text-[11px] text-zinc-500">
                      No runs yet — showing pipeline DAG preview
                    </span>
                  ) : (
                    <select
                      value={selectedRunId ?? ""}
                      onChange={(e) => void handleSelectRun(e.target.value)}
                      className="rounded-md border border-zinc-700 bg-zinc-950 px-2.5 py-1 font-mono text-[11px] text-zinc-200 outline-none focus:border-amber-400"
                    >
                      {runs.map((r) => (
                        <option key={r.id} value={r.id}>
                          #{r.id.slice(0, 8)} · {r.status} · {r.trigger_kind} ·{" "}
                          {formatRelativeTime(r.created_at, nowMs)}
                        </option>
                      ))}
                    </select>
                  )}

                  {runDetail && (
                    <>
                      <span
                        className={`inline-flex items-center gap-1 rounded-full border px-2 py-0.5 text-[10px] font-semibold uppercase tracking-wide ${statusPillClasses(
                          runDetail.run.status
                        )}`}
                      >
                        {isRunActive(runDetail.run.status) && (
                          <Loader2 className="h-2.5 w-2.5 animate-spin" />
                        )}
                        {statusLabel(runDetail.run.status)}
                      </span>
                      <span className="rounded bg-zinc-800 px-1.5 py-0.5 font-mono text-[10px] text-zinc-300">
                        {runDetail.run.trigger_kind}
                      </span>
                      {runDetail.run.trigger_actor && (
                        <span className="text-[11px] text-zinc-400">
                          by {runDetail.run.trigger_actor}
                        </span>
                      )}
                    </>
                  )}
                </div>

                <div className="flex items-center gap-1.5">
                  {runDetail && isRunActive(runDetail.run.status) && canApproveOrCancelRun && (
                    <button
                      type="button"
                      onClick={() => void handleCancelRun()}
                      disabled={cancelling}
                      className="inline-flex items-center gap-1 rounded-md border border-rose-500/40 bg-rose-500/10 px-2.5 py-1 text-[11px] font-medium text-rose-300 hover:bg-rose-500/20 disabled:opacity-50"
                    >
                      <Square className="h-3 w-3" />
                      Cancel Run
                    </button>
                  )}
                  {selectedRunId && (
                    <button
                      type="button"
                      onClick={() => void refreshSelectedRun()}
                      className="inline-flex items-center gap-1 rounded-md border border-zinc-800 bg-zinc-950 px-2 py-1 text-[11px] text-zinc-400 hover:border-zinc-700 hover:text-zinc-200"
                    >
                      <RefreshCw className="h-3 w-3" />
                      Refresh
                    </button>
                  )}
                </div>
              </div>
            </div>

            {/* Interactive DAG Graph View */}
            <div className="relative min-h-[260px] flex-1 overflow-auto bg-[radial-gradient(#27272a_1px,transparent_1px)] [background-size:18px_18px] p-6">
              <div ref={graphContainerRef} className="relative inline-flex min-w-full items-start gap-12 pb-4">
                {/* SVG Dependency Edges */}
                <svg
                  width={svgSize.w}
                  height={svgSize.h}
                  className="pointer-events-none absolute inset-0 overflow-visible"
                >
                  <defs>
                    <marker
                      id="burl-arrow-success"
                      markerWidth="8"
                      markerHeight="8"
                      refX="6"
                      refY="3"
                      orient="auto"
                    >
                      <path d="M0,0 L0,6 L7,3 z" fill="#34d399" />
                    </marker>
                    <marker
                      id="burl-arrow-muted"
                      markerWidth="8"
                      markerHeight="8"
                      refX="6"
                      refY="3"
                      orient="auto"
                    >
                      <path d="M0,0 L0,6 L7,3 z" fill="#52525b" />
                    </marker>
                    <marker
                      id="burl-arrow-failure"
                      markerWidth="8"
                      markerHeight="8"
                      refX="6"
                      refY="3"
                      orient="auto"
                    >
                      <path d="M0,0 L0,6 L7,3 z" fill="#fb7185" />
                    </marker>
                    <marker
                      id="burl-arrow-always"
                      markerWidth="8"
                      markerHeight="8"
                      refX="6"
                      refY="3"
                      orient="auto"
                    >
                      <path d="M0,0 L0,6 L7,3 z" fill="#fbbf24" />
                    </marker>
                  </defs>
                  {edgePaths.map((e) => {
                    const stroke =
                      e.condition === "on_failure"
                        ? "#fb7185"
                        : e.condition === "always"
                          ? "#fbbf24"
                          : e.active
                            ? "#34d399"
                            : "#52525b";
                    const marker =
                      e.condition === "on_failure"
                        ? "url(#burl-arrow-failure)"
                        : e.condition === "always"
                          ? "url(#burl-arrow-always)"
                          : e.active
                            ? "url(#burl-arrow-success)"
                            : "url(#burl-arrow-muted)";
                    const dash =
                      e.condition === "on_failure"
                        ? "5 4"
                        : e.condition === "always"
                          ? "2 4"
                          : undefined;
                    return (
                      <g key={e.id}>
                        <path
                          d={e.d}
                          fill="none"
                          stroke={stroke}
                          strokeWidth={e.active ? 2.2 : 1.5}
                          strokeDasharray={dash}
                          markerEnd={marker}
                          opacity={e.active ? 0.95 : 0.65}
                        />
                        {e.condition !== "on_success" && (
                          <text
                            x={e.midX}
                            y={e.midY - 6}
                            textAnchor="middle"
                            className="fill-zinc-400 font-mono text-[9px]"
                          >
                            {e.condition}
                          </text>
                        )}
                      </g>
                    );
                  })}
                </svg>

                {/* Layered Topological Columns */}
                {layers.map((layerKeys, colIdx) => (
                  <div
                    key={colIdx}
                    className="relative z-10 flex w-64 shrink-0 flex-col gap-4"
                  >
                    <div className="text-[10px] font-semibold uppercase tracking-wider text-zinc-500">
                      Stage {colIdx + 1}
                      {layerKeys.length > 1 ? ` · ${layerKeys.length} parallel` : ""}
                    </div>

                    {layerKeys.map((key) => {
                      const def = stepDefMap.get(key);
                      const sr = stepRunMap.get(key);
                      const isSelected = selectedStepKey === key;
                      const isApproval = (def?.kind ?? sr?.kind) === "approval";
                      const st = sr?.status;

                      return (
                        <div
                          key={key}
                          ref={(el) => {
                            if (el) nodeRefs.current.set(key, el);
                            else nodeRefs.current.delete(key);
                          }}
                          onClick={() => {
                            setSelectedStepKey(key);
                            setBottomTab("step");
                          }}
                          className={`cursor-pointer rounded-xl border p-3 transition shadow-sm ${
                            isSelected
                              ? "border-amber-400/80 bg-zinc-900 ring-1 ring-amber-400/30"
                              : st === "waiting_for_approval"
                                ? "border-amber-500/60 bg-zinc-900/95"
                                : st === "failed"
                                  ? "border-rose-500/50 bg-zinc-900/95"
                                  : st === "succeeded"
                                    ? "border-emerald-500/40 bg-zinc-900/95"
                                    : st === "running"
                                      ? "border-sky-500/50 bg-zinc-900/95"
                                      : "border-zinc-800 bg-zinc-900/90 hover:border-zinc-700"
                          }`}
                        >
                          <div className="flex items-start justify-between gap-2">
                            <div className="min-w-0 flex items-center gap-1.5">
                              {isApproval ? (
                                <ShieldCheck className="h-4 w-4 shrink-0 text-amber-400" />
                              ) : (
                                <Cpu className="h-4 w-4 shrink-0 text-sky-400" />
                              )}
                              <div className="min-w-0">
                                <div className="truncate text-xs font-semibold text-zinc-100">
                                  {def?.name ?? sr?.step_name ?? key}
                                </div>
                                <div className="truncate font-mono text-[10px] text-zinc-500">
                                  {key}
                                </div>
                              </div>
                            </div>

                            {st && (
                              <span
                                className={`shrink-0 rounded-full border px-1.5 py-0.5 text-[9px] font-semibold uppercase ${statusPillClasses(
                                  st
                                )}`}
                              >
                                {statusLabel(st)}
                              </span>
                            )}
                          </div>

                          {/* Metadata pills */}
                          <div className="mt-2 flex flex-wrap items-center gap-1 text-[10px]">
                            {isApproval ? (
                              <span className="rounded bg-amber-500/10 px-1.5 py-0.5 text-amber-300">
                                approval gate
                              </span>
                            ) : (
                              <span className="rounded bg-zinc-800 px-1.5 py-0.5 font-mono text-zinc-300">
                                {def?.agent ?? "job"}
                              </span>
                            )}
                            {sr && sr.attempt > 1 && (
                              <span className="rounded bg-amber-500/10 px-1.5 py-0.5 font-mono text-amber-300">
                                attempt {sr.attempt}/{sr.max_retries + 1}
                              </span>
                            )}
                            {def?.container_image && (
                              <span
                                className="max-w-[140px] truncate rounded bg-zinc-800/80 px-1.5 py-0.5 font-mono text-zinc-400"
                                title={def.container_image}
                              >
                                {def.container_image}
                              </span>
                            )}
                            {def?.resources?.cpu_limit && (
                              <span className="rounded bg-zinc-800/80 px-1.5 py-0.5 font-mono text-zinc-400">
                                {def.resources.cpu_limit} CPU
                              </span>
                            )}
                          </div>

                          {/* Jump to Job IDE */}
                          {sr?.job_id && (
                            <button
                              type="button"
                              onClick={(e) => {
                                e.stopPropagation();
                                onOpenJob(sr.job_id!);
                              }}
                              className="mt-2.5 flex w-full items-center justify-between rounded-md border border-zinc-700/90 bg-zinc-950 px-2 py-1 text-[11px] font-medium text-amber-300 hover:border-amber-400/60 hover:bg-zinc-900"
                            >
                              <span>Open Job Timeline / Diff</span>
                              <ArrowUpRight className="h-3.5 w-3.5" />
                            </button>
                          )}

                          {/* Inline Approval Gate Controls */}
                          {isApproval && st === "waiting_for_approval" && canApproveOrCancelRun && (
                            <div
                              className="mt-2.5 space-y-2 rounded-lg border border-amber-500/30 bg-amber-500/5 p-2"
                              onClick={(e) => e.stopPropagation()}
                            >
                              {def?.approval_message && (
                                <p className="text-[11px] text-amber-200/90">
                                  {def.approval_message}
                                </p>
                              )}
                              <input
                                value={approvalNotes[key] ?? ""}
                                onChange={(e) =>
                                  setApprovalNotes((prev) => ({ ...prev, [key]: e.target.value }))
                                }
                                placeholder="Optional approval note..."
                                className="w-full rounded border border-zinc-700 bg-zinc-950 px-2 py-1 text-[11px] text-zinc-100 outline-none focus:border-amber-400"
                              />
                              <div className="flex items-center gap-1.5">
                                <button
                                  type="button"
                                  disabled={approvingStep === key}
                                  onClick={() => void handleApproveStep(key, true)}
                                  className="flex-1 inline-flex items-center justify-center gap-1 rounded bg-emerald-500 px-2 py-1 text-[11px] font-semibold text-zinc-950 hover:bg-emerald-400 disabled:opacity-50"
                                >
                                  <Check className="h-3 w-3" />
                                  Approve
                                </button>
                                <button
                                  type="button"
                                  disabled={approvingStep === key}
                                  onClick={() => void handleApproveStep(key, false)}
                                  className="flex-1 inline-flex items-center justify-center gap-1 rounded bg-rose-500/20 border border-rose-500/40 px-2 py-1 text-[11px] font-semibold text-rose-200 hover:bg-rose-500/30 disabled:opacity-50"
                                >
                                  <XCircle className="h-3 w-3" />
                                  Deny
                                </button>
                              </div>
                            </div>
                          )}
                        </div>
                      );
                    })}
                  </div>
                ))}
              </div>
            </div>

            {/* Bottom Inspector Drawer */}
            <div className="flex h-64 shrink-0 flex-col border-t border-zinc-800 bg-zinc-900/70">
              <div className="flex items-center justify-between border-b border-zinc-800 px-4 py-1.5 text-xs">
                <div className="flex items-center gap-1">
                  <button
                    type="button"
                    onClick={() => setBottomTab("step")}
                    className={`inline-flex items-center gap-1.5 rounded-md px-2.5 py-1 font-medium ${
                      bottomTab === "step"
                        ? "bg-zinc-800 text-amber-300"
                        : "text-zinc-400 hover:text-zinc-200"
                    }`}
                  >
                    <Cpu className="h-3.5 w-3.5" />
                    Step Inspector
                    {selectedStepKey ? `: ${selectedStepKey}` : ""}
                  </button>
                  <button
                    type="button"
                    onClick={() => setBottomTab("artifacts")}
                    className={`inline-flex items-center gap-1.5 rounded-md px-2.5 py-1 font-medium ${
                      bottomTab === "artifacts"
                        ? "bg-zinc-800 text-amber-300"
                        : "text-zinc-400 hover:text-zinc-200"
                    }`}
                  >
                    <Package className="h-3.5 w-3.5" />
                    Artifacts ({runDetail?.artifacts.length ?? 0})
                  </button>
                  <button
                    type="button"
                    onClick={() => setBottomTab("yaml")}
                    className={`inline-flex items-center gap-1.5 rounded-md px-2.5 py-1 font-medium ${
                      bottomTab === "yaml"
                        ? "bg-zinc-800 text-amber-300"
                        : "text-zinc-400 hover:text-zinc-200"
                    }`}
                  >
                    <FileCode2 className="h-3.5 w-3.5" />
                    YAML Definition
                  </button>
                </div>

                {runDetail?.run.error_message && (
                  <span className="truncate text-[11px] text-rose-300">
                    <ShieldAlert className="mr-1 inline h-3 w-3" />
                    {runDetail.run.error_message}
                  </span>
                )}
              </div>

              <div className="flex-1 overflow-y-auto p-4 text-xs">
                {/* STEP INSPECTOR */}
                {bottomTab === "step" && (
                  selectedStepDef ? (
                    <div className="grid grid-cols-1 gap-4 lg:grid-cols-2">
                      <div className="space-y-2">
                        <div className="flex items-center justify-between">
                          <div className="font-semibold text-zinc-100">
                            {selectedStepDef.name}{" "}
                            <span className="font-mono text-[11px] font-normal text-zinc-500">
                              ({selectedStepDef.key})
                            </span>
                          </div>
                          {selectedStepRun?.job_id && (
                            <button
                              type="button"
                              onClick={() => onOpenJob(selectedStepRun.job_id!)}
                              className="inline-flex items-center gap-1 rounded border border-amber-400/40 bg-amber-400/10 px-2 py-0.5 text-[11px] font-medium text-amber-300 hover:bg-amber-400/20"
                            >
                              Open Job in IDE
                              <ExternalLink className="h-3 w-3" />
                            </button>
                          )}
                        </div>

                        <div className="flex flex-wrap gap-1.5 text-[11px] text-zinc-400">
                          <span>
                            Kind: <strong className="text-zinc-200">{selectedStepDef.kind}</strong>
                          </span>
                          {selectedStepDef.kind === "job" && (
                            <span>
                              · Agent:{" "}
                              <strong className="font-mono text-zinc-200">
                                {selectedStepDef.agent}
                              </strong>
                            </span>
                          )}
                          {selectedStepDef.max_retries > 0 && (
                            <span>
                              · Retries:{" "}
                              <strong className="text-zinc-200">{selectedStepDef.max_retries}</strong>
                            </span>
                          )}
                          {selectedStepDef.depends_on.length > 0 && (
                            <span>
                              · Depends on:{" "}
                              <strong className="font-mono text-zinc-200">
                                {selectedStepDef.depends_on
                                  .map((d) =>
                                    d.condition === "on_success"
                                      ? d.step
                                      : `${d.step} (${d.condition})`
                                  )
                                  .join(", ")}
                              </strong>
                            </span>
                          )}
                        </div>

                        {selectedStepDef.kind === "approval" ? (
                          <div className="rounded-md border border-zinc-800 bg-zinc-950 p-2.5 text-zinc-300">
                            {selectedStepDef.approval_message ||
                              "Waiting for human approval before continuing downstream stages."}
                            {selectedStepRun?.approved_by_name && (
                              <div className="mt-2 border-t border-zinc-800 pt-1.5 text-[11px] text-zinc-400">
                                Resolved by{" "}
                                <strong className="text-zinc-200">
                                  {selectedStepRun.approved_by_name}
                                </strong>
                                {selectedStepRun.approval_note
                                  ? ` — "${selectedStepRun.approval_note}"`
                                  : ""}
                              </div>
                            )}
                          </div>
                        ) : (
                          <pre className="max-h-32 overflow-auto rounded-md border border-zinc-800 bg-zinc-950 p-2.5 font-mono text-[11px] text-zinc-300 whitespace-pre-wrap">
                            {selectedStepDef.prompt}
                          </pre>
                        )}
                      </div>

                      <div className="space-y-2">
                        <div className="flex items-center justify-between">
                          <span className="font-semibold text-zinc-200">
                            Structured Step Outputs (<code>$BURL_STEP_OUTPUT_FILE</code>)
                          </span>
                          {selectedStepRun?.started_at && (
                            <span className="inline-flex items-center gap-1 text-[11px] text-zinc-500">
                              <Clock className="h-3 w-3" />
                              {formatRelativeTime(selectedStepRun.started_at, nowMs)}
                            </span>
                          )}
                        </div>
                        {selectedStepRun?.error_message && (
                          <div className="rounded border border-rose-500/30 bg-rose-500/10 p-2 text-[11px] text-rose-200">
                            {selectedStepRun.error_message}
                          </div>
                        )}
                        <pre className="max-h-36 overflow-auto rounded-md border border-zinc-800 bg-zinc-950 p-2.5 font-mono text-[11px] text-emerald-300">
                          {selectedStepRun &&
                          selectedStepRun.outputs &&
                          Object.keys(selectedStepRun.outputs).length > 0
                            ? JSON.stringify(selectedStepRun.outputs, null, 2)
                            : "{}"}
                        </pre>
                      </div>
                    </div>
                  ) : (
                    <div className="text-zinc-500">
                      Click any node in the DAG graph above to inspect its configuration and JSON
                      outputs.
                    </div>
                  )
                )}

                {/* ARTIFACTS */}
                {bottomTab === "artifacts" && (
                  !runDetail || runDetail.artifacts.length === 0 ? (
                    <div className="text-zinc-500">
                      No artifacts harvested for this run yet. Write files to{" "}
                      <code className="text-zinc-300">$BURL_ARTIFACT_DIR</code> or list paths under{" "}
                      <code className="text-zinc-300">output_artifacts:</code> in your pipeline
                      YAML.
                    </div>
                  ) : (
                    <div className="overflow-x-auto">
                      <table className="w-full text-left font-mono text-[11px]">
                        <thead>
                          <tr className="border-b border-zinc-800 text-zinc-500">
                            <th className="py-1.5 pr-3">Stage</th>
                            <th className="py-1.5 pr-3">Artifact</th>
                            <th className="py-1.5 pr-3">Type</th>
                            <th className="py-1.5 pr-3">Size</th>
                            <th className="py-1.5 pr-3">Storage</th>
                            <th className="py-1.5 pr-3">SHA-256</th>
                            <th className="py-1.5 text-right">Action</th>
                          </tr>
                        </thead>
                        <tbody className="divide-y divide-zinc-800/70">
                          {runDetail.artifacts.map((a) => (
                            <tr key={a.id} className="hover:bg-zinc-950/60">
                              <td className="py-2 pr-3 text-amber-300">{a.step_key}</td>
                              <td className="py-2 pr-3 text-zinc-100">{a.name}</td>
                              <td className="py-2 pr-3 text-zinc-400">{a.content_type}</td>
                              <td className="py-2 pr-3 text-zinc-300">
                                {formatBytes(a.size_bytes)}
                              </td>
                              <td className="py-2 pr-3">
                                <span className="rounded bg-zinc-800 px-1.5 py-0.5 text-[10px] text-zinc-300">
                                  {a.storage_kind}
                                </span>
                              </td>
                              <td className="py-2 pr-3 text-zinc-500" title={a.sha256}>
                                {a.sha256.slice(0, 12)}…
                              </td>
                              <td className="py-2 text-right">
                                <button
                                  type="button"
                                  onClick={() => void handleDownloadArtifact(a)}
                                  className="inline-flex items-center gap-1 rounded border border-zinc-700 bg-zinc-950 px-2 py-0.5 text-[11px] text-zinc-200 hover:border-amber-400/50 hover:text-amber-300"
                                >
                                  <Download className="h-3 w-3" />
                                  Download
                                </button>
                              </td>
                            </tr>
                          ))}
                        </tbody>
                      </table>
                    </div>
                  )
                )}

                {/* YAML PREVIEW */}
                {bottomTab === "yaml" && (
                  <pre className="overflow-auto rounded-md border border-zinc-800 bg-zinc-950 p-3 font-mono text-[11px] text-zinc-300 whitespace-pre">
                    {selectedPipeline.yaml_source ||
                      JSON.stringify(selectedPipeline.definition, null, 2)}
                  </pre>
                )}
              </div>
            </div>
          </div>
        )}
      </main>

      {/* ================= CREATE / EDIT PIPELINE MODAL ================= */}
      {editorOpen && (
        <div
          className="fixed inset-0 z-50 flex items-center justify-center bg-black/70 p-4 backdrop-blur-xs"
          onClick={() => setEditorOpen(false)}
        >
          <div
            className="flex max-h-[90vh] w-full max-w-3xl flex-col overflow-hidden rounded-xl border border-zinc-800 bg-zinc-900 shadow-2xl"
            onClick={(e) => e.stopPropagation()}
          >
            <div className="flex items-center justify-between border-b border-zinc-800 px-5 py-3.5">
              <div className="flex items-center gap-2">
                <GitFork className="h-4 w-4 text-amber-400" />
                <h2 className="text-sm font-semibold text-zinc-100">
                  {editingPipeline ? `Edit Pipeline: ${editingPipeline.name}` : "Create Pipeline (DAG)"}
                </h2>
              </div>
              <button
                type="button"
                onClick={() => setEditorOpen(false)}
                className="rounded-lg p-1 text-zinc-400 hover:bg-zinc-800 hover:text-zinc-100"
              >
                <X className="h-4 w-4" />
              </button>
            </div>

            <form onSubmit={handleSavePipeline} className="flex min-h-0 flex-1 flex-col overflow-hidden">
              <div className="flex-1 overflow-y-auto p-5 space-y-4">
                {/* Starter Templates Picker */}
                {!editingPipeline && templates.length > 0 && (
                  <div className="space-y-1.5">
                    <label className="text-[11px] font-semibold uppercase tracking-wider text-zinc-400">
                      Starter Templates
                    </label>
                    <div className="flex flex-wrap gap-1.5">
                      {templates.map((tpl) => (
                        <button
                          key={tpl.id}
                          type="button"
                          onClick={() => {
                            setYamlDraft(tpl.yaml);
                            setScheduleEnabled(Boolean(tpl.definition.schedule_cron));
                            setWebhookEnabled(Boolean(tpl.definition.webhook_enabled));
                          }}
                          className="inline-flex items-center gap-1.5 rounded-md border border-zinc-700 bg-zinc-950 px-2.5 py-1.5 text-xs text-zinc-200 hover:border-amber-400/60 hover:text-amber-300"
                        >
                          <Sparkles className="h-3 w-3 text-amber-400" />
                          {tpl.name}
                        </button>
                      ))}
                    </div>
                  </div>
                )}

                {editorErr && (
                  <div className="flex items-start gap-2 rounded-lg border border-rose-500/30 bg-rose-500/10 p-2.5 text-xs text-rose-200">
                    <AlertCircle className="mt-0.5 h-3.5 w-3.5 shrink-0" />
                    <span>{editorErr}</span>
                  </div>
                )}

                {projects.length > 0 && (
                  <div>
                    <label className="mb-1 block text-[11px] text-zinc-400">
                      Project (optional)
                    </label>
                    <select
                      value={projectId}
                      onChange={(e) => {
                        const pid = e.target.value;
                        setProjectId(pid);
                        const proj = projects.find((p) => p.id === pid);
                        if (proj) {
                          setRepoOverride(proj.workspace_path);
                          if (proj.default_branch) setBranchOverride(proj.default_branch);
                        }
                      }}
                      className="w-full rounded-md border border-zinc-700 bg-zinc-950 px-2.5 py-1.5 text-xs text-zinc-100 outline-none focus:border-amber-400"
                    >
                      <option value="">Standalone (No Project)</option>
                      {projects.map((p) => (
                        <option key={p.id} value={p.id}>
                          {p.name}
                        </option>
                      ))}
                    </select>
                  </div>
                )}

                <div className="grid grid-cols-1 gap-3 sm:grid-cols-3">
                  <div className="sm:col-span-2">
                    <label className="mb-1 block text-[11px] text-zinc-400">
                      Repository Path Override
                    </label>
                    <input
                      list="burl-pipeline-repos"
                      value={repoOverride}
                      onChange={(e) => setRepoOverride(e.target.value)}
                      placeholder={serverInfo?.default_repo_path ?? "/path/to/repo"}
                      className="w-full rounded-md border border-zinc-700 bg-zinc-950 px-2.5 py-1.5 font-mono text-xs text-zinc-100 outline-none focus:border-amber-400"
                    />
                    <datalist id="burl-pipeline-repos">
                      {repos.map((r) => (
                        <option key={r.path} value={r.path}>
                          {r.name}
                        </option>
                      ))}
                    </datalist>
                  </div>
                  <div>
                    <label className="mb-1 block text-[11px] text-zinc-400">
                      Base Branch (optional)
                    </label>
                    <input
                      value={branchOverride}
                      onChange={(e) => setBranchOverride(e.target.value)}
                      placeholder="main"
                      className="w-full rounded-md border border-zinc-700 bg-zinc-950 px-2.5 py-1.5 font-mono text-xs text-zinc-100 outline-none focus:border-amber-400"
                    />
                  </div>
                </div>

                <div className="flex flex-wrap items-center gap-4 text-xs text-zinc-300">
                  <label className="inline-flex items-center gap-1.5">
                    <input
                      type="checkbox"
                      checked={scheduleEnabled}
                      onChange={(e) => setScheduleEnabled(e.target.checked)}
                      className="rounded border-zinc-700 bg-zinc-950 accent-amber-400"
                    />
                    Enable Cron Schedule (if defined in YAML)
                  </label>
                  <label className="inline-flex items-center gap-1.5">
                    <input
                      type="checkbox"
                      checked={webhookEnabled}
                      onChange={(e) => setWebhookEnabled(e.target.checked)}
                      className="rounded border-zinc-700 bg-zinc-950 accent-amber-400"
                    />
                    Enable Inbound Webhook
                  </label>
                  <div className="inline-flex items-center gap-1.5">
                    <span className="text-zinc-400">Visibility:</span>
                    <select
                      value={visibility}
                      onChange={(e) => setVisibility(e.target.value as JobVisibility)}
                      className="rounded border border-zinc-700 bg-zinc-950 px-2 py-0.5 text-xs text-zinc-200"
                    >
                      <option value="shared">Shared (team)</option>
                      <option value="private">Private (owner)</option>
                    </select>
                  </div>
                </div>

                <div className="space-y-1">
                  <div className="flex items-center justify-between text-[11px]">
                    <span className="font-medium text-zinc-300">
                      Pipeline YAML Definition (`.burl/pipelines/*.yaml` compatible)
                    </span>
                    <span className="text-zinc-500">
                      Supports <code>depends_on</code>, <code>kind: approval</code>,{" "}
                      <code>max_retries</code>, <code>container_image</code>,{" "}
                      <code>mcp_servers</code>, <code>knowledge_sources</code>
                    </span>
                  </div>
                  <textarea
                    required
                    rows={16}
                    value={yamlDraft}
                    onChange={(e) => setYamlDraft(e.target.value)}
                    spellCheck={false}
                    className="w-full rounded-lg border border-zinc-700 bg-zinc-950 p-3 font-mono text-xs leading-relaxed text-zinc-100 outline-none focus:border-amber-400"
                  />
                </div>
              </div>

              <div className="flex items-center justify-end gap-2 border-t border-zinc-800 bg-zinc-950/60 px-5 py-3">
                <button
                  type="button"
                  onClick={() => setEditorOpen(false)}
                  className="rounded-md border border-zinc-700 px-3 py-1.5 text-xs text-zinc-300 hover:bg-zinc-800"
                >
                  Cancel
                </button>
                <button
                  type="submit"
                  disabled={savingPipeline || !yamlDraft.trim()}
                  className="inline-flex items-center gap-1.5 rounded-md bg-amber-400 px-4 py-1.5 text-xs font-semibold text-zinc-950 hover:bg-amber-300 disabled:opacity-50"
                >
                  {savingPipeline && <Loader2 className="h-3.5 w-3.5 animate-spin" />}
                  {editingPipeline ? "Save Changes" : "Create Pipeline"}
                </button>
              </div>
            </form>
          </div>
        </div>
      )}

      {/* ================= IMPORT FROM REPO MODAL ================= */}
      {importOpen && (
        <div
          className="fixed inset-0 z-50 flex items-center justify-center bg-black/70 p-4 backdrop-blur-xs"
          onClick={() => setImportOpen(false)}
        >
          <div
            className="w-full max-w-md rounded-xl border border-zinc-800 bg-zinc-900 p-5 shadow-2xl space-y-4"
            onClick={(e) => e.stopPropagation()}
          >
            <div className="flex items-center justify-between">
              <div className="flex items-center gap-2 text-sm font-semibold text-zinc-100">
                <FolderGit2 className="h-4 w-4 text-amber-400" />
                Import Repo Pipelines
              </div>
              <button
                type="button"
                onClick={() => setImportOpen(false)}
                className="rounded p-1 text-zinc-400 hover:bg-zinc-800"
              >
                <X className="h-4 w-4" />
              </button>
            </div>
            <p className="text-xs text-zinc-400">
              Scans <code className="text-amber-300">.burl/pipelines/*.yaml</code> (and{" "}
              <code className="text-zinc-300">.yml</code>) in the repository and upserts each valid
              DAG definition into Burl.
            </p>
            <form onSubmit={handleImportRepo} className="space-y-3">
              <div>
                <label className="mb-1 block text-[11px] text-zinc-400">Repository Path</label>
                <input
                  required
                  list="burl-import-repos"
                  value={importRepoPath}
                  onChange={(e) => setImportRepoPath(e.target.value)}
                  placeholder={serverInfo?.default_repo_path ?? "/path/to/repo"}
                  className="w-full rounded-md border border-zinc-700 bg-zinc-950 px-2.5 py-1.5 font-mono text-xs text-zinc-100 outline-none focus:border-amber-400"
                />
                <datalist id="burl-import-repos">
                  {repos.map((r) => (
                    <option key={r.path} value={r.path}>
                      {r.name}
                    </option>
                  ))}
                </datalist>
              </div>
              <div className="flex justify-end gap-2">
                <button
                  type="button"
                  onClick={() => setImportOpen(false)}
                  className="rounded-md border border-zinc-700 px-3 py-1.5 text-xs text-zinc-300 hover:bg-zinc-800"
                >
                  Cancel
                </button>
                <button
                  type="submit"
                  disabled={importing}
                  className="inline-flex items-center gap-1.5 rounded-md bg-amber-400 px-3 py-1.5 text-xs font-semibold text-zinc-950 hover:bg-amber-300 disabled:opacity-50"
                >
                  {importing && <Loader2 className="h-3.5 w-3.5 animate-spin" />}
                  Import Pipelines
                </button>
              </div>
            </form>
          </div>
        </div>
      )}
    </div>
  );
}
