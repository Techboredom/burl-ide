import { useEffect, useMemo, useRef, useState } from "react";
import {
  AlertCircle,
  Bot,
  Brain,
  Check,
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  Loader2,
  Send,
  ShieldAlert,
  Sparkles,
  Terminal as TerminalIcon,
  User,
  Wrench,
  X,
} from "lucide-react";
import { MarkdownContent } from "./MarkdownContent";
import type { StreamStatus } from "../hooks/useJobStream";
import type { Job, JobEvent } from "../types";
import { formatTimeShort } from "../utils/format";

interface PendingApproval {
  requestId: string;
  tool: string;
  title: string;
}

interface Props {
  job: Job;
  events: JobEvent[];
  streamStatus: StreamStatus;
  canWrite: boolean;
  canControlActive: boolean;
  canResumeCheckpoint: boolean;
  pendingApprovals: PendingApproval[];
  canApproveOrHalt: boolean;
  isActive: boolean;
  onSteer: (message: string) => Promise<void>;
  onResume: (followup: string | undefined) => Promise<void>;
  onResolveApproval: (requestId: string, approved: boolean) => Promise<void> | void;
  canCreateJobs: boolean;
  onCreateJobFromText: (text: string) => void;
}

function ChatBubbleAgent({
  text,
  time,
  seq,
  isStreaming,
}: {
  text: string;
  time: string;
  seq: number;
  isStreaming?: boolean;
}) {
  return (
    <div className="flex items-start gap-2.5">
      <div className="flex h-6 w-6 shrink-0 items-center justify-center rounded-md border border-amber-500/30 bg-amber-500/10">
        <Bot className="h-3.5 w-3.5 text-amber-400" />
      </div>
      <div className="min-w-0 flex-1">
        <div className="mb-0.5 flex items-baseline justify-between gap-2">
          <span className="inline-flex items-center gap-1.5 text-[11px] font-semibold uppercase tracking-wide text-amber-300">
            Agent
            {isStreaming && (
              <span className="inline-flex items-center gap-1 rounded-full bg-amber-500/15 px-1.5 py-0.5 text-[9.5px] font-medium normal-case text-amber-200">
                <span className="h-1.5 w-1.5 rounded-full bg-amber-400 animate-pulse" />
                streaming
              </span>
            )}
          </span>
          <span className="font-mono text-[10px] text-zinc-600">
            {time} · #{seq}
          </span>
        </div>
        <div className="rounded-lg border border-amber-500/20 bg-zinc-900/80 px-3 py-2.5 font-sans">
          <MarkdownContent content={text} />
        </div>
      </div>
    </div>
  );
}

