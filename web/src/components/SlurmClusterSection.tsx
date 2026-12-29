import { useEffect, useState } from "react";
import { CheckCircle2, Cpu, Loader2, PlugZap, XCircle } from "lucide-react";
import { api } from "../api";
import type {
  SlurmClusterConfigPublic,
  SlurmClusterTestResult,
  SlurmTransport,
} from "../types";

interface Props {
  canManageSystem: boolean;
  onSaved?: () => void;
}

const DEFAULT_CFG: SlurmClusterConfigPublic = {
  enabled: false,
  transport: "local",
  ssh_host: null,
  ssh_port: 22,
  ssh_user: null,
  has_ssh_private_key: false,
  remote_workdir: null,
  partition: null,
  account: null,
  qos: null,
  time_limit: null,
  mem: null,
  cpus: null,
  gpus: null,
  gres: null,
  container_image: null,
  container_runtime: null,
  extra_sbatch_args: [],
  allowed_partitions: [],
  sbatch_bin: "sbatch",
  squeue_bin: "squeue",
  sacct_bin: "sacct",
  scancel_bin: "scancel",
  sinfo_bin: "sinfo",
};

export function SlurmClusterSection({ canManageSystem, onSaved }: Props) {
  const [cfg, setCfg] = useState<SlurmClusterConfigPublic>(DEFAULT_CFG);
  const [sshKeyInput, setSshKeyInput] = useState("");
  const [allowedPartitionsRaw, setAllowedPartitionsRaw] = useState("");
  const [extraArgsRaw, setExtraArgsRaw] = useState("");
  const [loading, setLoading] = useState(true);
  const [saving, setSaving] = useState(false);
  const [testing, setTesting] = useState(false);
  const [testResult, setTestResult] = useState<SlurmClusterTestResult | null>(null);
  const [msg, setMsg] = useState<string | null>(null);
  const [err, setErr] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    setLoading(true);
    api
      .getSlurmSettings()
      .then((res) => {
        if (cancelled) return;
        setCfg(res.config);
        setAllowedPartitionsRaw((res.config.allowed_partitions ?? []).join(", "));
        setExtraArgsRaw((res.config.extra_sbatch_args ?? []).join(", "));
      })
      .catch((e) => {
        if (!cancelled) {
          setErr(e instanceof Error ? e.message : "Failed to load SLURM cluster settings");
        }
      })
      .finally(() => {
        if (!cancelled) setLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, []);

  const handleSave = async (clearKey = false) => {
    setSaving(true);
    setMsg(null);
    setErr(null);
    try {
      const res = await api.updateSlurmSettings({
        ...cfg,
        ssh_private_key: sshKeyInput.trim() ? sshKeyInput : undefined,
        clear_ssh_private_key: clearKey,
        allowed_partitions: allowedPartitionsRaw
          .split(",")
          .map((s) => s.trim())
          .filter(Boolean),
        extra_sbatch_args: extraArgsRaw
          .split(",")
          .map((s) => s.trim())
          .filter(Boolean),
      });
      setCfg(res.config);
      setSshKeyInput("");
      setMsg("SLURM cluster settings saved");
      window.setTimeout(() => setMsg(null), 4000);
      onSaved?.();
    } catch (e) {
      setErr(e instanceof Error ? e.message : "Failed to save SLURM cluster settings");
    } finally {
      setSaving(false);
    }
  };

  const handleTest = async () => {
    setTesting(true);
    setTestResult(null);
    setErr(null);
    try {
      const res = await api.testSlurmSettings();
      setTestResult(res);
    } catch (e) {
      setErr(e instanceof Error ? e.message : "SLURM connection test failed");
    } finally {
      setTesting(false);
    }
  };

  return (
    <section className="space-y-3 rounded-xl border border-zinc-800 bg-zinc-950/70 p-4">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="flex items-center gap-2">
          <Cpu className="h-4 w-4 text-sky-400" />
          <h3 className="text-[11px] font-semibold uppercase tracking-wider text-zinc-400">
            SLURM HPC Cluster Connector (Submit &amp; Iterate)
          </h3>
        </div>
        <span
          className={`rounded-full px-2 py-0.5 text-[10px] font-medium ${
            cfg.enabled
              ? "bg-sky-950/80 text-sky-300"
              : "bg-zinc-800 text-zinc-400"
          }`}
        >
          {cfg.enabled ? `Enabled (${cfg.transport})` : "Disabled"}
        </span>
      </div>
      <p className="text-xs text-zinc-500">
        Allow agents running on any Burl runner to submit test, build, GPU, or benchmark jobs to a
        SLURM cluster (<code className="text-zinc-300">slurm_submit</code> /{" "}
        <code className="text-zinc-300">slurm_status</code> /{" "}
        <code className="text-zinc-300">slurm_logs</code> /{" "}
        <code className="text-zinc-300">burl slurm</code>), monitor live progress, read job output,
        and iterate on fixes automatically.
      </p>

      {loading ? (
        <div className="inline-flex items-center gap-2 text-xs text-zinc-400">
          <Loader2 className="h-3.5 w-3.5 animate-spin" />
          Loading…
        </div>
      ) : (
        <div className="space-y-3">
          <div className="flex flex-wrap items-center justify-between gap-3">
            <label className="flex cursor-pointer items-center gap-2 text-xs text-zinc-200">
              <input
                type="checkbox"
                disabled={!canManageSystem}
                checked={cfg.enabled}
                onChange={(e) => setCfg((prev) => ({ ...prev, enabled: e.target.checked }))}
                className="h-3.5 w-3.5 rounded border-zinc-700 bg-zinc-900 accent-sky-500"
              />
              <strong className="font-medium">Enable SLURM cluster test-job tools for agents</strong>
            </label>

            <div className="inline-flex rounded-md border border-zinc-800 bg-zinc-900 p-0.5 text-[11px]">
              {(["local", "ssh"] as SlurmTransport[]).map((t) => (
                <button
                  key={t}
                  type="button"
                  disabled={!canManageSystem}
                  onClick={() => setCfg((prev) => ({ ...prev, transport: t }))}
                  className={`rounded px-2.5 py-0.5 font-medium ${
                    cfg.transport === t
                      ? "bg-sky-500/20 text-sky-300"
                      : "text-zinc-400 hover:text-zinc-200"
                  }`}
                >
                  {t === "local" ? "Local sbatch" : "Remote SSH Login Node"}
                </button>
              ))}
            </div>
          </div>

          {cfg.transport === "ssh" && (
            <div className="space-y-2.5 rounded-lg border border-zinc-800/80 bg-zinc-900/40 p-3">
              <div className="grid grid-cols-1 gap-2 sm:grid-cols-3">
                <label className="space-y-1 text-[11px] text-zinc-400">
                  <span>SSH Login Host</span>
                  <input
                    type="text"
                    disabled={!canManageSystem}
                    value={cfg.ssh_host ?? ""}
                    onChange={(e) => setCfg((p) => ({ ...p, ssh_host: e.target.value || null }))}
                    placeholder="login01.hpc.internal"
                    className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-sky-500/70 focus:outline-none"
                  />
                </label>
                <label className="space-y-1 text-[11px] text-zinc-400">
                  <span>SSH User</span>
                  <input
                    type="text"
                    disabled={!canManageSystem}
                    value={cfg.ssh_user ?? ""}
                    onChange={(e) => setCfg((p) => ({ ...p, ssh_user: e.target.value || null }))}
                    placeholder="burl-hpc"
                    className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-sky-500/70 focus:outline-none"
                  />
                </label>
                <label className="space-y-1 text-[11px] text-zinc-400">
                  <span>SSH Port</span>
                  <input
                    type="number"
                    min={1}
                    max={65535}
                    disabled={!canManageSystem}
                    value={cfg.ssh_port}
                    onChange={(e) =>
                      setCfg((p) => ({
                        ...p,
                        ssh_port: Math.max(1, Number.parseInt(e.target.value, 10) || 22),
                      }))
                    }
                    className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 font-mono text-xs text-zinc-100 focus:border-sky-500/70 focus:outline-none"
                  />
                </label>
              </div>
              <label className="block space-y-1 text-[11px] text-zinc-400">
                <span>Remote Cluster Scratch / Workdir</span>
                <input
                  type="text"
                  disabled={!canManageSystem}
                  value={cfg.remote_workdir ?? ""}
                  onChange={(e) =>
                    setCfg((p) => ({ ...p, remote_workdir: e.target.value || null }))
                  }
                  placeholder="/scratch/burl-slurm (defaults to ~/burl-slurm)"
                  className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-sky-500/70 focus:outline-none"
                />
              </label>
              {canManageSystem && (
                <label className="block space-y-1 text-[11px] text-zinc-400">
                  <span>
                    SSH Private Key (AES-256-GCM encrypted
                    {cfg.has_ssh_private_key ? " · key stored" : " · optional if using host agent"})
                  </span>
                  <textarea
                    rows={3}
                    value={sshKeyInput}
                    onChange={(e) => setSshKeyInput(e.target.value)}
                    placeholder={
                      cfg.has_ssh_private_key
                        ? "Leave blank to keep stored SSH key, or paste a new PEM key to replace…"
                        : "-----BEGIN OPENSSH PRIVATE KEY-----"
                    }
                    className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 font-mono text-[11px] text-zinc-100 placeholder-zinc-600 focus:border-sky-500/70 focus:outline-none"
                  />
                </label>
              )}
            </div>
          )}

          <div className="grid grid-cols-2 gap-2 sm:grid-cols-4">
            <label className="space-y-1 text-[11px] text-zinc-400">
              <span>Default Partition</span>
              <input
                type="text"
                disabled={!canManageSystem}
                value={cfg.partition ?? ""}
                onChange={(e) => setCfg((p) => ({ ...p, partition: e.target.value || null }))}
                placeholder="gpu"
                className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-sky-500/70 focus:outline-none"
              />
            </label>
            <label className="space-y-1 text-[11px] text-zinc-400">
              <span>Account</span>
              <input
                type="text"
                disabled={!canManageSystem}
                value={cfg.account ?? ""}
                onChange={(e) => setCfg((p) => ({ ...p, account: e.target.value || null }))}
                placeholder="research"
                className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-sky-500/70 focus:outline-none"
              />
            </label>
            <label className="space-y-1 text-[11px] text-zinc-400">
              <span>Default Time Limit</span>
              <input
                type="text"
                disabled={!canManageSystem}
                value={cfg.time_limit ?? ""}
                onChange={(e) => setCfg((p) => ({ ...p, time_limit: e.target.value || null }))}
                placeholder="00:30:00"
                className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-sky-500/70 focus:outline-none"
              />
            </label>
            <label className="space-y-1 text-[11px] text-zinc-400">
              <span>Default Memory</span>
              <input
                type="text"
                disabled={!canManageSystem}
                value={cfg.mem ?? ""}
                onChange={(e) => setCfg((p) => ({ ...p, mem: e.target.value || null }))}
                placeholder="16G"
                className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-sky-500/70 focus:outline-none"
              />
            </label>
            <label className="space-y-1 text-[11px] text-zinc-400">
              <span>Default CPUs</span>
              <input
                type="number"
                min={1}
                disabled={!canManageSystem}
                value={cfg.cpus ?? ""}
                onChange={(e) =>
                  setCfg((p) => ({
                    ...p,
                    cpus: e.target.value ? Number.parseInt(e.target.value, 10) || null : null,
                  }))
                }
                placeholder="4"
                className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-sky-500/70 focus:outline-none"
              />
            </label>
            <label className="space-y-1 text-[11px] text-zinc-400">
              <span>Default GPUs</span>
              <input
                type="text"
                disabled={!canManageSystem}
                value={cfg.gpus ?? ""}
                onChange={(e) => setCfg((p) => ({ ...p, gpus: e.target.value || null }))}
                placeholder="1"
                className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-sky-500/70 focus:outline-none"
              />
            </label>
            <label className="space-y-1 text-[11px] text-zinc-400">
              <span>GRES</span>
              <input
                type="text"
                disabled={!canManageSystem}
                value={cfg.gres ?? ""}
                onChange={(e) => setCfg((p) => ({ ...p, gres: e.target.value || null }))}
                placeholder="gpu:a100:1"
                className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-sky-500/70 focus:outline-none"
              />
            </label>
            <label className="space-y-1 text-[11px] text-zinc-400">
              <span>Allowed Partitions</span>
              <input
                type="text"
                disabled={!canManageSystem}
                value={allowedPartitionsRaw}
                onChange={(e) => setAllowedPartitionsRaw(e.target.value)}
                placeholder="gpu, cpu (blank=any)"
                className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-sky-500/70 focus:outline-none"
              />
            </label>
          </div>

          <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
            <label className="space-y-1 text-[11px] text-zinc-400">
              <span>Optional Apptainer / Singularity Image</span>
              <input
                type="text"
                disabled={!canManageSystem}
                value={cfg.container_image ?? ""}
                onChange={(e) =>
                  setCfg((p) => ({ ...p, container_image: e.target.value || null }))
                }
                placeholder="/scratch/images/pytorch.sif"
                className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-sky-500/70 focus:outline-none"
              />
            </label>
            <label className="space-y-1 text-[11px] text-zinc-400">
              <span>Extra sbatch Flags (comma-separated)</span>
              <input
                type="text"
                disabled={!canManageSystem}
                value={extraArgsRaw}
                onChange={(e) => setExtraArgsRaw(e.target.value)}
                placeholder="--constraint=a100, --exclusive"
                className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-sky-500/70 focus:outline-none"
              />
            </label>
          </div>

          {canManageSystem && (
            <div className="flex flex-wrap items-center gap-2 pt-0.5">
              <button
                type="button"
                disabled={saving}
                onClick={() => void handleSave(false)}
                className="inline-flex items-center gap-1.5 rounded-lg bg-sky-500 px-3.5 py-1.5 text-xs font-semibold text-zinc-950 hover:bg-sky-400 disabled:opacity-50"
              >
                {saving ? (
                  <Loader2 className="h-3.5 w-3.5 animate-spin" />
                ) : (
                  <CheckCircle2 className="h-3.5 w-3.5" />
                )}
                Save SLURM Settings
              </button>
              <button
                type="button"
                disabled={testing}
                onClick={() => void handleTest()}
                className="inline-flex items-center gap-1.5 rounded-lg border border-zinc-700 bg-zinc-900 px-3 py-1.5 text-xs font-medium text-zinc-200 hover:bg-zinc-800 disabled:opacity-50"
              >
                {testing ? (
                  <Loader2 className="h-3.5 w-3.5 animate-spin" />
                ) : (
                  <PlugZap className="h-3.5 w-3.5 text-sky-400" />
                )}
                Test Connection
              </button>
              {cfg.has_ssh_private_key && cfg.transport === "ssh" && (
                <button
                  type="button"
                  disabled={saving}
                  onClick={() => void handleSave(true)}
                  className="rounded-lg border border-rose-900/70 bg-rose-950/40 px-2.5 py-1.5 text-[11px] font-medium text-rose-300 hover:bg-rose-950/70 disabled:opacity-50"
                >
                  Clear SSH Key
                </button>
              )}
              {msg && <span className="text-xs text-emerald-300">{msg}</span>}
              {err && <span className="text-xs text-rose-300">{err}</span>}
            </div>
          )}

          {testResult && (
            <div
              className={`rounded-lg border p-2.5 text-xs ${
                testResult.ok
                  ? "border-emerald-800/70 bg-emerald-950/30 text-emerald-200"
                  : "border-rose-800/70 bg-rose-950/30 text-rose-200"
              }`}
            >
              <div className="flex items-center gap-1.5 font-medium">
                {testResult.ok ? (
                  <CheckCircle2 className="h-3.5 w-3.5 text-emerald-400" />
                ) : (
                  <XCircle className="h-3.5 w-3.5 text-rose-400" />
                )}
                {testResult.ok
                  ? `Connected (${testResult.transport}): ${testResult.version ?? "SLURM ready"}`
                  : `Connection failed: ${testResult.error ?? "unknown error"}`}
              </div>
              {testResult.partitions && (
                <pre className="mt-1.5 max-h-28 overflow-auto rounded bg-zinc-950/80 p-2 font-mono text-[10px] text-zinc-300">
                  {testResult.partitions}
                </pre>
              )}
            </div>
          )}
        </div>
      )}
    </section>
  );
}
