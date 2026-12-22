import { useCallback, useEffect, useState, type FormEvent } from "react";
import {
  AlertCircle,
  CheckCircle2,
  Code2,
  Download,
  FileCode2,
  Loader2,
  Pencil,
  Play,
  Plus,
  RefreshCw,
  Save,
  Trash2,
  X,
} from "lucide-react";
import { api } from "../api";
import type {
  RuntimePluginDef,
  RuntimePluginProtocol,
  RuntimePluginPublic,
  RuntimePluginTestResult,
} from "../types";
import { formatKeyValueLines, parseKeyValueLines } from "../utils/format";

interface Props {
  canManageSystem: boolean;
  onConfigChanged: () => void;
}

const PROTOCOL_OPTIONS: Array<{ value: RuntimePluginProtocol; label: string; hint: string }> = [
  {
    value: "stream-json",
    label: "Stream JSON (NDJSON)",
    hint: "Structured JSON lines on stdout (Codex, Gemini CLI, custom wrappers)",
  },
  {
    value: "acp",
    label: "ACP (JSON-RPC stdio)",
    hint: "Agent Client Protocol with live plans, thoughts, tool calls, and approvals",
  },
  {
    value: "plain-text",
    label: "Plain Text CLI",
    hint: "Line-oriented terminal output (Aider, Goose, scripts)",
  },
];

const SAMPLE_YAML_MANIFEST = `id: my-agent
display_name: My Custom Agent
description: Custom headless coding agent wrapper
protocol: stream-json
binary: my-agent
args_template:
  - "run"
  - "--json"
  - "{{prompt}}"
model_flag: "--model"
version_args:
  - "--version"
supports_model: true
enabled: true
`;

function parseArgsLines(raw: string): string[] {
  return raw
    .split("\n")
    .map((line) => line.trim())
    .filter((line) => line.length > 0);
}

