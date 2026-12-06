import { useCallback, useEffect, useMemo, useRef, useState, type FormEvent } from "react";
import CodeMirror from "@uiw/react-codemirror";
import { oneDark } from "@codemirror/theme-one-dark";
import { rust } from "@codemirror/lang-rust";
import { javascript } from "@codemirror/lang-javascript";
import { json } from "@codemirror/lang-json";
import { markdown } from "@codemirror/lang-markdown";
import { python } from "@codemirror/lang-python";
import { css } from "@codemirror/lang-css";
import { html } from "@codemirror/lang-html";
import {
  Check,
  ChevronDown,
  ChevronRight,
  FileCode2,
  FilePlus,
  Folder,
  FolderOpen,
  FolderPlus,
  Pencil,
  RefreshCw,
  Save,
  Search,
  Trash2,
  X,
} from "lucide-react";
import { api } from "../api";
import type { FileEntry, WorkspaceSearchMatch } from "../types";

interface Props {
  jobId: string;
  openFileRequest?: { path: string; nonce: number } | null;
  searchFocusNonce?: number;
}

type SidebarMode = "files" | "search";

function languageExtensionFor(filePath: string) {
  const lower = filePath.toLowerCase();
  if (lower.endsWith(".rs")) return [rust()];
  if (lower.endsWith(".ts")) return [javascript({ typescript: true })];
  if (lower.endsWith(".tsx")) return [javascript({ typescript: true, jsx: true })];
  if (lower.endsWith(".js") || lower.endsWith(".mjs") || lower.endsWith(".cjs")) {
    return [javascript()];
  }
  if (lower.endsWith(".jsx")) return [javascript({ jsx: true })];
  if (lower.endsWith(".json")) return [json()];
  if (lower.endsWith(".md") || lower.endsWith(".mdx")) return [markdown()];
  if (lower.endsWith(".py")) return [python()];
  if (lower.endsWith(".css")) return [css()];
  if (lower.endsWith(".html") || lower.endsWith(".htm") || lower.endsWith(".svg")) {
    return [html()];
  }
  return [];
}

function parentDirOf(path: string): string {
  const idx = path.lastIndexOf("/");
  return idx === -1 ? "." : path.slice(0, idx) || ".";
}

