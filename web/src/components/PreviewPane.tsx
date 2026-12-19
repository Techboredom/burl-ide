import { useCallback, useEffect, useMemo, useRef, useState, type FormEvent } from "react";
import {
  AlertCircle,
  ExternalLink,
  Globe,
  Monitor,
  Radar,
  RefreshCw,
  Shield,
  ShieldCheck,
  Smartphone,
  Tablet,
} from "lucide-react";
import { api, buildPreviewUrl } from "../api";
import type { DetectedPort, PreviewIsolationMode } from "../types";

interface Props {
  jobId: string;
  previewEnabled?: boolean;
  previewIsolationMode?: PreviewIsolationMode;
}

type ViewportPreset = "desktop" | "tablet" | "mobile";

const COMMON_DEV_PORTS = [3000, 5173, 4173, 8000, 8080];

/**
 * Resolves `rawPath` within a ticketed isolated preview URL (`ticketUrl`) while preserving
 * both the isolated origin/prefix (`/preview/<id>/<port>/` or `/`) and `?burl_ticket=...`,
 * and preventing `..` path traversal outside the job's preview root.
 */
function buildIsolatedPreviewUrl(ticketUrl: string, rawPath: string): string {
  try {
    const parsed = new URL(ticketUrl);
    const ticket = parsed.searchParams.get("burl_ticket");
    const rootPath = parsed.pathname.endsWith("/") ? parsed.pathname : `${parsed.pathname}/`;
    const base = new URL(rootPath, parsed.origin);

    const trimmed = rawPath.trim();
    const rel = !trimmed || trimmed === "/" ? "" : trimmed.replace(/^\/+/, "");
    let target = base;
    if (rel) {
      const candidate = new URL(rel, base);
      if (candidate.origin === base.origin && candidate.pathname.startsWith(rootPath)) {
        target = candidate;
      }
    }
    if (ticket) {
      target.searchParams.set("burl_ticket", ticket);
    }
    return target.toString();
  } catch {
    return ticketUrl;
  }
}

function sourceBadge(source: string): { label: string; className: string } {
  switch (source) {
    case "job_process":
      return {
        label: "job",
        className: "border-emerald-500/40 bg-emerald-500/15 text-emerald-300",
      };
    case "terminal_pty":
      return {
        label: "pty",
        className: "border-sky-500/40 bg-sky-500/15 text-sky-300",
      };
    case "pod":
      return {
        label: "pod",
        className: "border-violet-500/40 bg-violet-500/15 text-violet-300",
      };
    default:
      return {
        label: "local",
        className: "border-zinc-700 bg-zinc-800/80 text-zinc-400",
      };
  }
}

