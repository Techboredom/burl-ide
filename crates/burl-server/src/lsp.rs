use axum::extract::ws::{Message as WsMessage, WebSocket};
use burl_core::{BurlError, Result, CONTROL_PLANE_SECRET_ENVS};
use futures_util::{SinkExt, StreamExt};
use serde::Serialize;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

const VIRTUAL_WORKSPACE_URI: &str = "file:///workspace";
const MAX_LSP_FRAME_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LspLanguage {
    Rust,
    TypeScript,
    Python,
    Go,
}

impl LspLanguage {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "rust" | "rs" => Some(Self::Rust),
            "typescript" | "javascript" | "ts" | "tsx" | "js" | "jsx" => Some(Self::TypeScript),
            "python" | "py" => Some(Self::Python),
            "go" | "golang" => Some(Self::Go),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Rust => "rust",
            Self::TypeScript => "typescript",
            Self::Python => "python",
            Self::Go => "go",
        }
    }

    pub fn all() -> &'static [Self] {
        &[Self::Rust, Self::TypeScript, Self::Python, Self::Go]
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct LspServerStatus {
    pub language: &'static str,
    pub available: bool,
    pub server_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub binary: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ResolvedLspCommand {
    pub server_name: String,
    pub program: PathBuf,
    pub args: Vec<String>,
}

/// Resolves the installed LSP server binary for a given language and workspace.
pub fn resolve_lsp_command(lang: LspLanguage, workspace_dir: &Path) -> Option<ResolvedLspCommand> {
    match lang {
        LspLanguage::Rust => find_executable("rust-analyzer").map(|p| ResolvedLspCommand {
            server_name: "rust-analyzer".to_string(),
            program: p,
            args: Vec::new(),
        }),
        LspLanguage::TypeScript => {
            // Check workspace-local node_modules first (root or web/), then PATH
            let local_candidates = [
                workspace_dir.join("node_modules/.bin/typescript-language-server"),
                workspace_dir.join("web/node_modules/.bin/typescript-language-server"),
                workspace_dir.join("frontend/node_modules/.bin/typescript-language-server"),
            ];
            let program = local_candidates
                .into_iter()
                .find(|p| p.is_file())
                .or_else(|| find_executable("typescript-language-server"))?;
            Some(ResolvedLspCommand {
                server_name: "typescript-language-server".to_string(),
                program,
                args: vec!["--stdio".to_string()],
            })
        }
        LspLanguage::Python => {
            if let Some(p) = find_executable("pyright-langserver") {
                return Some(ResolvedLspCommand {
                    server_name: "pyright".to_string(),
                    program: p,
                    args: vec!["--stdio".to_string()],
                });
            }
            if let Some(p) = find_executable("basedpyright-langserver") {
                return Some(ResolvedLspCommand {
                    server_name: "basedpyright".to_string(),
                    program: p,
                    args: vec!["--stdio".to_string()],
                });
            }
            find_executable("pylsp").map(|p| ResolvedLspCommand {
                server_name: "pylsp".to_string(),
                program: p,
                args: Vec::new(),
            })
        }
        LspLanguage::Go => find_executable("gopls").map(|p| ResolvedLspCommand {
            server_name: "gopls".to_string(),
            program: p,
            args: Vec::new(),
        }),
    }
}

pub fn list_available_servers(workspace_dir: &Path) -> Vec<LspServerStatus> {
    LspLanguage::all()
        .iter()
        .map(|&lang| match resolve_lsp_command(lang, workspace_dir) {
            Some(cmd) => LspServerStatus {
                language: lang.as_str(),
                available: true,
                server_name: cmd.server_name,
                binary: Some(cmd.program.display().to_string()),
            },
            None => LspServerStatus {
                language: lang.as_str(),
                available: false,
                server_name: match lang {
                    LspLanguage::Rust => "rust-analyzer",
                    LspLanguage::TypeScript => "typescript-language-server",
                    LspLanguage::Python => "pyright-langserver",
                    LspLanguage::Go => "gopls",
                }
                .to_string(),
                binary: None,
            },
        })
        .collect()
}

fn find_executable(name: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// Converts a canonical host workspace directory into a `file://` base URI (without trailing slash).
pub fn workspace_file_uri(workspace_dir: &Path) -> String {
    let canonical =
        std::fs::canonicalize(workspace_dir).unwrap_or_else(|_| workspace_dir.to_path_buf());
    let s = canonical.to_string_lossy().replace('\\', "/");
    let trimmed = s.trim_end_matches('/');
    let encoded = percent_encode_uri_path(trimmed);
    if encoded.starts_with('/') {
        format!("file://{encoded}")
    } else {
        format!("file:///{encoded}")
    }
}

fn percent_encode_uri_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for byte in path.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' | b':' => {
                out.push(byte as char);
            }
            b => {
                out.push_str(&format!("%{:02X}", b));
            }
        }
    }
    out
}

