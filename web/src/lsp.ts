import { buildWsUrl, workspaceBasePath, type WorkspaceScope } from "./api";

export type LspLanguage = "rust" | "typescript" | "python" | "go";

export interface LspServerStatus {
  language: LspLanguage;
  available: boolean;
  server_name: string;
  binary?: string;
}

export interface LspPosition {
  line: number;
  character: number;
}

export interface LspRange {
  start: LspPosition;
  end: LspPosition;
}

export interface LspDiagnostic {
  range: LspRange;
  severity?: number; // 1 = Error, 2 = Warning, 3 = Info, 4 = Hint
  code?: string | number;
  source?: string;
  message: string;
}

export interface LspDefinitionTarget {
  path: string;
  line: number; // 0-indexed
  character: number; // 0-indexed
}

export function lspLanguageForPath(filePath: string): {
  language: LspLanguage;
  languageId: string;
} | null {
  const lower = filePath.toLowerCase();
  if (lower.endsWith(".rs")) return { language: "rust", languageId: "rust" };
  if (lower.endsWith(".tsx")) return { language: "typescript", languageId: "typescriptreact" };
  if (lower.endsWith(".ts")) return { language: "typescript", languageId: "typescript" };
  if (lower.endsWith(".jsx")) return { language: "typescript", languageId: "javascriptreact" };
  if (lower.endsWith(".js") || lower.endsWith(".mjs") || lower.endsWith(".cjs")) {
    return { language: "typescript", languageId: "javascript" };
  }
  if (lower.endsWith(".py")) return { language: "python", languageId: "python" };
  if (lower.endsWith(".go")) return { language: "go", languageId: "go" };
  return null;
}

export function toVirtualUri(relPath: string): string {
  const clean = relPath.replace(/^\/+/, "").replace(/\\/g, "/");
  return `file:///workspace/${clean}`;
}

export function fromVirtualUri(uri: string): string | null {
  const prefix = "file:///workspace/";
  if (!uri.startsWith(prefix)) return null;
  try {
    return decodeURIComponent(uri.slice(prefix.length));
  } catch {
    return uri.slice(prefix.length);
  }
}

interface PendingReq {
  resolve: (value: unknown) => void;
  reject: (err: Error) => void;
  timer: number;
}

export type DiagnosticsListener = (relPath: string, diagnostics: LspDiagnostic[]) => void;
export type StatusListener = (status: "connecting" | "ready" | "error" | "closed") => void;

export class LspClient {
  readonly target: string | WorkspaceScope;
  readonly language: LspLanguage;
  private ws: WebSocket | null = null;
  private nextId = 1;
  private pending = new Map<number, PendingReq>();
  private openVersions = new Map<string, number>();
  private diagnosticsByPath = new Map<string, LspDiagnostic[]>();
  private diagListeners = new Set<DiagnosticsListener>();
  private statusListeners = new Set<StatusListener>();
  private readyPromise: Promise<void> | null = null;
  private disposed = false;
  private status: "connecting" | "ready" | "error" | "closed" = "connecting";

  constructor(target: string | WorkspaceScope, language: LspLanguage) {
    this.target = target;
    this.language = language;
  }

  getStatus() {
    return this.status;
  }

  getDiagnostics(relPath: string): LspDiagnostic[] {
    return this.diagnosticsByPath.get(relPath) ?? [];
  }

  onDiagnostics(listener: DiagnosticsListener): () => void {
    this.diagListeners.add(listener);
    return () => this.diagListeners.delete(listener);
  }

  onStatus(listener: StatusListener): () => void {
    this.statusListeners.add(listener);
    return () => this.statusListeners.delete(listener);
  }

  private setStatus(next: "connecting" | "ready" | "error" | "closed") {
    this.status = next;
    for (const cb of this.statusListeners) cb(next);
  }

