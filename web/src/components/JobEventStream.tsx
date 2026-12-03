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
  Info,
  ListChecks,
  Loader2,
  Search,
  ShieldAlert,
  Terminal,
  User,
  Wrench,
  X,
  XCircle,
} from "lucide-react";
import type { StreamStatus } from "../hooks/useJobStream";
import type { JobEvent, PlanEntry } from "../types";
import { formatCost, formatTimeShort, formatTokens } from "../utils/format";
import { MarkdownContent } from "./MarkdownContent";

interface Props {
  events: JobEvent[];
  streamStatus: StreamStatus;
  lastSeq: number;
  onResolveApproval?: (requestId: string, approved: boolean, note?: string) => Promise<void>;
}

interface ApprovalResolution {
  approved: boolean;
  note?: string;
}

export function JobEventStream({ events, streamStatus, lastSeq, onResolveApproval }: Props) {
  const [query, setQuery] = useState("");
  const [hideRaw, setHideRaw] = useState(false);
  const [autoScroll, setAutoScroll] = useState(true);
  const scrollRef = useRef<HTMLDivElement | null>(null);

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

  const filteredEvents = useMemo(() => {
    const q = query.trim().toLowerCase();
    return events.filter((ev) => {
      const p = ev.payload;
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
            JSON.stringify(p.input).toLowerCase().includes(q)
          );
        case "tool_call_finished":
          return (
            (p.tool ?? "").toLowerCase().includes(q) ||
            (p.output ?? "").toLowerCase().includes(q)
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
      }
    });
  }, [events, query, hideRaw]);

  useEffect(() => {
    if (!autoScroll) return;
    const el = scrollRef.current;
    if (el) {
      el.scrollTop = el.scrollHeight;
    }
  }, [filteredEvents.length, autoScroll]);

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

        <div className="flex items-center gap-3 text-xs text-zinc-400">
          <span className="font-mono text-[11px] text-zinc-500">
            {filteredEvents.length} events · seq #{lastSeq}
          </span>
          <StreamPill status={streamStatus} />
        </div>
      </div>

      {/* Scrollable timeline */}
      <div className="relative min-h-0 flex-1">
        <div
          ref={scrollRef}
          onScroll={handleScroll}
          className="h-full overflow-y-auto px-4 py-3 space-y-1.5 font-mono text-[12.5px] leading-relaxed"
        >
          {filteredEvents.length === 0 ? (
            <div className="flex h-full flex-col items-center justify-center gap-2 text-zinc-500">
              <Terminal className="h-6 w-6 opacity-50" />
              <p className="font-sans text-sm">
                {events.length === 0 ? "Waiting for job output…" : "No events match your filter."}
              </p>
            </div>
          ) : (
            filteredEvents.map((ev) => (
              <EventRow
                key={ev.seq}
                event={ev}
                resolvedApprovals={resolvedApprovals}
                onResolveApproval={onResolveApproval}
              />
            ))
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
}: {
  event: JobEvent;
  resolvedApprovals: Map<string, ApprovalResolution>;
  onResolveApproval?: (requestId: string, approved: boolean, note?: string) => Promise<void>;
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
      return (
        <div className="my-1.5 flex flex-wrap items-center justify-between gap-2 rounded-md border border-zinc-800/70 bg-zinc-900/35 px-3 py-1 font-mono text-[11px] text-zinc-400">
          <span className="inline-flex items-center gap-1.5">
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
          </span>
          <span className="text-zinc-600">{time}</span>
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
            className={`mb-2 flex items-center justify-between text-xs ${
              isUser ? "text-sky-300" : "text-amber-300"
            }`}
          >
            <span className="inline-flex items-center gap-1.5 font-medium capitalize">
              {isUser ? <User className="h-3.5 w-3.5" /> : <Bot className="h-3.5 w-3.5" />}
              {payload.role}
            </span>
            <span className="font-mono text-[11px] text-zinc-500">
              {time} · #{seq}
            </span>
          </div>
          <MarkdownContent content={payload.text} />
        </div>
      );
    }

    case "tool_call_started":
      return (
        <CollapsibleToolCard
          title={`Tool: ${payload.tool}`}
          subtitle={payload.call_id ? `call ${payload.call_id}` : undefined}
          preview={summarizeToolInput(payload.input)}
          time={time}
          tone="neutral"
          body={JSON.stringify(payload.input, null, 2)}
        />
      );

    case "tool_call_finished":
      return (
        <CollapsibleToolCard
          title={`Result${payload.tool ? `: ${payload.tool}` : ""}`}
          subtitle={payload.call_id ? `call ${payload.call_id}` : undefined}
          preview={payload.is_error ? "error" : "ok"}
          time={time}
          tone={payload.is_error ? "error" : "success"}
          body={payload.output ?? "(empty output)"}
        />
      );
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
  const firstLine = text.split("\n").find((l) => l.trim())?.trim() ?? "Reasoning…";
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
  body,
}: {
  title: string;
  subtitle?: string;
  preview?: string;
  time: string;
  tone: "neutral" | "success" | "error";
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
