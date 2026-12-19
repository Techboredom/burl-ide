import { useCallback, useEffect, useState, type FormEvent } from "react";
import {
  Check,
  Copy,
  Layers,
  Loader2,
  Lock,
  PauseCircle,
  Pencil,
  PlayCircle,
  Plus,
  RefreshCw,
  Save,
  Server,
  Tag,
  Terminal,
  Trash2,
  Users,
  X,
} from "lucide-react";
import { api } from "../api";
import type { CreateRunnerNodeResponse, RunnerNode } from "../types";

interface Props {
  canManageSystem: boolean;
  onConfigChanged: () => void;
}

function parseTagInput(raw: string): string[] {
  return raw
    .split(/[,\s]+/)
    .map((t) => t.trim().toLowerCase())
    .filter((t, idx, arr) => t.length > 0 && arr.indexOf(t) === idx);
}

function formatRelativeHeartbeat(iso?: string | null): string {
  if (!iso) return "never";
  const diffSec = Math.max(0, Math.floor((Date.now() - Date.parse(iso)) / 1000));
  if (diffSec < 10) return "just now";
  if (diffSec < 60) return `${diffSec}s ago`;
  const diffMin = Math.floor(diffSec / 60);
  if (diffMin < 60) return `${diffMin}m ago`;
  const diffHr = Math.floor(diffMin / 60);
  if (diffHr < 24) return `${diffHr}h ago`;
  return `${Math.floor(diffHr / 24)}d ago`;
}

function parseUserListInput(raw: string): string[] {
  const seen = new Set<string>();
  const out: string[] = [];
  for (const item of raw.split(/[,\s]+/)) {
    const trimmed = item.trim();
    const key = trimmed.toLowerCase();
    if (trimmed && !seen.has(key)) {
      seen.add(key);
      out.push(trimmed);
    }
  }
  return out;
}

