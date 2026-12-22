import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  AlertTriangle,
  Bot,
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  Clock,
  Download,
  ExternalLink,
  FileCode2,
  FileDiff,
  Globe,
  Hash,
  Loader2,
  RefreshCw,
  Search,
  ShieldAlert,
  ShieldCheck,
  Terminal,
  XCircle,
} from "lucide-react";
import { api } from "../api";
import {
  isActiveStatus,
  type AgentKind,
  ApprovalOutcome,
  AuditQueryParams,
  FileChangeKind,
  JobAuditSummary,
  JobCommandRun,
  JobFileChange,
  JobStatus,
  PolicyAction,
} from "../types";
import { agentDisplayName, formatTimeShort, repoBasename } from "../utils/format";

type AuditSubTab = "commands" | "files" | "global";
type GlobalKind = "commands" | "files";

interface Props {
  jobId: string;
  jobStatus: JobStatus;
  lastSeq: number;
  onJumpToEvent?: (seq: number) => void;
  onOpenFile?: (path: string) => void;
}

function formatDurationMs(ms?: number | null): string {
  if (ms == null) return "—";
  if (ms < 1000) return `${ms}ms`;
  if (ms < 60_000) return `${(ms / 1000).toFixed(2)}s`;
  const mins = Math.floor(ms / 60_000);
  const secs = Math.floor((ms % 60_000) / 1000);
  return `${mins}m ${secs}s`;
}

function shortHash(hash?: string | null): string {
  if (!hash) return "—";
  return hash.slice(0, 12);
}

function ApprovalBadge({
  outcome,
  policyAction,
  policyRule,
}: {
  outcome: ApprovalOutcome;
  policyAction?: PolicyAction | null;
  policyRule?: string | null;
}) {
  if (outcome === "policy_denied" || policyAction === "deny") {
    return (
      <span
        className="inline-flex items-center gap-1 rounded border border-rose-700/70 bg-rose-950/60 px-1.5 py-0.5 text-[10px] font-medium text-rose-300"
        title={policyRule ? `Blocked by policy rule: ${policyRule}` : "Blocked by policy"}
      >
        <ShieldAlert className="h-3 w-3" />
        policy denied{policyRule ? ` · ${policyRule}` : ""}
      </span>
    );
  }
  if (outcome === "denied") {
    return (
      <span
        className="inline-flex items-center gap-1 rounded border border-rose-800/60 bg-rose-950/40 px-1.5 py-0.5 text-[10px] font-medium text-rose-300"
        title={policyRule ? `Policy rule: ${policyRule}` : "Denied by reviewer"}
      >
        <XCircle className="h-3 w-3" />
        denied
      </span>
    );
  }
  if (outcome === "approved") {
    return (
      <span
        className="inline-flex items-center gap-1 rounded border border-emerald-800/60 bg-emerald-950/40 px-1.5 py-0.5 text-[10px] font-medium text-emerald-300"
        title={policyRule ? `Approved under policy rule: ${policyRule}` : "Approved by reviewer"}
      >
        <CheckCircle2 className="h-3 w-3" />
        approved{policyRule ? ` · ${policyRule}` : ""}
      </span>
    );
  }
  if (policyAction === "require_approval" && policyRule) {
    return (
      <span className="inline-flex items-center gap-1 rounded border border-amber-700/60 bg-amber-950/40 px-1.5 py-0.5 text-[10px] font-medium text-amber-300">
        <ShieldAlert className="h-3 w-3" />
        {policyRule}
      </span>
    );
  }
  return (
    <span className="rounded border border-zinc-800 bg-zinc-900/70 px-1.5 py-0.5 text-[10px] text-zinc-500">
      auto
    </span>
  );
}

function ChangeKindBadge({ kind }: { kind: FileChangeKind }) {
  const styles: Record<FileChangeKind, string> = {
    created: "border-emerald-800/70 bg-emerald-950/50 text-emerald-300",
    modified: "border-amber-800/70 bg-amber-950/50 text-amber-300",
    deleted: "border-rose-800/70 bg-rose-950/50 text-rose-300",
    renamed: "border-sky-800/70 bg-sky-950/50 text-sky-300",
  };
  return (
    <span
      className={`rounded border px-1.5 py-0.5 font-mono text-[10px] font-semibold uppercase ${styles[kind]}`}
    >
      {kind}
    </span>
  );
}

function InlineUnifiedDiff({ diff }: { diff: string }) {
  const lines = diff.split("\n");
  return (
    <div className="max-h-80 overflow-auto rounded-md border border-zinc-800 bg-zinc-950 font-mono text-[11px] leading-relaxed">
      {lines.map((line, idx) => {
        let cls = "text-zinc-300";
        if (line.startsWith("+++") || line.startsWith("---")) {
          cls = "bg-zinc-900/80 text-zinc-400 font-semibold";
        } else if (line.startsWith("@@")) {
          cls = "bg-sky-950/40 text-sky-300";
        } else if (line.startsWith("+")) {
          cls = "bg-emerald-950/40 text-emerald-300";
        } else if (line.startsWith("-")) {
          cls = "bg-rose-950/40 text-rose-300";
        }
        return (
          <div key={idx} className={`whitespace-pre px-2.5 py-0.5 ${cls}`}>
            {line || " "}
          </div>
        );
      })}
    </div>
  );
}

