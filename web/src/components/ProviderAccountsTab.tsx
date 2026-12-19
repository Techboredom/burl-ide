import { useCallback, useEffect, useRef, useState, type ChangeEvent, type FormEvent } from "react";
import { Terminal } from "@xterm/xterm";
import { FitAddon } from "@xterm/addon-fit";
import "@xterm/xterm/css/xterm.css";
import {
  AlertCircle,
  Check,
  CheckCircle2,
  ClipboardCopy,
  ExternalLink,
  HardDrive,
  KeyRound,
  Loader2,
  LogIn,
  LogOut,
  RefreshCw,
  ShieldCheck,
  Terminal as TerminalIcon,
  Upload,
  User,
  Users,
  X,
} from "lucide-react";
import { api, buildWsUrl } from "../api";
import type {
  MeResponse,
  ProviderAccountPublic,
  ProviderAccountsListResponse,
  ProviderAuthKind,
  StartProviderOAuthResponse,
} from "../types";

interface Props {
  me: MeResponse | null;
  onConfigChanged?: () => void;
}

interface CliLoginSessionState {
  provider: ProviderAuthKind;
  displayName: string;
  command: string;
  personal: boolean;
  image?: string;
}

function formatMethodLabel(method?: string | null): string {
  switch (method) {
    case "oauth_device":
      return "Web OAuth (Device)";
    case "oauth_pkce":
      return "Web OAuth (PKCE)";
    case "oauth_token":
      return "OAuth Token";
    case "credentials_json":
      return "Imported JSON";
    case "cli_login":
      return "CLI Login";
    default:
      return "Saved";
  }
}