/// Rewrites `file:///workspace...` URIs to real host workspace `file://...` URIs (client → server)
/// or real host workspace `file://...` URIs back to `file:///workspace...` (server → client).
pub fn rewrite_lsp_uris(val: &mut Value, from_prefix: &str, to_prefix: &str) {
    match val {
        Value::String(s) => {
            if s == from_prefix {
                *s = to_prefix.to_string();
            } else if let Some(rest) = s.strip_prefix(&format!("{from_prefix}/")) {
                // Reject path traversal segments on inbound virtual URI rewrites
                if from_prefix == VIRTUAL_WORKSPACE_URI && rest.split('/').any(|seg| seg == "..") {
                    return;
                }
                *s = format!("{to_prefix}/{rest}");
            }
        }
        Value::Array(arr) => {
            for item in arr {
                rewrite_lsp_uris(item, from_prefix, to_prefix);
            }
        }
        Value::Object(map) => {
            for (_, v) in map.iter_mut() {
                rewrite_lsp_uris(v, from_prefix, to_prefix);
            }
        }
        _ => {}
    }
}

/// Encodes a JSON-RPC message into an LSP `Content-Length` stdio frame.
pub fn encode_lsp_frame(json_bytes: &[u8]) -> Vec<u8> {
    let header = format!("Content-Length: {}\r\n\r\n", json_bytes.len());
    let mut out = Vec::with_capacity(header.len() + json_bytes.len());
    out.extend_from_slice(header.as_bytes());
    out.extend_from_slice(json_bytes);
    out
}

/// Reads the next LSP `Content-Length`-framed JSON payload from an async reader.
/// Returns `Ok(None)` on clean EOF.
pub async fn read_lsp_frame<R: AsyncRead + Unpin>(
    reader: &mut BufReader<R>,
) -> std::io::Result<Option<Vec<u8>>> {
    let mut content_length: Option<usize> = None;
    let mut line = String::new();
    let mut saw_any_header = false;

    loop {
        line.clear();
        let n = reader.read_line(&mut line).await?;
        if n == 0 {
            if !saw_any_header {
                return Ok(None);
            }
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "EOF while reading LSP headers",
            ));
        }
        saw_any_header = true;
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            if k.trim().eq_ignore_ascii_case("content-length") {
                if let Ok(len) = v.trim().parse::<usize>() {
                    content_length = Some(len);
                }
            }
        }
    }

    let Some(len) = content_length else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "LSP message missing Content-Length header",
        ));
    };
    if len > MAX_LSP_FRAME_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("LSP frame exceeds maximum allowed size ({len} bytes)"),
        ));
    }

    let mut body = vec![0u8; len];
    reader.read_exact(&mut body).await?;
    Ok(Some(body))
}

