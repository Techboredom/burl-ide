import { useCallback, useEffect, useState } from "react";
import {
  BellRing,
  CheckCircle2,
  Download,
  Loader2,
  Send,
  Smartphone,
  Trash2,
} from "lucide-react";
import { api } from "../api";
import {
  canPromptInstall,
  detectDeviceLabel,
  getActivePushSubscription,
  isStandalonePwa,
  isWebPushSupported,
  onInstallAvailabilityChange,
  promptPwaInstall,
  subscribeBrowserWebPush,
  unsubscribeBrowserWebPush,
} from "../pwa";
import type { PushSubscriptionPublic } from "../types";

export function WebPushAndPwaSection() {
  const [standalone, setStandalone] = useState(isStandalonePwa);
  const [installable, setInstallable] = useState(canPromptInstall);
  const [installing, setInstalling] = useState(false);

  const pushSupported = isWebPushSupported();
  const [vapidKey, setVapidKey] = useState<string>("");
  const [subs, setSubs] = useState<PushSubscriptionPublic[]>([]);
  const [currentEndpoint, setCurrentEndpoint] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const [busy, setBusy] = useState(false);
  const [testing, setTesting] = useState(false);
  const [statusMsg, setStatusMsg] = useState<string | null>(null);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);

  const [notifyApproval, setNotifyApproval] = useState(true);
  const [notifyFailed, setNotifyFailed] = useState(true);
  const [notifyCompleted, setNotifyCompleted] = useState(true);

  useEffect(() => {
    setStandalone(isStandalonePwa());
    setInstallable(canPromptInstall());
    return onInstallAvailabilityChange(() => {
      setStandalone(isStandalonePwa());
      setInstallable(canPromptInstall());
    });
  }, []);

  const refresh = useCallback(async () => {
    setLoading(true);
    try {
      const [res, browserSub] = await Promise.all([
        api.listMyPushSubscriptions(),
        getActivePushSubscription(),
      ]);
      setVapidKey(res.vapid_public_key);
      setSubs(res.subscriptions);
      setCurrentEndpoint(browserSub?.endpoint ?? null);
      const matched = browserSub
        ? res.subscriptions.find((s) => s.endpoint === browserSub.endpoint)
        : null;
      if (matched) {
        setNotifyApproval(matched.notify_approval);
        setNotifyFailed(matched.notify_failed);
        setNotifyCompleted(matched.notify_completed);
      }
      setErrorMsg(null);
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : "Failed to load Web Push settings");
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    void refresh();
  }, [refresh]);

  const currentServerSub = currentEndpoint
    ? subs.find((s) => s.endpoint === currentEndpoint) ?? null
    : null;

  const handleInstallPwa = async () => {
    setInstalling(true);
    try {
      const outcome = await promptPwaInstall();
      if (outcome === "accepted") {
        setStatusMsg("Burl app installation started.");
      }
    } finally {
      setInstalling(false);
      setInstallable(canPromptInstall());
      setStandalone(isStandalonePwa());
    }
  };

  const handleEnableOrUpdatePush = async () => {
    if (!vapidKey) return;
    setBusy(true);
    setStatusMsg(null);
    setErrorMsg(null);
    try {
      const browserKeys = await subscribeBrowserWebPush(vapidKey);
      const saved = await api.upsertMyPushSubscription({
        endpoint: browserKeys.endpoint,
        keys: {
          p256dh: browserKeys.p256dh,
          auth: browserKeys.auth,
        },
        device_label: detectDeviceLabel(),
        notify_approval: notifyApproval,
        notify_failed: notifyFailed,
        notify_completed: notifyCompleted,
      });
      setCurrentEndpoint(browserKeys.endpoint);
      setSubs((prev) => [saved, ...prev.filter((s) => s.id !== saved.id)]);
      setStatusMsg("Web Push enabled for this device.");
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : "Failed to subscribe for Web Push");
    } finally {
      setBusy(false);
    }
  };

  const handleDisableThisDevice = async () => {
    setBusy(true);
    setStatusMsg(null);
    setErrorMsg(null);
    try {
      const endpoint = await unsubscribeBrowserWebPush();
      const target = subs.find((s) => s.endpoint === (endpoint ?? currentEndpoint));
      if (target) {
        await api.deleteMyPushSubscription(target.id);
        setSubs((prev) => prev.filter((s) => s.id !== target.id));
      }
      setCurrentEndpoint(null);
      setStatusMsg("Web Push disabled for this device.");
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : "Failed to disable Web Push");
    } finally {
      setBusy(false);
    }
  };

  const handleDeleteSub = async (id: string, endpoint: string) => {
    setBusy(true);
    setErrorMsg(null);
    try {
      if (endpoint === currentEndpoint) {
        await unsubscribeBrowserWebPush();
        setCurrentEndpoint(null);
      }
      await api.deleteMyPushSubscription(id);
      setSubs((prev) => prev.filter((s) => s.id !== id));
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : "Failed to remove device subscription");
    } finally {
      setBusy(false);
    }
  };

  const handleSendTestPush = async () => {
    setTesting(true);
    setStatusMsg(null);
    setErrorMsg(null);
    try {
      const res = await api.testMyPushSubscriptions();
      if (res.sent > 0) {
        setStatusMsg(
          `Test push sent to ${res.sent} device${res.sent === 1 ? "" : "s"}${
            res.pruned > 0 ? ` (${res.pruned} expired pruned)` : ""
          }.`
        );
      } else {
        setErrorMsg(
          res.errors?.[0] ?? "No devices received the test push (check HTTPS & browser permissions)."
        );
      }
      if (res.pruned > 0) {
        void refresh();
      }
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : "Failed to send test Web Push");
    } finally {
      setTesting(false);
    }
  };

  return (
    <>
      {/* Phase 20A: Installable PWA */}
      <section className="space-y-2.5">
        <div className="flex items-center justify-between">
          <h3 className="flex items-center gap-1.5 text-[11px] font-semibold uppercase tracking-wider text-zinc-400">
            <Smartphone className="h-3.5 w-3.5 text-amber-400" />
            Installable Mobile &amp; Desktop App (PWA)
          </h3>
          <span
            className={`rounded-full px-2 py-0.5 text-[10px] font-medium ${
              standalone
                ? "bg-emerald-950/80 text-emerald-300"
                : installable
                ? "bg-amber-950/80 text-amber-300"
                : "bg-zinc-800 text-zinc-400"
            }`}
          >
            {standalone ? "Installed" : installable ? "Ready to install" : "Browser mode"}
          </span>
        </div>
        <p className="text-xs text-zinc-400">
          Install Burl as a standalone Progressive Web App for full-screen mobile/tablet access and
          lock-screen approval alerts. On iOS Safari, tap{" "}
          <span className="font-medium text-zinc-300">Share → Add to Home Screen</span>.
        </p>
        {installable && !standalone && (
          <button
            type="button"
            disabled={installing}
            onClick={() => void handleInstallPwa()}
            className="inline-flex items-center gap-1.5 rounded-lg bg-amber-500 px-3 py-1.5 text-xs font-semibold text-zinc-950 hover:bg-amber-400 disabled:opacity-50"
          >
            {installing ? (
              <Loader2 className="h-3.5 w-3.5 animate-spin" />
            ) : (
              <Download className="h-3.5 w-3.5" />
            )}
            Install Burl App
          </button>
        )}
      </section>

      {/* Phase 20B: Native VAPID Web Push Subscriptions */}
      <section className="space-y-2.5">
        <div className="flex items-center justify-between">
          <h3 className="flex items-center gap-1.5 text-[11px] font-semibold uppercase tracking-wider text-zinc-400">
            <BellRing className="h-3.5 w-3.5 text-amber-400" />
            Mobile &amp; Background Web Push (VAPID)
          </h3>
          <span
            className={`rounded-full px-2 py-0.5 text-[10px] font-medium ${
              currentServerSub
                ? "bg-emerald-950/80 text-emerald-300"
                : !pushSupported
                ? "bg-zinc-800 text-zinc-500"
                : "bg-zinc-800 text-zinc-400"
            }`}
          >
            {!pushSupported
              ? "Unsupported"
              : currentServerSub
              ? "Subscribed"
              : `${subs.length} device${subs.length === 1 ? "" : "s"}`}
          </span>
        </div>

        <p className="text-xs text-zinc-400">
          Receive encrypted RFC 8291 push alerts even when Burl is closed or your phone is locked.
          Tapping an Approval Gate alert deep-links straight to the pending approval card.
        </p>

        {/* Per-event preferences */}
        <div className="flex flex-wrap gap-3 pt-0.5 text-xs text-zinc-300">
          <label className="inline-flex cursor-pointer items-center gap-1.5">
            <input
              type="checkbox"
              checked={notifyApproval}
              onChange={(e) => setNotifyApproval(e.target.checked)}
              className="rounded border-zinc-700 bg-zinc-950 text-amber-500"
            />
            Approval Gates
          </label>
          <label className="inline-flex cursor-pointer items-center gap-1.5">
            <input
              type="checkbox"
              checked={notifyFailed}
              onChange={(e) => setNotifyFailed(e.target.checked)}
              className="rounded border-zinc-700 bg-zinc-950 text-amber-500"
            />
            Job Failed
          </label>
          <label className="inline-flex cursor-pointer items-center gap-1.5">
            <input
              type="checkbox"
              checked={notifyCompleted}
              onChange={(e) => setNotifyCompleted(e.target.checked)}
              className="rounded border-zinc-700 bg-zinc-950 text-amber-500"
            />
            Job Completed
          </label>
        </div>

        <div className="flex flex-wrap items-center gap-2">
          <button
            type="button"
            disabled={!pushSupported || busy || loading || !vapidKey}
            onClick={() => void handleEnableOrUpdatePush()}
            className="inline-flex items-center gap-1.5 rounded-lg border border-amber-500/40 bg-amber-500/15 px-3 py-1.5 text-xs font-medium text-amber-200 hover:bg-amber-500/25 disabled:opacity-40"
          >
            {busy ? (
              <Loader2 className="h-3.5 w-3.5 animate-spin" />
            ) : (
              <BellRing className="h-3.5 w-3.5 text-amber-400" />
            )}
            {currentServerSub ? "Save Preferences" : "Enable Web Push on This Device"}
          </button>

          {currentServerSub && (
            <button
              type="button"
              disabled={busy}
              onClick={() => void handleDisableThisDevice()}
              className="rounded-lg border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 text-xs text-zinc-400 hover:border-rose-500/40 hover:text-rose-300"
            >
              Unsubscribe Device
            </button>
          )}

          {subs.length > 0 && (
            <button
              type="button"
              disabled={testing}
              onClick={() => void handleSendTestPush()}
              className="inline-flex items-center gap-1.5 rounded-lg border border-zinc-700 bg-zinc-800 px-2.5 py-1.5 text-xs text-zinc-200 hover:bg-zinc-700 disabled:opacity-40"
            >
              {testing ? (
                <Loader2 className="h-3.5 w-3.5 animate-spin" />
              ) : (
                <Send className="h-3.5 w-3.5 text-amber-400" />
              )}
              Send Test Push
            </button>
          )}
        </div>

        {statusMsg && (
          <p className="flex items-center gap-1.5 text-xs text-emerald-400">
            <CheckCircle2 className="h-3.5 w-3.5 shrink-0" />
            {statusMsg}
          </p>
        )}
        {errorMsg && <p className="text-xs text-rose-400">{errorMsg}</p>}

        {/* Registered Devices List */}
        {subs.length > 0 && (
          <div className="space-y-1.5 pt-1">
            <div className="text-[10px] font-semibold uppercase tracking-wider text-zinc-500">
              Registered Devices ({subs.length})
            </div>
            {subs.map((sub) => {
              const isCurrent = sub.endpoint === currentEndpoint;
              return (
                <div
                  key={sub.id}
                  className="flex items-center justify-between gap-2 rounded-lg border border-zinc-800/80 bg-zinc-950/70 px-2.5 py-2 text-xs"
                >
                  <div className="min-w-0">
                    <div className="flex items-center gap-1.5">
                      <span className="truncate font-medium text-zinc-200">
                        {sub.device_label ?? sub.endpoint_host}
                      </span>
                      {isCurrent && (
                        <span className="rounded bg-emerald-500/15 px-1.5 py-0.5 text-[10px] font-medium text-emerald-300">
                          This device
                        </span>
                      )}
                    </div>
                    <div className="mt-0.5 truncate font-mono text-[10px] text-zinc-500">
                      {sub.endpoint_host} ·{" "}
                      {[
                        sub.notify_approval && "approvals",
                        sub.notify_failed && "failures",
                        sub.notify_completed && "completions",
                      ]
                        .filter(Boolean)
                        .join(", ") || "muted"}
                    </div>
                  </div>
                  <button
                    type="button"
                    disabled={busy}
                    onClick={() => void handleDeleteSub(sub.id, sub.endpoint)}
                    className="rounded p-1 text-zinc-500 hover:bg-zinc-900 hover:text-rose-400"
                    title="Remove push subscription"
                  >
                    <Trash2 className="h-3.5 w-3.5" />
                  </button>
                </div>
              );
            })}
          </div>
        )}
      </section>
    </>
  );
}