function SubAgentToolLabel({ toolName }: { toolName: string }) {
  // Sub-agent and worker calls are recorded with `subagent:<tool>` / `worker:<tool>` prefixes.
  if (toolName.startsWith("subagent:")) {
    const bare = toolName.slice("subagent:".length);
    return (
      <span className="inline-flex shrink-0 items-center gap-1.5">
        <span className="inline-flex items-center gap-1 rounded border border-amber-700/60 bg-amber-950/60 px-1.5 py-0.5 text-[10px] font-semibold uppercase tracking-wide text-amber-300">
          <Bot className="h-2.5 w-2.5" />
          sub-agent
        </span>
        <span className="font-mono text-zinc-300">{bare}</span>
      </span>
    );
  }
  if (toolName.startsWith("worker:")) {
    const bare = toolName.slice("worker:".length);
    return (
      <span className="inline-flex shrink-0 items-center gap-1.5">
        <span className="inline-flex items-center gap-1 rounded border border-violet-700/60 bg-violet-950/60 px-1.5 py-0.5 text-[10px] font-semibold uppercase tracking-wide text-violet-300">
          <Bot className="h-2.5 w-2.5" />
          worker
        </span>
        <span className="font-mono text-zinc-300">{bare}</span>
      </span>
    );
  }
  if (toolName === "delegate_worker" || toolName === "spawn_subagent") {
    return (
      <span className="inline-flex shrink-0 items-center gap-1.5">
        <span className="inline-flex items-center gap-1 rounded border border-sky-700/60 bg-sky-950/60 px-1.5 py-0.5 text-[10px] font-semibold uppercase tracking-wide text-sky-300">
          <Bot className="h-2.5 w-2.5" />
          orchestrator
        </span>
        <span className="font-mono text-zinc-300">{toolName}</span>
      </span>
    );
  }
  return <span className="font-mono text-zinc-400">{toolName}</span>;
}

function FileSourceLabel({ source }: { source: string }) {
  if (source.startsWith("worker:")) {
    const bare = source.slice("worker:".length);
    return (
      <span className="inline-flex shrink-0 items-center gap-1.5">
        <span className="inline-flex items-center gap-1 rounded border border-violet-700/60 bg-violet-950/60 px-1.5 py-0.5 text-[10px] font-semibold uppercase tracking-wide text-violet-300">
          <Bot className="h-2.5 w-2.5" />
          worker
        </span>
        <span className="rounded bg-zinc-800/80 px-1.5 py-0.5 font-mono text-[10px] text-zinc-300">
          {bare}
        </span>
      </span>
    );
  }
  return (
    <span className="rounded bg-zinc-800/80 px-1.5 py-0.5 font-mono text-[10px] text-zinc-300">
      {source}
    </span>
  );
}

