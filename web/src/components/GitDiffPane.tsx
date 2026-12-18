import { useCallback, useEffect, useMemo, useRef, useState, type FormEvent } from "react";
import {
  Check,
  CheckCircle2,
  ChevronDown,
  Columns2,
  Copy,
  Download,
  ExternalLink,
  GitBranch,
  GitCommitHorizontal,
  GitPullRequest,
  History,
  MessageSquarePlus,
  Minus,
  Pencil,
  Plus,
  RefreshCw,
  RotateCcw,
  Rows3,
  Send,
  Trash2,
  Upload,
  X,
} from "lucide-react";
import { api, type WorkspaceScope } from "../api";
import type {
  DiffReviewComment,
  ForgeKind,
  ForgeRemoteInfo,
  GitLogEntry,
  GitStatusResponse,
} from "../types";

interface Props {
  jobId?: string;
  repoId?: string;
  projectId?: string;
  readOnly?: boolean;
  jobTitle?: string;
  canSendReview?: boolean;
  reviewSendMode?: "steer" | "resume" | null;
  onSendReview?: (markdownPrompt: string) => Promise<void>;
  refreshNonce?: number;
}

type DiffLayout = "unified" | "split";
type SidebarView = "changes" | "history";

interface DiffLine {
  kind: "meta" | "hunk" | "add" | "del" | "ctx";
  text: string;
  oldNum?: number;
  newNum?: number;
  file?: string;
}

interface CommentDraftTarget {
  file: string;
  line: number;
  side: "new" | "old";
  codeLine: string;
  editId?: string;
}

function commentSlotKey(file: string, side: "new" | "old", line: number): string {
  return `${file}::${side}::${line}`;
}

function formatReviewMarkdown(comments: DiffReviewComment[], summary: string): string {
  const lines: string[] = ["## Code Review Feedback", ""];
  const cleanSummary = summary.trim();
  if (cleanSummary) {
    lines.push(cleanSummary, "");
  }
  lines.push(
    "Please address the following inline diff review comments in the workspace:",
    ""
  );

  const byFile = new Map<string, DiffReviewComment[]>();
  for (const c of comments) {
    const list = byFile.get(c.file) ?? [];
    list.push(c);
    byFile.set(c.file, list);
  }

  for (const [file, items] of byFile.entries()) {
    lines.push(`### \`${file}\``);
    const sorted = [...items].sort((a, b) => a.line - b.line);
    for (const item of sorted) {
      const sideLabel = item.side === "old" ? "removed/old" : "new";
      lines.push(`- **Line ${item.line}** (${sideLabel}):`);
      const trimmedCode = item.codeLine.trimEnd();
      if (trimmedCode.length > 0) {
        const fence = trimmedCode.includes("```") ? "````" : "```";
        lines.push(`  ${fence}`);
        lines.push(`  ${trimmedCode}`);
        lines.push(`  ${fence}`);
      }
      for (const noteLine of item.note.trim().split("\n")) {
        lines.push(`  ${noteLine}`);
      }
    }
    lines.push("");
  }

  return lines.join("\n").trim();
}

function isSafeHttpUrl(url: string | null): url is string {
  if (!url) return false;
  const lower = url.trim().toLowerCase();
  return lower.startsWith("https://") || lower.startsWith("http://");
}

function parseUnifiedDiff(raw: string, fallbackFile?: string | null): DiffLine[] {
  const lines = raw.split("\n");
  const out: DiffLine[] = [];
  let oldNum = 0;
  let newNum = 0;
  let currentFile: string | undefined = fallbackFile ?? undefined;

  for (const line of lines) {
    if (line.startsWith("diff --git ")) {
      const m = /^diff --git a\/(.+?) b\/(.+)$/.exec(line);
      if (m) {
        currentFile = m[2];
      }
      out.push({ kind: "meta", text: line, file: currentFile });
    } else if (line.startsWith("--- ")) {
      const pathPart = line.slice(4).trim();
      if (pathPart.startsWith("a/")) {
        currentFile = pathPart.slice(2);
      }
      out.push({ kind: "meta", text: line, file: currentFile });
    } else if (line.startsWith("+++ ")) {
      const pathPart = line.slice(4).trim();
      if (pathPart.startsWith("b/")) {
        currentFile = pathPart.slice(2);
      } else if (pathPart !== "/dev/null" && pathPart.length > 0) {
        currentFile = pathPart;
      }
      out.push({ kind: "meta", text: line, file: currentFile });
    } else if (
      line.startsWith("index ") ||
      line.startsWith("new file") ||
      line.startsWith("deleted file")
    ) {
      out.push({ kind: "meta", text: line, file: currentFile });
    } else if (line.startsWith("@@")) {
      const m = /@@ -(\d+)(?:,\d+)? \+(\d+)(?:,\d+)? @@/.exec(line);
      if (m) {
        oldNum = parseInt(m[1], 10);
        newNum = parseInt(m[2], 10);
      }
      out.push({ kind: "hunk", text: line, file: currentFile });
    } else if (line.startsWith("+")) {
      out.push({ kind: "add", text: line.slice(1), newNum, file: currentFile });
      newNum += 1;
    } else if (line.startsWith("-")) {
      out.push({ kind: "del", text: line.slice(1), oldNum, file: currentFile });
      oldNum += 1;
    } else if (line.startsWith(" ")) {
      out.push({ kind: "ctx", text: line.slice(1), oldNum, newNum, file: currentFile });
      oldNum += 1;
      newNum += 1;
    } else if (line.length > 0) {
      out.push({ kind: "meta", text: line, file: currentFile });
    }
  }
  return out;
}

interface SplitRow {
  kind: "meta" | "hunk" | "pair";
  header?: string;
  left?: DiffLine;
  right?: DiffLine;
}

function buildSplitRows(parsed: DiffLine[]): SplitRow[] {
  const rows: SplitRow[] = [];
  let i = 0;
  while (i < parsed.length) {
    const line = parsed[i];
    if (line.kind === "meta" || line.kind === "hunk") {
      rows.push({ kind: line.kind, header: line.text });
      i += 1;
      continue;
    }
    if (line.kind === "ctx") {
      rows.push({ kind: "pair", left: line, right: line });
      i += 1;
      continue;
    }
    const dels: DiffLine[] = [];
    const adds: DiffLine[] = [];
    while (i < parsed.length && parsed[i].kind === "del") {
      dels.push(parsed[i]);
      i += 1;
    }
    while (i < parsed.length && parsed[i].kind === "add") {
      adds.push(parsed[i]);
      i += 1;
    }
    const max = Math.max(dels.length, adds.length);
    for (let k = 0; k < max; k++) {
      rows.push({ kind: "pair", left: dels[k], right: adds[k] });
    }
  }
  return rows;
}

