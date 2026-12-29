import { useEffect, useState } from "react";
import { CheckCircle2, GitFork, Loader2 } from "lucide-react";
import { api } from "../api";
import type { AutoSpawnConfig } from "../types";

interface Props {
  canManageSystem: boolean;
  onSaved?: () => void;
}

const DEFAULT_CFG: AutoSpawnConfig = {
  default_enabled: false,
  default_max_depth: 2,
  default_max_children: 3,
  hard_max_depth: 5,
  hard_max_children: 10,
  auto_spawn_on_completion: true,
  auto_spawn_next_project_task: true,
  auto_commit_to_branch: true,
};

export function AutoSpawnSection({ canManageSystem, onSaved }: Props) {
  const [cfg, setCfg] = useState<AutoSpawnConfig>(DEFAULT_CFG);
  const [loading, setLoading] = useState(true);
  const [saving, setSaving] = useState(false);
  const [msg, setMsg] = useState<string | null>(null);
  const [err, setErr] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    setLoading(true);
    api
      .getAutoSpawnSettings()
      .then((res) => {
        if (!cancelled) setCfg(res.config);
      })
      .catch((e) => {
        if (!cancelled) {
          setErr(e instanceof Error ? e.message : "Failed to load auto-create job settings");
        }
      })
      .finally(() => {
        if (!cancelled) setLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, []);

  const handleSave = async () => {
    setSaving(true);
    setMsg(null);
    setErr(null);
    try {
      const res = await api.updateAutoSpawnSettings(cfg);
      setCfg(res.config);
      setMsg("Auto-create job settings saved");
      window.setTimeout(() => setMsg(null), 4000);
      onSaved?.();
    } catch (e) {
      setErr(e instanceof Error ? e.message : "Failed to save auto-create job settings");
    } finally {
      setSaving(false);
    }
  };

  return (
    <section className="space-y-3 rounded-xl border border-zinc-800 bg-zinc-950/70 p-4">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="flex items-center gap-2">
          <GitFork className="h-4 w-4 text-emerald-400" />
          <h3 className="text-[11px] font-semibold uppercase tracking-wider text-zinc-400">
            Auto-Create Jobs (Autonomous Spawning)
          </h3>
        </div>
        <span
          className={`rounded-full px-2 py-0.5 text-[10px] font-medium ${
            cfg.default_enabled
              ? "bg-emerald-950/80 text-emerald-300"
              : "bg-zinc-800 text-zinc-400"
          }`}
        >
          {cfg.default_enabled ? "Default ON" : "Opt-in per job"}
        </span>
      </div>
      <p className="text-xs text-zinc-500">
        When enabled on a job, agents can spawn independent child jobs mid-run via{" "}
        <code className="text-zinc-300">spawn_job</code> /{" "}
        <code className="text-zinc-300">burl spawn-job</code>, and completed jobs can automatically
        launch extracted Suggested Actions or the next Todo task in their Project — bounded by depth
        and child caps.
      </p>

      {loading ? (
        <div className="inline-flex items-center gap-2 text-xs text-zinc-400">
          <Loader2 className="h-3.5 w-3.5 animate-spin" />
          Loading…
        </div>
      ) : (
        <div className="space-y-3">
          <label className="flex cursor-pointer items-start gap-2.5 text-xs text-zinc-200">
            <input
              type="checkbox"
              disabled={!canManageSystem}
              checked={cfg.default_enabled}
              onChange={(e) => setCfg((prev) => ({ ...prev, default_enabled: e.target.checked }))}
              className="mt-0.5 h-3.5 w-3.5 rounded border-zinc-700 bg-zinc-900 accent-emerald-500"
            />
            <span>
              <strong className="font-medium">Enable Auto-Create Jobs by default</strong>{" "}
              <span className="text-zinc-400">
                (pre-checked in New Job; users can still toggle per job)
              </span>
            </span>
          </label>

          <div className="grid grid-cols-1 gap-2 sm:grid-cols-3">
            <label className="flex cursor-pointer items-start gap-2 text-xs text-zinc-300">
              <input
                type="checkbox"
                disabled={!canManageSystem}
                checked={cfg.auto_commit_to_branch}
                onChange={(e) =>
                  setCfg((prev) => ({
                    ...prev,
                    auto_commit_to_branch: e.target.checked,
                  }))
                }
                className="mt-0.5 h-3.5 w-3.5 rounded border-zinc-700 bg-zinc-900 accent-emerald-500"
              />
              <span>Auto-commit completed tasks to branch</span>
            </label>

            <label className="flex cursor-pointer items-start gap-2 text-xs text-zinc-300">
              <input
                type="checkbox"
                disabled={!canManageSystem}
                checked={cfg.auto_spawn_on_completion}
                onChange={(e) =>
                  setCfg((prev) => ({
                    ...prev,
                    auto_spawn_on_completion: e.target.checked,
                  }))
                }
                className="mt-0.5 h-3.5 w-3.5 rounded border-zinc-700 bg-zinc-900 accent-emerald-500"
              />
              <span>Auto-launch Suggested Actions on completion</span>
            </label>

            <label className="flex cursor-pointer items-start gap-2 text-xs text-zinc-300">
              <input
                type="checkbox"
                disabled={!canManageSystem}
                checked={cfg.auto_spawn_next_project_task}
                onChange={(e) =>
                  setCfg((prev) => ({
                    ...prev,
                    auto_spawn_next_project_task: e.target.checked,
                  }))
                }
                className="mt-0.5 h-3.5 w-3.5 rounded border-zinc-700 bg-zinc-900 accent-emerald-500"
              />
              <span>Auto-launch next Todo Project task when idle</span>
            </label>
          </div>

          <div className="grid grid-cols-2 gap-2.5 sm:grid-cols-4">
            <label className="space-y-1 text-[11px] text-zinc-400">
              <span>Default Max Depth</span>
              <input
                type="number"
                min={0}
                max={10}
                disabled={!canManageSystem}
                value={cfg.default_max_depth}
                onChange={(e) =>
                  setCfg((prev) => ({
                    ...prev,
                    default_max_depth: Math.max(0, Number.parseInt(e.target.value, 10) || 0),
                  }))
                }
                className="w-full rounded-lg border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 font-mono text-xs text-zinc-100 focus:border-emerald-500/70 focus:outline-none disabled:opacity-60"
              />
            </label>

            <label className="space-y-1 text-[11px] text-zinc-400">
              <span>Hard Max Depth</span>
              <input
                type="number"
                min={1}
                max={10}
                disabled={!canManageSystem}
                value={cfg.hard_max_depth}
                onChange={(e) =>
                  setCfg((prev) => ({
                    ...prev,
                    hard_max_depth: Math.max(1, Number.parseInt(e.target.value, 10) || 1),
                  }))
                }
                className="w-full rounded-lg border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 font-mono text-xs text-zinc-100 focus:border-emerald-500/70 focus:outline-none disabled:opacity-60"
              />
            </label>

            <label className="space-y-1 text-[11px] text-zinc-400">
              <span>Default Children / Job</span>
              <input
                type="number"
                min={1}
                max={50}
                disabled={!canManageSystem}
                value={cfg.default_max_children}
                onChange={(e) =>
                  setCfg((prev) => ({
                    ...prev,
                    default_max_children: Math.max(1, Number.parseInt(e.target.value, 10) || 1),
                  }))
                }
                className="w-full rounded-lg border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 font-mono text-xs text-zinc-100 focus:border-emerald-500/70 focus:outline-none disabled:opacity-60"
              />
            </label>

            <label className="space-y-1 text-[11px] text-zinc-400">
              <span>Hard Children Cap</span>
              <input
                type="number"
                min={1}
                max={50}
                disabled={!canManageSystem}
                value={cfg.hard_max_children}
                onChange={(e) =>
                  setCfg((prev) => ({
                    ...prev,
                    hard_max_children: Math.max(1, Number.parseInt(e.target.value, 10) || 1),
                  }))
                }
                className="w-full rounded-lg border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 font-mono text-xs text-zinc-100 focus:border-emerald-500/70 focus:outline-none disabled:opacity-60"
              />
            </label>
          </div>

          {canManageSystem && (
            <div className="flex items-center gap-2 pt-0.5">
              <button
                type="button"
                disabled={saving}
                onClick={() => void handleSave()}
                className="inline-flex items-center gap-1.5 rounded-lg bg-emerald-500 px-3.5 py-1.5 text-xs font-semibold text-zinc-950 hover:bg-emerald-400 disabled:opacity-50"
              >
                {saving ? (
                  <Loader2 className="h-3.5 w-3.5 animate-spin" />
                ) : (
                  <CheckCircle2 className="h-3.5 w-3.5" />
                )}
                Save Auto-Create Settings
              </button>
              {msg && <span className="text-xs text-emerald-300">{msg}</span>}
              {err && <span className="text-xs text-rose-300">{err}</span>}
            </div>
          )}
        </div>
      )}
    </section>
  );
}
