import { useCallback, useEffect, useState, type FormEvent } from "react";
import {
  AlertCircle,
  Check,
  Copy,
  GitPullRequest,
  Loader2,
  Pencil,
  Plus,
  RefreshCw,
  RotateCw,
  Trash2,
} from "lucide-react";
import { api } from "../api";
import type { AgentKind, ForgeIntegrationPublic, ForgeKind } from "../types";

interface Props {
  canManageSystem: boolean;
}

const FORGE_LABELS: Record<ForgeKind, string> = {
  forgejo: "Forgejo / Gitea",
  github: "GitHub",
  gitlab: "GitLab",
};

const AGENT_OPTIONS: Array<{ value: AgentKind; label: string }> = [
  { value: "native", label: "Native Rust Agent" },
  { value: "claude-code", label: "Claude Code" },
  { value: "opencode", label: "OpenCode" },
  { value: "pi", label: "Pi" },
  { value: "antigravity", label: "Antigravity" },
];

export function ForgeIntegrationsTab({ canManageSystem }: Props) {
  const [integrations, setIntegrations] = useState<ForgeIntegrationPublic[]>([]);
  const [loading, setLoading] = useState(false);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [revealedSecret, setRevealedSecret] = useState<{
    name: string;
    secret: string;
    webhookUrl: string;
  } | null>(null);
  const [copiedKey, setCopiedKey] = useState<string | null>(null);

  // Form state
  const [editingId, setEditingId] = useState<string | null>(null);
  const [name, setName] = useState("");
  const [forgeKind, setForgeKind] = useState<ForgeKind>("forgejo");
  const [repoPath, setRepoPath] = useState("");
  const [apiBaseUrl, setApiBaseUrl] = useState("");
  const [triggerMention, setTriggerMention] = useState("@burl");
  const [triggerLabel, setTriggerLabel] = useState("burl");
  const [triggerOnCiFailure, setTriggerOnCiFailure] = useState(true);
  const [postComments, setPostComments] = useState(true);
  const [agent, setAgent] = useState<AgentKind>("native");
  const [model, setModel] = useState("");
  const [baseBranch, setBaseBranch] = useState("");
  const [enabled, setEnabled] = useState(true);

  const load = useCallback(async () => {
    setLoading(true);
    setError(null);
    try {
      const list = await api.listForgeIntegrations();
      setIntegrations(list);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to load Forge integrations");
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  const resetForm = () => {
    setEditingId(null);
    setName("");
    setForgeKind("forgejo");
    setRepoPath("");
    setApiBaseUrl("");
    setTriggerMention("@burl");
    setTriggerLabel("burl");
    setTriggerOnCiFailure(true);
    setPostComments(true);
    setAgent("native");
    setModel("");
    setBaseBranch("");
    setEnabled(true);
  };

  const startEdit = (item: ForgeIntegrationPublic) => {
    setEditingId(item.id);
    setName(item.name);
    setForgeKind(item.forge_kind);
    setRepoPath(item.repo_path);
    setApiBaseUrl(item.api_base_url ?? "");
    setTriggerMention(item.trigger_mention);
    setTriggerLabel(item.trigger_label);
    setTriggerOnCiFailure(item.trigger_on_ci_failure);
    setPostComments(item.post_comments);
    setAgent(item.agent);
    setModel(item.model ?? "");
    setBaseBranch(item.base_branch ?? "");
    setEnabled(item.enabled);
  };

  const buildAbsoluteWebhookUrl = (path: string) =>
    typeof window !== "undefined" ? `${window.location.origin}${path}` : path;

  const copyValue = async (key: string, value: string) => {
    try {
      await navigator.clipboard.writeText(value);
      setCopiedKey(key);
      setTimeout(() => setCopiedKey((prev) => (prev === key ? null : prev)), 1800);
    } catch {
      /* ignore clipboard denial */
    }
  };

  const handleSave = async (e: FormEvent) => {
    e.preventDefault();
    if (!name.trim() || !repoPath.trim()) return;
    setSaving(true);
    setError(null);
    try {
      const res = await api.upsertForgeIntegration({
        id: editingId ?? undefined,
        name: name.trim(),
        forge_kind: forgeKind,
        repo_path: repoPath.trim(),
        api_base_url: apiBaseUrl.trim() || undefined,
        trigger_mention: triggerMention.trim(),
        trigger_label: triggerLabel.trim(),
        trigger_on_ci_failure: triggerOnCiFailure,
        post_comments: postComments,
        agent,
        model: model.trim() || undefined,
        base_branch: baseBranch.trim() || undefined,
        enabled,
      });
      if (res.webhook_secret) {
        setRevealedSecret({
          name: res.integration.name,
          secret: res.webhook_secret,
          webhookUrl: buildAbsoluteWebhookUrl(res.integration.webhook_path),
        });
      }
      resetForm();
      await load();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to save Forge integration");
    } finally {
      setSaving(false);
    }
  };

  const handleRotate = async (item: ForgeIntegrationPublic) => {
    setError(null);
    try {
      const res = await api.rotateForgeIntegrationSecret(item.id);
      setRevealedSecret({
        name: res.integration.name,
        secret: res.webhook_secret,
        webhookUrl: buildAbsoluteWebhookUrl(res.integration.webhook_path),
      });
      await load();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to rotate secret");
    }
  };

  const handleDelete = async (item: ForgeIntegrationPublic) => {
    setError(null);
    try {
      await api.deleteForgeIntegration(item.id);
      if (editingId === item.id) resetForm();
      await load();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to delete integration");
    }
  };

  return (
    <div className="space-y-4">
      <div className="flex items-start justify-between gap-3">
        <div>
          <h3 className="text-sm font-semibold text-zinc-100">
            Forge Bots &amp; Inbound Webhooks
          </h3>
          <p className="mt-0.5 text-xs text-zinc-400">
            Connect self-hosted Forgejo / Gitea, GitHub, or GitLab repositories so{" "}
            <code className="rounded bg-zinc-800 px-1 py-0.5 text-[11px] text-amber-300">
              @burl
            </code>{" "}
            comments, issue labels, and failed CI runs launch Burl jobs and post results back.
          </p>
        </div>
        <button
          type="button"
          onClick={() => void load()}
          disabled={loading}
          className="inline-flex items-center gap-1 rounded-md border border-zinc-800 bg-zinc-900 px-2.5 py-1 text-xs text-zinc-300 hover:border-zinc-700 hover:text-zinc-100"
        >
          <RefreshCw className={`h-3.5 w-3.5 ${loading ? "animate-spin" : ""}`} />
          Refresh
        </button>
      </div>

      {error && (
        <div className="flex items-start gap-2 rounded-lg border border-rose-500/40 bg-rose-950/30 p-3 text-xs text-rose-200">
          <AlertCircle className="mt-0.5 h-4 w-4 shrink-0 text-rose-400" />
          <span>{error}</span>
        </div>
      )}

      {revealedSecret && (
        <div className="space-y-2 rounded-lg border border-emerald-500/40 bg-emerald-950/20 p-3 text-xs">
          <div className="flex items-center justify-between">
            <span className="font-semibold text-emerald-300">
              Webhook Secret for &ldquo;{revealedSecret.name}&rdquo; (shown once)
            </span>
            <button
              type="button"
              onClick={() => setRevealedSecret(null)}
              className="text-[11px] text-zinc-400 hover:text-zinc-200"
            >
              Dismiss
            </button>
          </div>
          <div className="space-y-1.5">
            <div className="flex items-center gap-2">
              <span className="w-20 shrink-0 text-[11px] text-zinc-400">Payload URL</span>
              <code className="flex-1 truncate rounded bg-zinc-950 px-2 py-1 font-mono text-[11px] text-zinc-200">
                {revealedSecret.webhookUrl}
              </code>
              <button
                type="button"
                onClick={() => void copyValue("secret-url", revealedSecret.webhookUrl)}
                className="rounded border border-zinc-700 bg-zinc-900 px-2 py-1 text-[11px] text-zinc-200 hover:bg-zinc-800"
              >
                {copiedKey === "secret-url" ? <Check className="h-3.5 w-3.5 text-emerald-400" /> : <Copy className="h-3.5 w-3.5" />}
              </button>
            </div>
            <div className="flex items-center gap-2">
              <span className="w-20 shrink-0 text-[11px] text-zinc-400">Secret</span>
              <code className="flex-1 truncate rounded bg-zinc-950 px-2 py-1 font-mono text-[11px] text-amber-300">
                {revealedSecret.secret}
              </code>
              <button
                type="button"
                onClick={() => void copyValue("secret-val", revealedSecret.secret)}
                className="rounded border border-zinc-700 bg-zinc-900 px-2 py-1 text-[11px] text-zinc-200 hover:bg-zinc-800"
              >
                {copiedKey === "secret-val" ? <Check className="h-3.5 w-3.5 text-emerald-400" /> : <Copy className="h-3.5 w-3.5" />}
              </button>
            </div>
          </div>
        </div>
      )}

      {/* Existing Integrations List */}
      <div className="space-y-2">
        {integrations.length === 0 && !loading ? (
          <div className="rounded-lg border border-dashed border-zinc-800 bg-zinc-900/30 p-5 text-center text-xs text-zinc-400">
            No Forge webhook integrations configured yet.
          </div>
        ) : (
          integrations.map((item) => {
            const absUrl = buildAbsoluteWebhookUrl(item.webhook_path);
            return (
              <div
                key={item.id}
                className="rounded-lg border border-zinc-800 bg-zinc-900/50 p-3 space-y-2"
              >
                <div className="flex items-start justify-between gap-2">
                  <div className="min-w-0">
                    <div className="flex flex-wrap items-center gap-2">
                      <GitPullRequest className="h-3.5 w-3.5 text-amber-400" />
                      <span className="text-xs font-semibold text-zinc-100">{item.name}</span>
                      <span className="rounded bg-zinc-800 px-1.5 py-0.5 text-[10px] font-medium text-sky-300">
                        {FORGE_LABELS[item.forge_kind]}
                      </span>
                      <span
                        className={`rounded px-1.5 py-0.5 text-[10px] font-medium ${
                          item.enabled
                            ? "bg-emerald-500/15 text-emerald-300"
                            : "bg-zinc-800 text-zinc-500"
                        }`}
                      >
                        {item.enabled ? "Enabled" : "Disabled"}
                      </span>
                    </div>
                    <p className="mt-1 truncate font-mono text-[11px] text-zinc-400">
                      {item.repo_path}
                    </p>
                  </div>
                  {canManageSystem && (
                    <div className="flex items-center gap-1">
                      <button
                        type="button"
                        onClick={() => startEdit(item)}
                        className="rounded p-1.5 text-zinc-400 hover:bg-zinc-800 hover:text-zinc-100"
                        title="Edit integration"
                      >
                        <Pencil className="h-3.5 w-3.5" />
                      </button>
                      <button
                        type="button"
                        onClick={() => void handleRotate(item)}
                        className="rounded p-1.5 text-zinc-400 hover:bg-zinc-800 hover:text-amber-300"
                        title="Rotate webhook secret"
                      >
                        <RotateCw className="h-3.5 w-3.5" />
                      </button>
                      <button
                        type="button"
                        onClick={() => void handleDelete(item)}
                        className="rounded p-1.5 text-zinc-400 hover:bg-zinc-800 hover:text-rose-400"
                        title="Delete integration"
                      >
                        <Trash2 className="h-3.5 w-3.5" />
                      </button>
                    </div>
                  )}
                </div>

                <div className="flex items-center gap-2">
                  <code className="flex-1 truncate rounded bg-zinc-950 px-2 py-1 font-mono text-[11px] text-zinc-300">
                    POST {absUrl}
                  </code>
                  <button
                    type="button"
                    onClick={() => void copyValue(`url-${item.id}`, absUrl)}
                    className="rounded border border-zinc-800 bg-zinc-950 px-2 py-1 text-[11px] text-zinc-300 hover:border-zinc-700"
                    title="Copy webhook URL"
                  >
                    {copiedKey === `url-${item.id}` ? (
                      <Check className="h-3 w-3 text-emerald-400" />
                    ) : (
                      <Copy className="h-3 w-3" />
                    )}
                  </button>
                </div>

                <div className="flex flex-wrap gap-1.5 text-[10px] text-zinc-400">
                  {item.trigger_mention && (
                    <span className="rounded border border-zinc-800 bg-zinc-950 px-1.5 py-0.5">
                      Mention: <strong className="text-zinc-200">{item.trigger_mention}</strong>
                    </span>
                  )}
                  {item.trigger_label && (
                    <span className="rounded border border-zinc-800 bg-zinc-950 px-1.5 py-0.5">
                      Label: <strong className="text-zinc-200">{item.trigger_label}</strong>
                    </span>
                  )}
                  {item.trigger_on_ci_failure && (
                    <span className="rounded border border-zinc-800 bg-zinc-950 px-1.5 py-0.5 text-amber-300">
                      CI Auto-Fix
                    </span>
                  )}
                  {item.post_comments && (
                    <span className="rounded border border-zinc-800 bg-zinc-950 px-1.5 py-0.5 text-emerald-300">
                      Comment-Back
                    </span>
                  )}
                  <span className="rounded border border-zinc-800 bg-zinc-950 px-1.5 py-0.5">
                    Agent: <strong className="text-zinc-200">{item.agent}</strong>
                    {item.model ? ` (${item.model})` : ""}
                  </span>
                </div>
              </div>
            );
          })
        )}
      </div>

      {/* Create / Edit Form */}
      {canManageSystem ? (
        <form
          onSubmit={handleSave}
          className="space-y-3 rounded-lg border border-zinc-800 bg-zinc-900/40 p-3.5"
        >
          <div className="flex items-center justify-between">
            <h4 className="text-xs font-semibold text-zinc-200">
              {editingId ? "Edit Forge Webhook Integration" : "Add Forge Webhook Integration"}
            </h4>
            {editingId && (
              <button
                type="button"
                onClick={resetForm}
                className="text-[11px] text-zinc-400 hover:text-zinc-200"
              >
                Cancel edit
              </button>
            )}
          </div>

          <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-2">
            <label className="space-y-1 text-xs">
              <span className="text-zinc-400">Name</span>
              <input
                type="text"
                required
                value={name}
                onChange={(e) => setName(e.target.value)}
                placeholder="BurlIDE Forgejo Bot"
                className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 text-xs text-zinc-100 placeholder-zinc-500 focus:border-amber-500/60 focus:outline-none"
              />
            </label>

            <label className="space-y-1 text-xs">
              <span className="text-zinc-400">Forge Provider</span>
              <select
                value={forgeKind}
                onChange={(e) => setForgeKind(e.target.value as ForgeKind)}
                className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 text-xs text-zinc-100 focus:border-amber-500/60 focus:outline-none"
              >
                <option value="forgejo">Forgejo / Gitea</option>
                <option value="github">GitHub</option>
                <option value="gitlab">GitLab</option>
              </select>
            </label>

            <label className="space-y-1 text-xs sm:col-span-2">
              <span className="text-zinc-400">Repository Path or Remote URL</span>
              <input
                type="text"
                required
                value={repoPath}
                onChange={(e) => setRepoPath(e.target.value)}
                placeholder="https://quasar.techboredom.com/Burl/BurlIDE.git or /path/to/repo"
                className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 font-mono text-xs text-zinc-100 placeholder-zinc-500 focus:border-amber-500/60 focus:outline-none"
              />
            </label>

            <label className="space-y-1 text-xs">
              <span className="text-zinc-400">Comment Mention Trigger</span>
              <input
                type="text"
                value={triggerMention}
                onChange={(e) => setTriggerMention(e.target.value)}
                placeholder="@burl"
                className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 font-mono text-xs text-zinc-100 placeholder-zinc-500 focus:border-amber-500/60 focus:outline-none"
              />
            </label>

            <label className="space-y-1 text-xs">
              <span className="text-zinc-400">Issue Label Trigger</span>
              <input
                type="text"
                value={triggerLabel}
                onChange={(e) => setTriggerLabel(e.target.value)}
                placeholder="burl"
                className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 font-mono text-xs text-zinc-100 placeholder-zinc-500 focus:border-amber-500/60 focus:outline-none"
              />
            </label>

            <label className="space-y-1 text-xs">
              <span className="text-zinc-400">Agent Runtime</span>
              <select
                value={agent}
                onChange={(e) => setAgent(e.target.value as AgentKind)}
                className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 text-xs text-zinc-100 focus:border-amber-500/60 focus:outline-none"
              >
                {AGENT_OPTIONS.map((opt) => (
                  <option key={opt.value} value={opt.value}>
                    {opt.label}
                  </option>
                ))}
              </select>
            </label>

            <label className="space-y-1 text-xs">
              <span className="text-zinc-400">Model Override (optional)</span>
              <input
                type="text"
                value={model}
                onChange={(e) => setModel(e.target.value)}
                placeholder="e.g. claude-sonnet-4-20250514"
                className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 font-mono text-xs text-zinc-100 placeholder-zinc-500 focus:border-amber-500/60 focus:outline-none"
              />
            </label>

            <label className="space-y-1 text-xs">
              <span className="text-zinc-400">Default Base Branch (optional)</span>
              <input
                type="text"
                value={baseBranch}
                onChange={(e) => setBaseBranch(e.target.value)}
                placeholder="main"
                className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 font-mono text-xs text-zinc-100 placeholder-zinc-500 focus:border-amber-500/60 focus:outline-none"
              />
            </label>

            <label className="space-y-1 text-xs">
              <span className="text-zinc-400">API Origin Override (optional)</span>
              <input
                type="text"
                value={apiBaseUrl}
                onChange={(e) => setApiBaseUrl(e.target.value)}
                placeholder="https://quasar.techboredom.com"
                className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 font-mono text-xs text-zinc-100 placeholder-zinc-500 focus:border-amber-500/60 focus:outline-none"
              />
            </label>
          </div>

          <div className="flex flex-wrap items-center gap-4 pt-1 text-xs text-zinc-300">
            <label className="inline-flex cursor-pointer items-center gap-1.5">
              <input
                type="checkbox"
                checked={triggerOnCiFailure}
                onChange={(e) => setTriggerOnCiFailure(e.target.checked)}
                className="accent-amber-500"
              />
              Auto-fix failed CI runs
            </label>
            <label className="inline-flex cursor-pointer items-center gap-1.5">
              <input
                type="checkbox"
                checked={postComments}
                onChange={(e) => setPostComments(e.target.checked)}
                className="accent-amber-500"
              />
              Post status &amp; summary comments back
            </label>
            <label className="inline-flex cursor-pointer items-center gap-1.5">
              <input
                type="checkbox"
                checked={enabled}
                onChange={(e) => setEnabled(e.target.checked)}
                className="accent-amber-500"
              />
              Enabled
            </label>
          </div>

          <p className="text-[11px] text-zinc-500">
            Tip: To enable automated PR creation &amp; issue comment-back, add a global or personal{" "}
            <strong className="text-zinc-300">HTTPS Token</strong> credential for your forge host
            under <strong className="text-zinc-300">Git Auth</strong>.
          </p>

          <div className="flex justify-end">
            <button
              type="submit"
              disabled={saving || !name.trim() || !repoPath.trim()}
              className="inline-flex items-center gap-1.5 rounded-md bg-amber-500 px-3 py-1.5 text-xs font-semibold text-zinc-950 hover:bg-amber-400 disabled:opacity-40"
            >
              {saving ? (
                <Loader2 className="h-3.5 w-3.5 animate-spin" />
              ) : (
                <Plus className="h-3.5 w-3.5" />
              )}
              {editingId ? "Save Changes" : "Create Integration"}
            </button>
          </div>
        </form>
      ) : (
        <p className="text-xs text-zinc-500">
          Admin permissions are required to create or modify Forge webhook integrations.
        </p>
      )}
    </div>
  );
}