export function GitDiffPane({
  jobId,
  repoId,
  projectId,
  readOnly = false,
  jobTitle,
  canSendReview = false,
  reviewSendMode = null,
  onSendReview,
  refreshNonce = 0,
}: Props) {
  const target = useMemo<WorkspaceScope>(
    () =>
      projectId
        ? { kind: "project", id: projectId }
        : repoId
          ? { kind: "repo", id: repoId }
          : { kind: "job", id: jobId ?? "" },
    [jobId, repoId, projectId]
  );
  const targetKey = `${target.kind}:${target.id}`;
  const [status, setStatus] = useState<GitStatusResponse | null>(null);
  const [branches, setBranches] = useState<string[]>([]);
  const [commits, setCommits] = useState<GitLogEntry[]>([]);
  const [sidebarView, setSidebarView] = useState<SidebarView>("changes");
  const [selectedFile, setSelectedFile] = useState<string | null>(null);
  const [diffText, setDiffText] = useState("");
  const [layout, setLayout] = useState<DiffLayout>("unified");
  const [loading, setLoading] = useState(false);
  const [commitMsg, setCommitMsg] = useState("");
  const [stageAllOnCommit, setStageAllOnCommit] = useState(true);
  const [busyAction, setBusyAction] = useState(false);
  const [notice, setNotice] = useState<string | null>(null);
  const [prUrl, setPrUrl] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  // Branch switcher panel
  const [branchMenuOpen, setBranchMenuOpen] = useState(false);
  const [newBranchName, setNewBranchName] = useState("");

  // Inline discard confirmation
  const [confirmDiscardPath, setConfirmDiscardPath] = useState<string | null>(null);

  // Create PR inline panel (Forgejo / Gitea / GitHub / GitLab API + gh fallback)
  const [forgeInfo, setForgeInfo] = useState<ForgeRemoteInfo | null>(null);
  const [prOpen, setPrOpen] = useState(false);
  const [prTitle, setPrTitle] = useState(jobTitle ?? "");
  const [prBody, setPrBody] = useState("");
  const [prBase, setPrBase] = useState("");
  const [prDraft, setPrDraft] = useState(false);
  const [prForgeOverride, setPrForgeOverride] = useState<ForgeKind | "">("");
  const selectedFileRef = useRef<string | null>(null);
  selectedFileRef.current = selectedFile;

  // Phase 14A: Inline Diff Review Comments -> Structured Agent Steering
  const [comments, setComments] = useState<DiffReviewComment[]>([]);
  const [draftTarget, setDraftTarget] = useState<CommentDraftTarget | null>(null);
  const [draftNote, setDraftNote] = useState("");
  const [reviewSummary, setReviewSummary] = useState("");
  const [sendingReview, setSendingReview] = useState(false);
  const [copiedReview, setCopiedReview] = useState(false);

  useEffect(() => {
    setComments([]);
    setDraftTarget(null);
    setDraftNote("");
    setReviewSummary("");
    setSelectedFile(null);
    selectedFileRef.current = null;
    setNotice(null);
    setError(null);
    setPrUrl(null);
  }, [targetKey]);

  const loadGit = useCallback(
    async (fileOverride?: string | null) => {
      if (!target.id) return;
      setLoading(true);
      setError(null);
      try {
        const [st, br, logRes, fg] = await Promise.all([
          api.gitStatus(target),
          api.gitBranches(target).catch(() => null),
          api.gitLog(target, 30).catch(() => null),
          api.gitForgeInfo(target).catch(() => null),
        ]);
        setStatus(st);
        if (br?.is_git_repo) setBranches(br.branches);
        if (logRes?.is_git_repo) setCommits(logRes.commits);
        if (fg) {
          setForgeInfo(fg);
          if (fg.default_base) {
            setPrBase((prev) => (prev.trim() ? prev : fg.default_base ?? ""));
          }
        }
        if (st.is_git_repo) {
          const fileTarget = fileOverride === undefined ? selectedFileRef.current : fileOverride;
          const d = await api.gitDiff(target, fileTarget ?? undefined);
          setDiffText(d.diff);
        } else {
          setDiffText("");
        }
      } catch (err) {
        setError(err instanceof Error ? err.message : "Failed to load git status");
      } finally {
        setLoading(false);
      }
    },
    [target]
  );

  useEffect(() => {
    void loadGit(null);
  }, [loadGit]);

  useEffect(() => {
    if (refreshNonce > 0) {
      void loadGit();
    }
  }, [refreshNonce, loadGit]);

  const selectFile = (filePath: string | null) => {
    setSelectedFile(filePath);
    void loadGit(filePath);
  };

  const stagedCount = useMemo(
    () => status?.files.filter((f) => f.staged).length ?? 0,
    [status]
  );

  const runGitAction = async (
    action: () => Promise<{ output: string }>,
    fallbackMsg: string,
    refreshAfter = true
  ) => {
    setBusyAction(true);
    setError(null);
    setNotice(null);
    try {
      const res = await action();
      setNotice(res.output || fallbackMsg);
      if (refreshAfter) {
        await loadGit();
      }
    } catch (err) {
      setError(err instanceof Error ? err.message : fallbackMsg);
    } finally {
      setBusyAction(false);
    }
  };

  const handleCommit = async (e: FormEvent) => {
    e.preventDefault();
    if (readOnly || !commitMsg.trim()) return;
    await runGitAction(
      async () => {
        const res = await api.gitCommit(target, commitMsg.trim(), stageAllOnCommit);
        setCommitMsg("");
        setSelectedFile(null);
        selectedFileRef.current = null;
        return res;
      },
      "Committed changes"
    );
  };

  const handleCheckout = async (branch: string, create = false) => {
    if (readOnly) return;
    const clean = branch.trim();
    if (!clean) return;
    setBranchMenuOpen(false);
    setNewBranchName("");
    await runGitAction(
      () => api.gitCheckout(target, clean, create),
      `Switched to ${clean}`
    );
  };

  const handleStageToggle = (filePath: string, isStaged: boolean) => {
    if (readOnly) return Promise.resolve();
    return runGitAction(
      () =>
        isStaged
          ? api.gitUnstage(target, filePath, false)
          : api.gitStage(target, filePath, false),
      isStaged ? `Unstaged ${filePath}` : `Staged ${filePath}`
    );
  };

  const handleDiscard = async (filePath: string) => {
    if (readOnly) return;
    setConfirmDiscardPath(null);
    await runGitAction(
      () => api.gitDiscard(target, filePath),
      `Discarded changes in ${filePath}`
    );
  };

  const handleCreatePr = async (e: FormEvent) => {
    e.preventDefault();
    if (readOnly || !prTitle.trim()) return;
    setBusyAction(true);
    setError(null);
    setNotice(null);
    setPrUrl(null);
    try {
      const res = await api.gitCreatePr(target, {
        title: prTitle.trim(),
        body: prBody.trim(),
        base: prBase.trim() || undefined,
        draft: prDraft,
        forge_kind: prForgeOverride || undefined,
      });
      setPrOpen(false);
      setPrUrl(isSafeHttpUrl(res.url) ? res.url : null);
      setNotice(res.url ? "Pull request created" : res.output || "Pull request created");
    } catch (err) {
      setError(err instanceof Error ? err.message : "PR creation failed");
    } finally {
      setBusyAction(false);
    }
  };

  const parsedLines = useMemo(
    () => parseUnifiedDiff(diffText, selectedFile),
    [diffText, selectedFile]
  );
  const splitRows = useMemo(
    () => (layout === "split" ? buildSplitRows(parsedLines) : []),
    [layout, parsedLines]
  );

  const commentsBySlot = useMemo(() => {
    const map = new Map<string, DiffReviewComment[]>();
    for (const c of comments) {
      const k = commentSlotKey(c.file, c.side, c.line);
      const list = map.get(k) ?? [];
      list.push(c);
      map.set(k, list);
    }
    return map;
  }, [comments]);

  const commentCountByFile = useMemo(() => {
    const map = new Map<string, number>();
    for (const c of comments) {
      map.set(c.file, (map.get(c.file) ?? 0) + 1);
    }
    return map;
  }, [comments]);

  const reviewFileCount = commentCountByFile.size;

  const openCommentComposer = (
    file: string | undefined,
    line: number | undefined,
    side: "new" | "old",
    codeLine: string
  ) => {
    if (!file || line === undefined) return;
    setDraftTarget({ file, line, side, codeLine });
    setDraftNote("");
  };

  const startEditComment = (comment: DiffReviewComment) => {
    setDraftTarget({
      file: comment.file,
      line: comment.line,
      side: comment.side,
      codeLine: comment.codeLine,
      editId: comment.id,
    });
    setDraftNote(comment.note);
  };

  const saveDraftComment = () => {
    if (!draftTarget) return;
    const clean = draftNote.trim();
    if (!clean) return;
    if (draftTarget.editId) {
      setComments((prev) =>
        prev.map((c) => (c.id === draftTarget.editId ? { ...c, note: clean } : c))
      );
    } else {
      const id =
        typeof crypto !== "undefined" && "randomUUID" in crypto
          ? crypto.randomUUID()
          : `${Date.now()}-${Math.random().toString(36).slice(2, 8)}`;
      setComments((prev) => [
        ...prev,
        {
          id,
          file: draftTarget.file,
          line: draftTarget.line,
          side: draftTarget.side,
          codeLine: draftTarget.codeLine,
          note: clean,
        },
      ]);
    }
    setDraftTarget(null);
    setDraftNote("");
  };

  const deleteComment = (id: string) => {
    setComments((prev) => prev.filter((c) => c.id !== id));
    if (draftTarget?.editId === id) {
      setDraftTarget(null);
      setDraftNote("");
    }
  };

  const handleCopyReviewMarkdown = async () => {
    if (comments.length === 0) return;
    const md = formatReviewMarkdown(comments, reviewSummary);
    try {
      await navigator.clipboard.writeText(md);
      setCopiedReview(true);
      window.setTimeout(() => setCopiedReview(false), 1800);
    } catch {
      setError("Clipboard access unavailable");
    }
  };

  const handleSendReviewToAgent = async () => {
    if (!onSendReview || !canSendReview || comments.length === 0) return;
    const count = comments.length;
    const md = formatReviewMarkdown(comments, reviewSummary);
    setSendingReview(true);
    setError(null);
    setNotice(null);
    try {
      await onSendReview(md);
      setComments([]);
      setDraftTarget(null);
      setDraftNote("");
      setReviewSummary("");
      setNotice(
        reviewSendMode === "steer"
          ? `Injected ${count} diff review comment${count === 1 ? "" : "s"} into running agent`
          : `Resumed agent with ${count} diff review comment${count === 1 ? "" : "s"}`
      );
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to send review to agent");
    } finally {
      setSendingReview(false);
    }
  };

  if (status && !status.is_git_repo) {
    return (
      <div className="flex flex-1 flex-col items-center justify-center p-8 text-center text-zinc-400">
        <GitBranch className="mb-2 h-7 w-7 opacity-40" />
        <p className="text-sm font-medium text-zinc-200">Not a Git repository</p>
        <p className="mt-1 text-xs text-zinc-500">
          Initialize git or point the job at a git repository to review diffs, commit, and push.
        </p>
      </div>
    );
  }

  return (
    <div className="flex min-h-0 flex-1 flex-col sm:flex-row bg-zinc-950">
      {/* Changed Files & Git Controls Sidebar */}
      <div className="flex h-64 sm:h-auto sm:w-76 shrink-0 flex-col border-b sm:border-b-0 sm:border-r border-zinc-800/80 bg-zinc-900/40">
        {/* Branch Switcher & Sync Bar */}
        <div className="border-b border-zinc-800/80 px-2.5 py-2 space-y-1.5">
          <div className="flex items-center justify-between gap-1">
            <button
              type="button"
              onClick={() => setBranchMenuOpen((v) => !v)}
              className="flex min-w-0 items-center gap-1.5 rounded-md border border-zinc-800 bg-zinc-950/70 px-2 py-1 text-left hover:border-zinc-700"
              title="Switch or create branch"
            >
              <GitBranch className="h-3.5 w-3.5 shrink-0 text-sky-400" />
              <span className="truncate font-mono text-xs text-zinc-200">
                {status?.branch ?? "git"}
              </span>
              <ChevronDown className="h-3 w-3 shrink-0 text-zinc-500" />
            </button>

            <button
              type="button"
              onClick={() => void loadGit()}
              className="rounded p-1 text-zinc-400 hover:bg-zinc-800 hover:text-zinc-100"
              title="Refresh git status"
            >
              <RefreshCw className={`h-3.5 w-3.5 ${loading ? "animate-spin" : ""}`} />
            </button>
          </div>

          {!readOnly && (
          <div className="flex flex-wrap items-center gap-1">
            <button
              type="button"
              onClick={() => void runGitAction(() => api.gitFetch(target), "Fetched remote updates")}
              disabled={busyAction}
              className="inline-flex items-center gap-1 rounded border border-zinc-800 bg-zinc-950/70 px-2 py-0.5 text-[11px] font-medium text-zinc-300 hover:border-zinc-700 hover:text-zinc-100 disabled:opacity-50"
              title="git fetch --all --prune"
            >
              Fetch
            </button>
            <button
              type="button"
              onClick={() => void runGitAction(() => api.gitPull(target), "Pulled updates")}
              disabled={busyAction}
              className="inline-flex items-center gap-1 rounded border border-zinc-800 bg-zinc-950/70 px-2 py-0.5 text-[11px] font-medium text-zinc-300 hover:border-zinc-700 hover:text-zinc-100 disabled:opacity-50"
              title="git pull --ff-only"
            >
              <Download className="h-3 w-3" />
              Pull
            </button>
            <button
              type="button"
              onClick={() =>
                void runGitAction(() => api.gitPush(target), "Pushed branch to origin", false)
              }
              disabled={busyAction}
              className="inline-flex items-center gap-1 rounded border border-zinc-700 bg-zinc-800/80 px-2 py-0.5 text-[11px] font-medium text-zinc-200 hover:bg-zinc-700 disabled:opacity-50"
              title="Push branch to origin"
            >
              <Upload className="h-3 w-3" />
              Push
            </button>
            <button
              type="button"
              onClick={() => setPrOpen((v) => !v)}
              disabled={busyAction}
              className={`inline-flex items-center gap-1 rounded border px-2 py-0.5 text-[11px] font-medium transition disabled:opacity-50 ${
                prOpen
                  ? "border-amber-500/60 bg-amber-500/15 text-amber-300"
                  : "border-zinc-700 bg-zinc-800/80 text-zinc-200 hover:bg-zinc-700"
              }`}
              title="Create Pull Request / Merge Request (Forgejo, GitHub, GitLab)"
            >
              <GitPullRequest className="h-3 w-3" />
              PR
            </button>
          </div>
          )}
        </div>

        {/* Branch Switcher Drawer */}
        {branchMenuOpen && (
          <div className="border-b border-sky-500/30 bg-zinc-950/90 p-2.5 space-y-2">
            <div className="text-[10px] font-semibold uppercase tracking-wider text-sky-400">
              Switch or Create Branch
            </div>
            <form
              onSubmit={(e) => {
                e.preventDefault();
                void handleCheckout(newBranchName, true);
              }}
              className="flex items-center gap-1"
            >
              <input
                type="text"
                value={newBranchName}
                onChange={(e) => setNewBranchName(e.target.value)}
                placeholder="feat/new-branch"
                className="min-w-0 flex-1 rounded border border-zinc-800 bg-zinc-900 px-2 py-1 font-mono text-[11px] text-zinc-100 placeholder-zinc-500 focus:border-sky-500/60 focus:outline-none"
              />
              <button
                type="submit"
                disabled={busyAction || !newBranchName.trim()}
                className="rounded bg-sky-500 px-2 py-1 text-[11px] font-semibold text-zinc-950 hover:bg-sky-400 disabled:opacity-40"
              >
                Create
              </button>
            </form>
            {branches.length > 0 && (
              <div className="max-h-32 overflow-y-auto space-y-0.5">
                {branches.map((b) => (
                  <button
                    key={b}
                    type="button"
                    disabled={busyAction || b === status?.branch}
                    onClick={() => void handleCheckout(b, false)}
                    className={`flex w-full items-center justify-between rounded px-2 py-1 text-left font-mono text-[11px] ${
                      b === status?.branch
                        ? "bg-sky-500/15 text-sky-300"
                        : "text-zinc-300 hover:bg-zinc-800"
                    }`}
                  >
                    <span className="truncate">{b}</span>
                    {b === status?.branch && <span className="text-[9px] uppercase">current</span>}
                  </button>
                ))}
              </div>
            )}
          </div>
        )}

        {/* Inline Create PR Form */}
        {prOpen && (
          <form
            onSubmit={handleCreatePr}
            className="border-b border-amber-500/30 bg-amber-950/15 p-2.5 space-y-2"
          >
            <div className="flex items-center justify-between gap-2">
              <span className="text-[11px] font-semibold uppercase tracking-wider text-amber-300">
                Create Pull Request
              </span>
              {forgeInfo?.forge_kind && (
                <span
                  className={`rounded px-1.5 py-0.5 text-[10px] font-medium ${
                    forgeInfo.has_api_token
                      ? "bg-emerald-500/15 text-emerald-300"
                      : forgeInfo.forge_kind === "github" && forgeInfo.gh_fallback_available
                      ? "bg-sky-500/15 text-sky-300"
                      : "bg-amber-500/15 text-amber-300"
                  }`}
                  title={
                    forgeInfo.has_api_token
                      ? `Direct ${forgeInfo.forge_kind} REST API via stored HTTPS token for ${forgeInfo.host}`
                      : forgeInfo.forge_kind === "github" && forgeInfo.gh_fallback_available
                      ? "Using gh CLI fallback (add HTTPS token in Settings for direct API)"
                      : `Add an HTTPS Token for ${forgeInfo.host ?? "your forge"} in Settings → Git Auth`
                  }
                >
                  {forgeInfo.forge_kind === "forgejo"
                    ? "Forgejo"
                    : forgeInfo.forge_kind === "gitlab"
                    ? "GitLab"
                    : "GitHub"}{" "}
                  ·{" "}
                  {forgeInfo.has_api_token
                    ? "API Ready"
                    : forgeInfo.forge_kind === "github" && forgeInfo.gh_fallback_available
                    ? "gh CLI"
                    : "Needs Token"}
                </span>
              )}
            </div>
            <div className="flex items-center gap-1.5">
              <select
                value={prForgeOverride}
                onChange={(e) => setPrForgeOverride(e.target.value as ForgeKind | "")}
                className="rounded-md border border-zinc-800 bg-zinc-950 px-2 py-1 text-[11px] text-zinc-200 focus:border-amber-500/60 focus:outline-none"
                title="Override auto-detected forge type"
              >
                <option value="">
                  Auto ({forgeInfo?.forge_kind ?? "detect"})
                </option>
                <option value="forgejo">Forgejo / Gitea</option>
                <option value="github">GitHub</option>
                <option value="gitlab">GitLab</option>
              </select>
              {forgeInfo?.owner && forgeInfo?.repo && (
                <span className="truncate font-mono text-[10px] text-zinc-400">
                  {forgeInfo.owner}/{forgeInfo.repo}
                </span>
              )}
            </div>
            <input
              type="text"
              value={prTitle}
              onChange={(e) => setPrTitle(e.target.value)}
              placeholder="PR title…"
              className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 text-xs text-zinc-100 placeholder-zinc-500 focus:border-amber-500/60 focus:outline-none"
            />
            <textarea
              rows={2}
              value={prBody}
              onChange={(e) => setPrBody(e.target.value)}
              placeholder="Summary / notes (optional)…"
              className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 text-xs text-zinc-100 placeholder-zinc-500 focus:border-amber-500/60 focus:outline-none"
            />
            <div className="flex items-center justify-between gap-2">
              <input
                type="text"
                value={prBase}
                onChange={(e) => setPrBase(e.target.value)}
                placeholder="base (default)"
                className="w-28 rounded-md border border-zinc-800 bg-zinc-950 px-2 py-1 font-mono text-[11px] text-zinc-100 placeholder-zinc-500 focus:border-amber-500/60 focus:outline-none"
              />
              <label className="inline-flex cursor-pointer items-center gap-1.5 text-[11px] text-zinc-300">
                <input
                  type="checkbox"
                  checked={prDraft}
                  onChange={(e) => setPrDraft(e.target.checked)}
                  className="accent-amber-500"
                />
                Draft
              </label>
            </div>
            <div className="flex justify-end gap-1.5">
              <button
                type="button"
                onClick={() => setPrOpen(false)}
                className="rounded-md border border-zinc-700 px-2.5 py-1 text-[11px] text-zinc-300 hover:bg-zinc-800"
              >
                Cancel
              </button>
              <button
                type="submit"
                disabled={busyAction || !prTitle.trim()}
                className="inline-flex items-center gap-1 rounded-md bg-emerald-500 px-2.5 py-1 text-[11px] font-semibold text-zinc-950 hover:bg-emerald-400 disabled:opacity-40"
              >
                <GitPullRequest className="h-3 w-3" />
                {busyAction ? "Creating…" : "Create PR"}
              </button>
            </div>
          </form>
        )}

        {/* Sidebar View Toggle (Changes / History) */}
        <div className="flex items-center justify-between border-b border-zinc-800/80 px-2.5 py-1.5">
          <div className="inline-flex rounded-md border border-zinc-800 bg-zinc-950 p-0.5 text-[11px]">
            <button
              type="button"
              onClick={() => setSidebarView("changes")}
              className={`rounded px-2 py-0.5 font-medium ${
                sidebarView === "changes"
                  ? "bg-zinc-800 text-zinc-100"
                  : "text-zinc-500 hover:text-zinc-300"
              }`}
            >
              Changes ({status?.files.length ?? 0})
            </button>
            <button
              type="button"
              onClick={() => setSidebarView("history")}
              className={`inline-flex items-center gap-1 rounded px-2 py-0.5 font-medium ${
                sidebarView === "history"
                  ? "bg-zinc-800 text-zinc-100"
                  : "text-zinc-500 hover:text-zinc-300"
              }`}
            >
              <History className="h-3 w-3" />
              History
            </button>
          </div>

          {!readOnly && sidebarView === "changes" && status && !status.clean && (
            <div className="flex items-center gap-1 text-[10px]">
              <button
                type="button"
                disabled={busyAction}
                onClick={() =>
                  void runGitAction(() => api.gitStage(target, undefined, true), "Staged all")
                }
                className="rounded px-1.5 py-0.5 text-zinc-400 hover:bg-zinc-800 hover:text-emerald-300"
                title="Stage all files"
              >
                +All
              </button>
              {stagedCount > 0 && (
                <button
                  type="button"
                  disabled={busyAction}
                  onClick={() =>
                    void runGitAction(() => api.gitUnstage(target, undefined, true), "Unstaged all")
                  }
                  className="rounded px-1.5 py-0.5 text-zinc-400 hover:bg-zinc-800 hover:text-amber-300"
                  title="Unstage all files"
                >
                  -All
                </button>
              )}
            </div>
          )}
        </div>

        {sidebarView === "changes" ? (
          <>
            {/* Commit Box */}
            <form onSubmit={handleCommit} className="border-b border-zinc-800/80 p-2.5 space-y-2">
              <input
                type="text"
                value={commitMsg}
                onChange={(e) => setCommitMsg(e.target.value)}
                placeholder={
                  stageAllOnCommit
                    ? "Commit message (stages all)…"
                    : `Commit message (${stagedCount} staged)…`
                }
                className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 text-xs text-zinc-100 placeholder-zinc-500 focus:border-amber-500/60 focus:outline-none"
              />
              <div className="flex items-center justify-between gap-2">
                <label className="inline-flex cursor-pointer items-center gap-1.5 text-[11px] text-zinc-400">
                  <input
                    type="checkbox"
                    checked={stageAllOnCommit}
                    onChange={(e) => setStageAllOnCommit(e.target.checked)}
                    className="accent-amber-500"
                  />
                  Stage all
                </label>
                <button
                  type="submit"
                  disabled={
                    busyAction ||
                    !commitMsg.trim() ||
                    status?.clean ||
                    (!stageAllOnCommit && stagedCount === 0)
                  }
                  className="inline-flex items-center gap-1.5 rounded-md bg-amber-500 px-3 py-1 text-xs font-semibold text-zinc-950 hover:bg-amber-400 disabled:opacity-40"
                >
                  <GitCommitHorizontal className="h-3.5 w-3.5" />
                  Commit
                </button>
              </div>
            </form>

            {/* Changed Files List */}
            <div className="flex-1 overflow-y-auto p-1.5 space-y-0.5">
              <button
                type="button"
                onClick={() => selectFile(null)}
                className={`flex w-full items-center justify-between rounded px-2.5 py-1.5 text-left text-xs ${
                  selectedFile === null
                    ? "bg-amber-500/15 text-amber-200"
                    : "text-zinc-300 hover:bg-zinc-800/60"
                }`}
              >
                <span className="font-medium">All changes</span>
                <span className="font-mono text-[11px] text-zinc-500">
                  {status?.files.length ?? 0}
                </span>
              </button>

              {status?.files.map((f) => {
                const isConfirmDiscard = confirmDiscardPath === f.path;
                return (
                  <div
                    key={f.path}
                    onClick={() => selectFile(f.path)}
                    className={`group flex cursor-pointer items-center justify-between gap-1.5 rounded px-2 py-1.5 text-left text-xs ${
                      selectedFile === f.path
                        ? "bg-amber-500/15 text-amber-200"
                        : "text-zinc-400 hover:bg-zinc-800/60 hover:text-zinc-200"
                    }`}
                  >
                    <div className="flex min-w-0 items-center gap-1.5">
                      {f.staged && (
                        <span
                          className="h-1.5 w-1.5 shrink-0 rounded-full bg-emerald-400"
                          title="Staged"
                        />
                      )}
                      <span className="truncate font-mono text-[11.5px]">{f.path}</span>
                      {(commentCountByFile.get(f.path) ?? 0) > 0 && (
                        <span
                          className="shrink-0 rounded-full bg-cyan-500/20 px-1.5 py-0.5 font-mono text-[9.5px] font-semibold text-cyan-300"
                          title="Queued inline review comments"
                        >
                          {commentCountByFile.get(f.path)}
                        </span>
                      )}
                    </div>

                    <div className="flex shrink-0 items-center gap-1">
                      <div className="hidden items-center gap-0.5 group-hover:flex">
                        <button
                          type="button"
                          disabled={busyAction}
                          onClick={(e) => {
                            e.stopPropagation();
                            void handleStageToggle(f.path, f.staged);
                          }}
                          className="rounded p-0.5 text-zinc-300 hover:bg-zinc-700"
                          title={f.staged ? "Unstage file" : "Stage file"}
                        >
                          {f.staged ? <Minus className="h-3 w-3" /> : <Plus className="h-3 w-3" />}
                        </button>
                        {isConfirmDiscard ? (
                          <button
                            type="button"
                            disabled={busyAction}
                            onClick={(e) => {
                              e.stopPropagation();
                              void handleDiscard(f.path);
                            }}
                            className="rounded bg-rose-600 px-1 py-0.5 text-[9px] font-semibold text-white hover:bg-rose-500"
                            title="Confirm discard changes"
                          >
                            Discard?
                          </button>
                        ) : (
                          <button
                            type="button"
                            disabled={busyAction}
                            onClick={(e) => {
                              e.stopPropagation();
                              setConfirmDiscardPath(f.path);
                            }}
                            className="rounded p-0.5 text-zinc-400 hover:bg-zinc-700 hover:text-rose-300"
                            title="Discard changes"
                          >
                            <RotateCcw className="h-3 w-3" />
                          </button>
                        )}
                      </div>
                      <span
                        className={`rounded px-1.5 py-0.5 font-mono text-[10px] font-semibold ${
                          f.status === "??" || f.status.includes("A")
                            ? "bg-emerald-950/80 text-emerald-300"
                            : f.status.includes("D")
                              ? "bg-rose-950/80 text-rose-300"
                              : "bg-amber-950/80 text-amber-300"
                        }`}
                      >
                        {f.status}
                      </span>
                    </div>
                  </div>
                );
              })}

              {status?.clean && (
                <div className="flex items-center gap-1.5 px-2.5 py-4 text-xs text-emerald-400/80">
                  <CheckCircle2 className="h-4 w-4" />
                  Working tree clean
                </div>
              )}
            </div>
          </>
        ) : (
          /* Commit History (`git log`) */
          <div className="flex-1 overflow-y-auto p-2 space-y-1.5">
            {commits.length === 0 ? (
              <p className="px-2 py-4 text-center text-xs text-zinc-500">No commits found.</p>
            ) : (
              commits.map((c) => (
                <div
                  key={c.hash}
                  className="rounded-md border border-zinc-800/80 bg-zinc-950/60 p-2 space-y-0.5"
                >
                  <div className="flex items-center justify-between gap-2">
                    <span className="font-mono text-[11px] font-semibold text-amber-300">
                      {c.short_hash}
                    </span>
                    <span className="truncate text-[10px] text-zinc-500">
                      {c.date.slice(0, 10)}
                    </span>
                  </div>
                  <p className="line-clamp-2 text-xs text-zinc-200">{c.subject}</p>
                  <div className="truncate text-[10px] text-zinc-500">{c.author}</div>
                </div>
              ))
            )}
          </div>
        )}
      </div>

      {/* Diff Viewer */}
      <div className="flex min-w-0 min-h-0 flex-1 flex-col">
        <div className="flex flex-wrap items-center justify-between gap-2 border-b border-zinc-800/80 bg-zinc-900/50 px-3 py-1.5">
          <div className="flex min-w-0 items-center gap-2">
            <span className="truncate font-mono text-xs text-zinc-300">
              {selectedFile ? `Diff: ${selectedFile}` : "Diff: All changes"}
            </span>
            {diffText.trim().length > 0 && (
              <span className="hidden text-[10.5px] text-zinc-500 xl:inline">
                Click any line number to add an inline review comment
              </span>
            )}
          </div>

          <div className="inline-flex rounded-md border border-zinc-800 bg-zinc-950 p-0.5 text-[11px]">
            <button
              type="button"
              onClick={() => setLayout("unified")}
              className={`inline-flex items-center gap-1 rounded px-2 py-0.5 ${
                layout === "unified" ? "bg-zinc-800 text-zinc-100" : "text-zinc-500 hover:text-zinc-300"
              }`}
            >
              <Rows3 className="h-3 w-3" />
              Unified
            </button>
            <button
              type="button"
              onClick={() => setLayout("split")}
              className={`inline-flex items-center gap-1 rounded px-2 py-0.5 ${
                layout === "split" ? "bg-zinc-800 text-zinc-100" : "text-zinc-500 hover:text-zinc-300"
              }`}
            >
              <Columns2 className="h-3 w-3" />
              Split
            </button>
          </div>
        </div>

        {/* Phase 14A: Queued Diff Review Comments Bar */}
        {comments.length > 0 && (
          <div className="flex flex-wrap items-center justify-between gap-2 border-b border-cyan-500/35 bg-cyan-950/25 px-3 py-2 font-sans text-xs">
            <div className="flex min-w-0 flex-1 flex-wrap items-center gap-2">
              <span className="inline-flex shrink-0 items-center gap-1.5 rounded-full border border-cyan-500/40 bg-cyan-500/15 px-2.5 py-0.5 text-[11px] font-semibold text-cyan-200">
                <MessageSquarePlus className="h-3 w-3" />
                {comments.length} comment{comments.length === 1 ? "" : "s"} · {reviewFileCount} file
                {reviewFileCount === 1 ? "" : "s"}
              </span>
              <input
                type="text"
                value={reviewSummary}
                onChange={(e) => setReviewSummary(e.target.value)}
                placeholder="Optional overall review summary…"
                className="min-w-[160px] max-w-sm flex-1 rounded-md border border-cyan-500/30 bg-zinc-950/85 px-2.5 py-1 text-xs text-zinc-100 placeholder-zinc-500 focus:border-cyan-400 focus:outline-none"
              />
            </div>
            <div className="flex shrink-0 items-center gap-1.5">
              <button
                type="button"
                onClick={() => void handleCopyReviewMarkdown()}
                className="inline-flex items-center gap-1 rounded-md border border-zinc-700 bg-zinc-900/90 px-2.5 py-1 text-[11px] font-medium text-zinc-200 hover:bg-zinc-800"
                title="Copy review comments as Markdown"
              >
                {copiedReview ? (
                  <>
                    <Check className="h-3 w-3 text-emerald-400" />
                    Copied
                  </>
                ) : (
                  <>
                    <Copy className="h-3 w-3" />
                    Copy MD
                  </>
                )}
              </button>
              <button
                type="button"
                onClick={() => {
                  setComments([]);
                  setDraftTarget(null);
                  setDraftNote("");
                  setReviewSummary("");
                }}
                disabled={sendingReview}
                className="rounded-md border border-zinc-700 bg-zinc-900/80 px-2 py-1 text-[11px] text-zinc-400 hover:bg-zinc-800 hover:text-zinc-200 disabled:opacity-40"
              >
                Clear
              </button>
              {onSendReview && canSendReview ? (
                <button
                  type="button"
                  disabled={sendingReview}
                  onClick={() => void handleSendReviewToAgent()}
                  className="inline-flex items-center gap-1.5 rounded-md bg-cyan-500 px-3 py-1 text-[11px] font-semibold text-zinc-950 hover:bg-cyan-400 disabled:opacity-50"
                  title={
                    reviewSendMode === "steer"
                      ? "Inject structured Markdown review directly into the running agent"
                      : "Resume this Native agent job from its checkpoint with your review feedback"
                  }
                >
                  <Send className="h-3 w-3" />
                  {sendingReview
                    ? "Sending…"
                    : reviewSendMode === "steer"
                      ? `Steer Agent (${comments.length})`
                      : `Resume With Review (${comments.length})`}
                </button>
              ) : (
                <span
                  className="text-[10.5px] text-zinc-400"
                  title="Direct steering requires an active Native/ACP job or a checkpointed Native job"
                >
                  Copy MD to share
                </span>
              )}
            </div>
          </div>
        )}

        {(notice || prUrl) && (
          <div className="flex flex-wrap items-center justify-between gap-2 border-b border-emerald-900/60 bg-emerald-950/40 px-3 py-1.5 font-mono text-xs text-emerald-200">
            <span>{notice}</span>
            {prUrl && (
              <a
                href={prUrl}
                target="_blank"
                rel="noopener noreferrer"
                className="inline-flex items-center gap-1 font-sans font-medium text-emerald-300 underline hover:text-emerald-200"
              >
                Open PR
                <ExternalLink className="h-3 w-3" />
              </a>
            )}
          </div>
        )}
        {error && (
          <div className="border-b border-rose-900/60 bg-rose-950/40 px-3 py-1.5 text-xs text-rose-200">
            {error}
          </div>
        )}

        <div className="min-h-0 flex-1 overflow-auto font-mono text-[12px] leading-5">
          {!diffText.trim() ? (
            <div className="flex h-full items-center justify-center font-sans text-xs text-zinc-500">
              {status?.clean
                ? "No uncommitted changes in this workspace."
                : "Select a changed or untracked file on the left to inspect its diff."}
            </div>
          ) : layout === "unified" ? (
            <div className="min-w-max">
              {parsedLines.map((line, idx) => {
                const isCommentable =
                  (line.kind === "add" || line.kind === "del" || line.kind === "ctx") &&
                  Boolean(line.file) &&
                  (line.kind === "del" ? line.oldNum !== undefined : line.newNum !== undefined);
                const side: "new" | "old" = line.kind === "del" ? "old" : "new";
                const lineNum = side === "old" ? line.oldNum : line.newNum;
                const slotComments =
                  isCommentable && line.file && lineNum !== undefined
                    ? commentsBySlot.get(commentSlotKey(line.file, side, lineNum)) ?? []
                    : [];
                const isDraftOpen =
                  isCommentable &&
                  draftTarget !== null &&
                  draftTarget.file === line.file &&
                  draftTarget.side === side &&
                  draftTarget.line === lineNum;

                return (
                  <div key={idx}>
                    <div
                      className={`group flex px-2 ${
                        line.kind === "add"
                          ? "bg-emerald-950/45 text-emerald-200"
                          : line.kind === "del"
                            ? "bg-rose-950/45 text-rose-200"
                            : line.kind === "hunk"
                              ? "bg-sky-950/50 text-sky-300 py-0.5"
                              : line.kind === "meta"
                                ? "bg-zinc-900/80 text-zinc-400 font-semibold py-0.5"
                                : "text-zinc-300"
                      }`}
                    >
                      <span className="flex w-6 shrink-0 items-center justify-center select-none">
                        {isCommentable && (
                          <button
                            type="button"
                            onClick={() => openCommentComposer(line.file, lineNum, side, line.text)}
                            className={`rounded p-0.5 transition ${
                              slotComments.length > 0
                                ? "bg-cyan-500/20 text-cyan-300 opacity-100"
                                : "text-zinc-500 opacity-0 hover:bg-cyan-500/20 hover:text-cyan-300 group-hover:opacity-100"
                            }`}
                            title={`Add inline review comment on ${line.file}:${lineNum}`}
                          >
                            <MessageSquarePlus className="h-3 w-3" />
                          </button>
                        )}
                      </span>
                      <button
                        type="button"
                        disabled={!isCommentable}
                        onClick={() => openCommentComposer(line.file, lineNum, side, line.text)}
                        className={`w-10 shrink-0 select-none pr-2 text-right text-[11px] ${
                          isCommentable
                            ? "cursor-pointer text-zinc-600 hover:text-cyan-300"
                            : "cursor-default text-zinc-600"
                        }`}
                      >
                        {line.oldNum ?? ""}
                      </button>
                      <button
                        type="button"
                        disabled={!isCommentable}
                        onClick={() => openCommentComposer(line.file, lineNum, side, line.text)}
                        className={`w-10 shrink-0 select-none pr-2 text-right text-[11px] ${
                          isCommentable
                            ? "cursor-pointer text-zinc-600 hover:text-cyan-300"
                            : "cursor-default text-zinc-600"
                        }`}
                      >
                        {line.newNum ?? ""}
                      </button>
                      <span className="w-4 shrink-0 select-none text-center opacity-70">
                        {line.kind === "add" ? "+" : line.kind === "del" ? "-" : " "}
                      </span>
                      <pre className="whitespace-pre">{line.text}</pre>
                    </div>

                    {slotComments.map((c) => (
                      <InlineReviewCommentCard
                        key={c.id}
                        comment={c}
                        onEdit={() => startEditComment(c)}
                        onDelete={() => deleteComment(c.id)}
                      />
                    ))}

                    {isDraftOpen && draftTarget && (
                      <InlineReviewComposer
                        target={draftTarget}
                        note={draftNote}
                        onChange={setDraftNote}
                        onSave={saveDraftComment}
                        onCancel={() => {
                          setDraftTarget(null);
                          setDraftNote("");
                        }}
                      />
                    )}
                  </div>
                );
              })}
            </div>
          ) : (
            <div className="min-w-[700px]">
              {splitRows.map((row, idx) => {
                if (row.kind !== "pair") {
                  return (
                    <div
                      key={idx}
                      className={`px-3 py-0.5 ${
                        row.kind === "hunk"
                          ? "bg-sky-950/50 text-sky-300"
                          : "bg-zinc-900/80 text-zinc-400 font-semibold"
                      }`}
                    >
                      {row.header}
                    </div>
                  );
                }

                const leftCanComment = Boolean(row.left?.file && row.left.oldNum !== undefined);
                const rightCanComment = Boolean(row.right?.file && row.right.newNum !== undefined);
                const leftComments =
                  leftCanComment && row.left?.file && row.left.oldNum !== undefined
                    ? commentsBySlot.get(commentSlotKey(row.left.file, "old", row.left.oldNum)) ?? []
                    : [];
                const rightComments =
                  rightCanComment && row.right?.file && row.right.newNum !== undefined
                    ? commentsBySlot.get(commentSlotKey(row.right.file, "new", row.right.newNum)) ?? []
                    : [];
                const rowComments = [...leftComments, ...rightComments];
                const isDraftOnLeft =
                  leftCanComment &&
                  draftTarget !== null &&
                  draftTarget.side === "old" &&
                  draftTarget.file === row.left?.file &&
                  draftTarget.line === row.left?.oldNum;
                const isDraftOnRight =
                  rightCanComment &&
                  draftTarget !== null &&
                  draftTarget.side === "new" &&
                  draftTarget.file === row.right?.file &&
                  draftTarget.line === row.right?.newNum;

                return (
                  <div key={idx}>
                    <div className="grid grid-cols-2 border-b border-zinc-900/40">
                      <div
                        className={`group flex border-r border-zinc-800/70 px-2 ${
                          row.left?.kind === "del" ? "bg-rose-950/45 text-rose-200" : "text-zinc-300"
                        }`}
                      >
                        <button
                          type="button"
                          disabled={!leftCanComment}
                          onClick={() =>
                            openCommentComposer(
                              row.left?.file,
                              row.left?.oldNum,
                              "old",
                              row.left?.text ?? ""
                            )
                          }
                          className={`w-10 shrink-0 select-none pr-2 text-right text-[11px] ${
                            leftCanComment
                              ? "cursor-pointer text-zinc-600 hover:text-cyan-300"
                              : "cursor-default text-zinc-600"
                          }`}
                          title={
                            leftCanComment
                              ? `Comment on old line ${row.left?.oldNum}`
                              : undefined
                          }
                        >
                          {row.left?.oldNum ?? ""}
                        </button>
                        <pre className="min-w-0 flex-1 overflow-x-hidden whitespace-pre-wrap break-all">
                          {row.left?.text ?? ""}
                        </pre>
                      </div>
                      <div
                        className={`group flex px-2 ${
                          row.right?.kind === "add"
                            ? "bg-emerald-950/45 text-emerald-200"
                            : "text-zinc-300"
                        }`}
                      >
                        <button
                          type="button"
                          disabled={!rightCanComment}
                          onClick={() =>
                            openCommentComposer(
                              row.right?.file,
                              row.right?.newNum,
                              "new",
                              row.right?.text ?? ""
                            )
                          }
                          className={`w-10 shrink-0 select-none pr-2 text-right text-[11px] ${
                            rightCanComment
                              ? "cursor-pointer text-zinc-600 hover:text-cyan-300"
                              : "cursor-default text-zinc-600"
                          }`}
                          title={
                            rightCanComment
                              ? `Comment on new line ${row.right?.newNum}`
                              : undefined
                          }
                        >
                          {row.right?.newNum ?? ""}
                        </button>
                        <pre className="min-w-0 flex-1 overflow-x-hidden whitespace-pre-wrap break-all">
                          {row.right?.text ?? ""}
                        </pre>
                      </div>
                    </div>

                    {rowComments.map((c) => (
                      <InlineReviewCommentCard
                        key={c.id}
                        comment={c}
                        onEdit={() => startEditComment(c)}
                        onDelete={() => deleteComment(c.id)}
                      />
                    ))}

                    {(isDraftOnLeft || isDraftOnRight) && draftTarget && (
                      <InlineReviewComposer
                        target={draftTarget}
                        note={draftNote}
                        onChange={setDraftNote}
                        onSave={saveDraftComment}
                        onCancel={() => {
                          setDraftTarget(null);
                          setDraftNote("");
                        }}
                      />
                    )}
                  </div>
                );
              })}
            </div>
          )}
        </div>
      </div>
    </div>
  );
}


