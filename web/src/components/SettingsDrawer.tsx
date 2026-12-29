import { useCallback, useEffect, useState, type FormEvent } from "react";
import {
  AlertCircle,
  Bell,
  Bookmark,
  CheckCircle2,
  Cpu,
  FileCode2,
  GitPullRequest,
  KeyRound,
  LayoutGrid,
  Loader2,
  LogIn,
  Pencil,
  Play,
  Plug,
  Plus,
  Puzzle,
  RefreshCw,
  RotateCcw,
  Save,
  Server,
  Settings,
  ShieldCheck,
  Sparkles,
  Terminal,
  Trash2,
  Users,
  X,
} from "lucide-react";
import { api } from "../api";
import type {
  AgentKind,
  CliConfigFileResponse,
  GitCredentialKind,
  GitCredentialPublic,
  MeResponse,
  ModelProviderKind,
  ModelProviderPublic,
  PolicyAction,
  PolicyRule,
  PolicyTarget,
  ProviderTestResult,
  RuntimeConfigPublic,
  RuntimeTestResult,
  ServerInfo,
} from "../types";
import { formatKeyValueLines, parseExtraArgs, parseKeyValueLines } from "../utils/format";
import { DEFAULT_TEMPLATES, type JobTemplate } from "../utils/templates";
import { ApiTokensTab } from "./ApiTokensTab";
import { BurlLockup } from "./BurlBrand";
import { ComputeNodesTab } from "./ComputeNodesTab";
import { ForgeIntegrationsTab } from "./ForgeIntegrationsTab";
import { KnowledgeAndMcpTab } from "./KnowledgeAndMcpTab";
import { ProviderAccountsTab } from "./ProviderAccountsTab";
import { RuntimePluginsTab } from "./RuntimePluginsTab";
import { TeamAndAuditTab } from "./TeamAndAuditTab";
import { JobQueueLimitsSection } from "./JobQueueLimitsSection";
import { WorkspaceLocationSection } from "./WorkspaceLocationSection";
import { AutoSpawnSection } from "./AutoSpawnSection";
import { SlurmClusterSection } from "./SlurmClusterSection";
import { WebPushAndPwaSection } from "./WebPushAndPwaSection";

export type SettingsTab = "general" | "tokens" | "team" | "nodes" | "providers" | "accounts" | "runtimes" | "plugins" | "mcp-knowledge" | "forge" | "git-auth" | "policies";

interface Props {
  open: boolean;
  me: MeResponse | null;
  initialTab?: SettingsTab;
  serverInfo: ServerInfo | null;
  templates: JobTemplate[];
  desktopAlertsEnabled: boolean;
  onDesktopAlertsChange: (enabled: boolean) => void;
  onConfigChanged: () => void;
  onClose: () => void;
  onResetLayout: () => void;
  onDeleteTemplate: (id: string) => void;
  onResetTemplates: () => void;
  onLaunchTemplate: (tpl: JobTemplate) => void;
}

const PROVIDER_PRESETS: Array<{
  kind: ModelProviderKind;
  label: string;
  defaultName: string;
  defaultUrl: string;
  placeholderModel: string;
  needsKey: boolean;
}> = [
  {
    kind: "ollama",
    label: "Ollama",
    defaultName: "Local Ollama",
    defaultUrl: "http://127.0.0.1:11434",
    placeholderModel: "qwen2.5-coder:32b",
    needsKey: false,
  },
  {
    kind: "lm-studio",
    label: "LM Studio",
    defaultName: "LM Studio",
    defaultUrl: "http://127.0.0.1:1234/v1",
    placeholderModel: "qwen2.5-coder-14b-instruct",
    needsKey: false,
  },
  {
    kind: "vllm",
    label: "vLLM",
    defaultName: "vLLM Server",
    defaultUrl: "http://127.0.0.1:8000/v1",
    placeholderModel: "Qwen/Qwen2.5-Coder-32B-Instruct",
    needsKey: false,
  },
  {
    kind: "bifrost",
    label: "Bifrost",
    defaultName: "Bifrost Gateway",
    defaultUrl: "http://127.0.0.1:8080/v1",
    placeholderModel: "paddock/nemochonk-nano-95b-a7b",
    needsKey: true,
  },
  {
    kind: "litellm",
    label: "LiteLLM",
    defaultName: "LiteLLM Proxy",
    defaultUrl: "http://127.0.0.1:4000/v1",
    placeholderModel: "openai/gpt-4o",
    needsKey: true,
  },
  {
    kind: "aws-bedrock",
    label: "AWS Bedrock",
    defaultName: "AWS Bedrock",
    defaultUrl: "https://bedrock-runtime.us-east-1.amazonaws.com",
    placeholderModel: "anthropic.claude-sonnet-4-20250514-v1:0",
    needsKey: true,
  },
  {
    kind: "azure-foundry",
    label: "Azure Foundry",
    defaultName: "Azure AI Foundry",
    defaultUrl: "https://YOUR-RESOURCE.services.ai.azure.com/openai/v1",
    placeholderModel: "gpt-4o",
    needsKey: true,
  },
  {
    kind: "vertex-ai",
    label: "Vertex AI",
    defaultName: "Google Vertex AI",
    defaultUrl:
      "https://us-central1-aiplatform.googleapis.com/v1beta1/projects/YOUR-PROJECT/locations/us-central1/endpoints/openapi",
    placeholderModel: "google/gemini-2.5-pro",
    needsKey: true,
  },
  {
    kind: "openai-compatible",
    label: "OpenAI-Compat",
    defaultName: "OpenAI / OpenRouter",
    defaultUrl: "https://api.openai.com/v1",
    placeholderModel: "gpt-4o",
    needsKey: true,
  },
  {
    kind: "anthropic",
    label: "Anthropic",
    defaultName: "Anthropic",
    defaultUrl: "https://api.anthropic.com",
    placeholderModel: "claude-sonnet-4-20250514",
    needsKey: true,
  },
];

const RUNTIME_KINDS: Array<{ kind: AgentKind; label: string }> = [
  { kind: "native", label: "Native Rust" },
  { kind: "opencode", label: "OpenCode" },
  { kind: "pi", label: "Pi" },
  { kind: "claude-code", label: "Claude Code" },
  { kind: "antigravity", label: "Antigravity" },
  { kind: "acp", label: "ACP" },
];

function formatDurationShort(secs: number): string {
  if (secs % 86400 === 0 && secs >= 86400) return `${secs / 86400}d`;
  if (secs % 3600 === 0 && secs >= 3600) return `${secs / 3600}h`;
  if (secs % 60 === 0 && secs >= 60) return `${secs / 60}m`;
  return `${secs}s`;
}

function formatRetention(maxAgeSecs?: number | null, maxJobs?: number | null): string {
  const parts: string[] = [];
  if (maxAgeSecs && maxAgeSecs > 0) {
    parts.push(`≤ ${formatDurationShort(maxAgeSecs)}`);
  }
  if (maxJobs && maxJobs > 0) {
    parts.push(`≤ ${maxJobs} jobs`);
  }
  return parts.length > 0 ? parts.join(" · ") : "unlimited";
}