  connect(): Promise<void> {
    if (this.readyPromise) return this.readyPromise;
    this.setStatus("connecting");

    this.readyPromise = new Promise<void>((resolve, reject) => {
      const ws = new WebSocket(
        buildWsUrl(`${workspaceBasePath(this.target)}/lsp/${encodeURIComponent(this.language)}`)
      );
      this.ws = ws;

      let settled = false;

      ws.onopen = async () => {
        if (this.disposed) {
          ws.close();
          return;
        }
        try {
          await this.sendRequest(
            "initialize",
            {
              processId: null,
              clientInfo: { name: "Burl Web IDE", version: "1.0.0" },
              rootUri: "file:///workspace",
              workspaceFolders: [{ uri: "file:///workspace", name: "workspace" }],
              capabilities: {
                textDocument: {
                  synchronization: {
                    dynamicRegistration: false,
                    willSave: false,
                    didSave: true,
                  },
                  hover: {
                    contentFormat: ["markdown", "plaintext"],
                  },
                  definition: {
                    linkSupport: true,
                  },
                  publishDiagnostics: {
                    relatedInformation: true,
                  },
                },
              },
            },
            15000
          );
          this.sendNotification("initialized", {});
          this.setStatus("ready");
          settled = true;
          resolve();
        } catch (err) {
          this.readyPromise = null;
          this.openVersions.clear();
          this.setStatus("error");
          if (!settled) {
            settled = true;
            reject(err instanceof Error ? err : new Error("LSP initialize failed"));
          }
        }
      };

      ws.onmessage = (ev) => {
        if (typeof ev.data !== "string") return;
        let msg: Record<string, unknown>;
        try {
          msg = JSON.parse(ev.data) as Record<string, unknown>;
        } catch {
          return;
        }

        // Response to a client request
        if (typeof msg.id === "number" && !msg.method) {
          const entry = this.pending.get(msg.id);
          if (entry) {
            this.pending.delete(msg.id);
            window.clearTimeout(entry.timer);
            if (msg.error && typeof msg.error === "object") {
              const errMsg =
                (msg.error as { message?: string }).message ?? "LSP request failed";
              entry.reject(new Error(errMsg));
            } else {
              entry.resolve(msg.result);
            }
          }
          return;
        }

        // Server-initiated request (e.g. workspace/configuration or client/registerCapability)
        if (typeof msg.id !== "undefined" && typeof msg.method === "string") {
          this.sendRaw({ jsonrpc: "2.0", id: msg.id, result: null });
          return;
        }

        // Server notification
        if (msg.method === "textDocument/publishDiagnostics" && msg.params) {
          const params = msg.params as { uri?: string; diagnostics?: LspDiagnostic[] };
          if (typeof params.uri === "string" && Array.isArray(params.diagnostics)) {
            const rel = fromVirtualUri(params.uri);
            if (rel) {
              this.diagnosticsByPath.set(rel, params.diagnostics);
              for (const cb of this.diagListeners) {
                cb(rel, params.diagnostics);
              }
            }
          }
        }
      };

      ws.onerror = () => {
        this.readyPromise = null;
        this.openVersions.clear();
        this.setStatus("error");
        if (!settled) {
          settled = true;
          reject(new Error(`LSP WebSocket error (${this.language})`));
        }
      };

      ws.onclose = () => {
        this.readyPromise = null;
        this.openVersions.clear();
        this.failPending("LSP connection closed");
        if (!this.disposed) {
          this.setStatus("closed");
        }
        if (!settled) {
          settled = true;
          reject(new Error(`LSP connection closed (${this.language})`));
        }
      };
    });

    return this.readyPromise;
  }

  private failPending(reason: string) {
    for (const [, p] of this.pending) {
      window.clearTimeout(p.timer);
      p.reject(new Error(reason));
    }
    this.pending.clear();
  }

  private sendRaw(payload: unknown) {
    if (this.ws && this.ws.readyState === WebSocket.OPEN) {
      this.ws.send(JSON.stringify(payload));
    }
  }

  private sendNotification(method: string, params: unknown) {
    this.sendRaw({ jsonrpc: "2.0", method, params });
  }

  private sendRequest(method: string, params: unknown, timeoutMs = 8000): Promise<unknown> {
    return new Promise((resolve, reject) => {
      if (!this.ws || this.ws.readyState !== WebSocket.OPEN) {
        reject(new Error("LSP WebSocket not connected"));
        return;
      }
      const id = this.nextId++;
      const timer = window.setTimeout(() => {
        this.pending.delete(id);
        reject(new Error(`LSP request '${method}' timed out`));
      }, timeoutMs);
      this.pending.set(id, { resolve, reject, timer });
      this.sendRaw({ jsonrpc: "2.0", id, method, params });
    });
  }

