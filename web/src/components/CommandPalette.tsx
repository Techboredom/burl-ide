import { useEffect, useMemo, useRef, useState } from "react";
import { Command, FileCode2, Search, X } from "lucide-react";
import { api } from "../api";

export type PaletteMode = "files" | "commands";

export interface PaletteCommand {
  id: string;
  label: string;
  hint?: string;
  category: string;
  run: () => void;
}

interface Props {
  open: boolean;
  mode: PaletteMode;
  jobId: string | null;
  commands: PaletteCommand[];
  onModeChange: (mode: PaletteMode) => void;
  onSelectFile: (path: string) => void;
  onClose: () => void;
}

function fuzzyScore(text: string, query: string): number {
  const q = query.trim().toLowerCase();
  if (!q) return 1;
  const t = text.toLowerCase();
  const base = t.split("/").pop() ?? t;
  if (base === q) return 1000;
  if (base.startsWith(q)) return 600 - base.length;
  if (t.includes(q)) return 300 - t.indexOf(q);

  // Ordered character subsequence match
  let qi = 0;
  let score = 0;
  let streak = 0;
  for (let i = 0; i < t.length && qi < q.length; i++) {
    if (t[i] === q[qi]) {
      qi++;
      streak++;
      score += 5 + streak * 3;
    } else {
      streak = 0;
    }
  }
  return qi === q.length ? score : 0;
}

