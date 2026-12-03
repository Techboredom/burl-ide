import { useCallback, useEffect, useMemo, useState } from "react";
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
  ChevronDown,
  ChevronRight,
  FileCode2,
  Folder,
  FolderOpen,
  RefreshCw,
  Save,
} from "lucide-react";
import { api } from "../api";
import type { FileEntry } from "../types";

interface Props {
  jobId: string;
  openFileRequest?: { path: string; nonce: number } | null;
}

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

export function CodeExplorerPane({ jobId, openFileRequest }: Props) {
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

  useEffect(() => {
    setDirMap({});
    setExpanded(new Set(["."]));
    setSelectedPath(null);
    setContent("");
    setSavedContent("");
    setIsBinary(false);
    setError(null);
    void loadDir(".");
  }, [jobId, loadDir]);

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

  const renderTree = (dirPath: string, depth: number) => {
    const entries = dirMap[dirPath];
    if (!entries) return null;

    return entries.map((entry) => {
      const isOpen = expanded.has(entry.path);
      const isSelected = selectedPath === entry.path;

      if (entry.is_dir) {
        return (
          <div key={entry.path}>
            <button
              type="button"
              onClick={() => toggleDir(entry.path)}
              style={{ paddingLeft: `${depth * 14 + 8}px` }}
              className="flex w-full items-center gap-1.5 rounded py-1 pr-2 text-left text-xs text-zinc-300 hover:bg-zinc-800/70"
            >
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
            </button>
            {isOpen && renderTree(entry.path, depth + 1)}
          </div>
        );
      }

      return (
        <button
          key={entry.path}
          type="button"
          onClick={() => void openFile(entry.path)}
          style={{ paddingLeft: `${depth * 14 + 26}px` }}
          className={`flex w-full items-center gap-1.5 rounded py-1 pr-2 text-left text-xs transition ${
            isSelected
              ? "bg-amber-500/15 text-amber-200"
              : "text-zinc-400 hover:bg-zinc-800/60 hover:text-zinc-200"
          }`}
        >
          <FileCode2 className="h-3.5 w-3.5 shrink-0 opacity-70" />
          <span className="truncate font-mono text-[11.5px]">{entry.name}</span>
        </button>
      );
    });
  };

  return (
    <div className="flex min-h-0 min-w-0 flex-1 flex-col sm:flex-row overflow-hidden bg-zinc-950">
      {/* File Tree */}
      <div className="flex h-48 sm:h-auto sm:w-48 xl:w-56 shrink-0 flex-col border-b sm:border-b-0 sm:border-r border-zinc-800/80 bg-zinc-900/40">
        <div className="flex items-center justify-between border-b border-zinc-800/80 px-3 py-2">
          <span className="text-[11px] font-semibold uppercase tracking-wider text-zinc-400">
            Workspace Files
          </span>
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

        <div className="flex-1 overflow-y-auto p-1.5 space-y-0.5">
          {renderTree(".", 0)}
          {!loadingTree && dirMap["."]?.length === 0 && (
            <p className="px-3 py-4 text-xs text-zinc-500">Workspace directory is empty.</p>
          )}
        </div>
      </div>

      {/* CodeMirror 6 Editor */}
      <div className="flex min-w-0 min-h-0 flex-1 flex-col">
        <div className="flex items-center justify-between gap-2 border-b border-zinc-800/80 bg-zinc-900/50 px-3 py-1.5">
          <div className="flex min-w-0 items-center gap-2">
            <span className="truncate font-mono text-xs text-zinc-200">
              {selectedPath ?? "Select a file or press ⌘P to quick-open"}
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
              <p className="text-xs">Choose a file from the workspace tree or press ⌘P / Ctrl+P.</p>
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
