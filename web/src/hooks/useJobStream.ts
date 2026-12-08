import { useEffect, useRef, useState } from "react";
import { buildWsUrl } from "../api";
import type { JobEvent, JobStreamFrame, PresenceParticipant } from "../types";

export type StreamStatus = "idle" | "replaying" | "live" | "reconnecting";

const MAX_BUFFERED_EVENTS = 5000;

export function useJobStream(jobId: string | null, enabled: boolean) {
  const [events, setEvents] = useState<JobEvent[]>([]);
  const [status, setStatus] = useState<StreamStatus>("idle");
  const [lastSeq, setLastSeq] = useState<number>(0);
  const [participants, setParticipants] = useState<PresenceParticipant[]>([]);

  const lastSeqRef = useRef<number>(0);
  const retryRef = useRef<number>(0);

  useEffect(() => {
    setEvents([]);
    setLastSeq(0);
    setParticipants([]);
    lastSeqRef.current = 0;
    retryRef.current = 0;

    if (!jobId || !enabled) {
      setStatus("idle");
      return;
    }

    let cancelled = false;
    let ws: WebSocket | null = null;
    let timer: number | null = null;

    const connect = () => {
      if (cancelled) return;
      setStatus(retryRef.current === 0 ? "replaying" : "reconnecting");

      // Reconnect with `after_seq` for zero-gap resume across drops & refreshes
      const url = buildWsUrl(`/api/v1/jobs/${encodeURIComponent(jobId)}/stream`, {
        after_seq: lastSeqRef.current,
      });

      ws = new WebSocket(url);

      ws.onopen = () => {
        if (cancelled) return;
        retryRef.current = 0;
        setStatus("replaying");
      };

      ws.onmessage = (ev) => {
        if (cancelled) return;
        try {
          const frame = JSON.parse(ev.data as string) as JobStreamFrame;
          if (frame.type === "event") {
            const incoming = frame.event;
            if (incoming.seq <= lastSeqRef.current) return;
            lastSeqRef.current = incoming.seq;
            setLastSeq(incoming.seq);
            setEvents((prev) => {
              if (prev.length > 0 && prev[prev.length - 1].seq >= incoming.seq) {
                return prev;
              }
              const next = [...prev, incoming];
              return next.length > MAX_BUFFERED_EVENTS
                ? next.slice(next.length - MAX_BUFFERED_EVENTS)
                : next;
            });
          } else if (frame.type === "replay_complete") {
            if (frame.last_seq > lastSeqRef.current) {
              lastSeqRef.current = frame.last_seq;
              setLastSeq(frame.last_seq);
            }
            setStatus("live");
          } else if (frame.type === "presence") {
            setParticipants(frame.participants);
          }
        } catch {
          // ignore malformed frames
        }
      };

      ws.onclose = () => {
        if (cancelled) return;
        setStatus("reconnecting");
        retryRef.current += 1;
        const delayMs = Math.min(800 * Math.pow(1.6, retryRef.current - 1), 8000);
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
  }, [jobId, enabled]);

  return { events, status, lastSeq, participants };
}
