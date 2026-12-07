import { useCallback, useEffect, useMemo, useState } from "react";
import {
  Activity,
  AlertTriangle,
  BarChart3,
  CheckCircle2,
  Clock,
  Coins,
  Cpu,
  Download,
  Filter,
  FolderGit2,
  Loader2,
  Plus,
  RefreshCw,
  Save,
  ShieldAlert,
  Sparkles,
  Trash2,
  Users,
  X,
} from "lucide-react";
import { api } from "../api";
import type {
  DailyUsagePoint,
  MeResponse,
  SpendLimitsConfig,
  UsageAnalyticsResponse,
  UsageBreakdownRow,
} from "../types";

interface AnalyticsPaneProps {
  me: MeResponse | null;
}

type RangeDays = 7 | 30 | 90 | 180;
type ChartMetric = "cost" | "jobs" | "tokens";

function formatUsd(val: number): string {
  if (val === 0) return "$0.00";
  if (val < 0.01) return `$${val.toFixed(4)}`;
  return `$${val.toFixed(2)}`;
}

function formatTokens(val: number): string {
  if (val >= 1_000_000_000) return `${(val / 1_000_000_000).toFixed(2)}B`;
  if (val >= 1_000_000) return `${(val / 1_000_000).toFixed(2)}M`;
  if (val >= 1_000) return `${(val / 1_000).toFixed(1)}k`;
  return String(val);
}

function formatDuration(secs?: number | null): string {
  if (secs == null || !Number.isFinite(secs)) return "—";
  const rounded = Math.round(secs);
  if (rounded < 60) return `${rounded}s`;
  const m = Math.floor(rounded / 60);
  const s = rounded % 60;
  return `${m}m ${s}s`;
}

