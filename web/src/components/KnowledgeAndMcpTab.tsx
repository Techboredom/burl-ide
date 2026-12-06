import { useCallback, useEffect, useState, type FormEvent } from "react";
import {
  AlertCircle,
  CheckCircle2,
  Database,
  Loader2,
  Pencil,
  Plug,
  Plus,
  RefreshCw,
  Save,
  Trash2,
} from "lucide-react";
import { api } from "../api";
import type {
  IntegrationTestResult,
  KnowledgeSourceKind,
  KnowledgeSourcePublic,
  McpServerPublic,
  McpTransport,
} from "../types";

interface Props {
  canManageSystem: boolean;
}

const MCP_TRANSPORTS: Array<{ value: McpTransport; label: string; hint: string }> = [
  { value: "stdio", label: "stdio", hint: "Local executable spawned over stdin/stdout" },
  { value: "streamable_http", label: "Streamable HTTP", hint: "MCP over HTTP endpoint" },
  { value: "sse", label: "SSE", hint: "Legacy Server-Sent Events MCP endpoint" },
];

const KS_KINDS: Array<{
  value: KnowledgeSourceKind;
  label: string;
  placeholderEndpoint: string;
  placeholderCollection: string;
}> = [
  {
    value: "qdrant",
    label: "Qdrant",
    placeholderEndpoint: "http://qdrant.internal:6333",
    placeholderCollection: "engineering_docs",
  },
  {
    value: "pgvector",
    label: "pgvector",
    placeholderEndpoint: "postgres://user:pass@db.internal:5432/rag",
    placeholderCollection: "doc_chunks",
  },
  {
    value: "weaviate",
    label: "Weaviate",
    placeholderEndpoint: "http://weaviate.internal:8080",
    placeholderCollection: "KnowledgeBase",
  },
  {
    value: "docs_mcp",
    label: "Docs MCP",
    placeholderEndpoint: "https://mcp.docs.internal/mcp",
    placeholderCollection: "docs",
  },
  {
    value: "http_search",
    label: "HTTP Search",
    placeholderEndpoint: "https://search.internal/v1/query",
    placeholderCollection: "default",
  },
  {
    value: "local_docs",
    label: "Local Docs",
    placeholderEndpoint: "/srv/docs",
    placeholderCollection: "markdown",
  },
];

function parseKeyValueLines(raw: string): Record<string, string> {
  const out: Record<string, string> = {};
  for (const line of raw.split("\n")) {
    const trimmed = line.trim();
    if (!trimmed || trimmed.startsWith("#")) continue;
    const eq = trimmed.indexOf("=");
    if (eq <= 0) continue;
    const k = trimmed.slice(0, eq).trim();
    const v = trimmed.slice(eq + 1).trim();
    if (k) out[k] = v;
  }
  return out;
}

function formatKeyValueLines(map: Record<string, string>): string {
  return Object.entries(map)
    .sort(([a], [b]) => a.localeCompare(b))
    .map(([k, v]) => `${k}=${v}`)
    .join("\n");
}

function parseArgs(raw: string): string[] {
  return raw
    .split(/\s+/)
    .map((s) => s.trim())
    .filter(Boolean);
}

