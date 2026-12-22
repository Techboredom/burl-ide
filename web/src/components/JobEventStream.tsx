import { useEffect, useMemo, useRef, useState } from "react";
import {
  Activity,
  AlertTriangle,
  ArrowDown,
  Bot,
  Brain,
  Check,
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  Circle,
  Compass,
  Download,
  GitBranch,
  History,
  Info,
  ListChecks,
  Loader2,
  RotateCcw,
  Search,
  ShieldAlert,
  Sparkles,
  Terminal,
  User,
  Wrench,
  X,
  XCircle,
} from "lucide-react";
import { triggerBlobDownload } from "../api";
import type { StreamStatus } from "../hooks/useJobStream";
import type {
  Job,
  JobEvent,
  PlanEntry,
  RewindJobRequest,
  TurnCheckpointInfo,
} from "../types";
import { formatCost, formatTimeShort, formatTokens } from "../utils/format";
import { MarkdownContent } from "./MarkdownContent";

interface Props {
  job?: Job;
  events: JobEvent[];
  streamStatus: StreamStatus;
  lastSeq: number;
  isActive?: boolean;
  focusSeq?: { seq: number; nonce: number } | null;
  checkpoints?: TurnCheckpointInfo[];
  onResolveApproval?: (requestId: string, approved: boolean, note?: string) => Promise<void>;
  onRewindTurn?: (req: RewindJobRequest) => Promise<void>;
  onCreateJobFromText?: (text: string) => void;
}

interface ApprovalResolution {
  approved: boolean;
  note?: string;
}

type TimelineItem =
  | {
      type: "event";
      key: string;
      event: JobEvent;
    }
  | {
      type: "streamed_message";
      key: string;
      firstSeq: number;
      lastSeq: number;
      ts: string;
      role: string;
      messageId: string | null;
      text: string;
      isStreaming: boolean;
    };

function coalesceTimelineEvents(events: JobEvent[], isJobActive: boolean): TimelineItem[] {
  const items: TimelineItem[] = [];
  let activeDeltaIdx: number | null = null;

  const closeActiveDelta = () => {
    if (activeDeltaIdx !== null) {
      const prev = items[activeDeltaIdx];
      if (prev && prev.type === "streamed_message") {
        prev.isStreaming = false;
      }
      activeDeltaIdx = null;
    }
  };

  for (const ev of events) {
    const p = ev.payload;

    if (p.kind === "agent_message_delta") {
      const msgId = p.message_id ?? null;
      const active = activeDeltaIdx !== null ? items[activeDeltaIdx] : null;
      if (
        active &&
        active.type === "streamed_message" &&
        active.role === p.role &&
        active.messageId === msgId
      ) {
        active.text += p.delta;
        active.lastSeq = ev.seq;
        active.ts = ev.ts;
        continue;
      }

      closeActiveDelta();
      items.push({
        type: "streamed_message",
        key: `delta-${ev.seq}`,
        firstSeq: ev.seq,
        lastSeq: ev.seq,
        ts: ev.ts,
        role: p.role,
        messageId: msgId,
        text: p.delta,
        isStreaming: true,
      });
      activeDeltaIdx = items.length - 1;
      continue;
    }

    if (p.kind === "agent_message") {
      const active = activeDeltaIdx !== null ? items[activeDeltaIdx] : null;
      if (
        active &&
        active.type === "streamed_message" &&
        p.role !== "user" &&
        (p.role === active.role || p.role === "result")
      ) {
        const normDelta = active.text.trim();
        const normFinal = p.text.trim();
        if (
          normDelta.length > 0 &&
          (normFinal === normDelta ||
            normFinal.startsWith(normDelta) ||
            normDelta.startsWith(normFinal))
        ) {
          // Replace the open streaming bubble in-place with the finalized message,
          // preserving its React key to avoid visual flicker or duplicate bubbles.
          items[activeDeltaIdx!] = {
            type: "event",
            key: active.key,
            event: ev,
          };
          activeDeltaIdx = null;
          continue;
        }
      }

      closeActiveDelta();
      items.push({
        type: "event",
        key: `ev-${ev.seq}`,
        event: ev,
      });
      continue;
    }

    // Usage telemetry and thinking blocks can arrive between streamed deltas or right
    // before a finalized `result` message; keep `activeDeltaIdx` eligible for
    // coalescing/deduplication while still showing the interleaved row.
    if (p.kind === "usage_updated" || p.kind === "thinking") {
      items.push({
        type: "event",
        key: `ev-${ev.seq}`,
        event: ev,
      });
      continue;
    }

    closeActiveDelta();
    items.push({
      type: "event",
      key: `ev-${ev.seq}`,
      event: ev,
    });
  }

  if (activeDeltaIdx !== null) {
    const tail = items[activeDeltaIdx];
    if (tail && tail.type === "streamed_message") {
      tail.isStreaming = isJobActive;
    }
  }

  return items;
}

const DEFAULT_WINDOW_SIZE = 300;

function buildMarkdownTranscript(job: Job | undefined, items: TimelineItem[]): string {
  const lines: string[] = [];
  lines.push(`# ${job ? job.title : "Burl Job Transcript"}`);
  lines.push("");
  if (job) {
    lines.push(`- **Job ID:** \`${job.id}\``);
    lines.push(`- **Agent:** \`${job.agent}\`${job.model ? ` (\`${job.model}\`)` : ""}`);
    lines.push(`- **Status:** \`${job.status}\``);
    lines.push(`- **Repository:** \`${job.repo_path}\``);
    if (job.worktree_branch) lines.push(`- **Branch:** \`${job.worktree_branch}\``);
    lines.push(`- **Created:** ${job.created_at}`);
    lines.push("");
    lines.push("## Prompt");
    lines.push("");
    lines.push(job.prompt);
    lines.push("");
  }
  lines.push("## Timeline");
  lines.push("");
  for (const item of items) {
    if (item.type === "streamed_message") {
      lines.push(`### ${item.role} (#${item.firstSeq}–${item.lastSeq})`);
      lines.push("");
      lines.push(item.text);
      lines.push("");
      continue;
    }
    const ev = item.event;
    const p = ev.payload;
    switch (p.kind) {
      case "agent_message":
        lines.push(`### ${p.role} (#${ev.seq})`);
        lines.push("");
        lines.push(p.text);
        lines.push("");
        break;
      case "thinking":
        lines.push(`> **Thinking (#${ev.seq}):** ${p.text.replace(/\n/g, "\n> ")}`);
        lines.push("");
        break;
      case "tool_call_started":
        lines.push(`- **Tool Call** \`${p.tool}\`${p.subagent ? " [sub-agent]" : ""} (#${ev.seq}): \`${JSON.stringify(p.input)}\``);
        break;
      case "tool_call_finished":
        lines.push(
          `- **Tool Result** \`${p.tool ?? "tool"}\`${p.subagent ? " [sub-agent]" : ""} (${p.is_error ? "error" : "ok"}, #${ev.seq}):`
        );
        if (p.output) {
          lines.push("");
          lines.push("```text");
          lines.push(p.output);
          lines.push("```");
        }
        break;
      case "status_changed":
        lines.push(`- **Status:** \`${p.to}\`${p.message ? ` — ${p.message}` : ""}`);
        break;
      case "steering_injected":
        lines.push(`- **Steering:** ${p.message}`);
        break;
      case "approval_requested":
        lines.push(`- **Approval Requested** (\`${p.tool}\`): ${p.title}`);
        break;
      case "approval_resolved":
        lines.push(`- **Approval ${p.approved ? "Approved" : "Denied"}**${p.note ? `: ${p.note}` : ""}`);
        break;
      case "system_notice":
        lines.push(`- **Notice [${p.level}]:** ${p.message}`);
        break;
      case "raw_output":
        lines.push(`    [${p.stream}] ${p.text}`);
        break;
      default:
        break;
    }
  }
  return lines.join("\n");
}

