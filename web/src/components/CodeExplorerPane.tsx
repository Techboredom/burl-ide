import { useCallback, useEffect, useMemo, useRef, useState, type FormEvent } from "react";
import CodeMirror, { type ReactCodeMirrorRef } from "@uiw/react-codemirror";
import { oneDark } from "@codemirror/theme-one-dark";
import { lintGutter, setDiagnostics, type Diagnostic } from "@codemirror/lint";
import { EditorView, hoverTooltip, keymap } from "@codemirror/view";
import { rust } from "@codemirror/lang-rust";
import { javascript } from "@codemirror/lang-javascript";
import { json } from "@codemirror/lang-json";
import { markdown } from "@codemirror/lang-markdown";
import { python } from "@codemirror/lang-python";
import { css } from "@codemirror/lang-css";
import { html } from "@codemirror/lang-html";
import {
  AlertCircle,
  AlertTriangle,
  Check,
  ChevronDown,
  ChevronRight,
  Cpu,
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
import { api, type WorkspaceScope } from "../api";
import {
  LspClient,
  lspLanguageForPath,
  type LspDiagnostic,
  type LspLanguage,
  type LspServerStatus,
} from "../lsp";
import type { FileEntry, WorkspaceSearchMatch } from "../types";

interface Props {
  jobId?: string;
  repoId?: string;
  projectId?: string;
  readOnly?: boolean;
  activeJob?: boolean;
  openFileRequest?: { path: string; nonce: number } | null;
  searchFocusNonce?: number;
  onDirtyChange?: (dirty: boolean) => void;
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

export function CodeExplorerPane({
  jobId,
  repoId,
  projectId,
  readOnly = false,
  activeJob = false,
  openFileRequest,
  searchFocusNonce,
  onDirtyChange,
}: Props) {
  const target = useMemo<WorkspaceScope>(
    () =>
      projectId
        ? { kind: "project", id: projectId }
        : repoId
          ? { kind: "repo", id: repoId }
          : { kind: "job", id: jobId ?? "" },
    [jobId, repoId, projectId]
  );
  const targetKey = `${target.kind}:${target.id}`;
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
  const [externalChange, setExternalChange] = useState(false);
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

  // Phase 17B: Per-Workspace LSP Code Intelligence state
  const cmRef = useRef<ReactCodeMirrorRef | null>(null);
  const lspClientsRef = useRef<Map<LspLanguage, LspClient>>(new Map());
  const lspChangeTimerRef = useRef<number | null>(null);
  const pendingJumpRef = useRef<{ path: string; line: number; character: number } | null>(null);
  const [lspSupported, setLspSupported] = useState(false);
  const [lspServers, setLspServers] = useState<LspServerStatus[]>([]);
  const [lspConnState, setLspConnState] = useState<
    "idle" | "connecting" | "ready" | "unavailable" | "error"
  >("idle");
  const [activeDiags, setActiveDiags] = useState<LspDiagnostic[]>([]);
  const [showProblems, setShowProblems] = useState(false);

  const isDirty = selectedPath !== null && !isBinary && content !== savedContent;

  useEffect(() => {
    onDirtyChange?.(isDirty);
    return () => onDirtyChange?.(false);
  }, [isDirty, onDirtyChange]);

  const loadDir = useCallback(
    async (dirPath: string, opts?: { silent?: boolean }) => {
      if (!target.id) return;
      const silent = Boolean(opts?.silent);
      if (!silent) {
        setLoadingTree(true);
        setError(null);
      }
      try {
        const entries = await api.listFiles(target, dirPath);
        setDirMap((prev) => ({ ...prev, [dirPath]: entries }));
      } catch (err) {
        if (!silent) {
          setError(err instanceof Error ? err.message : "Failed to list workspace files");
        }
      } finally {
        if (!silent) {
          setLoadingTree(false);
        }
      }
    },
    [target]
  );

  const refreshExpandedDirs = useCallback(
    async (opts?: { silent?: boolean }) => {
      const dirs = Array.from(expanded);
      if (!dirs.includes(".")) dirs.unshift(".");
      await Promise.all(dirs.map((d) => loadDir(d, opts)));
    },
    [expanded, loadDir]
  );

  useEffect(() => {
    setDirMap({});
    setExpanded(new Set(["."]));
    setSelectedPath(null);
    setContent("");
    setSavedContent("");
    setExternalChange(false);
    setIsBinary(false);
    setSearchMatches([]);
    setCreateKind(null);
    setRenamingPath(null);
    setConfirmDeletePath(null);
    void loadDir(".");
  }, [targetKey, loadDir]);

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
        const res = await api.searchFiles(target, trimmed, 200);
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
  }, [target, sidebarMode, searchQuery]);

  const jumpToPosition = useCallback((lineZeroBased: number, characterZeroBased: number) => {
    const view = cmRef.current?.view;
    if (!view) return false;
    const totalLines = view.state.doc.lines;
    const clampedLine = Math.max(1, Math.min(totalLines, lineZeroBased + 1));
    const lineInfo = view.state.doc.line(clampedLine);
    const pos = Math.min(lineInfo.to, lineInfo.from + Math.max(0, characterZeroBased));
    view.dispatch({
      selection: { anchor: pos },
      effects: EditorView.scrollIntoView(pos, { y: "center" }),
    });
    view.focus();
    return true;
  }, []);

  const openFile = useCallback(
    async (filePath: string, jump?: { line: number; character: number }) => {
      if (jump) {
        pendingJumpRef.current = { path: filePath, line: jump.line, character: jump.character };
      }
      if (filePath === selectedPath && jump && !loadingFile) {
        if (jumpToPosition(jump.line, jump.character)) {
          pendingJumpRef.current = null;
        }
        return;
      }
      setSelectedPath(filePath);
      setExternalChange(false);
      setLoadingFile(true);
      setError(null);
      setStatusMsg(null);
      try {
        const res = await api.readFile(target, filePath);
        setIsBinary(res.is_binary);
        setContent(res.content);
        setSavedContent(res.content);
      } catch (err) {
        setError(err instanceof Error ? err.message : "Failed to read file");
      } finally {
        setLoadingFile(false);
      }
    },
    [target, selectedPath, loadingFile, jumpToPosition]
  );

  // Apply deferred go-to-definition / search jump once the target file finishes rendering
  useEffect(() => {
    const pending = pendingJumpRef.current;
    if (!pending || loadingFile || isBinary || selectedPath !== pending.path) return;
    const timer = window.setTimeout(() => {
      if (jumpToPosition(pending.line, pending.character)) {
        pendingJumpRef.current = null;
      }
    }, 30);
    return () => window.clearTimeout(timer);
  }, [selectedPath, loadingFile, isBinary, content, jumpToPosition]);

  // Discover available LSP servers for this job & dispose sessions on job switch/unmount
  useEffect(() => {
    let cancelled = false;
    const clients = lspClientsRef.current;
    for (const c of clients.values()) c.dispose();
    clients.clear();
    setActiveDiags([]);
    setLspConnState("idle");

    if (!target.id || readOnly) {
      setLspSupported(false);
      setLspServers([]);
      return;
    }

    api
      .getLspStatus(target)
      .then((res) => {
        if (cancelled) return;
        setLspSupported(res.supported);
        setLspServers(res.servers);
      })
      .catch(() => {
        if (!cancelled) {
          setLspSupported(false);
          setLspServers([]);
        }
      });

    return () => {
      cancelled = true;
      if (lspChangeTimerRef.current !== null) {
        window.clearTimeout(lspChangeTimerRef.current);
      }
      for (const c of clients.values()) c.dispose();
      clients.clear();
    };
  }, [target, readOnly]);

  const applyDiagnosticsToEditor = useCallback((diags: LspDiagnostic[]) => {
    const view = cmRef.current?.view;
    if (!view) return;
    const doc = view.state.doc;
    const cmDiags: Diagnostic[] = [];
    for (const d of diags) {
      if (doc.lines === 0) break;
      const startLineNum = Math.max(1, Math.min(doc.lines, (d.range?.start?.line ?? 0) + 1));
      const endLineNum = Math.max(1, Math.min(doc.lines, (d.range?.end?.line ?? startLineNum - 1) + 1));
      const sLine = doc.line(startLineNum);
      const eLine = doc.line(endLineNum);
      const from = Math.min(sLine.to, sLine.from + Math.max(0, d.range?.start?.character ?? 0));
      let to = Math.min(eLine.to, eLine.from + Math.max(0, d.range?.end?.character ?? 0));
      if (to <= from) {
        to = Math.min(doc.length, from + 1);
      }
      const severity: Diagnostic["severity"] =
        d.severity === 1 ? "error" : d.severity === 2 ? "warning" : "info";
      cmDiags.push({
        from,
        to,
        severity,
        source: d.source,
        message: d.code != null ? `[${d.code}] ${d.message}` : d.message,
      });
    }
    view.dispatch(setDiagnostics(view.state, cmDiags));
  }, []);

  const savedContentRef = useRef(savedContent);
  savedContentRef.current = savedContent;

  // Connect LSP and sync document lifecycle when active file changes
  useEffect(() => {
    if (!selectedPath || loadingFile || isBinary) {
      setActiveDiags([]);
      setLspConnState("idle");
      return;
    }
    const langInfo = lspLanguageForPath(selectedPath);
    if (!langInfo || !lspSupported) {
      setActiveDiags([]);
      setLspConnState("idle");
      return;
    }
    const srv = lspServers.find((s) => s.language === langInfo.language);
    if (!srv?.available) {
      setActiveDiags([]);
      setLspConnState("unavailable");
      return;
    }

    let client = lspClientsRef.current.get(langInfo.language);
    if (!client) {
      client = new LspClient(target, langInfo.language);
      lspClientsRef.current.set(langInfo.language, client);
    }

    const activeClient = client;
    setLspConnState(activeClient.getStatus() === "ready" ? "ready" : "connecting");

    const unsubStatus = activeClient.onStatus((st) => {
      if (st === "ready") setLspConnState("ready");
      else if (st === "connecting") setLspConnState("connecting");
      else setLspConnState("error");
    });

    const unsubDiag = activeClient.onDiagnostics((relPath, diags) => {
      if (relPath === selectedPath) {
        setActiveDiags(diags);
        applyDiagnosticsToEditor(diags);
      }
    });

    const existing = activeClient.getDiagnostics(selectedPath);
    setActiveDiags(existing);
    window.setTimeout(() => applyDiagnosticsToEditor(existing), 40);

    void activeClient
      .didOpen(selectedPath, langInfo.languageId, savedContentRef.current)
      .catch(() => setLspConnState("error"));

    return () => {
      activeClient.didClose(selectedPath);
      unsubStatus();
      unsubDiag();
    };
  }, [
    target,
    selectedPath,
    loadingFile,
    isBinary,
    lspSupported,
    lspServers,
    applyDiagnosticsToEditor,
  ]);

  // Support external Quick File Finder (Cmd+P) jump requests
  useEffect(() => {
    if (!openFileRequest?.path) return;
    void openFile(openFileRequest.path);
  }, [openFileRequest, openFile]);

  const toggleDir = (dirPath: string) => {
    const isOpening = !expanded.has(dirPath);
    setExpanded((prev) => {
      const next = new Set(prev);
      if (next.has(dirPath)) {
        next.delete(dirPath);
      } else {
        next.add(dirPath);
      }
      return next;
    });
    if (isOpening && !dirMap[dirPath]) {
      void loadDir(dirPath);
    }
  };

  const handleSave = useCallback(async () => {
    if (readOnly || !selectedPath || isBinary || !isDirty) return;
    if (
      externalChange &&
      !window.confirm(
        "The running job has modified this file on disk. Save anyway and overwrite the job's changes?"
      )
    ) {
      return;
    }
    setSaving(true);
    setError(null);
    try {
      await api.writeFile(target, selectedPath, content);
      setSavedContent(content);
      setExternalChange(false);
      const langInfo = lspLanguageForPath(selectedPath);
      if (langInfo) {
        lspClientsRef.current.get(langInfo.language)?.didSave(selectedPath, content);
      }
      setStatusMsg("Saved");
      window.setTimeout(() => setStatusMsg(null), 1800);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to save file");
    } finally {
      setSaving(false);
    }
  }, [readOnly, target, selectedPath, isBinary, isDirty, externalChange, content]);

  const handleCreateSubmit = async (e: FormEvent) => {
    e.preventDefault();
    if (readOnly) return;
    const targetPath = createPath.trim().replace(/^\/+/, "");
    if (!targetPath || !createKind) return;
    setFsBusy(true);
    setError(null);
    try {
      if (createKind === "dir") {
        await api.createDirectory(target, targetPath);
      } else {
        await api.writeFile(target, targetPath, "");
      }
      setCreateKind(null);
      setCreatePath("");
      const parent = parentDirOf(targetPath);
      setExpanded((prev) => new Set(prev).add(".").add(parent));
      await loadDir(".");
      if (parent !== ".") {
        await loadDir(parent);
      }
      if (createKind === "file") {
        await openFile(targetPath);
      }
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to create path");
    } finally {
      setFsBusy(false);
    }
  };

  const handleRenameSubmit = async (e: FormEvent) => {
    e.preventDefault();
    if (readOnly || !renamingPath) return;
    const to = renameValue.trim().replace(/^\/+/, "");
    if (!to || to === renamingPath) {
      setRenamingPath(null);
      return;
    }
    setFsBusy(true);
    setError(null);
    try {
      await api.renamePath(target, renamingPath, to);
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
    if (readOnly) return;
    setFsBusy(true);
    setError(null);
    try {
      await api.deletePath(target, targetPath);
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

  const savingRef = useRef(saving);
  savingRef.current = saving;
  const prevActiveJobRef = useRef(activeJob);

  // Live-reload the open file while a background job is running. If the user
  // has unsaved changes, flag the external change instead of clobbering edits.
  useEffect(() => {
    if (!activeJob || readOnly || !selectedPath) return undefined;
    let cancelled = false;
    let inFlight = false;
    const timer = window.setInterval(async () => {
      if (inFlight || savingRef.current || document.hidden) return;
      inFlight = true;
      try {
        const res = await api.readFile(target, selectedPath);
        if (cancelled || savingRef.current) return;
        if (res.is_binary) return;
        if (res.content === savedContent) {
          setExternalChange(false);
          return;
        }
        if (isDirty) {
          setExternalChange(true);
          return;
        }
        setContent(res.content);
        setSavedContent(res.content);
        setExternalChange(false);
        const langInfo = lspLanguageForPath(selectedPath);
        if (langInfo) {
          lspClientsRef.current.get(langInfo.language)?.didChange(selectedPath, res.content);
        }
      } catch (err) {
        if (!cancelled && err instanceof Error && /not found|404/i.test(err.message)) {
          setStatusMsg("File was removed or moved by the running job");
        }
      } finally {
        inFlight = false;
      }
    }, 4000);
    return () => {
      cancelled = true;
      window.clearInterval(timer);
    };
  }, [activeJob, readOnly, selectedPath, target, isDirty, savedContent]);

  // Refresh all expanded directories silently while jobs run so files created in
  // root or subdirectories appear without clearing errors or spinning the toolbar icon.
  useEffect(() => {
    const wasActive = prevActiveJobRef.current;
    prevActiveJobRef.current = activeJob;
    if (!activeJob) {
      if (wasActive) {
        void refreshExpandedDirs({ silent: true });
      }
      return undefined;
    }
    let inFlight = false;
    const timer = window.setInterval(() => {
      if (inFlight || document.hidden) return;
      inFlight = true;
      void refreshExpandedDirs({ silent: true }).finally(() => {
        inFlight = false;
      });
    }, 5000);
    return () => window.clearInterval(timer);
  }, [activeJob, refreshExpandedDirs]);

  const triggerGotoDefinition = useCallback(
    async (view: EditorView, pos: number) => {
      if (!selectedPath) return;
      const langInfo = lspLanguageForPath(selectedPath);
      if (!langInfo) return;
      const client = lspClientsRef.current.get(langInfo.language);
      if (!client || client.getStatus() !== "ready") return;
      const line = view.state.doc.lineAt(pos);
      const target = await client.definition(selectedPath, line.number - 1, pos - line.from);
      if (!target) {
        setStatusMsg("No definition found");
        window.setTimeout(() => setStatusMsg(null), 1500);
        return;
      }
      await openFile(target.path, { line: target.line, character: target.character });
    },
    [selectedPath, openFile]
  );

  const extensions = useMemo(() => {
    if (!selectedPath) return [];
    const base = languageExtensionFor(selectedPath);
    const langInfo = lspLanguageForPath(selectedPath);
    if (!langInfo) return base;

    const lspHover = hoverTooltip(
      async (view, pos) => {
        const client = lspClientsRef.current.get(langInfo.language);
        if (!client || client.getStatus() !== "ready") return null;
        const line = view.state.doc.lineAt(pos);
        const text = await client.hover(selectedPath, line.number - 1, pos - line.from);
        if (!text) return null;
        return {
          pos,
          above: true,
          create() {
            const dom = document.createElement("div");
            dom.className =
              "max-w-lg max-h-64 overflow-auto rounded-md border border-zinc-700 bg-zinc-900 px-2.5 py-1.5 font-mono text-[11px] leading-relaxed text-zinc-200 shadow-xl whitespace-pre-wrap";
            dom.textContent = text;
            return { dom };
          },
        };
      },
      { hoverTime: 350 }
    );

    const lspGotoKeymap = keymap.of([
      {
        key: "F12",
        run: (view) => {
          void triggerGotoDefinition(view, view.state.selection.main.head);
          return true;
        },
      },
    ]);

    const lspCmdClick = EditorView.domEventHandlers({
      click: (event, view) => {
        if (!(event.metaKey || event.ctrlKey)) return false;
        const pos = view.posAtCoords({ x: event.clientX, y: event.clientY });
        if (pos == null) return false;
        event.preventDefault();
        void triggerGotoDefinition(view, pos);
        return true;
      },
    });

    return [...base, lintGutter(), lspHover, lspGotoKeymap, lspCmdClick];
  }, [selectedPath, triggerGotoDefinition]);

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

      const actions = readOnly ? null : (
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
              {!readOnly && (
                <>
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
                </>
              )}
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
                      onClick={() => void openFile(filePath, { line: Math.max(0, m.line - 1), character: 0 })}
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
            {activeJob && (
              <span
                className="inline-flex items-center gap-1.5 rounded border border-emerald-800/60 bg-emerald-950/40 px-2 py-0.5 font-mono text-[10.5px] text-emerald-300"
                title="Agent job is running in the background — files refresh live"
              >
                <span className="h-1.5 w-1.5 rounded-full bg-emerald-400 animate-pulse" />
                Running
              </span>
            )}
          </div>

          <div className="flex shrink-0 items-center gap-2">
            {selectedPath && !isBinary && lspConnState !== "idle" && (() => {
              const langInfo = lspLanguageForPath(selectedPath);
              const srv = langInfo
                ? lspServers.find((s) => s.language === langInfo.language)
                : undefined;
              const errCount = activeDiags.filter((d) => d.severity === 1).length;
              const warnCount = activeDiags.filter((d) => d.severity === 2).length;
              return (
                <>
                  {lspConnState === "ready" && (
                    <button
                      type="button"
                      onClick={() => setShowProblems((v) => !v)}
                      className={`inline-flex items-center gap-1.5 rounded-md border px-2 py-0.5 text-[11px] font-mono transition ${
                        errCount > 0
                          ? "border-rose-800/70 bg-rose-950/50 text-rose-300 hover:bg-rose-950/80"
                          : warnCount > 0
                            ? "border-amber-800/70 bg-amber-950/50 text-amber-300 hover:bg-amber-950/80"
                            : "border-emerald-800/60 bg-emerald-950/40 text-emerald-300 hover:bg-emerald-950/70"
                      }`}
                      title="Toggle LSP diagnostics panel · Hover for docs · F12 / ⌘-Click for Go to Definition"
                    >
                      <Cpu className="h-3 w-3" />
                      <span>{srv?.server_name ?? langInfo?.language}</span>
                      {errCount > 0 && (
                        <span className="inline-flex items-center gap-0.5 text-rose-300">
                          <AlertCircle className="h-3 w-3" />
                          {errCount}
                        </span>
                      )}
                      {warnCount > 0 && (
                        <span className="inline-flex items-center gap-0.5 text-amber-300">
                          <AlertTriangle className="h-3 w-3" />
                          {warnCount}
                        </span>
                      )}
                    </button>
                  )}
                  {lspConnState === "connecting" && (
                    <span className="inline-flex items-center gap-1 rounded-md border border-sky-800/60 bg-sky-950/40 px-2 py-0.5 font-mono text-[10.5px] text-sky-300">
                      <Cpu className="h-3 w-3 animate-pulse" />
                      LSP…
                    </span>
                  )}
                  {lspConnState === "unavailable" && (
                    <span
                      className="inline-flex items-center gap-1 rounded-md border border-zinc-800 bg-zinc-900/70 px-2 py-0.5 font-mono text-[10.5px] text-zinc-500"
                      title={`Install ${srv?.server_name ?? "language server"} on host for live diagnostics, hover docs, and Go to Definition`}
                    >
                      <Cpu className="h-3 w-3" />
                      {srv?.server_name ?? "LSP"} not installed
                    </span>
                  )}
                </>
              );
            })()}
            {selectedPath && !isBinary && !readOnly && (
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
            {selectedPath && !isBinary && readOnly && (
              <span className="rounded bg-zinc-800 px-2 py-0.5 text-[10px] text-zinc-400">
                Read-only
              </span>
            )}
          </div>
        </div>

        {externalChange && (
          <div className="flex flex-wrap items-center justify-between gap-2 border-b border-amber-700/50 bg-amber-950/50 px-3 py-1.5 text-xs text-amber-200">
            <span>
              This file was changed by the running job. Reload it to pick up the latest
              version — your unsaved edits will be replaced.
            </span>
            <button
              type="button"
              onClick={() => {
                if (selectedPath) void openFile(selectedPath);
                setExternalChange(false);
              }}
              className="inline-flex items-center gap-1 rounded-md border border-amber-500/50 bg-amber-500/15 px-2.5 py-1 text-[11px] font-semibold text-amber-200 hover:bg-amber-500/25"
            >
              <RefreshCw className="h-3 w-3" />
              Reload file
            </button>
          </div>
        )}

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
              ref={cmRef}
              value={content}
              readOnly={readOnly}
              editable={!readOnly}
              height="100%"
              theme={oneDark}
              extensions={extensions}
              onChange={(val) => {
                setContent(val);
                if (selectedPath) {
                  const langInfo = lspLanguageForPath(selectedPath);
                  if (langInfo) {
                    if (lspChangeTimerRef.current !== null) {
                      window.clearTimeout(lspChangeTimerRef.current);
                    }
                    const pathSnapshot = selectedPath;
                    lspChangeTimerRef.current = window.setTimeout(() => {
                      void lspClientsRef.current
                        .get(langInfo.language)
                        ?.didChange(pathSnapshot, val);
                    }, 250);
                  }
                }
              }}
              className="h-full text-[13px]"
              basicSetup={{
                lineNumbers: true,
                highlightActiveLine: true,
                foldGutter: true,
              }}
            />
          )}
        </div>

        {showProblems && selectedPath && !isBinary && (
          <div className="max-h-44 shrink-0 overflow-y-auto border-t border-zinc-800 bg-zinc-950/95">
            <div className="flex items-center justify-between border-b border-zinc-800/80 px-3 py-1 text-[10.5px] font-semibold uppercase tracking-wider text-zinc-400">
              <span>
                Problems · {selectedPath} ({activeDiags.length})
              </span>
              <span className="font-normal normal-case text-zinc-500">
                Hover for docs · F12 / ⌘-Click for definition
              </span>
            </div>
            {activeDiags.length === 0 ? (
              <div className="px-3 py-2 text-xs text-emerald-400/90">
                No diagnostics reported for this file.
              </div>
            ) : (
              <div className="divide-y divide-zinc-800/60">
                {activeDiags.map((d, i) => {
                  const isErr = d.severity === 1;
                  const isWarn = d.severity === 2;
                  const ln = (d.range?.start?.line ?? 0) + 1;
                  const col = (d.range?.start?.character ?? 0) + 1;
                  return (
                    <button
                      key={`${ln}-${col}-${i}`}
                      type="button"
                      onClick={() =>
                        jumpToPosition(d.range?.start?.line ?? 0, d.range?.start?.character ?? 0)
                      }
                      className="flex w-full items-start gap-2 px-3 py-1.5 text-left text-xs hover:bg-zinc-900"
                    >
                      {isErr ? (
                        <AlertCircle className="mt-0.5 h-3.5 w-3.5 shrink-0 text-rose-400" />
                      ) : isWarn ? (
                        <AlertTriangle className="mt-0.5 h-3.5 w-3.5 shrink-0 text-amber-400" />
                      ) : (
                        <Cpu className="mt-0.5 h-3.5 w-3.5 shrink-0 text-sky-400" />
                      )}
                      <span className="shrink-0 font-mono text-[11px] text-zinc-500">
                        {ln}:{col}
                      </span>
                      <span className="min-w-0 flex-1 text-zinc-200">{d.message}</span>
                      {d.code != null && (
                        <span className="shrink-0 rounded bg-zinc-800 px-1.5 py-0.5 font-mono text-[10px] text-zinc-400">
                          {String(d.code)}
                        </span>
                      )}
                    </button>
                  );
                })}
              </div>
            )}
          </div>
        )}
      </div>
    </div>
  );
}