export function SettingsDrawer({
  open,
  me,
  initialTab,
  serverInfo,
  templates,
  desktopAlertsEnabled,
  onDesktopAlertsChange,
  onConfigChanged,
  onClose,
  onResetLayout,
  onDeleteTemplate,
  onResetTemplates,
  onLaunchTemplate,
}: Props) {
  const [activeTab, setActiveTab] = useState<SettingsTab>(initialTab ?? "general");
  const canManageSystem = Boolean(me?.permissions.can_manage_system);

  useEffect(() => {
    if (open && initialTab) {
      setActiveTab(initialTab);
    }
  }, [open, initialTab]);

  // General tab state
  const [testingNotify, setTestingNotify] = useState(false);
  const [notifyMsg, setNotifyMsg] = useState<string | null>(null);
  const [notifyErr, setNotifyErr] = useState<string | null>(null);
  const [layoutResetDone, setLayoutResetDone] = useState(false);
  const [browserPerm, setBrowserPerm] = useState<string>(() =>
    typeof window !== "undefined" && "Notification" in window
      ? Notification.permission
      : "unsupported"
  );

  // Providers tab state
  const [providers, setProviders] = useState<ModelProviderPublic[]>([]);
  const [providersLoading, setProvidersLoading] = useState(false);
  const [providerErr, setProviderErr] = useState<string | null>(null);
  const [providerMsg, setProviderMsg] = useState<string | null>(null);
  const [editingProviderId, setEditingProviderId] = useState<string | null>(null);
  const [provKind, setProvKind] = useState<ModelProviderKind>("ollama");
  const [provName, setProvName] = useState("Local Ollama");
  const [provUrl, setProvUrl] = useState("http://127.0.0.1:11434");
  const [provModel, setProvModel] = useState("");
  const [provKey, setProvKey] = useState("");
  const [provDefault, setProvDefault] = useState(false);
  const [savingProvider, setSavingProvider] = useState(false);
  const [testingProviderId, setTestingProviderId] = useState<string | null>(null);
  const [providerTests, setProviderTests] = useState<Record<string, ProviderTestResult>>({});

  // Runtimes + CLI Config tab state
  const [runtimes, setRuntimes] = useState<RuntimeConfigPublic[]>([]);
  const [selectedRuntime, setSelectedRuntime] = useState<AgentKind>("opencode");
  const [rtBinary, setRtBinary] = useState("");
  const [rtModel, setRtModel] = useState("");
  const [rtOrchestratorModel, setRtOrchestratorModel] = useState("");
  const [rtOrchestratorThinking, setRtOrchestratorThinking] = useState("");
  const [rtSystemPromptProfile, setRtSystemPromptProfile] = useState("default");
  const [rtSystemPrompt, setRtSystemPrompt] = useState("");
  const [rtSystemPromptReplace, setRtSystemPromptReplace] = useState(false);
  const [rtBuiltinPrompts, setRtBuiltinPrompts] = useState<Record<string, string>>({});
  const [rtShowBuiltinPrompt, setRtShowBuiltinPrompt] = useState(false);
  const [rtArgs, setRtArgs] = useState("");
  const [rtEnvText, setRtEnvText] = useState("");
  const [rtNewSecretsText, setRtNewSecretsText] = useState("");
  const [rtSecretKeys, setRtSecretKeys] = useState<string[]>([]);
  const [rtRemoveSecretKeys, setRtRemoveSecretKeys] = useState<string[]>([]);
  const [rtSaving, setRtSaving] = useState(false);
  const [rtTesting, setRtTesting] = useState(false);
  const [rtTestResult, setRtTestResult] = useState<RuntimeTestResult | null>(null);
  const [rtMsg, setRtMsg] = useState<string | null>(null);
  const [rtErr, setRtErr] = useState<string | null>(null);

  const [cliTool, setCliTool] = useState<"opencode" | "pi">("opencode");
  const [cliConfig, setCliConfig] = useState<CliConfigFileResponse | null>(null);
  const [cliDraft, setCliDraft] = useState("");
  const [cliLoading, setCliLoading] = useState(false);
  const [cliSaving, setCliSaving] = useState(false);
  const [cliSyncing, setCliSyncing] = useState(false);
  const [cliMsg, setCliMsg] = useState<string | null>(null);
  const [cliErr, setCliErr] = useState<string | null>(null);

  // Git Auth tab state
  const [credentials, setCredentials] = useState<GitCredentialPublic[]>([]);
  const [credsLoading, setCredsLoading] = useState(false);
  const [credName, setCredName] = useState("");
  const [credHost, setCredHost] = useState("github.com");
  const [credKind, setCredKind] = useState<GitCredentialKind>("https_token");
  const [credUsername, setCredUsername] = useState("");
  const [credSecret, setCredSecret] = useState("");
  const [credPersonal, setCredPersonal] = useState(true);
  const [savingCred, setSavingCred] = useState(false);
  const [credMsg, setCredMsg] = useState<string | null>(null);
  const [credErr, setCredErr] = useState<string | null>(null);

  // Policies tab state (Phase 8C)
  const [policies, setPolicies] = useState<PolicyRule[]>([]);
  const [policiesLoading, setPoliciesLoading] = useState(false);
  const [policyErr, setPolicyErr] = useState<string | null>(null);
  const [policyMsg, setPolicyMsg] = useState<string | null>(null);
  const [editingPolicyId, setEditingPolicyId] = useState<string | null>(null);
  const [polName, setPolName] = useState("");
  const [polTarget, setPolTarget] = useState<PolicyTarget>("command");
  const [polPattern, setPolPattern] = useState("");
  const [polAction, setPolAction] = useState<PolicyAction>("require_approval");
  const [polDesc, setPolDesc] = useState("");
  const [polEnabled, setPolEnabled] = useState(true);
  const [savingPolicy, setSavingPolicy] = useState(false);

  const hydrateRuntimeForm = useCallback(
    (kind: AgentKind, list: RuntimeConfigPublic[]) => {
      const cfg = list.find((r) => r.kind === kind);
      setRtBinary(cfg?.binary_path ?? "");
      setRtModel(cfg?.default_model ?? "");
      setRtOrchestratorModel(cfg?.orchestrator_model ?? "");
      setRtOrchestratorThinking(
        cfg?.orchestrator_thinking_token_budget
          ? String(cfg.orchestrator_thinking_token_budget)
          : ""
      );
      setRtSystemPromptProfile(cfg?.system_prompt_profile?.trim() || "default");
      setRtSystemPrompt(cfg?.system_prompt ?? "");
      setRtSystemPromptReplace(Boolean(cfg?.system_prompt_replace));
      setRtArgs((cfg?.extra_args ?? []).join(" "));
      setRtEnvText(formatKeyValueLines(cfg?.env_vars ?? {}));
      setRtSecretKeys(cfg?.secret_env_keys ?? []);
      setRtRemoveSecretKeys([]);
      setRtNewSecretsText("");
      setRtTestResult(null);
      setRtMsg(null);
      setRtErr(null);
    },
    []
  );

  const loadProviders = useCallback(async () => {
    setProvidersLoading(true);
    setProviderErr(null);
    try {
      const list = await api.listProviders();
      setProviders(list);
    } catch (err) {
      setProviderErr(err instanceof Error ? err.message : "Failed to load providers");
    } finally {
      setProvidersLoading(false);
    }
  }, []);

  const loadRuntimes = useCallback(
    async (keepKind?: AgentKind) => {
      try {
        const { runtimes: list, default_system_prompts } =
          await api.listRuntimesWithPrompts();
        setRuntimes(list);
        setRtBuiltinPrompts(default_system_prompts);
        hydrateRuntimeForm(keepKind ?? selectedRuntime, list);
      } catch (err) {
        setRtErr(err instanceof Error ? err.message : "Failed to load runtimes");
      }
    },
    [hydrateRuntimeForm, selectedRuntime]
  );

  const loadCliConfig = useCallback(async (tool: "opencode" | "pi") => {
    setCliLoading(true);
    setCliErr(null);
    setCliMsg(null);
    try {
      const cfg = await api.readCliConfig(tool);
      setCliConfig(cfg);
      setCliDraft(cfg.content);
    } catch (err) {
      setCliErr(err instanceof Error ? err.message : "Failed to read config file");
    } finally {
      setCliLoading(false);
    }
  }, []);

  const loadCredentials = useCallback(async () => {
    setCredsLoading(true);
    setCredErr(null);
    try {
      const list = await api.listGitCredentials();
      setCredentials(list);
    } catch (err) {
      setCredErr(err instanceof Error ? err.message : "Failed to load credentials");
    } finally {
      setCredsLoading(false);
    }
  }, []);

  const loadPolicies = useCallback(async () => {
    setPoliciesLoading(true);
    setPolicyErr(null);
    try {
      const list = await api.listPolicies();
      setPolicies(list);
    } catch (err) {
      setPolicyErr(err instanceof Error ? err.message : "Failed to load policy rules");
    } finally {
      setPoliciesLoading(false);
    }
  }, []);

  useEffect(() => {
    if (!open) return;
    if (typeof window !== "undefined" && "Notification" in window) {
      setBrowserPerm(Notification.permission);
    }
    if (activeTab === "providers") {
      void loadProviders();
    } else if (activeTab === "runtimes") {
      void loadRuntimes(selectedRuntime);
      void loadCliConfig(cliTool);
    } else if (activeTab === "git-auth") {
      void loadCredentials();
    } else if (activeTab === "policies") {
      void loadPolicies();
    }
  }, [open, activeTab]);

  if (!open) return null;

  const handleTestNotify = async () => {
    setTestingNotify(true);
    setNotifyMsg(null);
    setNotifyErr(null);
    try {
      const res = await api.testNotifications();
      setNotifyMsg(`Test alert delivered to: ${res.delivered.join(", ")}`);
    } catch (err) {
      setNotifyErr(err instanceof Error ? err.message : "Notification test failed");
    } finally {
      setTestingNotify(false);
    }
  };

  const handleToggleDesktopAlerts = async () => {
    if (desktopAlertsEnabled) {
      onDesktopAlertsChange(false);
      return;
    }
    if (typeof window === "undefined" || !("Notification" in window)) {
      setBrowserPerm("unsupported");
      return;
    }
    if (Notification.permission === "granted") {
      setBrowserPerm("granted");
      onDesktopAlertsChange(true);
      return;
    }
    try {
      const perm = await Notification.requestPermission();
      setBrowserPerm(perm);
      onDesktopAlertsChange(perm === "granted");
    } catch {
      setBrowserPerm("denied");
      onDesktopAlertsChange(false);
    }
  };

  const handleResetLayout = () => {
    onResetLayout();
    setLayoutResetDone(true);
    window.setTimeout(() => setLayoutResetDone(false), 1800);
  };

  const selectProviderPreset = (kind: ModelProviderKind) => {
    const prevPreset = PROVIDER_PRESETS.find((p) => p.kind === provKind);
    const nextPreset = PROVIDER_PRESETS.find((p) => p.kind === kind);
    setProvKind(kind);
    if (!nextPreset) return;
    if (!editingProviderId) {
      if (!provName.trim() || (prevPreset && provName === prevPreset.defaultName)) {
        setProvName(nextPreset.defaultName);
      }
      if (!provUrl.trim() || (prevPreset && provUrl === prevPreset.defaultUrl)) {
        setProvUrl(nextPreset.defaultUrl);
      }
    }
  };

  const resetProviderForm = () => {
    setEditingProviderId(null);
    setProvKind("ollama");
    setProvName("Local Ollama");
    setProvUrl("http://127.0.0.1:11434");
    setProvModel("");
    setProvKey("");
    setProvDefault(false);
  };

  const startEditProvider = (p: ModelProviderPublic) => {
    setEditingProviderId(p.id);
    setProvKind(p.kind);
    setProvName(p.name);
    setProvUrl(p.base_url);
    setProvModel(p.default_model ?? "");
    setProvKey("");
    setProvDefault(p.is_default);
    setProviderErr(null);
    setProviderMsg(null);
  };

  const handleSaveProvider = async (e: FormEvent) => {
    e.preventDefault();
    setSavingProvider(true);
    setProviderErr(null);
    setProviderMsg(null);
    try {
      const saved = await api.upsertProvider({
        id: editingProviderId ?? undefined,
        name: provName.trim(),
        kind: provKind,
        base_url: provUrl.trim(),
        default_model: provModel.trim() || undefined,
        api_key: provKey.trim() || undefined,
        is_default: provDefault,
      });
      setProviderMsg(
        editingProviderId ? `Updated "${saved.name}"` : `Added provider "${saved.name}"`
      );
      resetProviderForm();
      await loadProviders();
      onConfigChanged();
    } catch (err) {
      setProviderErr(err instanceof Error ? err.message : "Failed to save provider");
    } finally {
      setSavingProvider(false);
    }
  };

  const handleDeleteProvider = async (id: string) => {
    setProviderErr(null);
    setProviderMsg(null);
    try {
      await api.deleteProvider(id);
      if (editingProviderId === id) resetProviderForm();
      await loadProviders();
      onConfigChanged();
    } catch (err) {
      setProviderErr(err instanceof Error ? err.message : "Failed to delete provider");
    }
  };

  const handleTestProvider = async (id: string) => {
    setTestingProviderId(id);
    setProviderErr(null);
    try {
      const res = await api.testProvider(id);
      setProviderTests((prev) => ({ ...prev, [id]: res }));
    } catch (err) {
      setProviderErr(err instanceof Error ? err.message : "Provider connection test failed");
    } finally {
      setTestingProviderId(null);
    }
  };

  const handleSelectRuntimeKind = (kind: AgentKind) => {
    setSelectedRuntime(kind);
    hydrateRuntimeForm(kind, runtimes);
  };

  const handleSaveRuntime = async (e: FormEvent) => {
    e.preventDefault();
    setRtSaving(true);
    setRtErr(null);
    setRtMsg(null);
    try {
      const parsedOrchThinking = rtOrchestratorThinking.trim()
        ? Number.parseInt(rtOrchestratorThinking.trim(), 10)
        : null;
      if (
        selectedRuntime === "native" &&
        parsedOrchThinking !== null &&
        (!Number.isFinite(parsedOrchThinking) || parsedOrchThinking <= 0)
      ) {
        setRtErr("Orchestrator Thinking Tokens must be a positive integer.");
        setRtSaving(false);
        return;
      }
      await api.upsertRuntime(selectedRuntime, {
        binary_path: rtBinary.trim() || null,
        default_model: rtModel.trim() || null,
        orchestrator_model:
          selectedRuntime === "native" ? rtOrchestratorModel.trim() || null : null,
        orchestrator_thinking_token_budget:
          selectedRuntime === "native" ? parsedOrchThinking : null,
        system_prompt_profile:
          selectedRuntime === "native" ? rtSystemPromptProfile || "default" : null,
        system_prompt:
          selectedRuntime === "native" ? rtSystemPrompt.trim() || null : null,
        system_prompt_replace:
          selectedRuntime === "native"
            ? Boolean(rtSystemPromptReplace && rtSystemPrompt.trim())
            : false,
        extra_args: parseExtraArgs(rtArgs),
        env_vars: parseKeyValueLines(rtEnvText),
        secret_env_vars: parseKeyValueLines(rtNewSecretsText),
        remove_secret_keys: rtRemoveSecretKeys,
      });
      await loadRuntimes(selectedRuntime);
      setRtMsg(`Saved ${selectedRuntime} runtime settings`);
      onConfigChanged();
    } catch (err) {
      setRtErr(err instanceof Error ? err.message : "Failed to save runtime settings");
    } finally {
      setRtSaving(false);
    }
  };

  const handleTestRuntime = async () => {
    setRtTesting(true);
    setRtErr(null);
    try {
      const res = await api.testRuntime(selectedRuntime);
      setRtTestResult(res);
    } catch (err) {
      setRtErr(err instanceof Error ? err.message : "Runtime health check failed");
    } finally {
      setRtTesting(false);
    }
  };

  const handleSelectCliTool = (tool: "opencode" | "pi") => {
    setCliTool(tool);
    void loadCliConfig(tool);
  };

  const handleSaveCliConfig = async () => {
    setCliSaving(true);
    setCliErr(null);
    setCliMsg(null);
    try {
      const saved = await api.writeCliConfig(cliTool, cliDraft);
      setCliConfig(saved);
      setCliDraft(saved.content);
      setCliMsg(`Saved ${saved.path}`);
    } catch (err) {
      setCliErr(err instanceof Error ? err.message : "Failed to save CLI config");
    } finally {
      setCliSaving(false);
    }
  };

  const handleSyncCliConfig = async () => {
    setCliSyncing(true);
    setCliErr(null);
    setCliMsg(null);
    try {
      const synced = await api.syncCliConfig(cliTool);
      setCliConfig(synced);
      setCliDraft(synced.content);
      setCliMsg(`Synced Burl model providers into ${synced.path}`);
    } catch (err) {
      setCliErr(err instanceof Error ? err.message : "Failed to sync CLI config");
    } finally {
      setCliSyncing(false);
    }
  };

  const handleSaveCredential = async (e: FormEvent) => {
    e.preventDefault();
    setSavingCred(true);
    setCredErr(null);
    setCredMsg(null);
    try {
      const saved = await api.upsertGitCredential({
        name: credName.trim(),
        host: credHost.trim() || "*",
        kind: credKind,
        username: credKind === "https_token" ? credUsername.trim() || undefined : undefined,
        secret: credSecret.trim(),
        personal: canManageSystem ? credPersonal : true,
      });
      setCredMsg(`Saved encrypted credential "${saved.name}" for ${saved.host}`);
      setCredName("");
      setCredUsername("");
      setCredSecret("");
      await loadCredentials();
    } catch (err) {
      setCredErr(err instanceof Error ? err.message : "Failed to save git credential");
    } finally {
      setSavingCred(false);
    }
  };

  const handleDeleteCredential = async (id: string) => {
    setCredErr(null);
    setCredMsg(null);
    try {
      await api.deleteGitCredential(id);
      await loadCredentials();
    } catch (err) {
      setCredErr(err instanceof Error ? err.message : "Failed to delete credential");
    }
  };

  const resetPolicyForm = () => {
    setEditingPolicyId(null);
    setPolName("");
    setPolTarget("command");
    setPolPattern("");
    setPolAction("require_approval");
    setPolDesc("");
    setPolEnabled(true);
  };

  const startEditPolicy = (rule: PolicyRule) => {
    setEditingPolicyId(rule.id);
    setPolName(rule.name);
    setPolTarget(rule.target);
    setPolPattern(rule.pattern);
    setPolAction(rule.action);
    setPolDesc(rule.description ?? "");
    setPolEnabled(rule.enabled);
    setPolicyErr(null);
    setPolicyMsg(null);
  };

  const handleSavePolicy = async (e: FormEvent) => {
    e.preventDefault();
    setSavingPolicy(true);
    setPolicyErr(null);
    setPolicyMsg(null);
    try {
      const saved = await api.upsertPolicy({
        id: editingPolicyId ?? undefined,
        name: polName.trim(),
        target: polTarget,
        pattern: polPattern.trim(),
        action: polAction,
        enabled: polEnabled,
        description: polDesc.trim() || undefined,
      });
      setPolicyMsg(
        editingPolicyId ? `Updated policy "${saved.name}"` : `Added policy "${saved.name}"`
      );
      resetPolicyForm();
      await loadPolicies();
    } catch (err) {
      setPolicyErr(err instanceof Error ? err.message : "Failed to save policy rule");
    } finally {
      setSavingPolicy(false);
    }
  };

  const handleTogglePolicy = async (rule: PolicyRule) => {
    setPolicyErr(null);
    setPolicyMsg(null);
    try {
      await api.upsertPolicy({
        id: rule.id,
        name: rule.name,
        target: rule.target,
        pattern: rule.pattern,
        action: rule.action,
        enabled: !rule.enabled,
        description: rule.description ?? undefined,
      });
      await loadPolicies();
    } catch (err) {
      setPolicyErr(err instanceof Error ? err.message : "Failed to update policy");
    }
  };

  const handleDeletePolicy = async (id: string) => {
    setPolicyErr(null);
    setPolicyMsg(null);
    try {
      await api.deletePolicy(id);
      if (editingPolicyId === id) resetPolicyForm();
      await loadPolicies();
    } catch (err) {
      setPolicyErr(err instanceof Error ? err.message : "Failed to delete policy");
    }
  };

  const handleResetPolicies = async () => {
    setPolicyErr(null);
    setPolicyMsg(null);
    try {
      const rules = await api.resetPolicies();
      setPolicies(rules);
      resetPolicyForm();
      setPolicyMsg("Restored default starter guardrail policies");
    } catch (err) {
      setPolicyErr(err instanceof Error ? err.message : "Failed to reset policies");
    }
  };

  let cliJsonError: string | null = null;
  if (cliDraft.trim()) {
    try {
      JSON.parse(cliDraft);
    } catch (err) {
      cliJsonError = err instanceof Error ? err.message : "Invalid JSON";
    }
  }

  const activePreset = PROVIDER_PRESETS.find((p) => p.kind === provKind) ?? PROVIDER_PRESETS[0];

  return (
    <div
      className="fixed inset-0 z-50 flex justify-end bg-black/60 backdrop-blur-xs"
      onClick={onClose}
    >
      <div
        role="dialog"
        aria-modal="true"
        aria-label="Settings and Configuration"
        className="flex h-full w-full max-w-xl flex-col border-l border-zinc-800 bg-zinc-900 shadow-2xl"
        onClick={(e) => e.stopPropagation()}
      >
        {/* Header */}
        <div className="flex items-center justify-between border-b border-zinc-800 px-5 py-3.5">
          <div className="flex items-center gap-2">
            <Settings className="h-4 w-4 text-amber-400" />
            <h2 className="text-sm font-semibold text-zinc-100">Settings & Configuration</h2>
          </div>
          <button
            type="button"
            onClick={onClose}
            className="rounded-lg p-1.5 text-zinc-400 hover:bg-zinc-800 hover:text-zinc-100"
          >
            <X className="h-4 w-4" />
          </button>
        </div>

        {/* Navigation Tabs */}
        <div className="flex items-center gap-1 overflow-x-auto border-b border-zinc-800 bg-zinc-950/60 px-3 py-2 text-[11px]">
          {(
            [
              ["general", "General", Settings, true],
              ["tokens", "API Tokens", KeyRound, true],
              ["team", "Team & Audit", Users, canManageSystem],
              ["nodes", "Compute Nodes", Server, true],
              ["providers", "Providers", Cpu, true],
              ["accounts", "Accounts", LogIn, true],
              ["runtimes", "Runtimes", Terminal, true],
              ["plugins", "Plugins", Puzzle, true],
              ["mcp-knowledge", "MCP & RAG", Plug, true],
              ["forge", "Forge Bots", GitPullRequest, true],
              ["git-auth", "Git Auth", KeyRound, true],
              ["policies", "Policies", ShieldCheck, true],
            ] as const
          )
            .filter(([, , , visible]) => visible)
            .map(([id, label, Icon]) => (
            <button
              key={id}
              type="button"
              onClick={() => setActiveTab(id)}
              className={`inline-flex shrink-0 items-center justify-center gap-1.5 whitespace-nowrap rounded-md px-2.5 py-1.5 font-medium transition ${
                activeTab === id
                  ? "bg-zinc-800 text-amber-300 shadow-xs"
                  : "text-zinc-400 hover:bg-zinc-900 hover:text-zinc-200"
              }`}
            >
              <Icon className="h-3.5 w-3.5 shrink-0" />
              <span className="truncate">{label}</span>
            </button>
          ))}
        </div>

        {/* Body */}
        <div className="flex-1 overflow-y-auto p-5 space-y-6">
          {/* ================= GENERAL TAB ================= */}
          {activeTab === "general" && (
            <>
              {/* Runtime & Guardrails */}
              {serverInfo && (
                <section className="space-y-2.5">
                  <h3 className="text-[11px] font-semibold uppercase tracking-wider text-zinc-400">
                    Server Runtime & Guardrails
                  </h3>
                  <div className="rounded-lg border border-zinc-800 bg-zinc-950/70 p-3 text-xs space-y-1.5 font-mono">
                    <div className="flex justify-between">
                      <span className="text-zinc-500">Runner</span>
                      <span className="text-zinc-200">{serverInfo.runner}</span>
                    </div>
                    {serverInfo.runner === "local-worktree" && serverInfo.local_sandbox && (
                      <div className="flex justify-between">
                        <span className="text-zinc-500">Local Namespace Sandbox</span>
                        <span
                          className={
                            serverInfo.local_sandbox !== "none"
                              ? "text-emerald-400"
                              : "text-zinc-400"
                          }
                        >
                          {serverInfo.local_sandbox === "bwrap"
                            ? "bwrap (user+mount+pid)"
                            : serverInfo.local_sandbox}
                        </span>
                      </div>
                    )}
                    {typeof serverInfo.connected_nodes === "number" && (
                      <div className="flex justify-between">
                        <span className="text-zinc-500">Connected Compute Nodes</span>
                        <span
                          className={
                            serverInfo.connected_nodes > 0 ? "text-emerald-400" : "text-zinc-400"
                          }
                        >
                          {serverInfo.connected_nodes}
                        </span>
                      </div>
                    )}
                    <div className="flex justify-between">
                      <span className="text-zinc-500">Store</span>
                      <span className="text-zinc-200">
                        {serverInfo.store}
                        {serverInfo.schema_version != null ? ` (v${serverInfo.schema_version})` : ""}
                      </span>
                    </div>
                    {serverInfo.artifact_storage_kind && (
                      <div className="flex justify-between">
                        <span className="text-zinc-500">Artifact Storage</span>
                        <span className="text-zinc-200">{serverInfo.artifact_storage_kind}</span>
                      </div>
                    )}
                    {serverInfo.runner === "k8s-pod" && (
                      <div className="flex justify-between">
                        <span className="text-zinc-500">K8s Shared PVC</span>
                        <span
                          className={
                            serverInfo.k8s_pvc_mounted ? "text-emerald-400" : "text-zinc-400"
                          }
                        >
                          {serverInfo.k8s_pvc_mounted ? "mounted" : "pod-exec fallback"}
                        </span>
                      </div>
                    )}
                    <div className="flex justify-between">
                      <span className="text-zinc-500">Max Concurrency</span>
                      <span className="text-zinc-200">
                        {serverInfo.max_concurrent_jobs === 0
                          ? "unlimited"
                          : `${serverInfo.max_concurrent_jobs} jobs`}
                      </span>
                    </div>
                    <div className="flex justify-between">
                      <span className="text-zinc-500">Per-User Concurrency</span>
                      <span className="text-zinc-200">
                        {serverInfo.max_concurrent_jobs_per_user
                          ? `${serverInfo.max_concurrent_jobs_per_user} jobs/user`
                          : "unlimited"}
                      </span>
                    </div>
                    <div className="flex justify-between">
                      <span className="text-zinc-500">Queue Scheduling</span>
                      <span className="text-emerald-400">
                        {serverInfo.fair_scheduling !== false ? "fair-use" : "FIFO"}
                      </span>
                    </div>
                    <div className="flex justify-between">
                      <span className="text-zinc-500">Default Turn Budget</span>
                      <span className="text-zinc-200">
                        {serverInfo.default_max_turns
                          ? `${serverInfo.default_max_turns} turns`
                          : "none"}
                      </span>
                    </div>
                    <div className="flex justify-between">
                      <span className="text-zinc-500">Default Cost Budget</span>
                      <span className="text-zinc-200">
                        {serverInfo.default_max_cost_usd
                          ? `$${serverInfo.default_max_cost_usd.toFixed(2)}`
                          : "none"}
                      </span>
                    </div>
                    <div className="flex justify-between">
                      <span className="text-zinc-500">Job Retention</span>
                      <span className="text-zinc-200">
                        {formatRetention(serverInfo.max_job_age_secs, serverInfo.max_jobs)}
                      </span>
                    </div>
                    <div className="flex justify-between">
                      <span className="text-zinc-500">Audit Retention</span>
                      <span className="text-zinc-200">
                        {serverInfo.max_audit_age_secs
                          ? `≤ ${formatDurationShort(serverInfo.max_audit_age_secs)}`
                          : "indefinite (survives job GC)"}
                      </span>
                    </div>
                    <div className="flex justify-between">
                      <span className="text-zinc-500">SIEM Audit Webhook</span>
                      <span
                        className={
                          serverInfo.audit_webhook_enabled ? "text-emerald-400" : "text-zinc-500"
                        }
                      >
                        {serverInfo.audit_webhook_enabled ? "streaming" : "not configured"}
                      </span>
                    </div>
                    <div className="flex justify-between">
                      <span className="text-zinc-500">API Rate Limit</span>
                      <span className="text-zinc-200">
                        {serverInfo.rate_limit_rps && serverInfo.rate_limit_rps > 0
                          ? `${serverInfo.rate_limit_rps} req/s`
                          : "disabled"}
                      </span>
                    </div>
                    <div className="flex justify-between gap-4">
                      <span className="text-zinc-500 shrink-0">Secrets Key</span>
                      <span className="truncate text-emerald-400" title={serverInfo.encryption_source}>
                        {serverInfo.encryption_source ?? "AES-256-GCM"}
                      </span>
                    </div>
                    <div className="flex justify-between">
                      <span className="text-zinc-500">Secret Redaction</span>
                      <span className="text-emerald-400">active</span>
                    </div>
                  </div>
                </section>
              )}

              {/* Workspace location */}
              <WorkspaceLocationSection
                canManageSystem={canManageSystem}
                defaultRepoPath={serverInfo?.default_repo_path ?? null}
                startupDefaultRepoPath={serverInfo?.startup_default_repo_path ?? null}
                onSaved={onConfigChanged}
              />

              {/* Per-User Job Limits & Fair-Use Queue */}
              <JobQueueLimitsSection
                canManageSystem={canManageSystem}
                onSaved={onConfigChanged}
              />

              {/* Auto-Create / Autonomous Job Spawning */}
              <AutoSpawnSection
                canManageSystem={canManageSystem}
                onSaved={onConfigChanged}
              />

              {/* SLURM HPC Cluster Connector (Submit & Iterate) */}
              <SlurmClusterSection
                canManageSystem={canManageSystem}
                onSaved={onConfigChanged}
              />

              {/* Phase 7C: Browser Desktop Alerts */}
              <section className="space-y-2.5">
                <div className="flex items-center justify-between">
                  <h3 className="text-[11px] font-semibold uppercase tracking-wider text-zinc-400">
                    Browser Desktop Alerts
                  </h3>
                  <span
                    className={`rounded-full px-2 py-0.5 text-[10px] font-medium ${
                      desktopAlertsEnabled && browserPerm === "granted"
                        ? "bg-emerald-950/80 text-emerald-300"
                        : browserPerm === "denied"
                          ? "bg-rose-950/80 text-rose-300"
                          : "bg-zinc-800 text-zinc-400"
                    }`}
                  >
                    {browserPerm === "unsupported"
                      ? "Unsupported"
                      : browserPerm === "denied"
                        ? "Blocked by browser"
                        : desktopAlertsEnabled
                          ? "Enabled"
                          : "Off"}
                  </span>
                </div>
                <p className="text-xs text-zinc-400">
                  Show a native desktop notification and unread tab badge{" "}
                  <code className="rounded bg-zinc-800 px-1 py-0.5 font-mono text-[10px] text-zinc-300">
                    (N) Burl
                  </code>{" "}
                  when a background job finishes, fails, or pauses for approval.
                </p>
                <div className="flex items-center gap-2">
                  <button
                    type="button"
                    disabled={browserPerm === "unsupported"}
                    onClick={() => void handleToggleDesktopAlerts()}
                    className={`inline-flex items-center gap-1.5 rounded-lg border px-3 py-1.5 text-xs font-medium transition disabled:opacity-40 ${
                      desktopAlertsEnabled
                        ? "border-emerald-700/70 bg-emerald-950/50 text-emerald-200 hover:bg-emerald-900/60"
                        : "border-zinc-700 bg-zinc-800 text-zinc-200 hover:bg-zinc-700"
                    }`}
                  >
                    <Bell className="h-3.5 w-3.5 text-amber-400" />
                    {desktopAlertsEnabled
                      ? "Disable Desktop Notifications"
                      : "Enable Desktop Notifications"}
                  </button>
                  {desktopAlertsEnabled && browserPerm === "granted" && (
                    <button
                      type="button"
                      onClick={() => {
                        new Notification("Burl — Test Alert", {
                          body: "Desktop notifications are active for background jobs.",
                        });
                      }}
                      className="rounded-lg border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 text-xs text-zinc-300 hover:border-zinc-700 hover:text-zinc-100"
                    >
                      Preview
                    </button>
                  )}
                </div>
              </section>

              {/* Phase 20: Installable PWA & Mobile Web Push (VAPID) */}
              <WebPushAndPwaSection />

              {/* Outbound Notifications Test */}
              <section className="space-y-2.5">
                <div className="flex items-center justify-between">
                  <h3 className="text-[11px] font-semibold uppercase tracking-wider text-zinc-400">
                    Outbound Webhook & Slack
                  </h3>
                  <span
                    className={`rounded-full px-2 py-0.5 text-[10px] font-medium ${
                      serverInfo?.notifications_enabled
                        ? "bg-emerald-950/80 text-emerald-300"
                        : "bg-zinc-800 text-zinc-400"
                    }`}
                  >
                    {serverInfo?.notifications_enabled ? "Configured" : "Not configured"}
                  </span>
                </div>
                <p className="text-xs text-zinc-400">
                  Send a test ping to your configured Webhook (
                  <code className="font-mono text-[11px] text-zinc-300">BURL_WEBHOOK_URL</code>) or
                  Slack (
                  <code className="font-mono text-[11px] text-zinc-300">
                    BURL_SLACK_WEBHOOK_URL
                  </code>
                  ) channel.
                </p>
                <button
                  type="button"
                  disabled={testingNotify || !serverInfo?.notifications_enabled}
                  onClick={() => void handleTestNotify()}
                  className="inline-flex items-center gap-1.5 rounded-lg border border-zinc-700 bg-zinc-800 px-3 py-1.5 text-xs font-medium text-zinc-200 hover:bg-zinc-700 disabled:opacity-40"
                >
                  <Bell className="h-3.5 w-3.5 text-amber-400" />
                  {testingNotify ? "Sending test ping…" : "Send Test Notification"}
                </button>
                {notifyMsg && (
                  <p className="flex items-center gap-1.5 text-xs text-emerald-400">
                    <CheckCircle2 className="h-3.5 w-3.5 shrink-0" />
                    {notifyMsg}
                  </p>
                )}
                {notifyErr && <p className="text-xs text-rose-400">{notifyErr}</p>}
              </section>

              {/* Saved Job Templates */}
              <section className="space-y-2.5">
                <div className="flex items-center justify-between">
                  <h3 className="flex items-center gap-1.5 text-[11px] font-semibold uppercase tracking-wider text-zinc-400">
                    <Bookmark className="h-3.5 w-3.5 text-amber-400" />
                    Saved Job Templates ({templates.length})
                  </h3>
                  <button
                    type="button"
                    onClick={onResetTemplates}
                    className="inline-flex items-center gap-1 text-[11px] text-zinc-400 hover:text-zinc-200"
                    title={`Restore ${DEFAULT_TEMPLATES.length} built-in templates`}
                  >
                    <RotateCcw className="h-3 w-3" />
                    Restore defaults
                  </button>
                </div>

                {templates.length === 0 ? (
                  <p className="rounded-lg border border-dashed border-zinc-800 p-4 text-center text-xs text-zinc-500">
                    No templates saved. Click “Save as Template” inside the New Job modal to save
                    your favorite prompts.
                  </p>
                ) : (
                  <div className="space-y-2">
                    {templates.map((tpl) => (
                      <div
                        key={tpl.id}
                        className="rounded-lg border border-zinc-800 bg-zinc-950/70 p-3 space-y-1.5"
                      >
                        <div className="flex items-start justify-between gap-2">
                          <div className="min-w-0">
                            <div className="truncate text-xs font-semibold text-zinc-100">
                              {tpl.name}
                            </div>
                            <div className="mt-0.5 flex flex-wrap items-center gap-1.5 font-mono text-[10px] text-zinc-400">
                              <span className="text-amber-300/90">{tpl.agent}</span>
                              {tpl.max_turns && <span>· {tpl.max_turns}t</span>}
                              {tpl.max_cost_usd && <span>· ${tpl.max_cost_usd.toFixed(2)}</span>}
                              {tpl.thinking_token_budget && (
                                <span>· {tpl.thinking_token_budget} think</span>
                              )}
                              {tpl.orchestrator_model && (
                                <span className="text-violet-300">
                                  · orch: {tpl.orchestrator_model}
                                </span>
                              )}
                              {tpl.require_approval && <span>· approval gate</span>}
                            </div>
                          </div>
                          <div className="flex items-center gap-1">
                            <button
                              type="button"
                              onClick={() => {
                                onClose();
                                onLaunchTemplate(tpl);
                              }}
                              className="inline-flex items-center gap-1 rounded bg-amber-500/15 px-2 py-1 text-[11px] font-medium text-amber-300 hover:bg-amber-500/25"
                              title="Open New Job modal with this template"
                            >
                              <Play className="h-3 w-3" />
                              Use
                            </button>
                            <button
                              type="button"
                              onClick={() => onDeleteTemplate(tpl.id)}
                              className="rounded p-1 text-zinc-500 hover:bg-zinc-800 hover:text-rose-300"
                              title="Delete template"
                            >
                              <Trash2 className="h-3.5 w-3.5" />
                            </button>
                          </div>
                        </div>
                        <p className="line-clamp-2 font-mono text-[11px] text-zinc-400">
                          {tpl.prompt}
                        </p>
                      </div>
                    ))}
                  </div>
                )}
              </section>

              {/* IDE Layout Preferences */}
              <section className="space-y-2.5">
                <h3 className="flex items-center gap-1.5 text-[11px] font-semibold uppercase tracking-wider text-zinc-400">
                  <LayoutGrid className="h-3.5 w-3.5 text-amber-400" />
                  IDE Layout & Shortcuts
                </h3>
                <div className="rounded-lg border border-zinc-800 bg-zinc-950/70 p-3 text-xs text-zinc-400 space-y-1">
                  <div className="flex justify-between">
                    <span>Quick File Finder</span>
                    <kbd className="rounded bg-zinc-800 px-1.5 py-0.5 font-mono text-[10px] text-zinc-200">
                      ⌘P / Ctrl+P
                    </kbd>
                  </div>
                  <div className="flex justify-between">
                    <span>Command Palette</span>
                    <kbd className="rounded bg-zinc-800 px-1.5 py-0.5 font-mono text-[10px] text-zinc-200">
                      ⌘K / Ctrl+K
                    </kbd>
                  </div>
                  <div className="flex justify-between">
                    <span>Workspace Text Search</span>
                    <kbd className="rounded bg-zinc-800 px-1.5 py-0.5 font-mono text-[10px] text-zinc-200">
                      ⌘⇧F / Ctrl+Shift+F
                    </kbd>
                  </div>
                  <div className="flex justify-between">
                    <span>Save Active File</span>
                    <kbd className="rounded bg-zinc-800 px-1.5 py-0.5 font-mono text-[10px] text-zinc-200">
                      ⌘S / Ctrl+S
                    </kbd>
                  </div>
                </div>
                <button
                  type="button"
                  onClick={handleResetLayout}
                  className="inline-flex items-center gap-1.5 rounded-lg border border-zinc-800 bg-zinc-950 px-3 py-1.5 text-xs font-medium text-zinc-300 hover:border-zinc-700 hover:bg-zinc-800"
                >
                  <RotateCcw className="h-3.5 w-3.5" />
                  {layoutResetDone ? "Layout reset!" : "Reset Split Ratio & Sidebar"}
                </button>
              </section>
            </>
          )}

          {/* ================= PROVIDERS TAB ================= */}
          {activeTab === "providers" && (
            <>
              <div className="flex items-center justify-between gap-3 rounded-lg border border-amber-500/30 bg-amber-950/20 px-3 py-2.5 text-xs">
                <div className="text-zinc-300">
                  <span className="font-medium text-amber-200">Using a subscription plan?</span>{" "}
                  Sign into Claude Pro/Max, ChatGPT Plus/Pro, Google AI, or GitHub Copilot in the{" "}
                  <span className="font-semibold text-zinc-100">Accounts</span> tab to share tokens
                  with CLI agents in jobs.
                </div>
                <button
                  type="button"
                  onClick={() => setActiveTab("accounts")}
                  className="shrink-0 inline-flex items-center gap-1 rounded-md border border-amber-500/50 bg-amber-500/15 px-2.5 py-1 text-[11px] font-semibold text-amber-200 hover:bg-amber-500/25"
                >
                  <LogIn className="h-3 w-3" />
                  Accounts
                </button>
              </div>

              <section className="space-y-3">
                <div className="flex items-center justify-between">
                  <div>
                    <h3 className="text-[11px] font-semibold uppercase tracking-wider text-zinc-400">
                      Configured Model Providers
                    </h3>
                    <p className="mt-0.5 text-xs text-zinc-500">
                      Connect local Ollama / LM Studio / vLLM or cloud OpenAI & Anthropic
                      endpoints. Used by the Native Rust agent and live Model Picker.
                    </p>
                  </div>
                  <button
                    type="button"
                    onClick={() => void loadProviders()}
                    className="rounded-md p-1.5 text-zinc-400 hover:bg-zinc-800 hover:text-zinc-200"
                    title="Refresh providers"
                  >
                    <RefreshCw className={`h-3.5 w-3.5 ${providersLoading ? "animate-spin" : ""}`} />
                  </button>
                </div>

                {providers.length === 0 ? (
                  <div className="rounded-lg border border-dashed border-zinc-800 p-4 text-center text-xs text-zinc-500">
                    No model providers configured yet. Add Ollama, LM Studio, vLLM, Bifrost,
                    LiteLLM, AWS Bedrock, Azure AI Foundry, Google Vertex AI, OpenAI, or Anthropic
                    below.
                  </div>
                ) : (
                  <div className="space-y-2">
                    {providers.map((p) => {
                      const testRes = providerTests[p.id];
                      const isTesting = testingProviderId === p.id;
                      return (
                        <div
                          key={p.id}
                          className="rounded-lg border border-zinc-800 bg-zinc-950/70 p-3 space-y-2"
                        >
                          <div className="flex items-start justify-between gap-2">
                            <div className="min-w-0">
                              <div className="flex flex-wrap items-center gap-1.5">
                                <span className="text-xs font-semibold text-zinc-100">
                                  {p.name}
                                </span>
                                <span className="rounded bg-zinc-800 px-1.5 py-0.5 font-mono text-[10px] text-amber-300">
                                  {p.kind}
                                </span>
                                {p.is_default && (
                                  <span className="rounded bg-emerald-950/80 px-1.5 py-0.5 text-[10px] font-medium text-emerald-300">
                                    Default
                                  </span>
                                )}
                                {p.has_api_key && (
                                  <span className="inline-flex items-center gap-0.5 rounded bg-zinc-800/80 px-1.5 py-0.5 text-[10px] text-zinc-300">
                                    <ShieldCheck className="h-2.5 w-2.5 text-emerald-400" />
                                    Key stored
                                  </span>
                                )}
                              </div>
                              <div className="mt-1 truncate font-mono text-[11px] text-zinc-400">
                                {p.base_url}
                                {p.default_model ? ` · ${p.default_model}` : ""}
                              </div>
                            </div>

                            <div className="flex shrink-0 items-center gap-1">
                              <button
                                type="button"
                                disabled={isTesting}
                                onClick={() => void handleTestProvider(p.id)}
                                className="inline-flex items-center gap-1 rounded border border-zinc-700 bg-zinc-800 px-2 py-1 text-[11px] font-medium text-zinc-200 hover:bg-zinc-700 disabled:opacity-50"
                              >
                                {isTesting ? (
                                  <Loader2 className="h-3 w-3 animate-spin" />
                                ) : (
                                  <Sparkles className="h-3 w-3 text-amber-400" />
                                )}
                                Test
                              </button>
                              <button
                                type="button"
                                onClick={() => startEditProvider(p)}
                                className="rounded p-1 text-zinc-400 hover:bg-zinc-800 hover:text-zinc-100"
                                title="Edit provider"
                              >
                                <Pencil className="h-3.5 w-3.5" />
                              </button>
                              <button
                                type="button"
                                onClick={() => void handleDeleteProvider(p.id)}
                                className="rounded p-1 text-zinc-500 hover:bg-zinc-800 hover:text-rose-300"
                                title="Delete provider"
                              >
                                <Trash2 className="h-3.5 w-3.5" />
                              </button>
                            </div>
                          </div>

                          {testRes && (
                            <div
                              className={`rounded-md border px-2.5 py-1.5 text-[11px] ${
                                testRes.ok
                                  ? "border-emerald-900/60 bg-emerald-950/30 text-emerald-300"
                                  : "border-rose-900/60 bg-rose-950/30 text-rose-300"
                              }`}
                            >
                              {testRes.ok ? (
                                <div className="space-y-1">
                                  <div className="flex items-center justify-between">
                                    <span>
                                      Reachable ({testRes.latency_ms}ms) · {testRes.models.length}{" "}
                                      model{testRes.models.length === 1 ? "" : "s"} discovered
                                    </span>
                                  </div>
                                  {testRes.models.length > 0 && (
                                    <div className="flex flex-wrap gap-1 pt-0.5">
                                      {testRes.models.slice(0, 8).map((m) => (
                                        <span
                                          key={m}
                                          className="rounded bg-zinc-900/90 px-1.5 py-0.5 font-mono text-[10px] text-zinc-300"
                                        >
                                          {m}
                                        </span>
                                      ))}
                                      {testRes.models.length > 8 && (
                                        <span className="text-[10px] text-zinc-400">
                                          +{testRes.models.length - 8} more
                                        </span>
                                      )}
                                    </div>
                                  )}
                                </div>
                              ) : (
                                <span>Connection failed: {testRes.error}</span>
                              )}
                            </div>
                          )}
                        </div>
                      );
                    })}
                  </div>
                )}
              </section>

              {/* Add / Edit Provider Form */}
              <form
                onSubmit={handleSaveProvider}
                className="rounded-xl border border-zinc-800 bg-zinc-950/70 p-4 space-y-3"
              >
                <div className="flex items-center justify-between">
                  <h4 className="text-xs font-semibold text-zinc-100">
                    {editingProviderId ? "Edit Model Provider" : "Add Model Provider"}
                  </h4>
                  {editingProviderId && (
                    <button
                      type="button"
                      onClick={resetProviderForm}
                      className="text-[11px] text-zinc-400 hover:text-zinc-200"
                    >
                      Cancel edit
                    </button>
                  )}
                </div>

                {/* Kind presets */}
                <div className="flex flex-wrap gap-1">
                  {PROVIDER_PRESETS.map((preset) => (
                    <button
                      key={preset.kind}
                      type="button"
                      onClick={() => selectProviderPreset(preset.kind)}
                      className={`rounded-md border px-2 py-1 text-[11px] font-medium transition ${
                        provKind === preset.kind
                          ? "border-amber-500/60 bg-amber-500/15 text-amber-300"
                          : "border-zinc-800 bg-zinc-900 text-zinc-400 hover:text-zinc-200"
                      }`}
                    >
                      {preset.label}
                    </button>
                  ))}
                </div>

                <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-2">
                  <label className="block space-y-1">
                    <span className="text-[11px] text-zinc-400">Display Name</span>
                    <input
                      type="text"
                      required
                      value={provName}
                      onChange={(e) => setProvName(e.target.value)}
                      placeholder={activePreset.defaultName}
                      className="w-full rounded-md border border-zinc-800 bg-zinc-900 px-2.5 py-1.5 text-xs text-zinc-100 focus:border-amber-500/70 focus:outline-none"
                    />
                  </label>
                  <label className="block space-y-1">
                    <span className="text-[11px] text-zinc-400">Default Model (optional)</span>
                    <input
                      type="text"
                      value={provModel}
                      onChange={(e) => setProvModel(e.target.value)}
                      placeholder={activePreset.placeholderModel}
                      className="w-full rounded-md border border-zinc-800 bg-zinc-900 px-2.5 py-1.5 font-mono text-xs text-zinc-100 focus:border-amber-500/70 focus:outline-none"
                    />
                  </label>
                </div>

                <label className="block space-y-1">
                  <span className="text-[11px] text-zinc-400">Base URL</span>
                  <input
                    type="text"
                    required
                    value={provUrl}
                    onChange={(e) => setProvUrl(e.target.value)}
                    placeholder={activePreset.defaultUrl}
                    className="w-full rounded-md border border-zinc-800 bg-zinc-900 px-2.5 py-1.5 font-mono text-xs text-zinc-100 focus:border-amber-500/70 focus:outline-none"
                  />
                </label>

                <label className="block space-y-1">
                  <span className="text-[11px] text-zinc-400">
                    {provKind === "bifrost"
                      ? "Virtual Key (sent as x-bf-vk, encrypted at rest)"
                      : provKind === "litellm"
                        ? "LiteLLM Virtual / Master Key (Bearer, encrypted at rest)"
                        : provKind === "aws-bedrock"
                          ? "Bedrock API Key (ABSK...) or ACCESS_KEY:SECRET_KEY[:SESSION_TOKEN]"
                          : provKind === "azure-foundry"
                            ? "Azure API Key (or bearer:<entra-token>, encrypted at rest)"
                            : provKind === "vertex-ai"
                              ? "Vertex OAuth Access Token (or AIza... Express key, encrypted at rest)"
                              : `API Key ${activePreset.needsKey ? "(encrypted at rest)" : "(optional for local)"}`}
                  </span>
                  <input
                    type="password"
                    autoComplete="off"
                    spellCheck={false}
                    value={provKey}
                    onChange={(e) => setProvKey(e.target.value)}
                    placeholder={
                      editingProviderId
                        ? "Leave blank to keep existing key"
                        : provKind === "bifrost"
                          ? "sk-bf-... (optional if Bifrost auth is disabled)"
                          : provKind === "litellm"
                            ? "sk-... (optional if LiteLLM auth is disabled)"
                            : provKind === "aws-bedrock"
                              ? "ABSK... or AKIA...:SECRET[:SESSION_TOKEN]"
                              : provKind === "azure-foundry"
                                ? "Azure api-key or bearer:<token>"
                                : provKind === "vertex-ai"
                                  ? "ya29.... (OAuth token) or AIza... (Express key)"
                                  : activePreset.needsKey
                                    ? "sk-..."
                                    : "Not required for local Ollama / LM Studio"
                    }
                    className="w-full rounded-md border border-zinc-800 bg-zinc-900 px-2.5 py-1.5 font-mono text-xs text-zinc-100 focus:border-amber-500/70 focus:outline-none"
                  />
                </label>

                <label className="flex items-center gap-2 text-xs text-zinc-300">
                  <input
                    type="checkbox"
                    checked={provDefault}
                    onChange={(e) => setProvDefault(e.target.checked)}
                    className="rounded border-zinc-700 bg-zinc-900 accent-amber-500"
                  />
                  Set as default provider for the Native Rust Agent
                </label>

                {providerMsg && (
                  <p className="flex items-center gap-1.5 text-xs text-emerald-400">
                    <CheckCircle2 className="h-3.5 w-3.5 shrink-0" />
                    {providerMsg}
                  </p>
                )}
                {providerErr && (
                  <p className="flex items-center gap-1.5 text-xs text-rose-400">
                    <AlertCircle className="h-3.5 w-3.5 shrink-0" />
                    {providerErr}
                  </p>
                )}

                <button
                  type="submit"
                  disabled={savingProvider}
                  className="inline-flex items-center gap-1.5 rounded-lg bg-amber-500 px-3 py-1.5 text-xs font-semibold text-zinc-950 hover:bg-amber-400 disabled:opacity-50"
                >
                  <Plus className="h-3.5 w-3.5" />
                  {savingProvider
                    ? "Saving…"
                    : editingProviderId
                      ? "Update Provider"
                      : "Save Provider"}
                </button>
              </form>
            </>
          )}

          {/* ================= CLI RUNTIMES TAB ================= */}
          {activeTab === "runtimes" && (
            <>
              <section className="space-y-3">
                <div>
                  <h3 className="text-[11px] font-semibold uppercase tracking-wider text-zinc-400">
                    External CLI Runtime Overrides
                  </h3>
                  <p className="mt-0.5 text-xs text-zinc-500">
                    Configure binary path, default model, extra CLI flags, and environment
                    variables injected whenever Burl spawns an external agent.
                  </p>
                </div>

                {/* Tool selector pills */}
                <div className="flex flex-wrap gap-1">
                  {RUNTIME_KINDS.map(({ kind, label }) => {
                    const configured = runtimes.some(
                      (r) =>
                        r.kind === kind &&
                        (r.binary_path ||
                          r.default_model ||
                          r.orchestrator_model ||
                          r.extra_args.length > 0 ||
                          Object.keys(r.env_vars).length > 0 ||
                          r.secret_env_keys.length > 0)
                    );
                    return (
                      <button
                        key={kind}
                        type="button"
                        onClick={() => handleSelectRuntimeKind(kind)}
                        className={`inline-flex items-center gap-1.5 rounded-md border px-2.5 py-1 text-xs font-medium transition ${
                          selectedRuntime === kind
                            ? "border-amber-500/60 bg-amber-500/15 text-amber-300"
                            : "border-zinc-800 bg-zinc-950 text-zinc-400 hover:text-zinc-200"
                        }`}
                      >
                        {label}
                        {configured && <span className="h-1.5 w-1.5 rounded-full bg-emerald-400" />}
                      </button>
                    );
                  })}
                </div>

                <form
                  onSubmit={handleSaveRuntime}
                  className="rounded-xl border border-zinc-800 bg-zinc-950/70 p-4 space-y-3"
                >
                  <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-2">
                    <label className="block space-y-1">
                      <span className="text-[11px] text-zinc-400">Binary Path Override</span>
                      <input
                        type="text"
                        value={rtBinary}
                        onChange={(e) => setRtBinary(e.target.value)}
                        placeholder={`Auto-detect (${selectedRuntime})`}
                        className="w-full rounded-md border border-zinc-800 bg-zinc-900 px-2.5 py-1.5 font-mono text-xs text-zinc-100 focus:border-amber-500/70 focus:outline-none"
                      />
                    </label>
                    <label className="block space-y-1">
                      <span className="text-[11px] text-zinc-400">
                        {selectedRuntime === "native" ? "Default Worker / Primary Model" : "Default Model"}
                      </span>
                      <input
                        type="text"
                        value={rtModel}
                        onChange={(e) => setRtModel(e.target.value)}
                        placeholder="e.g. ollama/qwen2.5-coder:32b"
                        className="w-full rounded-md border border-zinc-800 bg-zinc-900 px-2.5 py-1.5 font-mono text-xs text-zinc-100 focus:border-amber-500/70 focus:outline-none"
                      />
                    </label>
                  </div>

                  {selectedRuntime === "native" && (
                    <div className="rounded-lg border border-violet-500/25 bg-violet-950/15 p-3 space-y-2">
                      <div>
                        <div className="text-[11px] font-semibold text-violet-200">
                          Orchestrator-Worker Mode (Optional)
                        </div>
                        <p className="mt-0.5 text-[11px] text-zinc-400">
                          When set, the orchestrator plans, updates the live plan, delegates coding
                          subtasks (<code className="text-zinc-300">delegate_worker</code>) to the
                          worker model above, and reviews diffs/tests before finishing.
                        </p>
                      </div>
                      <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-2">
                        <label className="block space-y-1">
                          <span className="text-[11px] text-zinc-400">
                            Default Orchestrator Model
                          </span>
                          <input
                            type="text"
                            value={rtOrchestratorModel}
                            onChange={(e) => setRtOrchestratorModel(e.target.value)}
                            placeholder="Disabled (e.g. anthropic/claude-opus-4)"
                            className="w-full rounded-md border border-zinc-800 bg-zinc-900 px-2.5 py-1.5 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-violet-500/70 focus:outline-none"
                          />
                        </label>
                        <label className="block space-y-1">
                          <span className="text-[11px] text-zinc-400">
                            Orchestrator Thinking Tokens
                          </span>
                          <input
                            type="number"
                            min={1}
                            step={256}
                            value={rtOrchestratorThinking}
                            onChange={(e) => setRtOrchestratorThinking(e.target.value)}
                            placeholder="Uncapped / inherit (e.g. 16384)"
                            className="w-full rounded-md border border-zinc-800 bg-zinc-900 px-2.5 py-1.5 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-violet-500/70 focus:outline-none"
                          />
                        </label>
                      </div>
                    </div>
                  )}

                  {selectedRuntime === "native" && (
                    <div className="rounded-lg border border-amber-500/25 bg-amber-950/10 p-3 space-y-2.5">
                      <div className="flex flex-wrap items-center justify-between gap-2">
                        <div>
                          <div className="text-[11px] font-semibold text-amber-200">
                            Default System Prompt (Native Rust Agent)
                          </div>
                          <p className="mt-0.5 text-[11px] text-zinc-400">
                            Applies to all Native jobs unless overridden per job. Repository{" "}
                            <code className="text-zinc-300">AGENTS.md</code> is still loaded
                            automatically.
                          </p>
                        </div>
                        <div className="flex flex-wrap items-center gap-1.5">
                          <button
                            type="button"
                            onClick={() => setRtShowBuiltinPrompt((v) => !v)}
                            className="rounded border border-zinc-700 bg-zinc-900 px-2 py-0.5 text-[10px] text-zinc-300 hover:border-zinc-600 hover:text-zinc-100"
                          >
                            {rtShowBuiltinPrompt ? "Hide built-in" : "Preview built-in"}
                          </button>
                          <button
                            type="button"
                            onClick={() => {
                              const builtin =
                                rtBuiltinPrompts[rtSystemPromptProfile] ??
                                rtBuiltinPrompts.default ??
                                "";
                              if (builtin) {
                                setRtSystemPrompt(builtin);
                                setRtSystemPromptReplace(true);
                              }
                            }}
                            className="rounded border border-amber-500/40 bg-amber-500/10 px-2 py-0.5 text-[10px] text-amber-200 hover:bg-amber-500/20"
                            title="Copy the built-in default prompt into the editor in Replace mode so you can edit it directly"
                          >
                            Edit built-in copy
                          </button>
                          {(rtSystemPrompt.trim() ||
                            rtSystemPromptReplace ||
                            rtSystemPromptProfile !== "default") && (
                            <button
                              type="button"
                              onClick={() => {
                                setRtSystemPromptProfile("default");
                                setRtSystemPrompt("");
                                setRtSystemPromptReplace(false);
                              }}
                              className="rounded border border-zinc-700 bg-zinc-900 px-2 py-0.5 text-[10px] text-zinc-400 hover:text-rose-300"
                            >
                              Reset to default
                            </button>
                          )}
                        </div>
                      </div>

                      <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-2">
                        <label className="block space-y-1">
                          <span className="text-[11px] text-zinc-400">Built-in Prompt Profile</span>
                          <select
                            value={rtSystemPromptProfile}
                            onChange={(e) => setRtSystemPromptProfile(e.target.value)}
                            className="w-full rounded-md border border-zinc-800 bg-zinc-900 px-2.5 py-1.5 font-mono text-xs text-zinc-100 focus:border-amber-500/70 focus:outline-none"
                          >
                            <option value="default">default (engineering workflow + anti-spin)</option>
                            <option value="reviewer">reviewer (code review &amp; diff focus)</option>
                            <option value="researcher">researcher (codebase analysis)</option>
                            <option value="minimal">minimal (terse)</option>
                          </select>
                        </label>
                        <div className="space-y-1">
                          <span className="block text-[11px] text-zinc-400">Custom Prompt Mode</span>
                          <div className="inline-flex w-full rounded-md border border-zinc-800 bg-zinc-900 p-0.5 text-[11px]">
                            <button
                              type="button"
                              onClick={() => setRtSystemPromptReplace(false)}
                              className={`flex-1 rounded px-2 py-1 transition ${
                                !rtSystemPromptReplace
                                  ? "bg-amber-500/20 text-amber-200 font-medium"
                                  : "text-zinc-400 hover:text-zinc-200"
                              }`}
                            >
                              Append to built-in
                            </button>
                            <button
                              type="button"
                              onClick={() => setRtSystemPromptReplace(true)}
                              className={`flex-1 rounded px-2 py-1 transition ${
                                rtSystemPromptReplace
                                  ? "bg-amber-500/20 text-amber-200 font-medium"
                                  : "text-zinc-400 hover:text-zinc-200"
                              }`}
                            >
                              Replace built-in
                            </button>
                          </div>
                        </div>
                      </div>

                      {rtShowBuiltinPrompt && (
                        <pre className="max-h-48 overflow-auto whitespace-pre-wrap rounded-md border border-zinc-800 bg-zinc-950/90 p-2.5 font-mono text-[11px] text-zinc-300">
                          {rtBuiltinPrompts[rtSystemPromptProfile] ??
                            rtBuiltinPrompts.default ??
                            "Built-in prompt preview unavailable."}
                        </pre>
                      )}

                      <label className="block space-y-1">
                        <span className="text-[11px] text-zinc-400">
                          {rtSystemPromptReplace
                            ? "Replacement Default System Prompt"
                            : "Additional Default System Instructions (appended to built-in prompt)"}
                        </span>
                        <textarea
                          rows={5}
                          value={rtSystemPrompt}
                          onChange={(e) => setRtSystemPrompt(e.target.value)}
                          placeholder={
                            rtSystemPromptReplace
                              ? "Enter the full replacement system prompt (or click 'Edit built-in copy' above)..."
                              : "Leave blank to use the built-in default prompt as-is, or add team-wide rules (e.g. coding style, test commands, commit conventions)..."
                          }
                          className="w-full rounded-md border border-zinc-800 bg-zinc-900 px-2.5 py-1.5 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-amber-500/70 focus:outline-none"
                        />
                      </label>
                    </div>
                  )}

                  <label className="block space-y-1">
                    <span className="text-[11px] text-zinc-400">
                      Extra CLI Arguments (space-separated)
                    </span>
                    <input
                      type="text"
                      value={rtArgs}
                      onChange={(e) => setRtArgs(e.target.value)}
                      placeholder="e.g. --verbose --no-telemetry"
                      className="w-full rounded-md border border-zinc-800 bg-zinc-900 px-2.5 py-1.5 font-mono text-xs text-zinc-100 focus:border-amber-500/70 focus:outline-none"
                    />
                  </label>

                  <label className="block space-y-1">
                    <span className="text-[11px] text-zinc-400">
                      Environment Variables (one KEY=VALUE per line)
                    </span>
                    {selectedRuntime === "native" && (
                      <p className="text-[11px] text-zinc-500">
                        Supports{" "}
                        <code className="text-zinc-300">BURL_LLM_FALLBACK_MODELS</code>,{" "}
                        <code className="text-zinc-300">BURL_LLM_FAST_MODEL</code> (sub-agents &amp;
                        compaction),{" "}
                        <code className="text-zinc-300">BURL_LLM_ORCHESTRATOR_MODEL</code>,{" "}
                        <code className="text-zinc-300">BURL_AGENT_PROFILE</code>{" "}
                        (default/reviewer/researcher/minimal), and{" "}
                        <code className="text-zinc-300">BURL_NATIVE_COMPACT_TOKENS</code>.
                      </p>
                    )}
                    <textarea
                      rows={3}
                      value={rtEnvText}
                      onChange={(e) => setRtEnvText(e.target.value)}
                      placeholder={
                        selectedRuntime === "native"
                          ? "BURL_LLM_FALLBACK_MODELS=openai/gpt-4o-mini,ollama/qwen2.5-coder:latest\nBURL_LLM_FAST_MODEL=ollama/qwen2.5-coder:7b\nBURL_AGENT_PROFILE=default"
                          : "OLLAMA_HOST=http://127.0.0.1:11434\nOPENAI_BASE_URL=http://127.0.0.1:1234/v1"
                      }
                      className="w-full rounded-md border border-zinc-800 bg-zinc-900 px-2.5 py-1.5 font-mono text-xs text-zinc-100 focus:border-amber-500/70 focus:outline-none"
                    />
                  </label>

                  <div className="space-y-1.5">
                    <span className="block text-[11px] text-zinc-400">
                      Encrypted Secret Env Vars (AES-256-GCM, never shown again)
                    </span>
                    {rtSecretKeys.length > 0 && (
                      <div className="flex flex-wrap gap-1.5">
                        {rtSecretKeys.map((key) => {
                          const markedRemove = rtRemoveSecretKeys.includes(key);
                          return (
                            <span
                              key={key}
                              className={`inline-flex items-center gap-1 rounded border px-2 py-0.5 font-mono text-[10px] ${
                                markedRemove
                                  ? "border-rose-800 bg-rose-950/40 text-rose-300 line-through"
                                  : "border-zinc-700 bg-zinc-900 text-emerald-300"
                              }`}
                            >
                              <ShieldCheck className="h-2.5 w-2.5" />
                              {key}
                              <button
                                type="button"
                                onClick={() =>
                                  setRtRemoveSecretKeys((prev) =>
                                    prev.includes(key)
                                      ? prev.filter((k) => k !== key)
                                      : [...prev, key]
                                  )
                                }
                                className="ml-0.5 text-zinc-400 hover:text-rose-300"
                                title={markedRemove ? "Keep secret" : "Remove on save"}
                              >
                                <X className="h-2.5 w-2.5" />
                              </button>
                            </span>
                          );
                        })}
                      </div>
                    )}
                    <textarea
                      rows={2}
                      value={rtNewSecretsText}
                      onChange={(e) => setRtNewSecretsText(e.target.value)}
                      placeholder="Add new secret env vars (KEY=VALUE per line, e.g. ANTHROPIC_API_KEY=sk-...)"
                      className="w-full rounded-md border border-zinc-800 bg-zinc-900 px-2.5 py-1.5 font-mono text-xs text-zinc-100 focus:border-amber-500/70 focus:outline-none"
                    />
                  </div>

                  {rtMsg && (
                    <p className="flex items-center gap-1.5 text-xs text-emerald-400">
                      <CheckCircle2 className="h-3.5 w-3.5 shrink-0" />
                      {rtMsg}
                    </p>
                  )}
                  {rtErr && (
                    <p className="flex items-center gap-1.5 text-xs text-rose-400">
                      <AlertCircle className="h-3.5 w-3.5 shrink-0" />
                      {rtErr}
                    </p>
                  )}

                  {rtTestResult && (
                    <div
                      className={`rounded-md border px-2.5 py-2 font-mono text-[11px] ${
                        rtTestResult.ok
                          ? "border-emerald-900/60 bg-emerald-950/30 text-emerald-300"
                          : "border-rose-900/60 bg-rose-950/30 text-rose-300"
                      }`}
                    >
                      {rtTestResult.ok ? (
                        <div>
                          <div>Binary: {rtTestResult.binary}</div>
                          {rtTestResult.version_output && (
                            <div className="mt-0.5 text-zinc-300">
                              {rtTestResult.version_output}
                            </div>
                          )}
                        </div>
                      ) : (
                        <div>{rtTestResult.error ?? "Binary check failed"}</div>
                      )}
                    </div>
                  )}

                  <div className="flex flex-wrap items-center gap-2">
                    <button
                      type="submit"
                      disabled={rtSaving}
                      className="inline-flex items-center gap-1.5 rounded-lg bg-amber-500 px-3 py-1.5 text-xs font-semibold text-zinc-950 hover:bg-amber-400 disabled:opacity-50"
                    >
                      <Save className="h-3.5 w-3.5" />
                      {rtSaving ? "Saving…" : "Save Runtime"}
                    </button>
                    <button
                      type="button"
                      disabled={rtTesting}
                      onClick={() => void handleTestRuntime()}
                      className="inline-flex items-center gap-1.5 rounded-lg border border-zinc-700 bg-zinc-800 px-3 py-1.5 text-xs font-medium text-zinc-200 hover:bg-zinc-700 disabled:opacity-50"
                    >
                      {rtTesting ? (
                        <Loader2 className="h-3.5 w-3.5 animate-spin" />
                      ) : (
                        <Terminal className="h-3.5 w-3.5 text-amber-400" />
                      )}
                      Test Binary (--version)
                    </button>
                  </div>
                </form>
              </section>

              {/* Guided OpenCode / Pi Config File Editor */}
              <section className="space-y-3 border-t border-zinc-800 pt-5">
                <div className="flex items-start justify-between gap-2">
                  <div>
                    <h3 className="flex items-center gap-1.5 text-[11px] font-semibold uppercase tracking-wider text-zinc-400">
                      <FileCode2 className="h-3.5 w-3.5 text-amber-400" />
                      Guided OpenCode & Pi Config Editor
                    </h3>
                    <p className="mt-0.5 text-xs text-zinc-500">
                      Edit host JSON config files directly in the browser, or sync your Burl Model
                      Providers into them in one click.
                    </p>
                  </div>
                </div>

                <div className="flex flex-wrap items-center justify-between gap-2">
                  <div className="flex items-center gap-1 rounded-lg bg-zinc-950 p-1 text-xs">
                    {(
                      [
                        ["opencode", "OpenCode"],
                        ["pi", "Pi"],
                      ] as const
                    ).map(([tool, label]) => (
                      <button
                        key={tool}
                        type="button"
                        onClick={() => handleSelectCliTool(tool)}
                        className={`rounded-md px-2.5 py-1 font-medium transition ${
                          cliTool === tool
                            ? "bg-zinc-800 text-amber-300"
                            : "text-zinc-400 hover:text-zinc-200"
                        }`}
                      >
                        {label}
                      </button>
                    ))}
                  </div>

                  <button
                    type="button"
                    disabled={cliSyncing}
                    onClick={() => void handleSyncCliConfig()}
                    className="inline-flex items-center gap-1.5 rounded-lg border border-amber-500/40 bg-amber-500/15 px-2.5 py-1.5 text-xs font-medium text-amber-300 hover:bg-amber-500/25 disabled:opacity-50"
                  >
                    {cliSyncing ? (
                      <Loader2 className="h-3.5 w-3.5 animate-spin" />
                    ) : (
                      <Sparkles className="h-3.5 w-3.5" />
                    )}
                    Sync from Burl Providers
                  </button>
                </div>

                {cliConfig && (
                  <div className="flex items-center justify-between text-[11px] font-mono text-zinc-400">
                    <span className="truncate" title={cliConfig.path}>
                      {cliConfig.path}
                    </span>
                    <span
                      className={`shrink-0 rounded px-1.5 py-0.5 text-[10px] ${
                        cliConfig.exists
                          ? "bg-emerald-950/70 text-emerald-300"
                          : "bg-zinc-800 text-zinc-400"
                      }`}
                    >
                      {cliConfig.exists ? "exists" : "not created yet"}
                    </span>
                  </div>
                )}

                <textarea
                  rows={10}
                  value={cliDraft}
                  onChange={(e) => setCliDraft(e.target.value)}
                  spellCheck={false}
                  disabled={cliLoading}
                  className="w-full rounded-lg border border-zinc-800 bg-zinc-950 p-3 font-mono text-xs text-zinc-200 focus:border-amber-500/70 focus:outline-none"
                />

                {cliJsonError && (
                  <p className="flex items-center gap-1.5 text-xs text-amber-400">
                    <AlertCircle className="h-3.5 w-3.5 shrink-0" />
                    JSON syntax: {cliJsonError}
                  </p>
                )}
                {cliMsg && (
                  <p className="flex items-center gap-1.5 text-xs text-emerald-400">
                    <CheckCircle2 className="h-3.5 w-3.5 shrink-0" />
                    {cliMsg}
                  </p>
                )}
                {cliErr && (
                  <p className="flex items-center gap-1.5 text-xs text-rose-400">
                    <AlertCircle className="h-3.5 w-3.5 shrink-0" />
                    {cliErr}
                  </p>
                )}

                <div className="flex items-center gap-2">
                  <button
                    type="button"
                    disabled={cliSaving || Boolean(cliJsonError)}
                    onClick={() => void handleSaveCliConfig()}
                    className="inline-flex items-center gap-1.5 rounded-lg bg-amber-500 px-3 py-1.5 text-xs font-semibold text-zinc-950 hover:bg-amber-400 disabled:opacity-50"
                  >
                    <Save className="h-3.5 w-3.5" />
                    {cliSaving ? "Saving…" : "Save Config JSON"}
                  </button>
                  <button
                    type="button"
                    disabled={cliLoading}
                    onClick={() => void loadCliConfig(cliTool)}
                    className="inline-flex items-center gap-1.5 rounded-lg border border-zinc-800 bg-zinc-950 px-3 py-1.5 text-xs text-zinc-300 hover:bg-zinc-800"
                  >
                    <RefreshCw className={`h-3.5 w-3.5 ${cliLoading ? "animate-spin" : ""}`} />
                    Reload
                  </button>
                </div>
              </section>
            </>
          )}

          {/* ================= API TOKENS TAB (Phase 9A) ================= */}
          {activeTab === "tokens" && <ApiTokensTab me={me} />}

          {/* ================= TEAM & AUDIT TAB (Phase 9B/9C) ================= */}
          {activeTab === "team" && <TeamAndAuditTab me={me} />}

          {/* ================= GIT AUTH TAB ================= */}
          {activeTab === "git-auth" && (
            <>
              <section className="space-y-3">
                <div className="flex items-center justify-between">
                  <div>
                    <h3 className="text-[11px] font-semibold uppercase tracking-wider text-zinc-400">
                      Git Credentials (HTTPS PATs & SSH Keys)
                    </h3>
                    <p className="mt-0.5 text-xs text-zinc-500">
                      Encrypted at rest with AES-256-GCM and injected ephemerally via{" "}
                      <code className="font-mono text-[11px] text-zinc-300">GIT_ASKPASS</code> or{" "}
                      <code className="font-mono text-[11px] text-zinc-300">GIT_SSH_COMMAND</code>{" "}
                      during clone, fetch, pull, and push.
                    </p>
                  </div>
                  <button
                    type="button"
                    onClick={() => void loadCredentials()}
                    className="rounded-md p-1.5 text-zinc-400 hover:bg-zinc-800 hover:text-zinc-200"
                    title="Refresh credentials"
                  >
                    <RefreshCw className={`h-3.5 w-3.5 ${credsLoading ? "animate-spin" : ""}`} />
                  </button>
                </div>

                {credentials.length === 0 ? (
                  <div className="rounded-lg border border-dashed border-zinc-800 p-4 text-center text-xs text-zinc-500">
                    No Git credentials saved. Add a GitHub/GitLab personal access token or SSH
                    private key below for private repositories.
                  </div>
                ) : (
                  <div className="space-y-2">
                    {credentials.map((cred) => (
                      <div
                        key={cred.id}
                        className="flex items-center justify-between gap-2 rounded-lg border border-zinc-800 bg-zinc-950/70 p-3"
                      >
                        <div className="min-w-0">
                          <div className="flex flex-wrap items-center gap-1.5">
                            <span className="text-xs font-semibold text-zinc-100">{cred.name}</span>
                            <span className="rounded bg-zinc-800 px-1.5 py-0.5 font-mono text-[10px] text-amber-300">
                              {cred.kind === "https_token" ? "HTTPS PAT" : "SSH Key"}
                            </span>
                            <span className="inline-flex items-center gap-0.5 rounded bg-emerald-950/70 px-1.5 py-0.5 text-[10px] text-emerald-300">
                              <ShieldCheck className="h-2.5 w-2.5" />
                              Encrypted
                            </span>
                            <span
                              className={`rounded px-1.5 py-0.5 text-[10px] font-medium ${
                                cred.scope === "personal"
                                  ? "bg-sky-950/70 text-sky-300"
                                  : "bg-violet-950/70 text-violet-300"
                              }`}
                            >
                              {cred.scope === "personal"
                                ? `Personal${cred.owner_name ? ` · ${cred.owner_name}` : ""}`
                                : "Team Global"}
                            </span>
                          </div>
                          <div className="mt-1 font-mono text-[11px] text-zinc-400">
                            host: {cred.host}
                            {cred.username ? ` · user: ${cred.username}` : ""}
                          </div>
                        </div>
                        <button
                          type="button"
                          onClick={() => void handleDeleteCredential(cred.id)}
                          className="rounded p-1.5 text-zinc-500 hover:bg-zinc-800 hover:text-rose-300"
                          title="Delete credential"
                        >
                          <Trash2 className="h-3.5 w-3.5" />
                        </button>
                      </div>
                    ))}
                  </div>
                )}
              </section>

              <form
                onSubmit={handleSaveCredential}
                className="rounded-xl border border-zinc-800 bg-zinc-950/70 p-4 space-y-3"
              >
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <h4 className="text-xs font-semibold text-zinc-100">Add Git Credential</h4>
                  {canManageSystem ? (
                    <div className="inline-flex rounded-md border border-zinc-800 bg-zinc-900 p-0.5 text-[11px]">
                      <button
                        type="button"
                        onClick={() => setCredPersonal(true)}
                        className={`rounded px-2 py-0.5 font-medium ${
                          credPersonal ? "bg-sky-500/20 text-sky-300" : "text-zinc-400 hover:text-zinc-200"
                        }`}
                      >
                        Personal
                      </button>
                      <button
                        type="button"
                        onClick={() => setCredPersonal(false)}
                        className={`rounded px-2 py-0.5 font-medium ${
                          !credPersonal ? "bg-violet-500/20 text-violet-300" : "text-zinc-400 hover:text-zinc-200"
                        }`}
                      >
                        Team Global
                      </button>
                    </div>
                  ) : (
                    <span className="rounded bg-sky-950/70 px-1.5 py-0.5 text-[10px] text-sky-300">
                      Scoped to your account
                    </span>
                  )}
                </div>

                <div className="flex items-center gap-1.5">
                  {(
                    [
                      ["https_token", "HTTPS Personal Access Token"],
                      ["ssh_key", "SSH Private Key (PEM)"],
                    ] as const
                  ).map(([kind, label]) => (
                    <button
                      key={kind}
                      type="button"
                      onClick={() => setCredKind(kind)}
                      className={`rounded-md border px-2.5 py-1 text-[11px] font-medium transition ${
                        credKind === kind
                          ? "border-amber-500/60 bg-amber-500/15 text-amber-300"
                          : "border-zinc-800 bg-zinc-900 text-zinc-400 hover:text-zinc-200"
                      }`}
                    >
                      {label}
                    </button>
                  ))}
                </div>

                <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-2">
                  <label className="block space-y-1">
                    <span className="text-[11px] text-zinc-400">Label</span>
                    <input
                      type="text"
                      required
                      value={credName}
                      onChange={(e) => setCredName(e.target.value)}
                      placeholder={credKind === "https_token" ? "GitHub Work PAT" : "Deploy SSH Key"}
                      className="w-full rounded-md border border-zinc-800 bg-zinc-900 px-2.5 py-1.5 text-xs text-zinc-100 focus:border-amber-500/70 focus:outline-none"
                    />
                  </label>
                  <label className="block space-y-1">
                    <span className="text-[11px] text-zinc-400">Host (or * for any)</span>
                    <input
                      type="text"
                      required
                      value={credHost}
                      onChange={(e) => setCredHost(e.target.value)}
                      placeholder="github.com"
                      className="w-full rounded-md border border-zinc-800 bg-zinc-900 px-2.5 py-1.5 font-mono text-xs text-zinc-100 focus:border-amber-500/70 focus:outline-none"
                    />
                  </label>
                </div>

                {credKind === "https_token" && (
                  <label className="block space-y-1">
                    <span className="text-[11px] text-zinc-400">
                      Username (optional, defaults to x-access-token)
                    </span>
                    <input
                      type="text"
                      value={credUsername}
                      onChange={(e) => setCredUsername(e.target.value)}
                      placeholder="x-access-token"
                      className="w-full rounded-md border border-zinc-800 bg-zinc-900 px-2.5 py-1.5 font-mono text-xs text-zinc-100 focus:border-amber-500/70 focus:outline-none"
                    />
                  </label>
                )}

                <label className="block space-y-1">
                  <span className="text-[11px] text-zinc-400">
                    {credKind === "https_token"
                      ? "Personal Access Token"
                      : "SSH Private Key (-----BEGIN OPENSSH PRIVATE KEY-----)"}
                  </span>
                  {credKind === "https_token" ? (
                    <input
                      type="password"
                      autoComplete="off"
                      spellCheck={false}
                      required
                      value={credSecret}
                      onChange={(e) => setCredSecret(e.target.value)}
                      placeholder="ghp_... or glpat-..."
                      className="w-full rounded-md border border-zinc-800 bg-zinc-900 px-2.5 py-1.5 font-mono text-xs text-zinc-100 focus:border-amber-500/70 focus:outline-none"
                    />
                  ) : (
                    <textarea
                      rows={5}
                      required
                      autoComplete="off"
                      spellCheck={false}
                      value={credSecret}
                      onChange={(e) => setCredSecret(e.target.value)}
                      placeholder={"-----BEGIN OPENSSH PRIVATE KEY-----\n...\n-----END OPENSSH PRIVATE KEY-----"}
                      className="w-full rounded-md border border-zinc-800 bg-zinc-900 px-2.5 py-1.5 font-mono text-[11px] text-zinc-100 focus:border-amber-500/70 focus:outline-none"
                    />
                  )}
                </label>

                {credMsg && (
                  <p className="flex items-center gap-1.5 text-xs text-emerald-400">
                    <CheckCircle2 className="h-3.5 w-3.5 shrink-0" />
                    {credMsg}
                  </p>
                )}
                {credErr && (
                  <p className="flex items-center gap-1.5 text-xs text-rose-400">
                    <AlertCircle className="h-3.5 w-3.5 shrink-0" />
                    {credErr}
                  </p>
                )}

                <button
                  type="submit"
                  disabled={savingCred}
                  className="inline-flex items-center gap-1.5 rounded-lg bg-amber-500 px-3 py-1.5 text-xs font-semibold text-zinc-950 hover:bg-amber-400 disabled:opacity-50"
                >
                  <KeyRound className="h-3.5 w-3.5" />
                  {savingCred ? "Encrypting & Saving…" : "Save Credential"}
                </button>
              </form>
            </>
          )}

          {/* ================= POLICIES TAB (Phase 8C) ================= */}
          {activeTab === "policies" && (
            <>
              <section className="space-y-3">
                <div className="flex items-center justify-between gap-2">
                  <div>
                    <h3 className="text-[11px] font-semibold uppercase tracking-wider text-zinc-400">
                      Command & Path Guardrail Policies
                    </h3>
                    <p className="mt-0.5 text-[11px] text-zinc-500">
                      Evaluated before agent tool execution. Precedence: Deny &gt; Require Approval
                      &gt; Allow. Every decision is recorded in the Audit Trail.
                    </p>
                  </div>
                  <button
                    type="button"
                    onClick={() => void handleResetPolicies()}
                    className="inline-flex shrink-0 items-center gap-1 rounded-md border border-zinc-800 bg-zinc-950 px-2 py-1 text-[11px] text-zinc-400 hover:border-zinc-700 hover:text-zinc-200"
                    title="Restore default starter policy rules"
                  >
                    <RotateCcw className="h-3 w-3" />
                    Reset Defaults
                  </button>
                </div>

                {policiesLoading ? (
                  <div className="flex items-center gap-2 py-4 text-xs text-zinc-500">
                    <Loader2 className="h-3.5 w-3.5 animate-spin" />
                    Loading policy rules…
                  </div>
                ) : policies.length === 0 ? (
                  <div className="rounded-lg border border-dashed border-zinc-800 bg-zinc-950/40 p-4 text-center text-xs text-zinc-500">
                    No policy rules configured. Add a rule below or restore the defaults.
                  </div>
                ) : (
                  <div className="space-y-2">
                    {policies.map((rule) => (
                      <div
                        key={rule.id}
                        className={`rounded-lg border p-3 transition ${
                          rule.enabled
                            ? "border-zinc-800 bg-zinc-950/70"
                            : "border-zinc-800/50 bg-zinc-950/30 opacity-60"
                        }`}
                      >
                        <div className="flex items-start justify-between gap-2">
                          <div className="min-w-0 flex-1 space-y-1">
                            <div className="flex flex-wrap items-center gap-1.5">
                              <span className="text-xs font-semibold text-zinc-100">
                                {rule.name}
                              </span>
                              <span className="rounded bg-zinc-800 px-1.5 py-0.5 font-mono text-[10px] text-zinc-300">
                                {rule.target}
                              </span>
                              <span
                                className={`rounded border px-1.5 py-0.5 font-mono text-[10px] font-semibold ${
                                  rule.action === "deny"
                                    ? "border-rose-700/70 bg-rose-950/60 text-rose-300"
                                    : rule.action === "require_approval"
                                      ? "border-amber-700/70 bg-amber-950/60 text-amber-300"
                                      : "border-emerald-800/70 bg-emerald-950/50 text-emerald-300"
                                }`}
                              >
                                {rule.action === "require_approval" ? "require approval" : rule.action}
                              </span>
                            </div>
                            <code className="block truncate font-mono text-[11px] text-amber-300/90">
                              {rule.pattern}
                            </code>
                            {rule.description && (
                              <p className="text-[11px] text-zinc-400">{rule.description}</p>
                            )}
                          </div>

                          <div className="flex shrink-0 items-center gap-1">
                            <button
                              type="button"
                              onClick={() => void handleTogglePolicy(rule)}
                              className={`rounded border px-2 py-0.5 text-[10px] font-medium ${
                                rule.enabled
                                  ? "border-emerald-800/70 bg-emerald-950/40 text-emerald-300 hover:bg-emerald-950/70"
                                  : "border-zinc-700 bg-zinc-900 text-zinc-400 hover:text-zinc-200"
                              }`}
                            >
                              {rule.enabled ? "On" : "Off"}
                            </button>
                            <button
                              type="button"
                              onClick={() => startEditPolicy(rule)}
                              className="rounded p-1 text-zinc-400 hover:bg-zinc-800 hover:text-zinc-100"
                              title="Edit policy rule"
                            >
                              <Pencil className="h-3.5 w-3.5" />
                            </button>
                            <button
                              type="button"
                              onClick={() => void handleDeletePolicy(rule.id)}
                              className="rounded p-1 text-zinc-500 hover:bg-zinc-800 hover:text-rose-400"
                              title="Delete policy rule"
                            >
                              <Trash2 className="h-3.5 w-3.5" />
                            </button>
                          </div>
                        </div>
                      </div>
                    ))}
                  </div>
                )}
              </section>

              <form
                onSubmit={handleSavePolicy}
                className="space-y-3 rounded-lg border border-zinc-800 bg-zinc-950/70 p-4"
              >
                <div className="flex items-center justify-between">
                  <h4 className="text-xs font-semibold text-zinc-200">
                    {editingPolicyId ? "Edit Policy Rule" : "Add Policy Rule"}
                  </h4>
                  {editingPolicyId && (
                    <button
                      type="button"
                      onClick={resetPolicyForm}
                      className="text-[11px] text-zinc-400 hover:text-zinc-200"
                    >
                      Cancel edit
                    </button>
                  )}
                </div>

                <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-2">
                  <label className="block space-y-1">
                    <span className="text-[11px] text-zinc-400">Rule Name</span>
                    <input
                      type="text"
                      required
                      value={polName}
                      onChange={(e) => setPolName(e.target.value)}
                      placeholder="Block Force Push"
                      className="w-full rounded-md border border-zinc-800 bg-zinc-900 px-2.5 py-1.5 text-xs text-zinc-100 focus:border-amber-500/70 focus:outline-none"
                    />
                  </label>

                  <label className="block space-y-1">
                    <span className="text-[11px] text-zinc-400">Target</span>
                    <select
                      value={polTarget}
                      onChange={(e) => setPolTarget(e.target.value as PolicyTarget)}
                      className="w-full rounded-md border border-zinc-800 bg-zinc-900 px-2.5 py-1.5 text-xs text-zinc-100 focus:border-amber-500/70 focus:outline-none"
                    >
                      <option value="command">Shell Command</option>
                      <option value="path">File Path Glob</option>
                    </select>
                  </label>
                </div>

                <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-2">
                  <label className="block space-y-1">
                    <span className="text-[11px] text-zinc-400">
                      {polTarget === "command"
                        ? "Command Wildcard Pattern (*)"
                        : "Path Glob (e.g. **/.env*, infra/**)"}
                    </span>
                    <input
                      type="text"
                      required
                      value={polPattern}
                      onChange={(e) => setPolPattern(e.target.value)}
                      placeholder={
                        polTarget === "command" ? "*git push*--force*" : "**/.env*"
                      }
                      className="w-full rounded-md border border-zinc-800 bg-zinc-900 px-2.5 py-1.5 font-mono text-xs text-zinc-100 focus:border-amber-500/70 focus:outline-none"
                    />
                  </label>

                  <label className="block space-y-1">
                    <span className="text-[11px] text-zinc-400">Enforcement Action</span>
                    <select
                      value={polAction}
                      onChange={(e) => setPolAction(e.target.value as PolicyAction)}
                      className="w-full rounded-md border border-zinc-800 bg-zinc-900 px-2.5 py-1.5 text-xs text-zinc-100 focus:border-amber-500/70 focus:outline-none"
                    >
                      <option value="require_approval">Require Approval (HITL)</option>
                      <option value="deny">Deny (Block immediately)</option>
                      <option value="allow">Allow (Explicit permit)</option>
                    </select>
                  </label>
                </div>

                <label className="block space-y-1">
                  <span className="text-[11px] text-zinc-400">Description (optional)</span>
                  <input
                    type="text"
                    value={polDesc}
                    onChange={(e) => setPolDesc(e.target.value)}
                    placeholder="Explain why this command or path is guarded"
                    className="w-full rounded-md border border-zinc-800 bg-zinc-900 px-2.5 py-1.5 text-xs text-zinc-100 focus:border-amber-500/70 focus:outline-none"
                  />
                </label>

                <label className="flex items-center gap-2 text-xs text-zinc-300">
                  <input
                    type="checkbox"
                    checked={polEnabled}
                    onChange={(e) => setPolEnabled(e.target.checked)}
                    className="rounded border-zinc-700 bg-zinc-900 accent-amber-500"
                  />
                  Rule enabled
                </label>

                {policyMsg && (
                  <p className="flex items-center gap-1.5 text-xs text-emerald-400">
                    <CheckCircle2 className="h-3.5 w-3.5 shrink-0" />
                    {policyMsg}
                  </p>
                )}
                {policyErr && (
                  <p className="flex items-center gap-1.5 text-xs text-rose-400">
                    <AlertCircle className="h-3.5 w-3.5 shrink-0" />
                    {policyErr}
                  </p>
                )}

                <button
                  type="submit"
                  disabled={savingPolicy}
                  className="inline-flex items-center gap-1.5 rounded-lg bg-amber-500 px-3 py-1.5 text-xs font-semibold text-zinc-950 hover:bg-amber-400 disabled:opacity-50"
                >
                  <ShieldCheck className="h-3.5 w-3.5" />
                  {savingPolicy
                    ? "Saving…"
                    : editingPolicyId
                      ? "Update Policy Rule"
                      : "Add Policy Rule"}
                </button>
              </form>
            </>
          )}

          {/* ================= PROVIDER SUBSCRIPTION ACCOUNTS TAB ================= */}
          {activeTab === "accounts" && (
            <ProviderAccountsTab me={me} onConfigChanged={onConfigChanged} />
          )}

          {/* ================= MCP & RAG TAB ================= */}
          {activeTab === "plugins" && (
            <RuntimePluginsTab
              canManageSystem={canManageSystem}
              onConfigChanged={onConfigChanged}
            />
          )}
          {activeTab === "mcp-knowledge" && (
            <KnowledgeAndMcpTab canManageSystem={canManageSystem} />
          )}
          {activeTab === "forge" && (
            <ForgeIntegrationsTab canManageSystem={canManageSystem} />
          )}
          {activeTab === "nodes" && (
            <ComputeNodesTab
              canManageSystem={canManageSystem}
              onConfigChanged={onConfigChanged}
            />
          )}
        </div>

        {/* Brand Footer */}
        <div className="flex items-center justify-between border-t border-zinc-800 bg-zinc-950/60 px-5 py-3">
          <BurlLockup height={20} />
          <span className="font-mono text-[11px] text-zinc-500">
            {serverInfo ? `v${serverInfo.version}` : "Agentic Control Plane"}
          </span>
        </div>
      </div>
    </div>
  );
}
