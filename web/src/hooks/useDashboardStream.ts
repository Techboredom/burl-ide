import { useEffect, useRef, useState } from "react";
import { buildWsUrl } from "../api";
import type { DashboardMessage, Job } from "../types";

type ConnectionState = "connecting" | "connected" | "reconnecting";

export function useDashboardStream(enabled: boolean) {
  const [jobs, setJobs] = useState<Job[]>([]);
  const [connectionState, setConnectionState] = useState<ConnectionState>("connecting");
  const retryAttempt = useRef(0);

  useEffect(() => {
    if (!enabled) {
      setJobs([]);
      retryAttempt.current = 0;
      setConnectionState("connecting");
      return;
    }

    let cancelled = false;
    let ws: WebSocket | null = null;
    let timer: number | null = null;

    const connect = () => {
      if (cancelled) return;
      setConnectionState(retryAttempt.current === 0 ? "connecting" : "reconnecting");

      ws = new WebSocket(buildWsUrl("/api/v1/stream"));

      ws.onopen = () => {
        if (cancelled) return;
        retryAttempt.current = 0;
        setConnectionState("connected");
      };

      ws.onmessage = (ev) => {
        if (cancelled) return;
        try {
          const msg = JSON.parse(ev.data as string) as DashboardMessage;
          if (msg.kind === "snapshot") {
            setJobs(msg.jobs);
          } else if (msg.kind === "job_created") {
            setJobs((prev) => {
              const filtered = prev.filter((j) => j.id !== msg.job.id);
              return [msg.job, ...filtered];
            });
          } else if (msg.kind === "job_updated") {
            setJobs((prev) => {
              const exists = prev.some((j) => j.id === msg.job.id);
              if (!exists) return [msg.job, ...prev];
              return prev.map((j) => (j.id === msg.job.id ? msg.job : j));
            });
          } else if (msg.kind === "job_deleted") {
            setJobs((prev) => prev.filter((j) => j.id !== msg.job_id));
          }
        } catch {
          // ignore malformed frames
        }
      };

      ws.onclose = () => {
        if (cancelled) return;
        setConnectionState("reconnecting");
        retryAttempt.current += 1;
        const delayMs = Math.min(1000 * Math.pow(1.6, retryAttempt.current - 1), 10000);
        timer = window.setTimeout(connect, delayMs);
      };

      ws.onerror = () => {
        ws?.close();
      };
    };

    connect();

    return () => {
      cancelled = true;
      if (timer !== null) window.clearTimeout(timer);
      ws?.close();
    };
  }, [enabled]);

  return { jobs, connectionState };
}