export function PreviewPane({
  jobId,
  previewEnabled: initialEnabled = true,
  previewIsolationMode: initialIsolationMode = "sandboxed",
}: Props) {
  const [ports, setPorts] = useState<DetectedPort[]>([]);
  const [previewEnabled, setPreviewEnabled] = useState(initialEnabled);
  const [isolationMode, setIsolationMode] = useState<PreviewIsolationMode>(initialIsolationMode);
  const [runnerName, setRunnerName] = useState<string>("local");
  const [scanning, setScanning] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const [selectedPort, setSelectedPort] = useState<number | null>(null);
  const [manualPortInput, setManualPortInput] = useState("");
  const [pathInput, setPathInput] = useState("/");
  const [activePath, setActivePath] = useState("/");
  const [viewport, setViewport] = useState<ViewportPreset>("desktop");
  const [reloadNonce, setReloadNonce] = useState(0);
  const [iframeLoading, setIframeLoading] = useState(false);
  const [isolatedUrl, setIsolatedUrl] = useState<string | null>(null);
  const [openingNewTab, setOpeningNewTab] = useState(false);

  const selectedPortRef = useRef<number | null>(null);
  selectedPortRef.current = selectedPort;
  const scanRequestIdRef = useRef(0);
  const ticketRequestIdRef = useRef(0);

  useEffect(() => {
    setIsolationMode(initialIsolationMode);
  }, [initialIsolationMode]);

  const isIsolatedOrigin = isolationMode === "domain" || isolationMode === "port";

  const scanPorts = useCallback(
    async (autoPick = false) => {
      const reqId = ++scanRequestIdRef.current;
      setScanning(true);
      setError(null);
      try {
        const res = await api.listJobPorts(jobId);
        if (reqId !== scanRequestIdRef.current) return;
        setPorts(res.ports);
        setPreviewEnabled(res.preview_enabled);
        if (res.isolation_mode) {
          setIsolationMode(res.isolation_mode);
        }
        setRunnerName(res.runner);

        if (autoPick && selectedPortRef.current === null && res.ports.length > 0) {
          // Prefer a port owned directly by this job, its PTY, or its K8s Pod
          const preferred =
            res.ports.find(
              (p) =>
                p.source === "job_process" || p.source === "terminal_pty" || p.source === "pod"
            ) ?? null;
          if (preferred) {
            setSelectedPort(preferred.port);
            setManualPortInput(String(preferred.port));
            setIframeLoading(true);
          }
        }
      } catch (err) {
        if (reqId !== scanRequestIdRef.current) return;
        setError(err instanceof Error ? err.message : "Failed to scan listening ports");
      } finally {
        if (reqId === scanRequestIdRef.current) {
          setScanning(false);
        }
      }
    },
    [jobId]
  );

  useEffect(() => {
    setSelectedPort(null);
    setManualPortInput("");
    setPathInput("/");
    setActivePath("/");
    setReloadNonce(0);
    setIsolatedUrl(null);
    void scanPorts(true);
  }, [jobId, scanPorts]);

  // Periodically poll for newly started dev servers while no port is selected yet
  useEffect(() => {
    if (selectedPort !== null || !previewEnabled) return;
    const timer = window.setInterval(() => {
      void scanPorts(true);
    }, 8000);
    return () => window.clearInterval(timer);
  }, [selectedPort, previewEnabled, scanPorts]);

  // Mint a single-use isolated preview ticket whenever a port/path/reload changes in isolated mode
  useEffect(() => {
    if (!previewEnabled || selectedPort === null || !isIsolatedOrigin) {
      setIsolatedUrl(null);
      return;
    }
    const reqId = ++ticketRequestIdRef.current;
    setIframeLoading(true);
    setError(null);
    api
      .createPreviewTicket(jobId, selectedPort)
      .then((res) => {
        if (reqId !== ticketRequestIdRef.current) return;
        setIsolationMode(res.mode);
        if (res.mode === "domain" || res.mode === "port") {
          setIsolatedUrl(buildIsolatedPreviewUrl(res.url, activePath));
        } else {
          setIsolatedUrl(null);
        }
      })
      .catch((err) => {
        if (reqId !== ticketRequestIdRef.current) return;
        setIsolatedUrl(null);
        setIframeLoading(false);
        setError(err instanceof Error ? err.message : "Failed to mint isolated preview ticket");
      });
  }, [jobId, selectedPort, activePath, reloadNonce, previewEnabled, isIsolatedOrigin]);

  const choosePort = (port: number) => {
    if (!Number.isInteger(port) || port < 1 || port > 65535) {
      setError("Port must be a valid TCP port between 1 and 65535");
      return;
    }
    setError(null);
    setSelectedPort(port);
    setManualPortInput(String(port));
    setIframeLoading(true);
    setReloadNonce((n) => n + 1);
  };

  const handleManualPortSubmit = (e: FormEvent) => {
    e.preventDefault();
    const parsed = parseInt(manualPortInput.trim(), 10);
    if (Number.isNaN(parsed)) {
      setError("Enter a numeric TCP port (e.g. 5173 or 3000)");
      return;
    }
    choosePort(parsed);
  };

  const handleNavigate = (e: FormEvent) => {
    e.preventDefault();
    if (selectedPort === null) return;
    const next = pathInput.trim() || "/";
    const normalized = next.startsWith("/") ? next : `/${next}`;
    setPathInput(normalized);
    setActivePath(normalized);
    setIframeLoading(true);
    setReloadNonce((n) => n + 1);
  };

  const handleReload = () => {
    if (selectedPort === null) return;
    setIframeLoading(true);
    setReloadNonce((n) => n + 1);
  };

  const handleOpenIsolatedNewTab = async () => {
    if (selectedPort === null || !isIsolatedOrigin || openingNewTab) return;
    setOpeningNewTab(true);
    setError(null);
    try {
      const res = await api.createPreviewTicket(jobId, selectedPort);
      if (res.mode === "domain" || res.mode === "port") {
        const target = buildIsolatedPreviewUrl(res.url, activePath);
        window.open(target, "_blank", "noopener,noreferrer");
      }
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to open preview in new tab");
    } finally {
      setOpeningNewTab(false);
    }
  };

  const previewUrl = useMemo(() => {
    if (selectedPort === null) return null;
    if (isIsolatedOrigin) return isolatedUrl;
    return buildPreviewUrl(jobId, selectedPort, activePath);
  }, [jobId, selectedPort, activePath, isIsolatedOrigin, isolatedUrl]);

  // Security (C-01 Hybrid):
  // - Dedicated isolated origin (`--preview-domain` / `--preview-port`): safe to grant
  //   `allow-same-origin` inside the preview origin because it cannot access Burl's cookies or API.
  // - Same-origin fallback (`sandboxed`): OMIT `allow-same-origin` and `allow-popups` so previewed
  //   code executes in an opaque origin and can never read/call `/api/v1/*` with Burl credentials.
  const iframeSandbox = isIsolatedOrigin
    ? "allow-scripts allow-forms allow-popups allow-modals allow-downloads allow-same-origin"
    : "allow-scripts allow-forms allow-modals allow-downloads";

  if (!previewEnabled) {
    return (
      <div className="flex flex-1 flex-col items-center justify-center p-8 text-center text-zinc-400 bg-zinc-950">
        <Globe className="mb-2.5 h-8 w-8 text-zinc-600" />
        <p className="text-sm font-medium text-zinc-200">Live App Preview is disabled</p>
        <p className="mt-1 max-w-md text-xs text-zinc-500">
          This Burl server was started with <code className="font-mono text-zinc-300">--disable-preview</code>.
          Remove that flag to enable the authenticated per-job reverse proxy.
        </p>
      </div>
    );
  }

  return (
    <div className="flex min-h-0 flex-1 flex-col bg-zinc-950">
      {/* Top Preview Toolbar */}
      <div className="flex flex-wrap items-center justify-between gap-2 border-b border-zinc-800/80 bg-zinc-900/55 px-3 py-2">
        {/* Port Picker & Manual Entry */}
        <div className="flex flex-wrap items-center gap-1.5">
          <button
            type="button"
            onClick={() => void scanPorts(false)}
            disabled={scanning}
            className="inline-flex items-center gap-1.5 rounded-md border border-zinc-800 bg-zinc-950/80 px-2.5 py-1 text-[11px] font-medium text-zinc-300 hover:border-zinc-700 hover:text-zinc-100 disabled:opacity-50"
            title="Scan listening TCP ports for this job"
          >
            <Radar className={`h-3.5 w-3.5 text-amber-400 ${scanning ? "animate-spin" : ""}`} />
            Scan
          </button>

          {ports.length > 0 && (
            <select
              value={selectedPort ?? ""}
              onChange={(e) => {
                const v = parseInt(e.target.value, 10);
                if (!Number.isNaN(v)) choosePort(v);
              }}
              className="rounded-md border border-zinc-800 bg-zinc-950 px-2 py-1 font-mono text-[11.5px] text-zinc-200 focus:border-amber-500/60 focus:outline-none"
              aria-label="Detected listening ports"
            >
              <option value="" disabled>
                Detected ports ({ports.length})
              </option>
              {ports.map((p) => (
                <option key={p.port} value={p.port}>
                  :{p.port}
                  {p.process ? ` (${p.process})` : ""} [{sourceBadge(p.source).label}]
                </option>
              ))}
            </select>
          )}

          <form onSubmit={handleManualPortSubmit} className="flex items-center gap-1">
            <input
              type="text"
              inputMode="numeric"
              value={manualPortInput}
              onChange={(e) => setManualPortInput(e.target.value.replace(/[^0-9]/g, ""))}
              placeholder="Port (e.g. 5173)"
              className="w-28 rounded-md border border-zinc-800 bg-zinc-950 px-2 py-1 font-mono text-[11.5px] text-zinc-100 placeholder-zinc-500 focus:border-amber-500/60 focus:outline-none"
            />
            <button
              type="submit"
              disabled={!manualPortInput.trim()}
              className="rounded-md bg-amber-500 px-2.5 py-1 text-[11px] font-semibold text-zinc-950 hover:bg-amber-400 disabled:opacity-40"
            >
              Open
            </button>
          </form>
        </div>

        {/* URL Path Bar */}
        <form onSubmit={handleNavigate} className="flex min-w-[200px] flex-1 items-center gap-1.5">
          <div className="flex min-w-0 flex-1 items-center rounded-md border border-zinc-800 bg-zinc-950/90 px-2 py-1 focus-within:border-amber-500/60">
            <span className="shrink-0 font-mono text-[11px] text-zinc-500">
              {selectedPort ? `:${selectedPort}` : "preview"}
            </span>
            <input
              type="text"
              value={pathInput}
              onChange={(e) => setPathInput(e.target.value)}
              disabled={selectedPort === null}
              placeholder="/"
              className="min-w-0 flex-1 bg-transparent pl-1 font-mono text-[11.5px] text-zinc-100 placeholder-zinc-600 focus:outline-none disabled:opacity-50"
            />
          </div>
          <button
            type="button"
            onClick={handleReload}
            disabled={selectedPort === null}
            className="rounded-md border border-zinc-800 bg-zinc-950/80 p-1.5 text-zinc-400 hover:border-zinc-700 hover:text-zinc-100 disabled:opacity-40"
            title="Reload preview"
          >
            <RefreshCw className={`h-3.5 w-3.5 ${iframeLoading ? "animate-spin text-amber-400" : ""}`} />
          </button>

          {/* Origin Isolation Indicator & Safe New Tab */}
          {isIsolatedOrigin ? (
            <>
              <span
                className="hidden sm:inline-flex items-center gap-1 rounded-md border border-emerald-500/35 bg-emerald-500/10 px-2 py-1 text-[10.5px] font-medium text-emerald-300"
                title={
                  isolationMode === "domain"
                    ? "Origin-isolated via dedicated wildcard preview domain"
                    : "Origin-isolated via dedicated preview port"
                }
              >
                <ShieldCheck className="h-3 w-3" />
                Isolated
              </span>
              {selectedPort !== null && (
                <button
                  type="button"
                  onClick={() => void handleOpenIsolatedNewTab()}
                  disabled={openingNewTab}
                  className="inline-flex items-center gap-1 rounded-md border border-zinc-800 bg-zinc-950/80 px-2 py-1 text-[11px] font-medium text-zinc-300 hover:border-zinc-700 hover:text-amber-300 disabled:opacity-50"
                  title="Open origin-isolated preview in a new browser tab"
                >
                  <ExternalLink className="h-3.5 w-3.5" />
                  <span className="hidden xl:inline">New Tab</span>
                </button>
              )}
            </>
          ) : (
            <span
              className="inline-flex items-center gap-1 rounded-md border border-amber-500/35 bg-amber-500/10 px-2 py-1 text-[10.5px] font-medium text-amber-300"
              title="Opaque-origin sandbox active (same-origin New Tab disabled for security). Configure --preview-domain or --preview-port to enable full origin-isolated previews and New Tab."
            >
              <Shield className="h-3 w-3" />
              Sandboxed
            </span>
          )}
        </form>

        {/* Responsive Viewport Toggles */}
        <div className="inline-flex rounded-md border border-zinc-800 bg-zinc-950 p-0.5 text-[11px]">
          {(
            [
              ["desktop", "Desktop", Monitor],
              ["tablet", "Tablet (768px)", Tablet],
              ["mobile", "Mobile (390px)", Smartphone],
            ] as const
          ).map(([mode, title, Icon]) => (
            <button
              key={mode}
              type="button"
              onClick={() => setViewport(mode)}
              className={`inline-flex items-center gap-1 rounded px-2 py-1 transition ${
                viewport === mode
                  ? "bg-zinc-800 text-amber-300"
                  : "text-zinc-500 hover:text-zinc-200"
              }`}
              title={title}
            >
              <Icon className="h-3.5 w-3.5" />
            </button>
          ))}
        </div>
      </div>

      {/* Detected Port Quick-Chips Bar */}
      {ports.length > 0 && (
        <div className="flex items-center gap-1.5 overflow-x-auto border-b border-zinc-800/70 bg-zinc-900/30 px-3 py-1.5">
          <span className="shrink-0 text-[10.5px] font-medium uppercase tracking-wider text-zinc-500">
            Listening:
          </span>
          {ports.map((p) => {
            const badge = sourceBadge(p.source);
            const active = selectedPort === p.port;
            return (
              <button
                key={p.port}
                type="button"
                onClick={() => choosePort(p.port)}
                className={`inline-flex shrink-0 items-center gap-1.5 rounded-md border px-2 py-0.5 font-mono text-[11px] transition ${
                  active
                    ? "border-amber-500/70 bg-amber-500/15 text-amber-200"
                    : "border-zinc-800 bg-zinc-950/70 text-zinc-300 hover:border-zinc-700 hover:text-zinc-100"
                }`}
              >
                <span>:{p.port}</span>
                {p.process && <span className="text-zinc-400">{p.process}</span>}
                <span className={`rounded border px-1 py-0 text-[9.5px] ${badge.className}`}>
                  {badge.label}
                </span>
              </button>
            );
          })}
        </div>
      )}

      {error && (
        <div className="flex items-center gap-2 border-b border-rose-900/60 bg-rose-950/40 px-3 py-1.5 text-xs text-rose-200">
          <AlertCircle className="h-3.5 w-3.5 shrink-0" />
          <span>{error}</span>
        </div>
      )}

      {/* Preview Viewport Area */}
      <div className="flex min-h-0 flex-1 items-center justify-center overflow-auto bg-zinc-950">
        {selectedPort === null ? (
          <div className="flex max-w-md flex-col items-center justify-center p-8 text-center">
            <div className="mb-3 flex h-11 w-11 items-center justify-center rounded-xl border border-zinc-800 bg-zinc-900/80 text-amber-400">
              <Globe className="h-5 w-5" />
            </div>
            <h3 className="text-sm font-semibold text-zinc-100">Live App Preview</h3>
            <p className="mt-1.5 text-xs leading-relaxed text-zinc-400">
              Inspect web apps, APIs, and dev servers running inside this job&apos;s{" "}
              {runnerName === "k8s-pod"
                ? "Kubernetes Pod"
                : runnerName === "container"
                  ? "isolated container"
                  : runnerName === "docker"
                    ? "Docker container"
                    : runnerName === "podman"
                      ? "Podman container"
                      : "local worktree or Terminal"}{" "}
              over an authenticated HTTP &amp; WebSocket (HMR) proxy.
            </p>
            {!isIsolatedOrigin && (
              <p className="mt-2 rounded-md border border-zinc-800 bg-zinc-900/60 px-2.5 py-1.5 text-[11px] text-zinc-400">
                Running in opaque-origin sandbox mode. Start Burl with{" "}
                <code className="font-mono text-zinc-300">--preview-domain</code> or{" "}
                <code className="font-mono text-zinc-300">--preview-port</code> for dedicated-origin
                previews &amp; New Tab support.
              </p>
            )}
            <div className="mt-4 flex flex-wrap items-center justify-center gap-1.5">
              <span className="w-full text-[10.5px] uppercase tracking-wider text-zinc-500">
                Quick-connect common ports
              </span>
              {COMMON_DEV_PORTS.map((port) => (
                <button
                  key={port}
                  type="button"
                  onClick={() => choosePort(port)}
                  className="rounded-md border border-zinc-800 bg-zinc-900/80 px-2.5 py-1 font-mono text-xs text-zinc-300 hover:border-amber-500/60 hover:text-amber-200"
                >
                  :{port}
                </button>
              ))}
            </div>
          </div>
        ) : previewUrl === null ? (
          <div className="flex items-center gap-2 text-xs text-zinc-400">
            <RefreshCw className="h-3.5 w-3.5 animate-spin text-amber-400" />
            Preparing isolated preview session…
          </div>
        ) : viewport === "desktop" ? (
          <iframe
            key={`${jobId}-${selectedPort}-${activePath}-${reloadNonce}-${isolationMode}`}
            src={previewUrl}
            title={`Live preview on port ${selectedPort}`}
            onLoad={() => setIframeLoading(false)}
            sandbox={iframeSandbox}
            referrerPolicy="no-referrer"
            className="h-full w-full border-0 bg-white"
          />
        ) : (
          <div className="flex flex-col items-center py-4 px-3">
            <div className="mb-2 flex items-center gap-2 font-mono text-[11px] text-zinc-400">
              <span>{viewport === "tablet" ? "Tablet · 768 × 1024" : "Mobile · 390 × 844"}</span>
              <span className="text-zinc-600">·</span>
              <span>
                :{selectedPort}
                {activePath}
              </span>
            </div>
            <div
              className="overflow-hidden rounded-2xl border-4 border-zinc-800 bg-white shadow-2xl"
              style={{
                width: viewport === "tablet" ? 768 : 390,
                height: viewport === "tablet" ? 1024 : 844,
                maxWidth: "100%",
              }}
            >
              <iframe
                key={`${jobId}-${selectedPort}-${activePath}-${reloadNonce}-${isolationMode}`}
                src={previewUrl}
                title={`Live preview on port ${selectedPort}`}
                onLoad={() => setIframeLoading(false)}
                sandbox={iframeSandbox}
                referrerPolicy="no-referrer"
                className="h-full w-full border-0 bg-white"
              />
            </div>
          </div>
        )}
      </div>
    </div>
  );
}