  async didOpen(relPath: string, languageId: string, text: string) {
    await this.connect();
    const uri = toVirtualUri(relPath);
    if (this.openVersions.has(relPath)) {
      await this.didChange(relPath, text);
      return;
    }
    this.openVersions.set(relPath, 1);
    this.sendNotification("textDocument/didOpen", {
      textDocument: { uri, languageId, version: 1, text },
    });
  }

  async didChange(relPath: string, text: string) {
    if (this.status !== "ready") return;
    const prev = this.openVersions.get(relPath);
    if (prev == null) return;
    const next = prev + 1;
    this.openVersions.set(relPath, next);
    this.sendNotification("textDocument/didChange", {
      textDocument: { uri: toVirtualUri(relPath), version: next },
      contentChanges: [{ text }],
    });
  }

  didSave(relPath: string, text: string) {
    if (this.status !== "ready" || !this.openVersions.has(relPath)) return;
    this.sendNotification("textDocument/didSave", {
      textDocument: { uri: toVirtualUri(relPath) },
      text,
    });
  }

  didClose(relPath: string) {
    if (this.status !== "ready" || !this.openVersions.has(relPath)) return;
    this.openVersions.delete(relPath);
    this.sendNotification("textDocument/didClose", {
      textDocument: { uri: toVirtualUri(relPath) },
    });
  }

  async hover(relPath: string, line: number, character: number): Promise<string | null> {
    if (this.status !== "ready") return null;
    try {
      const res = (await this.sendRequest(
        "textDocument/hover",
        {
          textDocument: { uri: toVirtualUri(relPath) },
          position: { line, character },
        },
        4000
      )) as { contents?: unknown } | null;
      if (!res || !res.contents) return null;
      return formatHoverContents(res.contents);
    } catch {
      return null;
    }
  }

  async definition(
    relPath: string,
    line: number,
    character: number
  ): Promise<LspDefinitionTarget | null> {
    if (this.status !== "ready") return null;
    try {
      const res = await this.sendRequest(
        "textDocument/definition",
        {
          textDocument: { uri: toVirtualUri(relPath) },
          position: { line, character },
        },
        4000
      );
      if (!res) return null;
      const items = Array.isArray(res) ? res : [res];
      for (const item of items) {
        if (!item || typeof item !== "object") continue;
        const rec = item as Record<string, unknown>;
        // Location: { uri, range }
        if (typeof rec.uri === "string" && rec.range && typeof rec.range === "object") {
          const path = fromVirtualUri(rec.uri);
          const start = (rec.range as LspRange).start;
          if (path && start) {
            return { path, line: start.line, character: start.character };
          }
        }
        // LocationLink: { targetUri, targetSelectionRange | targetRange }
        if (typeof rec.targetUri === "string") {
          const path = fromVirtualUri(rec.targetUri);
          const range = (rec.targetSelectionRange ?? rec.targetRange) as LspRange | undefined;
          if (path && range?.start) {
            return { path, line: range.start.line, character: range.start.character };
          }
        }
      }
      return null;
    } catch {
      return null;
    }
  }

  dispose() {
    this.disposed = true;
    this.failPending("LSP client disposed");
    if (this.ws) {
      try {
        this.ws.close();
      } catch {
        // ignore
      }
      this.ws = null;
    }
    this.openVersions.clear();
  }
}

function formatHoverContents(contents: unknown): string | null {
  if (typeof contents === "string") {
    return contents.trim() || null;
  }
  if (Array.isArray(contents)) {
    const parts = contents
      .map((item) => formatHoverContents(item))
      .filter((s): s is string => Boolean(s));
    return parts.length > 0 ? parts.join("\n\n") : null;
  }
  if (contents && typeof contents === "object") {
    const rec = contents as { value?: unknown; language?: unknown };
    if (typeof rec.value === "string") {
      return rec.value.trim() || null;
    }
  }
  return null;
}