function CommandRow({
  cmd,
  showJobMeta = false,
  onJumpToEvent,
}: {
  cmd: JobCommandRun;
  showJobMeta?: boolean;
  onJumpToEvent?: (seq: number) => void;
}) {
  const [expanded, setExpanded] = useState(false);
  const isBlocked = cmd.approval_outcome === "policy_denied" || cmd.approval_outcome === "denied";
  const isOk = !isBlocked && cmd.exit_code === 0;
  const isErr = !isBlocked && cmd.exit_code != null && cmd.exit_code !== 0;

  return (
    <div className="rounded-lg border border-zinc-800/90 bg-zinc-900/50 transition hover:border-zinc-700/80">
      <div className="flex items-start gap-2 px-3 py-2">
        <button
          type="button"
          onClick={() => setExpanded((v) => !v)}
          className="mt-0.5 rounded p-0.5 text-zinc-500 hover:bg-zinc-800 hover:text-zinc-200"
          aria-label={expanded ? "Collapse command details" : "Expand command details"}
        >
          {expanded ? (
            <ChevronDown className="h-3.5 w-3.5" />
          ) : (
            <ChevronRight className="h-3.5 w-3.5" />
          )}
        </button>

        <div className="min-w-0 flex-1 space-y-1">
          <div className="flex flex-wrap items-center gap-2">
            <span
              className={`inline-flex items-center gap-1 rounded px-1.5 py-0.5 font-mono text-[10px] font-semibold ${
                isBlocked
                  ? "border border-rose-700/70 bg-rose-950/60 text-rose-300"
                  : isOk
                    ? "border border-emerald-800/70 bg-emerald-950/50 text-emerald-300"
                    : isErr
                      ? "border border-rose-800/70 bg-rose-950/50 text-rose-300"
                      : "border border-zinc-700 bg-zinc-800/70 text-zinc-300"
              }`}
            >
              {isBlocked
                ? "blocked"
                : cmd.exit_code != null
                  ? `exit ${cmd.exit_code}`
                  : "running"}
            </span>

            <code
              onClick={() => setExpanded((v) => !v)}
              className="min-w-0 flex-1 cursor-pointer truncate font-mono text-xs text-zinc-100"
              title={cmd.command}
            >
              {cmd.command}
            </code>

            <ApprovalBadge
              outcome={cmd.approval_outcome}
              policyAction={cmd.policy_action}
              policyRule={cmd.policy_rule}
            />
          </div>

          <div className="flex flex-wrap items-center gap-x-3 gap-y-1 text-[11px] text-zinc-500">
            <SubAgentToolLabel toolName={cmd.tool_name} />
            <span className="inline-flex items-center gap-1 font-mono">
              <Clock className="h-3 w-3" />
              {formatDurationMs(cmd.duration_ms)}
            </span>
            {cmd.turn != null && <span className="font-mono">T{cmd.turn}</span>}
            {cmd.actor_name && (
              <span className="rounded bg-zinc-800/80 px-1.5 py-0.5 text-[10px] text-zinc-300">
                by {cmd.actor_name}
              </span>
            )}
            <span className="font-mono">{formatTimeShort(cmd.started_at)}</span>
            <span className="font-mono text-zinc-600" title={`SHA-256 entry hash: ${cmd.entry_hash}`}>
              chain #{cmd.chain_seq} · {shortHash(cmd.entry_hash)}
            </span>

            {showJobMeta && (
              <span className="truncate text-amber-300/80">
                {cmd.job_title} · {agentDisplayName(cmd.agent)} · {repoBasename(cmd.repo_path)}
              </span>
            )}

            {cmd.event_seq != null && onJumpToEvent && !showJobMeta && (
              <button
                type="button"
                onClick={() => onJumpToEvent(cmd.event_seq!)}
                className="ml-auto inline-flex items-center gap-1 rounded border border-zinc-800 bg-zinc-950/80 px-1.5 py-0.5 font-mono text-[10px] text-amber-300 hover:border-amber-500/50 hover:bg-amber-500/10"
                title="Jump to this event in the Job Timeline"
              >
                <ExternalLink className="h-2.5 w-2.5" />
                #{cmd.event_seq}
              </button>
            )}
          </div>
        </div>
      </div>

      {expanded && (
        <div className="border-t border-zinc-800/80 bg-zinc-950/60 px-4 py-3 space-y-2.5 text-xs">
          <div className="grid grid-cols-1 gap-1.5 font-mono text-[11px] text-zinc-400 sm:grid-cols-2">
            <div>
              <span className="text-zinc-500">Working Dir: </span>
              <span className="text-zinc-300 break-all">{cmd.working_dir ?? "—"}</span>
            </div>
            <div>
              <span className="text-zinc-500">Entry Hash: </span>
              <span className="text-emerald-400/90 break-all">{cmd.entry_hash}</span>
            </div>
          </div>

          <div>
            <div className="mb-1 text-[10px] font-semibold uppercase tracking-wider text-zinc-500">
              Command
            </div>
            <pre className="max-h-32 overflow-auto rounded border border-zinc-800 bg-zinc-950 p-2 font-mono text-[11px] text-zinc-200 whitespace-pre-wrap break-all">
              {cmd.command}
            </pre>
          </div>

          {cmd.output_excerpt && (
            <div>
              <div className="mb-1 text-[10px] font-semibold uppercase tracking-wider text-zinc-500">
                Output Excerpt (secret-redacted)
              </div>
              <pre className="max-h-56 overflow-auto rounded border border-zinc-800 bg-zinc-950 p-2 font-mono text-[11px] text-zinc-300 whitespace-pre-wrap break-words">
                {cmd.output_excerpt}
              </pre>
            </div>
          )}
        </div>
      )}
    </div>
  );
}

