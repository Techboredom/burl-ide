import { useEffect, useState } from "react";
import { Layers, Plus, RefreshCw, Save, Trash2 } from "lucide-react";
import { api } from "../api";
import type { JobQueueLimitsConfig, JobQueueStatus } from "../types";

interface Props {
  canManageSystem: boolean;
  onSaved?: () => void;
}

interface OverrideRow {
  key: string;
  maxConcurrent: string;
  maxQueued: string;
}

interface QueueOverrideRow {
  queue: string;
  maxConcurrent: string;
  perUserMaxConcurrent: string;
}

function parseOptionalCapStrict(raw: string, fieldLabel: string): number | null {
  const trimmed = raw.trim();
  if (!trimmed) return null;
  if (!/^\d+$/.test(trimmed)) {
    throw new Error(`${fieldLabel} must be a non-negative integer (0 = unlimited)`);
  }
  const n = Number.parseInt(trimmed, 10);
  if (!Number.isSafeInteger(n) || n < 0) {
    throw new Error(`${fieldLabel} must be a non-negative integer (0 = unlimited)`);
  }
  return n;
}

export function JobQueueLimitsSection({ canManageSystem, onSaved }: Props) {
  const [loading, setLoading] = useState(true);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [savedMsg, setSavedMsg] = useState<string | null>(null);
  const [status, setStatus] = useState<JobQueueStatus | null>(null);

  const [globalMax, setGlobalMax] = useState("");
  const [defaultUserMax, setDefaultUserMax] = useState("");
  const [defaultUserQueued, setDefaultUserQueued] = useState("");
  const [fairScheduling, setFairScheduling] = useState(true);
  const [overrides, setOverrides] = useState<OverrideRow[]>([]);
  const [queueOverrides, setQueueOverrides] = useState<QueueOverrideRow[]>([]);

  const hydrateFromResponse = (limits: JobQueueLimitsConfig, nextStatus: JobQueueStatus) => {
    setStatus(nextStatus);
    setGlobalMax(
      limits.global_max_concurrent != null ? String(limits.global_max_concurrent) : ""
    );
    setDefaultUserMax(
      limits.default_user_max_concurrent != null ? String(limits.default_user_max_concurrent) : ""
    );
    setDefaultUserQueued(
      limits.default_user_max_queued != null ? String(limits.default_user_max_queued) : ""
    );
    setFairScheduling(limits.fair_scheduling ?? true);

    const keys = Array.from(
      new Set([
        ...Object.keys(limits.per_user_max_concurrent ?? {}),
        ...Object.keys(limits.per_user_max_queued ?? {}),
      ])
    ).sort();
    setOverrides(
      keys.map((key) => ({
        key,
        maxConcurrent:
          limits.per_user_max_concurrent?.[key] != null
            ? String(limits.per_user_max_concurrent[key])
            : "",
        maxQueued:
          limits.per_user_max_queued?.[key] != null
            ? String(limits.per_user_max_queued[key])
            : "",
      }))
    );

    const queueKeys = Array.from(
      new Set([
        ...Object.keys(limits.per_queue_max_concurrent ?? {}),
        ...Object.keys(limits.per_queue_user_max_concurrent ?? {}),
      ])
    ).sort();
    setQueueOverrides(
      queueKeys.map((queue) => ({
        queue,
        maxConcurrent:
          limits.per_queue_max_concurrent?.[queue] != null
            ? String(limits.per_queue_max_concurrent[queue])
            : "",
        perUserMaxConcurrent:
          limits.per_queue_user_max_concurrent?.[queue] != null
            ? String(limits.per_queue_user_max_concurrent[queue])
            : "",
      }))
    );
  };

  const load = async () => {
    setLoading(true);
    setError(null);
    try {
      const res = await api.getJobLimits();
      hydrateFromResponse(res.limits, res.status);
    } catch (e) {
      setError(e instanceof Error ? e.message : "Failed to load job queue limits");
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    void load();
  }, []);

  const handleSave = async () => {
    setSaving(true);
    setError(null);
    setSavedMsg(null);
    try {
      const perUserConcurrent: Record<string, number> = {};
      const perUserQueued: Record<string, number> = {};
      for (const row of overrides) {
        const k = row.key.trim().toLowerCase();
        if (!k) continue;
        const c = parseOptionalCapStrict(row.maxConcurrent, `Max concurrent for '${k}'`);
        if (c != null) perUserConcurrent[k] = c;
        const q = parseOptionalCapStrict(row.maxQueued, `Max queued for '${k}'`);
        if (q != null) perUserQueued[k] = q;
      }

      const perQueueConcurrent: Record<string, number> = {};
      const perQueueUserConcurrent: Record<string, number> = {};
      for (const row of queueOverrides) {
        const q = row.queue.trim().toLowerCase();
        if (!q) continue;
        const c = parseOptionalCapStrict(row.maxConcurrent, `Queue '${q}' max concurrent`);
        if (c != null && c > 0) perQueueConcurrent[q] = c;
        const uc = parseOptionalCapStrict(
          row.perUserMaxConcurrent,
          `Queue '${q}' per-user max concurrent`
        );
        if (uc != null && uc > 0) perQueueUserConcurrent[q] = uc;
      }

      const payload: JobQueueLimitsConfig = {
        global_max_concurrent: parseOptionalCapStrict(globalMax, "Global max concurrent"),
        default_user_max_concurrent: parseOptionalCapStrict(
          defaultUserMax,
          "Default per-user max concurrent"
        ),
        per_user_max_concurrent: perUserConcurrent,
        default_user_max_queued: parseOptionalCapStrict(
          defaultUserQueued,
          "Default per-user max queued"
        ),
        per_user_max_queued: perUserQueued,
        per_queue_max_concurrent: perQueueConcurrent,
        per_queue_user_max_concurrent: perQueueUserConcurrent,
        fair_scheduling: fairScheduling,
      };
      const res = await api.updateJobLimits(payload);
      hydrateFromResponse(res.limits, res.status);
      setSavedMsg("Saved & applied live");
      onSaved?.();
      window.setTimeout(() => setSavedMsg(null), 2500);
    } catch (e) {
      setError(e instanceof Error ? e.message : "Failed to save job queue limits");
    } finally {
      setSaving(false);
    }
  };

  return (
    <section className="space-y-3">
      <div className="flex items-center justify-between gap-2">
        <h3 className="flex items-center gap-1.5 text-[11px] font-semibold uppercase tracking-wider text-zinc-400">
          <Layers className="h-3.5 w-3.5 text-amber-400" />
          Per-User Job Limits & Fair-Use Queue
        </h3>
        <div className="flex items-center gap-2">
          {status && (
            <span className="rounded-full bg-zinc-800 px-2 py-0.5 font-mono text-[10px] text-zinc-300">
              {status.active_total} running · {status.queued_total} queued
            </span>
          )}
          <button
            type="button"
            onClick={() => void load()}
            disabled={loading}
            title="Refresh queue status"
            className="rounded p-1 text-zinc-400 hover:bg-zinc-800 hover:text-zinc-200 disabled:opacity-40"
          >
            <RefreshCw className={`h-3.5 w-3.5 ${loading ? "animate-spin" : ""}`} />
          </button>
        </div>
      </div>

      <p className="text-xs text-zinc-400">
        Cap concurrent running jobs per user (e.g. max 50 running when 2,000 are submitted) and
        dispatch queued jobs fairly across users (least-active + round-robin) so burst submissions
        never starve other users.
      </p>

      {error && (
        <div className="rounded-lg border border-rose-800/60 bg-rose-950/40 px-3 py-2 text-xs text-rose-300">
          {error}
        </div>
      )}

      {status && (status.queues.length > 0 || status.users.length > 0) && (
        <div className="rounded-lg border border-zinc-800 bg-zinc-950/70 p-2.5 space-y-2">
          {status.queues.length > 0 && (
            <div className="space-y-1">
              <div className="text-[10px] font-semibold uppercase tracking-wider text-zinc-500">
                Live Queues
              </div>
              <div className="space-y-1 font-mono text-[11px]">
                {status.queues.map((q) => (
                  <div key={q.queue} className="flex items-center justify-between gap-2">
                    <span className="truncate text-indigo-300">{q.queue}</span>
                    <span className="shrink-0 text-zinc-400">
                      <span className="text-emerald-400">{q.active_jobs}</span>
                      {q.max_concurrent_limit ? `/${q.max_concurrent_limit}` : ""} running ·{" "}
                      <span className={q.queued_jobs > 0 ? "text-amber-300" : "text-zinc-500"}>
                        {q.queued_jobs}
                      </span>{" "}
                      queued
                    </span>
                  </div>
                ))}
              </div>
            </div>
          )}
          {status.users.length > 0 && (
            <div className="space-y-1">
              <div className="text-[10px] font-semibold uppercase tracking-wider text-zinc-500">
                Live User Utilization
              </div>
              <div className="space-y-1 font-mono text-[11px]">
                {status.users.map((u) => (
                  <div
                    key={`${u.queue ?? "default"}:${u.owner_key}`}
                    className="flex items-center justify-between gap-2"
                  >
                    <span className="truncate text-zinc-300" title={u.owner_key}>
                      {u.display_name || u.owner_key}
                      {u.queue && (
                        <span className="ml-1.5 text-[10px] text-indigo-300">[{u.queue}]</span>
                      )}
                    </span>
                    <span className="shrink-0 text-zinc-400">
                      <span className="text-emerald-400">{u.active_jobs}</span>
                      {u.max_concurrent_limit ? `/${u.max_concurrent_limit}` : ""} running ·{" "}
                      <span className={u.queued_jobs > 0 ? "text-amber-300" : "text-zinc-500"}>
                        {u.queued_jobs}
                      </span>
                      {u.max_queued_limit ? `/${u.max_queued_limit}` : ""} queued
                    </span>
                  </div>
                ))}
              </div>
            </div>
          )}
        </div>
      )}

      {canManageSystem ? (
        <div className="rounded-lg border border-zinc-800 bg-zinc-950/70 p-3 space-y-3">
          <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-3">
            <div>
              <label className="mb-1 block text-[11px] text-zinc-400">
                Global Max Running
              </label>
              <input
                type="number"
                min={0}
                value={globalMax}
                onChange={(e) => setGlobalMax(e.target.value)}
                placeholder={
                  status?.effective_global_max_concurrent != null
                    ? `CLI default (${status.effective_global_max_concurrent})`
                    : "CLI default (unlimited)"
                }
                className="w-full rounded border border-zinc-800 bg-zinc-900 px-2.5 py-1.5 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-amber-500/70 focus:outline-none"
              />
              <div className="mt-0.5 text-[10px] text-zinc-500">0 = unlimited, blank = CLI</div>
            </div>
            <div>
              <label className="mb-1 block text-[11px] text-zinc-400">
                Per-User Max Running
              </label>
              <input
                type="number"
                min={0}
                value={defaultUserMax}
                onChange={(e) => setDefaultUserMax(e.target.value)}
                placeholder="e.g. 50 (0 = unlimited)"
                className="w-full rounded border border-zinc-800 bg-zinc-900 px-2.5 py-1.5 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-amber-500/70 focus:outline-none"
              />
              <div className="mt-0.5 text-[10px] text-zinc-500">Excess jobs queue cleanly</div>
            </div>
            <div>
              <label className="mb-1 block text-[11px] text-zinc-400">
                Per-User Max Queued
              </label>
              <input
                type="number"
                min={0}
                value={defaultUserQueued}
                onChange={(e) => setDefaultUserQueued(e.target.value)}
                placeholder="Unlimited (optional)"
                className="w-full rounded border border-zinc-800 bg-zinc-900 px-2.5 py-1.5 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-amber-500/70 focus:outline-none"
              />
              <div className="mt-0.5 text-[10px] text-zinc-500">Blank / 0 = unlimited</div>
            </div>
          </div>

          <label className="flex items-center gap-2 text-xs text-zinc-300 cursor-pointer">
            <input
              type="checkbox"
              checked={fairScheduling}
              onChange={(e) => setFairScheduling(e.target.checked)}
              className="rounded border-zinc-700 bg-zinc-900 text-amber-500 focus:ring-amber-500"
            />
            <span>
              Enable fair-use queue scheduling{" "}
              <span className="text-zinc-500">
                (least-active user first + round-robin tie-breaking)
              </span>
            </span>
          </label>

          {/* Per-User Overrides */}
          <div className="space-y-2 border-t border-zinc-800/80 pt-2.5">
            <div className="flex items-center justify-between">
              <span className="text-[11px] font-medium text-zinc-400">
                Per-User Overrides (User UUID or Username)
              </span>
              <button
                type="button"
                onClick={() =>
                  setOverrides((prev) => [
                    ...prev,
                    { key: "", maxConcurrent: "", maxQueued: "" },
                  ])
                }
                className="inline-flex items-center gap-1 rounded border border-zinc-700 bg-zinc-900 px-2 py-0.5 text-[11px] text-zinc-300 hover:bg-zinc-800"
              >
                <Plus className="h-3 w-3" /> Add Override
              </button>
            </div>
            {overrides.map((row, idx) => (
              <div key={idx} className="grid grid-cols-12 gap-1.5 items-center">
                <input
                  type="text"
                  value={row.key}
                  onChange={(e) =>
                    setOverrides((prev) =>
                      prev.map((r, i) => (i === idx ? { ...r, key: e.target.value } : r))
                    )
                  }
                  placeholder="username or user UUID"
                  className="col-span-5 rounded border border-zinc-800 bg-zinc-900 px-2 py-1 font-mono text-[11px] text-zinc-100 placeholder-zinc-600 focus:border-amber-500/70 focus:outline-none"
                />
                <input
                  type="number"
                  min={1}
                  value={row.maxConcurrent}
                  onChange={(e) =>
                    setOverrides((prev) =>
                      prev.map((r, i) =>
                        i === idx ? { ...r, maxConcurrent: e.target.value } : r
                      )
                    )
                  }
                  placeholder="Max run"
                  className="col-span-3 rounded border border-zinc-800 bg-zinc-900 px-2 py-1 font-mono text-[11px] text-zinc-100 placeholder-zinc-600 focus:border-amber-500/70 focus:outline-none"
                />
                <input
                  type="number"
                  min={1}
                  value={row.maxQueued}
                  onChange={(e) =>
                    setOverrides((prev) =>
                      prev.map((r, i) => (i === idx ? { ...r, maxQueued: e.target.value } : r))
                    )
                  }
                  placeholder="Max queue"
                  className="col-span-3 rounded border border-zinc-800 bg-zinc-900 px-2 py-1 font-mono text-[11px] text-zinc-100 placeholder-zinc-600 focus:border-amber-500/70 focus:outline-none"
                />
                <button
                  type="button"
                  onClick={() => setOverrides((prev) => prev.filter((_, i) => i !== idx))}
                  className="col-span-1 flex justify-center rounded p-1 text-zinc-500 hover:bg-zinc-800 hover:text-rose-400"
                  title="Remove override"
                >
                  <Trash2 className="h-3.5 w-3.5" />
                </button>
              </div>
            ))}
          </div>

          {/* Per-Queue Limits */}
          <div className="space-y-2 border-t border-zinc-800/80 pt-2.5">
            <div className="flex items-center justify-between">
              <span className="text-[11px] font-medium text-zinc-400">
                Per-Queue Concurrency Caps (e.g. gpu, batch)
              </span>
              <button
                type="button"
                onClick={() =>
                  setQueueOverrides((prev) => [
                    ...prev,
                    { queue: "", maxConcurrent: "", perUserMaxConcurrent: "" },
                  ])
                }
                className="inline-flex items-center gap-1 rounded border border-zinc-700 bg-zinc-900 px-2 py-0.5 text-[11px] text-zinc-300 hover:bg-zinc-800"
              >
                <Plus className="h-3 w-3" /> Add Queue Cap
              </button>
            </div>
            {queueOverrides.map((row, idx) => (
              <div key={idx} className="grid grid-cols-12 gap-1.5 items-center">
                <input
                  type="text"
                  value={row.queue}
                  onChange={(e) =>
                    setQueueOverrides((prev) =>
                      prev.map((r, i) => (i === idx ? { ...r, queue: e.target.value } : r))
                    )
                  }
                  placeholder="queue name (e.g. gpu)"
                  className="col-span-5 rounded border border-zinc-800 bg-zinc-900 px-2 py-1 font-mono text-[11px] text-zinc-100 placeholder-zinc-600 focus:border-amber-500/70 focus:outline-none"
                />
                <input
                  type="number"
                  min={1}
                  value={row.maxConcurrent}
                  onChange={(e) =>
                    setQueueOverrides((prev) =>
                      prev.map((r, i) =>
                        i === idx ? { ...r, maxConcurrent: e.target.value } : r
                      )
                    )
                  }
                  placeholder="Queue max"
                  className="col-span-3 rounded border border-zinc-800 bg-zinc-900 px-2 py-1 font-mono text-[11px] text-zinc-100 placeholder-zinc-600 focus:border-amber-500/70 focus:outline-none"
                />
                <input
                  type="number"
                  min={1}
                  value={row.perUserMaxConcurrent}
                  onChange={(e) =>
                    setQueueOverrides((prev) =>
                      prev.map((r, i) =>
                        i === idx ? { ...r, perUserMaxConcurrent: e.target.value } : r
                      )
                    )
                  }
                  placeholder="Per-user"
                  className="col-span-3 rounded border border-zinc-800 bg-zinc-900 px-2 py-1 font-mono text-[11px] text-zinc-100 placeholder-zinc-600 focus:border-amber-500/70 focus:outline-none"
                />
                <button
                  type="button"
                  onClick={() =>
                    setQueueOverrides((prev) => prev.filter((_, i) => i !== idx))
                  }
                  className="col-span-1 flex justify-center rounded p-1 text-zinc-500 hover:bg-zinc-800 hover:text-rose-400"
                  title="Remove queue cap"
                >
                  <Trash2 className="h-3.5 w-3.5" />
                </button>
              </div>
            ))}
          </div>

          <div className="flex items-center justify-between gap-2 pt-1">
            <span className="text-[11px] text-emerald-400">{savedMsg ?? ""}</span>
            <button
              type="button"
              disabled={saving}
              onClick={() => void handleSave()}
              className="inline-flex items-center gap-1.5 rounded-lg bg-amber-500 px-3 py-1.5 text-xs font-semibold text-zinc-950 hover:bg-amber-400 disabled:opacity-50"
            >
              <Save className="h-3.5 w-3.5" />
              {saving ? "Saving…" : "Save Queue Limits"}
            </button>
          </div>
        </div>
      ) : (
        status && (
          <div className="rounded-lg border border-zinc-800 bg-zinc-950/70 p-3 text-xs font-mono space-y-1 text-zinc-300">
            <div className="flex justify-between">
              <span className="text-zinc-500">Per-User Max Running</span>
              <span>
                {status.effective_default_user_max_concurrent
                  ? `${status.effective_default_user_max_concurrent} jobs`
                  : "unlimited"}
              </span>
            </div>
            <div className="flex justify-between">
              <span className="text-zinc-500">Per-User Max Queued</span>
              <span>
                {status.effective_default_user_max_queued
                  ? `${status.effective_default_user_max_queued} jobs`
                  : "unlimited"}
              </span>
            </div>
            <div className="flex justify-between">
              <span className="text-zinc-500">Queue Policy</span>
              <span>{status.fair_scheduling ? "Fair-Use (least-active + RR)" : "FIFO"}</span>
            </div>
          </div>
        )
      )}
    </section>
  );
}