export function JobEventStream({
  job,
  events,
  streamStatus,
  lastSeq,
  isActive = false,
  focusSeq = null,
  checkpoints = [],
  onResolveApproval,
  onRewindTurn,
  onCreateJobFromText,
}: Props) {
  const [query, setQuery] = useState("");
  const [hideRaw, setHideRaw] = useState(false);
  const [autoScroll, setAutoScroll] = useState(true);
  const [visibleLimit, setVisibleLimit] = useState(DEFAULT_WINDOW_SIZE);
  const [highlightedSeq, setHighlightedSeq] = useState<number | null>(null);
  const scrollRef = useRef<HTMLDivElement | null>(null);

  // Phase 14B: Turn Checkpoint Time-Travel Rewind state
  const [selectedRewindTurn, setSelectedRewindTurn] = useState<number | null>(null);
  const [rewindRestoreWorkspace, setRewindRestoreWorkspace] = useState(true);
  const [rewindPrompt, setRewindPrompt] = useState("");
  const [rewinding, setRewinding] = useState(false);
  const [rewindError, setRewindError] = useState<string | null>(null);

  useEffect(() => {
    setVisibleLimit(DEFAULT_WINDOW_SIZE);
    setSelectedRewindTurn(null);
    setRewindPrompt("");
    setRewindError(null);
  }, [job?.id]);

  const checkpointsByTurn = useMemo(() => {
    const map = new Map<number, TurnCheckpointInfo>();
    for (const cp of checkpoints) {
      map.set(cp.turn, cp);
    }
    return map;
  }, [checkpoints]);

  const selectedCheckpoint =
    selectedRewindTurn !== null ? checkpointsByTurn.get(selectedRewindTurn) ?? null : null;

  const openRewindTurn = (turn: number) => {
    const cp = checkpointsByTurn.get(turn);
    if (!cp) return;
    setSelectedRewindTurn(turn);
    setRewindRestoreWorkspace(Boolean(cp.git_tree_sha));
    setRewindPrompt("");
    setRewindError(null);
  };

  const handleConfirmRewind = async () => {
    if (!onRewindTurn || selectedRewindTurn === null || !selectedCheckpoint) return;
    setRewinding(true);
    setRewindError(null);
    try {
      await onRewindTurn({
        turn: selectedRewindTurn,
        restore_workspace: Boolean(selectedCheckpoint.git_tree_sha) && rewindRestoreWorkspace,
        prompt: rewindPrompt.trim() || null,
      });
      setSelectedRewindTurn(null);
      setRewindPrompt("");
    } catch (err) {
      setRewindError(err instanceof Error ? err.message : "Failed to rewind turn checkpoint");
    } finally {
      setRewinding(false);
    }
  };

  const resolvedApprovals = useMemo(() => {
    const map = new Map<string, ApprovalResolution>();
    for (const ev of events) {
      if (ev.payload.kind === "approval_resolved") {
        map.set(ev.payload.request_id, {
          approved: ev.payload.approved,
          note: ev.payload.note,
        });
      }
    }
    return map;
  }, [events]);

  const timelineItems = useMemo(
    () => coalesceTimelineEvents(events, isActive),
    [events, isActive]
  );

  const filteredItems = useMemo(() => {
    const q = query.trim().toLowerCase();
    return timelineItems.filter((item) => {
      if (item.type === "streamed_message") {
        if (!q) return true;
        return item.text.toLowerCase().includes(q) || item.role.toLowerCase().includes(q);
      }

      const p = item.event.payload;
      if (hideRaw && p.kind === "raw_output") return false;
      if (!q) return true;
      switch (p.kind) {
        case "raw_output":
          return p.text.toLowerCase().includes(q);
        case "agent_message":
          return p.text.toLowerCase().includes(q) || p.role.toLowerCase().includes(q);
        case "thinking":
          return p.text.toLowerCase().includes(q);
        case "plan_updated":
          return p.entries.some((e) => e.content.toLowerCase().includes(q));
        case "tool_call_started":
          return (
            p.tool.toLowerCase().includes(q) ||
            JSON.stringify(p.input).toLowerCase().includes(q) ||
            (p.subagent ?? "").toLowerCase().includes(q) ||
            (p.subagent != null && (q === "sub-agent" || q === "subagent"))
          );
        case "tool_call_finished":
          return (
            (p.tool ?? "").toLowerCase().includes(q) ||
            (p.output ?? "").toLowerCase().includes(q) ||
            (p.subagent ?? "").toLowerCase().includes(q) ||
            (p.subagent != null && (q === "sub-agent" || q === "subagent"))
          );
        case "approval_requested":
          return (
            p.title.toLowerCase().includes(q) ||
            p.tool.toLowerCase().includes(q) ||
            JSON.stringify(p.input).toLowerCase().includes(q) ||
            "approval".includes(q)
          );
        case "approval_resolved":
          return (
            (p.approved ? "approved" : "denied").includes(q) ||
            (p.note ?? "").toLowerCase().includes(q)
          );
        case "steering_injected":
          return p.message.toLowerCase().includes(q) || "steering".includes(q);
        case "usage_updated":
          return `turn ${p.turn}`.includes(q) || "tokens".includes(q);
        case "status_changed":
          return (
            p.to.toLowerCase().includes(q) ||
            (p.message ?? "").toLowerCase().includes(q)
          );
        case "system_notice":
          return p.message.toLowerCase().includes(q);
        default:
          return false;
      }
    });
  }, [timelineItems, query, hideRaw]);

  const hiddenCount = Math.max(0, filteredItems.length - visibleLimit);
  const visibleItems = useMemo(
    () => (hiddenCount > 0 ? filteredItems.slice(hiddenCount) : filteredItems),
    [filteredItems, hiddenCount]
  );

  const exportSlug = job ? `burl-${job.id.slice(0, 8)}` : "burl-transcript";

  const handleExportMarkdown = () => {
    const md = buildMarkdownTranscript(job, timelineItems);
    triggerBlobDownload(new Blob([md], { type: "text/markdown;charset=utf-8" }), `${exportSlug}.md`);
  };

  const handleExportJson = () => {
    const payload = JSON.stringify({ job: job ?? null, events }, null, 2);
    triggerBlobDownload(
      new Blob([payload], { type: "application/json;charset=utf-8" }),
      `${exportSlug}.json`
    );
  };

  useEffect(() => {
    if (!focusSeq) return;
    const targetSeq = focusSeq.seq;
    // Clear filters and expand window so the target event is guaranteed to be rendered
    setQuery("");
    setHideRaw(false);
    setAutoScroll(false);
    setVisibleLimit((prev) => Math.max(prev, timelineItems.length));
    setHighlightedSeq(targetSeq);

    const frame = window.requestAnimationFrame(() => {
      const container = scrollRef.current;
      if (!container) return;
      const target = container.querySelector<HTMLElement>(`[data-event-seq="${targetSeq}"]`);
      if (target) {
        target.scrollIntoView({ behavior: "smooth", block: "center" });
      }
    });
    const clearTimer = window.setTimeout(() => {
      setHighlightedSeq((cur) => (cur === targetSeq ? null : cur));
    }, 2400);
    return () => {
      window.cancelAnimationFrame(frame);
      window.clearTimeout(clearTimer);
    };
  }, [focusSeq, timelineItems.length]);

  useEffect(() => {
    if (!autoScroll) return;
    const el = scrollRef.current;
    if (el) {
      el.scrollTop = el.scrollHeight;
    }
  }, [filteredItems.length, events.length, lastSeq, autoScroll]);

  const handleScroll = () => {
    const el = scrollRef.current;
    if (!el) return;
    const distanceFromBottom = el.scrollHeight - el.scrollTop - el.clientHeight;
    setAutoScroll(distanceFromBottom < 48);
  };

  const jumpToBottom = () => {
    const el = scrollRef.current;
    if (el) {
      el.scrollTop = el.scrollHeight;
      setAutoScroll(true);
    }
  };

  return (
    <div className="flex min-h-0 min-w-0 flex-1 flex-col bg-zinc-950">
      {/* Stream toolbar */}
      <div className="flex flex-wrap items-center justify-between gap-2 border-b border-zinc-800/80 bg-zinc-900/50 px-4 py-2">
        <div className="flex flex-1 items-center gap-2 min-w-[200px]">
          <div className="relative flex-1 max-w-md">
            <Search className="pointer-events-none absolute left-2.5 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-zinc-500" />
            <input
              type="text"
              value={query}
              onChange={(e) => setQuery(e.target.value)}
              placeholder="Filter logs, thoughts, tools & approvals…"
              className="w-full rounded-md border border-zinc-800 bg-zinc-950/80 py-1 pl-8 pr-3 text-xs text-zinc-200 placeholder-zinc-500 focus:border-amber-500/60 focus:outline-none"
            />
          </div>

          <button
            type="button"
            onClick={() => setHideRaw((v) => !v)}
            className={`rounded-md border px-2 py-1 text-[11px] font-medium transition ${
              hideRaw
                ? "border-amber-500/60 bg-amber-500/15 text-amber-300"
                : "border-zinc-800 bg-zinc-950/60 text-zinc-400 hover:text-zinc-200"
            }`}
            title="Hide raw stdout/stderr lines to focus on structured agent timeline"
          >
            Structured only
          </button>
        </div>

        <div className="flex items-center gap-2 text-xs text-zinc-400">
          <span className="font-mono text-[11px] text-zinc-500">
            {filteredItems.length} events · seq #{lastSeq}
          </span>
          {events.length > 0 && (
            <div className="inline-flex items-center rounded-md border border-zinc-800 bg-zinc-950/70 text-[10px]">
              <button
                type="button"
                onClick={handleExportMarkdown}
                className="inline-flex items-center gap-1 px-2 py-0.5 text-zinc-300 hover:bg-zinc-800 hover:text-amber-300"
                title="Download Markdown transcript"
              >
                <Download className="h-3 w-3" />
                MD
              </button>
              <button
                type="button"
                onClick={handleExportJson}
                className="border-l border-zinc-800 px-2 py-0.5 text-zinc-300 hover:bg-zinc-800 hover:text-amber-300"
                title="Download raw JSON event log"
              >
                JSON
              </button>
            </div>
          )}
          <StreamPill status={streamStatus} />
        </div>
      </div>

      {/* Phase 14B: Turn Checkpoints Time-Travel Bar */}
      {checkpoints.length > 0 && (
        <div className="border-b border-zinc-800/80 bg-zinc-900/40 px-4 py-2 font-sans">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <div className="flex min-w-0 flex-1 items-center gap-2 overflow-x-auto">
              <span className="inline-flex shrink-0 items-center gap-1.5 text-[11px] font-semibold uppercase tracking-wider text-amber-300/90">
                <History className="h-3.5 w-3.5" />
                Checkpoints ({checkpoints.length})
              </span>
              <div className="flex items-center gap-1.5">
                {checkpoints.map((cp) => {
                  const isSelected = selectedRewindTurn === cp.turn;
                  const canRewind = !isActive && Boolean(onRewindTurn);
                  return (
                    <button
                      key={cp.turn}
                      type="button"
                      disabled={!canRewind}
                      onClick={() =>
                        isSelected ? setSelectedRewindTurn(null) : openRewindTurn(cp.turn)
                      }
                      className={`inline-flex shrink-0 items-center gap-1.5 rounded-md border px-2 py-0.5 font-mono text-[11px] transition ${
                        isSelected
                          ? "border-amber-400 bg-amber-500/20 text-amber-200"
                          : canRewind
                            ? "border-zinc-700/90 bg-zinc-950/75 text-zinc-300 hover:border-amber-500/60 hover:text-amber-200"
                            : "cursor-not-allowed border-zinc-800/80 bg-zinc-950/40 text-zinc-500"
                      }`}
                      title={
                        canRewind
                          ? `Rewind to Turn ${cp.turn}${cp.git_tree_sha ? ` (git snapshot ${cp.git_tree_sha.slice(0, 8)})` : ""}${cp.summary ? ` — ${cp.summary}` : ""}`
                          : "Stop or wait for the active job to finish before rewinding"
                      }
                    >
                      <span>T{cp.turn}</span>
                      {cp.git_tree_sha && (
                        <span className="text-[10px] text-emerald-400/85">
                          {cp.git_tree_sha.slice(0, 7)}
                        </span>
                      )}
                    </button>
                  );
                })}
              </div>
            </div>
            {isActive && (
              <span className="shrink-0 text-[10.5px] text-zinc-500">
                Rewind available once run finishes
              </span>
            )}
          </div>

          {selectedCheckpoint && !isActive && onRewindTurn && (
            <div className="mt-2.5 rounded-lg border border-amber-500/45 bg-zinc-950/90 p-3 space-y-2.5">
              <div className="flex flex-wrap items-start justify-between gap-2">
                <div className="space-y-0.5">
                  <div className="flex flex-wrap items-center gap-2 text-xs font-semibold text-amber-200">
                    <RotateCcw className="h-3.5 w-3.5 text-amber-400" />
                    <span>Rewind to Turn {selectedCheckpoint.turn}</span>
                    {selectedCheckpoint.git_tree_sha && (
                      <span className="inline-flex items-center gap-1 rounded bg-emerald-950/70 px-1.5 py-0.5 font-mono text-[10px] font-normal text-emerald-300 border border-emerald-800/50">
                        <GitBranch className="h-2.5 w-2.5" />
                        tree {selectedCheckpoint.git_tree_sha.slice(0, 8)}
                      </span>
                    )}
                    <span className="font-mono text-[10.5px] font-normal text-zinc-400">
                      in {formatTokens(selectedCheckpoint.input_tokens)} / out{" "}
                      {formatTokens(selectedCheckpoint.output_tokens)}
                      {formatCost(selectedCheckpoint.estimated_cost_usd)
                        ? ` · ${formatCost(selectedCheckpoint.estimated_cost_usd)}`
                        : ""}
                    </span>
                  </div>
                  {selectedCheckpoint.summary && (
                    <p className="text-[11.5px] text-zinc-400 line-clamp-2">
                      {selectedCheckpoint.summary}
                    </p>
                  )}
                </div>
                <button
                  type="button"
                  onClick={() => setSelectedRewindTurn(null)}
                  className="rounded p-0.5 text-zinc-500 hover:bg-zinc-800 hover:text-zinc-200"
                  title="Close rewind panel"
                >
                  <X className="h-3.5 w-3.5" />
                </button>
              </div>

              <div className="flex flex-wrap items-center justify-between gap-3">
                <label className="inline-flex cursor-pointer items-center gap-2 text-xs text-zinc-200">
                  <input
                    type="checkbox"
                    checked={Boolean(selectedCheckpoint.git_tree_sha) && rewindRestoreWorkspace}
                    disabled={!selectedCheckpoint.git_tree_sha || rewinding}
                    onChange={(e) => setRewindRestoreWorkspace(e.target.checked)}
                    className="accent-amber-500"
                  />
                  <span>
                    {selectedCheckpoint.git_tree_sha
                      ? `Restore workspace files to Turn ${selectedCheckpoint.turn} git snapshot`
                      : "No git snapshot captured for this turn (conversation state only)"}
                  </span>
                </label>
                {checkpoints.some((c) => c.turn > selectedCheckpoint.turn) && (
                  <span className="text-[11px] text-amber-400/85">
                    Later turn checkpoints (&gt; T{selectedCheckpoint.turn}) will be pruned
                  </span>
                )}
              </div>

              <div className="flex flex-wrap items-center gap-2">
                <input
                  type="text"
                  value={rewindPrompt}
                  disabled={rewinding}
                  onChange={(e) => setRewindPrompt(e.target.value)}
                  onKeyDown={(e) => {
                    if (e.key === "Enter") {
                      e.preventDefault();
                      void handleConfirmRewind();
                    } else if (e.key === "Escape") {
                      e.preventDefault();
                      setSelectedRewindTurn(null);
                    }
                  }}
                  placeholder="Optional: branch immediately with a new instruction (leave blank to rewind & inspect)…"
                  className="min-w-[220px] flex-1 rounded-md border border-zinc-800 bg-zinc-900 px-2.5 py-1.5 text-xs text-zinc-100 placeholder-zinc-500 focus:border-amber-500/70 focus:outline-none"
                />
                <button
                  type="button"
                  disabled={rewinding}
                  onClick={() => setSelectedRewindTurn(null)}
                  className="rounded-md border border-zinc-700 px-2.5 py-1.5 text-xs text-zinc-300 hover:bg-zinc-800 disabled:opacity-50"
                >
                  Cancel
                </button>
                <button
                  type="button"
                  disabled={rewinding}
                  onClick={() => void handleConfirmRewind()}
                  className="inline-flex items-center gap-1.5 rounded-md bg-amber-500 px-3 py-1.5 text-xs font-semibold text-zinc-950 hover:bg-amber-400 disabled:opacity-50"
                >
                  <RotateCcw className="h-3.5 w-3.5" />
                  {rewinding
                    ? "Rewinding…"
                    : rewindPrompt.trim()
                      ? `Rewind & Branch from T${selectedCheckpoint.turn}`
                      : `Rewind to T${selectedCheckpoint.turn}`}
                </button>
              </div>

              {rewindError && <p className="text-xs text-rose-400">{rewindError}</p>}
            </div>
          )}
        </div>
      )}

      {/* Scrollable timeline */}
      <div className="relative min-h-0 flex-1">
        <div
          ref={scrollRef}
          onScroll={handleScroll}
          className="h-full overflow-y-auto px-4 py-3 space-y-1.5 font-mono text-[12.5px] leading-relaxed"
        >
          {filteredItems.length === 0 ? (
            <div className="flex h-full flex-col items-center justify-center gap-2 text-zinc-500">
              <Terminal className="h-6 w-6 opacity-50" />
              <p className="font-sans text-sm">
                {events.length === 0 ? "Waiting for job output…" : "No events match your filter."}
              </p>
            </div>
          ) : (
            <>
              {hiddenCount > 0 && (
                <div className="mb-2 flex flex-wrap items-center justify-between gap-2 rounded-lg border border-zinc-800 bg-zinc-900/80 px-3 py-2 font-sans text-xs text-zinc-400">
                  <span>
                    Showing latest <strong className="text-zinc-200">{visibleItems.length}</strong>{" "}
                    of <strong className="text-zinc-200">{filteredItems.length}</strong> timeline
                    items ({hiddenCount} earlier hidden for performance)
                  </span>
                  <div className="flex items-center gap-1.5">
                    <button
                      type="button"
                      onClick={() => setVisibleLimit((v) => v + DEFAULT_WINDOW_SIZE)}
                      className="rounded border border-zinc-700 bg-zinc-800 px-2 py-0.5 text-[11px] font-medium text-zinc-200 hover:bg-zinc-700"
                    >
                      Load {Math.min(DEFAULT_WINDOW_SIZE, hiddenCount)} earlier
                    </button>
                    <button
                      type="button"
                      onClick={() => setVisibleLimit(filteredItems.length)}
                      className="rounded border border-zinc-800 px-2 py-0.5 text-[11px] text-zinc-400 hover:border-zinc-700 hover:text-zinc-200"
                    >
                      Show all
                    </button>
                  </div>
                </div>
              )}
              {visibleItems.map((item) => {
                const itemSeq = item.type === "streamed_message" ? item.firstSeq : item.event.seq;
                const isHighlighted =
                  highlightedSeq !== null &&
                  (item.type === "streamed_message"
                    ? highlightedSeq >= item.firstSeq && highlightedSeq <= item.lastSeq
                    : item.event.seq === highlightedSeq);
                return (
                  <div
                    key={item.key}
                    data-event-seq={itemSeq}
                    className={
                      isHighlighted
                        ? "rounded-lg ring-2 ring-amber-400/80 ring-offset-2 ring-offset-zinc-950 transition"
                        : undefined
                    }
                  >
                    {item.type === "streamed_message" ? (
                      <StreamedMessageCard
                        role={item.role}
                        text={item.text}
                        time={formatTimeShort(item.ts)}
                        firstSeq={item.firstSeq}
                        lastSeq={item.lastSeq}
                        isStreaming={item.isStreaming}
                        onCreateJobFromText={onCreateJobFromText}
                      />
                    ) : (
                      <EventRow
                        event={item.event}
                        resolvedApprovals={resolvedApprovals}
                        onResolveApproval={onResolveApproval}
                        checkpointsByTurn={checkpointsByTurn}
                        canRewind={!isActive && Boolean(onRewindTurn)}
                        onSelectRewindTurn={openRewindTurn}
                        onCreateJobFromText={onCreateJobFromText}
                      />
                    )}
                  </div>
                );
              })}
            </>
          )}
        </div>

        {!autoScroll && (
          <button
            type="button"
            onClick={jumpToBottom}
            className="absolute bottom-4 right-5 inline-flex items-center gap-1.5 rounded-full border border-zinc-700 bg-zinc-900/95 px-3 py-1.5 font-sans text-xs font-medium text-zinc-200 shadow-lg backdrop-blur hover:border-amber-500/60 hover:text-amber-200"
          >
            <ArrowDown className="h-3.5 w-3.5" />
            Jump to latest
          </button>
        )}
      </div>
    </div>
  );
}

