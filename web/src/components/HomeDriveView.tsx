import { useCallback, useEffect, useState } from "react";
import {
  ChevronDown,
  ChevronRight,
  FileCode2,
  FilePlus2,
  Folder,
  FolderOpen,
  FolderPlus,
  HardDrive,
  Home,
  KeyRound,
  Lock,
  Pencil,
  RefreshCw,
  RotateCcw,
  Save,
  ShieldCheck,
  Trash2,
} from "lucide-react";
import { api } from "../api";
import type { FileEntry, MeResponse, UserHomeStorageInfo } from "../types";

interface HomeDriveViewProps {
  me: MeResponse | null;
  onOpenProviderAccountsSettings: () => void;
}

function formatBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KiB`;
  if (bytes < 1024 * 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(1)} MiB`;
  return `${(bytes / (1024 * 1024 * 1024)).toFixed(2)} GiB`;
}

const QUICK_DOTFILES: ReadonlyArray<{ path: string; label: string; template: string }> = [
  {
    path: ".gitconfig",
    label: ".gitconfig",
    template: "[user]\n\tname = Your Name\n\temail = you@example.com\n[init]\n\tdefaultBranch = main\n",
  },
  {
    path: ".bashrc",
    label: ".bashrc",
    template: "# Persistent shell configuration mounted at /home/burl/.bashrc\nexport EDITOR=vi\n",
  },
  {
    path: ".profile",
    label: ".profile",
    template: "# Persistent login shell profile mounted at /home/burl/.profile\n",
  },
];