function FileChangeRow({
  change,
  showJobMeta = false,
  onJumpToEvent,
  onOpenFile,
}: {
  change: JobFileChange;
  showJobMeta?: boolean;
  onJumpToEvent?: (seq: number) => void;
  onOpenFile?: (path: string) => void;
}) {
  const [expanded, setExpanded] = useState(false);

  return (
    <div className="rounded-lg border border-zinc-800/90 bg-zinc-900/50 transition hover:border-zinc-700/80">
      <div className="flex items-start gap-2 px-3 py-2">
        <button
          type="button"
          onClick={() => setExpanded((v) => !v)}
          className="mt-0.5 rounded p-0.5 text-zinc-500 hover:bg-zinc-800 hover:text-zinc-200"
          aria-label={expanded ? "Collapse diff details" : "Expand diff details"}
        >
          {expanded ? (
            <ChevronDown className="h-3.5 w-3.5" />
          ) : (
            <ChevronRight className="h-3.5 w-3.5" />
          )}
        </button>

        <div className="min-w-0 flex-1 space-y-1">
          <div className="flex flex-wrap items-center gap-2">
            <ChangeKindBadge kind={change.change_kind} />

            <code
              onClick={() => setExpanded((v) => !v)}
              className="min-w-0 flex-1 cursor-pointer truncate font-mono text-xs text-zinc-100"
              title={change.path}
            >
              {change.old_path ? `${change.old_path} → ${change.path}` : change.path}
            </code>

            {(change.added_lines > 0 || change.removed_lines > 0) && (
              <span className="inline-flex items-center gap-1.5 font-mono text-[11px]">
                <span className="text-emerald-400">+{change.added_lines}</span>
                <span className="text-rose-400">-{change.removed_lines}</span>
              </span>
            )}

            <ApprovalBadge
              outcome={change.approval_outcome}
              policyAction={change.policy_action}
              policyRule={change.policy_rule}
            />
          </div>

          <div className="flex flex-wrap items-center gap-x-3 gap-y-1 text-[11px] text-zinc-500">
            <FileSourceLabel source={change.source} />
            {change.turn != null && <span className="font-mono">T{change.turn}</span>}
            {change.actor_name && (
              <span className="rounded bg-zinc-800/80 px-1.5 py-0.5 text-[10px] text-zinc-300">
                by {change.actor_name}
              </span>
            )}
            <span className="font-mono">{formatTimeShort(change.created_at)}</span>
            {(change.before_sha256 || change.after_sha256) && (
              <span
                className="inline-flex items-center gap-1 font-mono text-[10px] text-zinc-500"
                title={`Before: ${change.before_sha256 ?? "none"}\nAfter: ${change.after_sha256 ?? "none"}`}
              >
                <Hash className="h-2.5 w-2.5" />
                {shortHash(change.before_sha256)} → {shortHash(change.after_sha256)}
              </span>
            )}

            {showJobMeta && (
              <span className="truncate text-amber-300/80">
                {change.job_title} · {agentDisplayName(change.agent)} · {repoBasename(change.repo_path)}
              </span>
            )}

            <div className="ml-auto flex items-center gap-1.5">
              {!showJobMeta && onOpenFile && change.change_kind !== "deleted" && (
                <button
                  type="button"
                  onClick={() => onOpenFile(change.path)}
                  className="inline-flex items-center gap-1 rounded border border-zinc-800 bg-zinc-950/80 px-1.5 py-0.5 text-[10px] text-zinc-300 hover:border-zinc-700 hover:text-zinc-100"
                  title="Open file in Code Explorer"
                >
                  <FileCode2 className="h-2.5 w-2.5" />
                  Code
                </button>
              )}
              {change.event_seq != null && onJumpToEvent && !showJobMeta && (
                <button
                  type="button"
                  onClick={() => onJumpToEvent(change.event_seq!)}
                  className="inline-flex items-center gap-1 rounded border border-zinc-800 bg-zinc-950/80 px-1.5 py-0.5 font-mono text-[10px] text-amber-300 hover:border-amber-500/50 hover:bg-amber-500/10"
                  title="Jump to this event in the Job Timeline"
                >
                  <ExternalLink className="h-2.5 w-2.5" />
                  #{change.event_seq}
                </button>
              )}
            </div>
          </div>
        </div>
      </div>

      {expanded && (
        <div className="border-t border-zinc-800/80 bg-zinc-950/60 px-4 py-3 space-y-2.5 text-xs">
          <div className="grid grid-cols-1 gap-1.5 font-mono text-[11px] text-zinc-400 sm:grid-cols-2">
            <div>
              <span className="text-zinc-500">Before SHA-256: </span>
              <span className="text-zinc-300 break-all">{change.before_sha256 ?? "(new file)"}</span>
            </div>
            <div>
              <span className="text-zinc-500">After SHA-256: </span>
              <span className="text-zinc-300 break-all">{change.after_sha256 ?? "(deleted)"}</span>
            </div>
            <div className="sm:col-span-2">
              <span className="text-zinc-500">Chain #{change.chain_seq} Hash: </span>
              <span className="text-emerald-400/90 break-all">{change.entry_hash}</span>
            </div>
          </div>

          {change.diff_patch ? (
            <div>
              <div className="mb-1 text-[10px] font-semibold uppercase tracking-wider text-zinc-500">
                Unified Diff Patch (secret-redacted)
              </div>
              <InlineUnifiedDiff diff={change.diff_patch} />
            </div>
          ) : (
            <p className="text-xs italic text-zinc-500">
              No inline diff hunks recorded for this mutation.
            </p>
          )}
        </div>
      )}
    </div>
  );
}

