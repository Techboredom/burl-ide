import { useState, type FormEvent } from "react";
import { CheckCircle2, Play, ShieldAlert, Sparkles, X, XCircle } from "lucide-react";
import type { AgentKind, AgentPresetInfo, CreateJobRequest } from "../types";

interface Props {
  open: boolean;
  agents: AgentPresetInfo[];
  defaultRepoPath: string;
  onClose: () => void;
  onSubmit: (req: CreateJobRequest) => Promise<void>;
}

export function NewJobModal({ open, agents, defaultRepoPath, onClose, onSubmit }: Props) {
  const defaultAgent: AgentKind =
    agents.find((a) => a.available && a.kind !== "custom-shell")?.kind ?? "custom-shell";

  const [agent, setAgent] = useState<AgentKind>(defaultAgent);
  const [title, setTitle] = useState("");
  const [prompt, setPrompt] = useState("");
  const [repoPath, setRepoPath] = useState(defaultRepoPath);
  const [baseBranch, setBaseBranch] = useState("");
  const [model, setModel] = useState("");
  const [commandOverride, setCommandOverride] = useState("");
  const [requireApproval, setRequireApproval] = useState(false);
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState<string | null>(null);

  if (!open) return null;

  const selectedPreset = agents.find((a) => a.kind === agent);
  const supportsHitl = agent === "native" || agent === "acp";

  const handleSubmit = async (e: FormEvent) => {
    e.preventDefault();
    setError(null);
    if (!prompt.trim() && !commandOverride.trim()) {
      setError("Please enter a prompt or command.");
      return;
    }

    setSubmitting(true);
    try {
      await onSubmit({
        title: title.trim() || undefined,
        prompt: prompt.trim(),
        agent,
        repo_path: repoPath.trim() || undefined,
        base_branch: baseBranch.trim() || undefined,
        model: model.trim() || undefined,
        command_override: commandOverride.trim() || undefined,
        require_approval: supportsHitl ? requireApproval : false,
      });
      setTitle("");
      setPrompt("");
      setCommandOverride("");
      setRequireApproval(false);
      onClose();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to create job");
    } finally {
      setSubmitting(false);
    }
  };

  const fillStreamingDemo = () => {
    setAgent("custom-shell");
    setTitle("Structured Agent Timeline Demo");
    setPrompt(
      `echo '{"type":"system","subtype":"init","message":"Starting simulated structured agent run"}'\n` +
        `sleep 1\n` +
        `echo '{"type":"assistant","message":{"content":[{"type":"thinking","thinking":"First I should inspect the repository structure and run a quick check on Cargo.toml."},{"type":"text","text":"### Inspecting Workspace\\nLet me check the project layout before summarizing findings."},{"type":"tool_use","id":"call_1","name":"list_dir","input":{"path":"."}}]}}'\n` +
        `sleep 1\n` +
        `echo '{"type":"tool_result","call_id":"call_1","tool":"list_dir","output":"Cargo.toml\\ncrates/\\nweb/\\nplan.md","is_error":false}'\n` +
        `sleep 1\n` +
        `echo '{"type":"result","result":"## Summary\\n- Verified **Rust workspace** (\`crates/\`)\\n- Verified **React + Vite** frontend (\`web/\`)\\n\\n\`\`\`bash\\ncargo test --workspace\\n\`\`\`","num_turns":2,"total_cost_usd":0.012,"usage":{"input_tokens":2450,"output_tokens":380}}'`
    );
  };

  const overrideLabel =
    agent === "custom-shell"
      ? "Command Override"
      : agent === "acp"
        ? "ACP Command Override"
        : "Binary Path Override";

  const modelPlaceholder =
    agent === "native" ? "anthropic/... or openai/... or ollama/..." : "default";

  return (
    <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/70 p-4 backdrop-blur-sm">
      <div className="flex max-h-[92vh] w-full max-w-2xl flex-col overflow-hidden rounded-xl border border-zinc-800 bg-zinc-900 shadow-2xl">
        {/* Header */}
        <div className="flex items-center justify-between border-b border-zinc-800 px-5 py-4">
          <div>
            <h2 className="text-base font-semibold text-zinc-100">Launch Agentic Job</h2>
            <p className="text-xs text-zinc-400">
              Runs in an isolated workspace with persistent reconnectable streaming, Web IDE & HITL controls.
            </p>
          </div>
          <button
            type="button"
            onClick={onClose}
            className="rounded-lg p-1.5 text-zinc-400 hover:bg-zinc-800 hover:text-zinc-100"
          >
            <X className="h-4 w-4" />
          </button>
        </div>

        {/* Form */}
        <form onSubmit={handleSubmit} className="overflow-y-auto px-5 py-4 space-y-4">
          {/* Agent Preset Grid */}
          <div>
            <div className="mb-2 flex items-center justify-between">
              <label className="text-xs font-medium uppercase tracking-wider text-zinc-400">
                Agent Runtime
              </label>
              <button
                type="button"
                onClick={fillStreamingDemo}
                className="inline-flex items-center gap-1 text-xs font-medium text-amber-400 hover:text-amber-300"
              >
                <Sparkles className="h-3.5 w-3.5" />
                Fill structured timeline demo
              </button>
            </div>
            <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
              {agents.map((preset) => {
                const selected = preset.kind === agent;
                return (
                  <button
                    key={preset.kind}
                    type="button"
                    onClick={() => setAgent(preset.kind)}
                    className={`flex flex-col items-start rounded-lg border p-3 text-left transition ${
                      selected
                        ? "border-amber-500/80 bg-amber-500/10"
                        : "border-zinc-800 bg-zinc-950/60 hover:border-zinc-700"
                    }`}
                  >
                    <div className="flex w-full items-center justify-between gap-2">
                      <span className="text-sm font-medium text-zinc-100">
                        {preset.display_name}
                      </span>
                      {preset.available ? (
                        <span className="inline-flex items-center gap-1 text-[11px] text-emerald-400">
                          <CheckCircle2 className="h-3 w-3" />
                          Ready
                        </span>
                      ) : (
                        <span className="inline-flex items-center gap-1 text-[11px] text-zinc-500">
                          <XCircle className="h-3 w-3" />
                          {preset.kind === "native" ? "Set API key" : "Not on PATH"}
                        </span>
                      )}
                    </div>
                    <p className="mt-1 line-clamp-2 text-xs text-zinc-400">{preset.description}</p>
                    {preset.resolved_binary && (
                      <span className="mt-1.5 max-w-full truncate font-mono text-[10px] text-zinc-500">
                        {preset.resolved_binary}
                      </span>
                    )}
                  </button>
                );
              })}
            </div>
          </div>

          {/* Title & Repo */}
          <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
            <div>
              <label className="mb-1 block text-xs font-medium text-zinc-400">
                Job Title <span className="text-zinc-600">(optional)</span>
              </label>
              <input
                type="text"
                value={title}
                onChange={(e) => setTitle(e.target.value)}
                placeholder="e.g. Refactor auth middleware"
                className="w-full rounded-lg border border-zinc-800 bg-zinc-950 px-3 py-2 text-sm text-zinc-100 placeholder-zinc-600 focus:border-amber-500/70 focus:outline-none"
              />
            </div>
            <div>
              <label className="mb-1 block text-xs font-medium text-zinc-400">
                Repository / Directory Path
              </label>
              <input
                type="text"
                value={repoPath}
                onChange={(e) => setRepoPath(e.target.value)}
                placeholder={defaultRepoPath}
                className="w-full rounded-lg border border-zinc-800 bg-zinc-950 px-3 py-2 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-amber-500/70 focus:outline-none"
              />
            </div>
          </div>

          {/* Branch & Model / Binary Override */}
          <div className="grid grid-cols-1 gap-3 sm:grid-cols-3">
            <div>
              <label className="mb-1 block text-xs font-medium text-zinc-400">
                Base Branch <span className="text-zinc-600">(default HEAD)</span>
              </label>
              <input
                type="text"
                value={baseBranch}
                onChange={(e) => setBaseBranch(e.target.value)}
                placeholder="main"
                className="w-full rounded-lg border border-zinc-800 bg-zinc-950 px-3 py-1.5 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-amber-500/70 focus:outline-none"
              />
            </div>
            {selectedPreset?.supports_model && (
              <div>
                <label className="mb-1 block text-xs font-medium text-zinc-400">
                  Model <span className="text-zinc-600">(optional)</span>
                </label>
                <input
                  type="text"
                  value={model}
                  onChange={(e) => setModel(e.target.value)}
                  placeholder={modelPlaceholder}
                  className="w-full rounded-lg border border-zinc-800 bg-zinc-950 px-3 py-1.5 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-amber-500/70 focus:outline-none"
                />
              </div>
            )}
            {agent !== "native" && (
              <div className={selectedPreset?.supports_model ? "" : "sm:col-span-2"}>
                <label className="mb-1 block text-xs font-medium text-zinc-400">
                  {overrideLabel}
                </label>
                <input
                  type="text"
                  value={commandOverride}
                  onChange={(e) => setCommandOverride(e.target.value)}
                  placeholder={
                    selectedPreset?.resolved_binary ?? selectedPreset?.default_binary ?? ""
                  }
                  className="w-full rounded-lg border border-zinc-800 bg-zinc-950 px-3 py-1.5 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-amber-500/70 focus:outline-none"
                />
              </div>
            )}
          </div>

          {/* Human-in-the-Loop Approval Gate */}
          {supportsHitl && (
            <label className="flex cursor-pointer items-start gap-3 rounded-lg border border-zinc-800 bg-zinc-950/70 p-3 hover:border-zinc-700">
              <input
                type="checkbox"
                checked={requireApproval}
                onChange={(e) => setRequireApproval(e.target.checked)}
                className="mt-0.5 h-4 w-4 rounded border-zinc-700 bg-zinc-900 accent-amber-500"
              />
              <div className="min-w-0 flex-1">
                <div className="flex items-center gap-1.5 text-xs font-medium text-zinc-200">
                  <ShieldAlert className="h-3.5 w-3.5 text-amber-400" />
                  Require human approval before file edits & shell commands
                </div>
                <p className="mt-0.5 text-[11px] text-zinc-400">
                  Pauses the agent before mutating workspace files or running commands until you
                  approve or deny in the live dashboard.
                </p>
              </div>
            </label>
          )}

          {/* Prompt / Script */}
          <div>
            <label className="mb-1 block text-xs font-medium text-zinc-400">
              {agent === "custom-shell" ? "Shell Script / Command" : "Task Prompt"}
            </label>
            <textarea
              rows={6}
              value={prompt}
              onChange={(e) => setPrompt(e.target.value)}
              placeholder={
                agent === "custom-shell"
                  ? "cargo test --workspace"
                  : "Describe the long-running coding task for the agent…"
              }
              className="w-full rounded-lg border border-zinc-800 bg-zinc-950 px-3 py-2 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-amber-500/70 focus:outline-none"
            />
          </div>

          {error && (
            <div className="rounded-lg border border-rose-800/80 bg-rose-950/50 px-3 py-2 text-xs text-rose-200">
              {error}
            </div>
          )}

          {/* Footer */}
          <div className="flex items-center justify-end gap-2 border-t border-zinc-800 pt-3">
            <button
              type="button"
              onClick={onClose}
              className="rounded-lg border border-zinc-700 px-3.5 py-2 text-xs font-medium text-zinc-300 hover:bg-zinc-800"
            >
              Cancel
            </button>
            <button
              type="submit"
              disabled={submitting}
              className="inline-flex items-center gap-1.5 rounded-lg bg-amber-500 px-4 py-2 text-xs font-semibold text-zinc-950 hover:bg-amber-400 disabled:opacity-50"
            >
              <Play className="h-3.5 w-3.5 fill-current" />
              {submitting ? "Launching…" : "Start Job"}
            </button>
          </div>
        </form>
      </div>
    </div>
  );
}