/// Spawns a language server for `workspace_dir` and proxies JSON-RPC messages over `socket`.
pub async fn handle_lsp_websocket(
    socket: WebSocket,
    lang: LspLanguage,
    cmd_spec: ResolvedLspCommand,
    workspace_dir: PathBuf,
    shutdown: CancellationToken,
) {
    let real_uri_prefix = workspace_file_uri(&workspace_dir);
    let mut cmd = Command::new(&cmd_spec.program);
    cmd.args(&cmd_spec.args)
        .current_dir(&workspace_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    for secret in CONTROL_PLANE_SECRET_ENVS {
        cmd.env_remove(secret);
    }
    cmd.env_remove("BURL_WORKER_TOKEN");

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            warn!(
                language = lang.as_str(),
                server = %cmd_spec.server_name,
                error = %e,
                "failed to spawn LSP language server"
            );
            return;
        }
    };

    let Some(mut child_stdin) = child.stdin.take() else {
        return;
    };
    let Some(child_stdout) = child.stdout.take() else {
        return;
    };
    if let Some(child_stderr) = child.stderr.take() {
        let srv_name = cmd_spec.server_name.clone();
        tokio::spawn(async move {
            let mut rdr = BufReader::new(child_stderr).lines();
            while let Ok(Some(line)) = rdr.next_line().await {
                debug!(lsp_server = %srv_name, stderr = %line, "lsp stderr");
            }
        });
    }

    let (mut ws_tx, mut ws_rx) = socket.split();
    let real_for_out = real_uri_prefix.clone();
    let real_for_in = real_uri_prefix;

    let out_task = tokio::spawn(async move {
        let mut reader = BufReader::new(child_stdout);
        while let Ok(Some(raw)) = read_lsp_frame(&mut reader).await {
            let text = match serde_json::from_slice::<Value>(&raw) {
                Ok(mut val) => {
                    rewrite_lsp_uris(&mut val, &real_for_out, VIRTUAL_WORKSPACE_URI);
                    match serde_json::to_string(&val) {
                        Ok(s) => s,
                        Err(_) => continue,
                    }
                }
                Err(_) => String::from_utf8_lossy(&raw).to_string(),
            };
            if ws_tx.send(WsMessage::Text(text.into())).await.is_err() {
                break;
            }
        }
    });

    let in_task = tokio::spawn(async move {
        while let Some(Ok(msg)) = ws_rx.next().await {
            match msg {
                WsMessage::Text(txt) => {
                    let bytes = match serde_json::from_str::<Value>(&txt) {
                        Ok(mut val) => {
                            rewrite_lsp_uris(&mut val, VIRTUAL_WORKSPACE_URI, &real_for_in);
                            match serde_json::to_vec(&val) {
                                Ok(b) => b,
                                Err(_) => continue,
                            }
                        }
                        Err(_) => continue,
                    };
                    let frame = encode_lsp_frame(&bytes);
                    if child_stdin.write_all(&frame).await.is_err() {
                        break;
                    }
                    let _ = child_stdin.flush().await;
                }
                WsMessage::Close(_) => break,
                _ => {}
            }
        }
    });

    tokio::select! {
        _ = shutdown.cancelled() => {}
        _ = out_task => {}
        _ = in_task => {}
    }

    let _ = child.kill().await;
}

/// Validates and resolves an LSP request before upgrading the WebSocket.
pub fn prepare_lsp_session(
    raw_language: &str,
    workspace_dir: &Path,
) -> Result<(LspLanguage, ResolvedLspCommand)> {
    let lang = LspLanguage::parse(raw_language).ok_or_else(|| {
        BurlError::InvalidRequest(format!(
            "unsupported LSP language '{raw_language}'; supported: rust, typescript, python, go"
        ))
    })?;
    let cmd = resolve_lsp_command(lang, workspace_dir).ok_or_else(|| {
        BurlError::Runner(format!(
            "no language server installed for '{}' on this host",
            lang.as_str()
        ))
    })?;
    Ok((lang, cmd))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn rewrites_virtual_workspace_uris_round_trip() {
        let host_uri = "file:///tmp/burl-worktrees/job-123";
        let mut inbound = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "rootUri": "file:///workspace",
                "workspaceFolders": [{ "uri": "file:///workspace", "name": "workspace" }],
                "textDocument": { "uri": "file:///workspace/src/main.rs" }
            }
        });
        rewrite_lsp_uris(&mut inbound, VIRTUAL_WORKSPACE_URI, host_uri);
        assert_eq!(inbound["params"]["rootUri"], host_uri);
        assert_eq!(
            inbound["params"]["textDocument"]["uri"],
            "file:///tmp/burl-worktrees/job-123/src/main.rs"
        );

        let mut outbound = json!({
            "jsonrpc": "2.0",
            "method": "textDocument/publishDiagnostics",
            "params": {
                "uri": "file:///tmp/burl-worktrees/job-123/src/main.rs",
                "diagnostics": []
            }
        });
        rewrite_lsp_uris(&mut outbound, host_uri, VIRTUAL_WORKSPACE_URI);
        assert_eq!(outbound["params"]["uri"], "file:///workspace/src/main.rs");

        // Traversal segments on inbound virtual URIs are ignored
        let mut traversal = json!({ "uri": "file:///workspace/../../etc/passwd" });
        rewrite_lsp_uris(&mut traversal, VIRTUAL_WORKSPACE_URI, host_uri);
        assert_eq!(traversal["uri"], "file:///workspace/../../etc/passwd");
    }

    #[tokio::test]
    async fn frames_and_parses_lsp_content_length_messages() {
        let msg = json!({
            "jsonrpc": "2.0",
            "id": 7,
            "result": { "contents": "Hello — café 🚀" }
        });
        let raw = serde_json::to_vec(&msg).unwrap();
        let framed = encode_lsp_frame(&raw);

        let mut cursor = BufReader::new(std::io::Cursor::new(framed));
        let parsed = read_lsp_frame(&mut cursor).await.unwrap().unwrap();
        assert_eq!(parsed, raw);
        assert!(read_lsp_frame(&mut cursor).await.unwrap().is_none());
    }
}