function pickSelectionOrMessage(fallbackText: string): string {
  const selected =
    typeof window !== "undefined" ? window.getSelection()?.toString().trim() ?? "" : "";
  return selected.length >= 4 ? selected : fallbackText;
}

function StreamedMessageCard({
  role,
  text,
  time,
  firstSeq,
  lastSeq,
  isStreaming,
  onCreateJobFromText,
}: {
  role: string;
  text: string;
  time: string;
  firstSeq: number;
  lastSeq: number;
  isStreaming: boolean;
  onCreateJobFromText?: (text: string) => void;
}) {
  const seqLabel = firstSeq === lastSeq ? `#${firstSeq}` : `#${firstSeq}–${lastSeq}`;
  return (
    <div
      className={`my-2 rounded-lg border p-3.5 font-sans transition-colors ${
        isStreaming
          ? "border-amber-500/45 bg-zinc-900/95 shadow-sm shadow-amber-950/30"
          : "border-amber-500/20 bg-zinc-900/90"
      }`}
    >
      <div className="mb-2 flex items-center justify-between gap-2 text-xs text-amber-300">
        <span className="inline-flex items-center gap-2 font-medium capitalize">
          <span className="inline-flex items-center gap-1.5">
            <Bot className="h-3.5 w-3.5" />
            {role}
          </span>
          {isStreaming && (
            <span className="inline-flex items-center gap-1.5 rounded-full border border-amber-500/40 bg-amber-500/15 px-2 py-0.5 text-[10px] font-medium normal-case text-amber-300">
              <span className="h-1.5 w-1.5 animate-pulse rounded-full bg-amber-400" />
              Streaming…
            </span>
          )}
        </span>
        <div className="flex items-center gap-2">
          {!isStreaming && onCreateJobFromText && text.trim().length > 0 && (
            <button
              type="button"
              onMouseDown={(e) => e.preventDefault()}
              onClick={() => onCreateJobFromText(pickSelectionOrMessage(text))}
              title="Open New Job pre-filled with highlighted text (or this full message)"
              className="inline-flex items-center gap-1 rounded border border-amber-500/30 bg-amber-500/10 px-2 py-0.5 font-sans text-[10.5px] font-medium text-amber-200 hover:bg-amber-500/20"
            >
              <Sparkles className="h-3 w-3" />
              Create Job
            </button>
          )}
          <span className="font-mono text-[11px] text-zinc-500">
            {time} · {seqLabel}
          </span>
        </div>
      </div>
      <div className="min-w-0">
        {text.length > 0 && <MarkdownContent content={text} />}
        {isStreaming && (
          <span
            className="mt-1 inline-block h-3.5 w-1.5 animate-pulse rounded-xs bg-amber-400/90 align-middle"
            aria-hidden="true"
          />
        )}
      </div>
    </div>
  );
}