function CliLoginTerminalModal({
  session,
  onClose,
  onSynced,
}: {
  session: CliLoginSessionState;
  onClose: () => void;
  onSynced: (account?: ProviderAccountPublic) => void;
}) {
  const containerRef = useRef<HTMLDivElement | null>(null);
  const [connStatus, setConnStatus] = useState<"connecting" | "attached" | "exited" | "error">(
    "connecting"
  );
  const [statusBanner, setStatusBanner] = useState<string>("Starting interactive CLI login…");
  const [detectedUrls, setDetectedUrls] = useState<string[]>([]);
  const [detectedCode, setDetectedCode] = useState<string | null>(null);
  const [copiedCode, setCopiedCode] = useState(false);
  const [syncing, setSyncing] = useState(false);
  const onSyncedRef = useRef(onSynced);
  onSyncedRef.current = onSynced;

  useEffect(() => {
    const container = containerRef.current;
    if (!container) return;

    const term = new Terminal({
      cursorBlink: true,
      fontFamily: "ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace",
      fontSize: 13,
      lineHeight: 1.25,
      theme: {
        background: "#14130f",
        foreground: "#f2ead9",
        cursor: "#d9963f",
        cursorAccent: "#14130f",
        selectionBackground: "rgba(217, 150, 63, 0.3)",
      },
    });
    const fitAddon = new FitAddon();
    term.loadAddon(fitAddon);
    term.open(container);
    fitAddon.fit();
    term.focus();

    let closed = false;
    setConnStatus("connecting");

    const params: Record<string, string | number> = {
      personal: session.personal ? "true" : "false",
      cols: term.cols,
      rows: term.rows,
    };
    if (session.image?.trim()) {
      params.image = session.image.trim();
    }

    const ws = new WebSocket(
      buildWsUrl(
        `/api/v1/settings/provider-accounts/${encodeURIComponent(session.provider)}/cli-login/ws`,
        params
      )
    );

    ws.onopen = () => {
      if (closed) return;
      setConnStatus("attached");
      ws.send(JSON.stringify({ type: "resize", cols: term.cols, rows: term.rows }));
    };

    ws.onmessage = (ev) => {
      if (closed) return;
      try {
        const frame = JSON.parse(ev.data as string) as {
          type: string;
          data?: string;
          url?: string;
          user_code?: string | null;
          message?: string;
          account?: ProviderAccountPublic;
        };
        if (frame.type === "output" && typeof frame.data === "string") {
          term.write(frame.data);
        } else if (frame.type === "status" && frame.message) {
          setStatusBanner(frame.message);
        } else if (frame.type === "detected_url" && frame.url) {
          const url = frame.url;
          setDetectedUrls((prev) => (prev.includes(url) ? prev : [...prev, url]));
          if (frame.user_code) {
            setDetectedCode(frame.user_code);
          }
        } else if (frame.type === "exited") {
          setConnStatus("exited");
          setStatusBanner(
            frame.account?.connected
              ? "CLI login finished — credentials saved to shared storage!"
              : "CLI login process exited. Click Sync or close to verify status."
          );
          onSyncedRef.current(frame.account);
        }
      } catch {
        // ignore malformed frames
      }
    };

    ws.onerror = () => {
      if (closed) return;
      setConnStatus("error");
      setStatusBanner("Could not connect interactive CLI login terminal (check binary / PVC config).");
    };

    ws.onclose = () => {
      if (closed) return;
      setConnStatus((prev) => (prev === "exited" || prev === "error" ? prev : "exited"));
    };

    const dataDisp = term.onData((data) => {
      if (ws.readyState === WebSocket.OPEN) {
        ws.send(JSON.stringify({ type: "input", data }));
      }
    });

    const resizeObserver = new ResizeObserver(() => {
      try {
        fitAddon.fit();
        if (ws.readyState === WebSocket.OPEN) {
          ws.send(JSON.stringify({ type: "resize", cols: term.cols, rows: term.rows }));
        }
      } catch {
        // ignore transient layout errors
      }
    });
    resizeObserver.observe(container);

    return () => {
      closed = true;
      resizeObserver.disconnect();
      dataDisp.dispose();
      ws.close();
      term.dispose();
    };
  }, [session]);

  const handleManualSyncAndClose = async () => {
    setSyncing(true);
    try {
      const account = await api.syncProviderAccount(session.provider, session.personal);
      onSynced(account);
    } catch {
      onSynced();
    } finally {
      setSyncing(false);
      onClose();
    }
  };

  return (
    <div
      className="fixed inset-0 z-[60] flex items-center justify-center bg-black/75 p-4 backdrop-blur-xs"
      onClick={() => void handleManualSyncAndClose()}
    >
      <div
        role="dialog"
        aria-modal="true"
        aria-label={`CLI Login for ${session.displayName}`}
        className="flex h-[78vh] w-full max-w-3xl flex-col overflow-hidden rounded-xl border border-zinc-700 bg-zinc-950 shadow-2xl"
        onClick={(e) => e.stopPropagation()}
      >
        <div className="flex items-center justify-between border-b border-zinc-800 bg-zinc-900 px-4 py-3">
          <div className="min-w-0">
            <div className="flex items-center gap-2">
              <TerminalIcon className="h-4 w-4 text-amber-400" />
              <h3 className="text-sm font-semibold text-zinc-100">
                CLI Login — {session.displayName}
              </h3>
              <span className="rounded bg-zinc-800 px-1.5 py-0.5 font-mono text-[10px] text-amber-300">
                {session.personal ? "personal" : "shared"}
              </span>
            </div>
            <p className="mt-0.5 truncate font-mono text-[11px] text-zinc-400">{statusBanner}</p>
          </div>
          <div className="flex items-center gap-2">
            <span
              className={`rounded-full px-2 py-0.5 text-[10px] font-medium ${
                connStatus === "attached"
                  ? "bg-emerald-950/80 text-emerald-300"
                  : connStatus === "connecting"
                    ? "bg-sky-950/80 text-sky-300"
                    : connStatus === "error"
                      ? "bg-rose-950/80 text-rose-300"
                      : "bg-zinc-800 text-zinc-300"
              }`}
            >
              {connStatus === "attached"
                ? "Interactive"
                : connStatus === "connecting"
                  ? "Starting…"
                  : connStatus === "error"
                    ? "Error"
                    : "Finished"}
            </span>
            <button
              type="button"
              disabled={syncing}
              onClick={() => void handleManualSyncAndClose()}
              className="inline-flex items-center gap-1 rounded-lg bg-amber-500 px-2.5 py-1 text-xs font-semibold text-zinc-950 hover:bg-amber-400 disabled:opacity-50"
            >
              {syncing ? <Loader2 className="h-3 w-3 animate-spin" /> : <Check className="h-3 w-3" />}
              Finish &amp; Sync
            </button>
            <button
              type="button"
              onClick={() => void handleManualSyncAndClose()}
              className="rounded p-1 text-zinc-400 hover:bg-zinc-800 hover:text-zinc-100"
            >
              <X className="h-4 w-4" />
            </button>
          </div>
        </div>

        {(detectedUrls.length > 0 || detectedCode) && (
          <div className="flex flex-wrap items-center justify-between gap-2 border-b border-amber-500/30 bg-amber-950/30 px-4 py-2 text-xs">
            <div className="flex flex-wrap items-center gap-2">
              <span className="font-medium text-amber-200">Sign-in link detected:</span>
              {detectedUrls.slice(-2).map((url) => (
                <a
                  key={url}
                  href={url}
                  target="_blank"
                  rel="noopener noreferrer"
                  className="inline-flex items-center gap-1 rounded-md border border-amber-500/50 bg-amber-500/15 px-2.5 py-1 font-medium text-amber-200 hover:bg-amber-500/25"
                >
                  Open Sign-In Page
                  <ExternalLink className="h-3 w-3" />
                </a>
              ))}
            </div>
            {detectedCode && (
              <button
                type="button"
                onClick={() => {
                  void navigator.clipboard.writeText(detectedCode);
                  setCopiedCode(true);
                  window.setTimeout(() => setCopiedCode(false), 1800);
                }}
                className="inline-flex items-center gap-1.5 rounded-md border border-zinc-700 bg-zinc-900 px-2.5 py-1 font-mono text-xs font-semibold text-zinc-100 hover:bg-zinc-800"
              >
                {copiedCode ? (
                  <Check className="h-3 w-3 text-emerald-400" />
                ) : (
                  <ClipboardCopy className="h-3 w-3 text-amber-400" />
                )}
                {detectedCode}
              </button>
            )}
          </div>
        )}

        <div ref={containerRef} className="min-h-0 flex-1 bg-[#14130f] p-2" />

        <div className="border-t border-zinc-800 bg-zinc-900/80 px-4 py-2 text-[11px] text-zinc-400">
          Follow the prompts in the terminal above (or click the detected sign-in link). Credentials
          are written directly into Burl&apos;s{" "}
          <span className="font-mono text-zinc-200">{session.personal ? "personal" : "shared"}</span>{" "}
          auth storage for job CLIs to reuse.
        </div>
      </div>
    </div>
  );
}

