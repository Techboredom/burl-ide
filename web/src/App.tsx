import { useCallback, useEffect, useMemo, useRef, useState, type FormEvent } from "react";
import {
  Activity,
  ArrowLeftRight,
  BarChart3,
  Bot,
  Check,
  Clock,
  Code2,
  Columns2,
  Command,
  Compass,
  Cpu,
  FileDiff,
  Pencil,
  FolderGit2,
  FolderKanban,
  GitBranch,
  GitFork,
  GitMerge,
  Globe,
  Home,
  KeyRound,
  Lock,
  LogIn,
  LogOut,
  Menu,
  MessageSquareText,
  PanelLeftClose,
  PanelLeftOpen,
  Pause,
  Play,
  Plus,
  RotateCcw,
  Send,
  Server,
  Settings,
  ShieldAlert,
  ShieldCheck,
  Square,
  Swords,
  Tag,
  Terminal,
  Trash2,
  User as UserIcon,
  Users,
  Wifi,
  WifiOff,
  X,
} from "lucide-react";
import { api, UnauthorizedError } from "./api";
import { AnalyticsPane } from "./components/AnalyticsPane";
import { ApplyToProjectModal } from "./components/ApplyToProjectModal";
import { ArenaPane } from "./components/ArenaPane";
import { AgentChatPane } from "./components/AgentChatPane";
import { AuditTrailPane } from "./components/AuditTrailPane";
import { BurlAppIcon, BurlLockup, BurlMark, BurlWordmark } from "./components/BurlBrand";
import { CodeExplorerPane } from "./components/CodeExplorerPane";
import {
  CommandPalette,
  type PaletteCommand,
  type PaletteMode,
} from "./components/CommandPalette";
import { GitDiffPane } from "./components/GitDiffPane";
import { HomeDriveView } from "./components/HomeDriveView";
import { JobEventStream } from "./components/JobEventStream";
import { NewJobModal } from "./components/NewJobModal";
import { PipelinesPane } from "./components/PipelinesPane";
import { PreviewPane } from "./components/PreviewPane";
import { ProjectsView } from "./components/ProjectsView";
import { RepoExplorerView } from "./components/RepoExplorerView";
import { SettingsDrawer, type SettingsTab } from "./components/SettingsDrawer";
import {
  SuggestedActionsPanel,
  type SuggestedJobDraft,
} from "./components/SuggestedActionsPanel";
import { roleBadgeClass } from "./components/TeamAndAuditTab";
import { StatusBadge } from "./components/StatusBadge";
import { TerminalPane } from "./components/TerminalPane";
import { useDashboardStream } from "./hooks/useDashboardStream";
import { useJobStream } from "./hooks/useJobStream";
import {
  isActiveStatus,
  type AgentPresetInfo,
  type CreateJobRequest,
  type HealthInfo,
  type Job,
  type JobStatus,
  type MeResponse,
  type ProjectSummary,
  type ProjectTask,
  type RewindJobRequest,
  type ServerInfo,
  type TurnCheckpointInfo,
  type UserJobTemplate,
} from "./types";
import {
  agentDisplayName,
  formatCost,
  formatDuration,
  formatRelativeTime,
  formatTokens,
  repoBasename,
} from "./utils/format";
import {
  DEFAULT_TEMPLATES,
  loadJobTemplates,
  saveJobTemplates,
  type JobTemplate,
} from "./utils/templates";

type FilterTab = "all" | "active" | "done" | "failed";
type OwnerFilter = "all" | "mine" | "team";
type IdeTab = "timeline" | "chat" | "code" | "diff" | "audit" | "preview" | "terminal";
type SplitSide = "left" | "right";

const IDE_TABS: ReadonlyArray<{
  key: IdeTab;
  label: string;
  Icon: typeof Bot;
}> = [
  { key: "chat", label: "Agent Chat", Icon: Bot },
  { key: "code", label: "Code", Icon: Code2 },
  { key: "timeline", label: "Timeline", Icon: MessageSquareText },
  { key: "diff", label: "Diff & Git", Icon: FileDiff },
  { key: "audit", label: "Audit Trail", Icon: ShieldCheck },
  { key: "preview", label: "Preview", Icon: Globe },
  { key: "terminal", label: "Terminal", Icon: Terminal },
];

function pickPartnerTab(tab: IdeTab): IdeTab {
  if (tab === "chat") return "code";
  if (tab === "code") return "chat";
  return "chat";
}

interface PendingApproval {
  requestId: string;
  tool: string;
  title: string;
}

interface PersistedLayout {
  sidebarCollapsed: boolean;
  splitView: boolean;
  splitRatio: number;
  activeTab: IdeTab;
  rightPaneTab: IdeTab;
}

const LAYOUT_STORAGE_KEY = "burl_layout_v1";
const DESKTOP_ALERTS_STORAGE_KEY = "burl_desktop_notifications";
const DEFAULT_DOC_TITLE = "Burl — Agentic Coding Control Plane";

function loadDesktopAlertsEnabled(): boolean {
  try {
    return localStorage.getItem(DESKTOP_ALERTS_STORAGE_KEY) === "true";
  } catch {
    return false;
  }
}
const DEFAULT_LAYOUT: PersistedLayout = {
  sidebarCollapsed: false,
  splitView: false,
  splitRatio: 0.5,
  activeTab: "chat",
  rightPaneTab: "code",
};

function loadLayout(): PersistedLayout {
  try {
    const raw = localStorage.getItem(LAYOUT_STORAGE_KEY);
    if (!raw) return DEFAULT_LAYOUT;
    const p = JSON.parse(raw) as Partial<PersistedLayout>;
    const ratio =
      typeof p.splitRatio === "number" && p.splitRatio >= 0.2 && p.splitRatio <= 0.8
        ? p.splitRatio
        : 0.5;
    const validIdeTabs: IdeTab[] = ["timeline", "chat", "code", "diff", "audit", "preview", "terminal"];
    const activeTab: IdeTab =
      p.activeTab && validIdeTabs.includes(p.activeTab) ? p.activeTab : DEFAULT_LAYOUT.activeTab;
    const rawRight =
      p.rightPaneTab && validIdeTabs.includes(p.rightPaneTab) ? p.rightPaneTab : null;
    const rightPaneTab: IdeTab =
      rawRight && rawRight !== activeTab ? rawRight : pickPartnerTab(activeTab);
    return {
      sidebarCollapsed: Boolean(p.sidebarCollapsed),
      splitView: Boolean(p.splitView),
      splitRatio: ratio,
      activeTab,
      rightPaneTab,
    };
  } catch {
    return DEFAULT_LAYOUT;
  }
}

function userInitials(name?: string | null): string {
  const cleaned = (name ?? "U").trim();
  const parts = cleaned.split(/\s+/).filter(Boolean);
  if (parts.length >= 2) {
    return `${parts[0][0]}${parts[1][0]}`.toUpperCase();
  }
  return cleaned.slice(0, 2).toUpperCase() || "U";
}

function serverTemplateToLocal(t: UserJobTemplate): JobTemplate {
  return {
    id: t.id,
    name: t.name,
    description: t.description,
    agent: t.agent,
    prompt: t.prompt,
    model: t.model,
    max_turns: t.max_turns,
    max_cost_usd: t.max_cost_usd,
    thinking_token_budget: t.thinking_token_budget,
    orchestrator_model: t.orchestrator_model,
    orchestrator_thinking_token_budget: t.orchestrator_thinking_token_budget,
    system_prompt: t.system_prompt,
    system_prompt_replace: t.system_prompt_replace,
    auto_spawn_jobs: t.auto_spawn_jobs,
    auto_spawn_max_depth: t.auto_spawn_max_depth,
    auto_spawn_max_children: t.auto_spawn_max_children,
    require_approval: t.require_approval,
    visibility: t.visibility,
  };
}

function useMediaQuery(query: string): boolean {
  const [matches, setMatches] = useState(() =>
    typeof window !== "undefined" ? window.matchMedia(query).matches : true
  );
  useEffect(() => {
    const mql = window.matchMedia(query);
    setMatches(mql.matches);
    const onChange = (e: MediaQueryListEvent) => setMatches(e.matches);
    mql.addEventListener("change", onChange);
    return () => mql.removeEventListener("change", onChange);
  }, [query]);
  return matches;
}

