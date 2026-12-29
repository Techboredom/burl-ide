import { useCallback, useEffect, useMemo, useRef, useState, type DragEvent, type FormEvent } from "react";
import {
  AlertCircle,
  CheckCircle2,
  Circle,
  Clock,
  Code2,
  Edit3,
  ExternalLink,
  FileArchive,
  FileDiff,
  FolderGit2,
  FolderKanban,
  FolderOpen,
  FolderPlus,
  GitBranch,
  GitFork,
  GitMerge,
  Globe,
  HardDrive,
  ListTodo,
  Loader2,
  Lock,
  Play,
  Plus,
  RefreshCw,
  Search,
  Sparkles,
  Swords,
  Trash2,
  Upload,
  X,
} from "lucide-react";
import { api } from "../api";
import {
  isActiveStatus,
  type AgentKind,
  type AgentPresetInfo,
  type Job,
  type JobVisibility,
  type MeResponse,
  type ProjectDetailResponse,
  type ProjectSummary,
  type ProjectTask,
  type ProjectTaskPriority,
  type ProjectTaskStatus,
} from "../types";
import {
  agentDisplayName,
  formatCost,
  formatRelativeTime,
  formatTokens,
} from "../utils/format";
import {
  batchUploadFiles,
  formatBytes,
  prepareFilesFromDataTransfer,
  prepareFilesFromFileList,
  type PreparedUploadFile,
} from "../utils/projectUpload";
import { ApplyToProjectModal } from "./ApplyToProjectModal";
import { CodeExplorerPane } from "./CodeExplorerPane";
import { CreateProjectModal } from "./CreateProjectModal";
import { GitDiffPane } from "./GitDiffPane";
import { StatusBadge } from "./StatusBadge";

interface Props {
  me: MeResponse | null;
  agents: AgentPresetInfo[];
  projects: ProjectSummary[];
  defaultVisibility?: "shared" | "private";
  selectedProjectId: string | null;
  onSelectProject: (id: string | null) => void;
  onProjectsChanged: (preferredId?: string | null) => Promise<void>;
  onOpenJob: (jobId: string) => void;
  onLaunchJobForProject: (project: ProjectSummary, task?: ProjectTask | null) => void;
  onOpenPipelines: () => void;
  onOpenArena: () => void;
  onOpenGitAuthSettings: () => void;
  liveJobs: Job[];
}

type ProjectTab = "tasks" | "jobs" | "files" | "git" | "automation";
type TaskStatusFilter = "all" | ProjectTaskStatus;

const TASK_STATUS_META: Record<
  ProjectTaskStatus,
  { label: string; color: string; badge: string }
> = {
  todo: {
    label: "To Do",
    color: "text-zinc-300",
    badge: "border-zinc-700 bg-zinc-800/80 text-zinc-300",
  },
  in_progress: {
    label: "In Progress",
    color: "text-amber-300",
    badge: "border-amber-500/40 bg-amber-500/15 text-amber-300",
  },
  blocked: {
    label: "Blocked",
    color: "text-rose-300",
    badge: "border-rose-500/40 bg-rose-500/15 text-rose-300",
  },
  done: {
    label: "Done",
    color: "text-emerald-300",
    badge: "border-emerald-500/40 bg-emerald-500/15 text-emerald-300",
  },
};

const PRIORITY_BADGE: Record<ProjectTaskPriority, string> = {
  low: "border-zinc-700 bg-zinc-900 text-zinc-400",
  medium: "border-sky-500/30 bg-sky-500/10 text-sky-300",
  high: "border-amber-500/40 bg-amber-500/15 text-amber-300",
  urgent: "border-rose-500/50 bg-rose-500/20 text-rose-200",
};

function SourceBadge({ kind }: { kind: ProjectSummary["source_kind"] }) {
  if (kind === "git_clone") {
    return (
      <span className="inline-flex items-center gap-1 rounded border border-sky-500/30 bg-sky-500/10 px-1.5 py-0.5 text-[10px] font-medium text-sky-300">
        <FolderGit2 className="h-2.5 w-2.5" />
        Git
      </span>
    );
  }
  if (kind === "local_path") {
    return (
      <span className="inline-flex items-center gap-1 rounded border border-zinc-700 bg-zinc-800 px-1.5 py-0.5 text-[10px] font-medium text-zinc-300">
        <HardDrive className="h-2.5 w-2.5" />
        Local
      </span>
    );
  }
  return (
    <span className="inline-flex items-center gap-1 rounded border border-amber-500/30 bg-amber-500/10 px-1.5 py-0.5 text-[10px] font-medium text-amber-300">
      <Upload className="h-2.5 w-2.5" />
      Uploaded
    </span>
  );
}

