import { useState, type FormEvent } from "react";
import { CheckCircle2, GitMerge, Loader2, X } from "lucide-react";
import { api } from "../api";
import type { ApplyJobToProjectResponse, Job, ProjectSummary } from "../types";

interface Props {
  open: boolean;
  project: ProjectSummary | null;
  job: Job | null;
  onClose: () => void;
  onApplied: (res: ApplyJobToProjectResponse) => void;
}

export function ApplyToProjectModal({ open, project, job, onClose, onApplied }: Props) {
  const [targetBranch, setTargetBranch] = useState(project?.default_branch ?? "");
  const [commitMessage, setCommitMessage] = useState("");
  const [squash, setSquash] = useState(false);
  const [commitUncommitted, setCommitUncommitted] = useState(true);
  const [markTaskDone, setMarkTaskDone] = useState(Boolean(job?.task_id));
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState<string | null>(null);

  if (!open || !project || !job) return null;

  const handleSubmit = async (e: FormEvent) => {
    e.preventDefault();
    setSubmitting(true);
    setError(null);
    try {
      const res = await api.applyJobToProject(project.id, job.id, {
        target_branch: targetBranch.trim() || undefined,
        commit_message: commitMessage.trim() || undefined,
        squash,
        commit_uncommitted: commitUncommitted,
        mark_task_done: Boolean(job.task_id) && markTaskDone,
      });
      onApplied(res);
      onClose();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to apply job changes to project");
    } finally {
      setSubmitting(false);
    }
  };

  return (
    <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/70 p-4 backdrop-blur-sm">
      <div
        role="dialog"
        aria-modal="true"
        aria-label="Apply Job to Project"
        className="w-full max-w-lg overflow-hidden rounded-xl border border-zinc-800 bg-zinc-900 shadow-2xl"
      >
        <div className="flex items-center justify-between border-b border-zinc-800 px-5 py-3.5">
          <div className="flex items-center gap-2.5">
            <div className="flex h-8 w-8 items-center justify-center rounded-lg bg-emerald-500/15 text-emerald-400">
              <GitMerge className="h-4 w-4" />
            </div>
            <div>
              <h2 className="text-sm font-semibold text-zinc-100">Apply Job Changes to Project</h2>
              <p className="text-[11px] text-zinc-400">
                Merge <span className="font-mono text-zinc-300">{job.worktree_branch ?? job.id.slice(0, 8)}</span> into{" "}
                <strong className="text-zinc-200">{project.name}</strong>
              </p>
            </div>
          </div>
          <button
            type="button"
            onClick={onClose}
            className="rounded-lg p-1 text-zinc-400 hover:bg-zinc-800 hover:text-zinc-100"
          >
            <X className="h-4 w-4" />
          </button>
        </div>

        <form onSubmit={(e) => void handleSubmit(e)} className="space-y-3.5 p-5">
          <div>
            <label className="mb-1 block text-xs font-medium text-zinc-300">
              Target Project Branch
            </label>
            <input
              type="text"
              value={targetBranch}
              onChange={(e) => setTargetBranch(e.target.value)}
              placeholder={project.default_branch ?? "current project branch (e.g. main)"}
              className="w-full rounded-lg border border-zinc-800 bg-zinc-950 px-3 py-1.5 font-mono text-xs text-zinc-100 placeholder-zinc-500 focus:border-amber-500/70 focus:outline-none"
            />
          </div>

          <div>
            <label className="mb-1 block text-xs font-medium text-zinc-300">
              Merge Commit Message <span className="text-zinc-500">(optional)</span>
            </label>
            <input
              type="text"
              value={commitMessage}
              onChange={(e) => setCommitMessage(e.target.value)}
              placeholder={`Apply job '${job.title}'`}
              className="w-full rounded-lg border border-zinc-800 bg-zinc-950 px-3 py-1.5 text-xs text-zinc-100 placeholder-zinc-500 focus:border-amber-500/70 focus:outline-none"
            />
          </div>

          <div className="space-y-2 rounded-lg border border-zinc-800/80 bg-zinc-950/60 p-3 text-xs">
            <label className="flex items-center gap-2 text-zinc-200 cursor-pointer">
              <input
                type="checkbox"
                checked={commitUncommitted}
                onChange={(e) => setCommitUncommitted(e.target.checked)}
                className="rounded border-zinc-700 bg-zinc-900 text-amber-500 focus:ring-amber-500"
              />
              <span>Auto-commit any uncommitted agent edits in the job workspace first</span>
            </label>
            <label className="flex items-center gap-2 text-zinc-200 cursor-pointer">
              <input
                type="checkbox"
                checked={squash}
                onChange={(e) => setSquash(e.target.checked)}
                className="rounded border-zinc-700 bg-zinc-900 text-amber-500 focus:ring-amber-500"
              />
              <span>Squash all job commits into a single commit on the project branch</span>
            </label>
            {job.task_id && (
              <label className="flex items-center gap-2 text-emerald-300 cursor-pointer">
                <input
                  type="checkbox"
                  checked={markTaskDone}
                  onChange={(e) => setMarkTaskDone(e.target.checked)}
                  className="rounded border-zinc-700 bg-zinc-900 text-emerald-500 focus:ring-emerald-500"
                />
                <span className="inline-flex items-center gap-1">
                  <CheckCircle2 className="h-3.5 w-3.5" />
                  Mark linked task as Done after applying
                </span>
              </label>
            )}
          </div>

          {error && (
            <div className="rounded-lg border border-rose-500/40 bg-rose-950/40 px-3 py-2 text-xs text-rose-200">
              {error}
            </div>
          )}

          <div className="flex items-center justify-end gap-2 pt-1">
            <button
              type="button"
              onClick={onClose}
              disabled={submitting}
              className="rounded-lg border border-zinc-700 px-3.5 py-1.5 text-xs font-medium text-zinc-300 hover:bg-zinc-800 disabled:opacity-50"
            >
              Cancel
            </button>
            <button
              type="submit"
              disabled={submitting}
              className="inline-flex items-center gap-1.5 rounded-lg bg-emerald-500 px-4 py-1.5 text-xs font-semibold text-zinc-950 hover:bg-emerald-400 disabled:opacity-50"
            >
              {submitting ? (
                <Loader2 className="h-3.5 w-3.5 animate-spin" />
              ) : (
                <GitMerge className="h-3.5 w-3.5" />
              )}
              {submitting ? "Applying…" : "Apply to Project"}
            </button>
          </div>
        </form>
      </div>
    </div>
  );
}