export function ComputeNodesTab({ canManageSystem, onConfigChanged }: Props) {
  const [nodes, setNodes] = useState<RunnerNode[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);

  // Enroll form
  const [name, setName] = useState("");
  const [tagsRaw, setTagsRaw] = useState("linux");
  const [queuesRaw, setQueuesRaw] = useState("");
  const [usersRaw, setUsersRaw] = useState("");
  const [maxConcurrency, setMaxConcurrency] = useState("4");
  const [enrolling, setEnrolling] = useState(false);
  const [enrolled, setEnrolled] = useState<CreateRunnerNodeResponse | null>(null);
  const [copiedKey, setCopiedKey] = useState<string | null>(null);

  // Inline edit
  const [editingId, setEditingId] = useState<string | null>(null);
  const [editTags, setEditTags] = useState("");
  const [editQueues, setEditQueues] = useState("");
  const [editUsers, setEditUsers] = useState("");
  const [editConcurrency, setEditConcurrency] = useState("4");
  const [savingEdit, setSavingEdit] = useState(false);
  const [busyId, setBusyId] = useState<string | null>(null);

  const loadNodes = useCallback(async (silent = false) => {
    if (!silent) setLoading(true);
    try {
      const list = await api.listRunnerNodes();
      setNodes(list);
      setError(null);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to load compute nodes");
    } finally {
      if (!silent) setLoading(false);
    }
  }, []);

  useEffect(() => {
    void loadNodes(false);
    const id = window.setInterval(() => void loadNodes(true), 8000);
    return () => window.clearInterval(id);
  }, [loadNodes]);

  const controlPlaneOrigin =
    typeof window !== "undefined" ? window.location.origin : "https://burl.example.com";

  const copyText = async (key: string, text: string) => {
    try {
      await navigator.clipboard.writeText(text);
      setCopiedKey(key);
      window.setTimeout(() => setCopiedKey(null), 2000);
    } catch {
      // ignore clipboard errors
    }
  };

  const handleEnroll = async (e: FormEvent) => {
    e.preventDefault();
    const trimmed = name.trim();
    if (!trimmed) {
      setError("Enter a node name (e.g. gpu-box-01).");
      return;
    }
    const parsedConc = Number.parseInt(maxConcurrency.trim(), 10);
    if (!Number.isFinite(parsedConc) || parsedConc < 1 || parsedConc > 128) {
      setError("Max concurrency must be between 1 and 128.");
      return;
    }
    setEnrolling(true);
    setError(null);
    try {
      const res = await api.createRunnerNode({
        name: trimmed,
        tags: parseTagInput(tagsRaw),
        assigned_queues: parseTagInput(queuesRaw),
        assigned_users: parseUserListInput(usersRaw),
        max_concurrency: parsedConc,
      });
      setEnrolled(res);
      setName("");
      setQueuesRaw("");
      setUsersRaw("");
      await loadNodes(true);
      onConfigChanged();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to enroll compute node");
    } finally {
      setEnrolling(false);
    }
  };

  const startEdit = (n: RunnerNode) => {
    setEditingId(n.id);
    setEditTags(n.tags.join(", "));
    setEditQueues((n.assigned_queues ?? []).join(", "));
    setEditUsers((n.assigned_users ?? []).join(", "));
    setEditConcurrency(String(n.max_concurrency));
  };

  const handleSaveEdit = async (nodeId: string) => {
    const parsedConc = Number.parseInt(editConcurrency.trim(), 10);
    if (!Number.isFinite(parsedConc) || parsedConc < 1 || parsedConc > 128) {
      setError("Max concurrency must be between 1 and 128.");
      return;
    }
    setSavingEdit(true);
    setError(null);
    try {
      await api.updateRunnerNode(nodeId, {
        tags: parseTagInput(editTags),
        assigned_queues: parseTagInput(editQueues),
        assigned_users: parseUserListInput(editUsers),
        max_concurrency: parsedConc,
      });
      setEditingId(null);
      await loadNodes(true);
      onConfigChanged();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to update node");
    } finally {
      setSavingEdit(false);
    }
  };

  const handleToggleDrain = async (n: RunnerNode) => {
    setBusyId(n.id);
    setError(null);
    try {
      await api.updateRunnerNode(n.id, { draining: !n.draining });
      await loadNodes(true);
      onConfigChanged();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to toggle draining state");
    } finally {
      setBusyId(null);
    }
  };

  const handleDelete = async (n: RunnerNode) => {
    if (
      !window.confirm(
        `Revoke token and delete compute node "${n.name}"? Active connections from this node will be terminated immediately.`
      )
    ) {
      return;
    }
    setBusyId(n.id);
    setError(null);
    try {
      await api.deleteRunnerNode(n.id);
      if (enrolled?.node.id === n.id) setEnrolled(null);
      await loadNodes(true);
      onConfigChanged();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to delete node");
    } finally {
      setBusyId(null);
    }
  };

  const onlineCount = nodes.filter((n) => n.status === "online").length;
  const drainingCount = nodes.filter((n) => n.status === "draining").length;
  const activeJobs = nodes.reduce((sum, n) => sum + n.active_jobs, 0);
  const totalCapacity = nodes
    .filter((n) => n.status === "online")
    .reduce((sum, n) => sum + n.max_concurrency, 0);

  const localCmd = enrolled
    ? `burl node \\\n  --url ${controlPlaneOrigin} \\\n  --token ${enrolled.token}${
        enrolled.node.tags.length > 0 ? ` \\\n  --tags ${enrolled.node.tags.join(",")}` : ""
      } \\\n  --max-jobs ${enrolled.node.max_concurrency}`
    : "";

  const containerCmd = enrolled
    ? `burl node \\\n  --url ${controlPlaneOrigin} \\\n  --token ${enrolled.token} \\\n  --executor container${
        enrolled.node.tags.length > 0 ? ` \\\n  --tags ${enrolled.node.tags.join(",")}` : ""
      } \\\n  --max-jobs ${enrolled.node.max_concurrency}`
    : "";

  return (
    <div className="space-y-5">
      {/* Intro & Summary */}
      <div className="flex flex-wrap items-start justify-between gap-3">
        <div>
          <h3 className="flex items-center gap-1.5 text-xs font-semibold uppercase tracking-wider text-zinc-200">
            <Server className="h-3.5 w-3.5 text-amber-400" />
            Remote Compute Nodes
          </h3>
          <p className="mt-1 text-xs text-zinc-400">
            Connect remote Linux, macOS, GPU, or Docker hosts outbound via{" "}
            <code className="rounded bg-zinc-900 px-1 py-0.5 text-zinc-200">burl node</code>. Target
            nodes by tag (e.g. <code className="text-amber-300">gpu</code>,{" "}
            <code className="text-amber-300">arm64</code>) or pin a specific machine with{" "}
            <code className="text-sky-300">node:&lt;name&gt;</code>.
          </p>
        </div>
        <button
          type="button"
          onClick={() => void loadNodes(false)}
          className="inline-flex items-center gap-1.5 rounded-lg border border-zinc-800 bg-zinc-900 px-2.5 py-1.5 text-xs text-zinc-300 hover:bg-zinc-800"
        >
          <RefreshCw className={`h-3.5 w-3.5 ${loading ? "animate-spin" : ""}`} />
          Refresh
        </button>
      </div>

      {/* Fleet Capacity Strip */}
      <div className="grid grid-cols-2 gap-2 sm:grid-cols-4">
        <div className="rounded-lg border border-zinc-800 bg-zinc-950/70 p-2.5">
          <div className="text-[10px] uppercase tracking-wider text-zinc-500">Enrolled</div>
          <div className="mt-0.5 font-mono text-base font-semibold text-zinc-100">
            {nodes.length}
          </div>
        </div>
        <div className="rounded-lg border border-zinc-800 bg-zinc-950/70 p-2.5">
          <div className="text-[10px] uppercase tracking-wider text-zinc-500">Online</div>
          <div className="mt-0.5 font-mono text-base font-semibold text-emerald-400">
            {onlineCount}
          </div>
        </div>
        <div className="rounded-lg border border-zinc-800 bg-zinc-950/70 p-2.5">
          <div className="text-[10px] uppercase tracking-wider text-zinc-500">Draining</div>
          <div className="mt-0.5 font-mono text-base font-semibold text-amber-300">
            {drainingCount}
          </div>
        </div>
        <div className="rounded-lg border border-zinc-800 bg-zinc-950/70 p-2.5">
          <div className="text-[10px] uppercase tracking-wider text-zinc-500">Active / Slots</div>
          <div className="mt-0.5 font-mono text-base font-semibold text-sky-300">
            {activeJobs} / {totalCapacity}
          </div>
        </div>
      </div>

      {error && (
        <div className="rounded-lg border border-rose-800/80 bg-rose-950/40 px-3 py-2 text-xs text-rose-200">
          {error}
        </div>
      )}

      {/* One-time Enrollment Token Banner */}
      {enrolled && (
        <div className="rounded-xl border border-emerald-700/60 bg-emerald-950/25 p-3.5 space-y-3">
          <div className="flex items-start justify-between gap-2">
            <div>
              <div className="text-xs font-semibold text-emerald-300">
                Node "{enrolled.node.name}" enrolled — copy this token now (shown once)
              </div>
              <p className="mt-0.5 text-[11px] text-zinc-400">
                Run one of the commands below on your compute machine. It connects outbound over
                WebSocket—no inbound ports required on the node.
              </p>
            </div>
            <button
              type="button"
              onClick={() => setEnrolled(null)}
              className="rounded p-1 text-zinc-400 hover:bg-zinc-800 hover:text-zinc-200"
              title="Dismiss"
            >
              <X className="h-3.5 w-3.5" />
            </button>
          </div>

          <div className="space-y-2">
            <div className="flex items-center justify-between gap-2 rounded-lg border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 font-mono text-[11px] text-amber-300">
              <span className="truncate">{enrolled.token}</span>
              <button
                type="button"
                onClick={() => void copyText("token", enrolled.token)}
                className="inline-flex shrink-0 items-center gap-1 rounded bg-zinc-800 px-2 py-0.5 text-[10px] text-zinc-200 hover:bg-zinc-700"
              >
                {copiedKey === "token" ? (
                  <>
                    <Check className="h-3 w-3 text-emerald-400" />
                    Copied
                  </>
                ) : (
                  <>
                    <Copy className="h-3 w-3" />
                    Token
                  </>
                )}
              </button>
            </div>

            <div className="rounded-lg border border-zinc-800 bg-zinc-950 p-2.5">
              <div className="mb-1 flex items-center justify-between text-[10px] uppercase tracking-wider text-zinc-500">
                <span className="inline-flex items-center gap-1">
                  <Terminal className="h-3 w-3" />
                  Host executor (local worktrees)
                </span>
                <button
                  type="button"
                  onClick={() => void copyText("local", localCmd)}
                  className="inline-flex items-center gap-1 rounded bg-zinc-800 px-2 py-0.5 text-[10px] normal-case text-zinc-200 hover:bg-zinc-700"
                >
                  {copiedKey === "local" ? (
                    <>
                      <Check className="h-3 w-3 text-emerald-400" />
                      Copied
                    </>
                  ) : (
                    <>
                      <Copy className="h-3 w-3" />
                      Copy
                    </>
                  )}
                </button>
              </div>
              <pre className="overflow-x-auto font-mono text-[11px] text-zinc-200 whitespace-pre">
                {localCmd}
              </pre>
            </div>

            <div className="rounded-lg border border-zinc-800 bg-zinc-950 p-2.5">
              <div className="mb-1 flex items-center justify-between text-[10px] uppercase tracking-wider text-zinc-500">
                <span className="inline-flex items-center gap-1">
                  <Terminal className="h-3 w-3" />
                  Container isolated executor (Docker / Podman)
                </span>
                <button
                  type="button"
                  onClick={() => void copyText("container", containerCmd)}
                  className="inline-flex items-center gap-1 rounded bg-zinc-800 px-2 py-0.5 text-[10px] normal-case text-zinc-200 hover:bg-zinc-700"
                >
                  {copiedKey === "container" ? (
                    <>
                      <Check className="h-3 w-3 text-emerald-400" />
                      Copied
                    </>
                  ) : (
                    <>
                      <Copy className="h-3 w-3" />
                      Copy
                    </>
                  )}
                </button>
              </div>
              <pre className="overflow-x-auto font-mono text-[11px] text-zinc-200 whitespace-pre">
                {containerCmd}
              </pre>
            </div>
          </div>
        </div>
      )}

      {/* Enroll Form (Admin only) */}
      {canManageSystem && (
        <form
          onSubmit={handleEnroll}
          className="rounded-xl border border-zinc-800 bg-zinc-950/60 p-3.5 space-y-3"
        >
          <div className="text-xs font-semibold text-zinc-200">Enroll New Compute Node</div>
          <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-3">
            <div>
              <label className="mb-1 block text-[11px] text-zinc-400">Node Name</label>
              <input
                type="text"
                value={name}
                onChange={(e) => setName(e.target.value)}
                placeholder="gpu-box-01"
                className="w-full rounded-lg border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-amber-500/70 focus:outline-none"
              />
            </div>
            <div>
              <label className="mb-1 block text-[11px] text-zinc-400">
                Tags (comma-separated)
              </label>
              <input
                type="text"
                value={tagsRaw}
                onChange={(e) => setTagsRaw(e.target.value)}
                placeholder="linux, amd64, gpu, rust"
                className="w-full rounded-lg border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-amber-500/70 focus:outline-none"
              />
            </div>
            <div>
              <label className="mb-1 block text-[11px] text-zinc-400">Max Jobs</label>
              <input
                type="number"
                min={1}
                max={128}
                value={maxConcurrency}
                onChange={(e) => setMaxConcurrency(e.target.value)}
                className="w-full rounded-lg border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 font-mono text-xs text-zinc-100 focus:border-amber-500/70 focus:outline-none"
              />
            </div>
          </div>
          <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-2">
            <div>
              <label className="mb-1 block text-[11px] text-zinc-400">
                Assigned Queues <span className="text-zinc-600">(blank = default pool)</span>
              </label>
              <input
                type="text"
                value={queuesRaw}
                onChange={(e) => setQueuesRaw(e.target.value)}
                placeholder="e.g. gpu, batch, interactive"
                className="w-full rounded-lg border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-amber-500/70 focus:outline-none"
              />
            </div>
            <div>
              <label className="mb-1 block text-[11px] text-zinc-400">
                Exclusive Users <span className="text-zinc-600">(blank = shared by all)</span>
              </label>
              <input
                type="text"
                value={usersRaw}
                onChange={(e) => setUsersRaw(e.target.value)}
                placeholder="usernames or user UUIDs (comma-separated)"
                className="w-full rounded-lg border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-amber-500/70 focus:outline-none"
              />
            </div>
          </div>
          <div className="flex justify-end">
            <button
              type="submit"
              disabled={enrolling}
              className="inline-flex items-center gap-1.5 rounded-lg bg-amber-500 px-3 py-1.5 text-xs font-semibold text-zinc-950 hover:bg-amber-400 disabled:opacity-50"
            >
              {enrolling ? (
                <Loader2 className="h-3.5 w-3.5 animate-spin" />
              ) : (
                <Plus className="h-3.5 w-3.5" />
              )}
              Generate Node Token
            </button>
          </div>
        </form>
      )}

      {/* Enrolled Nodes List */}
      <div className="space-y-2.5">
        {loading && nodes.length === 0 ? (
          <div className="flex items-center gap-2 rounded-lg border border-zinc-800 bg-zinc-950/60 p-4 text-xs text-zinc-400">
            <Loader2 className="h-4 w-4 animate-spin" />
            Loading compute nodes…
          </div>
        ) : nodes.length === 0 ? (
          <div className="rounded-xl border border-dashed border-zinc-800 bg-zinc-950/40 p-6 text-center text-xs text-zinc-500">
            No remote compute nodes enrolled yet.
            {canManageSystem
              ? " Enroll a node above to scale out jobs across multiple machines."
              : " Ask an administrator to enroll compute nodes."}
          </div>
        ) : (
          nodes.map((node) => {
            const isEditing = editingId === node.id;
            const statusClasses =
              node.status === "online"
                ? "border-emerald-800/70 bg-emerald-950/40 text-emerald-300"
                : node.status === "draining"
                  ? "border-amber-800/70 bg-amber-950/40 text-amber-300"
                  : "border-zinc-700 bg-zinc-900 text-zinc-400";
            const dotClasses =
              node.status === "online"
                ? "bg-emerald-400"
                : node.status === "draining"
                  ? "bg-amber-400"
                  : "bg-zinc-600";

            return (
              <div
                key={node.id}
                className="rounded-xl border border-zinc-800 bg-zinc-950/70 p-3.5 space-y-2.5"
              >
                <div className="flex flex-wrap items-start justify-between gap-2">
                  <div className="min-w-0">
                    <div className="flex flex-wrap items-center gap-2">
                      <span className="font-mono text-sm font-semibold text-zinc-100">
                        {node.name}
                      </span>
                      <span
                        className={`inline-flex items-center gap-1.5 rounded-full border px-2 py-0.5 text-[10px] font-medium uppercase ${statusClasses}`}
                      >
                        <span className={`h-1.5 w-1.5 rounded-full ${dotClasses}`} />
                        {node.status}
                      </span>
                      <span className="rounded bg-zinc-900 px-1.5 py-0.5 font-mono text-[10px] text-sky-300">
                        node:{node.name}
                      </span>
                    </div>
                    <div className="mt-1 flex flex-wrap items-center gap-x-3 gap-y-1 font-mono text-[11px] text-zinc-400">
                      <span>
                        slots:{" "}
                        <strong className="text-zinc-200">
                          {node.active_jobs}/{node.max_concurrency}
                        </strong>
                      </span>
                      <span>executor: {node.executor}</span>
                      {node.os && (
                        <span>
                          {node.os}/{node.arch ?? "?"}
                        </span>
                      )}
                      {node.container_cli && (
                        <span className="text-emerald-400">sandbox: {node.container_cli}</span>
                      )}
                      {node.version && <span>v{node.version}</span>}
                      <span>heartbeat: {formatRelativeHeartbeat(node.last_heartbeat_at)}</span>
                    </div>
                  </div>

                  {canManageSystem && (
                    <div className="flex items-center gap-1.5">
                      <button
                        type="button"
                        disabled={busyId === node.id}
                        onClick={() => void handleToggleDrain(node)}
                        title={
                          node.draining
                            ? "Resume accepting new jobs"
                            : "Drain node (stop scheduling new jobs)"
                        }
                        className="inline-flex items-center gap-1 rounded-lg border border-zinc-800 bg-zinc-900 px-2 py-1 text-[11px] text-zinc-300 hover:bg-zinc-800 disabled:opacity-50"
                      >
                        {node.draining ? (
                          <>
                            <PlayCircle className="h-3.5 w-3.5 text-emerald-400" />
                            Resume
                          </>
                        ) : (
                          <>
                            <PauseCircle className="h-3.5 w-3.5 text-amber-400" />
                            Drain
                          </>
                        )}
                      </button>
                      <button
                        type="button"
                        onClick={() => (isEditing ? setEditingId(null) : startEdit(node))}
                        className="rounded-lg border border-zinc-800 bg-zinc-900 p-1.5 text-zinc-300 hover:bg-zinc-800"
                        title="Edit tags & concurrency"
                      >
                        <Pencil className="h-3.5 w-3.5" />
                      </button>
                      <button
                        type="button"
                        disabled={busyId === node.id}
                        onClick={() => void handleDelete(node)}
                        className="rounded-lg border border-rose-900/60 bg-rose-950/30 p-1.5 text-rose-300 hover:bg-rose-900/50 disabled:opacity-50"
                        title="Revoke & remove node"
                      >
                        <Trash2 className="h-3.5 w-3.5" />
                      </button>
                    </div>
                  )}
                </div>

                {/* Tags, Queues & User Access */}
                {!isEditing ? (
                  <div className="space-y-1.5">
                    <div className="flex flex-wrap items-center gap-1.5">
                      <Tag className="h-3 w-3 text-zinc-500" />
                      {node.tags.length === 0 ? (
                        <span className="text-[11px] text-zinc-500">no tags</span>
                      ) : (
                        node.tags.map((tag) => (
                          <span
                            key={tag}
                            className="rounded-md border border-zinc-800 bg-zinc-900 px-2 py-0.5 font-mono text-[10px] text-amber-200"
                          >
                            {tag}
                          </span>
                        ))
                      )}
                      {node.available_agents.length > 0 && (
                        <span className="ml-auto font-mono text-[10px] text-zinc-500">
                          agents: {node.available_agents.join(", ")}
                        </span>
                      )}
                    </div>
                    <div className="flex flex-wrap items-center gap-2 text-[10px] font-mono">
                      <span className="inline-flex items-center gap-1 text-zinc-500">
                        <Layers className="h-3 w-3 text-indigo-400" />
                        queues:
                      </span>
                      {(node.assigned_queues ?? []).length === 0 ? (
                        <span className="rounded border border-zinc-800 bg-zinc-900/70 px-1.5 py-0.5 text-zinc-400">
                          default (general)
                        </span>
                      ) : (
                        (node.assigned_queues ?? []).map((q) => (
                          <span
                            key={q}
                            className="rounded border border-indigo-800/70 bg-indigo-950/40 px-1.5 py-0.5 text-indigo-200"
                          >
                            {q}
                          </span>
                        ))
                      )}
                      <span className="ml-1 inline-flex items-center gap-1 text-zinc-500">
                        {(node.assigned_users ?? []).length > 0 ? (
                          <Lock className="h-3 w-3 text-amber-400" />
                        ) : (
                          <Users className="h-3 w-3 text-emerald-400" />
                        )}
                        access:
                      </span>
                      {(node.assigned_users ?? []).length === 0 ? (
                        <span className="rounded border border-emerald-900/60 bg-emerald-950/30 px-1.5 py-0.5 text-emerald-300">
                          shared
                        </span>
                      ) : (
                        (node.assigned_users ?? []).map((u) => (
                          <span
                            key={u}
                            className="rounded border border-amber-800/70 bg-amber-950/40 px-1.5 py-0.5 text-amber-200"
                          >
                            {u}
                          </span>
                        ))
                      )}
                    </div>
                  </div>
                ) : (
                  <div className="space-y-2 rounded-lg border border-zinc-800 bg-zinc-900/60 p-2.5">
                    <div className="grid grid-cols-1 gap-2 sm:grid-cols-3">
                      <div className="sm:col-span-2">
                        <label className="mb-1 block text-[10px] text-zinc-400">
                          Tags (comma-separated)
                        </label>
                        <input
                          type="text"
                          value={editTags}
                          onChange={(e) => setEditTags(e.target.value)}
                          className="w-full rounded border border-zinc-700 bg-zinc-950 px-2 py-1 font-mono text-xs text-zinc-100 focus:border-amber-500/70 focus:outline-none"
                        />
                      </div>
                      <div>
                        <label className="mb-1 block text-[10px] text-zinc-400">Max Jobs</label>
                        <input
                          type="number"
                          min={1}
                          max={128}
                          value={editConcurrency}
                          onChange={(e) => setEditConcurrency(e.target.value)}
                          className="w-full rounded border border-zinc-700 bg-zinc-950 px-2 py-1 font-mono text-xs text-zinc-100 focus:border-amber-500/70 focus:outline-none"
                        />
                      </div>
                    </div>
                    <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
                      <div>
                        <label className="mb-1 block text-[10px] text-zinc-400">
                          Assigned Queues (blank = default pool)
                        </label>
                        <input
                          type="text"
                          value={editQueues}
                          onChange={(e) => setEditQueues(e.target.value)}
                          placeholder="e.g. gpu, batch"
                          className="w-full rounded border border-zinc-700 bg-zinc-950 px-2 py-1 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-amber-500/70 focus:outline-none"
                        />
                      </div>
                      <div>
                        <label className="mb-1 block text-[10px] text-zinc-400">
                          Exclusive Users (blank = shared by all)
                        </label>
                        <input
                          type="text"
                          value={editUsers}
                          onChange={(e) => setEditUsers(e.target.value)}
                          placeholder="usernames or user UUIDs"
                          className="w-full rounded border border-zinc-700 bg-zinc-950 px-2 py-1 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-amber-500/70 focus:outline-none"
                        />
                      </div>
                    </div>
                    <div className="flex justify-end">
                      <button
                        type="button"
                        disabled={savingEdit}
                        onClick={() => void handleSaveEdit(node.id)}
                        className="inline-flex items-center gap-1 rounded bg-amber-500 px-2.5 py-1 text-xs font-semibold text-zinc-950 hover:bg-amber-400 disabled:opacity-50"
                      >
                        <Save className="h-3 w-3" />
                        Save
                      </button>
                    </div>
                  </div>
                )}
              </div>
            );
          })
        )}
      </div>
    </div>
  );
}