function StreamPill({ status }: { status: StreamStatus }) {
  if (status === "live") {
    return (
      <span className="inline-flex items-center gap-1.5 rounded-full bg-emerald-950/70 px-2 py-0.5 text-[11px] font-medium text-emerald-300 border border-emerald-800/60">
        <span className="h-1.5 w-1.5 rounded-full bg-emerald-400" />
        Live
      </span>
    );
  }
  if (status === "replaying") {
    return (
      <span className="inline-flex items-center gap-1.5 rounded-full bg-sky-950/70 px-2 py-0.5 text-[11px] font-medium text-sky-300 border border-sky-800/60">
        <span className="h-1.5 w-1.5 animate-pulse rounded-full bg-sky-400" />
        Replaying
      </span>
    );
  }
  if (status === "reconnecting") {
    return (
      <span className="inline-flex items-center gap-1.5 rounded-full bg-amber-950/70 px-2 py-0.5 text-[11px] font-medium text-amber-300 border border-amber-700/60">
        <span className="h-1.5 w-1.5 animate-ping rounded-full bg-amber-400" />
        Reconnecting…
      </span>
    );
  }
  return null;
}

function EventRow({
  event,
  resolvedApprovals,
  onResolveApproval,
  checkpointsByTurn,
  canRewind,
  onSelectRewindTurn,
  onCreateJobFromText,
}: {
  event: JobEvent;
  resolvedApprovals: Map<string, ApprovalResolution>;
  onResolveApproval?: (requestId: string, approved: boolean, note?: string) => Promise<void>;
  checkpointsByTurn: Map<number, TurnCheckpointInfo>;
  canRewind: boolean;
  onSelectRewindTurn: (turn: number) => void;
  onCreateJobFromText?: (text: string) => void;
}) {
  const { payload, seq, ts } = event;
  const time = formatTimeShort(ts);

  switch (payload.kind) {
    case "raw_output": {
      const isErr = payload.stream === "stderr";
      return (
        <div className="group flex items-start gap-3 rounded px-1.5 py-0.5 hover:bg-zinc-900/70">
          <span className="w-16 shrink-0 select-none text-[11px] text-zinc-600">{time}</span>
          <span className="w-10 shrink-0 select-none text-right text-[10px] text-zinc-700">
            #{seq}
          </span>
          <pre
            className={`min-w-0 flex-1 whitespace-pre-wrap break-words [overflow-wrap:anywhere] ${
              isErr ? "text-rose-300/90" : "text-zinc-200"
            }`}
          >
            {payload.text}
          </pre>
        </div>
      );
    }

    case "status_changed":
      return (
        <div className="my-2 flex items-center gap-2 rounded-md border border-zinc-800/90 bg-zinc-900/70 px-3 py-1.5 font-sans text-xs text-zinc-300">
          <span className="font-mono text-[11px] text-zinc-500">{time}</span>
          <span className="rounded bg-zinc-800 px-1.5 py-0.5 font-mono text-[11px] uppercase tracking-wide text-amber-300">
            {payload.to}
          </span>
          {payload.message && <span className="text-zinc-300">{payload.message}</span>}
        </div>
      );

    case "system_notice": {
      const Icon =
        payload.level === "error"
          ? XCircle
          : payload.level === "warn"
            ? AlertTriangle
            : Info;
      const styles =
        payload.level === "error"
          ? "border-rose-900/70 bg-rose-950/40 text-rose-200"
          : payload.level === "warn"
            ? "border-amber-900/70 bg-amber-950/40 text-amber-200"
            : "border-zinc-800/80 bg-zinc-900/40 text-zinc-300";

      return (
        <div
          className={`my-1.5 flex items-start gap-2 rounded-md border px-3 py-1.5 font-sans text-xs ${styles}`}
        >
          <Icon className="mt-0.5 h-3.5 w-3.5 shrink-0" />
          <span className="min-w-0 flex-1 break-words">{payload.message}</span>
          <span className="shrink-0 font-mono text-[11px] opacity-60">{time}</span>
        </div>
      );
    }

    case "approval_requested":
      return (
        <ApprovalCard
          requestId={payload.request_id}
          tool={payload.tool}
          title={payload.title}
          input={payload.input}
          time={time}
          resolution={resolvedApprovals.get(payload.request_id)}
          onResolveApproval={onResolveApproval}
        />
      );

    case "approval_resolved":
      return (
        <div
          className={`my-1.5 flex items-center justify-between gap-2 rounded-md border px-3 py-1.5 font-sans text-xs ${
            payload.approved
              ? "border-emerald-800/70 bg-emerald-950/35 text-emerald-200"
              : "border-rose-800/70 bg-rose-950/35 text-rose-200"
          }`}
        >
          <span className="inline-flex items-center gap-2">
            {payload.approved ? (
              <CheckCircle2 className="h-3.5 w-3.5 shrink-0 text-emerald-400" />
            ) : (
              <XCircle className="h-3.5 w-3.5 shrink-0 text-rose-400" />
            )}
            <span className="font-medium">
              {payload.approved ? "Approved action" : "Denied action"}
            </span>
            {payload.actor_name && (
              <span className="rounded bg-black/25 px-1.5 py-0.5 text-[10px] font-medium opacity-90">
                by {payload.actor_name}
              </span>
            )}
            {payload.note && <span className="opacity-85">— {payload.note}</span>}
          </span>
          <span className="shrink-0 font-mono text-[11px] opacity-60">{time}</span>
        </div>
      );

    case "steering_injected":
      return (
        <div className="my-2 rounded-lg border border-cyan-500/35 bg-cyan-950/30 px-3.5 py-2.5 font-sans text-xs text-cyan-100">
          <div className="mb-1 flex items-center justify-between text-[11px] text-cyan-300">
            <span className="inline-flex items-center gap-1.5 font-semibold uppercase tracking-wide">
              <Compass className="h-3.5 w-3.5" />
              Live Steering Injected
              {payload.actor_name && (
                <span className="rounded bg-cyan-500/15 px-1.5 py-0.5 font-sans text-[10px] font-medium normal-case tracking-normal text-cyan-200">
                  by {payload.actor_name}
                </span>
              )}
            </span>
            <span className="font-mono text-cyan-400/70">
              {time} · #{seq}
            </span>
          </div>
          <p className="whitespace-pre-wrap break-words text-zinc-100">{payload.message}</p>
        </div>
      );

    case "thinking":
      return <ThinkingCard text={payload.text} time={time} seq={seq} />;

    case "plan_updated":
      return <PlanCard entries={payload.entries} time={time} />;

    case "usage_updated": {
      const cost = formatCost(payload.estimated_cost_usd);
      const cp = checkpointsByTurn.get(payload.turn);
      return (
        <div className="my-1.5 flex flex-wrap items-center justify-between gap-2 rounded-md border border-zinc-800/70 bg-zinc-900/35 px-3 py-1 font-mono text-[11px] text-zinc-400">
          <span className="inline-flex flex-wrap items-center gap-1.5">
            <Activity className="h-3 w-3 text-emerald-400" />
            <span>turn {payload.turn}</span>
            <span className="text-zinc-600">·</span>
            <span>in {formatTokens(payload.input_tokens)}</span>
            <span className="text-zinc-600">/</span>
            <span>out {formatTokens(payload.output_tokens)}</span>
            <span className="text-zinc-600">({formatTokens(payload.total_tokens)} tok)</span>
            {cost && (
              <>
                <span className="text-zinc-600">·</span>
                <span className="text-emerald-300">{cost}</span>
              </>
            )}
            {cp?.git_tree_sha && (
              <>
                <span className="text-zinc-600">·</span>
                <span
                  className="text-emerald-400/80"
                  title={`Saved workspace git snapshot ${cp.git_tree_sha}`}
                >
                  snap {cp.git_tree_sha.slice(0, 7)}
                </span>
              </>
            )}
          </span>
          <span className="inline-flex items-center gap-2">
            {cp && canRewind && (
              <button
                type="button"
                onClick={() => onSelectRewindTurn(payload.turn)}
                className="inline-flex items-center gap-1 rounded border border-amber-500/40 bg-amber-500/10 px-1.5 py-0.5 font-sans text-[10.5px] font-medium text-amber-300 hover:bg-amber-500/20"
                title={`Rewind conversation and workspace to Turn ${payload.turn}`}
              >
                <RotateCcw className="h-2.5 w-2.5" />
                Rewind to T{payload.turn}
              </button>
            )}
            <span className="text-zinc-600">{time}</span>
          </span>
        </div>
      );
    }

    case "agent_message": {
      const isUser = payload.role === "user";
      return (
        <div
          className={`my-2 rounded-lg border p-3.5 font-sans ${
            isUser
              ? "border-sky-500/25 bg-sky-950/25"
              : "border-amber-500/20 bg-zinc-900/90"
          }`}
        >
          <div
            className={`mb-2 flex items-center justify-between gap-2 text-xs ${
              isUser ? "text-sky-300" : "text-amber-300"
            }`}
          >
            <span className="inline-flex items-center gap-1.5 font-medium capitalize">
              {isUser ? <User className="h-3.5 w-3.5" /> : <Bot className="h-3.5 w-3.5" />}
              {payload.role}
            </span>
            <div className="flex items-center gap-2">
              {!isUser && onCreateJobFromText && payload.text.trim().length > 0 && (
                <button
                  type="button"
                  onMouseDown={(e) => e.preventDefault()}
                  onClick={() => onCreateJobFromText(pickSelectionOrMessage(payload.text))}
                  title="Open New Job pre-filled with highlighted text (or this full message)"
                  className="inline-flex items-center gap-1 rounded border border-amber-500/30 bg-amber-500/10 px-2 py-0.5 font-sans text-[10.5px] font-medium text-amber-200 hover:bg-amber-500/20"
                >
                  <Sparkles className="h-3 w-3" />
                  Create Job
                </button>
              )}
              <span className="font-mono text-[11px] text-zinc-500">
                {time} · #{seq}
              </span>
            </div>
          </div>
          <MarkdownContent content={payload.text} />
        </div>
      );
    }

    case "tool_call_started": {
      const card = (
        <CollapsibleToolCard
          title={`Tool: ${payload.tool}`}
          subtitle={payload.call_id ? `call ${payload.call_id}` : undefined}
          preview={summarizeToolInput(payload.input)}
          time={time}
          tone="neutral"
          badge={payload.subagent ? { label: "sub-agent", detail: payload.subagent } : undefined}
          body={JSON.stringify(payload.input, null, 2)}
        />
      );
      if (!payload.subagent) return card;
      return (
        <div className="ml-4 border-l-2 border-amber-700/40 pl-3">
          {card}
        </div>
      );
    }

    case "tool_call_finished": {
      const card = (
        <CollapsibleToolCard
          title={`Result${payload.tool ? `: ${payload.tool}` : ""}`}
          subtitle={payload.call_id ? `call ${payload.call_id}` : undefined}
          preview={payload.is_error ? "error" : "ok"}
          time={time}
          tone={payload.is_error ? "error" : "success"}
          badge={payload.subagent ? { label: "sub-agent", detail: payload.subagent } : undefined}
          body={payload.output ?? "(empty output)"}
        />
      );
      if (!payload.subagent) return card;
      return (
        <div className="ml-4 border-l-2 border-amber-700/40 pl-3">
          {card}
        </div>
      );
    }

    default:
      return null;
  }
}