function InlineReviewCommentCard({
  comment,
  onEdit,
  onDelete,
}: {
  comment: DiffReviewComment;
  onEdit: () => void;
  onDelete: () => void;
}) {
  return (
    <div className="my-1 mx-3 rounded-lg border border-cyan-500/35 bg-cyan-950/25 px-3 py-2 font-sans text-xs text-zinc-100">
      <div className="mb-1 flex items-center justify-between gap-2">
        <div className="flex items-center gap-1.5 text-[11px] text-cyan-300">
          <MessageSquarePlus className="h-3 w-3" />
          <span className="font-mono font-medium">
            {comment.file}:{comment.line}
          </span>
          <span className="rounded bg-cyan-500/15 px-1.5 py-0.2 text-[9.5px] uppercase tracking-wide text-cyan-200">
            {comment.side}
          </span>
        </div>
        <div className="flex items-center gap-1">
          <button
            type="button"
            onClick={onEdit}
            className="rounded p-1 text-zinc-400 hover:bg-zinc-800 hover:text-zinc-100"
            title="Edit comment"
          >
            <Pencil className="h-3 w-3" />
          </button>
          <button
            type="button"
            onClick={onDelete}
            className="rounded p-1 text-zinc-400 hover:bg-rose-950/60 hover:text-rose-300"
            title="Remove comment"
          >
            <Trash2 className="h-3 w-3" />
          </button>
        </div>
      </div>
      <p className="whitespace-pre-wrap break-words text-xs leading-relaxed text-zinc-100">
        {comment.note}
      </p>
    </div>
  );
}