export function HomeDriveView({
  me,
  onOpenProviderAccountsSettings,
}: HomeDriveViewProps) {
  const canWrite = Boolean(me?.permissions?.can_create_jobs ?? true);
  const [storage, setStorage] = useState<UserHomeStorageInfo | null>(null);
  const [entriesByDir, setEntriesByDir] = useState<Record<string, FileEntry[]>>({});
  const [expandedDirs, setExpandedDirs] = useState<Record<string, boolean>>({});
  const [loadingTree, setLoadingTree] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);

  const [selectedPath, setSelectedPath] = useState<string | null>(null);
  const [originalContent, setOriginalContent] = useState("");
  const [editorContent, setEditorContent] = useState("");
  const [isBinary, setIsBinary] = useState(false);
  const [loadingFile, setLoadingFile] = useState(false);
  const [saving, setSaving] = useState(false);

  const isDirty = selectedPath !== null && !isBinary && editorContent !== originalContent;

  const loadDirectory = useCallback(async (dirPath: string) => {
    const res = await api.listHomeFiles(dirPath);
    const key = dirPath === "" || dirPath === "." ? "." : dirPath;
    setEntriesByDir((prev) => ({ ...prev, [key]: res.entries }));
  }, []);

  const refreshAll = useCallback(async () => {
    setLoadingTree(true);
    setError(null);
    try {
      const [info] = await Promise.all([api.getMyStorage(), loadDirectory(".")]);
      setStorage(info);
      const openKeys = Object.entries(expandedDirs)
        .filter(([, open]) => open)
        .map(([k]) => k);
      await Promise.all(openKeys.map((k) => loadDirectory(k).catch(() => {})));
    } catch (e) {
      setError(e instanceof Error ? e.message : "Failed to load virtual home drive");
    } finally {
      setLoadingTree(false);
    }
  }, [expandedDirs, loadDirectory]);

  useEffect(() => {
    void refreshAll();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const openFile = useCallback(
    async (relPath: string) => {
      if (isDirty && !window.confirm("Discard unsaved changes in the current file?")) {
        return;
      }
      setLoadingFile(true);
      setError(null);
      setNotice(null);
      try {
        const res = await api.readHomeFile(relPath);
        setSelectedPath(res.path);
        setIsBinary(res.is_binary);
        setOriginalContent(res.content);
        setEditorContent(res.content);
      } catch (e) {
        setError(e instanceof Error ? e.message : `Failed to read ${relPath}`);
      } finally {
        setLoadingFile(false);
      }
    },
    [isDirty]
  );

  const saveCurrentFile = useCallback(async () => {
    if (!selectedPath || isBinary || !canWrite) return;
    setSaving(true);
    setError(null);
    setNotice(null);
    try {
      await api.writeHomeFile(selectedPath, editorContent);
      setOriginalContent(editorContent);
      setNotice(`Saved /home/burl/${selectedPath}`);
      const info = await api.getMyStorage();
      setStorage(info);
    } catch (e) {
      setError(e instanceof Error ? e.message : "Failed to save file");
    } finally {
      setSaving(false);
    }
  }, [selectedPath, isBinary, canWrite, editorContent]);

  useEffect(() => {
    const onKeyDown = (ev: KeyboardEvent) => {
      if ((ev.metaKey || ev.ctrlKey) && ev.key.toLowerCase() === "s") {
        if (selectedPath && !isBinary && canWrite) {
          ev.preventDefault();
          void saveCurrentFile();
        }
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [selectedPath, isBinary, canWrite, saveCurrentFile]);

  const toggleDir = useCallback(
    async (dirPath: string) => {
      const nextOpen = !expandedDirs[dirPath];
      setExpandedDirs((prev) => ({ ...prev, [dirPath]: nextOpen }));
      if (nextOpen && !entriesByDir[dirPath]) {
        try {
          await loadDirectory(dirPath);
        } catch (e) {
          setError(e instanceof Error ? e.message : `Failed to list ${dirPath}`);
        }
      }
    },
    [expandedDirs, entriesByDir, loadDirectory]
  );

  const handleCreateFile = useCallback(
    async (presetPath?: string, presetContent = "") => {
      if (!canWrite) return;
      const raw =
        presetPath ??
        window.prompt("New file path relative to /home/burl (e.g. .gitconfig or notes/todo.md):");
      const trimmed = raw?.trim();
      if (!trimmed) return;
      setError(null);
      setNotice(null);
      try {
        await api.writeHomeFile(trimmed, presetContent);
        setSelectedPath(trimmed);
        setIsBinary(false);
        setOriginalContent(presetContent);
        setEditorContent(presetContent);
        setNotice(`Created /home/burl/${trimmed}`);
        await refreshAll();
      } catch (e) {
        setError(e instanceof Error ? e.message : "Failed to create file");
      }
    },
    [canWrite, refreshAll]
  );

  const handleCreateFolder = useCallback(async () => {
    if (!canWrite) return;
    const raw = window.prompt("New folder path relative to /home/burl (e.g. scripts or .config/mytool):");
    const trimmed = raw?.trim();
    if (!trimmed) return;
    setError(null);
    setNotice(null);
    try {
      await api.mkdirHome(trimmed);
      setNotice(`Created folder /home/burl/${trimmed}`);
      await refreshAll();
    } catch (e) {
      setError(e instanceof Error ? e.message : "Failed to create folder");
    }
  }, [canWrite, refreshAll]);

  const handleRename = useCallback(
    async (entry: FileEntry) => {
      if (!canWrite) return;
      const next = window.prompt(`Rename '${entry.path}' to:`, entry.path)?.trim();
      if (!next || next === entry.path) return;
      setError(null);
      setNotice(null);
      try {
        await api.renameHomePath(entry.path, next);
        if (selectedPath === entry.path) {
          setSelectedPath(next);
        }
        setNotice(`Renamed to /home/burl/${next}`);
        await refreshAll();
      } catch (e) {
        setError(e instanceof Error ? e.message : "Failed to rename path");
      }
    },
    [canWrite, selectedPath, refreshAll]
  );

  const handleDelete = useCallback(
    async (entry: FileEntry) => {
      if (!canWrite) return;
      const label = entry.is_dir ? `folder '${entry.path}' and its contents` : `file '${entry.path}'`;
      if (!window.confirm(`Delete ${label} from your virtual home drive?`)) return;
      setError(null);
      setNotice(null);
      try {
        await api.deleteHomeFile(entry.path);
        if (selectedPath === entry.path || (entry.is_dir && selectedPath?.startsWith(`${entry.path}/`))) {
          setSelectedPath(null);
          setOriginalContent("");
          setEditorContent("");
        }
        setNotice(`Deleted /home/burl/${entry.path}`);
        await refreshAll();
      } catch (e) {
        setError(e instanceof Error ? e.message : "Failed to delete path");
      }
    },
    [canWrite, selectedPath, refreshAll]
  );

  const renderTree = (dirPath: string, depth: number) => {
    const items = entriesByDir[dirPath] ?? [];
    if (items.length === 0 && depth === 0 && !loadingTree) {
      return (
        <div className="px-3 py-4 text-xs text-zinc-500">
          Your virtual home drive is empty. Create a file like <code>.gitconfig</code> or{" "}
          <code>.bashrc</code> to persist across jobs.
        </div>
      );
    }

    return items.map((entry) => {
      const open = Boolean(expandedDirs[entry.path]);
      const isSelected = selectedPath === entry.path;
      return (
        <div key={entry.path}>
          <div
            className={`group flex items-center justify-between gap-1 rounded px-2 py-1 text-xs transition ${
              isSelected
                ? "bg-amber-500/15 text-amber-200"
                : "text-zinc-300 hover:bg-zinc-800/70"
            }`}
            style={{ paddingLeft: `${8 + depth * 14}px` }}
          >
            <button
              type="button"
              onClick={() => (entry.is_dir ? void toggleDir(entry.path) : void openFile(entry.path))}
              className="flex min-w-0 flex-1 items-center gap-1.5 text-left"
            >
              {entry.is_dir ? (
                <>
                  {open ? (
                    <ChevronDown className="h-3.5 w-3.5 shrink-0 text-zinc-500" />
                  ) : (
                    <ChevronRight className="h-3.5 w-3.5 shrink-0 text-zinc-500" />
                  )}
                  {open ? (
                    <FolderOpen className="h-3.5 w-3.5 shrink-0 text-amber-400/90" />
                  ) : (
                    <Folder className="h-3.5 w-3.5 shrink-0 text-amber-400/80" />
                  )}
                </>
              ) : (
                <>
                  <span className="w-3.5 shrink-0" />
                  <FileCode2 className="h-3.5 w-3.5 shrink-0 text-zinc-400" />
                </>
              )}
              <span className="truncate font-mono">{entry.name}</span>
            </button>
            <div className="flex shrink-0 items-center gap-1 opacity-0 transition group-hover:opacity-100">
              {!entry.is_dir && (
                <span className="font-mono text-[10px] text-zinc-500">
                  {formatBytes(entry.size)}
                </span>
              )}
              {canWrite && (
                <>
                  <button
                    type="button"
                    onClick={() => void handleRename(entry)}
                    title="Rename"
                    className="rounded p-0.5 text-zinc-400 hover:bg-zinc-700 hover:text-zinc-100"
                  >
                    <Pencil className="h-3 w-3" />
                  </button>
                  <button
                    type="button"
                    onClick={() => void handleDelete(entry)}
                    title="Delete"
                    className="rounded p-0.5 text-zinc-400 hover:bg-rose-500/20 hover:text-rose-300"
                  >
                    <Trash2 className="h-3 w-3" />
                  </button>
                </>
              )}
            </div>
          </div>
          {entry.is_dir && open && renderTree(entry.path, depth + 1)}
        </div>
      );
    });
  };

  const rootNames = new Set((entriesByDir["."] ?? []).map((e) => e.name));

  return (
    <div className="flex min-h-0 flex-1 flex-col bg-zinc-950 text-zinc-100">
      {/* Top Banner */}
      <div className="flex flex-wrap items-center justify-between gap-3 border-b border-zinc-800 bg-zinc-900/60 px-4 py-3">
        <div className="flex flex-wrap items-center gap-3">
          <div className="flex h-9 w-9 items-center justify-center rounded-lg border border-amber-500/30 bg-amber-500/10 text-amber-300">
            <Home className="h-4.5 w-4.5" />
          </div>
          <div>
            <div className="flex flex-wrap items-center gap-2">
              <h1 className="text-sm font-semibold text-zinc-100">My Home Drive</h1>
              <span className="rounded border border-zinc-700 bg-zinc-900 px-1.5 py-0.5 font-mono text-[11px] text-amber-300">
                {storage?.mount_path ?? "/home/burl"}
              </span>
              {storage && (
                <span className="inline-flex items-center gap-1 rounded border border-emerald-500/30 bg-emerald-500/10 px-1.5 py-0.5 text-[10px] font-medium text-emerald-300">
                  <ShieldCheck className="h-3 w-3" />
                  {storage.ephemeral_job_home ? "Ephemeral Job Home" : "Persistent Across Jobs"}
                </span>
              )}
              {storage && (
                <span className="rounded border border-zinc-800 bg-zinc-950 px-1.5 py-0.5 font-mono text-[10px] text-zinc-400">
                  sandbox: {storage.local_sandbox} · runner: {storage.runner} · default:{" "}
                  {storage.default_visibility}
                </span>
              )}
            </div>
            <p className="mt-0.5 text-xs text-zinc-400">
              Private per-user storage mounted as <code>$HOME</code> inside your sandboxed jobs,
              terminals, ACP agents, and LSP sessions.
            </p>
          </div>
        </div>

        <div className="flex flex-wrap items-center gap-2">
          {storage && (
            <div className="inline-flex items-center gap-2 rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1 text-xs text-zinc-300">
              <HardDrive className="h-3.5 w-3.5 text-zinc-400" />
              <span className="font-mono">{formatBytes(storage.used_bytes)}</span>
              <span className="text-zinc-500">·</span>
              <span className="text-zinc-400">{storage.file_count} files</span>
              {storage.quota_bytes ? (
                <>
                  <span className="text-zinc-500">·</span>
                  <div className="flex items-center gap-1.5" title="Total usage across Home, Private Projects, Personal Repos, and Worktrees">
                    <div className="h-1.5 w-16 overflow-hidden rounded-full bg-zinc-800">
                      <div
                        className={`h-full rounded-full ${
                          storage.total_used_bytes / storage.quota_bytes >= 0.9
                            ? "bg-rose-500"
                            : storage.total_used_bytes / storage.quota_bytes >= 0.75
                              ? "bg-amber-400"
                              : "bg-emerald-400"
                        }`}
                        style={{
                          width: `${Math.min(
                            100,
                            Math.round((storage.total_used_bytes / storage.quota_bytes) * 100)
                          )}%`,
                        }}
                      />
                    </div>
                    <span className="font-mono text-[10px] text-zinc-400">
                      {formatBytes(storage.total_used_bytes)} / {formatBytes(storage.quota_bytes)}
                    </span>
                  </div>
                </>
              ) : null}
            </div>
          )}
          <button
            type="button"
            onClick={onOpenProviderAccountsSettings}
            className="inline-flex items-center gap-1.5 rounded-md border border-zinc-800 bg-zinc-900 px-2.5 py-1.5 text-xs font-medium text-zinc-300 hover:border-zinc-700 hover:text-zinc-100"
          >
            <KeyRound className="h-3.5 w-3.5 text-amber-400" />
            <span>Provider Credentials</span>
          </button>
          <button
            type="button"
            onClick={() => void refreshAll()}
            disabled={loadingTree}
            className="inline-flex items-center gap-1.5 rounded-md border border-zinc-800 bg-zinc-900 px-2.5 py-1.5 text-xs font-medium text-zinc-300 hover:border-zinc-700 hover:text-zinc-100 disabled:opacity-50"
          >
            <RefreshCw className={`h-3.5 w-3.5 ${loadingTree ? "animate-spin" : ""}`} />
            <span>Refresh</span>
          </button>
        </div>
      </div>

      {(error || notice) && (
        <div
          className={`flex items-center justify-between border-b px-4 py-2 text-xs ${
            error
              ? "border-rose-500/30 bg-rose-500/10 text-rose-200"
              : "border-emerald-500/30 bg-emerald-500/10 text-emerald-200"
          }`}
        >
          <span>{error ?? notice}</span>
          <button
            type="button"
            onClick={() => {
              setError(null);
              setNotice(null);
            }}
            className="text-[11px] underline opacity-80 hover:opacity-100"
          >
            Dismiss
          </button>
        </div>
      )}

      {/* Main Split Pane */}
      <div className="flex min-h-0 flex-1">
        {/* Sidebar Tree */}
        <aside className="flex w-72 shrink-0 flex-col border-r border-zinc-800 bg-zinc-900/30">
          <div className="flex items-center justify-between border-b border-zinc-800 px-3 py-2">
            <span className="text-[11px] font-semibold uppercase tracking-wider text-zinc-400">
              Home Files
            </span>
            {canWrite && (
              <div className="flex items-center gap-1">
                <button
                  type="button"
                  onClick={() => void handleCreateFile()}
                  title="New File"
                  className="rounded p-1 text-zinc-400 hover:bg-zinc-800 hover:text-zinc-100"
                >
                  <FilePlus2 className="h-3.5 w-3.5" />
                </button>
                <button
                  type="button"
                  onClick={() => void handleCreateFolder()}
                  title="New Folder"
                  className="rounded p-1 text-zinc-400 hover:bg-zinc-800 hover:text-zinc-100"
                >
                  <FolderPlus className="h-3.5 w-3.5" />
                </button>
              </div>
            )}
          </div>

          <div className="min-h-0 flex-1 overflow-y-auto p-1.5">{renderTree(".", 0)}</div>

          {canWrite && (
            <div className="border-t border-zinc-800 p-2.5">
              <div className="mb-1.5 text-[10px] font-semibold uppercase tracking-wider text-zinc-500">
                Quick Dotfiles
              </div>
              <div className="flex flex-wrap gap-1.5">
                {QUICK_DOTFILES.map((df) => {
                  const exists = rootNames.has(df.path);
                  return (
                    <button
                      key={df.path}
                      type="button"
                      onClick={() =>
                        exists
                          ? void openFile(df.path)
                          : void handleCreateFile(df.path, df.template)
                      }
                      className="rounded border border-zinc-800 bg-zinc-900 px-2 py-0.5 font-mono text-[11px] text-zinc-300 hover:border-amber-500/40 hover:text-amber-200"
                    >
                      {exists ? df.label : `+ ${df.label}`}
                    </button>
                  );
                })}
              </div>
              <div className="mt-2 flex items-start gap-1.5 text-[10px] text-zinc-500">
                <Lock className="mt-0.5 h-3 w-3 shrink-0 text-zinc-500" />
                <span>
                  OAuth token files (<code>.claude/.credentials.json</code>,{" "}
                  <code>.codex/auth.json</code>, etc.) are hidden here for safety.
                </span>
              </div>
            </div>
          )}
        </aside>

        {/* Editor Area */}
        <div className="flex min-w-0 flex-1 flex-col">
          {selectedPath ? (
            <>
              <div className="flex items-center justify-between gap-2 border-b border-zinc-800 bg-zinc-900/40 px-4 py-2">
                <div className="flex min-w-0 items-center gap-2">
                  <FileCode2 className="h-4 w-4 shrink-0 text-amber-400" />
                  <span className="truncate font-mono text-xs text-zinc-200">
                    /home/burl/{selectedPath}
                  </span>
                  {isDirty && (
                    <span className="rounded bg-amber-500/20 px-1.5 py-0.5 text-[10px] font-medium text-amber-300">
                      Unsaved
                    </span>
                  )}
                </div>
                {canWrite && !isBinary && (
                  <div className="flex items-center gap-1.5">
                    <button
                      type="button"
                      disabled={!isDirty || saving}
                      onClick={() => setEditorContent(originalContent)}
                      className="inline-flex items-center gap-1 rounded border border-zinc-800 bg-zinc-900 px-2 py-1 text-xs text-zinc-300 hover:border-zinc-700 disabled:opacity-40"
                    >
                      <RotateCcw className="h-3 w-3" />
                      <span>Revert</span>
                    </button>
                    <button
                      type="button"
                      disabled={!isDirty || saving}
                      onClick={() => void saveCurrentFile()}
                      className="inline-flex items-center gap-1 rounded bg-amber-500 px-2.5 py-1 text-xs font-medium text-zinc-950 hover:bg-amber-400 disabled:opacity-40"
                    >
                      <Save className="h-3 w-3" />
                      <span>{saving ? "Saving…" : "Save"}</span>
                    </button>
                  </div>
                )}
              </div>

              {loadingFile ? (
                <div className="flex flex-1 items-center justify-center text-xs text-zinc-500">
                  Loading file…
                </div>
              ) : isBinary ? (
                <div className="flex flex-1 items-center justify-center p-6 text-center text-xs text-zinc-400">
                  Binary file cannot be edited in the text editor.
                </div>
              ) : (
                <textarea
                  value={editorContent}
                  onChange={(e) => setEditorContent(e.target.value)}
                  readOnly={!canWrite}
                  spellCheck={false}
                  className="min-h-0 flex-1 resize-none bg-zinc-950 p-4 font-mono text-xs leading-relaxed text-zinc-100 focus:outline-none"
                />
              )}
            </>
          ) : (
            <div className="flex flex-1 flex-col items-center justify-center gap-2 p-8 text-center">
              <Home className="h-8 w-8 text-zinc-700" />
              <div className="text-sm font-medium text-zinc-300">
                Select a file from your virtual home drive
              </div>
              <p className="max-w-md text-xs text-zinc-500">
                Files saved here live under your isolated personal directory and are mounted at{" "}
                <code>/home/burl</code> inside your sandboxed jobs, terminals, ACP agents, and LSP
                servers.
              </p>
            </div>
          )}
        </div>
      </div>
    </div>
  );
}