function ApprovalCard({
  requestId,
  tool,
  title,
  input,
  time,
  resolution,
  onResolveApproval,
}: {
  requestId: string;
  tool: string;
  title: string;
  input: unknown;
  time: string;
  resolution?: ApprovalResolution;
  onResolveApproval?: (requestId: string, approved: boolean, note?: string) => Promise<void>;
}) {
  const [showInput, setShowInput] = useState(!resolution);
  const [note, setNote] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const handleDecision = async (approved: boolean) => {
    if (!onResolveApproval) return;
    setBusy(true);
    setError(null);
    try {
      await onResolveApproval(requestId, approved, note.trim() || undefined);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to submit approval decision");
    } finally {
      setBusy(false);
    }
  };

  return (
    <div
      className={`my-2 rounded-lg border p-3 font-sans ${
        resolution
          ? "border-zinc-800 bg-zinc-900/60"
          : "border-amber-500/60 bg-amber-950/30 shadow-md shadow-amber-950/30"
      }`}
    >
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="flex min-w-0 items-center gap-2">
          <ShieldAlert
            className={`h-4 w-4 shrink-0 ${resolution ? "text-zinc-400" : "text-amber-400"}`}
          />
          <span className="text-xs font-semibold text-zinc-100">{title}</span>
          <span className="rounded bg-zinc-800 px-1.5 py-0.5 font-mono text-[11px] text-amber-300">
            {tool}
          </span>
        </div>

        <div className="flex items-center gap-2">
          {resolution ? (
            <span
              className={`inline-flex items-center gap-1 rounded-full px-2 py-0.5 text-[11px] font-medium ${
                resolution.approved
                  ? "bg-emerald-950/80 text-emerald-300 border border-emerald-800/60"
                  : "bg-rose-950/80 text-rose-300 border border-rose-800/60"
              }`}
            >
              {resolution.approved ? (
                <>
                  <Check className="h-3 w-3" /> Approved
                </>
              ) : (
                <>
                  <X className="h-3 w-3" /> Denied
                </>
              )}
            </span>
          ) : (
            <span className="inline-flex items-center gap-1 rounded-full border border-amber-500/50 bg-amber-500/15 px-2 py-0.5 text-[11px] font-medium text-amber-300">
              Awaiting approval
            </span>
          )}
          <span className="font-mono text-[11px] text-zinc-500">{time}</span>
        </div>
      </div>

      {/* Collapsible input payload */}
      <div className="mt-2">
        <button
          type="button"
          onClick={() => setShowInput((v) => !v)}
          className="inline-flex items-center gap-1 text-[11px] text-zinc-400 hover:text-zinc-200"
        >
          {showInput ? (
            <ChevronDown className="h-3 w-3" />
          ) : (
            <ChevronRight className="h-3 w-3" />
          )}
          {showInput ? "Hide tool arguments" : "Show tool arguments"}
        </button>
        {showInput && (
          <pre className="mt-1.5 max-h-60 overflow-auto rounded-md border border-zinc-800/90 bg-zinc-950 p-2.5 font-mono text-[11.5px] text-zinc-300 whitespace-pre-wrap break-words">
            {JSON.stringify(input, null, 2)}
          </pre>
        )}
      </div>

      {/* Action buttons if unresolved */}
      {!resolution && onResolveApproval && (
        <div className="mt-3 space-y-2 border-t border-amber-500/20 pt-2.5">
          <div className="flex flex-wrap items-center gap-2">
            <input
              type="text"
              value={note}
              onChange={(e) => setNote(e.target.value)}
              placeholder="Optional note or guidance for the agent…"
              className="min-w-[180px] flex-1 rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 text-xs text-zinc-100 placeholder-zinc-500 focus:border-amber-500/60 focus:outline-none"
            />
            <button
              type="button"
              disabled={busy}
              onClick={() => void handleDecision(true)}
              className="inline-flex items-center gap-1.5 rounded-md bg-emerald-500 px-3 py-1.5 text-xs font-semibold text-zinc-950 hover:bg-emerald-400 disabled:opacity-50"
            >
              <Check className="h-3.5 w-3.5" />
              Approve
            </button>
            <button
              type="button"
              disabled={busy}
              onClick={() => void handleDecision(false)}
              className="inline-flex items-center gap-1.5 rounded-md border border-rose-700/80 bg-rose-950/70 px-3 py-1.5 text-xs font-semibold text-rose-200 hover:bg-rose-900/70 disabled:opacity-50"
            >
              <X className="h-3.5 w-3.5" />
              Deny
            </button>
          </div>
          {error && <p className="text-xs text-rose-400">{error}</p>}
        </div>
      )}
    </div>
  );
}

