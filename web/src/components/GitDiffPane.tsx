import { useCallback, useEffect, useMemo, useState, type FormEvent } from "react";
import {
  CheckCircle2,
  Columns2,
  ExternalLink,
  GitBranch,
  GitCommitHorizontal,
  GitPullRequest,
  RefreshCw,
  Rows3,
  Upload,
} from "lucide-react";
import { api } from "../api";
import type { GitStatusResponse } from "../types";

interface Props {
  jobId: string;
  jobTitle?: string;
}

type DiffLayout = "unified" | "split";

interface DiffLine {
  kind: "meta" | "hunk" | "add" | "del" | "ctx";
  text: string;
  oldNum?: number;
  newNum?: number;
}

function isSafeHttpUrl(url: string | null): url is string {
  if (!url) return false;
  const lower = url.trim().toLowerCase();
  return lower.startsWith("https://") || lower.startsWith("http://");
}

function parseUnifiedDiff(raw: string): DiffLine[] {
  const lines = raw.split("\n");
  const out: DiffLine[] = [];
  let oldNum = 0;
  let newNum = 0;

  for (const line of lines) {
    if (
      line.startsWith("diff --git") ||
      line.startsWith("index ") ||
      line.startsWith("--- ") ||
      line.startsWith("+++ ") ||
      line.startsWith("new file") ||
      line.startsWith("deleted file")
    ) {
      out.push({ kind: "meta", text: line });
    } else if (line.startsWith("@@")) {
      const m = /@@ -(\d+)(?:,\d+)? \+(\d+)(?:,\d+)? @@/.exec(line);
      if (m) {
        oldNum = parseInt(m[1], 10);
        newNum = parseInt(m[2], 10);
      }
      out.push({ kind: "hunk", text: line });
    } else if (line.startsWith("+")) {
      out.push({ kind: "add", text: line.slice(1), newNum });
      newNum += 1;
    } else if (line.startsWith("-")) {
      out.push({ kind: "del", text: line.slice(1), oldNum });
      oldNum += 1;
    } else if (line.startsWith(" ")) {
      out.push({ kind: "ctx", text: line.slice(1), oldNum, newNum });
      oldNum += 1;
      newNum += 1;
    } else if (line.length > 0) {
      out.push({ kind: "meta", text: line });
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
    // Pair consecutive deletions with additions side-by-side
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

export function GitDiffPane({ jobId, jobTitle }: Props) {
  const [status, setStatus] = useState<GitStatusResponse | null>(null);
  const [selectedFile, setSelectedFile] = useState<string | null>(null);
  const [diffText, setDiffText] = useState("");
  const [layout, setLayout] = useState<DiffLayout>("unified");
  const [loading, setLoading] = useState(false);
  const [commitMsg, setCommitMsg] = useState("");
  const [busyAction, setBusyAction] = useState(false);
  const [notice, setNotice] = useState<string | null>(null);
  const [prUrl, setPrUrl] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  // Create PR inline panel
  const [prOpen, setPrOpen] = useState(false);
  const [prTitle, setPrTitle] = useState(jobTitle ?? "");
  const [prBody, setPrBody] = useState("");
  const [prBase, setPrBase] = useState("");
  const [prDraft, setPrDraft] = useState(false);

  const loadGit = useCallback(
    async (fileOverride?: string | null) => {
      setLoading(true);
      setError(null);
      try {
        const st = await api.gitStatus(jobId);
        setStatus(st);
        if (st.is_git_repo) {
          const target = fileOverride === undefined ? selectedFile : fileOverride;
          const d = await api.gitDiff(jobId, target ?? undefined);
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
    [jobId, selectedFile]
  );

  useEffect(() => {
    setSelectedFile(null);
    setNotice(null);
    setPrUrl(null);
    setPrOpen(false);
    setPrTitle(jobTitle ?? "");
    void loadGit(null);
  }, [jobId]); // eslint-disable-line react-hooks/exhaustive-deps

  const selectFile = (filePath: string | null) => {
    setSelectedFile(filePath);
    void loadGit(filePath);
  };

  const handleCommit = async (e: FormEvent) => {
    e.preventDefault();
    if (!commitMsg.trim()) return;
    setBusyAction(true);
    setError(null);
    setNotice(null);
    try {
      const res = await api.gitCommit(jobId, commitMsg.trim(), true);
      setCommitMsg("");
      setNotice(res.output || "Committed changes");
      await loadGit(null);
      setSelectedFile(null);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Git commit failed");
    } finally {
      setBusyAction(false);
    }
  };

  const handlePush = async () => {
    setBusyAction(true);
    setError(null);
    setNotice(null);
    try {
      const res = await api.gitPush(jobId);
      setNotice(res.output || "Pushed branch to origin");
    } catch (err) {
      setError(err instanceof Error ? err.message : "Git push failed");
    } finally {
      setBusyAction(false);
    }
  };

  const handleCreatePr = async (e: FormEvent) => {
    e.preventDefault();
    if (!prTitle.trim()) return;
    setBusyAction(true);
    setError(null);
    setNotice(null);
    setPrUrl(null);
    try {
      const res = await api.gitCreatePr(jobId, {
        title: prTitle.trim(),
        body: prBody.trim(),
        base: prBase.trim() || undefined,
        draft: prDraft,
      });
      setPrOpen(false);
      setPrUrl(isSafeHttpUrl(res.url) ? res.url : null);
      setNotice(res.url ? `Pull request created` : res.output || "Pull request created");
    } catch (err) {
      setError(err instanceof Error ? err.message : "PR creation failed");
    } finally {
      setBusyAction(false);
    }
  };

  const parsedLines = useMemo(() => parseUnifiedDiff(diffText), [diffText]);
  const splitRows = useMemo(
    () => (layout === "split" ? buildSplitRows(parsedLines) : []),
    [layout, parsedLines]
  );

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
      {/* Changed Files & Commit Sidebar */}
      <div className="flex h-56 sm:h-auto sm:w-72 shrink-0 flex-col border-b sm:border-b-0 sm:border-r border-zinc-800/80 bg-zinc-900/40">
        <div className="flex items-center justify-between border-b border-zinc-800/80 px-3 py-2">
          <div className="flex min-w-0 items-center gap-1.5">
            <GitBranch className="h-3.5 w-3.5 shrink-0 text-sky-400" />
            <span className="truncate font-mono text-xs text-zinc-200">
              {status?.branch ?? "git"}
            </span>
          </div>
          <div className="flex items-center gap-1">
            <button
              type="button"
              onClick={() => void handlePush()}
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
              title="Create GitHub Pull Request via gh CLI"
            >
              <GitPullRequest className="h-3 w-3" />
              PR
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
        </div>

        {/* Inline Create PR Form */}
        {prOpen && (
          <form
            onSubmit={handleCreatePr}
            className="border-b border-amber-500/30 bg-amber-950/15 p-2.5 space-y-2"
          >
            <div className="text-[11px] font-semibold uppercase tracking-wider text-amber-300">
              Create Pull Request (`gh`)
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

        {/* Commit Box */}
        <form onSubmit={handleCommit} className="border-b border-zinc-800/80 p-2.5 space-y-2">
          <input
            type="text"
            value={commitMsg}
            onChange={(e) => setCommitMsg(e.target.value)}
            placeholder="Commit message (stages all)…"
            className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 text-xs text-zinc-100 placeholder-zinc-500 focus:border-amber-500/60 focus:outline-none"
          />
          <button
            type="submit"
            disabled={busyAction || !commitMsg.trim() || status?.clean}
            className="flex w-full items-center justify-center gap-1.5 rounded-md bg-amber-500 py-1.5 text-xs font-semibold text-zinc-950 hover:bg-amber-400 disabled:opacity-40"
          >
            <GitCommitHorizontal className="h-3.5 w-3.5" />
            Stage All & Commit
          </button>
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

          {status?.files.map((f) => (
            <button
              key={f.path}
              type="button"
              onClick={() => selectFile(f.path)}
              className={`flex w-full items-center justify-between gap-2 rounded px-2.5 py-1.5 text-left text-xs ${
                selectedFile === f.path
                  ? "bg-amber-500/15 text-amber-200"
                  : "text-zinc-400 hover:bg-zinc-800/60 hover:text-zinc-200"
              }`}
            >
              <span className="truncate font-mono text-[11.5px]">{f.path}</span>
              <span
                className={`shrink-0 rounded px-1.5 py-0.5 font-mono text-[10px] font-semibold ${
                  f.status === "??" || f.status.includes("A")
                    ? "bg-emerald-950/80 text-emerald-300"
                    : f.status.includes("D")
                      ? "bg-rose-950/80 text-rose-300"
                      : "bg-amber-950/80 text-amber-300"
                }`}
              >
                {f.status}
              </span>
            </button>
          ))}

          {status?.clean && (
            <div className="flex items-center gap-1.5 px-2.5 py-4 text-xs text-emerald-400/80">
              <CheckCircle2 className="h-4 w-4" />
              Working tree clean
            </div>
          )}
        </div>
      </div>

      {/* Diff Viewer */}
      <div className="flex min-w-0 min-h-0 flex-1 flex-col">
        <div className="flex items-center justify-between gap-2 border-b border-zinc-800/80 bg-zinc-900/50 px-3 py-1.5">
          <span className="truncate font-mono text-xs text-zinc-300">
            {selectedFile ? `Diff: ${selectedFile}` : "Diff: All changes"}
          </span>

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

        {(notice || prUrl) && (
          <div className="flex flex-wrap items-center justify-between gap-2 border-b border-emerald-900/60 bg-emerald-950/40 px-3 py-1.5 font-mono text-xs text-emerald-200">
            <span>{notice}</span>
            {isSafeHttpUrl(prUrl) && (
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
              {parsedLines.map((line, idx) => (
                <div
                  key={idx}
                  className={`flex px-2 ${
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
                  <span className="w-10 shrink-0 select-none pr-2 text-right text-[11px] text-zinc-600">
                    {line.oldNum ?? ""}
                  </span>
                  <span className="w-10 shrink-0 select-none pr-2 text-right text-[11px] text-zinc-600">
                    {line.newNum ?? ""}
                  </span>
                  <span className="w-4 shrink-0 select-none text-center opacity-70">
                    {line.kind === "add" ? "+" : line.kind === "del" ? "-" : " "}
                  </span>
                  <pre className="whitespace-pre">{line.text}</pre>
                </div>
              ))}
            </div>
          ) : (
            <div className="min-w-[700px]">
              {splitRows.map((row, idx) =>
                row.kind !== "pair" ? (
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
                ) : (
                  <div key={idx} className="grid grid-cols-2 border-b border-zinc-900/40">
                    <div
                      className={`flex border-r border-zinc-800/70 px-2 ${
                        row.left?.kind === "del" ? "bg-rose-950/45 text-rose-200" : "text-zinc-300"
                      }`}
                    >
                      <span className="w-9 shrink-0 select-none pr-2 text-right text-[11px] text-zinc-600">
                        {row.left?.oldNum ?? ""}
                      </span>
                      <pre className="min-w-0 flex-1 overflow-x-hidden whitespace-pre-wrap break-all">
                        {row.left?.text ?? ""}
                      </pre>
                    </div>
                    <div
                      className={`flex px-2 ${
                        row.right?.kind === "add"
                          ? "bg-emerald-950/45 text-emerald-200"
                          : "text-zinc-300"
                      }`}
                    >
                      <span className="w-9 shrink-0 select-none pr-2 text-right text-[11px] text-zinc-600">
                        {row.right?.newNum ?? ""}
                      </span>
                      <pre className="min-w-0 flex-1 overflow-x-hidden whitespace-pre-wrap break-all">
                        {row.right?.text ?? ""}
                      </pre>
                    </div>
                  </div>
                )
              )}
            </div>
          )}
        </div>
      </div>
    </div>
  );
}