export function CodeExplorerPane({ jobId, openFileRequest, searchFocusNonce }: Props) {
  const [sidebarMode, setSidebarMode] = useState<SidebarMode>("files");
  const [dirMap, setDirMap] = useState<Record<string, FileEntry[]>>({});
  const [expanded, setExpanded] = useState<Set<string>>(() => new Set(["."]));
  const [selectedPath, setSelectedPath] = useState<string | null>(null);
  const [content, setContent] = useState("");
  const [savedContent, setSavedContent] = useState("");
  const [isBinary, setIsBinary] = useState(false);
  const [loadingTree, setLoadingTree] = useState(false);
  const [loadingFile, setLoadingFile] = useState(false);
  const [saving, setSaving] = useState(false);
  const [statusMsg, setStatusMsg] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  // Inline File Management state
  const [createKind, setCreateKind] = useState<"file" | "dir" | null>(null);
  const [createPath, setCreatePath] = useState("");
  const [renamingPath, setRenamingPath] = useState<string | null>(null);
  const [renameValue, setRenameValue] = useState("");
  const [confirmDeletePath, setConfirmDeletePath] = useState<string | null>(null);
  const [fsBusy, setFsBusy] = useState(false);

  // Workspace-wide Text Search state
  const [searchQuery, setSearchQuery] = useState("");
  const [searchMatches, setSearchMatches] = useState<WorkspaceSearchMatch[]>([]);
  const [searchTruncated, setSearchTruncated] = useState(false);
  const [searching, setSearching] = useState(false);
  const searchInputRef = useRef<HTMLInputElement | null>(null);

  const isDirty = selectedPath !== null && !isBinary && content !== savedContent;

  const loadDir = useCallback(
    async (dirPath: string) => {
      setLoadingTree(true);
      setError(null);
      try {
        const entries = await api.listFiles(jobId, dirPath);
        setDirMap((prev) => ({ ...prev, [dirPath]: entries }));
      } catch (err) {
        setError(err instanceof Error ? err.message : "Failed to list workspace files");
      } finally {
        setLoadingTree(false);
      }
    },
    [jobId]
  );

  const refreshExpandedDirs = useCallback(async () => {
    const dirs = Array.from(expanded);
    if (!dirs.includes(".")) dirs.unshift(".");
    await Promise.all(dirs.map((d) => loadDir(d)));
  }, [expanded, loadDir]);

  useEffect(() => {
    setDirMap({});
    setExpanded(new Set(["."]));
    setSelectedPath(null);
    setContent("");
    setSavedContent("");
    setIsBinary(false);
    setError(null);
    setCreateKind(null);
    setRenamingPath(null);
    setConfirmDeletePath(null);
    setSearchMatches([]);
    void loadDir(".");
  }, [jobId, loadDir]);

  // Triggered by Cmd/Ctrl+Shift+F from App
  useEffect(() => {
    if (!searchFocusNonce) return;
    setSidebarMode("search");
    window.setTimeout(() => {
      searchInputRef.current?.focus();
      searchInputRef.current?.select();
    }, 30);
  }, [searchFocusNonce]);

  // Debounced workspace text search
  useEffect(() => {
    if (sidebarMode !== "search") return;
    const trimmed = searchQuery.trim();
    if (trimmed.length < 2) {
      setSearchMatches([]);
      setSearchTruncated(false);
      setSearching(false);
      return;
    }

    let cancelled = false;
    setSearching(true);
    const timer = window.setTimeout(async () => {
      try {
        const res = await api.searchFiles(jobId, trimmed, 200);
        if (!cancelled) {
          setSearchMatches(res.matches);
          setSearchTruncated(res.truncated);
        }
      } catch (err) {
        if (!cancelled) {
          setError(err instanceof Error ? err.message : "Workspace search failed");
        }
      } finally {
        if (!cancelled) {
          setSearching(false);
        }
      }
    }, 240);

    return () => {
      cancelled = true;
      window.clearTimeout(timer);
    };
  }, [jobId, sidebarMode, searchQuery]);

  const openFile = useCallback(
    async (filePath: string) => {
      setSelectedPath(filePath);
      setLoadingFile(true);
      setError(null);
      setStatusMsg(null);
      try {
        const res = await api.readFile(jobId, filePath);
        setIsBinary(res.is_binary);
        setContent(res.content);
        setSavedContent(res.content);
      } catch (err) {
        setError(err instanceof Error ? err.message : "Failed to read file");
      } finally {
        setLoadingFile(false);
      }
    },
    [jobId]
  );

  // Support external Quick File Finder (Cmd+P) jump requests
  useEffect(() => {
    if (!openFileRequest?.path) return;
    void openFile(openFileRequest.path);
  }, [openFileRequest, openFile]);

  const toggleDir = (dirPath: string) => {
    setExpanded((prev) => {
      const next = new Set(prev);
      if (next.has(dirPath)) {
        next.delete(dirPath);
      } else {
        next.add(dirPath);
        if (!dirMap[dirPath]) {
          void loadDir(dirPath);
        }
      }
      return next;
    });
  };

  const handleSave = useCallback(async () => {
    if (!selectedPath || isBinary || !isDirty) return;
    setSaving(true);
    setError(null);
    try {
      await api.writeFile(jobId, selectedPath, content);
      setSavedContent(content);
      setStatusMsg("Saved");
      window.setTimeout(() => setStatusMsg(null), 1800);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to save file");
    } finally {
      setSaving(false);
    }
  }, [jobId, selectedPath, isBinary, isDirty, content]);

  const handleCreateSubmit = async (e: FormEvent) => {
    e.preventDefault();
    const target = createPath.trim().replace(/^\/+/, "");
    if (!target || !createKind) return;
    setFsBusy(true);
    setError(null);
    try {
      if (createKind === "dir") {
        await api.createDirectory(jobId, target);
      } else {
        await api.writeFile(jobId, target, "");
      }
      setCreateKind(null);
      setCreatePath("");
      const parent = parentDirOf(target);
      setExpanded((prev) => new Set(prev).add(".").add(parent));
      await loadDir(".");
      if (parent !== ".") {
        await loadDir(parent);
      }
      if (createKind === "file") {
        await openFile(target);
      }
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to create path");
    } finally {
      setFsBusy(false);
    }
  };

  const handleRenameSubmit = async (e: FormEvent) => {
    e.preventDefault();
    if (!renamingPath) return;
    const to = renameValue.trim().replace(/^\/+/, "");
    if (!to || to === renamingPath) {
      setRenamingPath(null);
      return;
    }
    setFsBusy(true);
    setError(null);
    try {
      await api.renamePath(jobId, renamingPath, to);
      if (selectedPath === renamingPath) {
        setSelectedPath(to);
      }
      setRenamingPath(null);
      await refreshExpandedDirs();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to rename path");
    } finally {
      setFsBusy(false);
    }
  };

  const handleDelete = async (targetPath: string) => {
    setFsBusy(true);
    setError(null);
    try {
      await api.deletePath(jobId, targetPath);
      if (selectedPath === targetPath || selectedPath?.startsWith(`${targetPath}/`)) {
        setSelectedPath(null);
        setContent("");
        setSavedContent("");
      }
      setConfirmDeletePath(null);
      await refreshExpandedDirs();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to delete path");
    } finally {
      setFsBusy(false);
    }
  };

  // Cmd/Ctrl+S keyboard shortcut
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "s") {
        if (isDirty) {
          e.preventDefault();
          void handleSave();
        }
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [isDirty, handleSave]);

  const extensions = useMemo(
    () => (selectedPath ? languageExtensionFor(selectedPath) : []),
    [selectedPath]
  );

  const groupedSearchMatches = useMemo(() => {
    const map = new Map<string, WorkspaceSearchMatch[]>();
    for (const m of searchMatches) {
      const list = map.get(m.path);
      if (list) list.push(m);
      else map.set(m.path, [m]);
    }
    return Array.from(map.entries());
  }, [searchMatches]);

  const renderTree = (dirPath: string, depth: number) => {
    const entries = dirMap[dirPath];
    if (!entries) return null;

    return entries.map((entry) => {
      const isOpen = expanded.has(entry.path);
      const isSelected = selectedPath === entry.path;
      const isRenaming = renamingPath === entry.path;
      const isConfirmDel = confirmDeletePath === entry.path;

      if (isRenaming) {
        return (
          <form
            key={entry.path}
            onSubmit={handleRenameSubmit}
            style={{ paddingLeft: `${depth * 14 + 8}px` }}
            className="flex items-center gap-1 py-0.5 pr-1"
          >
            <input
              type="text"
              value={renameValue}
              onChange={(e) => setRenameValue(e.target.value)}
              autoFocus
              onKeyDown={(e) => {
                if (e.key === "Escape") setRenamingPath(null);
              }}
              className="min-w-0 flex-1 rounded border border-amber-500/60 bg-zinc-950 px-1.5 py-0.5 font-mono text-[11px] text-zinc-100 focus:outline-none"
            />
            <button
              type="submit"
              disabled={fsBusy}
              className="rounded p-0.5 text-emerald-400 hover:bg-zinc-800"
              title="Confirm rename"
            >
              <Check className="h-3 w-3" />
            </button>
            <button
              type="button"
              onClick={() => setRenamingPath(null)}
              className="rounded p-0.5 text-zinc-400 hover:bg-zinc-800"
              title="Cancel"
            >
              <X className="h-3 w-3" />
            </button>
          </form>
        );
      }

      const actions = (
        <div className="hidden shrink-0 items-center gap-0.5 group-hover:flex">
          {isConfirmDel ? (
            <>
              <button
                type="button"
                disabled={fsBusy}
                onClick={(e) => {
                  e.stopPropagation();
                  void handleDelete(entry.path);
                }}
                className="rounded bg-rose-600 px-1 py-0.5 text-[9px] font-semibold text-white hover:bg-rose-500"
                title="Confirm delete"
              >
                Del
              </button>
              <button
                type="button"
                onClick={(e) => {
                  e.stopPropagation();
                  setConfirmDeletePath(null);
                }}
                className="rounded p-0.5 text-zinc-400 hover:bg-zinc-700"
                title="Cancel"
              >
                <X className="h-3 w-3" />
              </button>
            </>
          ) : (
            <>
              <button
                type="button"
                onClick={(e) => {
                  e.stopPropagation();
                  setConfirmDeletePath(null);
                  setRenamingPath(entry.path);
                  setRenameValue(entry.path);
                }}
                className="rounded p-0.5 text-zinc-400 hover:bg-zinc-700 hover:text-zinc-100"
                title="Rename"
              >
                <Pencil className="h-3 w-3" />
              </button>
              <button
                type="button"
                onClick={(e) => {
                  e.stopPropagation();
                  setConfirmDeletePath(entry.path);
                }}
                className="rounded p-0.5 text-zinc-400 hover:bg-zinc-700 hover:text-rose-300"
                title="Delete"
              >
                <Trash2 className="h-3 w-3" />
              </button>
            </>
          )}
        </div>
      );

      if (entry.is_dir) {
        return (
          <div key={entry.path}>
            <div
              onClick={() => toggleDir(entry.path)}
              style={{ paddingLeft: `${depth * 14 + 8}px` }}
              className="group flex cursor-pointer items-center justify-between gap-1 rounded py-1 pr-1.5 text-left text-xs text-zinc-300 hover:bg-zinc-800/70"
            >
              <div className="flex min-w-0 items-center gap-1.5">
                {isOpen ? (
                  <ChevronDown className="h-3.5 w-3.5 shrink-0 text-zinc-500" />
                ) : (
                  <ChevronRight className="h-3.5 w-3.5 shrink-0 text-zinc-500" />
                )}
                {isOpen ? (
                  <FolderOpen className="h-3.5 w-3.5 shrink-0 text-amber-400/80" />
                ) : (
                  <Folder className="h-3.5 w-3.5 shrink-0 text-amber-400/70" />
                )}
                <span className="truncate">{entry.name}</span>
              </div>
              {actions}
            </div>
            {isOpen && renderTree(entry.path, depth + 1)}
          </div>
        );
      }

      return (
        <div
          key={entry.path}
          onClick={() => void openFile(entry.path)}
          style={{ paddingLeft: `${depth * 14 + 26}px` }}
          className={`group flex cursor-pointer items-center justify-between gap-1 rounded py-1 pr-1.5 text-left text-xs transition ${
            isSelected
              ? "bg-amber-500/15 text-amber-200"
              : "text-zinc-400 hover:bg-zinc-800/60 hover:text-zinc-200"
          }`}
        >
          <div className="flex min-w-0 items-center gap-1.5">
            <FileCode2 className="h-3.5 w-3.5 shrink-0 opacity-70" />
            <span className="truncate font-mono text-[11.5px]">{entry.name}</span>
          </div>
          {actions}
        </div>
      );
    });
  };

  return (
    <div className="flex min-h-0 min-w-0 flex-1 flex-col sm:flex-row overflow-hidden bg-zinc-950">
      {/* File Tree / Search Sidebar */}
      <div className="flex h-52 sm:h-auto sm:w-56 xl:w-64 shrink-0 flex-col border-b sm:border-b-0 sm:border-r border-zinc-800/80 bg-zinc-900/40">
        <div className="flex items-center justify-between border-b border-zinc-800/80 px-2 py-1.5">
          <div className="inline-flex rounded-md border border-zinc-800 bg-zinc-950 p-0.5 text-[11px]">
            <button
              type="button"
              onClick={() => setSidebarMode("files")}
              className={`rounded px-2 py-0.5 font-medium transition ${
                sidebarMode === "files"
                  ? "bg-zinc-800 text-zinc-100"
                  : "text-zinc-500 hover:text-zinc-300"
              }`}
            >
              Files
            </button>
            <button
              type="button"
              onClick={() => {
                setSidebarMode("search");
                window.setTimeout(() => searchInputRef.current?.focus(), 20);
              }}
              className={`inline-flex items-center gap-1 rounded px-2 py-0.5 font-medium transition ${
                sidebarMode === "search"
                  ? "bg-zinc-800 text-zinc-100"
                  : "text-zinc-500 hover:text-zinc-300"
              }`}
              title="Search across workspace (⌘⇧F)"
            >
              <Search className="h-3 w-3" />
              Search
            </button>
          </div>

          {sidebarMode === "files" && (
            <div className="flex items-center gap-0.5">
              <button
                type="button"
                onClick={() => {
                  setCreateKind((k) => (k === "file" ? null : "file"));
                  setCreatePath("");
                }}
                className={`rounded p-1 transition ${
                  createKind === "file"
                    ? "bg-amber-500/20 text-amber-300"
                    : "text-zinc-400 hover:bg-zinc-800 hover:text-zinc-100"
                }`}
                title="New file"
              >
                <FilePlus className="h-3.5 w-3.5" />
              </button>
              <button
                type="button"
                onClick={() => {
                  setCreateKind((k) => (k === "dir" ? null : "dir"));
                  setCreatePath("");
                }}
                className={`rounded p-1 transition ${
                  createKind === "dir"
                    ? "bg-amber-500/20 text-amber-300"
                    : "text-zinc-400 hover:bg-zinc-800 hover:text-zinc-100"
                }`}
                title="New folder"
              >
                <FolderPlus className="h-3.5 w-3.5" />
              </button>
              <button
                type="button"
                onClick={() => {
                  setDirMap({});
                  void loadDir(".");
                }}
                className="rounded p-1 text-zinc-400 hover:bg-zinc-800 hover:text-zinc-100"
                title="Refresh file tree"
              >
                <RefreshCw className={`h-3.5 w-3.5 ${loadingTree ? "animate-spin" : ""}`} />
              </button>
            </div>
          )}
        </div>

        {sidebarMode === "files" ? (
          <>
            {createKind && (
              <form
                onSubmit={handleCreateSubmit}
                className="border-b border-zinc-800/80 bg-zinc-950/80 p-2 space-y-1.5"
              >
                <div className="text-[10px] font-semibold uppercase tracking-wider text-amber-300">
                  {createKind === "file" ? "New File Path" : "New Folder Path"}
                </div>
                <div className="flex items-center gap-1">
                  <input
                    type="text"
                    value={createPath}
                    onChange={(e) => setCreatePath(e.target.value)}
                    placeholder={createKind === "file" ? "src/helper.ts" : "src/utils"}
                    autoFocus
                    onKeyDown={(e) => {
                      if (e.key === "Escape") setCreateKind(null);
                    }}
                    className="min-w-0 flex-1 rounded border border-zinc-700 bg-zinc-900 px-2 py-1 font-mono text-[11px] text-zinc-100 placeholder-zinc-500 focus:border-amber-500/60 focus:outline-none"
                  />
                  <button
                    type="submit"
                    disabled={fsBusy || !createPath.trim()}
                    className="rounded bg-amber-500 px-2 py-1 text-[11px] font-semibold text-zinc-950 hover:bg-amber-400 disabled:opacity-40"
                  >
                    Add
                  </button>
                </div>
              </form>
            )}

            <div className="flex-1 overflow-y-auto p-1.5 space-y-0.5">
              {renderTree(".", 0)}
              {!loadingTree && dirMap["."]?.length === 0 && (
                <p className="px-3 py-4 text-xs text-zinc-500">Workspace directory is empty.</p>
              )}
            </div>
          </>
        ) : (
          <div className="flex min-h-0 flex-1 flex-col">
            <div className="border-b border-zinc-800/80 p-2">
              <div className="relative">
                <Search className="pointer-events-none absolute left-2 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-zinc-500" />
                <input
                  ref={searchInputRef}
                  type="text"
                  value={searchQuery}
                  onChange={(e) => setSearchQuery(e.target.value)}
                  placeholder="Find in workspace…"
                  className="w-full rounded-md border border-zinc-800 bg-zinc-950 py-1 pl-7 pr-6 text-xs text-zinc-100 placeholder-zinc-500 focus:border-amber-500/60 focus:outline-none"
                />
                {searchQuery && (
                  <button
                    type="button"
                    onClick={() => setSearchQuery("")}
                    className="absolute right-1.5 top-1/2 -translate-y-1/2 text-zinc-500 hover:text-zinc-200"
                  >
                    <X className="h-3 w-3" />
                  </button>
                )}
              </div>
              <div className="mt-1 flex items-center justify-between text-[10px] text-zinc-500">
                <span>
                  {searching
                    ? "Searching…"
                    : searchQuery.trim().length < 2
                      ? "Type ≥2 chars · ⌘⇧F"
                      : `${searchMatches.length} match${searchMatches.length === 1 ? "" : "es"}${searchTruncated ? "+" : ""}`}
                </span>
              </div>
            </div>

            <div className="flex-1 overflow-y-auto p-1.5 space-y-2">
              {groupedSearchMatches.map(([filePath, matches]) => (
                <div key={filePath} className="space-y-0.5">
                  <div className="truncate px-1.5 text-[11px] font-semibold text-amber-300/90 font-mono">
                    {filePath}
                  </div>
                  {matches.map((m, idx) => (
                    <button
                      key={`${filePath}-${m.line}-${idx}`}
                      type="button"
                      onClick={() => void openFile(filePath)}
                      className={`flex w-full items-baseline gap-1.5 rounded px-1.5 py-0.5 text-left font-mono text-[11px] transition ${
                        selectedPath === filePath
                          ? "bg-amber-500/10 text-zinc-200"
                          : "text-zinc-400 hover:bg-zinc-800/70 hover:text-zinc-200"
                      }`}
                    >
                      <span className="shrink-0 text-[10px] text-zinc-500">:{m.line}</span>
                      <span className="truncate">{m.text}</span>
                    </button>
                  ))}
                </div>
              ))}
              {!searching && searchQuery.trim().length >= 2 && searchMatches.length === 0 && (
                <p className="px-2 py-4 text-center text-xs text-zinc-500">No matches found.</p>
              )}
            </div>
          </div>
        )}
      </div>

      {/* CodeMirror 6 Editor */}
      <div className="flex min-w-0 min-h-0 flex-1 flex-col">
        <div className="flex items-center justify-between gap-2 border-b border-zinc-800/80 bg-zinc-900/50 px-3 py-1.5">
          <div className="flex min-w-0 items-center gap-2">
            <span className="truncate font-mono text-xs text-zinc-200">
              {selectedPath ?? "Select a file, press ⌘P to quick-open, or ⌘⇧F to search"}
            </span>
            {isDirty && (
              <span className="rounded bg-amber-500/20 px-1.5 py-0.5 text-[10px] font-medium text-amber-300">
                Unsaved
              </span>
            )}
            {statusMsg && (
              <span className="text-[11px] text-emerald-400">{statusMsg}</span>
            )}
          </div>

          {selectedPath && !isBinary && (
            <button
              type="button"
              disabled={!isDirty || saving}
              onClick={() => void handleSave()}
              className="inline-flex items-center gap-1.5 rounded-md bg-amber-500 px-2.5 py-1 text-xs font-semibold text-zinc-950 hover:bg-amber-400 disabled:opacity-40"
            >
              <Save className="h-3.5 w-3.5" />
              {saving ? "Saving…" : "Save"}
            </button>
          )}
        </div>

        {error && (
          <div className="border-b border-rose-900/60 bg-rose-950/40 px-3 py-1.5 text-xs text-rose-200">
            {error}
          </div>
        )}

        <div className="min-h-0 flex-1 overflow-auto">
          {!selectedPath ? (
            <div className="flex h-full flex-col items-center justify-center gap-2 text-zinc-500">
              <FileCode2 className="h-7 w-7 opacity-40" />
              <p className="text-xs">
                Choose a file, press ⌘P to quick-open, or press ⌘⇧F to search workspace text.
              </p>
            </div>
          ) : loadingFile ? (
            <div className="flex h-full items-center justify-center text-xs text-zinc-500">
              Loading {selectedPath}…
            </div>
          ) : isBinary ? (
            <div className="flex h-full items-center justify-center text-xs text-zinc-400">
              Binary file cannot be edited in the text editor.
            </div>
          ) : (
            <CodeMirror
              value={content}
              height="100%"
              theme={oneDark}
              extensions={extensions}
              onChange={(val) => setContent(val)}
              className="h-full text-[13px]"
              basicSetup={{
                lineNumbers: true,
                highlightActiveLine: true,
                foldGutter: true,
              }}
            />
          )}
        </div>
      </div>
    </div>
  );
}
