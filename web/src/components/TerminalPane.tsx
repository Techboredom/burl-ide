import { useEffect, useRef, useState } from "react";
import { Terminal } from "@xterm/xterm";
import { FitAddon } from "@xterm/addon-fit";
import "@xterm/xterm/css/xterm.css";
import { RefreshCw, Terminal as TerminalIcon } from "lucide-react";
import { buildWsUrl } from "../api";

interface Props {
  jobId: string;
  runner?: string;
}

export function TerminalPane({ jobId, runner }: Props) {
  const containerRef = useRef<HTMLDivElement | null>(null);
  const [connStatus, setConnStatus] = useState<"connecting" | "attached" | "disconnected">(
    "connecting"
  );
  const [reconnectNonce, setReconnectNonce] = useState(0);
  const isK8s = runner === "k8s-pod";
  const isContainer = runner === "container";
  const isDocker = runner === "docker";
  const isPodman = runner === "podman";

  const shellLabel = isK8s
    ? "Kubernetes Pod Exec Shell"
    : isContainer
      ? "Container Exec Shell"
      : isDocker
        ? "Docker Container Exec Shell"
        : isPodman
          ? "Podman Container Exec Shell"
          : "Workspace PTY Shell";

  const shellSubtitle = isK8s
    ? "(interactive pods/exec in container 'agent')"
    : isContainer
      ? "(interactive container exec; falls back to host worktree PTY when stopped)"
      : isDocker
        ? "(interactive docker exec; falls back to host worktree PTY when stopped)"
        : isPodman
          ? "(interactive podman exec; falls back to host worktree PTY when stopped)"
          : "(persistent & multi-client attachable)";

  const reconnectTitle = isK8s
    ? "Reconnect Pod exec session"
    : isContainer || isDocker || isPodman
      ? "Reconnect container exec / PTY session"
      : "Reconnect PTY session";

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

    const ws = new WebSocket(
      buildWsUrl(`/api/v1/jobs/${encodeURIComponent(jobId)}/terminal`, {
        cols: term.cols,
        rows: term.rows,
      })
    );

    ws.onopen = () => {
      if (closed) return;
      setConnStatus("attached");
      ws.send(JSON.stringify({ type: "resize", cols: term.cols, rows: term.rows }));
    };

    ws.onmessage = (ev) => {
      if (closed) return;
      try {
        const frame = JSON.parse(ev.data as string) as { type: string; data?: string };
        if (frame.type === "output" && typeof frame.data === "string") {
          term.write(frame.data);
        }
      } catch {
        // ignore malformed frames
      }
    };

    ws.onclose = () => {
      if (closed) return;
      setConnStatus("disconnected");
    };

    const dataDisposable = term.onData((data) => {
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
      dataDisposable.dispose();
      ws.close();
      term.dispose();
    };
  }, [jobId, reconnectNonce]);

  return (
    <div className="flex min-h-0 flex-1 flex-col bg-zinc-950">
      <div className="flex items-center justify-between border-b border-zinc-800/80 bg-zinc-900/50 px-3 py-1.5 text-xs">
        <div className="flex items-center gap-2 text-zinc-300">
          <TerminalIcon className="h-3.5 w-3.5 text-amber-400" />
          <span className="font-medium">{shellLabel}</span>
          <span className="text-[11px] text-zinc-500">{shellSubtitle}</span>
        </div>

        <div className="flex items-center gap-2">
          <span
            className={`inline-flex items-center gap-1.5 rounded-full border px-2 py-0.5 text-[11px] ${
              connStatus === "attached"
                ? "border-emerald-800/60 bg-emerald-950/60 text-emerald-300"
                : connStatus === "connecting"
                  ? "border-sky-800/60 bg-sky-950/60 text-sky-300"
                  : "border-rose-800/60 bg-rose-950/60 text-rose-300"
            }`}
          >
            <span
              className={`h-1.5 w-1.5 rounded-full ${
                connStatus === "attached"
                  ? "bg-emerald-400"
                  : connStatus === "connecting"
                    ? "animate-pulse bg-sky-400"
                    : "bg-rose-400"
              }`}
            />
            {connStatus === "attached"
              ? "Attached"
              : connStatus === "connecting"
                ? "Attaching…"
                : "Disconnected"}
          </span>

          <button
            type="button"
            onClick={() => setReconnectNonce((n) => n + 1)}
            className="rounded p-1 text-zinc-400 hover:bg-zinc-800 hover:text-zinc-100"
            title={reconnectTitle}
          >
            <RefreshCw className="h-3.5 w-3.5" />
          </button>
        </div>
      </div>

      <div ref={containerRef} className="min-h-0 flex-1 p-2" />
    </div>
  );
}