export function RuntimePluginsTab({ canManageSystem, onConfigChanged }: Props) {
  const [plugins, setPlugins] = useState<RuntimePluginPublic[]>([]);
  const [starters, setStarters] = useState<RuntimePluginDef[]>([]);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);

  // Test results keyed by plugin id
  const [testingId, setTestingId] = useState<string | null>(null);
  const [testResults, setTestResults] = useState<Record<string, RuntimePluginTestResult>>({});

  // Form vs YAML import mode
  const [mode, setMode] = useState<"form" | "yaml">("form");
  const [editingId, setEditingId] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);

  // Form fields
  const [pluginId, setPluginId] = useState("");
  const [displayName, setDisplayName] = useState("");
  const [description, setDescription] = useState("");
  const [protocol, setProtocol] = useState<RuntimePluginProtocol>("stream-json");
  const [binary, setBinary] = useState("");
  const [argsText, setArgsText] = useState("{{prompt}}");
  const [modelFlag, setModelFlag] = useState("--model");
  const [maxTurnsFlag, setMaxTurnsFlag] = useState("");
  const [versionArgsText, setVersionArgsText] = useState("--version");
  const [supportsModel, setSupportsModel] = useState(true);
  const [defaultModel, setDefaultModel] = useState("");
  const [k8sImage, setK8sImage] = useState("");
  const [envText, setEnvText] = useState("");
  const [secretEnvText, setSecretEnvText] = useState("");
  const [existingSecretKeys, setExistingSecretKeys] = useState<string[]>([]);
  const [removeSecretKeys, setRemoveSecretKeys] = useState<string[]>([]);
  const [enabled, setEnabled] = useState(true);
  const [streamJsonDraft, setStreamJsonDraft] = useState("");

  // YAML mode field
  const [yamlManifest, setYamlManifest] = useState(SAMPLE_YAML_MANIFEST);

  const loadPlugins = useCallback(async () => {
    setLoading(true);
    setError(null);
    try {
      const res = await api.listRuntimePlugins();
      setPlugins(res.plugins);
      setStarters(res.starters);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to load runtime plugins");
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    if (canManageSystem) {
      void loadPlugins();
    }
  }, [canManageSystem, loadPlugins]);

  const resetForm = () => {
    setEditingId(null);
    setPluginId("");
    setDisplayName("");
    setDescription("");
    setProtocol("stream-json");
    setBinary("");
    setArgsText("{{prompt}}");
    setModelFlag("--model");
    setMaxTurnsFlag("");
    setVersionArgsText("--version");
    setSupportsModel(true);
    setDefaultModel("");
    setK8sImage("");
    setEnvText("");
    setSecretEnvText("");
    setExistingSecretKeys([]);
    setRemoveSecretKeys([]);
    setEnabled(true);
    setStreamJsonDraft("");
    setYamlManifest(SAMPLE_YAML_MANIFEST);
  };

  const populateForm = (p: RuntimePluginPublic | RuntimePluginDef, isExisting: boolean) => {
    setMode("form");
    setEditingId(isExisting ? p.id : null);
    setPluginId(p.id);
    setDisplayName(p.display_name);
    setDescription(p.description ?? "");
    setProtocol(p.protocol);
    setBinary(p.binary);
    setArgsText((p.args_template ?? []).join("\n"));
    setModelFlag(p.model_flag ?? "");
    setMaxTurnsFlag(p.max_turns_flag ?? "");
    setVersionArgsText((p.version_args ?? ["--version"]).join("\n"));
    setSupportsModel(p.supports_model);
    setDefaultModel(p.default_model ?? "");
    setK8sImage(p.k8s_image ?? "");
    setEnvText(formatKeyValueLines(p.env_vars ?? {}));
    setSecretEnvText("");
    setExistingSecretKeys("secret_env_keys" in p ? p.secret_env_keys : []);
    setRemoveSecretKeys([]);
    setEnabled(p.enabled);
    setStreamJsonDraft(p.stream_json ? JSON.stringify(p.stream_json, null, 2) : "");
    setError(null);
    setNotice(null);
  };

  const handleInstallStarter = async (starter: RuntimePluginDef) => {
    setSaving(true);
    setError(null);
    setNotice(null);
    try {
      const saved = await api.upsertRuntimePlugin({ plugin: starter });
      setNotice(`Installed starter plugin "${saved.display_name}" (${saved.id})`);
      await loadPlugins();
      onConfigChanged();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to install starter plugin");
    } finally {
      setSaving(false);
    }
  };

  const handleSave = async (e: FormEvent) => {
    e.preventDefault();
    setSaving(true);
    setError(null);
    setNotice(null);

    try {
      if (mode === "yaml") {
        const saved = await api.upsertRuntimePlugin({
          manifest: yamlManifest,
          secret_env_vars: parseKeyValueLines(secretEnvText),
        });
        setNotice(`Imported plugin "${saved.display_name}" (${saved.id})`);
        resetForm();
        await loadPlugins();
        onConfigChanged();
        return;
      }

      let parsedMapping: RuntimePluginDef["stream_json"] = null;
      if (streamJsonDraft.trim()) {
        try {
          parsedMapping = JSON.parse(streamJsonDraft);
        } catch (err) {
          throw new Error(
            `Invalid stream_json mapping JSON: ${err instanceof Error ? err.message : "parse error"}`
          );
        }
      }

      const def: RuntimePluginDef = {
        id: pluginId.trim().toLowerCase(),
        display_name: displayName.trim(),
        description: description.trim(),
        protocol,
        binary: binary.trim(),
        args_template: parseArgsLines(argsText),
        model_flag: modelFlag.trim() || null,
        max_turns_flag: maxTurnsFlag.trim() || null,
        version_args: parseArgsLines(versionArgsText),
        supports_model: supportsModel,
        default_model: defaultModel.trim() || null,
        k8s_image: k8sImage.trim() || null,
        env_vars: parseKeyValueLines(envText),
        stream_json: parsedMapping,
        enabled,
      };

      const saved = await api.upsertRuntimePlugin({
        plugin: def,
        secret_env_vars: parseKeyValueLines(secretEnvText),
        remove_secret_keys: removeSecretKeys,
      });
      setNotice(
        editingId
          ? `Updated runtime plugin "${saved.display_name}"`
          : `Registered runtime plugin "${saved.display_name}"`
      );
      resetForm();
      await loadPlugins();
      onConfigChanged();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to save runtime plugin");
    } finally {
      setSaving(false);
    }
  };

  const handleToggleEnabled = async (p: RuntimePluginPublic) => {
    setError(null);
    setNotice(null);
    try {
      await api.upsertRuntimePlugin({
        plugin: {
          id: p.id,
          display_name: p.display_name,
          description: p.description,
          protocol: p.protocol,
          binary: p.binary,
          args_template: p.args_template,
          model_flag: p.model_flag,
          max_turns_flag: p.max_turns_flag,
          version_args: p.version_args,
          supports_model: p.supports_model,
          default_model: p.default_model,
          k8s_image: p.k8s_image,
          env_vars: p.env_vars,
          stream_json: p.stream_json,
          enabled: !p.enabled,
        },
      });
      await loadPlugins();
      onConfigChanged();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to update plugin");
    }
  };

  const handleDelete = async (id: string) => {
    setError(null);
    setNotice(null);
    try {
      await api.deleteRuntimePlugin(id);
      if (editingId === id) resetForm();
      setNotice(`Removed plugin "${id}"`);
      await loadPlugins();
      onConfigChanged();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to delete plugin");
    }
  };

  const handleTest = async (id: string) => {
    setTestingId(id);
    setError(null);
    try {
      const res = await api.testRuntimePlugin(id);
      setTestResults((prev) => ({ ...prev, [id]: res }));
    } catch (err) {
      setTestResults((prev) => ({
        ...prev,
        [id]: {
          ok: false,
          id,
          binary: null,
          version_output: null,
          error: err instanceof Error ? err.message : "Test failed",
        },
      }));
    } finally {
      setTestingId(null);
    }
  };

  if (!canManageSystem) {
    return (
      <div className="rounded-lg border border-zinc-800 bg-zinc-950/60 p-4 text-xs text-zinc-400">
        Only <span className="font-semibold text-zinc-200">Admin</span> and{" "}
        <span className="font-semibold text-zinc-200">Operator</span> roles can manage pluggable
        agent runtimes.
      </div>
    );
  }

  const installedIds = new Set(plugins.map((p) => p.id));

  return (
    <div className="space-y-5">
      {/* Header / Intro */}
      <div className="flex items-start justify-between gap-2">
        <div>
          <h3 className="text-[11px] font-semibold uppercase tracking-wider text-zinc-400">
            Pluggable Agent Runtimes
          </h3>
          <p className="mt-0.5 text-xs text-zinc-500">
            Bring any external coding agent CLI or ACP binary via declarative manifests — no Rust
            recompilation needed. Drop YAML/JSON files into{" "}
            <code className="font-mono text-zinc-300">&lt;data-dir&gt;/plugins/runtimes/</code> or{" "}
            <code className="font-mono text-zinc-300">.burl/runtimes/</code>, or manage them here.
          </p>
        </div>
        <button
          type="button"
          onClick={() => void loadPlugins()}
          className="inline-flex shrink-0 items-center gap-1 rounded-md border border-zinc-800 bg-zinc-950 px-2 py-1 text-[11px] text-zinc-400 hover:border-zinc-700 hover:text-zinc-200"
        >
          <RefreshCw className={`h-3 w-3 ${loading ? "animate-spin" : ""}`} />
          Refresh
        </button>
      </div>

      {notice && (
        <div className="flex items-center gap-2 rounded-lg border border-emerald-500/30 bg-emerald-500/10 px-3 py-2 text-xs text-emerald-300">
          <CheckCircle2 className="h-3.5 w-3.5 shrink-0" />
          <span>{notice}</span>
        </div>
      )}
      {error && (
        <div className="flex items-center gap-2 rounded-lg border border-rose-500/30 bg-rose-500/10 px-3 py-2 text-xs text-rose-300">
          <AlertCircle className="h-3.5 w-3.5 shrink-0" />
          <span>{error}</span>
        </div>
      )}

      {/* Installed Plugins */}
      <section className="space-y-2">
        <h4 className="text-[11px] font-semibold uppercase tracking-wider text-zinc-400">
          Installed Plugins ({plugins.length})
        </h4>
        {plugins.length === 0 ? (
          <div className="rounded-lg border border-dashed border-zinc-800 bg-zinc-950/40 p-4 text-center text-xs text-zinc-500">
            No runtime plugins installed yet. Install a starter below or register a custom manifest.
          </div>
        ) : (
          <div className="space-y-2">
            {plugins.map((p) => {
              const tr = testResults[p.id];
              return (
                <div
                  key={p.id}
                  className="rounded-lg border border-zinc-800 bg-zinc-950/70 p-3 space-y-2"
                >
                  <div className="flex items-start justify-between gap-2">
                    <div className="min-w-0">
                      <div className="flex flex-wrap items-center gap-1.5">
                        <span className="text-xs font-semibold text-zinc-100">
                          {p.display_name}
                        </span>
                        <code className="rounded bg-zinc-900 px-1.5 py-0.5 font-mono text-[10px] text-amber-300">
                          {p.id}
                        </code>
                        <span className="rounded border border-zinc-700 bg-zinc-900 px-1.5 py-0.5 font-mono text-[10px] text-zinc-300">
                          {p.protocol}
                        </span>
                        <span className="rounded border border-zinc-800 bg-zinc-900/70 px-1.5 py-0.5 text-[10px] text-zinc-400">
                          {p.source}
                        </span>
                        {p.available ? (
                          <span className="inline-flex items-center gap-0.5 text-[10px] text-emerald-400">
                            <CheckCircle2 className="h-3 w-3" />
                            Ready
                          </span>
                        ) : (
                          <span className="text-[10px] text-zinc-500">Not on PATH</span>
                        )}
                      </div>
                      {p.description && (
                        <p className="mt-1 text-[11px] text-zinc-400">{p.description}</p>
                      )}
                      <div className="mt-1 flex flex-wrap items-center gap-x-3 gap-y-0.5 font-mono text-[10px] text-zinc-500">
                        <span>bin: {p.resolved_binary ?? p.binary}</span>
                        {p.k8s_image && <span>image: {p.k8s_image}</span>}
                        {p.secret_env_keys.length > 0 && (
                          <span className="text-amber-400/80">
                            secrets: {p.secret_env_keys.join(", ")}
                          </span>
                        )}
                      </div>
                    </div>

                    <div className="flex shrink-0 items-center gap-1">
                      <button
                        type="button"
                        onClick={() => void handleTest(p.id)}
                        disabled={testingId === p.id}
                        title="Test runtime binary"
                        className="inline-flex items-center gap-1 rounded border border-zinc-800 bg-zinc-900 px-2 py-1 text-[11px] text-zinc-300 hover:border-zinc-700 hover:text-zinc-100 disabled:opacity-50"
                      >
                        {testingId === p.id ? (
                          <Loader2 className="h-3 w-3 animate-spin" />
                        ) : (
                          <Play className="h-3 w-3" />
                        )}
                        Test
                      </button>
                      <button
                        type="button"
                        onClick={() => void handleToggleEnabled(p)}
                        className={`rounded border px-2 py-1 text-[11px] font-medium ${
                          p.enabled
                            ? "border-emerald-500/30 bg-emerald-500/10 text-emerald-300 hover:bg-emerald-500/20"
                            : "border-zinc-800 bg-zinc-900 text-zinc-500 hover:text-zinc-300"
                        }`}
                      >
                        {p.enabled ? "Enabled" : "Disabled"}
                      </button>
                      <button
                        type="button"
                        onClick={() => populateForm(p, true)}
                        title="Edit plugin"
                        className="rounded border border-zinc-800 bg-zinc-900 p-1 text-zinc-400 hover:border-zinc-700 hover:text-zinc-100"
                      >
                        <Pencil className="h-3.5 w-3.5" />
                      </button>
                      {p.source === "settings" && (
                        <button
                          type="button"
                          onClick={() => void handleDelete(p.id)}
                          title="Delete plugin"
                          className="rounded border border-zinc-800 bg-zinc-900 p-1 text-zinc-400 hover:border-rose-500/40 hover:text-rose-400"
                        >
                          <Trash2 className="h-3.5 w-3.5" />
                        </button>
                      )}
                    </div>
                  </div>

                  {tr && (
                    <div
                      className={`rounded border px-2.5 py-1.5 font-mono text-[11px] ${
                        tr.ok
                          ? "border-emerald-500/30 bg-emerald-500/10 text-emerald-300"
                          : "border-rose-500/30 bg-rose-500/10 text-rose-300"
                      }`}
                    >
                      {tr.ok
                        ? `OK (${tr.binary ?? p.binary}): ${tr.version_output ?? "version check succeeded"}`
                        : `Failed: ${tr.error ?? "unknown error"}`}
                    </div>
                  )}
                </div>
              );
            })}
          </div>
        )}
      </section>

      {/* One-Click Starter Catalog */}
      {starters.length > 0 && (
        <section className="space-y-2">
          <h4 className="text-[11px] font-semibold uppercase tracking-wider text-zinc-400">
            Community Starter Catalog
          </h4>
          <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
            {starters.map((s) => {
              const installed = installedIds.has(s.id);
              return (
                <div
                  key={s.id}
                  className="flex flex-col justify-between rounded-lg border border-zinc-800 bg-zinc-950/60 p-3"
                >
                  <div>
                    <div className="flex items-center justify-between gap-2">
                      <span className="text-xs font-semibold text-zinc-100">{s.display_name}</span>
                      <span className="rounded bg-zinc-900 px-1.5 py-0.5 font-mono text-[10px] text-zinc-400">
                        {s.protocol}
                      </span>
                    </div>
                    <p className="mt-1 line-clamp-2 text-[11px] text-zinc-400">{s.description}</p>
                    <p className="mt-1 font-mono text-[10px] text-zinc-500">
                      {s.binary} {s.args_template.join(" ")}
                    </p>
                  </div>
                  <div className="mt-2.5 flex items-center gap-1.5">
                    <button
                      type="button"
                      disabled={saving}
                      onClick={() => void handleInstallStarter(s)}
                      className="inline-flex items-center gap-1 rounded-md border border-amber-500/40 bg-amber-500/10 px-2 py-1 text-[11px] font-medium text-amber-300 hover:bg-amber-500/20 disabled:opacity-50"
                    >
                      <Download className="h-3 w-3" />
                      {installed ? "Reinstall" : "Install"}
                    </button>
                    <button
                      type="button"
                      onClick={() => populateForm(s, false)}
                      className="inline-flex items-center gap-1 rounded-md border border-zinc-800 bg-zinc-900 px-2 py-1 text-[11px] text-zinc-300 hover:border-zinc-700 hover:text-zinc-100"
                    >
                      <Code2 className="h-3 w-3" />
                      Customize
                    </button>
                  </div>
                </div>
              );
            })}
          </div>
        </section>
      )}

      {/* Create / Edit / YAML Import Form */}
      <form
        onSubmit={handleSave}
        className="space-y-3 rounded-lg border border-zinc-800 bg-zinc-950/70 p-4"
      >
        <div className="flex items-center justify-between gap-2">
          <h4 className="flex items-center gap-1.5 text-xs font-semibold text-zinc-200">
            <Plus className="h-3.5 w-3.5 text-amber-400" />
            {editingId ? `Edit Plugin: ${editingId}` : "Register Runtime Plugin"}
          </h4>
          <div className="flex items-center gap-1">
            <button
              type="button"
              onClick={() => setMode("form")}
              className={`rounded px-2 py-0.5 text-[11px] ${
                mode === "form"
                  ? "bg-zinc-800 text-amber-300"
                  : "text-zinc-400 hover:text-zinc-200"
              }`}
            >
              Form
            </button>
            <button
              type="button"
              onClick={() => setMode("yaml")}
              className={`inline-flex items-center gap-1 rounded px-2 py-0.5 text-[11px] ${
                mode === "yaml"
                  ? "bg-zinc-800 text-amber-300"
                  : "text-zinc-400 hover:text-zinc-200"
              }`}
            >
              <FileCode2 className="h-3 w-3" />
              YAML / JSON
            </button>
            {editingId && (
              <button
                type="button"
                onClick={resetForm}
                className="ml-1 inline-flex items-center gap-0.5 rounded px-1.5 py-0.5 text-[11px] text-zinc-400 hover:text-zinc-200"
              >
                <X className="h-3 w-3" />
                Cancel
              </button>
            )}
          </div>
        </div>

        {mode === "yaml" ? (
          <div className="space-y-3">
            <label className="block space-y-1">
              <span className="text-[11px] text-zinc-400">
                Plugin Manifest (YAML or JSON)
              </span>
              <textarea
                rows={12}
                value={yamlManifest}
                onChange={(e) => setYamlManifest(e.target.value)}
                spellCheck={false}
                className="w-full rounded-md border border-zinc-800 bg-zinc-900 p-2.5 font-mono text-[11px] text-zinc-100 focus:border-amber-500/70 focus:outline-none"
              />
            </label>
          </div>
        ) : (
          <div className="space-y-3">
            <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-2">
              <label className="block space-y-1">
                <span className="text-[11px] text-zinc-400">Plugin ID (slug)</span>
                <input
                  type="text"
                  required
                  disabled={Boolean(editingId)}
                  value={pluginId}
                  onChange={(e) => setPluginId(e.target.value)}
                  placeholder="e.g. codex, aider, my-agent"
                  className="w-full rounded-md border border-zinc-800 bg-zinc-900 px-2.5 py-1.5 font-mono text-xs text-zinc-100 focus:border-amber-500/70 focus:outline-none disabled:opacity-60"
                />
              </label>
              <label className="block space-y-1">
                <span className="text-[11px] text-zinc-400">Display Name</span>
                <input
                  type="text"
                  required
                  value={displayName}
                  onChange={(e) => setDisplayName(e.target.value)}
                  placeholder="e.g. OpenAI Codex CLI"
                  className="w-full rounded-md border border-zinc-800 bg-zinc-900 px-2.5 py-1.5 text-xs text-zinc-100 focus:border-amber-500/70 focus:outline-none"
                />
              </label>
            </div>

            <label className="block space-y-1">
              <span className="text-[11px] text-zinc-400">Description</span>
              <input
                type="text"
                value={description}
                onChange={(e) => setDescription(e.target.value)}
                placeholder="Shown in the New Job runtime selector"
                className="w-full rounded-md border border-zinc-800 bg-zinc-900 px-2.5 py-1.5 text-xs text-zinc-100 focus:border-amber-500/70 focus:outline-none"
              />
            </label>

            <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-2">
              <label className="block space-y-1">
                <span className="text-[11px] text-zinc-400">Protocol Adapter</span>
                <select
                  value={protocol}
                  onChange={(e) => setProtocol(e.target.value as RuntimePluginProtocol)}
                  className="w-full rounded-md border border-zinc-800 bg-zinc-900 px-2.5 py-1.5 text-xs text-zinc-100 focus:border-amber-500/70 focus:outline-none"
                >
                  {PROTOCOL_OPTIONS.map((opt) => (
                    <option key={opt.value} value={opt.value}>
                      {opt.label}
                    </option>
                  ))}
                </select>
              </label>
              <label className="block space-y-1">
                <span className="text-[11px] text-zinc-400">Executable Binary</span>
                <input
                  type="text"
                  required
                  value={binary}
                  onChange={(e) => setBinary(e.target.value)}
                  placeholder="e.g. codex or /usr/local/bin/my-agent"
                  className="w-full rounded-md border border-zinc-800 bg-zinc-900 px-2.5 py-1.5 font-mono text-xs text-zinc-100 focus:border-amber-500/70 focus:outline-none"
                />
              </label>
            </div>

            <label className="block space-y-1">
              <span className="text-[11px] text-zinc-400">
                Argv Template (one argument per line — supports{" "}
                <code className="font-mono text-zinc-300">{"{{prompt}}"}</code>,{" "}
                <code className="font-mono text-zinc-300">{"{{model}}"}</code>,{" "}
                <code className="font-mono text-zinc-300">{"{{workspace}}"}</code>,{" "}
                <code className="font-mono text-zinc-300">{"{{max_turns}}"}</code>,{" "}
                <code className="font-mono text-zinc-300">{"{{thinking_token_budget}}"}</code>,{" "}
                <code className="font-mono text-zinc-300">{"{{branch}}"}</code>)
              </span>
              <textarea
                rows={4}
                value={argsText}
                onChange={(e) => setArgsText(e.target.value)}
                spellCheck={false}
                placeholder={"exec\n--json\n{{prompt}}"}
                className="w-full rounded-md border border-zinc-800 bg-zinc-900 p-2 font-mono text-[11px] text-zinc-100 focus:border-amber-500/70 focus:outline-none"
              />
            </label>

            <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-3">
              <label className="block space-y-1">
                <span className="text-[11px] text-zinc-400">Model Flag</span>
                <input
                  type="text"
                  value={modelFlag}
                  onChange={(e) => setModelFlag(e.target.value)}
                  placeholder="--model"
                  className="w-full rounded-md border border-zinc-800 bg-zinc-900 px-2.5 py-1.5 font-mono text-xs text-zinc-100 focus:border-amber-500/70 focus:outline-none"
                />
              </label>
              <label className="block space-y-1">
                <span className="text-[11px] text-zinc-400">Default Model</span>
                <input
                  type="text"
                  value={defaultModel}
                  onChange={(e) => setDefaultModel(e.target.value)}
                  placeholder="optional"
                  className="w-full rounded-md border border-zinc-800 bg-zinc-900 px-2.5 py-1.5 font-mono text-xs text-zinc-100 focus:border-amber-500/70 focus:outline-none"
                />
              </label>
              <label className="block space-y-1">
                <span className="text-[11px] text-zinc-400">Max Turns Flag</span>
                <input
                  type="text"
                  value={maxTurnsFlag}
                  onChange={(e) => setMaxTurnsFlag(e.target.value)}
                  placeholder="optional"
                  className="w-full rounded-md border border-zinc-800 bg-zinc-900 px-2.5 py-1.5 font-mono text-xs text-zinc-100 focus:border-amber-500/70 focus:outline-none"
                />
              </label>
            </div>

            <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-2">
              <label className="block space-y-1">
                <span className="text-[11px] text-zinc-400">
                  Kubernetes Image Override (optional)
                </span>
                <input
                  type="text"
                  value={k8sImage}
                  onChange={(e) => setK8sImage(e.target.value)}
                  placeholder="ghcr.io/org/codex-agent:latest"
                  className="w-full rounded-md border border-zinc-800 bg-zinc-900 px-2.5 py-1.5 font-mono text-xs text-zinc-100 focus:border-amber-500/70 focus:outline-none"
                />
              </label>
              <label className="block space-y-1">
                <span className="text-[11px] text-zinc-400">Version Check Args (one/line)</span>
                <input
                  type="text"
                  value={versionArgsText.replace(/\n/g, " ")}
                  onChange={(e) => setVersionArgsText(e.target.value.split(/\s+/).join("\n"))}
                  placeholder="--version"
                  className="w-full rounded-md border border-zinc-800 bg-zinc-900 px-2.5 py-1.5 font-mono text-xs text-zinc-100 focus:border-amber-500/70 focus:outline-none"
                />
              </label>
            </div>

            <label className="block space-y-1">
              <span className="text-[11px] text-zinc-400">
                Plain Environment Variables (<code className="font-mono">KEY=value</code> per line)
              </span>
              <textarea
                rows={2}
                value={envText}
                onChange={(e) => setEnvText(e.target.value)}
                spellCheck={false}
                placeholder="CODEX_APPROVAL_MODE=full-auto"
                className="w-full rounded-md border border-zinc-800 bg-zinc-900 p-2 font-mono text-[11px] text-zinc-100 focus:border-amber-500/70 focus:outline-none"
              />
            </label>

            {protocol === "stream-json" && (
              <label className="block space-y-1">
                <span className="text-[11px] text-zinc-400">
                  Custom Stream-JSON Field Mapping JSON (optional — leave blank for built-in
                  heuristics)
                </span>
                <textarea
                  rows={4}
                  value={streamJsonDraft}
                  onChange={(e) => setStreamJsonDraft(e.target.value)}
                  spellCheck={false}
                  placeholder='{"type_field":"type","text_field":"item.text","assistant_types":["item.completed"]}'
                  className="w-full rounded-md border border-zinc-800 bg-zinc-900 p-2 font-mono text-[11px] text-zinc-100 focus:border-amber-500/70 focus:outline-none"
                />
              </label>
            )}

            <div className="flex flex-wrap items-center gap-4">
              <label className="flex items-center gap-2 text-xs text-zinc-300">
                <input
                  type="checkbox"
                  checked={supportsModel}
                  onChange={(e) => setSupportsModel(e.target.checked)}
                  className="rounded border-zinc-700 bg-zinc-900 accent-amber-500"
                />
                Supports model selection
              </label>
              <label className="flex items-center gap-2 text-xs text-zinc-300">
                <input
                  type="checkbox"
                  checked={enabled}
                  onChange={(e) => setEnabled(e.target.checked)}
                  className="rounded border-zinc-700 bg-zinc-900 accent-amber-500"
                />
                Enabled in New Job modal
              </label>
            </div>
          </div>
        )}

        {/* Encrypted Secret Env Vars (shared between Form and YAML modes) */}
        <div className="space-y-1.5 border-t border-zinc-800/80 pt-3">
          <label className="block space-y-1">
            <span className="text-[11px] text-zinc-400">
              Encrypted Secret Env Vars (AES-256-GCM, <code className="font-mono">KEY=secret</code>{" "}
              per line — auto-redacted from logs)
            </span>
            <textarea
              rows={2}
              value={secretEnvText}
              onChange={(e) => setSecretEnvText(e.target.value)}
              autoComplete="off"
              spellCheck={false}
              placeholder="OPENAI_API_KEY=sk-..."
              className="w-full rounded-md border border-zinc-800 bg-zinc-900 p-2 font-mono text-[11px] text-zinc-100 focus:border-amber-500/70 focus:outline-none"
            />
          </label>
          {existingSecretKeys.length > 0 && (
            <div className="flex flex-wrap items-center gap-1.5 text-[11px]">
              <span className="text-zinc-500">Stored secrets:</span>
              {existingSecretKeys.map((k) => {
                const marked = removeSecretKeys.includes(k);
                return (
                  <button
                    key={k}
                    type="button"
                    onClick={() =>
                      setRemoveSecretKeys((prev) =>
                        prev.includes(k) ? prev.filter((x) => x !== k) : [...prev, k]
                      )
                    }
                    className={`inline-flex items-center gap-1 rounded border px-1.5 py-0.5 font-mono text-[10px] ${
                      marked
                        ? "border-rose-500/40 bg-rose-500/10 text-rose-300 line-through"
                        : "border-zinc-700 bg-zinc-900 text-amber-300"
                    }`}
                    title={marked ? "Click to keep secret" : "Click to remove secret on save"}
                  >
                    {k}
                    <X className="h-2.5 w-2.5" />
                  </button>
                );
              })}
            </div>
          )}
        </div>

        <button
          type="submit"
          disabled={saving}
          className="inline-flex items-center gap-1.5 rounded-lg bg-amber-500 px-3 py-1.5 text-xs font-semibold text-zinc-950 hover:bg-amber-400 disabled:opacity-50"
        >
          {saving ? <Loader2 className="h-3.5 w-3.5 animate-spin" /> : <Save className="h-3.5 w-3.5" />}
          {saving
            ? "Saving…"
            : mode === "yaml"
              ? "Import Manifest"
              : editingId
                ? "Update Runtime Plugin"
                : "Save Runtime Plugin"}
        </button>
      </form>
    </div>
  );
}