function cleanThinkingPreview(text: string): string {
  const firstLine = text.split("\n").find((l) => l.trim())?.trim() ?? "Reasoning…";
  const cleaned = firstLine
    .replace(/^#{1,6}\s+/, "")
    .replace(/^[-*>]\s+/, "")
    .replace(/^\*\*(.+?)\*\*:?\s*/, "$1")
    .trim();
  const preview = cleaned || firstLine;
  return preview.length > 72 ? `${preview.slice(0, 71)}…` : preview;
}

function ChatThinkingCard({ text, time, seq }: { text: string; time: string; seq: number }) {
  const [open, setOpen] = useState(false);
  const preview = cleanThinkingPreview(text);

  return (
    <div className="rounded-md border border-violet-500/25 bg-violet-950/20">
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
        <span className="shrink-0 font-mono text-[10px] text-violet-400/70">
          {time} · #{seq}
        </span>
      </button>
      {open && (
        <div className="border-t border-violet-500/20 px-3 py-2 font-sans text-xs leading-relaxed text-violet-100/90 whitespace-pre-wrap">
          {text}
        </div>
      )}
    </div>
  );
}

function ChatBubbleUser({ text, time, seq }: { text: string; time: string; seq: number }) {
  return (
    <div className="flex items-start justify-end gap-2.5">
      <div className="min-w-0 flex-1 text-right">
        <div className="mb-0.5 flex items-baseline justify-between gap-2">
          <span className="flex-1" />
          <span className="font-mono text-[10px] text-zinc-600">
            {time} · #{seq}
          </span>
        </div>
        <div className="inline-block max-w-full rounded-lg border border-sky-500/25 bg-sky-950/40 px-3 py-2.5 text-left font-sans text-sky-100">
          {text}
        </div>
      </div>
      <div className="flex h-6 w-6 shrink-0 items-center justify-center rounded-md border border-sky-500/30 bg-sky-500/10">
        <User className="h-3.5 w-3.5 text-sky-400" />
      </div>
    </div>
  );
}

export function AgentChatPane({
  job,
  events,
  streamStatus,
  canWrite,
  canControlActive,
  canResumeCheckpoint,
  pendingApprovals,
  canApproveOrHalt,
  isActive,
  onSteer,
  onResume,
  onResolveApproval,
  canCreateJobs,
  onCreateJobFromText,
}: Props) {
  const [input, setInput] = useState("");
  const [sending, setSending] = useState(false);
  const [resolvingIds, setResolvingIds] = useState<Set<string>>(() => new Set());
  const [error, setError] = useState<string | null>(null);
  const [showToolActivity, setShowToolActivity] = useState(true);
  const scrollRef = useRef<HTMLDivElement | null>(null);
  const stickToBottomRef = useRef(true);

  const status = job.status;

  const items = useMemo(() => {
    type ChatItem =
      | {
          kind: "message";
          role: "user" | "assistant";
          text: string;
          ts: string;
          seq: number;
          messageId: string | null;
          isStreaming: boolean;
        }
      | { kind: "thinking"; text: string; ts: string; seq: number }
      | { kind: "steering"; text: string; actorName?: string; ts: string; seq: number }
      | { kind: "approval"; requestId: string; tool: string; title: string; ts: string; seq: number }
      | { kind: "tool"; label: string; ok: boolean; ts: string; seq: number }
      | { kind: "status"; text: string; level: "info" | "warn" | "error" }
      | { kind: "notice"; text: string; level: "info" | "warn" | "error" };

    const out: ChatItem[] = [];
    let activeDeltaIdx: number | null = null;

    const closeActiveDelta = () => {
      if (activeDeltaIdx !== null) {
        const prev = out[activeDeltaIdx];
        if (prev && prev.kind === "message") {
          prev.isStreaming = false;
        }
        activeDeltaIdx = null;
      }
    };

    for (const ev of events) {
      const payload = ev.payload;
      switch (payload.kind) {
        case "agent_message_delta": {
          const msgId = payload.message_id ?? null;
          const role: "user" | "assistant" = payload.role === "user" ? "user" : "assistant";
          const active = activeDeltaIdx !== null ? out[activeDeltaIdx] : null;
          if (
            active &&
            active.kind === "message" &&
            active.role === role &&
            active.messageId === msgId
          ) {
            active.text += payload.delta;
            active.ts = ev.ts;
            active.seq = ev.seq;
          } else {
            closeActiveDelta();
            out.push({
              kind: "message",
              role,
              text: payload.delta,
              ts: ev.ts,
              seq: ev.seq,
              messageId: msgId,
              isStreaming: true,
            });
            activeDeltaIdx = out.length - 1;
          }
          break;
        }
        case "agent_message": {
          if (!payload.text.trim()) continue;
          const role: "user" | "assistant" = payload.role === "user" ? "user" : "assistant";
          const active = activeDeltaIdx !== null ? out[activeDeltaIdx] : null;
          if (active && active.kind === "message" && role === "assistant" && active.role === "assistant") {
            const normDelta = active.text.trim();
            const normFinal = payload.text.trim();
            if (
              normDelta.length > 0 &&
              (normFinal === normDelta ||
                normFinal.startsWith(normDelta) ||
                normDelta.startsWith(normFinal))
            ) {
              active.text = payload.text;
              active.ts = ev.ts;
              active.seq = ev.seq;
              active.isStreaming = false;
              activeDeltaIdx = null;
              continue;
            }
          }
          closeActiveDelta();
          out.push({
            kind: "message",
            role,
            text: payload.text,
            ts: ev.ts,
            seq: ev.seq,
            messageId: null,
            isStreaming: false,
          });
          break;
        }
        case "thinking": {
          if (!payload.text.trim()) break;
          closeActiveDelta();
          out.push({
            kind: "thinking",
            text: payload.text,
            ts: ev.ts,
            seq: ev.seq,
          });
          break;
        }
        case "steering_injected": {
          closeActiveDelta();
          out.push({
            kind: "steering",
            text: payload.message,
            actorName: payload.actor_name ?? undefined,
            ts: ev.ts,
            seq: ev.seq,
          });
          break;
        }
        case "approval_requested": {
          closeActiveDelta();
          out.push({
            kind: "approval",
            requestId: payload.request_id,
            tool: payload.tool,
            title: payload.title,
            ts: ev.ts,
            seq: ev.seq,
          });
          break;
        }
        case "tool_call_finished": {
          closeActiveDelta();
          const tool = payload.tool ?? "tool";
          out.push({
            kind: "tool",
            label: `${tool}${payload.subagent ? " (sub-agent)" : ""}`,
            ok: !payload.is_error,
            ts: ev.ts,
            seq: ev.seq,
          });
          break;
        }
        case "status_changed": {
          closeActiveDelta();
          out.push({
            kind: "status",
            text: payload.message?.trim() || `Status → ${payload.to}`,
            level: payload.to === "failed" ? "error" : "info",
          });
          break;
        }
        case "system_notice": {
          closeActiveDelta();
          out.push({ kind: "notice", text: payload.message, level: payload.level });
          break;
        }
        default:
          break;
      }
    }
    if (!isActive) {
      closeActiveDelta();
    }
    return out.filter((it) => it.kind !== "message" || it.text.trim().length > 0);
  }, [events, isActive]);

  const lastMessageLen =
    items.length > 0 && items[items.length - 1].kind === "message"
      ? (items[items.length - 1] as { text: string }).text.length
      : 0;

  useEffect(() => {
    const el = scrollRef.current;
    if (el && stickToBottomRef.current) {
      el.scrollTop = el.scrollHeight;
    }
  }, [items.length, lastMessageLen, isActive]);

  const latestAgentText = useMemo(() => {
    for (let i = items.length - 1; i >= 0; i--) {
      const it = items[i];
      if (it.kind === "message" && it.role === "assistant") return it.text;
    }
    return "";
  }, [items]);

  const isResumeMode = canResumeCheckpoint && !canControlActive;

  const handleSend = async () => {
    const text = input.trim();
    if (sending) return;
    if (!isResumeMode && !text) return;
    setSending(true);
    setError(null);
    try {
      if (isResumeMode) {
        await onResume(text || undefined);
      } else {
        await onSteer(text);
      }
      setInput("");
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to send");
    } finally {
      setSending(false);
    }
  };

  const handleApprovalClick = async (requestId: string, approved: boolean) => {
    if (resolvingIds.has(requestId)) return;
    setError(null);
    setResolvingIds((prev) => new Set(prev).add(requestId));
    try {
      await onResolveApproval(requestId, approved);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to resolve approval");
    } finally {
      setResolvingIds((prev) => {
        const next = new Set(prev);
        next.delete(requestId);
        return next;
      });
    }
  };

  const canSend =
    canWrite &&
    (canControlActive || isResumeMode) &&
    (isResumeMode || input.trim().length > 0) &&
    !sending;

  const sendLabel = canControlActive ? "Steer" : "Resume";

  return (
    <div className="flex h-full min-h-0 flex-col bg-zinc-950">
      {/* Header */}
      <div className="flex shrink-0 items-center justify-between gap-2 border-b border-zinc-800/80 bg-zinc-900/60 px-4 py-2">
        <div className="flex min-w-0 items-center gap-2">
          <Bot className="h-4 w-4 shrink-0 text-amber-400" />
          <span className="shrink-0 text-xs font-semibold uppercase tracking-wide text-zinc-300">
            Agent Chat
          </span>
          <span className="truncate text-xs text-zinc-500">{job.title}</span>
        </div>
        <div className="flex shrink-0 items-center gap-2">
          {streamStatus === "live" ? (
            <span className="inline-flex items-center gap-1 rounded-full border border-emerald-500/30 bg-emerald-950/50 px-2 py-0.5 text-[10.5px] font-medium text-emerald-300">
              <span className="h-1.5 w-1.5 rounded-full bg-emerald-400 animate-pulse" />
              Live
            </span>
          ) : streamStatus === "replaying" || streamStatus === "reconnecting" ? (
            <span className="inline-flex items-center gap-1 rounded-full border border-amber-500/30 bg-amber-950/40 px-2 py-0.5 text-[10.5px] font-medium text-amber-300">
              <Loader2 className="h-2.5 w-2.5 animate-spin" />
              {streamStatus === "replaying" ? "Replaying" : "Reconnecting"}
            </span>
          ) : (
            <span className="inline-flex items-center gap-1 rounded-full border border-zinc-700 bg-zinc-900 px-2 py-0.5 text-[10.5px] font-medium text-zinc-400">
              Disconnected
            </span>
          )}
          {pendingApprovals.length > 0 && (
            <span className="rounded-full bg-amber-500 px-2 py-0.5 text-[10.5px] font-bold text-zinc-950">
              {pendingApprovals.length} approval{pendingApprovals.length === 1 ? "" : "s"}
            </span>
          )}
          <span
            className={`rounded-full border px-2 py-0.5 text-[10.5px] font-medium ${
              isActive
                ? "border-emerald-500/30 bg-emerald-950/50 text-emerald-300"
                : "border-zinc-700 bg-zinc-900 text-zinc-400"
            }`}
          >
            {status}
          </span>
        </div>
      </div>

      {/* Transcript */}
      <div
        ref={scrollRef}
        aria-live="polite"
        onScroll={(e) => {
          const el = e.currentTarget;
          stickToBottomRef.current =
            el.scrollHeight - el.scrollTop - el.clientHeight < 80;
        }}
        className="min-h-0 flex-1 overflow-y-auto px-4 py-3"
      >
        {items.length === 0 ? (
          <div className="flex h-full min-h-[16rem] flex-col items-center justify-center text-center">
            <div className="flex h-14 w-14 items-center justify-center rounded-2xl border border-zinc-800 bg-zinc-900">
              <TerminalIcon className="h-6 w-6 text-zinc-500" />
            </div>
            <p className="mt-3 text-sm font-medium text-zinc-300">No conversation yet</p>
            <p className="mt-1 max-w-sm text-xs text-zinc-500">
              {isActive
                ? "The agent's messages will appear here as it works — you can steer it at any time with the composer below."
                : "Start a follow-up or a new job to begin chatting with the agent."}
            </p>
            {canCreateJobs && latestAgentText && (
              <button
                type="button"
                onClick={() => onCreateJobFromText(latestAgentText)}
                className="mt-4 inline-flex items-center gap-1.5 rounded-lg border border-amber-500/40 bg-amber-500/10 px-3 py-1.5 text-xs font-medium text-amber-200 hover:bg-amber-500/20"
              >
                <Sparkles className="h-3.5 w-3.5" />
                Spin off a small job from this chat
              </button>
            )}
          </div>
        ) : (
          <div className="flex flex-col gap-3.5">
            {items.map((item, idx) => {
              switch (item.kind) {
                case "message":
                  return item.role === "user" ? (
                    <ChatBubbleUser
                      key={`m-${item.seq}-${idx}`}
                      text={item.text}
                      time={formatTimeShort(item.ts)}
                      seq={item.seq}
                    />
                  ) : (
                    <ChatBubbleAgent
                      key={`m-${item.seq}-${idx}`}
                      text={item.text}
                      time={formatTimeShort(item.ts)}
                      seq={item.seq}
                      isStreaming={item.isStreaming}
                    />
                  );
                case "thinking":
                  return (
                    <ChatThinkingCard
                      key={`th-${item.seq}-${idx}`}
                      text={item.text}
                      time={formatTimeShort(item.ts)}
                      seq={item.seq}
                    />
                  );
                case "steering":
                  return (
                    <div key={`s-${item.seq}-${idx}`} className="flex items-center justify-center">
                      <div
                        title={item.text}
                        className="inline-flex max-w-full items-center gap-2 rounded-full border border-amber-500/30 bg-amber-950/50 px-3 py-1 text-[11px] text-amber-200"
                      >
                        <Sparkles className="h-3 w-3 shrink-0 text-amber-400" />
                        <span className="break-words">
                          {item.actorName ? `${item.actorName} steered:` : "Steered:"} {item.text}
                        </span>
                        <span className="shrink-0 font-mono text-[10px] text-amber-400/70">
                          #{item.seq}
                        </span>
                      </div>
                    </div>
                  );
                case "approval": {
                  const stillPending = pendingApprovals.some(
                    (p) => p.requestId === item.requestId
                  );
                  const resolving = resolvingIds.has(item.requestId);
                  return (
                    <div
                      key={`a-${item.seq}-${idx}`}
                      className="flex items-center justify-between gap-3 rounded-lg border border-amber-500/40 bg-amber-950/40 px-3 py-2 text-xs"
                    >
                      <div className="flex min-w-0 items-center gap-2">
                        <ShieldAlert className="h-4 w-4 shrink-0 text-amber-400" />
                        <div className="min-w-0">
                          <div className="font-medium text-amber-200">{item.title}</div>
                          <div className="font-mono text-[10.5px] text-amber-400/70">
                            {item.tool} · {formatTimeShort(item.ts)}
                          </div>
                        </div>
                      </div>
                      {stillPending && canApproveOrHalt ? (
                        <div className="flex shrink-0 items-center gap-1.5">
                          <button
                            type="button"
                            disabled={resolving}
                            onClick={() => void handleApprovalClick(item.requestId, true)}
                            className="inline-flex items-center gap-1 rounded-md bg-emerald-500 px-2 py-1 text-[11px] font-semibold text-zinc-950 hover:bg-emerald-400 disabled:opacity-50"
                          >
                            <Check className="h-3 w-3" />
                            Approve
                          </button>
                          <button
                            type="button"
                            disabled={resolving}
                            onClick={() => void handleApprovalClick(item.requestId, false)}
                            className="inline-flex items-center gap-1 rounded-md border border-rose-700/70 bg-rose-950/60 px-2 py-1 text-[11px] font-semibold text-rose-200 hover:bg-rose-900/60 disabled:opacity-50"
                          >
                            <X className="h-3 w-3" />
                            Deny
                          </button>
                        </div>
                      ) : null}
                    </div>
                  );
                }
                case "tool":
                  if (!showToolActivity) return null;
                  return (
                    <div
                      key={`t-${item.seq}-${idx}`}
                      className="flex items-center gap-2 text-[11px] text-zinc-500"
                      title={`${item.label} · #${item.seq}`}
                    >
                      <Wrench className="h-3 w-3 shrink-0 text-zinc-600" />
                      <span className="truncate font-mono">{item.label}</span>
                      {item.ok ? (
                        <CheckCircle2 className="h-3 w-3 shrink-0 text-emerald-500/80" />
                      ) : (
                        <AlertCircle className="h-3 w-3 shrink-0 text-rose-500/80" />
                      )}
                    </div>
                  );
                case "status":
                case "notice":
                  return (
                    <div key={`n-${idx}`} className="flex items-center justify-center">
                      <span
                        className={`max-w-full truncate rounded-full border px-3 py-0.5 text-[10.5px] ${
                          item.level === "error"
                            ? "border-rose-700/50 bg-rose-950/50 text-rose-300"
                            : item.level === "warn"
                              ? "border-amber-700/50 bg-amber-950/40 text-amber-200"
                              : "border-zinc-700/60 bg-zinc-900 text-zinc-400"
                        }`}
                      >
                        {item.text}
                      </span>
                    </div>
                  );
                default:
                  return null;
              }
            })}
          </div>
        )}
      </div>

      {/* Composer */}
      <div className="shrink-0 border-t border-zinc-800/80 bg-zinc-900/80 px-4 py-2.5">
        <div className="flex items-center justify-between gap-2 pb-1.5">
          <label className="inline-flex cursor-pointer items-center gap-1.5 text-[11px] text-zinc-500 hover:text-zinc-300">
            <input
              type="checkbox"
              checked={showToolActivity}
              onChange={(e) => setShowToolActivity(e.target.checked)}
              className="h-3 w-3 rounded border-zinc-700 bg-zinc-950 accent-amber-500"
            />
            Show tool activity
          </label>
          {canCreateJobs && latestAgentText && (
            <button
              type="button"
              onClick={() => onCreateJobFromText(latestAgentText)}
              className="inline-flex shrink-0 items-center gap-1 rounded-md border border-amber-500/40 bg-amber-500/10 px-2 py-1 text-[11px] font-medium text-amber-200 hover:bg-amber-500/20"
              title="Create a new job pre-filled from the latest agent message"
            >
              <Sparkles className="h-3 w-3" />
              New Job from Chat
            </button>
          )}
        </div>
        {canWrite && (canControlActive || canResumeCheckpoint) ? (
          <form
            onSubmit={(e) => {
              e.preventDefault();
              void handleSend();
            }}
            className="flex items-center gap-2"
          >
            <input
              type="text"
              aria-label={
                canControlActive
                  ? "Steer running agent"
                  : "Optional follow-up instruction to resume from checkpoint"
              }
              value={input}
              onChange={(e) => setInput(e.target.value)}
              placeholder={
                canControlActive
                  ? "Steer the agent — e.g. “Focus on the failing tests first”…"
                  : "Continue from checkpoint with a follow-up instruction (optional)…"
              }
              className="flex-1 rounded-lg border border-zinc-800 bg-zinc-950 px-3 py-2 text-sm text-zinc-100 placeholder-zinc-500 focus:border-amber-500/70 focus:outline-none"
            />
            <button
              type="submit"
              disabled={!canSend}
              className="inline-flex items-center gap-1.5 rounded-lg bg-amber-500 px-4 py-2 text-sm font-semibold text-zinc-950 hover:bg-amber-400 disabled:opacity-50"
            >
              {sending ? (
                <Loader2 className="h-4 w-4 animate-spin" />
              ) : (
                <Send className="h-4 w-4" />
              )}
              {sendLabel}
            </button>
          </form>
        ) : (
          <div className="rounded-lg border border-zinc-800 bg-zinc-950/60 px-3 py-2 text-center text-xs text-zinc-500">
            {!canWrite
              ? "Read-only access — you cannot steer or resume this job."
              : isActive
                ? status === "queued" || status === "provisioning"
                  ? "Waiting for the job to start running…"
                  : `Live steering is not supported for '${job.agent}' jobs.`
                : "This job is finished. Spin off a new job from the latest agent message above."}
          </div>
        )}
        {error && <p className="mt-1.5 text-xs text-rose-400">{error}</p>}
      </div>
    </div>
  );
}