export function KnowledgeAndMcpTab({ canManageSystem }: Props) {
  const [subTab, setSubTab] = useState<"mcp" | "knowledge">("mcp");

  // MCP Servers state
  const [mcpServers, setMcpServers] = useState<McpServerPublic[]>([]);
  const [mcpLoading, setMcpLoading] = useState(false);
  const [mcpErr, setMcpErr] = useState<string | null>(null);
  const [mcpMsg, setMcpMsg] = useState<string | null>(null);
  const [mcpTests, setMcpTests] = useState<Record<string, IntegrationTestResult>>({});
  const [testingMcpId, setTestingMcpId] = useState<string | null>(null);

  const [editMcpId, setEditMcpId] = useState<string | null>(null);
  const [mcpName, setMcpName] = useState("");
  const [mcpDesc, setMcpDesc] = useState("");
  const [mcpTransport, setMcpTransport] = useState<McpTransport>("stdio");
  const [mcpCommand, setMcpCommand] = useState("npx");
  const [mcpArgs, setMcpArgs] = useState("-y @modelcontextprotocol/server-filesystem .");
  const [mcpUrl, setMcpUrl] = useState("http://127.0.0.1:8081/mcp");
  const [mcpEnvText, setMcpEnvText] = useState("");
  const [mcpSecretEnvText, setMcpSecretEnvText] = useState("");
  const [mcpExistingSecretKeys, setMcpExistingSecretKeys] = useState<string[]>([]);
  const [mcpRemoveSecretKeys, setMcpRemoveSecretKeys] = useState<string[]>([]);
  const [mcpAuthHeader, setMcpAuthHeader] = useState("");
  const [mcpEnabled, setMcpEnabled] = useState(true);
  const [savingMcp, setSavingMcp] = useState(false);

  // Knowledge Sources state
  const [sources, setSources] = useState<KnowledgeSourcePublic[]>([]);
  const [ksLoading, setKsLoading] = useState(false);
  const [ksErr, setKsErr] = useState<string | null>(null);
  const [ksMsg, setKsMsg] = useState<string | null>(null);
  const [ksTests, setKsTests] = useState<Record<string, IntegrationTestResult>>({});
  const [testingKsId, setTestingKsId] = useState<string | null>(null);

  const [editKsId, setEditKsId] = useState<string | null>(null);
  const [ksName, setKsName] = useState("");
  const [ksDesc, setKsDesc] = useState("");
  const [ksKind, setKsKind] = useState<KnowledgeSourceKind>("qdrant");
  const [ksEndpoint, setKsEndpoint] = useState("");
  const [ksCollection, setKsCollection] = useState("");
  const [ksEmbedModel, setKsEmbedModel] = useState("");
  const [ksMcpServerId, setKsMcpServerId] = useState("");
  const [ksApiKey, setKsApiKey] = useState("");
  const [ksEnabled, setKsEnabled] = useState(true);
  const [savingKs, setSavingKs] = useState(false);

  const loadAll = useCallback(async () => {
    setMcpLoading(true);
    setKsLoading(true);
    setMcpErr(null);
    setKsErr(null);
    try {
      const [m, k] = await Promise.all([api.listMcpServers(), api.listKnowledgeSources()]);
      setMcpServers(m);
      setSources(k);
    } catch (err) {
      const msg = err instanceof Error ? err.message : "Failed to load MCP & Knowledge settings";
      setMcpErr(msg);
      setKsErr(msg);
    } finally {
      setMcpLoading(false);
      setKsLoading(false);
    }
  }, []);

  useEffect(() => {
    void loadAll();
  }, [loadAll]);

  const resetMcpForm = () => {
    setEditMcpId(null);
    setMcpName("");
    setMcpDesc("");
    setMcpTransport("stdio");
    setMcpCommand("npx");
    setMcpArgs("-y @modelcontextprotocol/server-filesystem .");
    setMcpUrl("http://127.0.0.1:8081/mcp");
    setMcpEnvText("");
    setMcpSecretEnvText("");
    setMcpExistingSecretKeys([]);
    setMcpRemoveSecretKeys([]);
    setMcpAuthHeader("");
    setMcpEnabled(true);
  };

  const startEditMcp = (s: McpServerPublic) => {
    setEditMcpId(s.id);
    setMcpName(s.name);
    setMcpDesc(s.description ?? "");
    setMcpTransport(s.transport);
    setMcpCommand(s.command ?? "");
    setMcpArgs(s.args.join(" "));
    setMcpUrl(s.url ?? "");
    setMcpEnvText(formatKeyValueLines(s.env));
    setMcpSecretEnvText("");
    setMcpExistingSecretKeys(s.secret_env_keys);
    setMcpRemoveSecretKeys([]);
    setMcpAuthHeader("");
    setMcpEnabled(s.enabled);
    setMcpErr(null);
    setMcpMsg(null);
  };

  const handleSaveMcp = async (e: FormEvent) => {
    e.preventDefault();
    setSavingMcp(true);
    setMcpErr(null);
    setMcpMsg(null);
    try {
      const saved = await api.upsertMcpServer({
        id: editMcpId ?? undefined,
        name: mcpName.trim(),
        description: mcpDesc.trim() || undefined,
        transport: mcpTransport,
        command: mcpTransport === "stdio" ? mcpCommand.trim() : undefined,
        args: mcpTransport === "stdio" ? parseArgs(mcpArgs) : [],
        url: mcpTransport !== "stdio" ? mcpUrl.trim() : undefined,
        env: parseKeyValueLines(mcpEnvText),
        secret_env: parseKeyValueLines(mcpSecretEnvText),
        remove_secret_env_keys: mcpRemoveSecretKeys,
        auth_header: mcpAuthHeader.trim() || undefined,
        enabled: mcpEnabled,
      });
      setMcpMsg(editMcpId ? `Updated MCP server "${saved.name}"` : `Added MCP server "${saved.name}"`);
      resetMcpForm();
      await loadAll();
    } catch (err) {
      setMcpErr(err instanceof Error ? err.message : "Failed to save MCP server");
    } finally {
      setSavingMcp(false);
    }
  };

  const handleDeleteMcp = async (id: string) => {
    setMcpErr(null);
    setMcpMsg(null);
    try {
      await api.deleteMcpServer(id);
      if (editMcpId === id) resetMcpForm();
      await loadAll();
    } catch (err) {
      setMcpErr(err instanceof Error ? err.message : "Failed to delete MCP server");
    }
  };

  const handleTestMcp = async (id: string) => {
    setTestingMcpId(id);
    setMcpErr(null);
    try {
      const res = await api.testMcpServer(id);
      setMcpTests((prev) => ({ ...prev, [id]: res }));
    } catch (err) {
      setMcpErr(err instanceof Error ? err.message : "MCP health check failed");
    } finally {
      setTestingMcpId(null);
    }
  };

  const resetKsForm = () => {
    setEditKsId(null);
    setKsName("");
    setKsDesc("");
    setKsKind("qdrant");
    setKsEndpoint("");
    setKsCollection("");
    setKsEmbedModel("");
    setKsMcpServerId("");
    setKsApiKey("");
    setKsEnabled(true);
  };

  const startEditKs = (s: KnowledgeSourcePublic) => {
    setEditKsId(s.id);
    setKsName(s.name);
    setKsDesc(s.description ?? "");
    setKsKind(s.kind);
    setKsEndpoint(s.endpoint ?? "");
    setKsCollection(s.collection_or_index ?? "");
    setKsEmbedModel(s.embedding_model ?? "");
    setKsMcpServerId(s.mcp_server_id ?? "");
    setKsApiKey("");
    setKsEnabled(s.enabled);
    setKsErr(null);
    setKsMsg(null);
  };

  const handleSaveKs = async (e: FormEvent) => {
    e.preventDefault();
    setSavingKs(true);
    setKsErr(null);
    setKsMsg(null);
    try {
      const saved = await api.upsertKnowledgeSource({
        id: editKsId ?? undefined,
        name: ksName.trim(),
        description: ksDesc.trim() || undefined,
        kind: ksKind,
        endpoint: ksEndpoint.trim() || undefined,
        collection_or_index: ksCollection.trim() || undefined,
        embedding_model: ksEmbedModel.trim() || undefined,
        mcp_server_id: ksMcpServerId.trim() || undefined,
        api_key: ksApiKey.trim() || undefined,
        enabled: ksEnabled,
      });
      setKsMsg(
        editKsId
          ? `Updated Knowledge Source "${saved.name}"`
          : `Added Knowledge Source "${saved.name}"`
      );
      resetKsForm();
      await loadAll();
    } catch (err) {
      setKsErr(err instanceof Error ? err.message : "Failed to save Knowledge Source");
    } finally {
      setSavingKs(false);
    }
  };

  const handleDeleteKs = async (id: string) => {
    setKsErr(null);
    setKsMsg(null);
    try {
      await api.deleteKnowledgeSource(id);
      if (editKsId === id) resetKsForm();
      await loadAll();
    } catch (err) {
      setKsErr(err instanceof Error ? err.message : "Failed to delete Knowledge Source");
    }
  };

  const handleTestKs = async (id: string) => {
    setTestingKsId(id);
    setKsErr(null);
    try {
      const res = await api.testKnowledgeSource(id);
      setKsTests((prev) => ({ ...prev, [id]: res }));
    } catch (err) {
      setKsErr(err instanceof Error ? err.message : "Knowledge Source health check failed");
    } finally {
      setTestingKsId(null);
    }
  };

  const activeKsPreset = KS_KINDS.find((k) => k.value === ksKind) ?? KS_KINDS[0];

  return (
    <div className="space-y-5">
      <div className="rounded-lg border border-zinc-800 bg-zinc-950/60 p-3 text-xs text-zinc-400">
        Configure encrypted-at-rest <span className="text-zinc-200 font-medium">MCP Servers</span>{" "}
        and <span className="text-zinc-200 font-medium">Knowledge Sources</span> (vector databases,
        docs search, or local corpora). Reference them by name or ID in pipeline YAML via{" "}
        <code className="text-amber-300">mcp_servers:</code> and{" "}
        <code className="text-amber-300">knowledge_sources:</code> to automatically wire{" "}
        <code className="text-zinc-300">BURL_MCP_SERVERS_JSON</code> and{" "}
        <code className="text-zinc-300">BURL_KNOWLEDGE_SOURCES_JSON</code> into each stage.
      </div>

      <div className="flex items-center justify-between gap-2">
        <div className="inline-flex rounded-lg border border-zinc-800 bg-zinc-950 p-0.5 text-xs">
          <button
            type="button"
            onClick={() => setSubTab("mcp")}
            className={`inline-flex items-center gap-1.5 rounded-md px-3 py-1.5 font-medium transition ${
              subTab === "mcp"
                ? "bg-zinc-800 text-amber-300"
                : "text-zinc-400 hover:text-zinc-200"
            }`}
          >
            <Plug className="h-3.5 w-3.5" />
            MCP Servers ({mcpServers.length})
          </button>
          <button
            type="button"
            onClick={() => setSubTab("knowledge")}
            className={`inline-flex items-center gap-1.5 rounded-md px-3 py-1.5 font-medium transition ${
              subTab === "knowledge"
                ? "bg-zinc-800 text-amber-300"
                : "text-zinc-400 hover:text-zinc-200"
            }`}
          >
            <Database className="h-3.5 w-3.5" />
            Knowledge Sources ({sources.length})
          </button>
        </div>
        <button
          type="button"
          onClick={() => void loadAll()}
          className="inline-flex items-center gap-1 rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 text-[11px] text-zinc-400 hover:border-zinc-700 hover:text-zinc-200"
        >
          <RefreshCw className={`h-3 w-3 ${mcpLoading || ksLoading ? "animate-spin" : ""}`} />
          Refresh
        </button>
      </div>

      {/* ================= MCP SERVERS ================= */}
      {subTab === "mcp" && (
        <div className="space-y-4">
          {mcpErr && (
            <div className="flex items-start gap-2 rounded-lg border border-rose-500/30 bg-rose-500/10 p-2.5 text-xs text-rose-200">
              <AlertCircle className="mt-0.5 h-3.5 w-3.5 shrink-0" />
              <span>{mcpErr}</span>
            </div>
          )}
          {mcpMsg && (
            <div className="flex items-start gap-2 rounded-lg border border-emerald-500/30 bg-emerald-500/10 p-2.5 text-xs text-emerald-200">
              <CheckCircle2 className="mt-0.5 h-3.5 w-3.5 shrink-0" />
              <span>{mcpMsg}</span>
            </div>
          )}

          {/* Existing MCP servers */}
          <div className="space-y-2">
            {mcpServers.length === 0 ? (
              <div className="rounded-lg border border-dashed border-zinc-800 p-4 text-center text-xs text-zinc-500">
                No MCP servers configured yet.
              </div>
            ) : (
              mcpServers.map((s) => {
                const test = mcpTests[s.id];
                return (
                  <div
                    key={s.id}
                    className="rounded-lg border border-zinc-800 bg-zinc-950/70 p-3 space-y-2"
                  >
                    <div className="flex items-start justify-between gap-2">
                      <div className="min-w-0">
                        <div className="flex flex-wrap items-center gap-1.5">
                          <span className="text-xs font-semibold text-zinc-100">{s.name}</span>
                          <span className="rounded bg-zinc-800 px-1.5 py-0.5 font-mono text-[10px] text-amber-300">
                            {s.transport}
                          </span>
                          {!s.enabled && (
                            <span className="rounded bg-zinc-800 px-1.5 py-0.5 text-[10px] text-zinc-500">
                              disabled
                            </span>
                          )}
                          {s.has_auth_header && (
                            <span className="rounded bg-emerald-500/10 px-1.5 py-0.5 text-[10px] text-emerald-300">
                              auth encrypted
                            </span>
                          )}
                          {s.secret_env_keys.length > 0 && (
                            <span className="rounded bg-emerald-500/10 px-1.5 py-0.5 text-[10px] text-emerald-300">
                              {s.secret_env_keys.length} secret env
                            </span>
                          )}
                        </div>
                        <div className="mt-1 truncate font-mono text-[11px] text-zinc-400">
                          {s.transport === "stdio"
                            ? `${s.command ?? ""} ${s.args.join(" ")}`.trim()
                            : s.url ?? ""}
                        </div>
                        {s.description && (
                          <div className="mt-0.5 text-[11px] text-zinc-500">{s.description}</div>
                        )}
                      </div>

                      {canManageSystem && (
                        <div className="flex shrink-0 items-center gap-1">
                          <button
                            type="button"
                            onClick={() => void handleTestMcp(s.id)}
                            disabled={testingMcpId === s.id}
                            className="rounded border border-zinc-700 bg-zinc-900 px-2 py-1 text-[11px] text-zinc-300 hover:bg-zinc-800 disabled:opacity-50"
                          >
                            {testingMcpId === s.id ? (
                              <Loader2 className="h-3 w-3 animate-spin" />
                            ) : (
                              "Test"
                            )}
                          </button>
                          <button
                            type="button"
                            onClick={() => startEditMcp(s)}
                            className="rounded p-1 text-zinc-400 hover:bg-zinc-800 hover:text-zinc-100"
                            title="Edit MCP server"
                          >
                            <Pencil className="h-3.5 w-3.5" />
                          </button>
                          <button
                            type="button"
                            onClick={() => void handleDeleteMcp(s.id)}
                            className="rounded p-1 text-zinc-400 hover:bg-rose-500/15 hover:text-rose-300"
                            title="Delete MCP server"
                          >
                            <Trash2 className="h-3.5 w-3.5" />
                          </button>
                        </div>
                      )}
                    </div>

                    {test && (
                      <div
                        className={`rounded border px-2.5 py-1.5 text-[11px] ${
                          test.ok
                            ? "border-emerald-500/30 bg-emerald-500/10 text-emerald-200"
                            : "border-rose-500/30 bg-rose-500/10 text-rose-200"
                        }`}
                      >
                        <span className="font-medium">{test.ok ? "OK" : "Failed"}</span> (
                        {test.latency_ms}ms): {test.message}
                      </div>
                    )}
                  </div>
                );
              })
            )}
          </div>

          {canManageSystem && (
            <form
              onSubmit={handleSaveMcp}
              className="space-y-3 rounded-lg border border-zinc-800 bg-zinc-950/60 p-3.5"
            >
              <div className="flex items-center justify-between">
                <h4 className="text-xs font-semibold text-zinc-200">
                  {editMcpId ? "Edit MCP Server" : "Add MCP Server"}
                </h4>
                {editMcpId && (
                  <button
                    type="button"
                    onClick={resetMcpForm}
                    className="text-[11px] text-zinc-400 hover:text-zinc-200"
                  >
                    Cancel edit
                  </button>
                )}
              </div>

              <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-2">
                <div>
                  <label className="mb-1 block text-[11px] text-zinc-400">Name</label>
                  <input
                    required
                    value={mcpName}
                    onChange={(e) => setMcpName(e.target.value)}
                    placeholder="docs-mcp"
                    className="w-full rounded-md border border-zinc-700 bg-zinc-900 px-2.5 py-1.5 text-xs text-zinc-100 outline-none focus:border-amber-400"
                  />
                </div>
                <div>
                  <label className="mb-1 block text-[11px] text-zinc-400">Transport</label>
                  <select
                    value={mcpTransport}
                    onChange={(e) => setMcpTransport(e.target.value as McpTransport)}
                    className="w-full rounded-md border border-zinc-700 bg-zinc-900 px-2.5 py-1.5 text-xs text-zinc-100 outline-none focus:border-amber-400"
                  >
                    {MCP_TRANSPORTS.map((t) => (
                      <option key={t.value} value={t.value}>
                        {t.label} — {t.hint}
                      </option>
                    ))}
                  </select>
                </div>
              </div>

              <div>
                <label className="mb-1 block text-[11px] text-zinc-400">Description</label>
                <input
                  value={mcpDesc}
                  onChange={(e) => setMcpDesc(e.target.value)}
                  placeholder="Optional description of tools exposed by this MCP server"
                  className="w-full rounded-md border border-zinc-700 bg-zinc-900 px-2.5 py-1.5 text-xs text-zinc-100 outline-none focus:border-amber-400"
                />
              </div>

              {mcpTransport === "stdio" ? (
                <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-3">
                  <div>
                    <label className="mb-1 block text-[11px] text-zinc-400">Command</label>
                    <input
                      required
                      value={mcpCommand}
                      onChange={(e) => setMcpCommand(e.target.value)}
                      placeholder="npx"
                      className="w-full rounded-md border border-zinc-700 bg-zinc-900 px-2.5 py-1.5 font-mono text-xs text-zinc-100 outline-none focus:border-amber-400"
                    />
                  </div>
                  <div className="sm:col-span-2">
                    <label className="mb-1 block text-[11px] text-zinc-400">
                      Args (space-separated)
                    </label>
                    <input
                      value={mcpArgs}
                      onChange={(e) => setMcpArgs(e.target.value)}
                      placeholder="-y @modelcontextprotocol/server-github"
                      className="w-full rounded-md border border-zinc-700 bg-zinc-900 px-2.5 py-1.5 font-mono text-xs text-zinc-100 outline-none focus:border-amber-400"
                    />
                  </div>
                </div>
              ) : (
                <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-2">
                  <div>
                    <label className="mb-1 block text-[11px] text-zinc-400">Endpoint URL</label>
                    <input
                      required
                      value={mcpUrl}
                      onChange={(e) => setMcpUrl(e.target.value)}
                      placeholder="https://mcp.internal/v1"
                      className="w-full rounded-md border border-zinc-700 bg-zinc-900 px-2.5 py-1.5 font-mono text-xs text-zinc-100 outline-none focus:border-amber-400"
                    />
                  </div>
                  <div>
                    <label className="mb-1 block text-[11px] text-zinc-400">
                      Authorization Header (encrypted)
                    </label>
                    <input
                      type="password"
                      value={mcpAuthHeader}
                      onChange={(e) => setMcpAuthHeader(e.target.value)}
                      placeholder={editMcpId ? "Leave blank to keep existing" : "Bearer ..."}
                      className="w-full rounded-md border border-zinc-700 bg-zinc-900 px-2.5 py-1.5 font-mono text-xs text-zinc-100 outline-none focus:border-amber-400"
                    />
                  </div>
                </div>
              )}

              <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-2">
                <div>
                  <label className="mb-1 block text-[11px] text-zinc-400">
                    Plain Env Vars (KEY=VALUE per line)
                  </label>
                  <textarea
                    rows={2}
                    value={mcpEnvText}
                    onChange={(e) => setMcpEnvText(e.target.value)}
                    placeholder="MCP_LOG_LEVEL=info"
                    className="w-full rounded-md border border-zinc-700 bg-zinc-900 px-2.5 py-1.5 font-mono text-[11px] text-zinc-100 outline-none focus:border-amber-400"
                  />
                </div>
                <div>
                  <label className="mb-1 block text-[11px] text-zinc-400">
                    Add/Update Secret Env (encrypted)
                  </label>
                  <textarea
                    rows={2}
                    value={mcpSecretEnvText}
                    onChange={(e) => setMcpSecretEnvText(e.target.value)}
                    placeholder="GITHUB_PERSONAL_ACCESS_TOKEN=..."
                    className="w-full rounded-md border border-zinc-700 bg-zinc-900 px-2.5 py-1.5 font-mono text-[11px] text-zinc-100 outline-none focus:border-amber-400"
                  />
                </div>
              </div>

              {mcpExistingSecretKeys.length > 0 && (
                <div className="flex flex-wrap items-center gap-1.5 text-[11px]">
                  <span className="text-zinc-500">Stored secret keys:</span>
                  {mcpExistingSecretKeys.map((k) => {
                    const marked = mcpRemoveSecretKeys.includes(k);
                    return (
                      <button
                        key={k}
                        type="button"
                        onClick={() =>
                          setMcpRemoveSecretKeys((prev) =>
                            prev.includes(k) ? prev.filter((x) => x !== k) : [...prev, k]
                          )
                        }
                        className={`rounded border px-1.5 py-0.5 font-mono text-[10px] ${
                          marked
                            ? "border-rose-500/40 bg-rose-500/15 text-rose-300 line-through"
                            : "border-zinc-700 bg-zinc-900 text-zinc-300"
                        }`}
                        title="Click to toggle removal on save"
                      >
                        {k}
                      </button>
                    );
                  })}
                </div>
              )}

              <div className="flex items-center justify-between pt-1">
                <label className="inline-flex items-center gap-2 text-xs text-zinc-300">
                  <input
                    type="checkbox"
                    checked={mcpEnabled}
                    onChange={(e) => setMcpEnabled(e.target.checked)}
                    className="rounded border-zinc-700 bg-zinc-900 accent-amber-400"
                  />
                  Enabled
                </label>
                <button
                  type="submit"
                  disabled={savingMcp || !mcpName.trim()}
                  className="inline-flex items-center gap-1.5 rounded-md bg-amber-400 px-3 py-1.5 text-xs font-semibold text-zinc-950 hover:bg-amber-300 disabled:opacity-50"
                >
                  {savingMcp ? (
                    <Loader2 className="h-3.5 w-3.5 animate-spin" />
                  ) : editMcpId ? (
                    <Save className="h-3.5 w-3.5" />
                  ) : (
                    <Plus className="h-3.5 w-3.5" />
                  )}
                  {editMcpId ? "Update MCP Server" : "Add MCP Server"}
                </button>
              </div>
            </form>
          )}
        </div>
      )}

      {/* ================= KNOWLEDGE SOURCES ================= */}
      {subTab === "knowledge" && (
        <div className="space-y-4">
          {ksErr && (
            <div className="flex items-start gap-2 rounded-lg border border-rose-500/30 bg-rose-500/10 p-2.5 text-xs text-rose-200">
              <AlertCircle className="mt-0.5 h-3.5 w-3.5 shrink-0" />
              <span>{ksErr}</span>
            </div>
          )}
          {ksMsg && (
            <div className="flex items-start gap-2 rounded-lg border border-emerald-500/30 bg-emerald-500/10 p-2.5 text-xs text-emerald-200">
              <CheckCircle2 className="mt-0.5 h-3.5 w-3.5 shrink-0" />
              <span>{ksMsg}</span>
            </div>
          )}

          <div className="space-y-2">
            {sources.length === 0 ? (
              <div className="rounded-lg border border-dashed border-zinc-800 p-4 text-center text-xs text-zinc-500">
                No Knowledge Sources configured yet.
              </div>
            ) : (
              sources.map((s) => {
                const test = ksTests[s.id];
                const linkedMcp = s.mcp_server_id
                  ? mcpServers.find((m) => m.id === s.mcp_server_id)
                  : null;
                return (
                  <div
                    key={s.id}
                    className="rounded-lg border border-zinc-800 bg-zinc-950/70 p-3 space-y-2"
                  >
                    <div className="flex items-start justify-between gap-2">
                      <div className="min-w-0">
                        <div className="flex flex-wrap items-center gap-1.5">
                          <span className="text-xs font-semibold text-zinc-100">{s.name}</span>
                          <span className="rounded bg-zinc-800 px-1.5 py-0.5 font-mono text-[10px] text-sky-300">
                            {s.kind}
                          </span>
                          {s.collection_or_index && (
                            <span className="rounded bg-zinc-800/80 px-1.5 py-0.5 font-mono text-[10px] text-zinc-300">
                              {s.collection_or_index}
                            </span>
                          )}
                          {s.has_api_key && (
                            <span className="rounded bg-emerald-500/10 px-1.5 py-0.5 text-[10px] text-emerald-300">
                              key encrypted
                            </span>
                          )}
                          {linkedMcp && (
                            <span className="rounded bg-amber-500/10 px-1.5 py-0.5 text-[10px] text-amber-300">
                              MCP: {linkedMcp.name}
                            </span>
                          )}
                          {!s.enabled && (
                            <span className="rounded bg-zinc-800 px-1.5 py-0.5 text-[10px] text-zinc-500">
                              disabled
                            </span>
                          )}
                        </div>
                        {s.endpoint && (
                          <div className="mt-1 truncate font-mono text-[11px] text-zinc-400">
                            {s.endpoint}
                          </div>
                        )}
                        {s.embedding_model && (
                          <div className="mt-0.5 text-[11px] text-zinc-500">
                            Embedding model: <span className="font-mono text-zinc-300">{s.embedding_model}</span>
                          </div>
                        )}
                      </div>

                      {canManageSystem && (
                        <div className="flex shrink-0 items-center gap-1">
                          <button
                            type="button"
                            onClick={() => void handleTestKs(s.id)}
                            disabled={testingKsId === s.id}
                            className="rounded border border-zinc-700 bg-zinc-900 px-2 py-1 text-[11px] text-zinc-300 hover:bg-zinc-800 disabled:opacity-50"
                          >
                            {testingKsId === s.id ? (
                              <Loader2 className="h-3 w-3 animate-spin" />
                            ) : (
                              "Test"
                            )}
                          </button>
                          <button
                            type="button"
                            onClick={() => startEditKs(s)}
                            className="rounded p-1 text-zinc-400 hover:bg-zinc-800 hover:text-zinc-100"
                            title="Edit Knowledge Source"
                          >
                            <Pencil className="h-3.5 w-3.5" />
                          </button>
                          <button
                            type="button"
                            onClick={() => void handleDeleteKs(s.id)}
                            className="rounded p-1 text-zinc-400 hover:bg-rose-500/15 hover:text-rose-300"
                            title="Delete Knowledge Source"
                          >
                            <Trash2 className="h-3.5 w-3.5" />
                          </button>
                        </div>
                      )}
                    </div>

                    {test && (
                      <div
                        className={`rounded border px-2.5 py-1.5 text-[11px] ${
                          test.ok
                            ? "border-emerald-500/30 bg-emerald-500/10 text-emerald-200"
                            : "border-rose-500/30 bg-rose-500/10 text-rose-200"
                        }`}
                      >
                        <span className="font-medium">{test.ok ? "OK" : "Failed"}</span> (
                        {test.latency_ms}ms): {test.message}
                      </div>
                    )}
                  </div>
                );
              })
            )}
          </div>

          {canManageSystem && (
            <form
              onSubmit={handleSaveKs}
              className="space-y-3 rounded-lg border border-zinc-800 bg-zinc-950/60 p-3.5"
            >
              <div className="flex items-center justify-between">
                <h4 className="text-xs font-semibold text-zinc-200">
                  {editKsId ? "Edit Knowledge Source" : "Add Knowledge Source"}
                </h4>
                {editKsId && (
                  <button
                    type="button"
                    onClick={resetKsForm}
                    className="text-[11px] text-zinc-400 hover:text-zinc-200"
                  >
                    Cancel edit
                  </button>
                )}
              </div>

              <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-2">
                <div>
                  <label className="mb-1 block text-[11px] text-zinc-400">Name</label>
                  <input
                    required
                    value={ksName}
                    onChange={(e) => setKsName(e.target.value)}
                    placeholder="company-docs"
                    className="w-full rounded-md border border-zinc-700 bg-zinc-900 px-2.5 py-1.5 text-xs text-zinc-100 outline-none focus:border-amber-400"
                  />
                </div>
                <div>
                  <label className="mb-1 block text-[11px] text-zinc-400">Kind</label>
                  <select
                    value={ksKind}
                    onChange={(e) => setKsKind(e.target.value as KnowledgeSourceKind)}
                    className="w-full rounded-md border border-zinc-700 bg-zinc-900 px-2.5 py-1.5 text-xs text-zinc-100 outline-none focus:border-amber-400"
                  >
                    {KS_KINDS.map((k) => (
                      <option key={k.value} value={k.value}>
                        {k.label}
                      </option>
                    ))}
                  </select>
                </div>
              </div>

              <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-2">
                <div>
                  <label className="mb-1 block text-[11px] text-zinc-400">
                    {ksKind === "local_docs" ? "Local Path" : "Endpoint / DSN"}
                  </label>
                  <input
                    value={ksEndpoint}
                    onChange={(e) => setKsEndpoint(e.target.value)}
                    placeholder={activeKsPreset.placeholderEndpoint}
                    className="w-full rounded-md border border-zinc-700 bg-zinc-900 px-2.5 py-1.5 font-mono text-xs text-zinc-100 outline-none focus:border-amber-400"
                  />
                </div>
                <div>
                  <label className="mb-1 block text-[11px] text-zinc-400">
                    Collection / Index / Table
                  </label>
                  <input
                    value={ksCollection}
                    onChange={(e) => setKsCollection(e.target.value)}
                    placeholder={activeKsPreset.placeholderCollection}
                    className="w-full rounded-md border border-zinc-700 bg-zinc-900 px-2.5 py-1.5 font-mono text-xs text-zinc-100 outline-none focus:border-amber-400"
                  />
                </div>
              </div>

              <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-2">
                <div>
                  <label className="mb-1 block text-[11px] text-zinc-400">
                    Embedding Model (optional)
                  </label>
                  <input
                    value={ksEmbedModel}
                    onChange={(e) => setKsEmbedModel(e.target.value)}
                    placeholder="nomic-embed-text"
                    className="w-full rounded-md border border-zinc-700 bg-zinc-900 px-2.5 py-1.5 font-mono text-xs text-zinc-100 outline-none focus:border-amber-400"
                  />
                </div>
                <div>
                  <label className="mb-1 block text-[11px] text-zinc-400">
                    API Key / Token (encrypted)
                  </label>
                  <input
                    type="password"
                    value={ksApiKey}
                    onChange={(e) => setKsApiKey(e.target.value)}
                    placeholder={editKsId ? "Leave blank to keep existing" : "Optional API key"}
                    className="w-full rounded-md border border-zinc-700 bg-zinc-900 px-2.5 py-1.5 font-mono text-xs text-zinc-100 outline-none focus:border-amber-400"
                  />
                </div>
              </div>

              <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-2">
                <div>
                  <label className="mb-1 block text-[11px] text-zinc-400">
                    Linked MCP Server (optional)
                  </label>
                  <select
                    value={ksMcpServerId}
                    onChange={(e) => setKsMcpServerId(e.target.value)}
                    className="w-full rounded-md border border-zinc-700 bg-zinc-900 px-2.5 py-1.5 text-xs text-zinc-100 outline-none focus:border-amber-400"
                  >
                    <option value="">None</option>
                    {mcpServers.map((m) => (
                      <option key={m.id} value={m.id}>
                        {m.name} ({m.transport})
                      </option>
                    ))}
                  </select>
                </div>
                <div>
                  <label className="mb-1 block text-[11px] text-zinc-400">Description</label>
                  <input
                    value={ksDesc}
                    onChange={(e) => setKsDesc(e.target.value)}
                    placeholder="Architecture docs & runbooks"
                    className="w-full rounded-md border border-zinc-700 bg-zinc-900 px-2.5 py-1.5 text-xs text-zinc-100 outline-none focus:border-amber-400"
                  />
                </div>
              </div>

              <div className="flex items-center justify-between pt-1">
                <label className="inline-flex items-center gap-2 text-xs text-zinc-300">
                  <input
                    type="checkbox"
                    checked={ksEnabled}
                    onChange={(e) => setKsEnabled(e.target.checked)}
                    className="rounded border-zinc-700 bg-zinc-900 accent-amber-400"
                  />
                  Enabled
                </label>
                <button
                  type="submit"
                  disabled={savingKs || !ksName.trim()}
                  className="inline-flex items-center gap-1.5 rounded-md bg-amber-400 px-3 py-1.5 text-xs font-semibold text-zinc-950 hover:bg-amber-300 disabled:opacity-50"
                >
                  {savingKs ? (
                    <Loader2 className="h-3.5 w-3.5 animate-spin" />
                  ) : editKsId ? (
                    <Save className="h-3.5 w-3.5" />
                  ) : (
                    <Plus className="h-3.5 w-3.5" />
                  )}
                  {editKsId ? "Update Knowledge Source" : "Add Knowledge Source"}
                </button>
              </div>
            </form>
          )}
        </div>
      )}
    </div>
  );
}