function summarizeToolInput(input: unknown): string | undefined {
  if (!input || typeof input !== "object") return undefined;
  const obj = input as Record<string, unknown>;
  for (const key of ["command", "path", "query", "file_path", "pattern"]) {
    if (typeof obj[key] === "string" && obj[key]) {
      const val = obj[key] as string;
      return val.length > 56 ? `${val.slice(0, 55)}…` : val;
    }
  }
  return undefined;
}

function ThinkingCard({ text, time, seq }: { text: string; time: string; seq: number }) {
  const [open, setOpen] = useState(false);
  const rawFirstLine = text.split("\n").find((l) => l.trim())?.trim() ?? "Reasoning…";
  const cleaned = rawFirstLine
    .replace(/^#{1,6}\s+/, "")
    .replace(/^[-*>]\s+/, "")
    .replace(/^\*\*(.+?)\*\*:?\s*/, "$1")
    .trim();
  const firstLine = cleaned || rawFirstLine;
  const preview = firstLine.length > 72 ? `${firstLine.slice(0, 71)}…` : firstLine;

  return (
    <div className="my-1.5 rounded-md border border-violet-500/25 bg-violet-950/20">
      <button
        type="button"
        onClick={() => setOpen((v) => !v)}
        className="flex w-full items-center justify-between gap-2 px-3 py-1.5 text-left font-sans text-xs text-violet-200 hover:bg-violet-500/10"
      >
        <span className="flex min-w-0 items-center gap-1.5">
          {open ? (
            <ChevronDown className="h-3.5 w-3.5 shrink-0 text-violet-400" />
          ) : (
            <ChevronRight className="h-3.5 w-3.5 shrink-0 text-violet-400" />
          )}
          <Brain className="h-3.5 w-3.5 shrink-0 text-violet-400" />
          <span className="font-medium">Thinking</span>
          {!open && <span className="truncate text-violet-300/70">— {preview}</span>}
        </span>
        <span className="shrink-0 font-mono text-[11px] text-violet-400/70">
          {time} · #{seq}
        </span>
      </button>
      {open && (
        <div className="border-t border-violet-500/20 px-3 py-2.5 font-sans text-xs leading-relaxed text-violet-100/90 whitespace-pre-wrap">
          {text}
        </div>
      )}
    </div>
  );
}

function PlanCard({ entries, time }: { entries: PlanEntry[]; time: string }) {
  const doneCount = entries.filter((e) => e.status === "completed").length;
  const pct = entries.length > 0 ? Math.round((doneCount / entries.length) * 100) : 0;

  return (
    <div className="my-2 rounded-lg border border-sky-800/60 bg-sky-950/20 p-3 font-sans">
      <div className="mb-2 flex items-center justify-between text-xs">
        <span className="inline-flex items-center gap-1.5 font-semibold text-sky-300">
          <ListChecks className="h-3.5 w-3.5" />
          Agent Plan
          <span className="font-mono text-[11px] font-normal text-sky-400/80">
            ({doneCount}/{entries.length})
          </span>
        </span>
        <span className="font-mono text-[11px] text-zinc-500">{time}</span>
      </div>

      <div className="mb-2.5 h-1.5 w-full overflow-hidden rounded-full bg-zinc-800">
        <div
          className="h-full rounded-full bg-sky-400 transition-all duration-300"
          style={{ width: `${pct}%` }}
        />
      </div>

      <ul className="space-y-1.5 text-xs">
        {entries.map((entry, i) => (
          <li key={i} className="flex items-start gap-2">
            {entry.status === "completed" ? (
              <CheckCircle2 className="mt-0.5 h-3.5 w-3.5 shrink-0 text-emerald-400" />
            ) : entry.status === "in_progress" ? (
              <Loader2 className="mt-0.5 h-3.5 w-3.5 shrink-0 animate-spin text-amber-400" />
            ) : (
              <Circle className="mt-0.5 h-3.5 w-3.5 shrink-0 text-zinc-600" />
            )}
            <span
              className={
                entry.status === "completed"
                  ? "text-zinc-400 line-through"
                  : entry.status === "in_progress"
                    ? "font-medium text-zinc-100"
                    : "text-zinc-300"
              }
            >
              {entry.content}
            </span>
          </li>
        ))}
      </ul>
    </div>
  );
}

function CollapsibleToolCard({
  title,
  subtitle,
  preview,
  time,
  tone,
  badge,
  body,
}: {
  title: string;
  subtitle?: string;
  preview?: string;
  time: string;
  tone: "neutral" | "success" | "error";
  badge?: { label: string; detail?: string };
  body: string;
}) {
  const [open, setOpen] = useState(false);

  const border =
    tone === "error"
      ? "border-rose-800/70 bg-rose-950/30"
      : tone === "success"
        ? "border-emerald-900/60 bg-emerald-950/20"
        : "border-zinc-800 bg-zinc-900/60";

  return (
    <div className={`my-1.5 rounded-md border ${border}`}>
      <button
        type="button"
        onClick={() => setOpen((v) => !v)}
        className="flex w-full items-center justify-between gap-2 px-3 py-1.5 text-left font-sans text-xs text-zinc-200 hover:bg-white/5"
      >
        <span className="flex min-w-0 items-center gap-1.5 font-medium">
          {open ? (
            <ChevronDown className="h-3.5 w-3.5 shrink-0 text-zinc-400" />
          ) : (
            <ChevronRight className="h-3.5 w-3.5 shrink-0 text-zinc-400" />
          )}
          <Wrench className="h-3.5 w-3.5 shrink-0 text-zinc-400" />
          <span className="shrink-0">{title}</span>
          {badge && (
            <span
              className="inline-flex shrink-0 items-center gap-1 rounded border border-amber-700/60 bg-amber-950/60 px-1.5 py-0.5 text-[10px] font-semibold uppercase tracking-wide text-amber-300"
              title={badge.detail ? `Sub-agent task: ${badge.detail}` : badge.label}
            >
              <Bot className="h-2.5 w-2.5" />
              {badge.label}
            </span>
          )}
          {preview && (
            <span className="truncate font-mono text-[11px] font-normal text-zinc-400">
              {preview}
            </span>
          )}
          {subtitle && (
            <span className="hidden shrink-0 font-mono text-[11px] font-normal text-zinc-500 sm:inline">
              ({subtitle})
            </span>
          )}
        </span>
        <span className="shrink-0 font-mono text-[11px] text-zinc-500">{time}</span>
      </button>
      {open && (
        <pre className="max-h-80 overflow-auto border-t border-zinc-800/80 px-3 py-2 font-mono text-xs text-zinc-300 whitespace-pre-wrap break-words">
          {body}
        </pre>
      )}
    </div>
  );
}
