import { useEffect, useState } from "react";
import { CheckCircle2, FolderCog, Loader2, RotateCcw } from "lucide-react";
import { api } from "../api";
import type { WorkspaceLocationConfig } from "../types";

interface Props {
  canManageSystem: boolean;
  defaultRepoPath?: string | null;
  startupDefaultRepoPath?: string | null;
  onSaved?: () => void;
}

export function WorkspaceLocationSection({
  canManageSystem,
  defaultRepoPath,
  startupDefaultRepoPath,
  onSaved,
}: Props) {
  const effectiveStartupDefault = startupDefaultRepoPath ?? defaultRepoPath ?? null;
  const [workspace, setWorkspace] = useState("");
  const [loading, setLoading] = useState(true);
  const [saving, setSaving] = useState(false);
  const [msg, setMsg] = useState<string | null>(null);
  const [err, setErr] = useState<string | null>(null);

  const load = async () => {
    setLoading(true);
    setErr(null);
    try {
      const { workspace_location } = await api.getWorkspaceLocation();
      setWorkspace(workspace_location.default_workspace ?? "");
    } catch (e) {
      setErr(e instanceof Error ? e.message : "Failed to load workspace location");
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    void load();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const handleSaved = async (value: string | null) => {
    setSaving(true);
    setMsg(null);
    setErr(null);
    try {
      const cfg: WorkspaceLocationConfig = { default_workspace: value };
      const { workspace_location } = await api.updateWorkspaceLocation(cfg);
      setWorkspace(workspace_location.default_workspace ?? "");
      setMsg(
        workspace_location.default_workspace
          ? `Default workspace set: ${workspace_location.default_workspace}`
          : "Default workspace cleared — jobs use the startup-time default path"
      );
      window.setTimeout(() => setMsg(null), 4000);
      onSaved?.();
    } catch (e) {
      setErr(e instanceof Error ? e.message : "Failed to save workspace location");
    } finally {
      setSaving(false);
    }
  };

  const trimmed = workspace.trim();

  return (
    <section className="space-y-2.5 rounded-xl border border-zinc-800 bg-zinc-950/70 p-4">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="flex items-center gap-2">
          <FolderCog className="h-4 w-4 text-amber-400" />
          <h3 className="text-[11px] font-semibold uppercase tracking-wider text-zinc-400">
            Workspace Location
          </h3>
        </div>
        <span className="text-[11px] text-zinc-500">
          {effectiveStartupDefault
            ? `Startup default: ${effectiveStartupDefault}`
            : "Startup default not reported"}
        </span>
      </div>
      <p className="text-xs text-zinc-500">
        Configure the default workspace directory used for jobs that don&apos;t specify their own
        repo or project. The path must exist and be accessible to the Burl server. Leave empty to
        use the startup-time default.
      </p>

      {loading ? (
        <div className="inline-flex items-center gap-2 text-xs text-zinc-400">
          <Loader2 className="h-3.5 w-3.5 animate-spin" />
          Loading…
        </div>
      ) : canManageSystem ? (
        <form
          className="space-y-2.5"
          onSubmit={(e) => {
            e.preventDefault();
            void handleSaved(trimmed || null);
          }}
        >
          <div className="flex flex-col gap-2 sm:flex-row">
            <input
              type="text"
              value={workspace}
              onChange={(e) => setWorkspace(e.target.value)}
              placeholder={effectiveStartupDefault ?? "/absolute/path/to/workspace"}
              title="Absolute path to the default workspace directory"
              className="flex-1 rounded-lg border border-zinc-800 bg-zinc-950 px-3 py-2 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-amber-500/70 focus:outline-none"
            />
            <div className="flex items-center gap-2">
              <button
                type="submit"
                disabled={saving}
                className="inline-flex items-center gap-1.5 rounded-lg bg-amber-500 px-3.5 py-2 text-xs font-semibold text-zinc-950 hover:bg-amber-400 disabled:opacity-50"
              >
                {saving ? (
                  <Loader2 className="h-3.5 w-3.5 animate-spin" />
                ) : (
                  <CheckCircle2 className="h-3.5 w-3.5" />
                )}
                Save
              </button>
              <button
                type="button"
                disabled={saving}
                onClick={() => {
                  setWorkspace("");
                  void handleSaved(null);
                }}
                className="inline-flex items-center gap-1.5 rounded-lg border border-zinc-700 bg-zinc-900 px-3.5 py-2 text-xs font-medium text-zinc-300 hover:bg-zinc-800 disabled:opacity-50"
                title="Clear the configured workspace location"
              >
                <RotateCcw className="h-3.5 w-3.5" />
                Reset
              </button>
            </div>
          </div>
        </form>
      ) : (
        <div className="rounded-lg border border-zinc-800 bg-zinc-950/60 px-3 py-2 text-xs text-zinc-500">
          {workspace ? (
            <span>
              Configured default workspace: <span className="font-mono text-zinc-300">{workspace}</span>
            </span>
          ) : (
            <span>No workspace location configured — startup default is used.</span>
          )}
        </div>
      )}

      {msg && <p className="text-xs text-emerald-400">{msg}</p>}
      {err && <p className="text-xs text-rose-400">{err}</p>}
      {canManageSystem && workspace.trim() && (
        <p className="text-[11px] text-zinc-500">
          New jobs and tasks created without an explicit repo or project will run in this
          directory. Existing jobs are unaffected.
        </p>
      )}
    </section>
  );
}