function BreakdownCard({
  title,
  icon,
  rows,
  activeKey,
  onSelect,
}: {
  title: string;
  icon: React.ReactNode;
  rows: UsageBreakdownRow[];
  activeKey: string;
  onSelect: (key: string) => void;
}) {
  const maxCost = useMemo(
    () => Math.max(...rows.map((r) => r.cost_usd), 0.0001),
    [rows]
  );
  const maxJobs = useMemo(() => Math.max(...rows.map((r) => r.jobs), 1), [rows]);

  return (
    <div className="flex flex-col rounded-xl border border-zinc-800/90 bg-zinc-900/40">
      <div className="flex items-center justify-between border-b border-zinc-800/80 px-4 py-3">
        <div className="flex items-center gap-2">
          {icon}
          <h3 className="text-xs font-semibold uppercase tracking-wider text-zinc-200">
            {title}
          </h3>
        </div>
        <span className="text-[11px] text-zinc-500">{rows.length}</span>
      </div>

      {rows.length === 0 ? (
        <div className="px-4 py-8 text-center text-xs text-zinc-500">
          No jobs recorded in this time window.
        </div>
      ) : (
        <div className="divide-y divide-zinc-800/60 overflow-x-auto">
          <table className="w-full text-left text-xs">
            <thead>
              <tr className="border-b border-zinc-800/70 text-[10px] uppercase tracking-wider text-zinc-500">
                <th className="px-4 py-2 font-medium">Name</th>
                <th className="px-2 py-2 text-right font-medium">Jobs</th>
                <th className="px-2 py-2 text-right font-medium">Success</th>
                <th className="px-2 py-2 text-right font-medium">Tokens</th>
                <th className="px-2 py-2 text-right font-medium">Avg Time</th>
                <th className="px-4 py-2 text-right font-medium">Spend</th>
              </tr>
            </thead>
            <tbody className="divide-y divide-zinc-800/50">
              {rows.slice(0, 12).map((row) => {
                const isSelected = activeKey === row.key;
                const barPct =
                  row.cost_usd > 0
                    ? Math.min(100, (row.cost_usd / maxCost) * 100)
                    : Math.min(100, (row.jobs / maxJobs) * 100);
                return (
                  <tr
                    key={row.key}
                    onClick={() => onSelect(isSelected ? "" : row.key)}
                    className={`cursor-pointer transition ${
                      isSelected
                        ? "bg-amber-500/15"
                        : "hover:bg-zinc-800/50"
                    }`}
                    title={`Click to filter by ${row.label} (${row.key})`}
                  >
                    <td className="max-w-[200px] px-4 py-2.5">
                      <div className="truncate font-medium text-zinc-100">{row.label}</div>
                      <div className="mt-1 h-1 w-full overflow-hidden rounded-full bg-zinc-800">
                        <div
                          className={`h-full rounded-full ${
                            isSelected ? "bg-amber-400" : "bg-amber-500/60"
                          }`}
                          style={{ width: `${Math.max(4, barPct)}%` }}
                        />
                      </div>
                    </td>
                    <td className="px-2 py-2.5 text-right font-mono text-zinc-200">{row.jobs}</td>
                    <td className="px-2 py-2.5 text-right font-mono">
                      <span
                        className={
                          row.succeeded + row.failed + row.cancelled === 0
                            ? "text-zinc-500"
                            : row.success_rate_pct >= 80
                            ? "text-emerald-400"
                            : row.success_rate_pct >= 50
                            ? "text-amber-300"
                            : "text-rose-400"
                        }
                      >
                        {row.succeeded + row.failed + row.cancelled === 0
                          ? "—"
                          : `${row.success_rate_pct.toFixed(0)}%`}
                      </span>
                    </td>
                    <td className="px-2 py-2.5 text-right font-mono text-zinc-300">
                      {formatTokens(row.input_tokens + row.output_tokens)}
                    </td>
                    <td className="px-2 py-2.5 text-right font-mono text-zinc-400">
                      {formatDuration(row.avg_duration_secs)}
                    </td>
                    <td className="px-4 py-2.5 text-right font-mono font-semibold text-amber-300">
                      {formatUsd(row.cost_usd)}
                    </td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        </div>
      )}
    </div>
  );
}

export function AnalyticsPane({ me }: AnalyticsPaneProps) {
  const [days, setDays] = useState<RangeDays>(30);
  const [repoFilter, setRepoFilter] = useState("");
  const [agentFilter, setAgentFilter] = useState("");
  const [modelFilter, setModelFilter] = useState("");
  const [chartMetric, setChartMetric] = useState<ChartMetric>("cost");
  const [hoveredDay, setHoveredDay] = useState<DailyUsagePoint | null>(null);

  const [report, setReport] = useState<UsageAnalyticsResponse | null>(null);
  const [loading, setLoading] = useState(true);
  const [exporting, setExporting] = useState(false);
  const [error, setError] = useState<string | null>(null);

  // Spend limits editor state
  const [limitsOpen, setLimitsOpen] = useState(false);
  const [limitsSaving, setLimitsSaving] = useState(false);
  const [limitsSavedMsg, setLimitsSavedMsg] = useState<string | null>(null);
  const [globalCapInput, setGlobalCapInput] = useState("");
  const [defaultUserCapInput, setDefaultUserCapInput] = useState("");
  const [warnPctInput, setWarnPctInput] = useState("80");
  const [overrideRows, setOverrideRows] = useState<{ key: string; value: string }[]>([]);

  const isAdmin = me?.permissions.can_manage_system ?? false;

  const fetchAnalytics = useCallback(async () => {
    setLoading(true);
    try {
      const data = await api.usageAnalytics({
        days,
        repo: repoFilter || undefined,
        agent: agentFilter || undefined,
        model: modelFilter || undefined,
      });
      setReport(data);
      setError(null);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to load usage analytics");
    } finally {
      setLoading(false);
    }
  }, [days, repoFilter, agentFilter, modelFilter]);

  const loadSpendLimits = useCallback(async () => {
    try {
      const res = await api.getSpendLimits();
      setGlobalCapInput(
        res.limits.global_monthly_usd != null ? String(res.limits.global_monthly_usd) : ""
      );
      setDefaultUserCapInput(
        res.limits.default_user_monthly_usd != null
          ? String(res.limits.default_user_monthly_usd)
          : ""
      );
      setWarnPctInput(String(res.limits.warn_threshold_pct ?? 80));
      setOverrideRows(
        Object.entries(res.limits.per_user_monthly_usd ?? {}).map(([k, v]) => ({
          key: k,
          value: String(v),
        }))
      );
    } catch {
      // ignore if endpoint unavailable
    }
  }, []);

  useEffect(() => {
    fetchAnalytics();
  }, [fetchAnalytics]);

  useEffect(() => {
    loadSpendLimits();
  }, [loadSpendLimits]);

  const handleSaveLimits = async (e: React.FormEvent) => {
    e.preventDefault();
    setLimitsSaving(true);
    setLimitsSavedMsg(null);
    setError(null);
    try {
      const perUser: Record<string, number> = {};
      for (const row of overrideRows) {
        const k = row.key.trim();
        const v = Number(row.value);
        if (k && Number.isFinite(v) && v > 0) {
          perUser[k] = v;
        }
      }
      const cfg: SpendLimitsConfig = {
        global_monthly_usd: globalCapInput.trim() ? Number(globalCapInput) : null,
        default_user_monthly_usd: defaultUserCapInput.trim() ? Number(defaultUserCapInput) : null,
        per_user_monthly_usd: perUser,
        warn_threshold_pct: warnPctInput.trim() ? Number(warnPctInput) : 80,
      };
      const updated = await api.updateSpendLimits(cfg);
      setReport((prev) => (prev ? { ...prev, monthly_spend: updated.status } : prev));
      setLimitsSavedMsg("Monthly spend limits saved.");
      await loadSpendLimits();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to save spend limits");
    } finally {
      setLimitsSaving(false);
    }
  };

  const handleExportCsv = async () => {
    setExporting(true);
    try {
      await api.downloadUsageAnalyticsCsv({
        days,
        repo: repoFilter || undefined,
        agent: agentFilter || undefined,
        model: modelFilter || undefined,
      });
    } catch (err) {
      setError(err instanceof Error ? err.message : "CSV export failed");
    } finally {
      setExporting(false);
    }
  };

  const hasFilters = Boolean(repoFilter || agentFilter || modelFilter);

  const chartMax = useMemo(() => {
    if (!report || report.daily.length === 0) return 1;
    if (chartMetric === "cost") {
      return Math.max(...report.daily.map((d) => d.cost_usd), 0.0001);
    }
    if (chartMetric === "jobs") {
      return Math.max(...report.daily.map((d) => d.jobs), 1);
    }
    return Math.max(...report.daily.map((d) => d.input_tokens + d.output_tokens), 1);
  }, [report, chartMetric]);

  const spend = report?.monthly_spend;
  const hasAnyBudget = Boolean(spend?.global_limit_usd || spend?.user_limit_usd);

  return (
    <div className="flex min-h-0 flex-1 flex-col overflow-y-auto bg-zinc-950 text-zinc-100">
      <div className="mx-auto w-full max-w-7xl space-y-5 p-6">
        {/* Top Toolbar */}
        <div className="flex flex-wrap items-center justify-between gap-3 border-b border-zinc-800/80 pb-4">
          <div>
            <h1 className="flex items-center gap-2 text-lg font-semibold text-zinc-100">
              <BarChart3 className="h-5 w-5 text-amber-400" />
              Cost, Usage &amp; Agent Analytics
            </h1>
            <p className="mt-0.5 text-xs text-zinc-400">
              Track spend, token consumption, run reliability, and enforce monthly USD budget caps.
            </p>
          </div>

          <div className="flex flex-wrap items-center gap-2">
            {/* Time Range Pills */}
            <div className="inline-flex items-center rounded-lg border border-zinc-800 bg-zinc-900/80 p-0.5 text-xs">
              {([7, 30, 90, 180] as RangeDays[]).map((d) => (
                <button
                  key={d}
                  type="button"
                  onClick={() => setDays(d)}
                  className={`rounded-md px-2.5 py-1 font-medium transition ${
                    days === d
                      ? "bg-amber-500 text-zinc-950"
                      : "text-zinc-400 hover:text-zinc-200"
                  }`}
                >
                  {d}d
                </button>
              ))}
            </div>

            <button
              type="button"
              onClick={() => setLimitsOpen((v) => !v)}
              className={`inline-flex items-center gap-1.5 rounded-lg border px-3 py-1.5 text-xs font-medium transition ${
                spend?.global_exceeded || spend?.user_exceeded
                  ? "border-rose-500/50 bg-rose-500/15 text-rose-200"
                  : limitsOpen
                  ? "border-amber-500/50 bg-amber-500/15 text-amber-300"
                  : "border-zinc-800 bg-zinc-900 text-zinc-300 hover:border-zinc-700"
              }`}
            >
              <ShieldAlert className="h-3.5 w-3.5" />
              <span>Spend Caps</span>
            </button>

            <button
              type="button"
              disabled={exporting || !report}
              onClick={handleExportCsv}
              className="inline-flex items-center gap-1.5 rounded-lg border border-zinc-800 bg-zinc-900 px-3 py-1.5 text-xs font-medium text-zinc-300 hover:border-zinc-700 hover:text-zinc-100 disabled:opacity-50"
            >
              {exporting ? (
                <Loader2 className="h-3.5 w-3.5 animate-spin" />
              ) : (
                <Download className="h-3.5 w-3.5" />
              )}
              <span>Export CSV</span>
            </button>

            <button
              type="button"
              onClick={fetchAnalytics}
              className="inline-flex items-center gap-1.5 rounded-lg border border-zinc-800 bg-zinc-900 px-2.5 py-1.5 text-xs text-zinc-300 hover:border-zinc-700"
              title="Refresh analytics"
            >
              <RefreshCw className={`h-3.5 w-3.5 ${loading ? "animate-spin" : ""}`} />
            </button>
          </div>
        </div>

        {error && (
          <div className="flex items-center gap-2 rounded-lg border border-rose-500/40 bg-rose-500/10 px-3.5 py-2.5 text-xs text-rose-200">
            <AlertTriangle className="h-4 w-4 shrink-0 text-rose-400" />
            <span className="flex-1">{error}</span>
            <button type="button" onClick={() => setError(null)}>
              <X className="h-3.5 w-3.5" />
            </button>
          </div>
        )}

        {/* Active Drill-Down Filters */}
        {hasFilters && (
          <div className="flex flex-wrap items-center gap-2 rounded-lg border border-amber-500/30 bg-amber-500/10 px-3 py-2 text-xs">
            <span className="inline-flex items-center gap-1 font-medium text-amber-300">
              <Filter className="h-3.5 w-3.5" />
              Active Filters:
            </span>
            {repoFilter && (
              <button
                type="button"
                onClick={() => setRepoFilter("")}
                className="inline-flex items-center gap-1 rounded border border-amber-500/40 bg-zinc-950 px-2 py-0.5 font-mono text-[11px] text-zinc-200"
              >
                repo: {repoFilter}
                <X className="h-3 w-3 text-zinc-400" />
              </button>
            )}
            {agentFilter && (
              <button
                type="button"
                onClick={() => setAgentFilter("")}
                className="inline-flex items-center gap-1 rounded border border-amber-500/40 bg-zinc-950 px-2 py-0.5 font-mono text-[11px] text-zinc-200"
              >
                agent: {agentFilter}
                <X className="h-3 w-3 text-zinc-400" />
              </button>
            )}
            {modelFilter && (
              <button
                type="button"
                onClick={() => setModelFilter("")}
                className="inline-flex items-center gap-1 rounded border border-amber-500/40 bg-zinc-950 px-2 py-0.5 font-mono text-[11px] text-zinc-200"
              >
                model: {modelFilter}
                <X className="h-3 w-3 text-zinc-400" />
              </button>
            )}
            <button
              type="button"
              onClick={() => {
                setRepoFilter("");
                setAgentFilter("");
                setModelFilter("");
              }}
              className="ml-auto text-[11px] text-amber-300 hover:underline"
            >
              Clear all
            </button>
          </div>
        )}

        {/* Live Monthly Budget Utilization Bar (shown whenever caps exist or panel opened) */}
        {spend && (hasAnyBudget || limitsOpen) && (
          <div className="rounded-xl border border-zinc-800/90 bg-zinc-900/50 p-4 space-y-3">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div className="flex items-center gap-2 text-xs font-semibold text-zinc-200">
                <Coins className="h-4 w-4 text-amber-400" />
                <span>Monthly USD Spend Guardrails ({spend.month})</span>
              </div>
              <span className="text-[11px] text-zinc-400">
                Warning threshold: {spend.warn_threshold_pct.toFixed(0)}%
              </span>
            </div>

            <div className="grid grid-cols-1 gap-3 md:grid-cols-2">
              {/* Global Budget Bar */}
              <div className="rounded-lg border border-zinc-800 bg-zinc-950/80 p-3">
                <div className="flex items-center justify-between text-xs">
                  <span className="text-zinc-400">Global Monthly Spend</span>
                  <span className="font-mono font-semibold text-zinc-100">
                    {formatUsd(spend.global_spent_usd)}
                    {spend.global_limit_usd != null
                      ? ` / ${formatUsd(spend.global_limit_usd)}`
                      : " (unlimited)"}
                  </span>
                </div>
                {spend.global_pct != null && (
                  <>
                    <div className="mt-2 h-2 w-full overflow-hidden rounded-full bg-zinc-800">
                      <div
                        className={`h-full rounded-full transition-all ${
                          spend.global_exceeded
                            ? "bg-rose-500"
                            : spend.global_pct >= spend.warn_threshold_pct
                            ? "bg-amber-400"
                            : "bg-emerald-500"
                        }`}
                        style={{ width: `${Math.min(100, Math.max(2, spend.global_pct))}%` }}
                      />
                    </div>
                    <div className="mt-1 flex items-center justify-between text-[11px]">
                      <span
                        className={
                          spend.global_exceeded
                            ? "font-semibold text-rose-400"
                            : spend.global_pct >= spend.warn_threshold_pct
                            ? "text-amber-300"
                            : "text-zinc-500"
                        }
                      >
                        {spend.global_exceeded
                          ? "Limit reached — new job launches blocked"
                          : `${spend.global_pct.toFixed(1)}% of monthly cap`}
                      </span>
                    </div>
                  </>
                )}
              </div>

              {/* Current User Budget Bar */}
              <div className="rounded-lg border border-zinc-800 bg-zinc-950/80 p-3">
                <div className="flex items-center justify-between text-xs">
                  <span className="text-zinc-400">
                    Your Monthly Spend ({me?.user.display_name ?? "Operator"})
                  </span>
                  <span className="font-mono font-semibold text-zinc-100">
                    {formatUsd(spend.user_spent_usd)}
                    {spend.user_limit_usd != null
                      ? ` / ${formatUsd(spend.user_limit_usd)}`
                      : " (unlimited)"}
                  </span>
                </div>
                {spend.user_pct != null && (
                  <>
                    <div className="mt-2 h-2 w-full overflow-hidden rounded-full bg-zinc-800">
                      <div
                        className={`h-full rounded-full transition-all ${
                          spend.user_exceeded
                            ? "bg-rose-500"
                            : spend.user_pct >= spend.warn_threshold_pct
                            ? "bg-amber-400"
                            : "bg-sky-400"
                        }`}
                        style={{ width: `${Math.min(100, Math.max(2, spend.user_pct))}%` }}
                      />
                    </div>
                    <div className="mt-1 flex items-center justify-between text-[11px]">
                      <span
                        className={
                          spend.user_exceeded
                            ? "font-semibold text-rose-400"
                            : spend.user_pct >= spend.warn_threshold_pct
                            ? "text-amber-300"
                            : "text-zinc-500"
                        }
                      >
                        {spend.user_exceeded
                          ? "User limit reached — new job launches blocked"
                          : `${spend.user_pct.toFixed(1)}% of personal monthly cap`}
                      </span>
                    </div>
                  </>
                )}
              </div>
            </div>

            {/* Admin Spend Limits Config Form */}
            {limitsOpen && (
              <form
                onSubmit={handleSaveLimits}
                className="border-t border-zinc-800/80 pt-3 space-y-3"
              >
                <div className="grid grid-cols-1 gap-3 sm:grid-cols-3">
                  <div>
                    <label className="mb-1 block text-[11px] font-medium text-zinc-400">
                      Global Monthly Cap (USD, blank = unlimited)
                    </label>
                    <input
                      type="number"
                      min={0}
                      step={1}
                      disabled={!isAdmin}
                      value={globalCapInput}
                      onChange={(e) => setGlobalCapInput(e.target.value)}
                      placeholder="e.g. 500"
                      className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-amber-500/60 focus:outline-none disabled:opacity-60"
                    />
                  </div>
                  <div>
                    <label className="mb-1 block text-[11px] font-medium text-zinc-400">
                      Default Per-User Monthly Cap (USD)
                    </label>
                    <input
                      type="number"
                      min={0}
                      step={1}
                      disabled={!isAdmin}
                      value={defaultUserCapInput}
                      onChange={(e) => setDefaultUserCapInput(e.target.value)}
                      placeholder="e.g. 100"
                      className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-amber-500/60 focus:outline-none disabled:opacity-60"
                    />
                  </div>
                  <div>
                    <label className="mb-1 block text-[11px] font-medium text-zinc-400">
                      Warning Threshold (%)
                    </label>
                    <input
                      type="number"
                      min={1}
                      max={100}
                      step={1}
                      disabled={!isAdmin}
                      value={warnPctInput}
                      onChange={(e) => setWarnPctInput(e.target.value)}
                      className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 font-mono text-xs text-zinc-100 focus:border-amber-500/60 focus:outline-none disabled:opacity-60"
                    />
                  </div>
                </div>

                <div className="space-y-2">
                  <div className="flex items-center justify-between">
                    <span className="text-[11px] font-medium text-zinc-400">
                      Per-User Monthly Overrides (User ID or Username → USD)
                    </span>
                    {isAdmin && (
                      <button
                        type="button"
                        onClick={() =>
                          setOverrideRows((prev) => [...prev, { key: "", value: "" }])
                        }
                        className="inline-flex items-center gap-1 rounded border border-zinc-800 bg-zinc-950 px-2 py-1 text-[11px] text-zinc-300 hover:border-zinc-700"
                      >
                        <Plus className="h-3 w-3" />
                        Add Override
                      </button>
                    )}
                  </div>
                  {overrideRows.map((row, idx) => (
                    <div key={idx} className="flex items-center gap-2">
                      <input
                        type="text"
                        disabled={!isAdmin}
                        value={row.key}
                        onChange={(e) =>
                          setOverrideRows((prev) =>
                            prev.map((r, i) => (i === idx ? { ...r, key: e.target.value } : r))
                          )
                        }
                        placeholder="user UUID or username"
                        className="flex-1 rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-amber-500/60 focus:outline-none disabled:opacity-60"
                      />
                      <input
                        type="number"
                        min={0}
                        step={1}
                        disabled={!isAdmin}
                        value={row.value}
                        onChange={(e) =>
                          setOverrideRows((prev) =>
                            prev.map((r, i) => (i === idx ? { ...r, value: e.target.value } : r))
                          )
                        }
                        placeholder="USD"
                        className="w-28 rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-amber-500/60 focus:outline-none disabled:opacity-60"
                      />
                      {isAdmin && (
                        <button
                          type="button"
                          onClick={() =>
                            setOverrideRows((prev) => prev.filter((_, i) => i !== idx))
                          }
                          className="rounded p-1.5 text-zinc-500 hover:bg-zinc-800 hover:text-rose-400"
                        >
                          <Trash2 className="h-3.5 w-3.5" />
                        </button>
                      )}
                    </div>
                  ))}
                </div>

                <div className="flex items-center justify-between pt-1">
                  <div className="text-[11px] text-zinc-500">
                    {!isAdmin
                      ? "Admin / Operator role required to modify spend caps."
                      : limitsSavedMsg && (
                          <span className="text-emerald-400">{limitsSavedMsg}</span>
                        )}
                  </div>
                  {isAdmin && (
                    <button
                      type="submit"
                      disabled={limitsSaving}
                      className="inline-flex items-center gap-1.5 rounded-md bg-amber-500 px-3 py-1.5 text-xs font-semibold text-zinc-950 hover:bg-amber-400 disabled:opacity-50"
                    >
                      {limitsSaving ? (
                        <Loader2 className="h-3.5 w-3.5 animate-spin" />
                      ) : (
                        <Save className="h-3.5 w-3.5" />
                      )}
                      <span>Save Spend Caps</span>
                    </button>
                  )}
                </div>
              </form>
            )}
          </div>
        )}

        {loading && !report ? (
          <div className="flex items-center justify-center py-20 text-xs text-zinc-500">
            <Loader2 className="mr-2 h-4 w-4 animate-spin" />
            Aggregating usage analytics…
          </div>
        ) : report ? (
          <>
            {/* 4 KPI Summary Cards */}
            <div className="grid grid-cols-1 gap-3 sm:grid-cols-2 xl:grid-cols-4">
              <div className="rounded-xl border border-zinc-800/90 bg-zinc-900/40 p-4">
                <div className="flex items-center justify-between text-xs text-zinc-400">
                  <span>Total Spend ({report.days}d)</span>
                  <Coins className="h-4 w-4 text-amber-400" />
                </div>
                <div className="mt-2 font-mono text-2xl font-bold text-amber-300">
                  {formatUsd(report.totals.total_cost_usd)}
                </div>
                <div className="mt-1 text-[11px] text-zinc-500">
                  Avg {formatUsd(report.totals.avg_cost_per_job_usd)} / job
                </div>
              </div>

              <div className="rounded-xl border border-zinc-800/90 bg-zinc-900/40 p-4">
                <div className="flex items-center justify-between text-xs text-zinc-400">
                  <span>Total Tokens</span>
                  <Sparkles className="h-4 w-4 text-sky-400" />
                </div>
                <div className="mt-2 font-mono text-2xl font-bold text-zinc-100">
                  {formatTokens(report.totals.total_tokens)}
                </div>
                <div className="mt-1 font-mono text-[11px] text-zinc-500">
                  {formatTokens(report.totals.input_tokens)} in ·{" "}
                  {formatTokens(report.totals.output_tokens)} out
                </div>
              </div>

              <div className="rounded-xl border border-zinc-800/90 bg-zinc-900/40 p-4">
                <div className="flex items-center justify-between text-xs text-zinc-400">
                  <span>Jobs &amp; Success Rate</span>
                  <CheckCircle2 className="h-4 w-4 text-emerald-400" />
                </div>
                <div className="mt-2 flex items-baseline gap-2">
                  <span className="font-mono text-2xl font-bold text-zinc-100">
                    {report.totals.total_jobs}
                  </span>
                  <span className="font-mono text-sm font-semibold text-emerald-400">
                    {report.totals.succeeded_jobs +
                      report.totals.failed_jobs +
                      report.totals.cancelled_jobs >
                    0
                      ? `${report.totals.success_rate_pct.toFixed(1)}%`
                      : "—"}
                  </span>
                </div>
                <div className="mt-1 flex flex-wrap gap-2 text-[11px]">
                  <span className="text-emerald-400">{report.totals.succeeded_jobs} ok</span>
                  <span className="text-rose-400">{report.totals.failed_jobs} failed</span>
                  <span className="text-zinc-500">{report.totals.cancelled_jobs} cancelled</span>
                  {report.totals.active_jobs > 0 && (
                    <span className="text-amber-300">{report.totals.active_jobs} active</span>
                  )}
                </div>
              </div>

              <div className="rounded-xl border border-zinc-800/90 bg-zinc-900/40 p-4">
                <div className="flex items-center justify-between text-xs text-zinc-400">
                  <span>Avg Duration &amp; Turns</span>
                  <Clock className="h-4 w-4 text-zinc-400" />
                </div>
                <div className="mt-2 font-mono text-2xl font-bold text-zinc-100">
                  {formatDuration(report.totals.avg_duration_secs)}
                </div>
                <div className="mt-1 text-[11px] text-zinc-500">
                  {report.totals.total_turns.toLocaleString()} total agent turns
                </div>
              </div>
            </div>

            {/* Daily Trend Bar Chart */}
            <div className="rounded-xl border border-zinc-800/90 bg-zinc-900/40 p-4">
              <div className="flex flex-wrap items-center justify-between gap-2 pb-3">
                <div>
                  <h2 className="text-xs font-semibold uppercase tracking-wider text-zinc-200">
                    Daily Trend ({report.days} days)
                  </h2>
                  <p className="mt-0.5 text-[11px] text-zinc-400">
                    {hoveredDay ? (
                      <span className="font-mono text-zinc-200">
                        {hoveredDay.day} · {formatUsd(hoveredDay.cost_usd)} · {hoveredDay.jobs} job
                        {hoveredDay.jobs === 1 ? "" : "s"} ({hoveredDay.succeeded} ok /{" "}
                        {hoveredDay.failed} failed) ·{" "}
                        {formatTokens(hoveredDay.input_tokens + hoveredDay.output_tokens)} tokens
                      </span>
                    ) : (
                      "Hover any bar to inspect daily spend, job outcomes, and token volume."
                    )}
                  </p>
                </div>

                <div className="inline-flex items-center rounded-lg border border-zinc-800 bg-zinc-950 p-0.5 text-[11px]">
                  {(
                    [
                      { id: "cost", label: "Spend ($)" },
                      { id: "jobs", label: "Jobs" },
                      { id: "tokens", label: "Tokens" },
                    ] as const
                  ).map((m) => (
                    <button
                      key={m.id}
                      type="button"
                      onClick={() => setChartMetric(m.id)}
                      className={`rounded-md px-2.5 py-1 font-medium transition ${
                        chartMetric === m.id
                          ? "bg-zinc-800 text-amber-300"
                          : "text-zinc-400 hover:text-zinc-200"
                      }`}
                    >
                      {m.label}
                    </button>
                  ))}
                </div>
              </div>

              <div className="mt-2 flex h-44 items-end gap-0.5 rounded-lg border border-zinc-800/70 bg-zinc-950/70 px-3 pt-4 pb-2">
                {report.daily.map((d) => {
                  const val =
                    chartMetric === "cost"
                      ? d.cost_usd
                      : chartMetric === "jobs"
                      ? d.jobs
                      : d.input_tokens + d.output_tokens;
                  const heightPct = val > 0 ? Math.max(4, (val / chartMax) * 100) : 0;
                  const isHovered = hoveredDay?.day === d.day;

                  return (
                    <div
                      key={d.day}
                      onMouseEnter={() => setHoveredDay(d)}
                      onMouseLeave={() => setHoveredDay(null)}
                      className="group flex h-full flex-1 flex-col items-center justify-end"
                    >
                      {chartMetric === "jobs" && d.jobs > 0 ? (
                        <div
                          className={`flex w-full max-w-[26px] flex-col-reverse overflow-hidden rounded-t-sm transition ${
                            isHovered ? "ring-1 ring-amber-400" : ""
                          }`}
                          style={{ height: `${heightPct}%` }}
                        >
                          {d.succeeded > 0 && (
                            <div
                              className="w-full bg-emerald-500/85"
                              style={{ height: `${(d.succeeded / d.jobs) * 100}%` }}
                            />
                          )}
                          {d.failed > 0 && (
                            <div
                              className="w-full bg-rose-500/85"
                              style={{ height: `${(d.failed / d.jobs) * 100}%` }}
                            />
                          )}
                          {d.jobs - d.succeeded - d.failed > 0 && (
                            <div
                              className="w-full bg-zinc-500/80"
                              style={{
                                height: `${((d.jobs - d.succeeded - d.failed) / d.jobs) * 100}%`,
                              }}
                            />
                          )}
                        </div>
                      ) : (
                        <div
                          className={`w-full max-w-[26px] rounded-t-sm transition ${
                            val === 0
                              ? "h-[2px] bg-zinc-800/70"
                              : chartMetric === "cost"
                              ? isHovered
                                ? "bg-amber-400"
                                : "bg-amber-500/80"
                              : isHovered
                              ? "bg-sky-300"
                              : "bg-sky-500/80"
                          }`}
                          style={val > 0 ? { height: `${heightPct}%` } : undefined}
                        />
                      )}
                    </div>
                  );
                })}
              </div>

              {report.daily.length > 0 && (
                <div className="mt-1.5 flex items-center justify-between font-mono text-[10px] text-zinc-500">
                  <span>{report.daily[0]?.day}</span>
                  {report.daily.length > 2 && (
                    <span>{report.daily[Math.floor(report.daily.length / 2)]?.day}</span>
                  )}
                  <span>{report.daily[report.daily.length - 1]?.day}</span>
                </div>
              )}
            </div>

            {/* 2×2 Breakdown Tables */}
            <div className="grid grid-cols-1 gap-4 lg:grid-cols-2">
              <BreakdownCard
                title="By Model"
                icon={<Sparkles className="h-4 w-4 text-amber-400" />}
                rows={report.by_model}
                activeKey={modelFilter}
                onSelect={setModelFilter}
              />
              <BreakdownCard
                title="By Agent / Runtime Plugin"
                icon={<Cpu className="h-4 w-4 text-sky-400" />}
                rows={report.by_agent}
                activeKey={agentFilter}
                onSelect={setAgentFilter}
              />
              <BreakdownCard
                title="By Repository"
                icon={<FolderGit2 className="h-4 w-4 text-emerald-400" />}
                rows={report.by_repo}
                activeKey={repoFilter}
                onSelect={setRepoFilter}
              />
              <BreakdownCard
                title="By User"
                icon={<Users className="h-4 w-4 text-violet-400" />}
                rows={report.by_user}
                activeKey=""
                onSelect={() => {}}
              />
            </div>

            <div className="flex items-center gap-1.5 text-[11px] text-zinc-500">
              <Activity className="h-3.5 w-3.5" />
              <span>
                Tip: Click any Model, Agent/Plugin, or Repository row above to filter the entire
                analytics dashboard and CSV export.
              </span>
            </div>
          </>
        ) : null}
      </div>
    </div>
  );
}