export function ProviderAccountsTab({ me, onConfigChanged }: Props) {
  const canManageSystem = Boolean(me?.permissions.can_manage_system);
  const canCreateJobs = Boolean(me?.permissions.can_create_jobs);
  const hasPersistedUser = Boolean(me?.user?.user_id);

  const [personalScope, setPersonalScope] = useState<boolean>(!canManageSystem && hasPersistedUser);
  const [data, setData] = useState<ProviderAccountsListResponse | null>(null);
  const [loading, setLoading] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  const [msg, setMsg] = useState<string | null>(null);

  // Active Web OAuth flow state
  const [oauthFlow, setOauthFlow] = useState<StartProviderOAuthResponse | null>(null);
  const [startingOauthFor, setStartingOauthFor] = useState<ProviderAuthKind | null>(null);
  const [pkceCode, setPkceCode] = useState("");
  const [completingPkce, setCompletingPkce] = useState(false);
  const [copiedDeviceCode, setCopiedDeviceCode] = useState(false);

  // Import panel state
  const [importingProvider, setImportingProvider] = useState<ProviderAuthKind | null>(null);
  const [importMode, setImportMode] = useState<"token" | "json">("token");
  const [importToken, setImportToken] = useState("");
  const [importJson, setImportJson] = useState("");
  const [importLabel, setImportLabel] = useState("");
  const [savingImport, setSavingImport] = useState(false);

  // Syncing / Deleting state
  const [busyProvider, setBusyProvider] = useState<ProviderAuthKind | null>(null);

  // Interactive CLI Login Terminal modal state
  const [cliSession, setCliSession] = useState<CliLoginSessionState | null>(null);
  const [customCliImage, setCustomCliImage] = useState("");

  const canEditCurrentScope = personalScope ? canCreateJobs && hasPersistedUser : canManageSystem;

  const loadAccounts = useCallback(async () => {
    setLoading(true);
    setErr(null);
    try {
      const resp = await api.listProviderAccounts(personalScope);
      setData(resp);
    } catch (e) {
      setErr(e instanceof Error ? e.message : "Failed to load provider accounts");
    } finally {
      setLoading(false);
    }
  }, [personalScope]);

  useEffect(() => {
    void loadAccounts();
  }, [loadAccounts]);

  // Automatic polling for device_code Web OAuth flows (OpenAI / GitHub Copilot)
  useEffect(() => {
    if (!oauthFlow || oauthFlow.kind !== "device_code") return;
    let cancelled = false;
    const intervalMs = Math.max(3, oauthFlow.interval_secs ?? 5) * 1000;

    const timer = window.setInterval(async () => {
      if (cancelled) return;
      try {
        const res = await api.pollProviderOAuth(oauthFlow.flow_id);
        if (cancelled) return;
        if (res.status === "completed") {
          setOauthFlow(null);
          setMsg(
            `Signed into ${res.account?.display_name ?? oauthFlow.provider} — saved to shared storage.`
          );
          await loadAccounts();
          onConfigChanged?.();
        } else if (res.status === "expired" || res.status === "error") {
          setOauthFlow(null);
          setErr(res.error ?? "Device authorization failed or expired.");
        }
      } catch (e) {
        if (!cancelled) {
          setOauthFlow(null);
          setErr(e instanceof Error ? e.message : "OAuth polling failed");
        }
      }
    }, intervalMs);

    return () => {
      cancelled = true;
      window.clearInterval(timer);
    };
  }, [oauthFlow, loadAccounts, onConfigChanged]);

  const handleStartWebOAuth = async (account: ProviderAccountPublic) => {
    setStartingOauthFor(account.provider);
    setErr(null);
    setMsg(null);
    setImportingProvider(null);
    setPkceCode("");
    try {
      const flow = await api.startProviderOAuth(account.provider, personalScope);
      setOauthFlow(flow);
    } catch (e) {
      setErr(e instanceof Error ? e.message : "Failed to start Web OAuth flow");
    } finally {
      setStartingOauthFor(null);
    }
  };

  const handleCompletePkce = async (e: FormEvent) => {
    e.preventDefault();
    if (!oauthFlow) return;
    setCompletingPkce(true);
    setErr(null);
    setMsg(null);
    try {
      const saved = await api.completeProviderOAuth(oauthFlow.flow_id, pkceCode.trim());
      setOauthFlow(null);
      setPkceCode("");
      setMsg(`Connected ${saved.display_name} — tokens saved to shared storage.`);
      await loadAccounts();
      onConfigChanged?.();
    } catch (e) {
      setErr(e instanceof Error ? e.message : "Failed to exchange OAuth code");
    } finally {
      setCompletingPkce(false);
    }
  };

  const openImportPanel = (account: ProviderAccountPublic) => {
    setOauthFlow(null);
    setErr(null);
    setMsg(null);
    if (importingProvider === account.provider) {
      setImportingProvider(null);
      return;
    }
    setImportingProvider(account.provider);
    setImportMode(account.supports_token_paste ? "token" : "json");
    setImportToken("");
    setImportJson("");
    setImportLabel(account.account_label ?? "");
  };

  const handleJsonFileUpload = (e: ChangeEvent<HTMLInputElement>) => {
    const file = e.target.files?.[0];
    if (!file) return;
    const reader = new FileReader();
    reader.onload = () => {
      if (typeof reader.result === "string") {
        setImportJson(reader.result);
      }
    };
    reader.readAsText(file);
  };

  const handleSaveImport = async (e: FormEvent, provider: ProviderAuthKind) => {
    e.preventDefault();
    setSavingImport(true);
    setErr(null);
    setMsg(null);
    try {
      const saved = await api.importProviderAccount(provider, {
        personal: personalScope,
        mode: importMode,
        token: importMode === "token" ? importToken.trim() : undefined,
        credentials_json: importMode === "json" ? importJson.trim() : undefined,
        account_label: importLabel.trim() || undefined,
      });
      setImportingProvider(null);
      setImportToken("");
      setImportJson("");
      setImportLabel("");
      setMsg(`Saved ${saved.display_name} credentials into shared storage.`);
      await loadAccounts();
      onConfigChanged?.();
    } catch (e) {
      setErr(e instanceof Error ? e.message : "Failed to save provider credentials");
    } finally {
      setSavingImport(false);
    }
  };

  const handleSync = async (provider: ProviderAuthKind) => {
    setBusyProvider(provider);
    setErr(null);
    setMsg(null);
    try {
      const updated = await api.syncProviderAccount(provider, personalScope);
      setMsg(
        updated.connected
          ? `Synced ${updated.display_name} credentials from shared storage.`
          : `No credential files found on disk yet for ${updated.display_name}.`
      );
      await loadAccounts();
      onConfigChanged?.();
    } catch (e) {
      setErr(e instanceof Error ? e.message : "Failed to sync credentials");
    } finally {
      setBusyProvider(null);
    }
  };

  const handleDisconnect = async (account: ProviderAccountPublic) => {
    setBusyProvider(account.provider);
    setErr(null);
    setMsg(null);
    try {
      await api.deleteProviderAccount(account.provider, personalScope);
      setMsg(`Signed out of ${account.display_name} (${account.scope}).`);
      await loadAccounts();
      onConfigChanged?.();
    } catch (e) {
      setErr(e instanceof Error ? e.message : "Failed to disconnect account");
    } finally {
      setBusyProvider(null);
    }
  };

  const isContainerized =
    data?.runner === "k8s-pod" ||
    data?.runner === "container" ||
    data?.runner === "docker" ||
    data?.runner === "podman";

  return (
    <div className="space-y-4">
      {/* Intro & Shared Storage Status */}
      <section className="space-y-2.5">
        <div className="flex items-start justify-between gap-2">
          <div>
            <h3 className="text-[11px] font-semibold uppercase tracking-wider text-zinc-400">
              Provider Subscription Accounts
            </h3>
            <p className="mt-0.5 text-xs text-zinc-400">
              Log into Claude Pro/Max, ChatGPT Plus/Pro, Google AI, GitHub Copilot, OpenCode, or Pi
              subscriptions directly from Burl. Tokens are encrypted in Burl&apos;s store and saved to
              shared storage so CLI agents in jobs can use them automatically.
            </p>
          </div>
          <button
            type="button"
            onClick={() => void loadAccounts()}
            className="rounded-md p-1.5 text-zinc-400 hover:bg-zinc-800 hover:text-zinc-200"
            title="Refresh account status"
          >
            <RefreshCw className={`h-3.5 w-3.5 ${loading ? "animate-spin" : ""}`} />
          </button>
        </div>

        {data && (
          <div className="rounded-lg border border-zinc-800 bg-zinc-950/70 p-3 text-xs space-y-1.5">
            <div className="flex items-center justify-between gap-2">
              <span className="inline-flex items-center gap-1.5 font-medium text-zinc-200">
                <HardDrive className="h-3.5 w-3.5 text-amber-400" />
                Shared Auth Storage
              </span>
              <span className="rounded bg-zinc-800 px-1.5 py-0.5 font-mono text-[10px] text-emerald-300">
                {data.storage_kind} · {data.runner}
              </span>
            </div>
            <div className="truncate font-mono text-[11px] text-zinc-400" title={data.storage_dir}>
              {data.storage_dir}
              {isContainerized ? " → mounted at /burl-auth in job containers" : ""}
            </div>
            {data.runner === "k8s-pod" && !data.k8s_pvc_configured && (
              <p className="flex items-start gap-1.5 rounded-md border border-amber-800/50 bg-amber-950/30 px-2.5 py-1.5 text-[11px] text-amber-200">
                <AlertCircle className="mt-0.5 h-3.5 w-3.5 shrink-0 text-amber-400" />
                <span>
                  No Kubernetes shared RWX PVC (<code className="font-mono">config.k8s.pvcName</code>{" "}
                  or <code className="font-mono">authPvcName</code>) is configured. Token-based
                  logins (like <code className="font-mono">claude setup-token</code>) still inject
                  via env vars, while file-based CLI logins require a shared PVC.
                </span>
              </p>
            )}
          </div>
        )}

        {/* Scope Selector: Shared Team vs Personal */}
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div className="inline-flex rounded-lg border border-zinc-800 bg-zinc-950 p-0.5 text-xs">
            <button
              type="button"
              onClick={() => {
                setPersonalScope(false);
                setOauthFlow(null);
                setImportingProvider(null);
              }}
              className={`inline-flex items-center gap-1.5 rounded-md px-2.5 py-1 font-medium transition ${
                !personalScope
                  ? "bg-zinc-800 text-amber-300"
                  : "text-zinc-400 hover:text-zinc-200"
              }`}
            >
              <Users className="h-3.5 w-3.5" />
              Shared Team Accounts
            </button>
            {hasPersistedUser && (
              <button
                type="button"
                onClick={() => {
                  setPersonalScope(true);
                  setOauthFlow(null);
                  setImportingProvider(null);
                }}
                className={`inline-flex items-center gap-1.5 rounded-md px-2.5 py-1 font-medium transition ${
                  personalScope
                    ? "bg-zinc-800 text-amber-300"
                    : "text-zinc-400 hover:text-zinc-200"
                }`}
              >
                <User className="h-3.5 w-3.5" />
                My Personal Accounts
              </button>
            )}
          </div>
          <span className="text-[11px] text-zinc-500">
            {personalScope
              ? "Used automatically by your jobs (overrides shared accounts)"
              : canManageSystem
                ? "Available to all jobs by default"
                : "Read-only — switch to Personal to connect your own"}
          </span>
        </div>

        {/* Optional container image override for Admin CLI login in Docker/Podman/K8s */}
        {isContainerized && canManageSystem && (
          <label className="block space-y-1">
            <span className="text-[11px] text-zinc-500">
              CLI Login Container Image Override (optional — defaults to configured runner agent image)
            </span>
            <input
              type="text"
              value={customCliImage}
              onChange={(e) => setCustomCliImage(e.target.value)}
              placeholder="e.g. my-registry/burl-agent-with-clis:latest"
              className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 font-mono text-xs text-zinc-100 focus:border-amber-500/70 focus:outline-none"
            />
          </label>
        )}

        {msg && (
          <p className="flex items-center gap-1.5 rounded-md border border-emerald-900/60 bg-emerald-950/30 px-2.5 py-2 text-xs text-emerald-300">
            <CheckCircle2 className="h-3.5 w-3.5 shrink-0" />
            {msg}
          </p>
        )}
        {err && (
          <p className="flex items-center gap-1.5 rounded-md border border-rose-900/60 bg-rose-950/30 px-2.5 py-2 text-xs text-rose-300">
            <AlertCircle className="h-3.5 w-3.5 shrink-0" />
            {err}
          </p>
        )}
      </section>

      {/* Active Web OAuth Guided Panel */}
      {oauthFlow && (
        <section className="rounded-xl border border-amber-500/40 bg-amber-950/20 p-4 space-y-3">
          <div className="flex items-start justify-between gap-2">
            <div>
              <h4 className="text-xs font-semibold text-amber-200">
                Sign In to {oauthFlow.provider.toUpperCase()} ({oauthFlow.scope})
              </h4>
              <p className="mt-0.5 text-xs text-zinc-300">{oauthFlow.instructions}</p>
            </div>
            <button
              type="button"
              onClick={() => setOauthFlow(null)}
              className="rounded p-1 text-zinc-400 hover:bg-zinc-800 hover:text-zinc-100"
              title="Cancel sign-in"
            >
              <X className="h-3.5 w-3.5" />
            </button>
          </div>

          {oauthFlow.kind === "device_code" && (
            <div className="space-y-3">
              <div className="flex flex-wrap items-center gap-2">
                {oauthFlow.user_code && (
                  <button
                    type="button"
                    onClick={() => {
                      void navigator.clipboard.writeText(oauthFlow.user_code ?? "");
                      setCopiedDeviceCode(true);
                      window.setTimeout(() => setCopiedDeviceCode(false), 1800);
                    }}
                    className="inline-flex items-center gap-2 rounded-lg border border-amber-500/50 bg-zinc-950 px-3 py-2 font-mono text-base font-bold tracking-wider text-amber-300 hover:bg-zinc-900"
                    title="Click to copy code"
                  >
                    {oauthFlow.user_code}
                    {copiedDeviceCode ? (
                      <Check className="h-4 w-4 text-emerald-400" />
                    ) : (
                      <ClipboardCopy className="h-4 w-4 text-zinc-400" />
                    )}
                  </button>
                )}
                {oauthFlow.verification_uri && (
                  <a
                    href={oauthFlow.verification_uri}
                    target="_blank"
                    rel="noopener noreferrer"
                    className="inline-flex items-center gap-1.5 rounded-lg bg-amber-500 px-3 py-2 text-xs font-semibold text-zinc-950 hover:bg-amber-400"
                  >
                    Open Verification Page
                    <ExternalLink className="h-3.5 w-3.5" />
                  </a>
                )}
              </div>
              <div className="flex items-center gap-2 text-xs text-zinc-400">
                <Loader2 className="h-3.5 w-3.5 animate-spin text-amber-400" />
                Waiting for you to approve sign-in in your browser…
              </div>
            </div>
          )}

          {oauthFlow.kind === "pkce_code_paste" && (
            <form onSubmit={handleCompletePkce} className="space-y-3">
              {oauthFlow.authorize_url && (
                <a
                  href={oauthFlow.authorize_url}
                  target="_blank"
                  rel="noopener noreferrer"
                  className="inline-flex items-center gap-1.5 rounded-lg bg-amber-500 px-3 py-2 text-xs font-semibold text-zinc-950 hover:bg-amber-400"
                >
                  Open Anthropic Sign-In Page
                  <ExternalLink className="h-3.5 w-3.5" />
                </a>
              )}
              <div className="flex flex-col gap-2 sm:flex-row">
                <input
                  type="text"
                  required
                  value={pkceCode}
                  onChange={(e) => setPkceCode(e.target.value)}
                  placeholder="Paste code#state or full callback URL here…"
                  className="flex-1 rounded-md border border-zinc-700 bg-zinc-950 px-2.5 py-1.5 font-mono text-xs text-zinc-100 focus:border-amber-500/70 focus:outline-none"
                />
                <button
                  type="submit"
                  disabled={completingPkce || !pkceCode.trim()}
                  className="inline-flex items-center justify-center gap-1.5 rounded-lg bg-emerald-600 px-3 py-1.5 text-xs font-semibold text-white hover:bg-emerald-500 disabled:opacity-50"
                >
                  {completingPkce ? (
                    <Loader2 className="h-3.5 w-3.5 animate-spin" />
                  ) : (
                    <Check className="h-3.5 w-3.5" />
                  )}
                  Complete Sign-In
                </button>
              </div>
            </form>
          )}
        </section>
      )}

      {/* Provider Account Cards */}
      <section className="space-y-2.5">
        {(data?.accounts ?? []).map((acc) => {
          const isImporting = importingProvider === acc.provider;
          const isBusy = busyProvider === acc.provider;
          const isStartingOauth = startingOauthFor === acc.provider;

          return (
            <div
              key={acc.id}
              className="rounded-xl border border-zinc-800 bg-zinc-950/70 p-3.5 space-y-2.5"
            >
              <div className="flex items-start justify-between gap-2">
                <div className="min-w-0 space-y-1">
                  <div className="flex flex-wrap items-center gap-1.5">
                    <span className="text-xs font-semibold text-zinc-100">{acc.display_name}</span>
                    {acc.connected ? (
                      <span
                        className={`inline-flex items-center gap-1 rounded-full px-2 py-0.5 text-[10px] font-medium ${
                          acc.expired
                            ? "bg-amber-950/80 text-amber-300"
                            : "bg-emerald-950/80 text-emerald-300"
                        }`}
                      >
                        <ShieldCheck className="h-2.5 w-2.5" />
                        {acc.expired ? "Token Expired" : "Connected"}
                      </span>
                    ) : (
                      <span className="rounded-full bg-zinc-800 px-2 py-0.5 text-[10px] font-medium text-zinc-400">
                        Not connected
                      </span>
                    )}
                    {acc.subscription_type && acc.connected && (
                      <span className="rounded bg-zinc-800 px-1.5 py-0.5 text-[10px] text-amber-300">
                        {acc.subscription_type}
                      </span>
                    )}
                    {acc.auth_method && acc.connected && (
                      <span className="rounded bg-zinc-900 px-1.5 py-0.5 font-mono text-[10px] text-zinc-400">
                        {formatMethodLabel(acc.auth_method)}
                      </span>
                    )}
                  </div>
                  <p className="text-[11px] text-zinc-400">{acc.description}</p>
                  <div className="flex flex-wrap items-center gap-1.5 pt-0.5">
                    {acc.cli_clients.map((cli) => (
                      <span
                        key={cli}
                        className="rounded border border-zinc-800 bg-zinc-900 px-1.5 py-0.5 font-mono text-[10px] text-zinc-300"
                      >
                        {cli}
                      </span>
                    ))}
                    {acc.account_label && (
                      <span className="font-mono text-[10px] text-emerald-300/90">
                        · {acc.account_label}
                      </span>
                    )}
                  </div>
                  {acc.connected && (acc.storage_paths.length > 0 || acc.has_env_token) && (
                    <div className="flex flex-wrap items-center gap-1.5 pt-0.5 font-mono text-[10px] text-zinc-500">
                      {acc.storage_paths.map((p) => (
                        <span key={p} className="rounded bg-zinc-900/90 px-1.5 py-0.5 text-zinc-400">
                          {p}
                        </span>
                      ))}
                      {acc.has_env_token && (
                        <span className="rounded bg-zinc-900/90 px-1.5 py-0.5 text-emerald-400/90">
                          env token stored
                        </span>
                      )}
                    </div>
                  )}
                </div>
              </div>

              {/* Action buttons */}
              {canEditCurrentScope && (
                <div className="flex flex-wrap items-center gap-1.5 pt-0.5">
                  {acc.supports_web_oauth && (
                    <button
                      type="button"
                      disabled={isStartingOauth || isBusy}
                      onClick={() => void handleStartWebOAuth(acc)}
                      className="inline-flex items-center gap-1 rounded-md bg-amber-500 px-2.5 py-1 text-[11px] font-semibold text-zinc-950 hover:bg-amber-400 disabled:opacity-50"
                    >
                      {isStartingOauth ? (
                        <Loader2 className="h-3 w-3 animate-spin" />
                      ) : (
                        <LogIn className="h-3 w-3" />
                      )}
                      {acc.connected ? "Re-Login (Web)" : "Sign In (Web)"}
                    </button>
                  )}

                  <button
                    type="button"
                    disabled={isBusy}
                    onClick={() =>
                      setCliSession({
                        provider: acc.provider,
                        displayName: acc.display_name,
                        command: acc.cli_login_command,
                        personal: personalScope,
                        image: customCliImage.trim() || undefined,
                      })
                    }
                    className={`inline-flex items-center gap-1 rounded-md border px-2.5 py-1 text-[11px] font-medium transition disabled:opacity-50 ${
                      !acc.supports_web_oauth
                        ? "border-amber-500/50 bg-amber-500/15 text-amber-200 hover:bg-amber-500/25"
                        : "border-zinc-700 bg-zinc-800 text-zinc-200 hover:bg-zinc-700"
                    }`}
                    title={`Runs \`${acc.cli_login_command}\` in an interactive terminal backed by shared storage`}
                  >
                    <TerminalIcon className="h-3 w-3 text-amber-400" />
                    CLI Login
                    {!acc.cli_available && !isContainerized && (
                      <span className="text-[9px] text-zinc-400">(CLI not on PATH)</span>
                    )}
                  </button>

                  <button
                    type="button"
                    disabled={isBusy}
                    onClick={() => openImportPanel(acc)}
                    className="inline-flex items-center gap-1 rounded-md border border-zinc-700 bg-zinc-900 px-2.5 py-1 text-[11px] font-medium text-zinc-300 hover:bg-zinc-800 hover:text-zinc-100 disabled:opacity-50"
                  >
                    <KeyRound className="h-3 w-3 text-zinc-400" />
                    {acc.supports_token_paste ? "Token / JSON" : "Import JSON"}
                  </button>

                  <button
                    type="button"
                    disabled={isBusy}
                    onClick={() => void handleSync(acc.provider)}
                    className="inline-flex items-center gap-1 rounded-md border border-zinc-800 bg-zinc-950 px-2 py-1 text-[11px] text-zinc-400 hover:border-zinc-700 hover:text-zinc-200 disabled:opacity-50"
                    title="Sync credential files from shared storage disk"
                  >
                    <RefreshCw className={`h-3 w-3 ${isBusy ? "animate-spin" : ""}`} />
                    Sync
                  </button>

                  {acc.connected && (
                    <button
                      type="button"
                      disabled={isBusy}
                      onClick={() => void handleDisconnect(acc)}
                      className="ml-auto inline-flex items-center gap-1 rounded-md border border-rose-900/60 bg-rose-950/30 px-2 py-1 text-[11px] font-medium text-rose-300 hover:bg-rose-950/60 disabled:opacity-50"
                    >
                      <LogOut className="h-3 w-3" />
                      Sign Out
                    </button>
                  )}
                </div>
              )}

              {/* Inline Import Token / Credentials JSON Form */}
              {isImporting && canEditCurrentScope && (
                <form
                  onSubmit={(e) => void handleSaveImport(e, acc.provider)}
                  className="mt-2 rounded-lg border border-zinc-800 bg-zinc-900/70 p-3 space-y-2.5"
                >
                  <div className="flex items-center justify-between">
                    <div className="inline-flex rounded-md border border-zinc-800 bg-zinc-950 p-0.5 text-[11px]">
                      {acc.supports_token_paste && (
                        <button
                          type="button"
                          onClick={() => setImportMode("token")}
                          className={`rounded px-2 py-0.5 font-medium ${
                            importMode === "token"
                              ? "bg-zinc-800 text-amber-300"
                              : "text-zinc-400 hover:text-zinc-200"
                          }`}
                        >
                          OAuth Token
                        </button>
                      )}
                      <button
                        type="button"
                        onClick={() => setImportMode("json")}
                        className={`rounded px-2 py-0.5 font-medium ${
                          importMode === "json"
                            ? "bg-zinc-800 text-amber-300"
                            : "text-zinc-400 hover:text-zinc-200"
                        }`}
                      >
                        Credentials JSON
                      </button>
                    </div>
                    <button
                      type="button"
                      onClick={() => setImportingProvider(null)}
                      className="text-zinc-400 hover:text-zinc-200"
                    >
                      <X className="h-3.5 w-3.5" />
                    </button>
                  </div>

                  {importMode === "token" ? (
                    <label className="block space-y-1">
                      <span className="text-[11px] text-zinc-400">
                        {acc.token_hint ?? "Paste OAuth subscription token"}
                      </span>
                      <input
                        type="password"
                        required
                        autoComplete="off"
                        spellCheck={false}
                        value={importToken}
                        onChange={(e) => setImportToken(e.target.value)}
                        placeholder="sk-ant-oat01-... or ghu_..."
                        className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 font-mono text-xs text-zinc-100 focus:border-amber-500/70 focus:outline-none"
                      />
                    </label>
                  ) : (
                    <div className="space-y-1.5">
                      <div className="flex items-center justify-between gap-2">
                        <span className="text-[11px] text-zinc-400">{acc.json_import_hint}</span>
                        <label className="inline-flex cursor-pointer items-center gap-1 rounded border border-zinc-700 bg-zinc-800 px-2 py-0.5 text-[10px] font-medium text-zinc-200 hover:bg-zinc-700">
                          <Upload className="h-3 w-3" />
                          Load File
                          <input
                            type="file"
                            accept=".json,application/json"
                            onChange={handleJsonFileUpload}
                            className="hidden"
                          />
                        </label>
                      </div>
                      <textarea
                        rows={4}
                        required
                        spellCheck={false}
                        value={importJson}
                        onChange={(e) => setImportJson(e.target.value)}
                        placeholder='{ ... }'
                        className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 font-mono text-[11px] text-zinc-100 focus:border-amber-500/70 focus:outline-none"
                      />
                    </div>
                  )}

                  <label className="block space-y-1">
                    <span className="text-[11px] text-zinc-400">Account Label (optional)</span>
                    <input
                      type="text"
                      value={importLabel}
                      onChange={(e) => setImportLabel(e.target.value)}
                      placeholder="e.g. team@company.com or Claude Max"
                      className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 text-xs text-zinc-100 focus:border-amber-500/70 focus:outline-none"
                    />
                  </label>

                  <div className="flex items-center gap-2">
                    <button
                      type="submit"
                      disabled={savingImport}
                      className="inline-flex items-center gap-1.5 rounded-md bg-amber-500 px-3 py-1.5 text-xs font-semibold text-zinc-950 hover:bg-amber-400 disabled:opacity-50"
                    >
                      {savingImport ? (
                        <Loader2 className="h-3.5 w-3.5 animate-spin" />
                      ) : (
                        <ShieldCheck className="h-3.5 w-3.5" />
                      )}
                      Save Encrypted &amp; Sync to Shared Storage
                    </button>
                  </div>
                </form>
              )}
            </div>
          );
        })}
      </section>

      {cliSession && (
        <CliLoginTerminalModal
          session={cliSession}
          onClose={() => setCliSession(null)}
          onSynced={() => {
            void loadAccounts();
            onConfigChanged?.();
          }}
        />
      )}
    </div>
  );
}