export function AuditTrailPane({
  jobId,
  jobStatus,
  lastSeq,
  onJumpToEvent,
  onOpenFile,
}: Props) {
  const [subTab, setSubTab] = useState<AuditSubTab>("commands");
  const [summary, setSummary] = useState<JobAuditSummary | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [exporting, setExporting] = useState<string | null>(null);

  // Per-job local filters
  const [cmdSearch, setCmdSearch] = useState("");
  const [cmdStatusFilter, setCmdStatusFilter] = useState<"all" | "ok" | "error" | "denied">("all");
  const [fileSearch, setFileSearch] = useState("");
  const [fileKindFilter, setFileKindFilter] = useState<"all" | FileChangeKind>("all");

  // Global cross-job ledger state
  const [globalKind, setGlobalKind] = useState<GlobalKind>("commands");
  const [globalRepo, setGlobalRepo] = useState("");
  const [globalAgent, setGlobalAgent] = useState<AgentKind | "">("");
  const [globalPattern, setGlobalPattern] = useState("");
  const [globalExitStatus, setGlobalExitStatus] = useState<"" | "ok" | "error" | "denied">("");
  const [globalCommands, setGlobalCommands] = useState<JobCommandRun[]>([]);
  const [globalFiles, setGlobalFiles] = useState<JobFileChange[]>([]);
  const [globalLoading, setGlobalLoading] = useState(false);
  const [globalError, setGlobalError] = useState<string | null>(null);

  const loadJobAudit = useCallback(async () => {
    setLoading(true);
    setError(null);
    try {
      const data = await api.jobAudit(jobId);
      setSummary(data);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to load audit trail");
    } finally {
      setLoading(false);
    }
  }, [jobId]);

  const buildGlobalParams = useCallback((): AuditQueryParams => {
    const params: AuditQueryParams = {
      repo: globalRepo.trim() || undefined,
      agent: globalAgent || undefined,
      limit: 200,
    };
    if (globalKind === "commands") {
      params.command = globalPattern.trim() || undefined;
      params.exit_status = globalExitStatus || undefined;
    } else {
      params.path_glob = globalPattern.trim() || undefined;
    }
    return params;
  }, [globalRepo, globalAgent, globalKind, globalPattern, globalExitStatus]);

  const loadGlobalLedger = useCallback(async () => {
    setGlobalLoading(true);
    setGlobalError(null);
    try {
      const params = buildGlobalParams();
      if (globalKind === "commands") {
        const list = await api.listAuditCommands(params);
        setGlobalCommands(list);
      } else {
        const list = await api.listAuditChanges(params);
        setGlobalFiles(list);
      }
    } catch (err) {
      setGlobalError(err instanceof Error ? err.message : "Failed to query global audit ledger");
    } finally {
      setGlobalLoading(false);
    }
  }, [buildGlobalParams, globalKind]);

  useEffect(() => {
    void loadJobAudit();
  }, [loadJobAudit, jobStatus]);

  // Soft refresh while active job emits new events (skip initial mount)
  const prevSeqRef = useRef(lastSeq);
  useEffect(() => {
    if (lastSeq === prevSeqRef.current) return;
    prevSeqRef.current = lastSeq;
    if (!isActiveStatus(jobStatus)) return;
    const timer = window.setTimeout(() => {
      void loadJobAudit();
    }, 600);
    return () => window.clearTimeout(timer);
  }, [lastSeq, jobStatus, loadJobAudit]);

  useEffect(() => {
    if (subTab === "global") {
      void loadGlobalLedger();
    }
  }, [subTab, loadGlobalLedger]);

  const filteredCommands = useMemo(() => {
    const list = summary?.commands ?? [];
    const q = cmdSearch.trim().toLowerCase();
    return list.filter((c) => {
      if (cmdStatusFilter === "ok" && (c.exit_code !== 0 || c.approval_outcome === "policy_denied")) {
        return false;
      }
      if (cmdStatusFilter === "error" && (c.exit_code == null || c.exit_code === 0)) {
        return false;
      }
      if (
        cmdStatusFilter === "denied" &&
        c.approval_outcome !== "denied" &&
        c.approval_outcome !== "policy_denied"
      ) {
        return false;
      }
      if (!q) return true;
      return (
        c.command.toLowerCase().includes(q) ||
        c.tool_name.toLowerCase().includes(q) ||
        (c.output_excerpt ?? "").toLowerCase().includes(q) ||
        (c.policy_rule ?? "").toLowerCase().includes(q)
      );
    });
  }, [summary, cmdSearch, cmdStatusFilter]);

  const filteredFiles = useMemo(() => {
    const list = summary?.file_changes ?? [];
    const q = fileSearch.trim().toLowerCase();
    return list.filter((f) => {
      if (fileKindFilter !== "all" && f.change_kind !== fileKindFilter) return false;
      if (!q) return true;
      return (
        f.path.toLowerCase().includes(q) ||
        f.source.toLowerCase().includes(q) ||
        (f.policy_rule ?? "").toLowerCase().includes(q)
      );
    });
  }, [summary, fileSearch, fileKindFilter]);

  const handleExport = async (fmt: "json" | "jsonl" | "csv") => {
    setExporting(fmt);
    try {
      if (subTab === "global") {
        await api.downloadGlobalAuditExport(fmt, buildGlobalParams());
      } else {
        await api.downloadJobAuditExport(jobId, fmt);
      }
    } catch (err) {
      setError(err instanceof Error ? err.message : "Export failed");
    } finally {
      setExporting(null);
    }
  };

  const chain = summary?.chain;

  return (
    <div className="flex min-h-0 min-w-0 flex-1 flex-col bg-zinc-950">
      {/* Audit Toolbar */}
      <div className="flex flex-wrap items-center justify-between gap-2 border-b border-zinc-800/80 bg-zinc-900/50 px-4 py-2">
        <div className="flex items-center gap-1">
          <button
            type="button"
            onClick={() => setSubTab("commands")}
            className={`inline-flex items-center gap-1.5 rounded-md px-2.5 py-1 text-xs font-medium transition ${
              subTab === "commands"
                ? "bg-zinc-800 text-amber-300"
                : "text-zinc-400 hover:bg-zinc-800/50 hover:text-zinc-200"
            }`}
          >
            <Terminal className="h-3.5 w-3.5" />
            Commands
            <span className="rounded-full bg-zinc-950/80 px-1.5 py-0.5 font-mono text-[10px] text-zinc-400">
              {summary?.commands.length ?? 0}
            </span>
          </button>

          <button
            type="button"
            onClick={() => setSubTab("files")}
            className={`inline-flex items-center gap-1.5 rounded-md px-2.5 py-1 text-xs font-medium transition ${
              subTab === "files"
                ? "bg-zinc-800 text-amber-300"
                : "text-zinc-400 hover:bg-zinc-800/50 hover:text-zinc-200"
            }`}
          >
            <FileDiff className="h-3.5 w-3.5" />
            Files Changed
            <span className="rounded-full bg-zinc-950/80 px-1.5 py-0.5 font-mono text-[10px] text-zinc-400">
              {summary?.file_changes.length ?? 0}
            </span>
          </button>

          <button
            type="button"
            onClick={() => setSubTab("global")}
            className={`inline-flex items-center gap-1.5 rounded-md px-2.5 py-1 text-xs font-medium transition ${
              subTab === "global"
                ? "bg-zinc-800 text-amber-300"
                : "text-zinc-400 hover:bg-zinc-800/50 hover:text-zinc-200"
            }`}
          >
            <Globe className="h-3.5 w-3.5" />
            Global Ledger
          </button>
        </div>

        <div className="flex flex-wrap items-center gap-2">
          {/* SHA-256 Chain Verification Pill */}
          {subTab !== "global" && chain && (
            <span
              className={`inline-flex items-center gap-1.5 rounded-full border px-2 py-0.5 font-mono text-[10px] font-medium ${
                chain.valid
                  ? "border-emerald-800/70 bg-emerald-950/50 text-emerald-300"
                  : "border-rose-700/80 bg-rose-950/60 text-rose-300"
              }`}
              title={
                chain.valid
                  ? `SHA-256 tamper-evident chain verified (${chain.total_entries} entries). Head: ${chain.head_hash ?? "genesis"}`
                  : `Chain integrity failure at seq #${chain.broken_at_seq}: ${chain.error}`
              }
            >
              {chain.valid ? (
                <ShieldCheck className="h-3 w-3 text-emerald-400" />
              ) : (
                <AlertTriangle className="h-3 w-3 text-rose-400" />
              )}
              {chain.valid
                ? `Verified · ${chain.total_entries}`
                : `Broken @ #${chain.broken_at_seq ?? "?"}`}
            </span>
          )}

          {/* Export Buttons */}
          <div className="inline-flex items-center rounded-md border border-zinc-800 bg-zinc-950/70 text-[10px]">
            {(["json", "jsonl", "csv"] as const).map((fmt, idx) => (
              <button
                key={fmt}
                type="button"
                disabled={exporting !== null}
                onClick={() => void handleExport(fmt)}
                className={`inline-flex items-center gap-1 px-2 py-1 font-mono uppercase text-zinc-300 hover:bg-zinc-800 hover:text-amber-300 disabled:opacity-50 ${
                  idx > 0 ? "border-l border-zinc-800" : ""
                }`}
                title={`Export ${subTab === "global" ? "filtered global ledger" : "job audit trail"} as ${fmt.toUpperCase()}`}
              >
                {idx === 0 && <Download className="h-3 w-3" />}
                {exporting === fmt ? "…" : fmt}
              </button>
            ))}
          </div>

          <button
            type="button"
            onClick={() => (subTab === "global" ? void loadGlobalLedger() : void loadJobAudit())}
            className="rounded-md border border-zinc-800 bg-zinc-950/70 p-1 text-zinc-400 hover:border-zinc-700 hover:text-zinc-200"
            title="Refresh audit trail"
          >
            <RefreshCw
              className={`h-3.5 w-3.5 ${loading || globalLoading ? "animate-spin" : ""}`}
            />
          </button>
        </div>
      </div>

      {/* Sub-tab Filters */}
      {subTab === "commands" && (
        <div className="flex flex-wrap items-center gap-2 border-b border-zinc-800/60 bg-zinc-900/25 px-4 py-2">
          <div className="relative flex-1 min-w-[180px] max-w-md">
            <Search className="pointer-events-none absolute left-2.5 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-zinc-500" />
            <input
              type="text"
              value={cmdSearch}
              onChange={(e) => setCmdSearch(e.target.value)}
              placeholder="Filter commands, tool names, output, or policy rules…"
              className="w-full rounded-md border border-zinc-800 bg-zinc-950 py-1 pl-8 pr-3 text-xs text-zinc-200 placeholder-zinc-500 focus:border-amber-500/60 focus:outline-none"
            />
          </div>
          <div className="flex items-center gap-1 text-[11px]">
            {(
              [
                ["all", "All"],
                ["ok", "Exit 0"],
                ["error", "Non-zero"],
                ["denied", "Denied"],
              ] as const
            ).map(([k, label]) => (
              <button
                key={k}
                type="button"
                onClick={() => setCmdStatusFilter(k)}
                className={`rounded-md border px-2 py-0.5 transition ${
                  cmdStatusFilter === k
                    ? "border-amber-500/50 bg-amber-500/15 text-amber-300"
                    : "border-zinc-800 bg-zinc-950/60 text-zinc-400 hover:text-zinc-200"
                }`}
              >
                {label}
              </button>
            ))}
          </div>
        </div>
      )}

      {subTab === "files" && (
        <div className="flex flex-wrap items-center gap-2 border-b border-zinc-800/60 bg-zinc-900/25 px-4 py-2">
          <div className="relative flex-1 min-w-[180px] max-w-md">
            <Search className="pointer-events-none absolute left-2.5 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-zinc-500" />
            <input
              type="text"
              value={fileSearch}
              onChange={(e) => setFileSearch(e.target.value)}
              placeholder="Filter file paths, tool source, or policy rule…"
              className="w-full rounded-md border border-zinc-800 bg-zinc-950 py-1 pl-8 pr-3 text-xs text-zinc-200 placeholder-zinc-500 focus:border-amber-500/60 focus:outline-none"
            />
          </div>
          <div className="flex items-center gap-1 text-[11px]">
            {(
              [
                ["all", "All"],
                ["created", "Created"],
                ["modified", "Modified"],
                ["deleted", "Deleted"],
                ["renamed", "Renamed"],
              ] as const
            ).map(([k, label]) => (
              <button
                key={k}
                type="button"
                onClick={() => setFileKindFilter(k)}
                className={`rounded-md border px-2 py-0.5 transition ${
                  fileKindFilter === k
                    ? "border-amber-500/50 bg-amber-500/15 text-amber-300"
                    : "border-zinc-800 bg-zinc-950/60 text-zinc-400 hover:text-zinc-200"
                }`}
              >
                {label}
              </button>
            ))}
          </div>
        </div>
      )}

      {subTab === "global" && (
        <div className="flex flex-wrap items-center gap-2 border-b border-zinc-800/60 bg-zinc-900/25 px-4 py-2 text-xs">
          <div className="inline-flex rounded-md border border-zinc-800 bg-zinc-950 p-0.5 text-[11px]">
            <button
              type="button"
              onClick={() => setGlobalKind("commands")}
              className={`rounded px-2 py-0.5 font-medium ${
                globalKind === "commands"
                  ? "bg-zinc-800 text-amber-300"
                  : "text-zinc-400 hover:text-zinc-200"
              }`}
            >
              Commands
            </button>
            <button
              type="button"
              onClick={() => setGlobalKind("files")}
              className={`rounded px-2 py-0.5 font-medium ${
                globalKind === "files"
                  ? "bg-zinc-800 text-amber-300"
                  : "text-zinc-400 hover:text-zinc-200"
              }`}
            >
              File Changes
            </button>
          </div>

          <input
            type="text"
            value={globalPattern}
            onChange={(e) => setGlobalPattern(e.target.value)}
            placeholder={
              globalKind === "commands"
                ? "Command substring (e.g. git push)…"
                : "Path glob (e.g. **/*.rs, .env*)…"
            }
            className="min-w-[160px] flex-1 rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1 text-xs text-zinc-200 placeholder-zinc-500 focus:border-amber-500/60 focus:outline-none"
          />

          <input
            type="text"
            value={globalRepo}
            onChange={(e) => setGlobalRepo(e.target.value)}
            placeholder="Repo filter…"
            className="w-36 rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1 text-xs text-zinc-200 placeholder-zinc-500 focus:border-amber-500/60 focus:outline-none"
          />

          <select
            value={globalAgent}
            onChange={(e) => setGlobalAgent(e.target.value as AgentKind | "")}
            className="rounded-md border border-zinc-800 bg-zinc-950 px-2 py-1 text-xs text-zinc-200 focus:border-amber-500/60 focus:outline-none"
          >
            <option value="">All agents</option>
            <option value="native">Native Rust</option>
            <option value="claude-code">Claude Code</option>
            <option value="opencode">OpenCode</option>
            <option value="pi">Pi</option>
            <option value="antigravity">Antigravity</option>
            <option value="acp">ACP</option>
            <option value="custom-shell">Custom Shell</option>
            <option value="plugin">Runtime Plugin</option>
          </select>

          {globalKind === "commands" && (
            <select
              value={globalExitStatus}
              onChange={(e) =>
                setGlobalExitStatus(e.target.value as "" | "ok" | "error" | "denied")
              }
              className="rounded-md border border-zinc-800 bg-zinc-950 px-2 py-1 text-xs text-zinc-200 focus:border-amber-500/60 focus:outline-none"
            >
              <option value="">Any outcome</option>
              <option value="ok">Exit 0</option>
              <option value="error">Non-zero</option>
              <option value="denied">Denied / Blocked</option>
            </select>
          )}
        </div>
      )}

      {/* Content List */}
      <div className="flex-1 overflow-y-auto p-4 space-y-2">
        {subTab !== "global" && error && (
          <div className="rounded-lg border border-rose-900/70 bg-rose-950/40 px-3 py-2 text-xs text-rose-300">
            {error}
          </div>
        )}

        {subTab === "global" && globalError && (
          <div className="rounded-lg border border-rose-900/70 bg-rose-950/40 px-3 py-2 text-xs text-rose-300">
            {globalError}
          </div>
        )}

        {subTab === "commands" &&
          (loading && !summary ? (
            <div className="flex items-center justify-center py-12 text-xs text-zinc-500 gap-2">
              <Loader2 className="h-4 w-4 animate-spin" />
              Loading command audit trail…
            </div>
          ) : filteredCommands.length === 0 ? (
            <div className="flex flex-col items-center justify-center py-14 text-center text-zinc-500">
              <Terminal className="mb-2 h-6 w-6 opacity-40" />
              <p className="text-sm text-zinc-400">No commands recorded for this job yet</p>
              <p className="mt-1 max-w-sm text-xs">
                Every shell command executed by Native tools, ACP sessions, CLI agents, or Custom
                Shell jobs is captured here with timing, exit codes, and SHA-256 hash chaining.
              </p>
            </div>
          ) : (
            filteredCommands.map((cmd) => (
              <CommandRow key={cmd.id} cmd={cmd} onJumpToEvent={onJumpToEvent} />
            ))
          ))}

        {subTab === "files" &&
          (loading && !summary ? (
            <div className="flex items-center justify-center py-12 text-xs text-zinc-500 gap-2">
              <Loader2 className="h-4 w-4 animate-spin" />
              Loading file change audit trail…
            </div>
          ) : filteredFiles.length === 0 ? (
            <div className="flex flex-col items-center justify-center py-14 text-center text-zinc-500">
              <FileDiff className="mb-2 h-6 w-6 opacity-40" />
              <p className="text-sm text-zinc-400">No file mutations recorded for this job yet</p>
              <p className="mt-1 max-w-sm text-xs">
                Direct agent file edits and post-run Git reconciliation diffs are captured here with
                before/after SHA-256 digests.
              </p>
            </div>
          ) : (
            filteredFiles.map((change) => (
              <FileChangeRow
                key={change.id}
                change={change}
                onJumpToEvent={onJumpToEvent}
                onOpenFile={onOpenFile}
              />
            ))
          ))}

        {subTab === "global" &&
          (globalLoading ? (
            <div className="flex items-center justify-center py-12 text-xs text-zinc-500 gap-2">
              <Loader2 className="h-4 w-4 animate-spin" />
              Querying cross-job audit ledger…
            </div>
          ) : globalKind === "commands" ? (
            globalCommands.length === 0 ? (
              <div className="flex flex-col items-center justify-center py-14 text-center text-zinc-500">
                <Globe className="mb-2 h-6 w-6 opacity-40" />
                <p className="text-sm text-zinc-400">No command audit entries match these filters</p>
              </div>
            ) : (
              globalCommands.map((cmd) => (
                <CommandRow key={cmd.id} cmd={cmd} showJobMeta />
              ))
            )
          ) : globalFiles.length === 0 ? (
            <div className="flex flex-col items-center justify-center py-14 text-center text-zinc-500">
              <Globe className="mb-2 h-6 w-6 opacity-40" />
              <p className="text-sm text-zinc-400">No file change entries match these filters</p>
            </div>
          ) : (
            globalFiles.map((change) => (
              <FileChangeRow key={change.id} change={change} showJobMeta />
            ))
          ))}
      </div>
    </div>
  );
}