export function App() {
  const initialLayout = useMemo(loadLayout, []);
  const isDesktop = useMediaQuery("(min-width: 1024px)");

  const [authReady, setAuthReady] = useState(false);
  const [needsAuth, setNeedsAuth] = useState(false);
  const [sessionExpiredNotice, setSessionExpiredNotice] = useState<string | null>(null);
  const wasAuthenticatedRef = useRef(false);
  const loggingOutRef = useRef(false);
  const handlingExpiryRef = useRef(false);
  const [tokenInput, setTokenInput] = useState("");
  const [loginUsername, setLoginUsername] = useState("");
  const [loginPassword, setLoginPassword] = useState("");
  const [loginTab, setLoginTab] = useState<"password" | "token">("password");
  const [authError, setAuthError] = useState<string | null>(() => {
    const params = new URLSearchParams(window.location.search);
    const err = params.get("auth_error");
    return err ? `SSO sign-in failed (${err}). Please try again.` : null;
  });
  const [authSubmitting, setAuthSubmitting] = useState(false);
  const [healthInfo, setHealthInfo] = useState<HealthInfo | null>(null);
  const [me, setMe] = useState<MeResponse | null>(null);
  const [profileMenuOpen, setProfileMenuOpen] = useState(false);
  const profileMenuRef = useRef<HTMLDivElement | null>(null);

  const [serverInfo, setServerInfo] = useState<ServerInfo | null>(null);
  const [agents, setAgents] = useState<AgentPresetInfo[]>([]);
  const [workspaceMode, setWorkspaceMode] = useState<
    "projects" | "jobs" | "explorer" | "home" | "pipelines" | "arena" | "analytics"
  >(() => {
    const params = new URLSearchParams(window.location.search);
    const v = params.get("view");
    if (v === "projects") return "projects";
    if (v === "explorer" || v === "repos" || v === "files") return "explorer";
    if (v === "home") return "home";
    if (v === "pipelines") return "pipelines";
    if (v === "arena") return "arena";
    if (v === "analytics") return "analytics";
    return "jobs";
  });
  const [projects, setProjects] = useState<ProjectSummary[]>([]);
  const [selectedProjectId, setSelectedProjectId] = useState<string | null>(() => {
    const params = new URLSearchParams(window.location.search);
    return params.get("project");
  });
  const [projectFilter, setProjectFilter] = useState<string>("all");
  const [groupByProject, setGroupByProject] = useState<boolean>(false);
  const [initialJobProject, setInitialJobProject] = useState<{
    projectId: string;
    task: ProjectTask | null;
  } | null>(null);
  const [applyJobModalOpen, setApplyJobModalOpen] = useState(false);
  const [applyNotice, setApplyNotice] = useState<string | null>(null);
  const [selectedJobId, setSelectedJobId] = useState<string | null>(() => {
    const params = new URLSearchParams(window.location.search);
    return params.get("job");
  });
  const [filterTab, setFilterTab] = useState<FilterTab>("all");
  const [ownerFilter, setOwnerFilter] = useState<OwnerFilter>("all");
  const [searchQuery, setSearchQuery] = useState("");
  const [newJobOpen, setNewJobOpen] = useState(false);
  const [initialTemplate, setInitialTemplate] = useState<JobTemplate | null>(null);
  const [initialJobDraft, setInitialJobDraft] = useState<SuggestedJobDraft | null>(null);
  const [initialJobRepo, setInitialJobRepo] = useState<{
    repoPath: string;
    baseBranch: string | null;
  } | null>(null);
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [settingsInitialTab, setSettingsInitialTab] = useState<SettingsTab>("general");
  const [templates, setTemplates] = useState<JobTemplate[]>(loadJobTemplates);

  // Command Palette & Quick File Finder
  const [paletteOpen, setPaletteOpen] = useState(false);
  const [paletteMode, setPaletteMode] = useState<PaletteMode>("commands");
  const [openFileReq, setOpenFileReq] = useState<{ path: string; nonce: number } | null>(null);
  const [focusSeq, setFocusSeq] = useState<{ seq: number; nonce: number } | null>(null);
  const [searchFocusNonce, setSearchFocusNonce] = useState(0);

  // Phase 7C: Browser Desktop Notifications & unread tab badge
  const [desktopAlertsEnabled, setDesktopAlertsEnabled] = useState<boolean>(loadDesktopAlertsEnabled);
  const [unreadAlerts, setUnreadAlerts] = useState(0);
  const prevJobStatusesRef = useRef<Map<string, JobStatus> | null>(null);

  const [mobileSidebarOpen, setMobileSidebarOpen] = useState(false);
  const [sidebarCollapsed, setSidebarCollapsed] = useState(initialLayout.sidebarCollapsed);

  // IDE view state (persisted)
  const [activeTab, setActiveTab] = useState<IdeTab>(initialLayout.activeTab);
  const [splitView, setSplitView] = useState(initialLayout.splitView);
  const [splitRatio, setSplitRatio] = useState(initialLayout.splitRatio);
  const [rightPaneTab, setRightPaneTab] = useState<IdeTab>(initialLayout.rightPaneTab);
  const [focusedSplitPane, setFocusedSplitPane] = useState<SplitSide>("left");
  const [draggingSplit, setDraggingSplit] = useState(false);
  const splitContainerRef = useRef<HTMLDivElement | null>(null);

  const [actionBusy, setActionBusy] = useState(false);
  const [actionError, setActionError] = useState<string | null>(null);
  const [followupPrompt, setFollowupPrompt] = useState("");
  const [resumeError, setResumeError] = useState<string | null>(null);
  const [steerInput, setSteerInput] = useState("");
  const [steerError, setSteerError] = useState<string | null>(null);
  const [turnCheckpoints, setTurnCheckpoints] = useState<TurnCheckpointInfo[]>([]);
  const [diffRefreshNonce, setDiffRefreshNonce] = useState(0);
  const [nowMs, setNowMs] = useState(() => Date.now());

  // Phase 20: Handle PWA Service Worker push notification deep-links (including ?approval=<id>)
  useEffect(() => {
    const params = new URLSearchParams(window.location.search);
    const approvalParam = params.get("approval");
    const jobParam = params.get("job");
    if (jobParam && approvalParam) {
      setWorkspaceMode("jobs");
      setSelectedJobId(jobParam);
      setActiveTab("timeline");
    }

    if (typeof navigator === "undefined" || !("serviceWorker" in navigator)) return;
    const onSwMessage = (ev: MessageEvent) => {
      const msg = ev.data;
      if (!msg || typeof msg !== "object" || msg.type !== "burl:navigate") return;
      if (typeof msg.job_id === "string" && msg.job_id) {
        if (
          ideDirtyRef.current &&
          !window.confirm(
            "You have unsaved changes in the editor. Navigate to the notification job and discard them?"
          )
        ) {
          return;
        }
        ideDirtyRef.current = false;
        setWorkspaceMode("jobs");
        setSelectedJobId(msg.job_id);
        setActiveTab("timeline");
      }
    };
    navigator.serviceWorker.addEventListener("message", onSwMessage);
    return () => navigator.serviceWorker.removeEventListener("message", onSwMessage);
  }, []);

  // Persist layout state
  useEffect(() => {
    try {
      const payload: PersistedLayout = {
        sidebarCollapsed,
        splitView,
        splitRatio,
        activeTab,
        rightPaneTab,
      };
      localStorage.setItem(LAYOUT_STORAGE_KEY, JSON.stringify(payload));
    } catch {
      // ignore storage errors
    }
  }, [sidebarCollapsed, splitView, splitRatio, activeTab, rightPaneTab]);

  // Draggable split divider mouse handling
  useEffect(() => {
    if (!draggingSplit) return;
    const onMove = (e: MouseEvent) => {
      const el = splitContainerRef.current;
      if (!el) return;
      const rect = el.getBoundingClientRect();
      if (rect.width <= 0) return;
      const raw = (e.clientX - rect.left) / rect.width;
      setSplitRatio(Math.min(0.8, Math.max(0.2, raw)));
    };
    const onUp = () => setDraggingSplit(false);
    window.addEventListener("mousemove", onMove);
    window.addEventListener("mouseup", onUp);
    document.body.style.cursor = "col-resize";
    document.body.style.userSelect = "none";
    return () => {
      window.removeEventListener("mousemove", onMove);
      window.removeEventListener("mouseup", onUp);
      document.body.style.cursor = "";
      document.body.style.userSelect = "";
    };
  }, [draggingSplit]);

  useEffect(() => {
    if (!profileMenuOpen) return;
    const onDocClick = (e: MouseEvent) => {
      if (profileMenuRef.current && !profileMenuRef.current.contains(e.target as Node)) {
        setProfileMenuOpen(false);
      }
    };
    document.addEventListener("mousedown", onDocClick);
    return () => document.removeEventListener("mousedown", onDocClick);
  }, [profileMenuOpen]);

  const bootstrap = async () => {
    setAuthError(null);
    try {
      const h = await api.health().catch(() => null);
      if (h) setHealthInfo(h);
      const [meRes, info, presetList, serverTemplates, projectList] = await Promise.all([
        api.me(),
        api.info(),
        api.agents(),
        api.listMyTemplates().catch(() => [] as UserJobTemplate[]),
        api.listProjects().catch(() => [] as ProjectSummary[]),
      ]);
      setMe(meRes);
      setServerInfo(info);
      setAgents(presetList);
      setProjects(projectList);
      if (serverTemplates.length > 0) {
        const mapped = serverTemplates.map(serverTemplateToLocal);
        setTemplates(mapped);
        saveJobTemplates(mapped);
      }
      wasAuthenticatedRef.current = true;
      handlingExpiryRef.current = false;
      setSessionExpiredNotice(null);
      setNeedsAuth(false);
      setAuthReady(true);
    } catch (err) {
      if (err instanceof UnauthorizedError) {
        setMe(null);
        setNeedsAuth(true);
        setAuthReady(false);
      } else {
        setAuthError(err instanceof Error ? err.message : "Unable to reach Burl server");
      }
    }
  };

  useEffect(() => {
    void bootstrap();
  }, []);

  // Warn before closing/reloading the browser tab while the Web IDE has unsaved edits.
  useEffect(() => {
    const onBeforeUnload = (e: BeforeUnloadEvent) => {
      if (!ideDirtyRef.current) return;
      e.preventDefault();
      e.returnValue = "";
    };
    window.addEventListener("beforeunload", onBeforeUnload);
    return () => window.removeEventListener("beforeunload", onBeforeUnload);
  }, []);

  // Mid-session expiry: only trigger once the user was previously authenticated and
  // is not deliberately logging out, deduplicated across parallel in-flight requests.
  useEffect(() => {
    const onSessionExpired = (event: Event) => {
      if (!wasAuthenticatedRef.current || loggingOutRef.current || handlingExpiryRef.current) {
        return;
      }
      handlingExpiryRef.current = true;
      const detail = (event as CustomEvent<{ path?: string; staleCookie?: boolean }>).detail;
      setSessionExpiredNotice(
        ideDirtyRef.current
          ? "Your session expired. Sign in again to keep your unsaved editor changes."
          : "Your session expired. Please sign in again."
      );
      setMe(null);
      setNeedsAuth(true);
      setAuthReady(false);
      // Clear the stale cookie server-side if middleware did not already send a Clear-Cookie header.
      if (!detail?.staleCookie) {
        try {
          void fetch("/api/v1/auth/logout", {
            method: "POST",
            credentials: "include",
          }).catch(() => undefined);
        } catch {
          // ignore logout dispatch errors
        }
      }
    };
    window.addEventListener("burl:session-expired", onSessionExpired);
    return () => window.removeEventListener("burl:session-expired", onSessionExpired);
  }, []);

  const { jobs, connectionState } = useDashboardStream(authReady);

  // Tick every second only while at least one job is active on the jobs view;
  // otherwise refresh relative timestamps once a minute.
  const hasJobs = jobs.length > 0;
  const hasActiveJobs = useMemo(() => jobs.some((j) => isActiveStatus(j.status)), [jobs]);
  useEffect(() => {
    if (!authReady || workspaceMode !== "jobs" || !hasJobs) return;
    setNowMs(Date.now());
    const id = window.setInterval(() => setNowMs(Date.now()), hasActiveJobs ? 1000 : 60_000);
    return () => window.clearInterval(id);
  }, [authReady, workspaceMode, hasJobs, hasActiveJobs]);

  const handleDesktopAlertsChange = (enabled: boolean) => {
    setDesktopAlertsEnabled(enabled);
    try {
      localStorage.setItem(DESKTOP_ALERTS_STORAGE_KEY, enabled ? "true" : "false");
    } catch {
      // ignore storage errors
    }
  };

  // Update browser tab title with unread alert badge
  useEffect(() => {
    document.title = unreadAlerts > 0 ? `(${unreadAlerts}) Burl` : DEFAULT_DOC_TITLE;
    return () => {
      document.title = DEFAULT_DOC_TITLE;
    };
  }, [unreadAlerts]);

  // Clear unread badge when user returns to the tab
  useEffect(() => {
    const clearUnread = () => {
      if (!document.hidden) {
        setUnreadAlerts(0);
      }
    };
    window.addEventListener("focus", clearUnread);
    document.addEventListener("visibilitychange", clearUnread);
    return () => {
      window.removeEventListener("focus", clearUnread);
      document.removeEventListener("visibilitychange", clearUnread);
    };
  }, []);

  // Watch job status transitions to fire browser alerts when tab is in background
  useEffect(() => {
    if (jobs.length === 0) return;
    const prev = prevJobStatusesRef.current;
    const nextMap = new Map<string, JobStatus>();
    for (const j of jobs) {
      nextMap.set(j.id, j.status);
    }

    if (prev !== null) {
      let newAlerts = 0;
      for (const job of jobs) {
        const oldStatus = prev.get(job.id);
        if (!oldStatus || oldStatus === job.status) continue;
        const becameTerminal =
          isActiveStatus(oldStatus) &&
          (job.status === "succeeded" || job.status === "failed" || job.status === "cancelled");
        const needsApproval =
          oldStatus !== "waiting_for_input" && job.status === "waiting_for_input";

        if ((becameTerminal || needsApproval) && document.hidden) {
          newAlerts += 1;
          if (
            desktopAlertsEnabled &&
            typeof window !== "undefined" &&
            "Notification" in window &&
            Notification.permission === "granted"
          ) {
            const heading = needsApproval
              ? `Approval needed: ${job.title}`
              : job.status === "succeeded"
                ? `Job succeeded: ${job.title}`
                : job.status === "failed"
                  ? `Job failed: ${job.title}`
                  : `Job cancelled: ${job.title}`;
            const notif = new Notification(heading, {
              body: `${agentDisplayName(job.agent, job.runtime_plugin_id)} · ${repoBasename(job.repo_path)}`,
              tag: `burl-job-${job.id}-${job.status}`,
            });
            notif.onclick = () => {
              window.focus();
              attemptSwitchJob(job.id);
              notif.close();
            };
          }
        }
      }
      if (newAlerts > 0) {
        setUnreadAlerts((c) => c + newAlerts);
      }
    }

    prevJobStatusesRef.current = nextMap;
  }, [jobs, desktopAlertsEnabled]);

  useEffect(() => {
    if (jobs.length === 0) {
      setSelectedJobId(null);
      return;
    }
    if (!selectedJobId || !jobs.some((j) => j.id === selectedJobId)) {
      setSelectedJobId(jobs[0].id);
    }
  }, [jobs, selectedJobId]);

  useEffect(() => {
    setActionError(null);
    setResumeError(null);
    setSteerError(null);
    setOpenFileReq(null);
    setFocusSeq(null);
  }, [selectedJobId]);

  // Global Cmd/Ctrl+K (Command Palette) and Cmd/Ctrl+P (Quick File Finder)
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (!(e.metaKey || e.ctrlKey) || e.altKey) return;
      const key = e.key.toLowerCase();
      if (key === "k") {
        e.preventDefault();
        setPaletteMode("commands");
        setPaletteOpen((prev) => (prev && paletteMode === "commands" ? false : true));
      } else if (key === "p") {
        e.preventDefault();
        setPaletteMode("files");
        setPaletteOpen((prev) => (prev && paletteMode === "files" ? false : true));
      } else if (key === "f" && e.shiftKey) {
        e.preventDefault();
        setSearchFocusNonce((n) => n + 1);
        // Route via state setters: keep split panes distinct when splitView is enabled
        if (splitView) {
          if (activeTab === "code") {
            setFocusedSplitPane("left");
          } else if (rightPaneTab === "code") {
            setFocusedSplitPane("right");
          } else if (focusedSplitPane === "right") {
            setRightPaneTab("code");
          } else {
            setActiveTab("code");
          }
        } else {
          setActiveTab("code");
        }
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [paletteMode, splitView, activeTab, rightPaneTab, focusedSplitPane]);

  const selectedJob: Job | null = useMemo(
    () => jobs.find((j) => j.id === selectedJobId) ?? null,
    [jobs, selectedJobId]
  );

  // Unsaved-changes guard for switching jobs, IDE tabs, or workspace modes
  const ideDirtyRef = useRef(false);
  const selectedJobIdRef = useRef<string | null>(selectedJobId);
  selectedJobIdRef.current = selectedJobId;
  const handleEditorDirtyChange = useCallback((dirty: boolean) => {
    ideDirtyRef.current = dirty;
  }, []);
  const confirmDiscardEditorIfNeeded = useCallback((promptText: string): boolean => {
    if (!ideDirtyRef.current) return true;
    if (!window.confirm(promptText)) {
      return false;
    }
    ideDirtyRef.current = false;
    return true;
  }, []);
  const attemptSwitchJob = useCallback(
    (jobId: string | null): boolean => {
      if (jobId === selectedJobIdRef.current) {
        return true;
      }
      if (
        !confirmDiscardEditorIfNeeded(
          "You have unsaved changes in the editor. Switch jobs anyway and discard them?"
        )
      ) {
        return false;
      }
      setSelectedJobId(jobId);
      return true;
    },
    [confirmDiscardEditorIfNeeded]
  );
  const attemptSetWorkspaceMode = useCallback(
    (
      mode: "projects" | "jobs" | "explorer" | "home" | "pipelines" | "arena" | "analytics"
    ): boolean => {
      if (mode === workspaceMode) return true;
      if (
        workspaceMode === "jobs" &&
        !confirmDiscardEditorIfNeeded(
          "You have unsaved changes in the editor. Leave the Jobs IDE and discard them?"
        )
      ) {
        return false;
      }
      setWorkspaceMode(mode);
      return true;
    },
    [workspaceMode, confirmDiscardEditorIfNeeded]
  );

  const { events, status: streamStatus, lastSeq, participants } = useJobStream(selectedJobId, authReady);

  const pendingApprovals = useMemo<PendingApproval[]>(() => {
    const resolved = new Set<string>();
    for (const ev of events) {
      if (ev.payload.kind === "approval_resolved") {
        resolved.add(ev.payload.request_id);
      }
    }
    const pending: PendingApproval[] = [];
    for (const ev of events) {
      if (
        ev.payload.kind === "approval_requested" &&
        !resolved.has(ev.payload.request_id)
      ) {
        pending.push({
          requestId: ev.payload.request_id,
          tool: ev.payload.tool,
          title: ev.payload.title,
        });
      }
    }
    return pending;
  }, [events]);

  const counts = useMemo(() => {
    let active = 0;
    let done = 0;
    let failed = 0;
    for (const j of jobs) {
      if (isActiveStatus(j.status)) active++;
      else if (j.status === "succeeded") done++;
      else failed++;
    }
    return { all: jobs.length, active, done, failed };
  }, [jobs]);

  const currentUserId = me?.user.user_id ?? null;

  const projectsById = useMemo(() => {
    const m = new Map<string, ProjectSummary>();
    for (const p of projects) m.set(p.id, p);
    return m;
  }, [projects]);

  const reloadProjects = async (preferredId?: string | null) => {
    try {
      const list = await api.listProjects();
      setProjects(list);
      if (preferredId !== undefined) {
        setSelectedProjectId(preferredId);
      }
    } catch {
      // ignore background refresh error
    }
  };

  const filteredJobs = useMemo(() => {
    const q = searchQuery.trim().toLowerCase();
    return jobs.filter((job) => {
      if (filterTab === "active" && !isActiveStatus(job.status)) return false;
      if (filterTab === "done" && job.status !== "succeeded") return false;
      if (filterTab === "failed" && job.status !== "failed" && job.status !== "cancelled") {
        return false;
      }
      if (ownerFilter === "mine" && currentUserId && job.created_by !== currentUserId) {
        return false;
      }
      if (ownerFilter === "team" && currentUserId && job.created_by === currentUserId) {
        return false;
      }
      if (projectFilter === "none" && job.project_id) return false;
      if (projectFilter !== "all" && projectFilter !== "none" && job.project_id !== projectFilter) {
        return false;
      }
      if (!q) return true;
      const projName = job.project_id ? projectsById.get(job.project_id)?.name ?? "" : "";
      return (
        job.title.toLowerCase().includes(q) ||
        job.prompt.toLowerCase().includes(q) ||
        job.repo_path.toLowerCase().includes(q) ||
        job.agent.toLowerCase().includes(q) ||
        projName.toLowerCase().includes(q) ||
        (job.created_by_name ?? "").toLowerCase().includes(q)
      );
    });
  }, [jobs, filterTab, ownerFilter, projectFilter, projectsById, currentUserId, searchQuery]);

  const groupedJobs = useMemo(() => {
    if (!groupByProject) return null;
    const groups = new Map<string, { id: string | null; name: string; jobs: Job[] }>();
    for (const j of filteredJobs) {
      const pid = j.project_id ?? null;
      const key = pid ?? "__standalone__";
      const label = pid ? projectsById.get(pid)?.name ?? "Project" : "Standalone Jobs";
      let grp = groups.get(key);
      if (!grp) {
        grp = { id: pid, name: label, jobs: [] };
        groups.set(key, grp);
      }
      grp.jobs.push(j);
    }
    return Array.from(groups.values()).sort((a, b) => {
      if (a.id === null) return 1;
      if (b.id === null) return -1;
      return a.name.localeCompare(b.name);
    });
  }, [filteredJobs, groupByProject, projectsById]);

  // Deduplicate presence per user+surface for crisp header chips
  const uniqueParticipants = useMemo(() => {
    const seen = new Map<string, (typeof participants)[number]>();
    for (const part of participants) {
      const key = `${part.user_id}:${part.surface}`;
      if (!seen.has(key)) seen.set(key, part);
    }
    return Array.from(seen.values());
  }, [participants]);

  // RBAC UI capabilities (always enforced authoritatively by the backend too)
  const userRole = me?.user.role ?? "admin";
  const canCreateJobs = me ? me.permissions.can_create_jobs : true;
  const isSelectedJobOwner =
    !selectedJob ||
    !selectedJob.created_by ||
    (currentUserId !== null && selectedJob.created_by === currentUserId);
  const canWriteSelectedJob =
    userRole === "admin" ||
    userRole === "operator" ||
    (userRole === "developer" && isSelectedJobOwner);
  const canApproveOrHaltSelectedJob =
    userRole === "admin" ||
    userRole === "operator" ||
    userRole === "approver" ||
    (userRole === "developer" && isSelectedJobOwner);

  const openSettingsTab = (tab: SettingsTab) => {
    setSettingsInitialTab(tab);
    setSettingsOpen(true);
    setProfileMenuOpen(false);
  };

  const handleAuthSubmit = async (e: FormEvent) => {
    e.preventDefault();
    const raw = tokenInput.trim();
    if (!raw) return;
    setAuthSubmitting(true);
    setAuthError(null);
    setSessionExpiredNotice(null);
    try {
      // Exchange token/PAT for an HttpOnly SameSite=Lax browser session cookie
      await api.tokenLogin(raw);
      setTokenInput("");
      await bootstrap();
    } catch (err) {
      setAuthError(err instanceof Error ? err.message : "Invalid or revoked token");
    } finally {
      setAuthSubmitting(false);
    }
  };

  const handlePasswordAuthSubmit = async (e: FormEvent) => {
    e.preventDefault();
    const uname = loginUsername.trim();
    if (!uname || !loginPassword) return;
    setAuthSubmitting(true);
    setAuthError(null);
    setSessionExpiredNotice(null);
    try {
      await api.passwordLogin(uname, loginPassword);
      setLoginPassword("");
      await bootstrap();
    } catch (err) {
      setAuthError(err instanceof Error ? err.message : "Invalid username or password");
    } finally {
      setAuthSubmitting(false);
    }
  };

  const handleLogout = async () => {
    setProfileMenuOpen(false);
    loggingOutRef.current = true;
    wasAuthenticatedRef.current = false;
    handlingExpiryRef.current = false;
    setSessionExpiredNotice(null);
    setMe(null);
    setAuthReady(false);
    setNeedsAuth(true);
    try {
      await api.logout();
    } catch {
      // ignore logout errors
    } finally {
      await bootstrap();
      loggingOutRef.current = false;
    }
  };

  const handleCreateJob = async (req: CreateJobRequest) => {
    const created = await api.createJob(req);
    if (attemptSwitchJob(created.id)) {
      setActiveTab("code");
      setMobileSidebarOpen(false);
    }
  };

  const handleSaveTemplate = (tpl: Omit<JobTemplate, "id">) => {
    const localId = `tpl-${Date.now()}`;
    const next: JobTemplate[] = [{ ...tpl, id: localId }, ...templates];
    setTemplates(next);
    saveJobTemplates(next);
    void api
      .upsertMyTemplate({
        id: localId,
        name: tpl.name,
        description: tpl.description,
        agent: tpl.agent,
        prompt: tpl.prompt,
        model: tpl.model,
        max_turns: tpl.max_turns,
        max_cost_usd: tpl.max_cost_usd,
        thinking_token_budget: tpl.thinking_token_budget,
        orchestrator_model: tpl.orchestrator_model,
        orchestrator_thinking_token_budget: tpl.orchestrator_thinking_token_budget,
        system_prompt: tpl.system_prompt,
        system_prompt_replace: tpl.system_prompt_replace,
        auto_spawn_jobs: tpl.auto_spawn_jobs,
        auto_spawn_max_depth: tpl.auto_spawn_max_depth,
        auto_spawn_max_children: tpl.auto_spawn_max_children,
        require_approval: tpl.require_approval,
        visibility: tpl.visibility ?? "shared",
      })
      .catch(() => {});
  };

  const handleDeleteTemplate = (id: string) => {
    const next = templates.filter((t) => t.id !== id);
    setTemplates(next);
    saveJobTemplates(next);
    void api.deleteMyTemplate(id).catch(() => {});
  };

  const handleResetTemplates = () => {
    setTemplates(DEFAULT_TEMPLATES);
    saveJobTemplates(DEFAULT_TEMPLATES);
  };

  const handleResetLayout = () => {
    setSidebarCollapsed(DEFAULT_LAYOUT.sidebarCollapsed);
    setSplitView(DEFAULT_LAYOUT.splitView);
    setSplitRatio(DEFAULT_LAYOUT.splitRatio);
    setActiveTab(DEFAULT_LAYOUT.activeTab);
    setRightPaneTab(DEFAULT_LAYOUT.rightPaneTab);
  };

  const handleCancel = async (job: Job) => {
    setActionError(null);
    setActionBusy(true);
    try {
      await api.cancelJob(job.id);
    } catch (err) {
      setActionError(err instanceof Error ? err.message : "Failed to cancel job");
    } finally {
      setActionBusy(false);
    }
  };

  const handlePauseToggle = async (job: Job) => {
    setActionError(null);
    setActionBusy(true);
    try {
      if (job.status === "paused") {
        await api.unpauseJob(job.id);
      } else {
        await api.pauseJob(job.id);
      }
    } catch (err) {
      setActionError(err instanceof Error ? err.message : "Failed to update job pause state");
    } finally {
      setActionBusy(false);
    }
  };

  const handleSteer = async (e: FormEvent) => {
    e.preventDefault();
    if (!selectedJob || !steerInput.trim()) return;
    setSteerError(null);
    setActionBusy(true);
    try {
      await api.steerJob(selectedJob.id, steerInput.trim());
      setSteerInput("");
    } catch (err) {
      setSteerError(err instanceof Error ? err.message : "Failed to inject steering message");
    } finally {
      setActionBusy(false);
    }
  };

  const handleResolveApproval = async (
    requestId: string,
    approved: boolean,
    note?: string
  ) => {
    if (!selectedJob) return;
    setActionError(null);
    try {
      await api.resolveApproval(selectedJob.id, requestId, approved, note);
    } catch (err) {
      setActionError(err instanceof Error ? err.message : "Failed to resolve approval");
    }
  };

  const handleRetry = async (job: Job) => {
    setActionError(null);
    setActionBusy(true);
    try {
      const created = await api.retryJob(job.id);
      attemptSwitchJob(created.id);
    } catch (err) {
      setActionError(err instanceof Error ? err.message : "Failed to retry job");
    } finally {
      setActionBusy(false);
    }
  };

  // Re-run a finished/failed job with edits to prompt, model, agent, queue/tags, or guardrails
  const handleEditRetry = (job: Job) => {
    setInitialTemplate(null);
    setInitialJobRepo(null);
    setInitialJobProject(null);
    setInitialJobDraft({
      title: job.title,
      prompt: job.prompt,
      projectId: job.project_id ?? null,
      taskId: job.task_id ?? null,
      repoPath: job.repo_path,
      baseBranch: job.base_branch ?? null,
      agent: job.agent,
      runtimePluginId: job.runtime_plugin_id ?? null,
      model: job.model ?? null,
      commandOverride: job.command_override ?? null,
      requireApproval: job.require_approval,
      visibility: job.visibility ?? "shared",
      maxTurns: job.max_turns ?? null,
      maxCostUsd: job.max_cost_usd ?? null,
      thinkingTokenBudget: job.thinking_token_budget ?? null,
      orchestratorModel: job.orchestrator_model ?? null,
      orchestratorThinkingTokenBudget: job.orchestrator_thinking_token_budget ?? null,
      systemPrompt: job.system_prompt ?? null,
      systemPromptReplace: job.system_prompt_replace ?? false,
      autoSpawnJobs: job.auto_spawn_jobs ?? false,
      autoSpawnMaxDepth: job.auto_spawn_max_depth ?? null,
      autoSpawnMaxChildren: job.auto_spawn_max_children ?? null,
      runnerTags: job.runner_tags ?? null,
      queueName: job.queue ?? null,
    });
    setNewJobOpen(true);
  };

  const handleResume = async (e: FormEvent) => {
    e.preventDefault();
    if (!selectedJob) return;
    setResumeError(null);
    setActionBusy(true);
    try {
      await api.resumeJob(selectedJob.id, followupPrompt);
      setFollowupPrompt("");
    } catch (err) {
      setResumeError(err instanceof Error ? err.message : "Failed to resume job");
    } finally {
      setActionBusy(false);
    }
  };

  const selectedJobIdForCp = selectedJob?.id ?? null;
  const selectedJobAgent = selectedJob?.agent ?? null;
  const selectedJobTurns = selectedJob?.turns ?? 0;
  const selectedJobStatus = selectedJob?.status ?? null;
  const selectedJobHasCp = selectedJob?.has_checkpoint ?? false;

  useEffect(() => {
    if (!selectedJobIdForCp || selectedJobAgent !== "native") {
      setTurnCheckpoints([]);
      return;
    }
    let cancelled = false;
    api
      .listJobCheckpoints(selectedJobIdForCp)
      .then((list) => {
        if (!cancelled) setTurnCheckpoints(list);
      })
      .catch(() => {
        if (!cancelled) setTurnCheckpoints([]);
      });
    return () => {
      cancelled = true;
    };
  }, [
    selectedJobIdForCp,
    selectedJobAgent,
    selectedJobTurns,
    selectedJobStatus,
    selectedJobHasCp,
  ]);

  const handleRewindTurn = async (req: RewindJobRequest) => {
    if (!selectedJob) return;
    await api.rewindJob(selectedJob.id, req);
    const updatedList = await api.listJobCheckpoints(selectedJob.id).catch(() => []);
    setTurnCheckpoints(updatedList);
    setDiffRefreshNonce((n) => n + 1);
  };

  const handleSendDiffReview = async (markdownPrompt: string) => {
    if (!selectedJob) return;
    const pluginIsAcp =
      selectedJob.agent === "plugin" &&
      agents.some(
        (a) => a.plugin_id === selectedJob.runtime_plugin_id && a.protocol === "acp"
      );
    const canSteerNow =
      isActiveStatus(selectedJob.status) &&
      (selectedJob.agent === "native" || selectedJob.agent === "acp" || pluginIsAcp);
    const canResumeNow =
      !isActiveStatus(selectedJob.status) &&
      selectedJob.agent === "native" &&
      selectedJob.has_checkpoint;

    if (canSteerNow) {
      await api.steerJob(selectedJob.id, markdownPrompt);
    } else if (canResumeNow) {
      await api.resumeJob(selectedJob.id, markdownPrompt);
    } else {
      throw new Error(
        "Direct review steering requires an active Native/ACP job or a checkpointed Native job"
      );
    }
  };

  const handleDelete = async (job: Job) => {
    setActionError(null);
    setActionBusy(true);
    try {
      await api.deleteJob(job.id);
    } catch (err) {
      setActionError(err instanceof Error ? err.message : "Failed to delete job");
    } finally {
      setActionBusy(false);
    }
  };

  const isTabVisible = (tab: IdeTab): boolean =>
    splitView && isDesktop ? activeTab === tab || rightPaneTab === tab : activeTab === tab;

  const swapSplitPanes = () => {
    if (!splitView) return;
    if (
      (activeTab === "code" || rightPaneTab === "code") &&
      !confirmDiscardEditorIfNeeded(
        "You have unsaved changes in the Code editor. Swapping panes will reload it — discard unsaved changes?"
      )
    ) {
      return;
    }
    const prevLeft = activeTab;
    const prevRight = rightPaneTab;
    setActiveTab(prevRight);
    setRightPaneTab(prevLeft);
    setFocusedSplitPane((side) => (side === "left" ? "right" : "left"));
  };

  const toggleSplitView = () => {
    if (splitView) {
      if (
        rightPaneTab === "code" &&
        !confirmDiscardEditorIfNeeded(
          "You have unsaved changes in the right Code pane. Close Split View and discard them?"
        )
      ) {
        return;
      }
      setSplitView(false);
    } else {
      if (rightPaneTab === activeTab) {
        setRightPaneTab(pickPartnerTab(activeTab));
      }
      setSplitView(true);
    }
  };

  const closeSplitPane = (side: SplitSide) => {
    const closingTab = side === "left" ? activeTab : rightPaneTab;
    if (
      closingTab === "code" &&
      !confirmDiscardEditorIfNeeded(
        "You have unsaved changes in the Code editor. Close this pane and discard them?"
      )
    ) {
      return;
    }
    if (side === "left") {
      setActiveTab(rightPaneTab);
      setRightPaneTab(closingTab);
    }
    setSplitView(false);
    setFocusedSplitPane("left");
  };

  const setSplitPaneTab = (side: SplitSide, tab: IdeTab) => {
    const currentSideTab = side === "left" ? activeTab : rightPaneTab;
    const otherSideTab = side === "left" ? rightPaneTab : activeTab;

    if (tab === currentSideTab) {
      setFocusedSplitPane(side);
      return;
    }
    // Selecting the tab already open in the other pane swaps Left <-> Right instead of duplicating it.
    if (splitView && isDesktop && tab === otherSideTab) {
      swapSplitPanes();
      return;
    }
    if (
      currentSideTab === "code" &&
      tab !== "code" &&
      !confirmDiscardEditorIfNeeded(
        "You have unsaved changes in the Code editor. Switch this pane and discard them?"
      )
    ) {
      return;
    }
    if (side === "left") {
      setActiveTab(tab);
    } else {
      setRightPaneTab(tab);
    }
    setFocusedSplitPane(side);
  };

  const selectIdeTab = (tab: IdeTab) => {
    if (splitView && isDesktop) {
      setSplitPaneTab(focusedSplitPane, tab);
      return;
    }
    if (
      activeTab === "code" &&
      tab !== "code" &&
      !confirmDiscardEditorIfNeeded(
        "You have unsaved changes in the Code editor. Switch tabs and discard them?"
      )
    ) {
      return;
    }
    setActiveTab(tab);
    if (rightPaneTab === tab) {
      setRightPaneTab(pickPartnerTab(tab));
    }
  };

  const openTabSmart = (tab: IdeTab) => {
    if (splitView && isDesktop) {
      if (activeTab === tab) {
        setFocusedSplitPane("left");
        return;
      }
      if (rightPaneTab === tab) {
        setFocusedSplitPane("right");
        return;
      }
      // Prefer replacing whichever pane does NOT hold a dirty Code editor
      const targetSide: SplitSide =
        focusedSplitPane === "left" && activeTab === "code" && ideDirtyRef.current
          ? "right"
          : focusedSplitPane === "right" && rightPaneTab === "code" && ideDirtyRef.current
            ? "left"
            : focusedSplitPane;
      setSplitPaneTab(targetSide, tab);
      return;
    }
    selectIdeTab(tab);
  };

  const handleQuickOpenFile = (path: string) => {
    openTabSmart("code");
    setOpenFileReq({ path, nonce: Date.now() });
  };

  const handleJumpToEvent = (seq: number) => {
    openTabSmart("timeline");
    setFocusSeq({ seq, nonce: Date.now() });
  };

  const paletteCommands = useMemo<PaletteCommand[]>(() => {
    const cmds: PaletteCommand[] = [
      {
        id: "new-job",
        category: "Job",
        label: "Launch New Agentic Job",
        run: () => {
          setInitialTemplate(null);
          setNewJobOpen(true);
        },
      },
      {
        id: "view-chat",
        category: "View",
        label: "Switch to Agent Chat",
        run: () => selectIdeTab("chat"),
      },
      {
        id: "view-code",
        category: "View",
        label: "Switch to Code Explorer",
        run: () => selectIdeTab("code"),
      },
      {
        id: "search-workspace",
        category: "Code",
        label: "Search Across Workspace (⌘⇧F)",
        run: () => {
          openTabSmart("code");
          setSearchFocusNonce((n) => n + 1);
        },
      },
      {
        id: "view-timeline",
        category: "View",
        label: "Switch to Event Timeline",
        run: () => selectIdeTab("timeline"),
      },
      {
        id: "view-diff",
        category: "View",
        label: "Switch to Diff & Git",
        run: () => selectIdeTab("diff"),
      },
      {
        id: "view-audit",
        category: "View",
        label: "Switch to Audit Trail",
        run: () => selectIdeTab("audit"),
      },
      {
        id: "view-preview",
        category: "View",
        label: "Switch to Live App Preview",
        run: () => selectIdeTab("preview"),
      },
      {
        id: "view-terminal",
        category: "View",
        label: "Switch to PTY Terminal",
        run: () => selectIdeTab("terminal"),
      },
      {
        id: "toggle-split",
        category: "Layout",
        label: splitView ? "Disable Split View" : "Enable Split View",
        run: () => toggleSplitView(),
      },
      ...(splitView
        ? [
            {
              id: "swap-split",
              category: "Layout",
              label: "Swap Left & Right Split Panes",
              run: () => swapSplitPanes(),
            },
          ]
        : []),
      {
        id: "toggle-sidebar",
        category: "Layout",
        label: sidebarCollapsed ? "Show Jobs Sidebar" : "Collapse Jobs Sidebar",
        run: () => setSidebarCollapsed((v) => !v),
      },
      {
        id: "reset-split",
        category: "Layout",
        label: "Reset Split Ratio to 50/50",
        run: () => setSplitRatio(0.5),
      },
      {
        id: "view-home",
        category: "View",
        label: "Switch to My Home Drive (/home/burl)",
        run: () => setWorkspaceMode("home"),
      },
      {
        id: "view-pipelines",
        category: "View",
        label: "Switch to Job Pipelines (DAGs)",
        run: () => setWorkspaceMode("pipelines"),
      },
      {
        id: "view-arena",
        category: "View",
        label: "Switch to Model Arena (Best-of-N Comparisons)",
        run: () => setWorkspaceMode("arena"),
      },
      {
        id: "view-analytics",
        category: "View",
        label: "Switch to Cost, Usage & Agent Analytics",
        run: () => setWorkspaceMode("analytics"),
      },
      {
        id: "view-jobs",
        category: "View",
        label: "Switch to Jobs Workspace",
        run: () => setWorkspaceMode("jobs"),
      },
      {
        id: "open-mcp-settings",
        category: "Settings",
        label: "Configure MCP Servers & Knowledge Sources (RAG)",
        run: () => openSettingsTab("mcp-knowledge"),
      },
      {
        id: "open-settings",
        category: "Settings",
        label: "Open Settings, Notifications & Templates",
        run: () => setSettingsOpen(true),
      },
    ];

    if (selectedJob) {
      if (isActiveStatus(selectedJob.status)) {
        cmds.push({
          id: "cancel-current",
          category: "Job",
          label: `Cancel "${selectedJob.title}"`,
          run: () => void handleCancel(selectedJob),
        });
      } else {
        cmds.push({
          id: "edit-retry-current",
          category: "Job",
          label: `Edit & Retry "${selectedJob.title}"`,
          run: () => handleEditRetry(selectedJob),
        });
        cmds.push({
          id: "retry-current",
          category: "Job",
          label: `Retry "${selectedJob.title}"`,
          run: () => void handleRetry(selectedJob),
        });
      }
    }

    for (const job of jobs.slice(0, 25)) {
      cmds.push({
        id: `jump-job-${job.id}`,
        category: "Switch Job",
        label: job.title,
        hint: `${job.agent} · ${job.status}`,
        run: () => {
          attemptSwitchJob(job.id);
          setMobileSidebarOpen(false);
        },
      });
    }

    return cmds;
  }, [splitView, sidebarCollapsed, selectedJob, jobs, activeTab, rightPaneTab, focusedSplitPane, isDesktop]);

  const renderAuthCard = () => {
    const oidcEnabled = Boolean(healthInfo?.oidc_enabled);
    const oidcProvider = healthInfo?.oidc_provider_name || "SSO";
    const passwordEnabled = Boolean(
      healthInfo?.password_login_enabled ||
        healthInfo?.local_auth_enabled ||
        healthInfo?.ldap_enabled
    );
    const ldapEnabled = Boolean(healthInfo?.ldap_enabled);
    const localEnabled = Boolean(healthInfo?.local_auth_enabled);
    const activeLoginTab = passwordEnabled ? loginTab : "token";
    const subtitle = passwordEnabled
      ? ldapEnabled && localEnabled
        ? "Sign in with your account (Local or LDAP), SSO, or a Personal Access Token."
        : ldapEnabled
          ? "Sign in with your LDAP directory credentials or a token."
          : "Sign in with your username and password or a token."
      : oidcEnabled
        ? `Sign in with ${oidcProvider} or a Personal Access Token.`
        : "Sign in with your server token or Personal Access Token.";

    return (
      <div className="w-full max-w-sm rounded-2xl border border-zinc-800 bg-zinc-900 p-6 shadow-2xl space-y-5">
          <div className="flex flex-col items-center text-center space-y-3">
            <BurlAppIcon
              size={64}
              className="rounded-2xl shadow-lg shadow-black/40 ring-1 ring-amber-500/20"
            />
            <div className="flex flex-col items-center space-y-1">
              <BurlWordmark height={24} />
              <p className="text-xs text-zinc-400">{subtitle}</p>
            </div>
          </div>

          {sessionExpiredNotice && (
            <div
              role="alert"
              className="flex items-start gap-2 rounded-lg border border-amber-700/50 bg-amber-950/40 px-3 py-2 text-xs text-amber-200"
            >
              <ShieldAlert className="mt-0.5 h-3.5 w-3.5 shrink-0 text-amber-400" />
              <span>{sessionExpiredNotice}</span>
            </div>
          )}

          {oidcEnabled && (
            <>
              <a
                href="/api/v1/auth/oidc/login"
                className="flex w-full items-center justify-center gap-2 rounded-lg bg-amber-500 py-2.5 text-sm font-semibold text-zinc-950 hover:bg-amber-400 transition"
              >
                <LogIn className="h-4 w-4" />
                Sign in with {oidcProvider}
              </a>
              <div className="relative flex items-center py-0.5">
                <div className="flex-grow border-t border-zinc-800" />
                <span className="mx-3 shrink text-[11px] uppercase tracking-wider text-zinc-500">
                  {passwordEnabled ? "or account / token" : "or token"}
                </span>
                <div className="flex-grow border-t border-zinc-800" />
              </div>
            </>
          )}

          {passwordEnabled && (
            <div className="grid grid-cols-2 rounded-lg border border-zinc-800 bg-zinc-950 p-1 text-xs">
              <button
                type="button"
                onClick={() => {
                  setLoginTab("password");
                  setAuthError(null);
                }}
                className={`rounded-md py-1.5 font-medium transition ${
                  activeLoginTab === "password"
                    ? "bg-zinc-800 text-zinc-100"
                    : "text-zinc-400 hover:text-zinc-200"
                }`}
              >
                {ldapEnabled && !localEnabled ? "LDAP Login" : "Username & Password"}
              </button>
              <button
                type="button"
                onClick={() => {
                  setLoginTab("token");
                  setAuthError(null);
                }}
                className={`rounded-md py-1.5 font-medium transition ${
                  activeLoginTab === "token"
                    ? "bg-zinc-800 text-zinc-100"
                    : "text-zinc-400 hover:text-zinc-200"
                }`}
              >
                Access Token
              </button>
            </div>
          )}

          {activeLoginTab === "password" ? (
            <form onSubmit={handlePasswordAuthSubmit} className="space-y-3">
              <div className="space-y-2.5">
                <input
                  type="text"
                  value={loginUsername}
                  onChange={(e) => setLoginUsername(e.target.value)}
                  placeholder="Username or email"
                  autoComplete="username"
                  autoFocus={!oidcEnabled}
                  className="w-full rounded-lg border border-zinc-800 bg-zinc-950 px-3 py-2 text-sm text-zinc-100 placeholder-zinc-600 focus:border-amber-500/70 focus:outline-none"
                />
                <input
                  type="password"
                  value={loginPassword}
                  onChange={(e) => setLoginPassword(e.target.value)}
                  placeholder="Password"
                  autoComplete="current-password"
                  className="w-full rounded-lg border border-zinc-800 bg-zinc-950 px-3 py-2 text-sm text-zinc-100 placeholder-zinc-600 focus:border-amber-500/70 focus:outline-none"
                />
              </div>

              {authError && <p className="text-xs text-rose-400">{authError}</p>}

              <button
                type="submit"
                disabled={authSubmitting || !loginUsername.trim() || !loginPassword}
                className={`w-full rounded-lg py-2 text-sm font-semibold transition disabled:opacity-50 ${
                  oidcEnabled
                    ? "border border-zinc-700 bg-zinc-800 text-zinc-100 hover:bg-zinc-700"
                    : "bg-amber-500 text-zinc-950 hover:bg-amber-400"
                }`}
              >
                {authSubmitting ? "Signing in…" : "Sign in"}
              </button>
              <p className="text-center text-[11px] text-zinc-500">
                Establishes an <code className="font-mono">HttpOnly</code> session cookie for REST &
                WebSockets.
              </p>
            </form>
          ) : (
            <form onSubmit={handleAuthSubmit} className="space-y-3.5">
              <div className="relative">
                <KeyRound className="pointer-events-none absolute left-3 top-1/2 h-4 w-4 -translate-y-1/2 text-zinc-500" />
                <input
                  type="password"
                  value={tokenInput}
                  onChange={(e) => setTokenInput(e.target.value)}
                  placeholder="burl_pat_… or BURL_TOKEN"
                  autoFocus={!oidcEnabled}
                  className="w-full rounded-lg border border-zinc-800 bg-zinc-950 py-2 pl-9 pr-3 font-mono text-sm text-zinc-100 placeholder-zinc-600 focus:border-amber-500/70 focus:outline-none"
                />
              </div>

              {authError && <p className="text-xs text-rose-400">{authError}</p>}

              <button
                type="submit"
                disabled={authSubmitting || !tokenInput.trim()}
                className={`w-full rounded-lg py-2 text-sm font-semibold transition disabled:opacity-50 ${
                  oidcEnabled
                    ? "border border-zinc-700 bg-zinc-800 text-zinc-100 hover:bg-zinc-700"
                    : "bg-amber-500 text-zinc-950 hover:bg-amber-400"
                }`}
              >
                {authSubmitting ? "Signing in…" : "Sign in with Token"}
              </button>
              <p className="text-center text-[11px] text-zinc-500">
                Establishes an <code className="font-mono">HttpOnly</code> session cookie for REST &
                WebSockets.
              </p>
            </form>
          )}
        </div>
    );
  };

  if (needsAuth && !sessionExpiredNotice) {
    return (
      <div className="flex h-full items-center justify-center bg-zinc-950 p-4">
        {renderAuthCard()}
      </div>
    );
  }

  const selectedTotalTokens = selectedJob
    ? selectedJob.input_tokens + selectedJob.output_tokens
    : 0;
  const selectedCost = selectedJob ? formatCost(selectedJob.estimated_cost_usd) : null;
  const selectedPluginIsAcp =
    selectedJob !== null &&
    selectedJob.agent === "plugin" &&
    agents.some(
      (a) => a.plugin_id === selectedJob.runtime_plugin_id && a.protocol === "acp"
    );
  const canControlActive =
    selectedJob !== null &&
    isActiveStatus(selectedJob.status) &&
    (selectedJob.agent === "native" || selectedJob.agent === "acp" || selectedPluginIsAcp);
  const canResumeCheckpoint =
    selectedJob !== null &&
    !isActiveStatus(selectedJob.status) &&
    selectedJob.agent === "native" &&
    selectedJob.has_checkpoint;

  const renderTimelinePane = () => {
    if (!selectedJob) return null;
    return (
      <div className="flex min-h-0 flex-1 flex-col">
        {/* Live Steering Composer for active Native/ACP jobs (pinned at top of Timeline) */}
        {canControlActive && canWriteSelectedJob && (
          <form
            onSubmit={handleSteer}
            className="shrink-0 border-b border-zinc-800/90 bg-zinc-900/80 px-4 py-2.5"
          >
            <div className="flex items-center gap-2">
              <div className="relative flex-1">
                <Compass className="pointer-events-none absolute left-2.5 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-cyan-400" />
                <input
                  type="text"
                  value={steerInput}
                  onChange={(e) => setSteerInput(e.target.value)}
                  placeholder="Steer running agent (e.g. 'Focus on the auth tests first, skip refactoring utils')…"
                  className="w-full rounded-lg border border-zinc-800 bg-zinc-950 py-2 pl-8 pr-3 text-xs text-zinc-100 placeholder-zinc-500 focus:border-cyan-500/70 focus:outline-none"
                />
              </div>
              <button
                type="submit"
                disabled={actionBusy || !steerInput.trim()}
                className="inline-flex items-center gap-1.5 rounded-lg bg-cyan-500 px-3.5 py-2 text-xs font-semibold text-zinc-950 hover:bg-cyan-400 disabled:opacity-50"
              >
                <Send className="h-3.5 w-3.5" />
                Steer
              </button>
            </div>
            {steerError && <p className="mt-1.5 text-xs text-rose-400">{steerError}</p>}
          </form>
        )}

        {/* Checkpoint Resume Bar for finished Native Rust Agent jobs (pinned at top of Timeline) */}
        {canResumeCheckpoint && canWriteSelectedJob && (
          <form
            onSubmit={handleResume}
            className="shrink-0 border-b border-zinc-800/90 bg-zinc-900/75 px-4 py-2.5"
          >
            <div className="flex items-center gap-2">
              <input
                type="text"
                value={followupPrompt}
                onChange={(e) => setFollowupPrompt(e.target.value)}
                placeholder="Continue from saved checkpoint with a follow-up instruction (or leave blank to resume)…"
                className="flex-1 rounded-lg border border-zinc-800 bg-zinc-950 px-3 py-2 text-xs text-zinc-100 placeholder-zinc-500 focus:border-amber-500/70 focus:outline-none"
              />
              <button
                type="submit"
                disabled={actionBusy}
                className="inline-flex items-center gap-1.5 rounded-lg bg-amber-500 px-3.5 py-2 text-xs font-semibold text-zinc-950 hover:bg-amber-400 disabled:opacity-50"
              >
                <Send className="h-3.5 w-3.5" />
                Resume
              </button>
            </div>
            {resumeError && <p className="mt-1.5 text-xs text-rose-400">{resumeError}</p>}
          </form>
        )}

        <JobEventStream
          job={selectedJob}
          events={events}
          streamStatus={streamStatus}
          lastSeq={lastSeq || selectedJob.last_seq}
          isActive={isActiveStatus(selectedJob.status)}
          focusSeq={focusSeq}
          checkpoints={turnCheckpoints}
          onResolveApproval={canApproveOrHaltSelectedJob ? handleResolveApproval : undefined}
          onRewindTurn={
            canWriteSelectedJob && selectedJob.agent === "native" ? handleRewindTurn : undefined
          }
          onCreateJobFromText={
            canCreateJobs
              ? (rawText) => {
                  const trimmed = rawText.trim();
                  if (!trimmed) return;
                  const firstLine = trimmed
                    .split("\n")
                    .map((l) => l.replace(/^[#*\-\d.)\s`]+/, "").trim())
                    .find((l) => l.length > 0) ?? `Follow-up: ${selectedJob.title}`;
                  const title =
                    firstLine.length > 88 ? `${firstLine.slice(0, 87).trim()}…` : firstLine;
                  const matchingProject =
                    (selectedJob.project_id && projectsById.get(selectedJob.project_id)) ||
                    projects.find(
                      (p) =>
                        p.workspace_path === selectedJob.repo_path ||
                        selectedJob.repo_path.startsWith(`${p.workspace_path}/`)
                    ) ||
                    null;
                  setInitialTemplate(null);
                  setInitialJobRepo(null);
                  setInitialJobProject(null);
                  setInitialJobDraft({
                    title,
                    prompt: `${trimmed}\n\nContext: Follow-up from job "${selectedJob.title}".`,
                    projectId: matchingProject?.id ?? selectedJob.project_id ?? null,
                    repoPath: matchingProject?.workspace_path ?? selectedJob.repo_path,
                    baseBranch: selectedJob.base_branch ?? null,
                    agent: selectedJob.agent,
                    runtimePluginId: selectedJob.runtime_plugin_id ?? null,
                    model: selectedJob.model ?? null,
                    requireApproval: selectedJob.require_approval,
                    visibility: selectedJob.visibility ?? "shared",
                  });
                  setNewJobOpen(true);
                }
              : undefined
          }
        />

        {/* Suggested Actions -> 1-click follow-up jobs & project tasks */}
        <SuggestedActionsPanel
          job={selectedJob}
          events={events}
          projects={projects}
          canCreateJobs={canCreateJobs}
          onJobSpawned={(newJob, projId) => {
            if (projId) {
              void reloadProjects();
            }
            const projName = projId ? projectsById.get(projId)?.name : null;
            setApplyNotice(
              projName
                ? `Started job "${newJob.title}" in project ${projName}`
                : `Started follow-up job "${newJob.title}"`
            );
            window.setTimeout(() => setApplyNotice(null), 5000);
          }}
          onTasksChanged={() => {
            void reloadProjects();
          }}
          onOpenJob={(jobId) => {
            if (attemptSwitchJob(jobId)) {
              setActiveTab("timeline");
              setWorkspaceMode("jobs");
            }
          }}
          onCustomizeDraft={(draft) => {
            setInitialTemplate(null);
            setInitialJobRepo(null);
            setInitialJobProject(null);
            setInitialJobDraft(draft);
            setNewJobOpen(true);
          }}
        />
      </div>
    );
  };

  const renderIdePane = (tab: IdeTab) => {
    if (tab === "timeline") return renderTimelinePane();
    return renderIdeToolPane(tab);
  };

  const renderIdeToolPane = (tab: Exclude<IdeTab, "timeline">) => {
    if (!selectedJob) return null;
    if (tab === "chat") {
      return (
        <AgentChatPane
          key={`chat-${selectedJob.id}`}
          job={selectedJob}
          events={events}
          streamStatus={streamStatus}
          canWrite={canWriteSelectedJob}
          canControlActive={canControlActive}
          canResumeCheckpoint={canResumeCheckpoint}
          pendingApprovals={pendingApprovals}
          canApproveOrHalt={canApproveOrHaltSelectedJob}
          isActive={isActiveStatus(selectedJob.status)}
          onSteer={async (message) => {
            await api.steerJob(selectedJob.id, message);
          }}
          onResume={async (followup) => {
            await api.resumeJob(selectedJob.id, followup);
          }}
          onResolveApproval={async (requestId, approved) => {
            await api.resolveApproval(selectedJob.id, requestId, approved);
          }}
          canCreateJobs={canCreateJobs}
          onCreateJobFromText={(rawText) => {
            const trimmed = rawText.trim();
            if (!trimmed) return;
            const firstLine = trimmed
              .split("\n")
              .map((l) => l.replace(/^(?:[#*\->`]+\s*|\d+[.)]\s+)/, "").trim())
              .find((l) => l.length > 0) ?? `Follow-up: ${selectedJob.title}`;
            const title =
              firstLine.length > 88 ? `${firstLine.slice(0, 87).trim()}…` : firstLine;
            const matchingProject =
              (selectedJob.project_id && projectsById.get(selectedJob.project_id)) ||
              projects.find(
                (p) =>
                  p.workspace_path === selectedJob.repo_path ||
                  selectedJob.repo_path.startsWith(`${p.workspace_path}/`)
              ) ||
              null;
            setInitialTemplate(null);
            setInitialJobRepo(null);
            setInitialJobProject(null);
            setInitialJobDraft({
              title,
              prompt: `${trimmed}\n\nContext: Follow-up from job "${selectedJob.title}".`,
              projectId: matchingProject?.id ?? selectedJob.project_id ?? null,
              repoPath: matchingProject?.workspace_path ?? selectedJob.repo_path,
              baseBranch: selectedJob.base_branch ?? null,
              agent: selectedJob.agent,
              runtimePluginId: selectedJob.runtime_plugin_id ?? null,
              model: selectedJob.model ?? null,
              requireApproval: selectedJob.require_approval,
              visibility: selectedJob.visibility ?? "shared",
            });
            setNewJobOpen(true);
          }}
        />
      );
    }
    if (tab === "code") {
      return (
        <CodeExplorerPane
          key={`code-${selectedJob.id}`}
          jobId={selectedJob.id}
          activeJob={isActiveStatus(selectedJob.status)}
          openFileRequest={openFileReq}
          searchFocusNonce={searchFocusNonce}
          onDirtyChange={handleEditorDirtyChange}
        />
      );
    }
    if (tab === "diff") {
      return (
        <GitDiffPane
          key={`diff-${selectedJob.id}`}
          jobId={selectedJob.id}
          jobTitle={selectedJob.title}
          canSendReview={canWriteSelectedJob && (canControlActive || canResumeCheckpoint)}
          reviewSendMode={canControlActive ? "steer" : canResumeCheckpoint ? "resume" : null}
          onSendReview={handleSendDiffReview}
          refreshNonce={diffRefreshNonce}
        />
      );
    }
    if (tab === "audit") {
      return (
        <AuditTrailPane
          key={`audit-${selectedJob.id}`}
          jobId={selectedJob.id}
          jobStatus={selectedJob.status}
          lastSeq={lastSeq || selectedJob.last_seq}
          onJumpToEvent={handleJumpToEvent}
          onOpenFile={handleQuickOpenFile}
        />
      );
    }
    if (tab === "preview") {
      return (
        <PreviewPane
          key={`preview-${selectedJob.id}`}
          jobId={selectedJob.id}
          previewEnabled={serverInfo?.preview_enabled ?? true}
          previewIsolationMode={serverInfo?.preview_isolation_mode ?? "sandboxed"}
        />
      );
    }
    return <TerminalPane key={`term-${selectedJob.id}`} jobId={selectedJob.id} runner={serverInfo?.runner} />;
  };

  return (
    <div className="flex h-full flex-col bg-zinc-950 text-zinc-100">
      {/* Top Bar */}
      <header className="flex h-13 shrink-0 items-center justify-between border-b border-zinc-800/90 bg-zinc-900/80 px-3 sm:px-4 backdrop-blur">
        <div className="flex items-center gap-2">
          <button
            type="button"
            onClick={() => setMobileSidebarOpen((v) => !v)}
            className="rounded-lg p-1.5 text-zinc-400 hover:bg-zinc-800 hover:text-zinc-100 lg:hidden"
            aria-label="Toggle job sidebar"
          >
            {mobileSidebarOpen ? <X className="h-5 w-5" /> : <Menu className="h-5 w-5" />}
          </button>

          <button
            type="button"
            onClick={() => setSidebarCollapsed((v) => !v)}
            className="hidden rounded-lg p-1.5 text-zinc-400 hover:bg-zinc-800 hover:text-zinc-100 lg:inline-flex"
            title={sidebarCollapsed ? "Show jobs sidebar" : "Collapse jobs sidebar"}
          >
            {sidebarCollapsed ? (
              <PanelLeftOpen className="h-4 w-4" />
            ) : (
              <PanelLeftClose className="h-4 w-4" />
            )}
          </button>

          <div className="flex items-center gap-3">
            <BurlLockup height={28} />
            <div className="inline-flex items-center rounded-lg border border-zinc-800 bg-zinc-950 p-0.5 text-xs">
              <button
                type="button"
                onClick={() => attemptSetWorkspaceMode("projects")}
                className={`inline-flex items-center gap-1.5 rounded-md px-2.5 py-1 font-medium transition ${
                  workspaceMode === "projects"
                    ? "bg-zinc-800 text-amber-300 shadow-xs"
                    : "text-zinc-400 hover:text-zinc-200"
                }`}
              >
                <FolderKanban className="h-3.5 w-3.5" />
                <span>Projects</span>
                {projects.length > 0 && (
                  <span className="rounded bg-zinc-900 px-1 font-mono text-[10px] text-zinc-400">
                    {projects.length}
                  </span>
                )}
              </button>
              <button
                type="button"
                onClick={() => attemptSetWorkspaceMode("jobs")}
                className={`inline-flex items-center gap-1.5 rounded-md px-2.5 py-1 font-medium transition ${
                  workspaceMode === "jobs"
                    ? "bg-zinc-800 text-amber-300 shadow-xs"
                    : "text-zinc-400 hover:text-zinc-200"
                }`}
              >
                <Activity className="h-3.5 w-3.5" />
                <span>Jobs</span>
              </button>
              <button
                type="button"
                onClick={() => attemptSetWorkspaceMode("explorer")}
                className={`inline-flex items-center gap-1.5 rounded-md px-2.5 py-1 font-medium transition ${
                  workspaceMode === "explorer"
                    ? "bg-zinc-800 text-amber-300 shadow-xs"
                    : "text-zinc-400 hover:text-zinc-200"
                }`}
              >
                <FolderGit2 className="h-3.5 w-3.5" />
                <span>Explorer</span>
              </button>
              <button
                type="button"
                onClick={() => attemptSetWorkspaceMode("home")}
                className={`inline-flex items-center gap-1.5 rounded-md px-2.5 py-1 font-medium transition ${
                  workspaceMode === "home"
                    ? "bg-zinc-800 text-amber-300 shadow-xs"
                    : "text-zinc-400 hover:text-zinc-200"
                }`}
              >
                <Home className="h-3.5 w-3.5" />
                <span>My Home</span>
              </button>
              <button
                type="button"
                onClick={() => attemptSetWorkspaceMode("pipelines")}
                className={`inline-flex items-center gap-1.5 rounded-md px-2.5 py-1 font-medium transition ${
                  workspaceMode === "pipelines"
                    ? "bg-zinc-800 text-amber-300 shadow-xs"
                    : "text-zinc-400 hover:text-zinc-200"
                }`}
              >
                <GitFork className="h-3.5 w-3.5" />
                <span>Pipelines</span>
              </button>
              <button
                type="button"
                onClick={() => attemptSetWorkspaceMode("arena")}
                className={`inline-flex items-center gap-1.5 rounded-md px-2.5 py-1 font-medium transition ${
                  workspaceMode === "arena"
                    ? "bg-zinc-800 text-amber-300 shadow-xs"
                    : "text-zinc-400 hover:text-zinc-200"
                }`}
              >
                <Swords className="h-3.5 w-3.5" />
                <span>Arena</span>
              </button>
              <button
                type="button"
                onClick={() => attemptSetWorkspaceMode("analytics")}
                className={`inline-flex items-center gap-1.5 rounded-md px-2.5 py-1 font-medium transition ${
                  workspaceMode === "analytics"
                    ? "bg-zinc-800 text-amber-300 shadow-xs"
                    : "text-zinc-400 hover:text-zinc-200"
                }`}
              >
                <BarChart3 className="h-3.5 w-3.5" />
                <span>Analytics</span>
              </button>
            </div>
            {serverInfo && (
              <span
                className="hidden rounded border border-zinc-800 bg-zinc-950 px-1.5 py-0.5 font-mono text-[10px] text-zinc-400 xl:inline"
                title={`Max concurrent jobs: ${serverInfo.max_concurrent_jobs === 0 ? "unlimited" : serverInfo.max_concurrent_jobs}`}
              >
                {serverInfo.runner} · {serverInfo.store} · v{serverInfo.version}
                {typeof serverInfo.connected_nodes === "number" && serverInfo.connected_nodes > 0
                  ? ` · ${serverInfo.connected_nodes} node${serverInfo.connected_nodes === 1 ? "" : "s"}`
                  : ""}
                {serverInfo.notifications_enabled ? " · alerts on" : ""}
              </span>
            )}
          </div>
        </div>

        <div className="flex items-center gap-2">
          <button
            type="button"
            onClick={() => {
              setPaletteMode(selectedJobId ? "files" : "commands");
              setPaletteOpen(true);
            }}
            className="hidden items-center gap-2 rounded-lg border border-zinc-800 bg-zinc-950/80 px-2.5 py-1 text-xs text-zinc-400 hover:border-zinc-700 hover:text-zinc-200 sm:inline-flex"
            title="Quick File Finder (⌘P) & Command Palette (⌘K)"
          >
            <Command className="h-3.5 w-3.5 text-zinc-500" />
            <span>Jump…</span>
            <kbd className="rounded bg-zinc-800 px-1 py-0.5 font-mono text-[10px] text-zinc-400">
              ⌘P / ⌘K
            </kbd>
          </button>

          <div
            className={`inline-flex items-center gap-1.5 rounded-full border px-2.5 py-1 text-xs ${
              connectionState === "connected"
                ? "border-emerald-800/60 bg-emerald-950/50 text-emerald-300"
                : "border-amber-700/60 bg-amber-950/50 text-amber-300"
            }`}
          >
            {connectionState === "connected" ? (
              <Wifi className="h-3.5 w-3.5" />
            ) : (
              <WifiOff className="h-3.5 w-3.5 animate-pulse" />
            )}
            <span className="hidden sm:inline">
              {connectionState === "connected"
                ? "Connected"
                : connectionState === "connecting"
                  ? "Connecting…"
                  : "Reconnecting…"}
            </span>
          </div>

          <button
            type="button"
            onClick={() => openSettingsTab("general")}
            className="rounded-lg border border-zinc-800 bg-zinc-950/70 p-1.5 text-zinc-400 hover:border-zinc-700 hover:text-zinc-100"
            title="Settings, API Tokens, Team & Policies"
          >
            <Settings className="h-4 w-4" />
          </button>

          {canCreateJobs && (
            <button
              type="button"
              onClick={() => {
                setInitialTemplate(null);
                setNewJobOpen(true);
              }}
              className="inline-flex items-center gap-1.5 rounded-lg bg-amber-500 px-3 py-1.5 text-xs font-semibold text-zinc-950 hover:bg-amber-400"
            >
              <Plus className="h-4 w-4" />
              <span>New Job</span>
            </button>
          )}

          {me && (
            <div ref={profileMenuRef} className="relative">
              <button
                type="button"
                onClick={() => setProfileMenuOpen((v) => !v)}
                className="inline-flex items-center gap-2 rounded-lg border border-zinc-800 bg-zinc-950/80 px-2 py-1 text-xs text-zinc-200 hover:border-zinc-700"
                title={`${me.user.display_name} (@${me.user.username}) · ${me.user.role}`}
              >
                <span className="flex h-6 w-6 items-center justify-center rounded-full bg-amber-500/20 font-mono text-[10px] font-bold text-amber-300 ring-1 ring-amber-500/40">
                  {userInitials(me.user.display_name)}
                </span>
                <span className="hidden max-w-24 truncate font-medium md:inline">
                  {me.user.display_name}
                </span>
                <span
                  className={`hidden rounded border px-1.5 py-0.5 font-mono text-[9px] uppercase sm:inline ${roleBadgeClass(me.user.role)}`}
                >
                  {me.user.role}
                </span>
              </button>

              {profileMenuOpen && (
                <div className="absolute right-0 mt-1.5 w-60 rounded-xl border border-zinc-800 bg-zinc-900 p-2 shadow-2xl z-50">
                  <div className="border-b border-zinc-800 px-2.5 py-2">
                    <div className="flex items-center justify-between gap-2">
                      <span className="truncate text-xs font-semibold text-zinc-100">
                        {me.user.display_name}
                      </span>
                      <span
                        className={`rounded border px-1.5 py-0.5 font-mono text-[9px] uppercase ${roleBadgeClass(me.user.role)}`}
                      >
                        {me.user.role}
                      </span>
                    </div>
                    <div className="mt-0.5 truncate font-mono text-[10px] text-zinc-400">
                      @{me.user.username}
                      {me.user.email ? ` · ${me.user.email}` : ""}
                    </div>
                    <div className="mt-0.5 font-mono text-[10px] text-zinc-500">
                      auth: {me.user.auth_method.replace("_", " ")}
                    </div>
                  </div>
                  <div className="mt-1 space-y-0.5">
                    <button
                      type="button"
                      onClick={() => openSettingsTab("tokens")}
                      className="flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-xs text-zinc-300 hover:bg-zinc-800 hover:text-zinc-100"
                    >
                      <KeyRound className="h-3.5 w-3.5 text-amber-400" />
                      API Tokens (PATs)
                    </button>
                    {me.permissions.can_manage_system && (
                      <button
                        type="button"
                        onClick={() => openSettingsTab("team")}
                        className="flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-xs text-zinc-300 hover:bg-zinc-800 hover:text-zinc-100"
                      >
                        <Users className="h-3.5 w-3.5 text-emerald-400" />
                        Team Roster & Audit Log
                      </button>
                    )}
                    <button
                      type="button"
                      onClick={() => openSettingsTab("git-auth")}
                      className="flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-xs text-zinc-300 hover:bg-zinc-800 hover:text-zinc-100"
                    >
                      <Settings className="h-3.5 w-3.5 text-zinc-400" />
                      Personal Git Credentials
                    </button>
                    {(me.auth_required || me.user.auth_method === "session_cookie") && (
                      <button
                        type="button"
                        onClick={() => void handleLogout()}
                        className="flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-xs text-rose-300 hover:bg-rose-950/60"
                      >
                        <LogOut className="h-3.5 w-3.5" />
                        Sign Out
                      </button>
                    )}
                  </div>
                </div>
              )}
            </div>
          )}
        </div>
      </header>

      {/* Main Split Workspace */}
      {workspaceMode === "projects" ? (
        <ProjectsView
          me={me}
          agents={agents}
          projects={projects}
          defaultVisibility={serverInfo?.default_visibility ?? "shared"}
          selectedProjectId={selectedProjectId}
          onSelectProject={setSelectedProjectId}
          onProjectsChanged={reloadProjects}
          onOpenJob={(jobId) => {
            if (attemptSwitchJob(jobId)) {
              setWorkspaceMode("jobs");
            }
          }}
          onLaunchJobForProject={(project, task) => {
            setInitialTemplate(null);
            setInitialJobRepo(null);
            setInitialJobProject({ projectId: project.id, task: task ?? null });
            setNewJobOpen(true);
          }}
          onOpenPipelines={() => setWorkspaceMode("pipelines")}
          onOpenArena={() => setWorkspaceMode("arena")}
          onOpenGitAuthSettings={() => openSettingsTab("git-auth")}
          liveJobs={jobs}
        />
      ) : workspaceMode === "explorer" ? (
        <RepoExplorerView
          me={me}
          onLaunchJob={(repoPath, baseBranch) => {
            setInitialTemplate(null);
            setInitialJobProject(null);
            setInitialJobRepo({ repoPath, baseBranch: baseBranch ?? null });
            setNewJobOpen(true);
          }}
          onOpenGitAuthSettings={() => openSettingsTab("git-auth")}
        />
      ) : workspaceMode === "home" ? (
        <HomeDriveView
          me={me}
          onOpenProviderAccountsSettings={() => openSettingsTab("accounts")}
        />
      ) : workspaceMode === "pipelines" ? (
        <PipelinesPane
          me={me}
          serverInfo={serverInfo}
          projects={projects}
          onOpenJob={(jobId) => {
            if (attemptSwitchJob(jobId)) {
              setWorkspaceMode("jobs");
            }
          }}
          onOpenMcpSettings={() => openSettingsTab("mcp-knowledge")}
        />
      ) : workspaceMode === "arena" ? (
        <ArenaPane
          me={me}
          serverInfo={serverInfo}
          agents={agents}
          projects={projects}
          onOpenJob={(jobId, tab) => {
            if (!attemptSwitchJob(jobId)) return;
            if (tab === "diff") {
              openTabSmart("diff");
            }
            setWorkspaceMode("jobs");
          }}
        />
      ) : workspaceMode === "analytics" ? (
        <AnalyticsPane me={me} />
      ) : (
      <div className="relative flex min-h-0 flex-1">
        {/* Sidebar (Jobs List) */}
        <aside
          className={`${
            mobileSidebarOpen ? "fixed inset-y-13 left-0 z-40 flex" : "hidden"
          } w-80 shrink-0 flex-col border-r border-zinc-800/90 bg-zinc-900/95 lg:static ${
            sidebarCollapsed ? "lg:hidden" : "lg:flex"
          } lg:bg-zinc-900/40`}
        >
          {/* Filter tabs + search */}
          <div className="border-b border-zinc-800/80 p-3 space-y-2.5">
            <input
              type="text"
              value={searchQuery}
              onChange={(e) => setSearchQuery(e.target.value)}
              placeholder="Search jobs…"
              className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 text-xs text-zinc-200 placeholder-zinc-500 focus:border-amber-500/60 focus:outline-none"
            />
            <div className="grid grid-cols-4 gap-1 rounded-lg bg-zinc-950/80 p-1 text-[11px]">
              {(
                [
                  ["all", "All", counts.all],
                  ["active", "Active", counts.active],
                  ["done", "Done", counts.done],
                  ["failed", "Failed", counts.failed],
                ] as const
              ).map(([key, label, count]) => (
                <button
                  key={key}
                  type="button"
                  onClick={() => setFilterTab(key)}
                  className={`rounded-md py-1 font-medium transition ${
                    filterTab === key
                      ? "bg-zinc-800 text-zinc-100"
                      : "text-zinc-500 hover:text-zinc-300"
                  }`}
                >
                  {label} <span className="text-[10px] opacity-70">{count}</span>
                </button>
              ))}
            </div>
            <div className="grid grid-cols-3 gap-1 rounded-lg bg-zinc-950/60 p-0.5 text-[10px]">
              {(
                [
                  ["all", "All Jobs"],
                  ["mine", "Mine"],
                  ["team", "Team"],
                ] as const
              ).map(([key, label]) => (
                <button
                  key={key}
                  type="button"
                  onClick={() => setOwnerFilter(key)}
                  className={`rounded-md py-1 font-medium transition ${
                    ownerFilter === key
                      ? "bg-zinc-800/90 text-amber-300"
                      : "text-zinc-500 hover:text-zinc-300"
                  }`}
                >
                  {label}
                </button>
              ))}
            </div>
            {projects.length > 0 && (
              <div className="flex items-center gap-1.5">
                <select
                  value={projectFilter}
                  onChange={(e) => setProjectFilter(e.target.value)}
                  className="min-w-0 flex-1 rounded-md border border-zinc-800 bg-zinc-950 px-2 py-1 text-[11px] text-zinc-200 focus:border-amber-500/60 focus:outline-none"
                  title="Filter jobs by project"
                >
                  <option value="all">All Projects</option>
                  <option value="none">Standalone Only</option>
                  {projects.map((p) => (
                    <option key={p.id} value={p.id}>
                      {p.name}
                    </option>
                  ))}
                </select>
                <button
                  type="button"
                  onClick={() => setGroupByProject((v) => !v)}
                  className={`shrink-0 rounded-md border px-2 py-1 text-[10px] font-medium transition ${
                    groupByProject
                      ? "border-amber-500/50 bg-amber-500/15 text-amber-300"
                      : "border-zinc-800 bg-zinc-950 text-zinc-400 hover:text-zinc-200"
                  }`}
                  title="Group jobs by project"
                >
                  Group
                </button>
              </div>
            )}
          </div>

          {/* Job cards */}
          <div className="flex-1 overflow-y-auto p-2 space-y-1.5">
            {filteredJobs.length === 0 ? (
              <div className="flex flex-col items-center justify-center px-4 py-12 text-center text-zinc-500">
                <BurlMark size={32} variant="mono-white" decorative className="mb-2.5 opacity-25" />
                <p className="text-xs font-medium text-zinc-400">No jobs yet</p>
                <p className="mt-1 text-[11px]">
                  Launch a long-running agent job to monitor its live event stream.
                </p>
              </div>
            ) : groupedJobs ? (
              groupedJobs.map((grp) => (
                <div key={grp.id ?? "__standalone__"} className="space-y-1 pb-2">
                  <div className="flex items-center justify-between px-1.5 pt-1 text-[10px] font-semibold uppercase tracking-wider text-zinc-500">
                    <span className="inline-flex items-center gap-1 truncate">
                      <FolderKanban className="h-3 w-3 text-amber-400/80" />
                      {grp.name}
                    </span>
                    <span className="font-mono">{grp.jobs.length}</span>
                  </div>
                  {grp.jobs.map((job) => {
                    const selected = job.id === selectedJobId;
                    const totalTok = job.input_tokens + job.output_tokens;
                    const cost = formatCost(job.estimated_cost_usd);
                    return (
                      <button
                        key={job.id}
                        type="button"
                        onClick={() => {
                          attemptSwitchJob(job.id);
                          setMobileSidebarOpen(false);
                        }}
                        className={`w-full rounded-lg border p-2.5 text-left transition ${
                          selected
                            ? "border-amber-500/60 bg-zinc-800/80 shadow-sm"
                            : "border-transparent bg-zinc-900/60 hover:border-zinc-800 hover:bg-zinc-900"
                        }`}
                      >
                        <div className="flex items-start justify-between gap-2">
                          <span className="line-clamp-1 text-xs font-medium text-zinc-100">
                            {job.title}
                          </span>
                          <StatusBadge status={job.status} compact />
                        </div>
                        <div className="mt-1.5 flex items-center justify-between text-[10px] text-zinc-500">
                          <span className="font-mono text-amber-300/90">
                            {agentDisplayName(job.agent, job.runtime_plugin_id)}
                          </span>
                          <span>
                            {totalTok > 0 ? `${formatTokens(totalTok)} tok${cost ? ` · ${cost}` : ""} · ` : ""}
                            {formatRelativeTime(job.created_at, nowMs)}
                          </span>
                        </div>
                      </button>
                    );
                  })}
                </div>
              ))
            ) : (
              filteredJobs.map((job) => {
                const selected = job.id === selectedJobId;
                const totalTok = job.input_tokens + job.output_tokens;
                const cost = formatCost(job.estimated_cost_usd);
                const jobProject = job.project_id ? projectsById.get(job.project_id) : undefined;
                return (
                  <button
                    key={job.id}
                    type="button"
                    onClick={() => {
                      attemptSwitchJob(job.id);
                      setMobileSidebarOpen(false);
                    }}
                    className={`w-full rounded-lg border p-3 text-left transition ${
                      selected
                        ? "border-amber-500/60 bg-zinc-800/80 shadow-sm"
                        : "border-transparent bg-zinc-900/60 hover:border-zinc-800 hover:bg-zinc-900"
                    }`}
                  >
                    <div className="flex items-start justify-between gap-2">
                      <span className="line-clamp-1 text-sm font-medium text-zinc-100">
                        {job.title}
                      </span>
                      <StatusBadge status={job.status} compact />
                    </div>

                    <div className="mt-2 flex flex-wrap items-center gap-x-2.5 gap-y-1 text-[11px] text-zinc-400">
                      {jobProject && (
                        <span className="inline-flex items-center gap-1 rounded border border-amber-500/30 bg-amber-500/10 px-1.5 py-0.2 text-[10px] font-medium text-amber-300">
                          <FolderKanban className="h-2.5 w-2.5 shrink-0" />
                          <span className="max-w-[110px] truncate">{jobProject.name}</span>
                        </span>
                      )}
                      <span className="inline-flex items-center gap-1 font-mono text-amber-300/90">
                        <Cpu className="h-3 w-3" />
                        {agentDisplayName(job.agent, job.runtime_plugin_id)}
                      </span>
                      <span className="inline-flex items-center gap-1 truncate">
                        <FolderGit2 className="h-3 w-3 shrink-0 text-zinc-500" />
                        {repoBasename(job.repo_path)}
                      </span>
                      {job.visibility === "private" && (
                        <span
                          className="inline-flex items-center gap-0.5 rounded bg-violet-950/70 px-1 py-0.2 text-[10px] text-violet-300"
                          title="Private job"
                        >
                          <Lock className="h-2.5 w-2.5" />
                          Private
                        </span>
                      )}
                      {job.created_by_name && (
                        <span className="inline-flex items-center gap-0.5 truncate text-[10px] text-zinc-500">
                          <UserIcon className="h-2.5 w-2.5 shrink-0" />
                          {job.created_by_name}
                        </span>
                      )}
                    </div>

                    <div className="mt-1.5 flex items-center justify-between text-[11px] text-zinc-500">
                      <span>{formatRelativeTime(job.created_at, nowMs)}</span>
                      <span className="flex items-center gap-2 font-mono">
                        {totalTok > 0 && (
                          <span className="text-emerald-400/80">
                            {formatTokens(totalTok)} tok{cost ? ` · ${cost}` : ""}
                          </span>
                        )}
                        <span>
                          {formatDuration(job.started_at ?? job.created_at, job.finished_at, nowMs)}
                        </span>
                      </span>
                    </div>
                  </button>
                );
              })
            )}
          </div>
        </aside>

        {/* Backdrop for mobile drawer */}
        {mobileSidebarOpen && (
          <div
            className="fixed inset-0 top-13 z-30 bg-black/50 lg:hidden"
            onClick={() => setMobileSidebarOpen(false)}
          />
        )}

        {/* Right Detail / Web IDE Panel */}
        <main className="flex min-w-0 flex-1 flex-col">
          {!selectedJob ? (
            <div className="flex flex-1 flex-col items-center justify-center p-8 text-center">
              <BurlAppIcon
                size={72}
                className="mb-5 rounded-2xl shadow-xl shadow-black/40 ring-1 ring-amber-500/20"
              />
              <h2 className="text-lg font-semibold text-zinc-100">
                Ready for long-running agentic jobs
              </h2>
              <p className="mt-1.5 max-w-md text-sm text-zinc-400">
                Start jobs across Claude Code, OpenCode, Pi, Antigravity, ACP servers, or the
                built-in Native Rust agent. Inspect code, review diffs, attach a persistent PTY
                shell, and steer or approve actions live.
              </p>
              <div className="mt-5 flex flex-wrap items-center justify-center gap-2.5">
                <button
                  type="button"
                  onClick={() => {
                    setInitialTemplate(null);
                    setInitialJobRepo(null);
                    setNewJobOpen(true);
                  }}
                  className="inline-flex items-center gap-2 rounded-lg bg-amber-500 px-4 py-2 text-sm font-semibold text-zinc-950 hover:bg-amber-400"
                >
                  <Plus className="h-4 w-4" />
                  Launch First Job
                </button>
                <button
                  type="button"
                  onClick={() => setWorkspaceMode("projects")}
                  className="inline-flex items-center gap-2 rounded-lg border border-zinc-700 bg-zinc-900 px-4 py-2 text-sm font-semibold text-zinc-200 hover:border-amber-500/50 hover:bg-zinc-800"
                >
                  <FolderKanban className="h-4 w-4 text-amber-400" />
                  Open Projects
                </button>
                <button
                  type="button"
                  onClick={() => setWorkspaceMode("explorer")}
                  className="inline-flex items-center gap-2 rounded-lg border border-zinc-700 bg-zinc-900 px-4 py-2 text-sm font-semibold text-zinc-200 hover:border-amber-500/50 hover:bg-zinc-800"
                >
                  <FolderGit2 className="h-4 w-4 text-amber-400" />
                  Browse Repositories
                </button>
              </div>
            </div>
          ) : (
            <>
              {/* Job Header */}
              <div className="border-b border-zinc-800/90 bg-zinc-900/40 px-4 py-3">
                <div className="flex flex-wrap items-start justify-between gap-3">
                  <div className="min-w-0 flex-1">
                    <div className="flex flex-wrap items-center gap-2">
                      <h1 className="truncate text-base font-semibold text-zinc-100">
                        {selectedJob.title}
                      </h1>
                      <StatusBadge status={selectedJob.status} />
                      {selectedJob.project_id && projectsById.get(selectedJob.project_id) && (
                        <button
                          type="button"
                          onClick={() => {
                            setSelectedProjectId(selectedJob.project_id ?? null);
                            setWorkspaceMode("projects");
                          }}
                          className="inline-flex items-center gap-1 rounded-full border border-amber-500/40 bg-amber-500/10 px-2 py-0.5 text-[10px] font-medium text-amber-300 hover:bg-amber-500/20"
                          title="Open parent project"
                        >
                          <FolderKanban className="h-3 w-3" />
                          {projectsById.get(selectedJob.project_id)!.name}
                        </button>
                      )}
                      {selectedJob.visibility === "private" && (
                        <span
                          className="inline-flex items-center gap-1 rounded-full border border-violet-500/40 bg-violet-500/10 px-2 py-0.5 text-[10px] font-medium text-violet-300"
                          title="Private job: visible only to owner and Admin/Operator roles"
                        >
                          <Lock className="h-3 w-3" />
                          Private
                        </span>
                      )}
                      {selectedJob.created_by_name && (
                        <span
                          className="inline-flex items-center gap-1 rounded-full border border-zinc-800 bg-zinc-950/80 px-2 py-0.5 text-[10px] text-zinc-300"
                          title={`Created by ${selectedJob.created_by_name}`}
                        >
                          <UserIcon className="h-2.5 w-2.5 text-zinc-400" />
                          {selectedJob.created_by_name}
                        </span>
                      )}
                      {uniqueParticipants.length > 0 && (
                        <span
                          className="inline-flex items-center gap-1.5 rounded-full border border-emerald-800/50 bg-emerald-950/30 px-2 py-0.5 text-[10px] text-emerald-300"
                          title={uniqueParticipants
                            .map((part) => `${part.display_name} (${part.role} · ${part.surface})`)
                            .join("\n")}
                        >
                          <span className="h-1.5 w-1.5 rounded-full bg-emerald-400 animate-pulse" />
                          <span>
                            {uniqueParticipants.length === 1
                              ? `${uniqueParticipants[0].display_name} live`
                              : `${uniqueParticipants.length} active`}
                          </span>
                          {uniqueParticipants.some((part) => part.surface === "terminal") && (
                            <span className="rounded bg-cyan-500/20 px-1 text-[9px] text-cyan-200">
                              TTY
                            </span>
                          )}
                        </span>
                      )}
                      {selectedJob.require_approval && (
                        <span
                          className="inline-flex items-center gap-1 rounded-full border border-amber-500/40 bg-amber-500/10 px-2 py-0.5 text-[10px] font-medium text-amber-300"
                          title="Human approval gate enabled for mutating tools"
                        >
                          <ShieldAlert className="h-3 w-3" />
                          Approval Gate
                        </span>
                      )}
                      {selectedJob.auto_spawn_jobs && (
                        <span
                          className="inline-flex items-center gap-1 rounded-full border border-emerald-500/40 bg-emerald-500/10 px-2 py-0.5 font-mono text-[10px] font-medium text-emerald-300"
                          title={`Auto-Create Jobs active (depth ${selectedJob.spawn_depth ?? 0}/${selectedJob.auto_spawn_max_depth ?? "?"}, max ${selectedJob.auto_spawn_max_children ?? "?"} children)`}
                        >
                          <GitFork className="h-3 w-3" />
                          Auto-Spawn d{selectedJob.spawn_depth ?? 0}
                          {selectedJob.auto_spawn_max_depth !== undefined &&
                          selectedJob.auto_spawn_max_depth !== null
                            ? `/${selectedJob.auto_spawn_max_depth}`
                            : ""}
                        </span>
                      )}
                      {selectedJob.parent_job_id && (
                        <button
                          type="button"
                          onClick={() => attemptSwitchJob(selectedJob.parent_job_id!)}
                          className="inline-flex items-center gap-1 rounded-full border border-sky-500/40 bg-sky-500/10 px-2 py-0.5 font-mono text-[10px] font-medium text-sky-300 hover:bg-sky-500/20"
                          title={`Jump to parent job ${selectedJob.parent_job_id}`}
                        >
                          ↳ Parent {selectedJob.parent_job_id.slice(0, 8)}
                        </button>
                      )}
                      {(() => {
                        const spawnedChildren = jobs.filter(
                          (j) => j.parent_job_id === selectedJob.id
                        );
                        if (spawnedChildren.length === 0) return null;
                        const latestChild = spawnedChildren[0];
                        return (
                          <button
                            type="button"
                            onClick={() => attemptSwitchJob(latestChild.id)}
                            className="inline-flex items-center gap-1 rounded-full border border-teal-500/40 bg-teal-500/10 px-2 py-0.5 font-mono text-[10px] font-medium text-teal-300 hover:bg-teal-500/20"
                            title={`Spawned children: ${spawnedChildren
                              .map((c) => `${c.title} (${c.status})`)
                              .join(", ")}`}
                          >
                            <GitFork className="h-3 w-3" />
                            {spawnedChildren.length} spawned
                          </button>
                        );
                      })()}
                      {selectedJob.orchestrator_model &&
                        !["off", "none"].includes(
                          selectedJob.orchestrator_model.trim().toLowerCase()
                        ) && (
                          <span
                            className="inline-flex items-center gap-1 rounded-full border border-violet-500/40 bg-violet-500/15 px-2 py-0.5 font-mono text-[10px] text-violet-200"
                            title="Native Orchestrator-Worker mode active"
                          >
                            orch {selectedJob.orchestrator_model}
                          </span>
                        )}
                      {(selectedJob.max_turns ||
                        selectedJob.max_cost_usd ||
                        selectedJob.thinking_token_budget ||
                        selectedJob.orchestrator_thinking_token_budget) && (
                        <span
                          className="inline-flex items-center gap-1 rounded-full border border-zinc-700/80 bg-zinc-800/70 px-2 py-0.5 font-mono text-[10px] text-zinc-300"
                          title="Configured job guardrails"
                        >
                          cap{" "}
                          {[
                            selectedJob.max_turns ? `${selectedJob.max_turns}t` : null,
                            selectedJob.max_cost_usd
                              ? `$${selectedJob.max_cost_usd.toFixed(2)}`
                              : null,
                            selectedJob.thinking_token_budget
                              ? `${selectedJob.thinking_token_budget} think`
                              : null,
                            selectedJob.orchestrator_thinking_token_budget
                              ? `${selectedJob.orchestrator_thinking_token_budget} orch-think`
                              : null,
                          ]
                            .filter(Boolean)
                            .join(" · ")}
                        </span>
                      )}
                    </div>

                    <div className="mt-1.5 flex flex-wrap items-center gap-x-4 gap-y-1 text-xs text-zinc-400">
                      <span className="inline-flex items-center gap-1 font-mono text-amber-300">
                        <Cpu className="h-3.5 w-3.5" />
                        {agentDisplayName(selectedJob.agent, selectedJob.runtime_plugin_id)}
                        {selectedJob.model ? ` (${selectedJob.model})` : ""}
                      </span>
                      <span className="inline-flex items-center gap-1 font-mono text-[11px]">
                        <FolderGit2 className="h-3.5 w-3.5 text-zinc-500" />
                        {selectedJob.workspace_path ?? selectedJob.repo_path}
                      </span>
                      {selectedJob.worktree_branch && (
                        <span className="inline-flex items-center gap-1 font-mono text-[11px] text-sky-300">
                          <GitBranch className="h-3.5 w-3.5" />
                          {selectedJob.worktree_branch}
                        </span>
                      )}
                      {selectedJob.queue && (
                        <span
                          className="inline-flex items-center gap-1 rounded-full border border-indigo-800/70 bg-indigo-950/40 px-2 py-0.5 font-mono text-[11px] text-indigo-300"
                          title="Execution queue"
                        >
                          queue:{selectedJob.queue}
                        </span>
                      )}
                      {selectedJob.assigned_node_name && (
                        <span
                          className="inline-flex items-center gap-1 rounded-full border border-sky-800/70 bg-sky-950/40 px-2 py-0.5 font-mono text-[11px] text-sky-300"
                          title="Remote compute node executing this job"
                        >
                          <Server className="h-3 w-3" />
                          {selectedJob.assigned_node_name}
                        </span>
                      )}
                      {selectedJob.runner_tags && selectedJob.runner_tags.length > 0 && (
                        <span className="inline-flex items-center gap-1 font-mono text-[11px] text-zinc-400">
                          <Tag className="h-3 w-3 text-zinc-500" />
                          {selectedJob.runner_tags.join(", ")}
                        </span>
                      )}
                      <span className="inline-flex items-center gap-1 font-mono text-[11px]">
                        <Clock className="h-3.5 w-3.5 text-zinc-500" />
                        {formatDuration(
                          selectedJob.started_at ?? selectedJob.created_at,
                          selectedJob.finished_at,
                          nowMs
                        )}
                      </span>
                      {(selectedJob.turns > 0 || selectedTotalTokens > 0) && (
                        <span className="inline-flex items-center gap-1.5 rounded-full border border-emerald-900/60 bg-emerald-950/30 px-2 py-0.5 font-mono text-[11px] text-emerald-300">
                          <Activity className="h-3 w-3" />
                          {selectedJob.turns > 0 && <span>{selectedJob.turns}t</span>}
                          {selectedTotalTokens > 0 && (
                            <span>{formatTokens(selectedTotalTokens)} tok</span>
                          )}
                          {selectedCost && <span>· {selectedCost}</span>}
                        </span>
                      )}
                    </div>
                  </div>

                  {/* Action Buttons */}
                  <div className="flex items-center gap-2">
                    {canControlActive &&
                      canApproveOrHaltSelectedJob &&
                      (selectedJob.status === "running" || selectedJob.status === "paused") && (
                      <button
                        type="button"
                        disabled={actionBusy}
                        onClick={() => void handlePauseToggle(selectedJob)}
                        className={`inline-flex items-center gap-1.5 rounded-lg border px-3 py-1.5 text-xs font-medium disabled:opacity-50 ${
                          selectedJob.status === "paused"
                            ? "border-emerald-700/80 bg-emerald-950/60 text-emerald-200 hover:bg-emerald-900/70"
                            : "border-amber-700/80 bg-amber-950/50 text-amber-200 hover:bg-amber-900/60"
                        }`}
                      >
                        {selectedJob.status === "paused" ? (
                          <>
                            <Play className="h-3.5 w-3.5 fill-current" />
                            Unpause
                          </>
                        ) : (
                          <>
                            <Pause className="h-3.5 w-3.5" />
                            Pause
                          </>
                        )}
                      </button>
                    )}

                    {isActiveStatus(selectedJob.status) ? (
                      canApproveOrHaltSelectedJob && (
                        <button
                          type="button"
                          disabled={actionBusy}
                          onClick={() => void handleCancel(selectedJob)}
                          className="inline-flex items-center gap-1.5 rounded-lg border border-rose-800/80 bg-rose-950/60 px-3 py-1.5 text-xs font-medium text-rose-200 hover:bg-rose-900/70 disabled:opacity-50"
                        >
                          <Square className="h-3.5 w-3.5 fill-current" />
                          Cancel
                        </button>
                      )
                    ) : (
                      <>
                        {canCreateJobs &&
                          selectedJob.project_id &&
                          projectsById.get(selectedJob.project_id) &&
                          (selectedJob.applied_to_project_at ? (
                            <button
                              type="button"
                              onClick={() => setApplyJobModalOpen(true)}
                              className="inline-flex items-center gap-1.5 rounded-lg border border-emerald-500/30 bg-emerald-950/50 px-3 py-1.5 text-xs font-medium text-emerald-300/90 hover:bg-emerald-900/50"
                              title={`Applied to project${selectedJob.applied_commit_sha ? ` (${selectedJob.applied_commit_sha.slice(0, 8)})` : ""} at ${new Date(selectedJob.applied_to_project_at).toLocaleString()} — click to re-apply or merge to another branch`}
                            >
                              <Check className="h-3.5 w-3.5 text-emerald-400" />
                              Applied to Project
                            </button>
                          ) : (
                            <button
                              type="button"
                              onClick={() => setApplyJobModalOpen(true)}
                              className="inline-flex items-center gap-1.5 rounded-lg border border-emerald-500/40 bg-emerald-500/15 px-3 py-1.5 text-xs font-medium text-emerald-300 hover:bg-emerald-500/25"
                              title="Merge this job's branch changes back into the project"
                            >
                              <GitMerge className="h-3.5 w-3.5" />
                              Apply to Project
                            </button>
                          ))}
                        {canCreateJobs && (
                          <button
                            type="button"
                            disabled={actionBusy}
                            onClick={() => void handleEditRetry(selectedJob)}
                            className="inline-flex items-center gap-1.5 rounded-lg border border-amber-600/50 bg-amber-500/15 px-3 py-1.5 text-xs font-medium text-amber-200 hover:bg-amber-500/25 disabled:opacity-50"
                            title="Edit prompt, model, agent, queue/tags, or guardrails, then re-run"
                          >
                            <Pencil className="h-3.5 w-3.5" />
                            Edit &amp; Retry
                          </button>
                        )}
                        {canCreateJobs && (
                          <button
                            type="button"
                            disabled={actionBusy}
                            onClick={() => void handleRetry(selectedJob)}
                            className="inline-flex items-center gap-1.5 rounded-lg border border-zinc-700 bg-zinc-800/80 px-3 py-1.5 text-xs font-medium text-zinc-200 hover:bg-zinc-700 disabled:opacity-50"
                          >
                            <RotateCcw className="h-3.5 w-3.5" />
                            Retry
                          </button>
                        )}
                        {canWriteSelectedJob && (
                          <button
                            type="button"
                            disabled={actionBusy}
                            onClick={() => void handleDelete(selectedJob)}
                            className="inline-flex items-center gap-1.5 rounded-lg border border-zinc-800 bg-zinc-900 px-2.5 py-1.5 text-xs font-medium text-zinc-400 hover:border-rose-900 hover:text-rose-300 disabled:opacity-50"
                            title="Delete job & cleanup worktree"
                          >
                            <Trash2 className="h-3.5 w-3.5" />
                          </button>
                        )}
                      </>
                    )}
                  </div>
                </div>

                {actionError && (
                  <div
                    role="alert"
                    className="mt-2 flex items-center justify-between gap-2 rounded-md border border-rose-900/70 bg-rose-950/50 px-3 py-1.5 text-xs text-rose-200"
                  >
                    <span>{actionError}</span>
                    <button
                      type="button"
                      onClick={() => setActionError(null)}
                      className="rounded p-0.5 text-rose-300 hover:bg-rose-900/50 hover:text-rose-100"
                      aria-label="Dismiss error"
                    >
                      <X className="h-3.5 w-3.5" />
                    </button>
                  </div>
                )}

                {/* Collapsible Prompt preview */}
                <details className="mt-2">
                  <summary className="cursor-pointer select-none text-xs text-zinc-500 hover:text-zinc-300">
                    Show prompt / command
                  </summary>
                  <pre className="mt-1.5 max-h-40 overflow-auto rounded-md border border-zinc-800 bg-zinc-950 p-2.5 font-mono text-xs text-zinc-300 whitespace-pre-wrap break-words">
                    {selectedJob.prompt}
                  </pre>
                </details>
              </div>

              {/* Web IDE View Tabs Bar */}
              <div className="flex items-center justify-between gap-2 border-b border-zinc-800/90 bg-zinc-900/60 px-4 py-1.5">
                <div className="flex items-center gap-1 overflow-x-auto">
                  {IDE_TABS.map(({ key, label, Icon }) => {
                    const isLeft = splitView && isDesktop && activeTab === key;
                    const isRight = splitView && isDesktop && rightPaneTab === key;
                    const isSelected = splitView && isDesktop ? isLeft || isRight : activeTab === key;
                    return (
                      <button
                        key={key}
                        type="button"
                        onClick={() => selectIdeTab(key)}
                        title={
                          splitView && isDesktop
                            ? `Open ${label} in the ${focusedSplitPane} pane (click inside a pane or use its header dropdown to target it)`
                            : `Switch to ${label}`
                        }
                        className={`inline-flex items-center gap-1.5 rounded-md px-2.5 py-1.5 text-xs font-medium whitespace-nowrap transition ${
                          isSelected
                            ? "bg-zinc-800 text-amber-300 shadow-sm"
                            : "text-zinc-400 hover:bg-zinc-800/50 hover:text-zinc-200"
                        }`}
                      >
                        <Icon className="h-3.5 w-3.5" />
                        <span>{label}</span>
                        {isLeft && (
                          <span
                            className={`rounded px-1 py-0.25 font-mono text-[9px] font-bold uppercase ${
                              focusedSplitPane === "left"
                                ? "bg-amber-500 text-zinc-950"
                                : "bg-amber-500/20 text-amber-300"
                            }`}
                          >
                            L
                          </span>
                        )}
                        {isRight && (
                          <span
                            className={`rounded px-1 py-0.25 font-mono text-[9px] font-bold uppercase ${
                              focusedSplitPane === "right"
                                ? "bg-sky-400 text-zinc-950"
                                : "bg-sky-500/20 text-sky-300"
                            }`}
                          >
                            R
                          </span>
                        )}
                        {(key === "timeline" || key === "chat") &&
                          pendingApprovals.length > 0 && (
                            <span className="ml-0.5 rounded-full bg-amber-500 px-1.5 py-0.5 text-[10px] font-bold text-zinc-950">
                              {pendingApprovals.length}
                            </span>
                          )}
                      </button>
                    );
                  })}
                </div>

                <div className="hidden items-center gap-1.5 lg:inline-flex">
                  {splitView && (
                    <button
                      type="button"
                      onClick={swapSplitPanes}
                      className="inline-flex items-center gap-1 rounded-md border border-zinc-800 bg-zinc-950/60 px-2 py-1 text-xs font-medium text-zinc-400 transition hover:border-zinc-700 hover:text-zinc-200"
                      title="Swap left and right split panes"
                    >
                      <ArrowLeftRight className="h-3.5 w-3.5" />
                      Swap
                    </button>
                  )}
                  <button
                    type="button"
                    onClick={toggleSplitView}
                    className={`inline-flex items-center gap-1.5 rounded-md border px-2.5 py-1 text-xs font-medium transition ${
                      splitView
                        ? "border-amber-500/60 bg-amber-500/15 text-amber-300"
                        : "border-zinc-800 bg-zinc-950/60 text-zinc-400 hover:text-zinc-200"
                    }`}
                    title="View any two IDE windows side by side (drag divider to resize)"
                  >
                    <Columns2 className="h-3.5 w-3.5" />
                    Split View
                  </button>
                </div>
              </div>

              {/* Sticky Approval Required Banner */}
              {pendingApprovals.length > 0 && isActiveStatus(selectedJob.status) && (
                <div className="border-b border-amber-500/40 bg-amber-950/50 px-4 py-2">
                  <div className="flex flex-wrap items-center justify-between gap-2">
                    <div className="flex min-w-0 items-center gap-2 text-xs text-amber-200">
                      <ShieldAlert className="h-4 w-4 shrink-0 text-amber-400 animate-pulse" />
                      <span className="font-semibold">Approval required:</span>
                      <span className="truncate text-zinc-100">{pendingApprovals[0].title}</span>
                      <span className="rounded bg-amber-500/20 px-1.5 py-0.5 font-mono text-[11px] text-amber-300">
                        {pendingApprovals[0].tool}
                      </span>
                      {pendingApprovals.length > 1 && (
                        <span className="text-[11px] text-amber-300/80">
                          (+{pendingApprovals.length - 1} more)
                        </span>
                      )}
                    </div>

                    <div className="flex items-center gap-2">
                      {!isTabVisible("timeline") && !isTabVisible("chat") && (
                        <button
                          type="button"
                          onClick={() => openTabSmart("timeline")}
                          className="rounded-md border border-amber-500/40 px-2.5 py-1 text-xs font-medium text-amber-200 hover:bg-amber-500/15"
                        >
                          Inspect
                        </button>
                      )}
                      {canApproveOrHaltSelectedJob ? (
                        <>
                          <button
                            type="button"
                            onClick={() =>
                              void handleResolveApproval(pendingApprovals[0].requestId, true)
                            }
                            className="inline-flex items-center gap-1 rounded-md bg-emerald-500 px-2.5 py-1 text-xs font-semibold text-zinc-950 hover:bg-emerald-400"
                          >
                            <Check className="h-3.5 w-3.5" />
                            Approve
                          </button>
                          <button
                            type="button"
                            onClick={() =>
                              void handleResolveApproval(pendingApprovals[0].requestId, false)
                            }
                            className="inline-flex items-center gap-1 rounded-md border border-rose-700/80 bg-rose-950/70 px-2.5 py-1 text-xs font-semibold text-rose-200 hover:bg-rose-900/70"
                          >
                            <X className="h-3.5 w-3.5" />
                            Deny
                          </button>
                        </>
                      ) : (
                        <span className="rounded border border-amber-500/30 bg-amber-950/60 px-2 py-0.5 text-[11px] text-amber-300">
                          Awaiting Approver
                        </span>
                      )}
                    </div>
                  </div>
                </div>
              )}

              {/* Active IDE Content Area */}
              <div className="flex min-h-0 min-w-0 flex-1 overflow-hidden">
                {splitView && isDesktop ? (
                  /* Desktop Split View (lg+): Any two IDE windows side by side with draggable divider */
                  <div
                    ref={splitContainerRef}
                    className="flex min-h-0 min-w-0 flex-1 overflow-hidden"
                  >
                    <div
                      style={{ width: `${splitRatio * 100}%` }}
                      onMouseDown={() => setFocusedSplitPane("left")}
                      className={`flex min-h-0 min-w-0 shrink-0 flex-col overflow-hidden border-t-2 ${
                        focusedSplitPane === "left" ? "border-amber-500/80" : "border-transparent"
                      }`}
                    >
                      <div className="flex shrink-0 items-center justify-between gap-2 border-b border-zinc-800/80 bg-zinc-900/80 px-2.5 py-1">
                        <div className="flex items-center gap-2">
                          <span
                            className={`rounded px-1.5 py-0.5 font-mono text-[9.5px] font-bold uppercase ${
                              focusedSplitPane === "left"
                                ? "bg-amber-500 text-zinc-950"
                                : "bg-zinc-800 text-zinc-400"
                            }`}
                          >
                            Left
                          </span>
                          <select
                            aria-label="Left split pane view"
                            value={activeTab}
                            onChange={(e) => setSplitPaneTab("left", e.target.value as IdeTab)}
                            className="rounded border border-zinc-800 bg-zinc-950 px-2 py-0.5 text-[11.5px] font-medium text-zinc-200 focus:border-amber-500/70 focus:outline-none"
                          >
                            {IDE_TABS.map(({ key, label }) => (
                              <option key={key} value={key}>
                                {label}
                                {rightPaneTab === key ? " (swap)" : ""}
                              </option>
                            ))}
                          </select>
                        </div>
                        <button
                          type="button"
                          onClick={(e) => {
                            e.stopPropagation();
                            closeSplitPane("left");
                          }}
                          title="Close left pane (keep right pane full-width)"
                          className="rounded p-0.5 text-zinc-500 hover:bg-zinc-800 hover:text-zinc-200"
                        >
                          <X className="h-3.5 w-3.5" />
                        </button>
                      </div>
                      <div
                        className={`flex min-h-0 min-w-0 flex-1 flex-col overflow-hidden ${
                          draggingSplit ? "pointer-events-none select-none" : ""
                        }`}
                      >
                        {renderIdePane(activeTab)}
                      </div>
                    </div>
                    <div
                      role="separator"
                      aria-orientation="vertical"
                      aria-label="Resize split panes"
                      onMouseDown={(e) => {
                        e.preventDefault();
                        setDraggingSplit(true);
                      }}
                      onDoubleClick={() => setSplitRatio(0.5)}
                      title="Drag to resize · Double-click to reset 50/50"
                      className={`group relative flex w-2 shrink-0 cursor-col-resize items-center justify-center border-x border-zinc-800/80 transition ${
                        draggingSplit
                          ? "bg-amber-500/40"
                          : "bg-zinc-900 hover:bg-amber-500/25"
                      }`}
                    >
                      <span
                        className={`h-8 w-0.5 rounded-full transition ${
                          draggingSplit
                            ? "bg-amber-400"
                            : "bg-zinc-600 group-hover:bg-amber-400"
                        }`}
                      />
                    </div>
                    <div
                      onMouseDown={() => setFocusedSplitPane("right")}
                      className={`flex min-h-0 min-w-0 flex-1 flex-col overflow-hidden border-t-2 ${
                        focusedSplitPane === "right" ? "border-sky-400/80" : "border-transparent"
                      }`}
                    >
                      <div className="flex shrink-0 items-center justify-between gap-2 border-b border-zinc-800/80 bg-zinc-900/80 px-2.5 py-1">
                        <div className="flex items-center gap-2">
                          <span
                            className={`rounded px-1.5 py-0.5 font-mono text-[9.5px] font-bold uppercase ${
                              focusedSplitPane === "right"
                                ? "bg-sky-400 text-zinc-950"
                                : "bg-zinc-800 text-zinc-400"
                            }`}
                          >
                            Right
                          </span>
                          <select
                            aria-label="Right split pane view"
                            value={rightPaneTab}
                            onChange={(e) => setSplitPaneTab("right", e.target.value as IdeTab)}
                            className="rounded border border-zinc-800 bg-zinc-950 px-2 py-0.5 text-[11.5px] font-medium text-zinc-200 focus:border-sky-400/70 focus:outline-none"
                          >
                            {IDE_TABS.map(({ key, label }) => (
                              <option key={key} value={key}>
                                {label}
                                {activeTab === key ? " (swap)" : ""}
                              </option>
                            ))}
                          </select>
                        </div>
                        <button
                          type="button"
                          onClick={(e) => {
                            e.stopPropagation();
                            closeSplitPane("right");
                          }}
                          title="Close right pane (keep left pane full-width)"
                          className="rounded p-0.5 text-zinc-500 hover:bg-zinc-800 hover:text-zinc-200"
                        >
                          <X className="h-3.5 w-3.5" />
                        </button>
                      </div>
                      <div
                        className={`flex min-h-0 min-w-0 flex-1 flex-col overflow-hidden ${
                          draggingSplit ? "pointer-events-none select-none" : ""
                        }`}
                      >
                        {renderIdePane(rightPaneTab)}
                      </div>
                    </div>
                  </div>
                ) : (
                  <div className="flex min-h-0 min-w-0 flex-1 flex-col overflow-hidden">
                    {renderIdePane(activeTab)}
                  </div>
                )}
              </div>
            </>
          )}
        </main>
      </div>
      )}

      {/* Quick File Finder (Cmd+P) & Command Palette (Cmd+K) */}
      <CommandPalette
        open={paletteOpen}
        mode={paletteMode}
        jobId={selectedJobId}
        commands={paletteCommands}
        onModeChange={setPaletteMode}
        onSelectFile={handleQuickOpenFile}
        onClose={() => setPaletteOpen(false)}
      />

      {/* Settings & Templates Drawer */}
      <SettingsDrawer
        open={settingsOpen}
        me={me}
        initialTab={settingsInitialTab}
        serverInfo={serverInfo}
        templates={templates}
        desktopAlertsEnabled={desktopAlertsEnabled}
        onDesktopAlertsChange={handleDesktopAlertsChange}
        onConfigChanged={() => {
          void api.agents().then(setAgents).catch(() => {});
          void api.info().then(setServerInfo).catch(() => {});
        }}
        onClose={() => setSettingsOpen(false)}
        onResetLayout={handleResetLayout}
        onDeleteTemplate={handleDeleteTemplate}
        onResetTemplates={handleResetTemplates}
        onLaunchTemplate={(tpl) => {
          setInitialTemplate(tpl);
          setNewJobOpen(true);
        }}
      />

      {/* New Job Modal */}
      {serverInfo && (
        <NewJobModal
          open={newJobOpen}
          agents={agents}
          defaultRepoPath={serverInfo.default_repo_path}
          defaultVisibility={serverInfo.default_visibility ?? "shared"}
          defaultMaxTurns={serverInfo.default_max_turns}
          defaultMaxCostUsd={serverInfo.default_max_cost_usd}
          templates={templates}
          initialTemplate={initialTemplate}
          initialDraft={initialJobDraft}
          initialRepoPath={initialJobRepo?.repoPath}
          initialBaseBranch={initialJobRepo?.baseBranch}
          projects={projects}
          initialProjectId={initialJobProject?.projectId ?? null}
          initialTask={initialJobProject?.task ?? null}
          onSaveTemplate={handleSaveTemplate}
          onClose={() => {
            setNewJobOpen(false);
            setInitialJobRepo(null);
            setInitialJobProject(null);
            setInitialJobDraft(null);
          }}
          onSubmit={async (req) => {
            await handleCreateJob(req);
            setInitialJobRepo(null);
            setInitialJobProject(null);
            setInitialJobDraft(null);
            void reloadProjects();
            setWorkspaceMode("jobs");
          }}
        />
      )}

      {/* Apply Job to Project Modal (from Jobs view) */}
      <ApplyToProjectModal
        open={applyJobModalOpen}
        project={
          selectedJob?.project_id ? projectsById.get(selectedJob.project_id) ?? null : null
        }
        job={selectedJob ?? null}
        onClose={() => setApplyJobModalOpen(false)}
        onApplied={(res) => {
          setApplyNotice(res.summary);
          window.setTimeout(() => setApplyNotice(null), 5000);
          void reloadProjects();
        }}
      />

      {applyNotice && (
        <div className="fixed bottom-4 right-4 z-50 flex items-center gap-2 rounded-lg border border-emerald-500/40 bg-emerald-950/95 px-3.5 py-2 text-xs text-emerald-200 shadow-xl">
          <Check className="h-3.5 w-3.5 text-emerald-400" />
          <span>{applyNotice}</span>
          <button type="button" onClick={() => setApplyNotice(null)} className="ml-1 text-emerald-400 hover:text-white">
            <X className="h-3 w-3" />
          </button>
        </div>
      )}

      {/* Mid-session expiry re-auth overlay: preserves any unsaved IDE edits underneath */}
      {needsAuth && sessionExpiredNotice && (
        <div className="fixed inset-0 z-[100] flex items-center justify-center bg-zinc-950/90 p-4 backdrop-blur-sm">
          {renderAuthCard()}
        </div>
      )}
    </div>
  );
}