function InlineReviewComposer({
  target,
  note,
  onChange,
  onSave,
  onCancel,
}: {
  target: CommentDraftTarget;
  note: string;
  onChange: (next: string) => void;
  onSave: () => void;
  onCancel: () => void;
}) {
  return (
    <div className="my-1.5 mx-3 rounded-lg border border-cyan-500/50 bg-zinc-900/95 p-2.5 font-sans shadow-lg">
      <div className="mb-1.5 flex items-center justify-between gap-2 text-[11px] text-cyan-300">
        <span className="font-mono">
          {target.editId ? "Edit comment" : "New comment"} · {target.file}:{target.line} (
          {target.side})
        </span>
        <button
          type="button"
          onClick={onCancel}
          className="rounded p-0.5 text-zinc-400 hover:bg-zinc-800 hover:text-zinc-200"
          title="Cancel (Esc)"
        >
          <X className="h-3.5 w-3.5" />
        </button>
      </div>
      <textarea
        autoFocus
        rows={2}
        value={note}
        onChange={(e) => onChange(e.target.value)}
        onKeyDown={(e) => {
          if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
            e.preventDefault();
            onSave();
          } else if (e.key === "Escape") {
            e.preventDefault();
            onCancel();
          }
        }}
        placeholder="Describe the change or fix you want the agent to make here… (Cmd/Ctrl+Enter to add)"
        className="w-full rounded-md border border-zinc-700 bg-zinc-950 px-2.5 py-1.5 text-xs text-zinc-100 placeholder-zinc-500 focus:border-cyan-500/70 focus:outline-none"
      />
      <div className="mt-2 flex items-center justify-between gap-2">
        <span className="text-[10.5px] text-zinc-500">
          Queued comments are bundled into a structured Markdown review prompt
        </span>
        <div className="flex items-center gap-1.5">
          <button
            type="button"
            onClick={onCancel}
            className="rounded-md border border-zinc-700 px-2.5 py-1 text-[11px] text-zinc-300 hover:bg-zinc-800"
          >
            Cancel
          </button>
          <button
            type="button"
            disabled={!note.trim()}
            onClick={onSave}
            className="rounded-md bg-cyan-500 px-3 py-1 text-[11px] font-semibold text-zinc-950 hover:bg-cyan-400 disabled:opacity-40"
          >
            {target.editId ? "Update Comment" : "Add Comment"}
          </button>
        </div>
      </div>
    </div>
  );
}