export function ProjectsView({
  me,
  agents,
  projects,
  defaultVisibility = "shared",
  selectedProjectId,
  onSelectProject,
  onProjectsChanged,
  onOpenJob,
  onLaunchJobForProject,
  onOpenPipelines,
  onOpenArena,
  onOpenGitAuthSettings,
  liveJobs,
}: Props) {
  const canWrite = me?.permissions.can_create_jobs ?? true;

  const [projectSearch, setProjectSearch] = useState("");
  const [activeTab, setActiveTab] = useState<ProjectTab>("tasks");
  const [detail, setDetail] = useState<ProjectDetailResponse | null>(null);
  const [loadingDetail, setLoadingDetail] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);

  // Modals
  const [createOpen, setCreateOpen] = useState(false);
  const [uploadOpen, setUploadOpen] = useState(false);
  const [editProjectOpen, setEditProjectOpen] = useState(false);
  const [confirmDeleteOpen, setConfirmDeleteOpen] = useState(false);
  const [deleteFilesToo, setDeleteFilesToo] = useState(true);
  const [deletingProject, setDeletingProject] = useState(false);

  // Task modal / filters
  const [taskFilter, setTaskFilter] = useState<TaskStatusFilter>("all");
  const [taskModalOpen, setTaskModalOpen] = useState(false);
  const [editingTask, setEditingTask] = useState<ProjectTask | null>(null);
  const [taskTitle, setTaskTitle] = useState("");
  const [taskDescription, setTaskDescription] = useState("");
  const [taskStatus, setTaskStatus] = useState<ProjectTaskStatus>("todo");
  const [taskPriority, setTaskPriority] = useState<ProjectTaskPriority>("medium");
  const [taskLabelsInput, setTaskLabelsInput] = useState("");
  const [taskDefaultAgent, setTaskDefaultAgent] = useState<string>("");
  const [taskDefaultModel, setTaskDefaultModel] = useState("");
  const [taskBaseBranch, setTaskBaseBranch] = useState("");
  const [savingTask, setSavingTask] = useState(false);
  const [launchingTaskId, setLaunchingTaskId] = useState<string | null>(null);

  // Upload into existing project state
  const [uploadFiles, setUploadFiles] = useState<PreparedUploadFile[]>([]);
  const [uploadCommitMsg, setUploadCommitMsg] = useState("");
  const [uploadAutoCommit, setUploadAutoCommit] = useState(true);
  const [uploading, setUploading] = useState(false);
  const [uploadDragging, setUploadDragging] = useState(false);
  const uploadFileRef = useRef<HTMLInputElement | null>(null);
  const uploadFolderRef = useRef<HTMLInputElement | null>(null);

  // Edit project metadata state
  const [editName, setEditName] = useState("");
  const [editDesc, setEditDesc] = useState("");
  const [editBranch, setEditBranch] = useState("");
  const [editVis, setEditVis] = useState<JobVisibility>("shared");
  const [savingProject, setSavingProject] = useState(false);

  // Apply job to project modal
  const [applyJob, setApplyJob] = useState<Job | null>(null);
  const [gitRefreshNonce, setGitRefreshNonce] = useState(0);

  const selectedSummary = useMemo(
    () => projects.find((p) => p.id === selectedProjectId) ?? null,
    [projects, selectedProjectId]
  );

  // Auto-select first project if none selected
  useEffect(() => {
    if (!selectedProjectId && projects.length > 0) {
      onSelectProject(projects[0].id);
    } else if (selectedProjectId && projects.length > 0 && !projects.some((p) => p.id === selectedProjectId)) {
      onSelectProject(projects[0].id);
    }
  }, [projects, selectedProjectId, onSelectProject]);

  const loadDetail = useCallback(async (projectId: string) => {
    setLoadingDetail(true);
    setError(null);
    try {
      const data = await api.getProject(projectId);
      setDetail(data);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to load project");
    } finally {
      setLoadingDetail(false);
    }
  }, []);

  useEffect(() => {
    if (!selectedProjectId) {
      setDetail(null);
      return;
    }
    void loadDetail(selectedProjectId);
  }, [selectedProjectId, loadDetail]);

  // Merge live dashboard job status updates into the current project's jobs list
  const projectJobs = useMemo(() => {
    if (!selectedProjectId) return [];
    const base = detail?.project.id === selectedProjectId ? detail.jobs : [];
    const byId = new Map<string, Job>();
    for (const j of base) byId.set(j.id, j);
    for (const j of liveJobs) {
      if (j.project_id === selectedProjectId) {
        byId.set(j.id, j);
      }
    }
    return Array.from(byId.values()).sort(
      (a, b) => new Date(b.created_at).getTime() - new Date(a.created_at).getTime()
    );
  }, [detail, liveJobs, selectedProjectId]);

  const filteredProjects = useMemo(() => {
    const q = projectSearch.trim().toLowerCase();
    if (!q) return projects;
    return projects.filter(
      (p) =>
        p.name.toLowerCase().includes(q) ||
        p.slug.toLowerCase().includes(q) ||
        (p.description ?? "").toLowerCase().includes(q) ||
        (p.repo_url ?? "").toLowerCase().includes(q)
    );
  }, [projects, projectSearch]);

  const tasks = detail?.project.id === selectedProjectId ? detail.tasks : [];
  const filteredTasks = useMemo(() => {
    if (taskFilter === "all") return tasks;
    return tasks.filter((t) => t.status === taskFilter);
  }, [tasks, taskFilter]);

  const showNotice = (msg: string) => {
    setNotice(msg);
    window.setTimeout(() => {
      setNotice((prev) => (prev === msg ? null : prev));
    }, 4000);
  };

  // --- Task Handlers ---

  const openCreateTask = () => {
    setEditingTask(null);
    setTaskTitle("");
    setTaskDescription("");
    setTaskStatus("todo");
    setTaskPriority("medium");
    setTaskLabelsInput("");
    setTaskDefaultAgent("");
    setTaskDefaultModel("");
    setTaskBaseBranch(detail?.project.default_branch ?? "");
    setTaskModalOpen(true);
  };

  const openEditTask = (t: ProjectTask) => {
    setEditingTask(t);
    setTaskTitle(t.title);
    setTaskDescription(t.description);
    setTaskStatus(t.status);
    setTaskPriority(t.priority);
    setTaskLabelsInput(t.labels.join(", "));
    setTaskDefaultAgent(t.default_agent ?? "");
    setTaskDefaultModel(t.default_model ?? "");
    setTaskBaseBranch(t.base_branch ?? "");
    setTaskModalOpen(true);
  };

  const handleSaveTask = async (e: FormEvent) => {
    e.preventDefault();
    if (!selectedProjectId || !taskTitle.trim()) return;
    setSavingTask(true);
    setError(null);
    try {
      const labels = taskLabelsInput
        .split(",")
        .map((s) => s.trim())
        .filter(Boolean);
      const agentVal = taskDefaultAgent ? (taskDefaultAgent as AgentKind) : null;
      if (editingTask) {
        await api.updateProjectTask(selectedProjectId, editingTask.id, {
          title: taskTitle.trim(),
          description: taskDescription.trim(),
          status: taskStatus,
          priority: taskPriority,
          labels,
          default_agent: agentVal,
          default_model: taskDefaultModel.trim() || null,
          base_branch: taskBaseBranch.trim() || null,
        });
        showNotice(`Updated task "${taskTitle.trim()}"`);
      } else {
        await api.createProjectTask(selectedProjectId, {
          title: taskTitle.trim(),
          description: taskDescription.trim(),
          status: taskStatus,
          priority: taskPriority,
          labels,
          default_agent: agentVal,
          default_model: taskDefaultModel.trim() || null,
          base_branch: taskBaseBranch.trim() || null,
        });
        showNotice(`Created task "${taskTitle.trim()}"`);
      }
      setTaskModalOpen(false);
      await Promise.all([loadDetail(selectedProjectId), onProjectsChanged(selectedProjectId)]);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to save task");
    } finally {
      setSavingTask(false);
    }
  };

  const handleInlineStatusChange = async (task: ProjectTask, nextStatus: ProjectTaskStatus) => {
    if (!selectedProjectId || !canWrite) return;
    try {
      await api.updateProjectTask(selectedProjectId, task.id, { status: nextStatus });
      await Promise.all([loadDetail(selectedProjectId), onProjectsChanged(selectedProjectId)]);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to update task status");
    }
  };

  const handleDeleteTask = async (task: ProjectTask) => {
    if (!selectedProjectId || !canWrite) return;
    try {
      await api.deleteProjectTask(selectedProjectId, task.id);
      showNotice(`Deleted task "${task.title}"`);
      await Promise.all([loadDetail(selectedProjectId), onProjectsChanged(selectedProjectId)]);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to delete task");
    }
  };

  const handleQuickLaunchTask = async (task: ProjectTask) => {
    if (!selectedProjectId || !canWrite) return;
    setLaunchingTaskId(task.id);
    setError(null);
    try {
      const defaultAvailableAgent =
        task.default_agent ??
        agents.find((a) => a.available && a.kind !== "custom-shell")?.kind ??
        "native";
      const res = await api.launchProjectTaskJob(selectedProjectId, task.id, {
        agent: defaultAvailableAgent,
      });
      showNotice(`Launched job "${res.job.title}"`);
      await Promise.all([loadDetail(selectedProjectId), onProjectsChanged(selectedProjectId)]);
      onOpenJob(res.job.id);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to launch job for task");
    } finally {
      setLaunchingTaskId(null);
    }
  };

  // --- Upload Files Into Existing Project ---

  const mergeUploads = (incoming: PreparedUploadFile[]) => {
    setUploadFiles((prev) => {
      const map = new Map<string, PreparedUploadFile>();
      for (const f of prev) map.set(f.path, f);
      for (const f of incoming) map.set(f.path, f);
      return Array.from(map.values()).sort((a, b) => a.path.localeCompare(b.path));
    });
  };

  const handleUploadPick = async (files: FileList | null, isFolder: boolean) => {
    if (!files || files.length === 0) return;
    setError(null);
    try {
      const prepared = await prepareFilesFromFileList(files, {
        stripTopFolder: isFolder,
        extractZips: !isFolder,
      });
      mergeUploads(prepared);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to read files");
    }
  };

  const handleUploadDrop = async (e: DragEvent<HTMLDivElement>) => {
    e.preventDefault();
    setUploadDragging(false);
    setError(null);
    try {
      const prepared = await prepareFilesFromDataTransfer(e.dataTransfer);
      mergeUploads(prepared);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to read dropped files");
    }
  };

  const handleUploadSubmit = async (e: FormEvent) => {
    e.preventDefault();
    if (!selectedProjectId || uploadFiles.length === 0) return;
    setUploading(true);
    setError(null);
    try {
      const batches = batchUploadFiles(uploadFiles);
      let totalUploaded = 0;
      for (let i = 0; i < batches.length; i++) {
        const res = await api.uploadProjectFiles(selectedProjectId, {
          files: batches[i],
          auto_commit: uploadAutoCommit && i === batches.length - 1,
          commit_message: uploadCommitMsg.trim() || undefined,
        });
        totalUploaded += res.uploaded_count;
      }
      setUploadFiles([]);
      setUploadCommitMsg("");
      setUploadOpen(false);
      setGitRefreshNonce((n) => n + 1);
      showNotice(`Uploaded ${totalUploaded} file${totalUploaded === 1 ? "" : "s"} into project`);
      await Promise.all([loadDetail(selectedProjectId), onProjectsChanged(selectedProjectId)]);
    } catch (err) {
      setError(err instanceof Error ? err.message : "File upload failed");
    } finally {
      setUploading(false);
    }
  };

  // --- Edit / Delete Project ---

  const openEditProject = () => {
    const p = detail?.project ?? selectedSummary;
    if (!p) return;
    setEditName(p.name);
    setEditDesc(p.description ?? "");
    setEditBranch(p.default_branch ?? "");
    setEditVis(p.visibility);
    setEditProjectOpen(true);
  };

  const handleSaveProject = async (e: FormEvent) => {
    e.preventDefault();
    if (!selectedProjectId || !editName.trim()) return;
    setSavingProject(true);
    setError(null);
    try {
      await api.updateProject(selectedProjectId, {
        name: editName.trim(),
        description: editDesc.trim(),
        default_branch: editBranch.trim(),
        visibility: editVis,
      });
      setEditProjectOpen(false);
      showNotice("Updated project settings");
      await Promise.all([loadDetail(selectedProjectId), onProjectsChanged(selectedProjectId)]);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to update project");
    } finally {
      setSavingProject(false);
    }
  };

  const handleDeleteProject = async () => {
    if (!selectedProjectId) return;
    setDeletingProject(true);
    setError(null);
    try {
      await api.deleteProject(selectedProjectId, deleteFilesToo);
      setConfirmDeleteOpen(false);
      setDetail(null);
      onSelectProject(null);
      showNotice("Deleted project");
      await onProjectsChanged(null);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to delete project");
    } finally {
      setDeletingProject(false);
    }
  };

  const activeProject = detail?.project.id === selectedProjectId ? detail.project : selectedSummary;

  return (
    <div className="flex min-h-0 flex-1 flex-col overflow-hidden bg-zinc-950 lg:flex-row">
      {/* Left Sidebar: Projects List */}
      <aside className="flex max-h-60 shrink-0 flex-col border-b border-zinc-800/90 bg-zinc-900/40 lg:max-h-none lg:w-72 lg:border-b-0 lg:border-r">
        <div className="flex items-center justify-between border-b border-zinc-800/80 px-3 py-2.5">
          <div className="flex items-center gap-2">
            <FolderKanban className="h-4 w-4 text-amber-400" />
            <span className="text-xs font-semibold text-zinc-100">Projects</span>
            <span className="rounded bg-zinc-800 px-1.5 py-0.5 font-mono text-[10px] text-zinc-400">
              {projects.length}
            </span>
          </div>
          <div className="flex items-center gap-1">
            {canWrite && (
              <button
                type="button"
                onClick={() => setCreateOpen(true)}
                className="inline-flex items-center gap-1 rounded-md bg-amber-500 px-2 py-1 text-[11px] font-semibold text-zinc-950 transition hover:bg-amber-400"
              >
                <Plus className="h-3 w-3" />
                New
              </button>
            )}
            <button
              type="button"
              onClick={() => {
                void onProjectsChanged(selectedProjectId);
                if (selectedProjectId) void loadDetail(selectedProjectId);
              }}
              className="rounded-md p-1 text-zinc-400 hover:bg-zinc-800 hover:text-zinc-200"
              title="Refresh projects"
            >
              <RefreshCw className="h-3.5 w-3.5" />
            </button>
          </div>
        </div>

        {/* Search */}
        <div className="border-b border-zinc-800/70 px-2.5 py-2">
          <div className="relative">
            <Search className="pointer-events-none absolute left-2.5 top-2 h-3.5 w-3.5 text-zinc-500" />
            <input
              type="text"
              value={projectSearch}
              onChange={(e) => setProjectSearch(e.target.value)}
              placeholder="Filter projects…"
              className="w-full rounded-md border border-zinc-800 bg-zinc-950/90 py-1.5 pl-8 pr-2.5 text-xs text-zinc-200 placeholder-zinc-500 focus:border-amber-500/70 focus:outline-none"
            />
          </div>
        </div>

        {/* Project cards */}
        <div className="flex-1 space-y-1 overflow-y-auto p-2">
          {filteredProjects.length === 0 ? (
            <div className="px-2 py-6 text-center text-xs text-zinc-500">
              {projects.length === 0 ? "No projects yet." : "No matching projects."}
            </div>
          ) : (
            filteredProjects.map((proj) => {
              const selected = proj.id === selectedProjectId;
              const liveActive = liveJobs.filter(
                (j) => j.project_id === proj.id && isActiveStatus(j.status)
              ).length;
              const activeCount = Math.max(liveActive, proj.stats.jobs.active);
              return (
                <button
                  key={proj.id}
                  type="button"
                  onClick={() => onSelectProject(proj.id)}
                  className={`w-full rounded-lg border p-2.5 text-left transition ${
                    selected
                      ? "border-amber-500/50 bg-amber-500/10"
                      : "border-transparent bg-zinc-900/50 hover:border-zinc-800 hover:bg-zinc-900"
                  }`}
                >
                  <div className="flex items-start justify-between gap-2">
                    <div className="min-w-0 flex-1">
                      <div className="flex items-center gap-1.5">
                        <span className="truncate text-xs font-semibold text-zinc-100">
                          {proj.name}
                        </span>
                        {proj.visibility === "private" && (
                          <Lock className="h-3 w-3 shrink-0 text-zinc-500" />
                        )}
                      </div>
                      {proj.description && (
                        <p className="mt-0.5 truncate text-[11px] text-zinc-500">
                          {proj.description}
                        </p>
                      )}
                    </div>
                    <SourceBadge kind={proj.source_kind} />
                  </div>
                  <div className="mt-2 flex flex-wrap items-center gap-2 text-[10px] text-zinc-400">
                    <span className="inline-flex items-center gap-1">
                      <ListTodo className="h-3 w-3 text-zinc-500" />
                      {proj.stats.tasks.done}/{proj.stats.tasks.total} tasks
                    </span>
                    <span className="inline-flex items-center gap-1">
                      {activeCount > 0 && (
                        <span className="h-1.5 w-1.5 animate-pulse rounded-full bg-amber-400" />
                      )}
                      {proj.stats.jobs.total} jobs
                    </span>
                    {proj.default_branch && (
                      <span className="ml-auto inline-flex items-center gap-0.5 font-mono text-zinc-500">
                        <GitBranch className="h-2.5 w-2.5" />
                        {proj.default_branch}
                      </span>
                    )}
                  </div>
                </button>
              );
            })
          )}
        </div>
      </aside>

      {/* Main Content Area */}
      <main className="flex min-h-0 flex-1 flex-col overflow-hidden">
        {!activeProject ? (
          <div className="flex flex-1 flex-col items-center justify-center p-8 text-center">
            <div className="mb-4 flex h-14 w-14 items-center justify-center rounded-2xl border border-amber-500/30 bg-amber-500/10 text-amber-400">
              <FolderKanban className="h-7 w-7" />
            </div>
            <h2 className="text-lg font-semibold text-zinc-100">
              Organize Work in Projects
            </h2>
            <p className="mt-1.5 max-w-md text-xs text-zinc-400">
              Create a project by uploading files, folders, or a <code className="text-amber-300">.zip</code> archive—or by cloning a Git repository. Group tasks, agent jobs, pipelines, and arena runs together, and merge job changes back into the project with one click.
            </p>
            {canWrite && (
              <button
                type="button"
                onClick={() => setCreateOpen(true)}
                className="mt-5 inline-flex items-center gap-2 rounded-lg bg-amber-500 px-4 py-2 text-xs font-semibold text-zinc-950 hover:bg-amber-400"
              >
                <FolderPlus className="h-4 w-4" />
                Create Your First Project
              </button>
            )}
          </div>
        ) : (
          <>
            {/* Project Header */}
            <div className="shrink-0 border-b border-zinc-800/90 bg-zinc-900/50 px-4 py-3">
              <div className="flex flex-wrap items-start justify-between gap-3">
                <div className="min-w-0 flex-1">
                  <div className="flex flex-wrap items-center gap-2">
                    <h1 className="truncate text-base font-semibold text-zinc-100">
                      {activeProject.name}
                    </h1>
                    <SourceBadge kind={activeProject.source_kind} />
                    {activeProject.default_branch && (
                      <span className="inline-flex items-center gap-1 rounded border border-zinc-800 bg-zinc-950 px-1.5 py-0.5 font-mono text-[11px] text-zinc-400">
                        <GitBranch className="h-3 w-3 text-amber-400" />
                        {activeProject.default_branch}
                      </span>
                    )}
                    <span className="inline-flex items-center gap-1 rounded border border-zinc-800 bg-zinc-950 px-1.5 py-0.5 text-[10px] text-zinc-400">
                      {activeProject.visibility === "private" ? (
                        <>
                          <Lock className="h-2.5 w-2.5" /> Private
                        </>
                      ) : (
                        <>
                          <Globe className="h-2.5 w-2.5" /> Team
                        </>
                      )}
                    </span>
                  </div>
                  <div className="mt-1 flex flex-wrap items-center gap-3 text-xs text-zinc-400">
                    {activeProject.description && <span>{activeProject.description}</span>}
                    {activeProject.repo_url && (
                      <span className="truncate font-mono text-[11px] text-zinc-500">
                        {activeProject.repo_url}
                      </span>
                    )}
                  </div>
                </div>

                {/* Primary Actions */}
                <div className="flex flex-wrap items-center gap-1.5">
                  {canWrite && (
                    <>
                      <button
                        type="button"
                        onClick={() => setUploadOpen(true)}
                        className="inline-flex items-center gap-1.5 rounded-lg border border-zinc-700 bg-zinc-800/80 px-2.5 py-1.5 text-xs font-medium text-zinc-200 hover:border-zinc-600 hover:bg-zinc-800"
                      >
                        <Upload className="h-3.5 w-3.5 text-amber-400" />
                        Upload Files
                      </button>
                      <button
                        type="button"
                        onClick={openCreateTask}
                        className="inline-flex items-center gap-1.5 rounded-lg border border-zinc-700 bg-zinc-800/80 px-2.5 py-1.5 text-xs font-medium text-zinc-200 hover:border-zinc-600 hover:bg-zinc-800"
                      >
                        <Plus className="h-3.5 w-3.5 text-amber-400" />
                        New Task
                      </button>
                      <button
                        type="button"
                        onClick={() => onLaunchJobForProject(activeProject, null)}
                        className="inline-flex items-center gap-1.5 rounded-lg bg-amber-500 px-3 py-1.5 text-xs font-semibold text-zinc-950 hover:bg-amber-400"
                      >
                        <Play className="h-3.5 w-3.5" />
                        Launch Job
                      </button>
                      <button
                        type="button"
                        onClick={openEditProject}
                        className="rounded-lg border border-zinc-800 p-1.5 text-zinc-400 hover:bg-zinc-800 hover:text-zinc-100"
                        title="Edit project settings"
                      >
                        <Edit3 className="h-3.5 w-3.5" />
                      </button>
                      <button
                        type="button"
                        onClick={() => setConfirmDeleteOpen(true)}
                        className="rounded-lg border border-zinc-800 p-1.5 text-zinc-400 hover:border-rose-500/40 hover:bg-rose-950/40 hover:text-rose-300"
                        title="Delete project"
                      >
                        <Trash2 className="h-3.5 w-3.5" />
                      </button>
                    </>
                  )}
                </div>
              </div>

              {/* Project Sub-tabs */}
              <div className="mt-3 flex flex-wrap items-center gap-1">
                {(
                  [
                    {
                      id: "tasks" as const,
                      label: "Tasks",
                      icon: ListTodo,
                      count: tasks.length,
                    },
                    {
                      id: "jobs" as const,
                      label: "Jobs",
                      icon: Sparkles,
                      count: projectJobs.length,
                    },
                    { id: "files" as const, label: "Files", icon: Code2 },
                    { id: "git" as const, label: "Git", icon: FileDiff },
                    {
                      id: "automation" as const,
                      label: "Pipelines & Arena",
                      icon: GitFork,
                      count:
                        (detail?.pipelines.length ?? 0) + (detail?.comparisons.length ?? 0),
                    },
                  ]
                ).map((t) => {
                  const Icon = t.icon;
                  const active = activeTab === t.id;
                  return (
                    <button
                      key={t.id}
                      type="button"
                      onClick={() => setActiveTab(t.id)}
                      className={`inline-flex items-center gap-1.5 rounded-md px-2.5 py-1.5 text-xs font-medium transition ${
                        active
                          ? "bg-amber-500/15 text-amber-300 ring-1 ring-amber-500/30"
                          : "text-zinc-400 hover:bg-zinc-800/70 hover:text-zinc-200"
                      }`}
                    >
                      <Icon className="h-3.5 w-3.5" />
                      {t.label}
                      {t.count !== undefined && (
                        <span className="rounded bg-zinc-800/90 px-1.5 py-0.2 font-mono text-[10px] text-zinc-400">
                          {t.count}
                        </span>
                      )}
                    </button>
                  );
                })}
              </div>
            </div>

            {/* Alerts / Notices */}
            {(error || notice) && (
              <div className="shrink-0 space-y-1.5 border-b border-zinc-800/80 px-4 py-2">
                {error && (
                  <div className="flex items-center justify-between rounded-lg border border-rose-500/40 bg-rose-950/40 px-3 py-1.5 text-xs text-rose-200">
                    <span>{error}</span>
                    <button type="button" onClick={() => setError(null)}>
                      <X className="h-3.5 w-3.5" />
                    </button>
                  </div>
                )}
                {notice && (
                  <div className="flex items-center justify-between rounded-lg border border-emerald-500/40 bg-emerald-950/40 px-3 py-1.5 text-xs text-emerald-200">
                    <span>{notice}</span>
                    <button type="button" onClick={() => setNotice(null)}>
                      <X className="h-3.5 w-3.5" />
                    </button>
                  </div>
                )}
              </div>
            )}

            {/* Tab Panels */}
            {activeTab === "tasks" && (
              <div className="flex-1 overflow-y-auto p-4">
                <div className="mb-3 flex flex-wrap items-center justify-between gap-2">
                  <div className="flex flex-wrap items-center gap-1">
                    {(["all", "todo", "in_progress", "blocked", "done"] as const).map((st) => {
                      const count =
                        st === "all"
                          ? tasks.length
                          : tasks.filter((t) => t.status === st).length;
                      return (
                        <button
                          key={st}
                          type="button"
                          onClick={() => setTaskFilter(st)}
                          className={`rounded-md px-2.5 py-1 text-xs font-medium transition ${
                            taskFilter === st
                              ? "bg-zinc-800 text-zinc-100"
                              : "text-zinc-500 hover:bg-zinc-900 hover:text-zinc-300"
                          }`}
                        >
                          {st === "all" ? "All" : TASK_STATUS_META[st].label} ({count})
                        </button>
                      );
                    })}
                  </div>
                  {canWrite && (
                    <button
                      type="button"
                      onClick={openCreateTask}
                      className="inline-flex items-center gap-1.5 rounded-md bg-zinc-800 px-2.5 py-1.5 text-xs font-medium text-zinc-200 hover:bg-zinc-700"
                    >
                      <Plus className="h-3.5 w-3.5 text-amber-400" />
                      Add Task
                    </button>
                  )}
                </div>

                {loadingDetail && tasks.length === 0 ? (
                  <div className="flex items-center justify-center py-12 text-xs text-zinc-500">
                    <Loader2 className="mr-2 h-4 w-4 animate-spin" />
                    Loading tasks…
                  </div>
                ) : filteredTasks.length === 0 ? (
                  <div className="rounded-xl border border-dashed border-zinc-800 bg-zinc-900/30 p-8 text-center">
                    <ListTodo className="mx-auto mb-2 h-7 w-7 text-zinc-600" />
                    <p className="text-sm font-medium text-zinc-300">No tasks in this view</p>
                    <p className="mt-1 text-xs text-zinc-500">
                      Break work into trackable tasks, then launch Burl agent jobs directly from any task.
                    </p>
                    {canWrite && (
                      <button
                        type="button"
                        onClick={openCreateTask}
                        className="mt-3 inline-flex items-center gap-1.5 rounded-lg bg-amber-500 px-3 py-1.5 text-xs font-semibold text-zinc-950 hover:bg-amber-400"
                      >
                        <Plus className="h-3.5 w-3.5" />
                        Create Task
                      </button>
                    )}
                  </div>
                ) : (
                  <div className="space-y-2.5">
                    {filteredTasks.map((task) => {
                      const taskJobs = projectJobs.filter((j) => j.task_id === task.id);
                      const latestJob =
                        taskJobs[0] ??
                        (task.latest_job_id
                          ? projectJobs.find((j) => j.id === task.latest_job_id)
                          : undefined);
                      return (
                        <div
                          key={task.id}
                          className="rounded-xl border border-zinc-800/90 bg-zinc-900/50 p-3.5 transition hover:border-zinc-700/80"
                        >
                          <div className="flex flex-wrap items-start justify-between gap-2">
                            <div className="min-w-0 flex-1">
                              <div className="flex flex-wrap items-center gap-2">
                                {task.status === "done" ? (
                                  <CheckCircle2 className="h-4 w-4 shrink-0 text-emerald-400" />
                                ) : task.status === "blocked" ? (
                                  <AlertCircle className="h-4 w-4 shrink-0 text-rose-400" />
                                ) : task.status === "in_progress" ? (
                                  <Clock className="h-4 w-4 shrink-0 text-amber-400" />
                                ) : (
                                  <Circle className="h-4 w-4 shrink-0 text-zinc-500" />
                                )}
                                <h3
                                  className={`text-sm font-semibold ${
                                    task.status === "done"
                                      ? "text-zinc-400 line-through"
                                      : "text-zinc-100"
                                  }`}
                                >
                                  {task.title}
                                </h3>
                                <span
                                  className={`rounded border px-1.5 py-0.5 text-[10px] font-medium uppercase ${
                                    PRIORITY_BADGE[task.priority]
                                  }`}
                                >
                                  {task.priority}
                                </span>
                                {task.labels.map((lbl) => (
                                  <span
                                    key={lbl}
                                    className="rounded bg-zinc-800 px-1.5 py-0.5 text-[10px] text-zinc-300"
                                  >
                                    {lbl}
                                  </span>
                                ))}
                              </div>
                              {task.description && (
                                <p className="mt-1.5 whitespace-pre-wrap text-xs text-zinc-400">
                                  {task.description}
                                </p>
                              )}
                            </div>

                            <div className="flex flex-wrap items-center gap-1.5">
                              {canWrite && (
                                <select
                                  value={task.status}
                                  onChange={(e) =>
                                    void handleInlineStatusChange(
                                      task,
                                      e.target.value as ProjectTaskStatus
                                    )
                                  }
                                  className={`rounded-md border px-2 py-1 text-[11px] font-medium focus:outline-none ${
                                    TASK_STATUS_META[task.status].badge
                                  }`}
                                >
                                  <option value="todo">To Do</option>
                                  <option value="in_progress">In Progress</option>
                                  <option value="blocked">Blocked</option>
                                  <option value="done">Done</option>
                                </select>
                              )}
                              {canWrite && (
                                <>
                                  <button
                                    type="button"
                                    disabled={launchingTaskId === task.id}
                                    onClick={() => void handleQuickLaunchTask(task)}
                                    className="inline-flex items-center gap-1 rounded-md bg-amber-500 px-2.5 py-1 text-[11px] font-semibold text-zinc-950 hover:bg-amber-400 disabled:opacity-50"
                                    title="Immediately start a Burl job for this task"
                                  >
                                    {launchingTaskId === task.id ? (
                                      <Loader2 className="h-3 w-3 animate-spin" />
                                    ) : (
                                      <Play className="h-3 w-3" />
                                    )}
                                    Run
                                  </button>
                                  <button
                                    type="button"
                                    onClick={() => onLaunchJobForProject(activeProject, task)}
                                    className="rounded-md border border-zinc-700 px-2 py-1 text-[11px] font-medium text-zinc-300 hover:bg-zinc-800"
                                    title="Customize agent/model before launching job"
                                  >
                                    Configure…
                                  </button>
                                  <button
                                    type="button"
                                    onClick={() => openEditTask(task)}
                                    className="rounded p-1 text-zinc-400 hover:bg-zinc-800 hover:text-zinc-100"
                                    title="Edit task"
                                  >
                                    <Edit3 className="h-3.5 w-3.5" />
                                  </button>
                                  <button
                                    type="button"
                                    onClick={() => void handleDeleteTask(task)}
                                    className="rounded p-1 text-zinc-500 hover:bg-rose-950/50 hover:text-rose-300"
                                    title="Delete task"
                                  >
                                    <Trash2 className="h-3.5 w-3.5" />
                                  </button>
                                </>
                              )}
                            </div>
                          </div>

                          {/* Linked Jobs footer */}
                          {(taskJobs.length > 0 || task.default_agent || task.base_branch) && (
                            <div className="mt-2.5 flex flex-wrap items-center gap-2 border-t border-zinc-800/70 pt-2 text-[11px]">
                              {task.default_agent && (
                                <span className="text-zinc-500">
                                  Agent: <span className="text-zinc-300">{agentDisplayName(task.default_agent)}</span>
                                </span>
                              )}
                              {task.base_branch && (
                                <span className="font-mono text-zinc-500">
                                  Branch: <span className="text-zinc-300">{task.base_branch}</span>
                                </span>
                              )}
                              {taskJobs.map((j) => (
                                <button
                                  key={j.id}
                                  type="button"
                                  onClick={() => onOpenJob(j.id)}
                                  className="inline-flex items-center gap-1.5 rounded-md border border-zinc-800 bg-zinc-950 px-2 py-0.5 text-[11px] text-zinc-300 hover:border-amber-500/40 hover:text-amber-200"
                                >
                                  <StatusBadge status={j.status} />
                                  <span className="font-mono text-[10px] text-zinc-400">
                                    {j.worktree_branch ?? j.id.slice(0, 8)}
                                  </span>
                                  <ExternalLink className="h-2.5 w-2.5 text-zinc-500" />
                                </button>
                              ))}
                              {latestJob &&
                                !isActiveStatus(latestJob.status) &&
                                canWrite &&
                                (latestJob.applied_to_project_at ? (
                                  <span
                                    className="ml-auto inline-flex items-center gap-1 rounded-md border border-emerald-500/30 bg-emerald-950/50 px-2 py-0.5 text-[11px] font-medium text-emerald-300/90"
                                    title={`Applied to project${latestJob.applied_commit_sha ? ` (${latestJob.applied_commit_sha.slice(0, 8)})` : ""} at ${new Date(latestJob.applied_to_project_at).toLocaleString()}`}
                                  >
                                    <CheckCircle2 className="h-3 w-3 text-emerald-400" />
                                    Applied to Project
                                    {latestJob.applied_commit_sha && (
                                      <span className="font-mono text-[10px] text-emerald-400/80">
                                        {latestJob.applied_commit_sha.slice(0, 7)}
                                      </span>
                                    )}
                                  </span>
                                ) : (
                                  <button
                                    type="button"
                                    onClick={() => setApplyJob(latestJob)}
                                    className="ml-auto inline-flex items-center gap-1 rounded-md border border-emerald-500/40 bg-emerald-500/10 px-2 py-0.5 text-[11px] font-medium text-emerald-300 hover:bg-emerald-500/20"
                                  >
                                    <GitMerge className="h-3 w-3" />
                                    Apply Latest Job to Project
                                  </button>
                                ))}
                            </div>
                          )}
                        </div>
                      );
                    })}
                  </div>
                )}
              </div>
            )}

            {activeTab === "jobs" && (
              <div className="flex-1 overflow-y-auto p-4">
                {projectJobs.length === 0 ? (
                  <div className="rounded-xl border border-dashed border-zinc-800 bg-zinc-900/30 p-8 text-center">
                    <Sparkles className="mx-auto mb-2 h-7 w-7 text-zinc-600" />
                    <p className="text-sm font-medium text-zinc-300">No jobs run in this project yet</p>
                    <p className="mt-1 text-xs text-zinc-500">
                      Each job gets an isolated branch/workspace cloned from this project and can be merged back when ready.
                    </p>
                    {canWrite && (
                      <button
                        type="button"
                        onClick={() => onLaunchJobForProject(activeProject, null)}
                        className="mt-3 inline-flex items-center gap-1.5 rounded-lg bg-amber-500 px-3 py-1.5 text-xs font-semibold text-zinc-950 hover:bg-amber-400"
                      >
                        <Play className="h-3.5 w-3.5" />
                        Launch Job
                      </button>
                    )}
                  </div>
                ) : (
                  <div className="space-y-2">
                    {projectJobs.map((job) => {
                      const linkedTask = job.task_id
                        ? tasks.find((t) => t.id === job.task_id)
                        : undefined;
                      return (
                        <div
                          key={job.id}
                          className="flex flex-wrap items-center justify-between gap-3 rounded-xl border border-zinc-800/90 bg-zinc-900/50 p-3.5 hover:border-zinc-700/80"
                        >
                          <div className="min-w-0 flex-1">
                            <div className="flex flex-wrap items-center gap-2">
                              <StatusBadge status={job.status} />
                              <button
                                type="button"
                                onClick={() => onOpenJob(job.id)}
                                className="truncate text-left text-sm font-semibold text-zinc-100 hover:text-amber-300"
                              >
                                {job.title}
                              </button>
                              {linkedTask && (
                                <span className="inline-flex items-center gap-1 rounded border border-amber-500/30 bg-amber-500/10 px-1.5 py-0.5 text-[10px] text-amber-300">
                                  <ListTodo className="h-2.5 w-2.5" />
                                  {linkedTask.title}
                                </span>
                              )}
                            </div>
                            <div className="mt-1.5 flex flex-wrap items-center gap-3 text-[11px] text-zinc-400">
                              <span>{agentDisplayName(job.agent)}</span>
                              {job.model && (
                                <span className="font-mono text-zinc-500">{job.model}</span>
                              )}
                              {job.worktree_branch && (
                                <span className="inline-flex items-center gap-1 font-mono text-zinc-400">
                                  <GitBranch className="h-3 w-3 text-zinc-500" />
                                  {job.worktree_branch}
                                </span>
                              )}
                              <span>{formatRelativeTime(job.created_at, Date.now())}</span>
                              {job.input_tokens + job.output_tokens > 0 && (
                                <span className="font-mono text-zinc-500">
                                  {formatTokens(job.input_tokens + job.output_tokens)} tok
                                </span>
                              )}
                              {job.estimated_cost_usd != null && (
                                <span className="font-mono text-zinc-500">
                                  {formatCost(job.estimated_cost_usd)}
                                </span>
                              )}
                            </div>
                          </div>

                          <div className="flex items-center gap-1.5">
                            {canWrite &&
                              !isActiveStatus(job.status) &&
                              (job.applied_to_project_at ? (
                                <span
                                  className="inline-flex items-center gap-1.5 rounded-lg border border-emerald-500/30 bg-emerald-950/50 px-2.5 py-1.5 text-xs font-medium text-emerald-300/90"
                                  title={`Applied to project${job.applied_commit_sha ? ` (${job.applied_commit_sha.slice(0, 8)})` : ""} at ${new Date(job.applied_to_project_at).toLocaleString()}`}
                                >
                                  <CheckCircle2 className="h-3.5 w-3.5 text-emerald-400" />
                                  Applied to Project
                                </span>
                              ) : (
                                <button
                                  type="button"
                                  onClick={() => setApplyJob(job)}
                                  className="inline-flex items-center gap-1.5 rounded-lg border border-emerald-500/40 bg-emerald-500/10 px-2.5 py-1.5 text-xs font-medium text-emerald-300 hover:bg-emerald-500/20"
                                  title="Merge this job's branch changes back into the project"
                                >
                                  <GitMerge className="h-3.5 w-3.5" />
                                  Apply to Project
                                </button>
                              ))}
                            <button
                              type="button"
                              onClick={() => onOpenJob(job.id)}
                              className="inline-flex items-center gap-1 rounded-lg border border-zinc-700 bg-zinc-800 px-2.5 py-1.5 text-xs font-medium text-zinc-200 hover:bg-zinc-700"
                            >
                              Open IDE
                              <ExternalLink className="h-3 w-3" />
                            </button>
                          </div>
                        </div>
                      );
                    })}
                  </div>
                )}
              </div>
            )}

            {activeTab === "files" && (
              <div className="flex min-h-0 flex-1 flex-col overflow-hidden">
                <CodeExplorerPane
                  key={`${activeProject.id}-${gitRefreshNonce}`}
                  projectId={activeProject.id}
                  readOnly={!canWrite}
                />
              </div>
            )}

            {activeTab === "git" && (
              <div className="flex min-h-0 flex-1 flex-col overflow-hidden">
                <GitDiffPane
                  projectId={activeProject.id}
                  readOnly={!canWrite}
                  refreshNonce={gitRefreshNonce}
                />
              </div>
            )}

            {activeTab === "automation" && (
              <div className="flex-1 space-y-5 overflow-y-auto p-4">
                <section>
                  <div className="mb-2 flex items-center justify-between">
                    <h3 className="flex items-center gap-1.5 text-xs font-semibold uppercase tracking-wide text-zinc-400">
                      <GitFork className="h-3.5 w-3.5 text-amber-400" />
                      Project Pipelines ({detail?.pipelines.length ?? 0})
                    </h3>
                    <button
                      type="button"
                      onClick={onOpenPipelines}
                      className="text-xs text-amber-400 hover:text-amber-300"
                    >
                      Open Pipelines Studio →
                    </button>
                  </div>
                  {(detail?.pipelines.length ?? 0) === 0 ? (
                    <div className="rounded-lg border border-dashed border-zinc-800 bg-zinc-900/30 p-5 text-xs text-zinc-500">
                      No pipelines linked to this project yet. Select this project when creating a Pipeline in Pipelines Studio.
                    </div>
                  ) : (
                    <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
                      {detail!.pipelines.map((p) => (
                        <div
                          key={p.id}
                          className="rounded-lg border border-zinc-800 bg-zinc-900/50 p-3"
                        >
                          <div className="text-sm font-semibold text-zinc-100">{p.name}</div>
                          {p.description && (
                            <p className="mt-0.5 text-xs text-zinc-400">{p.description}</p>
                          )}
                          <div className="mt-2 flex items-center gap-3 text-[11px] text-zinc-500">
                            <span>{p.definition.steps.length} steps</span>
                            {p.schedule_enabled && p.schedule_cron && (
                              <span className="font-mono text-amber-400">{p.schedule_cron}</span>
                            )}
                          </div>
                        </div>
                      ))}
                    </div>
                  )}
                </section>

                <section>
                  <div className="mb-2 flex items-center justify-between">
                    <h3 className="flex items-center gap-1.5 text-xs font-semibold uppercase tracking-wide text-zinc-400">
                      <Swords className="h-3.5 w-3.5 text-amber-400" />
                      Project Arena Comparisons ({detail?.comparisons.length ?? 0})
                    </h3>
                    <button
                      type="button"
                      onClick={onOpenArena}
                      className="text-xs text-amber-400 hover:text-amber-300"
                    >
                      Open Arena →
                    </button>
                  </div>
                  {(detail?.comparisons.length ?? 0) === 0 ? (
                    <div className="rounded-lg border border-dashed border-zinc-800 bg-zinc-900/30 p-5 text-xs text-zinc-500">
                      No Arena comparisons linked to this project yet. Select this project when launching a Best-of-N run in Arena.
                    </div>
                  ) : (
                    <div className="space-y-2">
                      {detail!.comparisons.map((c) => (
                        <div
                          key={c.id}
                          className="flex items-center justify-between rounded-lg border border-zinc-800 bg-zinc-900/50 p-3"
                        >
                          <div className="min-w-0">
                            <div className="truncate text-sm font-semibold text-zinc-100">
                              {c.title}
                            </div>
                            <div className="mt-0.5 text-[11px] text-zinc-500">
                              {formatRelativeTime(c.created_at, Date.now())}
                              {c.winner_job_id ? " · Winner selected" : " · Open"}
                            </div>
                          </div>
                          <button
                            type="button"
                            onClick={onOpenArena}
                            className="rounded-md border border-zinc-700 px-2.5 py-1 text-xs text-zinc-300 hover:bg-zinc-800"
                          >
                            View in Arena
                          </button>
                        </div>
                      ))}
                    </div>
                  )}
                </section>
              </div>
            )}
          </>
        )}
      </main>

      {/* Create Project Modal */}
      <CreateProjectModal
        open={createOpen}
        defaultVisibility={defaultVisibility}
        onClose={() => setCreateOpen(false)}
        onOpenGitAuthSettings={onOpenGitAuthSettings}
        onCreated={(proj) => {
          showNotice(`Created project "${proj.name}"`);
          onSelectProject(proj.id);
          void onProjectsChanged(proj.id);
        }}
      />

      {/* Apply Job to Project Modal */}
      <ApplyToProjectModal
        open={Boolean(applyJob)}
        project={activeProject}
        job={applyJob}
        onClose={() => setApplyJob(null)}
        onApplied={(res) => {
          showNotice(res.summary);
          setGitRefreshNonce((n) => n + 1);
          if (selectedProjectId) {
            void Promise.all([
              loadDetail(selectedProjectId),
              onProjectsChanged(selectedProjectId),
            ]);
          }
        }}
      />

      {/* Task Create / Edit Modal */}
      {taskModalOpen && (
        <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/70 p-4 backdrop-blur-sm">
          <div className="w-full max-w-lg overflow-hidden rounded-xl border border-zinc-800 bg-zinc-900 shadow-2xl">
            <div className="flex items-center justify-between border-b border-zinc-800 px-5 py-3.5">
              <h2 className="text-sm font-semibold text-zinc-100">
                {editingTask ? "Edit Task" : "New Project Task"}
              </h2>
              <button
                type="button"
                onClick={() => setTaskModalOpen(false)}
                className="rounded p-1 text-zinc-400 hover:bg-zinc-800 hover:text-zinc-100"
              >
                <X className="h-4 w-4" />
              </button>
            </div>
            <form onSubmit={(e) => void handleSaveTask(e)} className="space-y-3 p-5">
              <div>
                <label className="mb-1 block text-xs font-medium text-zinc-300">Title *</label>
                <input
                  type="text"
                  required
                  value={taskTitle}
                  onChange={(e) => setTaskTitle(e.target.value)}
                  placeholder="e.g. Add pagination to GET /orders"
                  className="w-full rounded-lg border border-zinc-800 bg-zinc-950 px-3 py-2 text-sm text-zinc-100 placeholder-zinc-500 focus:border-amber-500/70 focus:outline-none"
                />
              </div>
              <div>
                <label className="mb-1 block text-xs font-medium text-zinc-300">
                  Description / Agent Instructions
                </label>
                <textarea
                  rows={4}
                  value={taskDescription}
                  onChange={(e) => setTaskDescription(e.target.value)}
                  placeholder="Detailed acceptance criteria or prompt instructions used when launching a job from this task…"
                  className="w-full rounded-lg border border-zinc-800 bg-zinc-950 px-3 py-2 text-xs text-zinc-200 placeholder-zinc-500 focus:border-amber-500/70 focus:outline-none"
                />
              </div>
              <div className="grid grid-cols-2 gap-3">
                <div>
                  <label className="mb-1 block text-xs font-medium text-zinc-300">Status</label>
                  <select
                    value={taskStatus}
                    onChange={(e) => setTaskStatus(e.target.value as ProjectTaskStatus)}
                    className="w-full rounded-lg border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 text-xs text-zinc-200"
                  >
                    <option value="todo">To Do</option>
                    <option value="in_progress">In Progress</option>
                    <option value="blocked">Blocked</option>
                    <option value="done">Done</option>
                  </select>
                </div>
                <div>
                  <label className="mb-1 block text-xs font-medium text-zinc-300">Priority</label>
                  <select
                    value={taskPriority}
                    onChange={(e) => setTaskPriority(e.target.value as ProjectTaskPriority)}
                    className="w-full rounded-lg border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 text-xs text-zinc-200"
                  >
                    <option value="low">Low</option>
                    <option value="medium">Medium</option>
                    <option value="high">High</option>
                    <option value="urgent">Urgent</option>
                  </select>
                </div>
              </div>
              <div className="grid grid-cols-2 gap-3">
                <div>
                  <label className="mb-1 block text-xs font-medium text-zinc-300">
                    Default Agent <span className="text-zinc-500">(optional)</span>
                  </label>
                  <select
                    value={taskDefaultAgent}
                    onChange={(e) => setTaskDefaultAgent(e.target.value)}
                    className="w-full rounded-lg border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 text-xs text-zinc-200"
                  >
                    <option value="">Default</option>
                    {agents
                      .filter((a) => a.kind !== "plugin")
                      .map((a) => (
                        <option key={a.kind} value={a.kind}>
                          {a.display_name}
                        </option>
                      ))}
                  </select>
                </div>
                <div>
                  <label className="mb-1 block text-xs font-medium text-zinc-300">
                    Base Branch <span className="text-zinc-500">(optional)</span>
                  </label>
                  <input
                    type="text"
                    value={taskBaseBranch}
                    onChange={(e) => setTaskBaseBranch(e.target.value)}
                    placeholder="Project default branch"
                    className="w-full rounded-lg border border-zinc-800 bg-zinc-950 px-3 py-1.5 font-mono text-xs text-zinc-200"
                  />
                </div>
              </div>
              <div className="grid grid-cols-2 gap-3">
                <div>
                  <label className="mb-1 block text-xs font-medium text-zinc-300">
                    Labels <span className="text-zinc-500">(comma-separated)</span>
                  </label>
                  <input
                    type="text"
                    value={taskLabelsInput}
                    onChange={(e) => setTaskLabelsInput(e.target.value)}
                    placeholder="backend, bugfix, tests"
                    className="w-full rounded-lg border border-zinc-800 bg-zinc-950 px-3 py-1.5 text-xs text-zinc-200"
                  />
                </div>
                <div>
                  <label className="mb-1 block text-xs font-medium text-zinc-300">
                    Default Model <span className="text-zinc-500">(optional)</span>
                  </label>
                  <input
                    type="text"
                    value={taskDefaultModel}
                    onChange={(e) => setTaskDefaultModel(e.target.value)}
                    placeholder="e.g. claude-sonnet-4"
                    className="w-full rounded-lg border border-zinc-800 bg-zinc-950 px-3 py-1.5 font-mono text-xs text-zinc-200"
                  />
                </div>
              </div>
              <div className="flex justify-end gap-2 pt-2">
                <button
                  type="button"
                  onClick={() => setTaskModalOpen(false)}
                  className="rounded-lg border border-zinc-700 px-3.5 py-1.5 text-xs text-zinc-300 hover:bg-zinc-800"
                >
                  Cancel
                </button>
                <button
                  type="submit"
                  disabled={savingTask || !taskTitle.trim()}
                  className="inline-flex items-center gap-1.5 rounded-lg bg-amber-500 px-4 py-1.5 text-xs font-semibold text-zinc-950 hover:bg-amber-400 disabled:opacity-50"
                >
                  {savingTask && <Loader2 className="h-3.5 w-3.5 animate-spin" />}
                  {editingTask ? "Save Changes" : "Create Task"}
                </button>
              </div>
            </form>
          </div>
        </div>
      )}

      {/* Upload Files to Existing Project Modal */}
      {uploadOpen && activeProject && (
        <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/70 p-4 backdrop-blur-sm">
          <div className="w-full max-w-xl overflow-hidden rounded-xl border border-zinc-800 bg-zinc-900 shadow-2xl">
            <div className="flex items-center justify-between border-b border-zinc-800 px-5 py-3.5">
              <div>
                <h2 className="text-sm font-semibold text-zinc-100">
                  Upload Files to {activeProject.name}
                </h2>
                <p className="text-[11px] text-zinc-400">
                  Add or overwrite files/folders in this project. Committed files are automatically included in new jobs.
                </p>
              </div>
              <button
                type="button"
                onClick={() => setUploadOpen(false)}
                className="rounded p-1 text-zinc-400 hover:bg-zinc-800 hover:text-zinc-100"
              >
                <X className="h-4 w-4" />
              </button>
            </div>
            <form onSubmit={(e) => void handleUploadSubmit(e)} className="space-y-3.5 p-5">
              <div className="flex items-center gap-2">
                <input
                  ref={uploadFileRef}
                  type="file"
                  multiple
                  className="hidden"
                  onChange={(e) => {
                    void handleUploadPick(e.target.files, false);
                    e.target.value = "";
                  }}
                />
                <input
                  ref={uploadFolderRef}
                  type="file"
                  multiple
                  webkitdirectory=""
                  className="hidden"
                  onChange={(e) => {
                    void handleUploadPick(e.target.files, true);
                    e.target.value = "";
                  }}
                />
                <button
                  type="button"
                  onClick={() => uploadFileRef.current?.click()}
                  className="inline-flex items-center gap-1.5 rounded-md border border-zinc-700 bg-zinc-800 px-3 py-1.5 text-xs font-medium text-zinc-200 hover:bg-zinc-700"
                >
                  <FileArchive className="h-3.5 w-3.5 text-amber-400" />
                  Select Files / .zip
                </button>
                <button
                  type="button"
                  onClick={() => uploadFolderRef.current?.click()}
                  className="inline-flex items-center gap-1.5 rounded-md border border-zinc-700 bg-zinc-800 px-3 py-1.5 text-xs font-medium text-zinc-200 hover:bg-zinc-700"
                >
                  <FolderOpen className="h-3.5 w-3.5 text-amber-400" />
                  Select Folder
                </button>
              </div>

              <div
                onDragOver={(e) => {
                  e.preventDefault();
                  setUploadDragging(true);
                }}
                onDragLeave={() => setUploadDragging(false)}
                onDrop={(e) => void handleUploadDrop(e)}
                className={`rounded-xl border-2 border-dashed p-5 text-center transition ${
                  uploadDragging
                    ? "border-amber-400 bg-amber-500/10"
                    : "border-zinc-800 bg-zinc-950/60"
                }`}
              >
                <Upload className="mx-auto mb-1.5 h-5 w-5 text-zinc-500" />
                <p className="text-xs text-zinc-300">
                  Drag &amp; drop files, folders, or a <code className="text-amber-300">.zip</code> archive
                </p>
              </div>

              {uploadFiles.length > 0 && (
                <div className="max-h-40 divide-y divide-zinc-800/60 overflow-y-auto rounded-lg border border-zinc-800 bg-zinc-950">
                  {uploadFiles.slice(0, 60).map((f) => (
                    <div
                      key={f.path}
                      className="flex items-center justify-between px-3 py-1 text-[11px]"
                    >
                      <span className="truncate font-mono text-zinc-300">{f.path}</span>
                      <span className="font-mono text-[10px] text-zinc-500">
                        {formatBytes(f.size)}
                      </span>
                    </div>
                  ))}
                  {uploadFiles.length > 60 && (
                    <div className="px-3 py-1 text-[11px] text-zinc-500">
                      …and {uploadFiles.length - 60} more files
                    </div>
                  )}
                </div>
              )}

              <div className="space-y-2">
                <label className="flex items-center gap-2 text-xs text-zinc-300 cursor-pointer">
                  <input
                    type="checkbox"
                    checked={uploadAutoCommit}
                    onChange={(e) => setUploadAutoCommit(e.target.checked)}
                    className="rounded border-zinc-700 bg-zinc-900 text-amber-500"
                  />
                  Auto-commit uploaded files to the project Git repository
                </label>
                {uploadAutoCommit && (
                  <input
                    type="text"
                    value={uploadCommitMsg}
                    onChange={(e) => setUploadCommitMsg(e.target.value)}
                    placeholder="Commit message (optional)"
                    className="w-full rounded-lg border border-zinc-800 bg-zinc-950 px-3 py-1.5 text-xs text-zinc-200 placeholder-zinc-500"
                  />
                )}
              </div>

              <div className="flex justify-end gap-2 pt-1">
                <button
                  type="button"
                  onClick={() => {
                    setUploadFiles([]);
                    setUploadOpen(false);
                  }}
                  className="rounded-lg border border-zinc-700 px-3.5 py-1.5 text-xs text-zinc-300 hover:bg-zinc-800"
                >
                  Cancel
                </button>
                <button
                  type="submit"
                  disabled={uploading || uploadFiles.length === 0}
                  className="inline-flex items-center gap-1.5 rounded-lg bg-amber-500 px-4 py-1.5 text-xs font-semibold text-zinc-950 hover:bg-amber-400 disabled:opacity-50"
                >
                  {uploading ? <Loader2 className="h-3.5 w-3.5 animate-spin" /> : <Upload className="h-3.5 w-3.5" />}
                  {uploading ? "Uploading…" : `Upload ${uploadFiles.length} File${uploadFiles.length === 1 ? "" : "s"}`}
                </button>
              </div>
            </form>
          </div>
        </div>
      )}

      {/* Edit Project Metadata Modal */}
      {editProjectOpen && (
        <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/70 p-4 backdrop-blur-sm">
          <div className="w-full max-w-md overflow-hidden rounded-xl border border-zinc-800 bg-zinc-900 shadow-2xl">
            <div className="flex items-center justify-between border-b border-zinc-800 px-5 py-3.5">
              <h2 className="text-sm font-semibold text-zinc-100">Edit Project</h2>
              <button
                type="button"
                onClick={() => setEditProjectOpen(false)}
                className="rounded p-1 text-zinc-400 hover:bg-zinc-800 hover:text-zinc-100"
              >
                <X className="h-4 w-4" />
              </button>
            </div>
            <form onSubmit={(e) => void handleSaveProject(e)} className="space-y-3 p-5">
              <div>
                <label className="mb-1 block text-xs font-medium text-zinc-300">Name</label>
                <input
                  type="text"
                  required
                  value={editName}
                  onChange={(e) => setEditName(e.target.value)}
                  className="w-full rounded-lg border border-zinc-800 bg-zinc-950 px-3 py-1.5 text-sm text-zinc-100"
                />
              </div>
              <div>
                <label className="mb-1 block text-xs font-medium text-zinc-300">Description</label>
                <input
                  type="text"
                  value={editDesc}
                  onChange={(e) => setEditDesc(e.target.value)}
                  className="w-full rounded-lg border border-zinc-800 bg-zinc-950 px-3 py-1.5 text-xs text-zinc-200"
                />
              </div>
              <div className="grid grid-cols-2 gap-3">
                <div>
                  <label className="mb-1 block text-xs font-medium text-zinc-300">
                    Default Branch
                  </label>
                  <input
                    type="text"
                    value={editBranch}
                    onChange={(e) => setEditBranch(e.target.value)}
                    className="w-full rounded-lg border border-zinc-800 bg-zinc-950 px-3 py-1.5 font-mono text-xs text-zinc-200"
                  />
                </div>
                <div>
                  <label className="mb-1 block text-xs font-medium text-zinc-300">Visibility</label>
                  <select
                    value={editVis}
                    onChange={(e) => setEditVis(e.target.value as JobVisibility)}
                    className="w-full rounded-lg border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 text-xs text-zinc-200"
                  >
                    <option value="shared">Team</option>
                    <option value="private">Private</option>
                  </select>
                </div>
              </div>
              <div className="flex justify-end gap-2 pt-2">
                <button
                  type="button"
                  onClick={() => setEditProjectOpen(false)}
                  className="rounded-lg border border-zinc-700 px-3.5 py-1.5 text-xs text-zinc-300 hover:bg-zinc-800"
                >
                  Cancel
                </button>
                <button
                  type="submit"
                  disabled={savingProject}
                  className="inline-flex items-center gap-1.5 rounded-lg bg-amber-500 px-4 py-1.5 text-xs font-semibold text-zinc-950 hover:bg-amber-400 disabled:opacity-50"
                >
                  {savingProject && <Loader2 className="h-3.5 w-3.5 animate-spin" />}
                  Save
                </button>
              </div>
            </form>
          </div>
        </div>
      )}

      {/* Delete Project Confirm Modal */}
      {confirmDeleteOpen && activeProject && (
        <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/70 p-4 backdrop-blur-sm">
          <div className="w-full max-w-md overflow-hidden rounded-xl border border-zinc-800 bg-zinc-900 p-5 shadow-2xl">
            <h2 className="text-sm font-semibold text-zinc-100">
              Delete project "{activeProject.name}"?
            </h2>
            <p className="mt-1.5 text-xs text-zinc-400">
              Project tasks will be deleted. Existing jobs, pipelines, and arena history will be preserved and simply unlinked from this project.
            </p>
            {activeProject.source_kind !== "local_path" && (
              <label className="mt-3 flex items-center gap-2 text-xs text-zinc-300 cursor-pointer">
                <input
                  type="checkbox"
                  checked={deleteFilesToo}
                  onChange={(e) => setDeleteFilesToo(e.target.checked)}
                  className="rounded border-zinc-700 bg-zinc-900 text-rose-500"
                />
                Also remove managed project files from shared storage
              </label>
            )}
            <div className="mt-4 flex justify-end gap-2">
              <button
                type="button"
                onClick={() => setConfirmDeleteOpen(false)}
                className="rounded-lg border border-zinc-700 px-3.5 py-1.5 text-xs text-zinc-300 hover:bg-zinc-800"
              >
                Cancel
              </button>
              <button
                type="button"
                disabled={deletingProject}
                onClick={() => void handleDeleteProject()}
                className="inline-flex items-center gap-1.5 rounded-lg bg-rose-600 px-4 py-1.5 text-xs font-semibold text-white hover:bg-rose-500 disabled:opacity-50"
              >
                {deletingProject && <Loader2 className="h-3.5 w-3.5 animate-spin" />}
                Delete Project
              </button>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
