import type { JobStatus } from "../types";

const STATUS_META: Record<
  JobStatus,
  { label: string; dot: string; badge: string; pulse?: boolean }
> = {
  queued: {
    label: "Queued",
    dot: "bg-zinc-400",
    badge: "bg-zinc-800/80 text-zinc-300 border-zinc-700/80",
  },
  provisioning: {
    label: "Provisioning",
    dot: "bg-sky-400",
    badge: "bg-sky-950/60 text-sky-300 border-sky-800/60",
    pulse: true,
  },
  running: {
    label: "Running",
    dot: "bg-amber-400",
    badge: "bg-amber-950/60 text-amber-300 border-amber-700/60",
    pulse: true,
  },
  waiting_for_input: {
    label: "Needs Input",
    dot: "bg-violet-400",
    badge: "bg-violet-950/60 text-violet-300 border-violet-700/60",
    pulse: true,
  },
  paused: {
    label: "Paused",
    dot: "bg-yellow-400",
    badge: "bg-yellow-950/50 text-yellow-300 border-yellow-800/60",
  },
  succeeded: {
    label: "Succeeded",
    dot: "bg-emerald-400",
    badge: "bg-emerald-950/60 text-emerald-300 border-emerald-800/60",
  },
  failed: {
    label: "Failed",
    dot: "bg-rose-400",
    badge: "bg-rose-950/60 text-rose-300 border-rose-800/60",
  },
  cancelled: {
    label: "Cancelled",
    dot: "bg-zinc-500",
    badge: "bg-zinc-900 text-zinc-400 border-zinc-700/70",
  },
};

export function StatusBadge({ status, compact = false }: { status: JobStatus; compact?: boolean }) {
  const meta = STATUS_META[status];
  return (
    <span
      className={`inline-flex items-center gap-1.5 rounded-full border font-medium ${meta.badge} ${
        compact ? "px-2 py-0.5 text-[11px]" : "px-2.5 py-0.5 text-xs"
      }`}
    >
      <span className="relative flex h-2 w-2">
        {meta.pulse && (
          <span
            className={`absolute inline-flex h-full w-full animate-ping rounded-full opacity-75 ${meta.dot}`}
          />
        )}
        <span className={`relative inline-flex h-2 w-2 rounded-full ${meta.dot}`} />
      </span>
      {meta.label}
    </span>
  );
}