export function CommandPalette({
  open,
  mode,
  jobId,
  commands,
  onModeChange,
  onSelectFile,
  onClose,
}: Props) {
  const [query, setQuery] = useState("");
  const [files, setFiles] = useState<string[]>([]);
  const [loadingFiles, setLoadingFiles] = useState(false);
  const [fileError, setFileError] = useState<string | null>(null);
  const [selectedIdx, setSelectedIdx] = useState(0);
  const inputRef = useRef<HTMLInputElement | null>(null);

  useEffect(() => {
    if (!open) return;
    setQuery("");
    window.setTimeout(() => inputRef.current?.focus(), 0);
  }, [open, mode]);

  useEffect(() => {
    if (!open || mode !== "files" || !jobId) return;
    let cancelled = false;
    setLoadingFiles(true);
    setFileError(null);
    api
      .fileIndex(jobId)
      .then((list) => {
        if (!cancelled) setFiles(list);
      })
      .catch((err) => {
        if (!cancelled) {
          setFileError(err instanceof Error ? err.message : "Failed to index workspace files");
          setFiles([]);
        }
      })
      .finally(() => {
        if (!cancelled) setLoadingFiles(false);
      });
    return () => {
      cancelled = true;
    };
  }, [open, mode, jobId]);

  const filteredFiles = useMemo(() => {
    if (mode !== "files") return [];
    const q = query.trim();
    if (!q) return files.slice(0, 60);
    return files
      .map((path) => ({ path, score: fuzzyScore(path, q) }))
      .filter((item) => item.score > 0)
      .sort((a, b) => b.score - a.score || a.path.length - b.path.length)
      .slice(0, 60)
      .map((item) => item.path);
  }, [mode, files, query]);

  const filteredCommands = useMemo(() => {
    if (mode !== "commands") return [];
    const q = query.trim();
    if (!q) return commands;
    return commands
      .map((cmd) => ({
        cmd,
        score: Math.max(
          fuzzyScore(cmd.label, q),
          fuzzyScore(`${cmd.category} ${cmd.label}`, q)
        ),
      }))
      .filter((item) => item.score > 0)
      .sort((a, b) => b.score - a.score)
      .map((item) => item.cmd);
  }, [mode, commands, query]);

  const totalItems = mode === "files" ? filteredFiles.length : filteredCommands.length;

  useEffect(() => {
    setSelectedIdx(0);
  }, [open, query, mode]);

  const triggerSelected = (idx: number) => {
    if (mode === "files") {
      const path = filteredFiles[idx];
      if (!path) return;
      onSelectFile(path);
      onClose();
    } else {
      const cmd = filteredCommands[idx];
      if (!cmd) return;
      onClose();
      cmd.run();
    }
  };

  if (!open) return null;

  return (
    <div
      className="fixed inset-0 z-50 flex items-start justify-center bg-black/65 px-4 pt-[12vh] backdrop-blur-xs"
      onClick={onClose}
    >
      <div
        role="dialog"
        aria-modal="true"
        aria-label="Command Palette"
        className="flex w-full max-w-xl flex-col overflow-hidden rounded-xl border border-zinc-700/90 bg-zinc-900 shadow-2xl"
        onClick={(e) => e.stopPropagation()}
      >
        {/* Mode Switch + Search Input */}
        <div className="flex items-center gap-2 border-b border-zinc-800 px-3 py-2.5">
          {mode === "files" ? (
            <FileCode2 className="h-4 w-4 shrink-0 text-amber-400" />
          ) : (
            <Command className="h-4 w-4 shrink-0 text-amber-400" />
          )}
          <input
            ref={inputRef}
            type="text"
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Escape") {
                e.preventDefault();
                onClose();
              } else if (e.key === "ArrowDown") {
                e.preventDefault();
                if (totalItems > 0) setSelectedIdx((i) => (i + 1) % totalItems);
              } else if (e.key === "ArrowUp") {
                e.preventDefault();
                if (totalItems > 0) setSelectedIdx((i) => (i - 1 + totalItems) % totalItems);
              } else if (e.key === "Enter") {
                e.preventDefault();
                triggerSelected(selectedIdx);
              }
            }}
            placeholder={
              mode === "files"
                ? "Jump to file in workspace…"
                : "Type a command or job name…"
            }
            className="min-w-0 flex-1 bg-transparent text-sm text-zinc-100 placeholder-zinc-500 focus:outline-none"
          />

          <div className="inline-flex rounded-md border border-zinc-800 bg-zinc-950 p-0.5 text-[11px]">
            <button
              type="button"
              onClick={() => onModeChange("files")}
              disabled={!jobId}
              className={`rounded px-2 py-0.5 font-medium transition disabled:opacity-40 ${
                mode === "files"
                  ? "bg-zinc-800 text-amber-300"
                  : "text-zinc-500 hover:text-zinc-200"
              }`}
              title="Quick File Finder (⌘P / Ctrl+P)"
            >
              Files
            </button>
            <button
              type="button"
              onClick={() => onModeChange("commands")}
              className={`rounded px-2 py-0.5 font-medium transition ${
                mode === "commands"
                  ? "bg-zinc-800 text-amber-300"
                  : "text-zinc-500 hover:text-zinc-200"
              }`}
              title="Command Palette (⌘K / Ctrl+K)"
            >
              Commands
            </button>
          </div>

          <button
            type="button"
            onClick={onClose}
            className="rounded p-1 text-zinc-500 hover:bg-zinc-800 hover:text-zinc-200"
          >
            <X className="h-4 w-4" />
          </button>
        </div>

        {/* Results */}
        <div className="max-h-80 overflow-y-auto p-1.5">
          {mode === "files" ? (
            !jobId ? (
              <p className="px-3 py-8 text-center text-xs text-zinc-500">
                Select a job first to browse workspace files.
              </p>
            ) : loadingFiles ? (
              <p className="px-3 py-8 text-center text-xs text-zinc-500">
                Indexing workspace files…
              </p>
            ) : fileError ? (
              <p className="px-3 py-6 text-center text-xs text-rose-400">{fileError}</p>
            ) : filteredFiles.length === 0 ? (
              <div className="flex flex-col items-center gap-1 py-8 text-xs text-zinc-500">
                <Search className="h-4 w-4 opacity-50" />
                <span>No matching files</span>
              </div>
            ) : (
              filteredFiles.map((filePath, idx) => {
                const parts = filePath.split("/");
                const name = parts.pop() ?? filePath;
                const dir = parts.join("/");
                const active = idx === selectedIdx;
                return (
                  <button
                    key={filePath}
                    type="button"
                    onMouseEnter={() => setSelectedIdx(idx)}
                    onClick={() => triggerSelected(idx)}
                    className={`flex w-full items-center justify-between gap-3 rounded-lg px-3 py-2 text-left transition ${
                      active
                        ? "bg-amber-500/15 text-amber-200"
                        : "text-zinc-300 hover:bg-zinc-800/70"
                    }`}
                  >
                    <div className="flex min-w-0 items-center gap-2">
                      <FileCode2 className="h-3.5 w-3.5 shrink-0 opacity-70" />
                      <span className="truncate font-mono text-xs font-medium">{name}</span>
                    </div>
                    {dir && (
                      <span className="truncate font-mono text-[11px] text-zinc-500">{dir}</span>
                    )}
                  </button>
                );
              })
            )
          ) : filteredCommands.length === 0 ? (
            <div className="flex flex-col items-center gap-1 py-8 text-xs text-zinc-500">
              <Search className="h-4 w-4 opacity-50" />
              <span>No matching commands</span>
            </div>
          ) : (
            filteredCommands.map((cmd, idx) => {
              const active = idx === selectedIdx;
              return (
                <button
                  key={cmd.id}
                  type="button"
                  onMouseEnter={() => setSelectedIdx(idx)}
                  onClick={() => triggerSelected(idx)}
                  className={`flex w-full items-center justify-between gap-3 rounded-lg px-3 py-2 text-left transition ${
                    active
                      ? "bg-amber-500/15 text-amber-200"
                      : "text-zinc-300 hover:bg-zinc-800/70"
                  }`}
                >
                  <div className="flex min-w-0 items-center gap-2">
                    <span className="rounded bg-zinc-800 px-1.5 py-0.5 text-[10px] font-medium text-zinc-400">
                      {cmd.category}
                    </span>
                    <span className="truncate text-xs font-medium">{cmd.label}</span>
                  </div>
                  {cmd.hint && (
                    <span className="shrink-0 font-mono text-[11px] text-zinc-500">{cmd.hint}</span>
                  )}
                </button>
              );
            })
          )}
        </div>

        {/* Footer Hints */}
        <div className="flex items-center justify-between border-t border-zinc-800 bg-zinc-950/60 px-3 py-1.5 text-[10px] text-zinc-500">
          <span>↑↓ navigate · ↵ open · esc close</span>
          <span>⌘P files · ⌘K commands</span>
        </div>
      </div>
    </div>
  );
}
