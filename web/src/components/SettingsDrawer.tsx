import { useState } from "react";
import {
  Bell,
  Bookmark,
  CheckCircle2,
  LayoutGrid,
  Play,
  RotateCcw,
  Settings,
  Trash2,
  X,
} from "lucide-react";
import { api } from "../api";
import type { ServerInfo } from "../types";
import { DEFAULT_TEMPLATES, type JobTemplate } from "../utils/templates";
import { BurlLockup } from "./BurlBrand";

interface Props {
  open: boolean;
  serverInfo: ServerInfo | null;
  templates: JobTemplate[];
  onClose: () => void;
  onResetLayout: () => void;
  onDeleteTemplate: (id: string) => void;
  onResetTemplates: () => void;
  onLaunchTemplate: (tpl: JobTemplate) => void;
}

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
  serverInfo,
  templates,
  onClose,
  onResetLayout,
  onDeleteTemplate,
  onResetTemplates,
  onLaunchTemplate,
}: Props) {
  const [testingNotify, setTestingNotify] = useState(false);
  const [notifyMsg, setNotifyMsg] = useState<string | null>(null);
  const [notifyErr, setNotifyErr] = useState<string | null>(null);
  const [layoutResetDone, setLayoutResetDone] = useState(false);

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

  const handleResetLayout = () => {
    onResetLayout();
    setLayoutResetDone(true);
    window.setTimeout(() => setLayoutResetDone(false), 1800);
  };

  return (
    <div
      className="fixed inset-0 z-50 flex justify-end bg-black/60 backdrop-blur-xs"
      onClick={onClose}
    >
      <div
        className="flex h-full w-full max-w-md flex-col border-l border-zinc-800 bg-zinc-900 shadow-2xl"
        onClick={(e) => e.stopPropagation()}
      >
        {/* Header */}
        <div className="flex items-center justify-between border-b border-zinc-800 px-5 py-4">
          <div className="flex items-center gap-2">
            <Settings className="h-4 w-4 text-amber-400" />
            <h2 className="text-sm font-semibold text-zinc-100">Settings & Templates</h2>
          </div>
          <button
            type="button"
            onClick={onClose}
            className="rounded-lg p-1.5 text-zinc-400 hover:bg-zinc-800 hover:text-zinc-100"
          >
            <X className="h-4 w-4" />
          </button>
        </div>

        {/* Body */}
        <div className="flex-1 overflow-y-auto p-5 space-y-6">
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
                <div className="flex justify-between">
                  <span className="text-zinc-500">Store</span>
                  <span className="text-zinc-200">
                    {serverInfo.store}
                    {serverInfo.schema_version != null ? ` (v${serverInfo.schema_version})` : ""}
                  </span>
                </div>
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
                  <span className="text-zinc-500">Default Turn Budget</span>
                  <span className="text-zinc-200">
                    {serverInfo.default_max_turns ? `${serverInfo.default_max_turns} turns` : "none"}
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
                  <span className="text-zinc-500">API Rate Limit</span>
                  <span className="text-zinc-200">
                    {serverInfo.rate_limit_rps && serverInfo.rate_limit_rps > 0
                      ? `${serverInfo.rate_limit_rps} req/s`
                      : "disabled"}
                  </span>
                </div>
                <div className="flex justify-between">
                  <span className="text-zinc-500">Secret Redaction</span>
                  <span className="text-emerald-400">active</span>
                </div>
              </div>
            </section>
          )}

          {/* Outbound Notifications Test */}
          <section className="space-y-2.5">
            <div className="flex items-center justify-between">
              <h3 className="text-[11px] font-semibold uppercase tracking-wider text-zinc-400">
                Outbound Notifications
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
              Send a test ping to your configured Webhook (`BURL_WEBHOOK_URL`) or Slack
              (`BURL_SLACK_WEBHOOK_URL`) channel.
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
                No templates saved. Click “Save as Template” inside the New Job modal to save your
                favorite prompts.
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
                    <p className="line-clamp-2 font-mono text-[11px] text-zinc-400">{tpl.prompt}</p>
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
