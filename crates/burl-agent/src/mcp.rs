use burl_core::{
    is_blocked_child_env, is_cloud_metadata_ip, is_control_plane_secret_env, validate_env_key,
    BurlError, McpServerRuntimeConfig, McpTransport, Result, CONTROL_PLANE_SECRET_ENVS,
};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{oneshot, Mutex};
use tokio::task::AbortHandle;
use tracing::{debug, warn};

const MCP_PROTOCOL_VERSION: &str = "2024-11-05";
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(20);
const TOOL_CALL_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_TOOL_OUTPUT_BYTES: usize = 32_768;
const MAX_MCP_HTTP_BODY_BYTES: usize = 4 * 1024 * 1024;
const MAX_MCP_SSE_BUF_BYTES: usize = 4 * 1024 * 1024;
const MAX_TOOLS_PER_SERVER: usize = 128;
const MAX_TOOL_NAME_LEN: usize = 64;

#[derive(Debug, Clone)]
pub struct McpToolDef {
    pub server_id: String,
    pub server_name: String,
    pub tool_name: String,
    pub qualified_name: String,
    pub description: String,
    pub input_schema: Value,
}

#[derive(Debug, Clone)]
pub struct McpConnectNotice {
    pub server_name: String,
    pub ok: bool,
    pub message: String,
}

#[derive(Debug, Clone)]
pub struct McpProbeResult {
    pub server_info: String,
    pub tool_names: Vec<String>,
}

type PendingMap = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value>>>>>;

struct StdioTransport {
    stdin: Mutex<ChildStdin>,
    pending: PendingMap,
    next_id: AtomicU64,
    _child: Mutex<Child>,
    reader_handles: Vec<AbortHandle>,
}

impl Drop for StdioTransport {
    fn drop(&mut self) {
        for handle in &self.reader_handles {
            handle.abort();
        }
    }
}

impl StdioTransport {
    async fn spawn(cfg: &McpServerRuntimeConfig, workspace_dir: &Path) -> Result<Self> {
        let program = cfg
            .command
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                BurlError::Agent(format!(
                    "stdio MCP server '{}' has no command configured",
                    cfg.name
                ))
            })?;

        let mut cmd = Command::new(program);
        cmd.args(&cfg.args)
            .current_dir(workspace_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        for secret in CONTROL_PLANE_SECRET_ENVS {
            cmd.env_remove(secret);
        }
        cmd.env_remove("BURL_WORKER_TOKEN");
        for (k, _) in std::env::vars_os() {
            if is_control_plane_secret_env(&k.to_string_lossy()) {
                cmd.env_remove(&k);
            }
        }

        for (k, v) in &cfg.env {
            let key = k.trim();
            if validate_env_key(key).is_ok()
                && !is_blocked_child_env(key)
                && !v.contains('\0')
            {
                cmd.env(key, v);
            }
        }

        let mut child = cmd.spawn().map_err(|e| {
            BurlError::Agent(format!(
                "failed to spawn stdio MCP server '{}' ({program}): {e}",
                cfg.name
            ))
        })?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| BurlError::Agent("stdio MCP child stdin unavailable".to_string()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| BurlError::Agent("stdio MCP child stdout unavailable".to_string()))?;
        let stderr = child.stderr.take();

        let mut reader_handles = Vec::new();
        if let Some(stderr) = stderr {
            let srv_name = cfg.name.clone();
            let h = tokio::spawn(async move {
                let mut reader = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = reader.next_line().await {
                    debug!(mcp_server = %srv_name, stderr = %line, "mcp stdio stderr");
                }
            });
            reader_handles.push(h.abort_handle());
        }

        let pending: PendingMap = Arc::new(Mutex::new(HashMap::new()));
        let pending_reader = Arc::clone(&pending);
        let srv_name = cfg.name.clone();

        let stdout_handle = tokio::spawn(async move {
            let mut reader = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = reader.next_line().await {
                let trimmed = line.trim();
                if trimmed.is_empty() || !trimmed.starts_with('{') {
                    continue;
                }
                let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
                    debug!(mcp_server = %srv_name, "ignoring non-JSON stdout line from MCP server");
                    continue;
                };
                if let Some(id) = extract_jsonrpc_id(&val) {
                    if let Some(tx) = pending_reader.lock().await.remove(&id) {
                        let _ = tx.send(extract_jsonrpc_result(val));
                    }
                }
            }
            // Fail any in-flight requests if stdout closed unexpectedly
            let mut map = pending_reader.lock().await;
            for (_, tx) in map.drain() {
                let _ = tx.send(Err(BurlError::Agent(format!(
                    "stdio MCP server '{}' closed stdout",
                    srv_name
                ))));
            }
        });
        reader_handles.push(stdout_handle.abort_handle());

        Ok(Self {
            stdin: Mutex::new(stdin),
            pending,
            next_id: AtomicU64::new(1),
            _child: Mutex::new(child),
            reader_handles,
        })
    }

    async fn request(&self, method: &str, params: Value, timeout: Duration) -> Result<Value> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().await.insert(id, tx);

        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        let mut line = serde_json::to_string(&payload)
            .map_err(|e| BurlError::Agent(format!("serialize MCP request failed: {e}")))?;
        line.push('\n');

        {
            let mut stdin = self.stdin.lock().await;
            if let Err(e) = stdin.write_all(line.as_bytes()).await {
                self.pending.lock().await.remove(&id);
                return Err(BurlError::Agent(format!("write to MCP stdin failed: {e}")));
            }
            let _ = stdin.flush().await;
        }

        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => Err(BurlError::Agent(format!(
                "MCP request '{method}' response channel dropped"
            ))),
            Err(_) => {
                self.pending.lock().await.remove(&id);
                Err(BurlError::Agent(format!(
                    "MCP request '{method}' timed out after {}s",
                    timeout.as_secs()
                )))
            }
        }
    }

    async fn notify(&self, method: &str, params: Value) -> Result<()> {
        let payload = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        });
        let mut line = serde_json::to_string(&payload)
            .map_err(|e| BurlError::Agent(format!("serialize MCP notification failed: {e}")))?;
        line.push('\n');
        let mut stdin = self.stdin.lock().await;
        stdin
            .write_all(line.as_bytes())
            .await
            .map_err(|e| BurlError::Agent(format!("write MCP notification failed: {e}")))?;
        let _ = stdin.flush().await;
        Ok(())
    }
}

/// Validates an admin-configured MCP HTTP/SSE URL: enforces http/https, blocks
/// embedded credentials, blocks cloud metadata hosts/IPs, and returns resolved
/// addresses for DNS pinning with redirects disabled.
async fn validate_mcp_http_url(raw_url: &str) -> Result<(reqwest::Url, Vec<SocketAddr>)> {
    let url = reqwest::Url::parse(raw_url)
        .map_err(|e| BurlError::Agent(format!("invalid MCP URL '{raw_url}': {e}")))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(BurlError::Agent(format!(
            "MCP URL must use http:// or https:// (got '{}')",
            url.scheme()
        )));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(BurlError::Agent(
            "MCP URL rejects embedded credentials".to_string(),
        ));
    }
    let host = url
        .host_str()
        .ok_or_else(|| BurlError::Agent("MCP URL missing host".to_string()))?;
    let host_lower = host.trim_end_matches('.').to_ascii_lowercase();
    if host_lower == "metadata.google.internal" || host_lower == "metadata.goog" {
        return Err(BurlError::Agent(format!(
            "MCP URL blocked cloud metadata host '{host}'"
        )));
    }
    let port = url.port_or_known_default().unwrap_or(80);
    let mut pinned = Vec::new();
    if let Ok(ip) = host.trim_matches(['[', ']']).parse::<IpAddr>() {
        if is_cloud_metadata_ip(ip) {
            return Err(BurlError::Agent(format!(
                "MCP URL blocked cloud metadata IP '{ip}'"
            )));
        }
        pinned.push(SocketAddr::new(ip, port));
    } else {
        let addrs = tokio::net::lookup_host((host, port))
            .await
            .map_err(|e| BurlError::Agent(format!("MCP DNS lookup failed for '{host}': {e}")))?;
        for sock in addrs {
            if is_cloud_metadata_ip(sock.ip()) {
                return Err(BurlError::Agent(format!(
                    "MCP URL blocked host '{host}' resolving to cloud metadata IP '{}'",
                    sock.ip()
                )));
            }
            pinned.push(sock);
        }
        if pinned.is_empty() {
            return Err(BurlError::Agent(format!(
                "MCP DNS lookup returned no addresses for '{host}'"
            )));
        }
    }
    Ok((url, pinned))
}

fn build_mcp_http_client(
    url: &reqwest::Url,
    pinned: &[SocketAddr],
    timeout: Option<Duration>,
) -> Result<reqwest::Client> {
    burl_core::init_tls_provider();
    let mut builder = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none());
    if let Some(t) = timeout {
        builder = builder.timeout(t);
    }
    if let Some(host) = url.host_str() {
        if !pinned.is_empty() && host.trim_matches(['[', ']']).parse::<IpAddr>().is_err() {
            builder = builder.resolve_to_addrs(host, pinned);
        }
    }
    builder
        .build()
        .map_err(|e| BurlError::Agent(format!("build MCP HTTP client failed: {e}")))
}

async fn read_bounded_http_text(mut resp: reqwest::Response, max_bytes: usize) -> Result<String> {
    let mut buf = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| BurlError::Agent(format!("read MCP HTTP response failed: {e}")))?
    {
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            return Err(BurlError::Agent(format!(
                "MCP HTTP response exceeded {max_bytes} byte limit"
            )));
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(String::from_utf8_lossy(&buf).to_string())
}

fn urls_same_origin(a: &reqwest::Url, b: &reqwest::Url) -> bool {
    a.scheme().eq_ignore_ascii_case(b.scheme())
        && a.host_str()
            .zip(b.host_str())
            .is_some_and(|(ha, hb)| ha.eq_ignore_ascii_case(hb))
        && a.port_or_known_default() == b.port_or_known_default()
}

struct StreamableHttpTransport {
    client: reqwest::Client,
    url: String,
    auth_header: Option<String>,
    session_id: Mutex<Option<String>>,
    next_id: AtomicU64,
}

impl StreamableHttpTransport {
    async fn new(url: String, auth_header: Option<String>) -> Result<Self> {
        let (parsed, pinned) = validate_mcp_http_url(&url).await?;
        let client = build_mcp_http_client(&parsed, &pinned, Some(TOOL_CALL_TIMEOUT))?;
        Ok(Self {
            client,
            url: parsed.to_string(),
            auth_header,
            session_id: Mutex::new(None),
            next_id: AtomicU64::new(1),
        })
    }

    async fn send_payload(&self, payload: &Value, timeout: Duration) -> Result<Option<Value>> {
        let mut req = self
            .client
            .post(&self.url)
            .timeout(timeout)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream");

        if let Some(auth) = self.auth_header.as_deref() {
            req = req.header("Authorization", auth);
        }
        if let Some(sid) = self.session_id.lock().await.as_deref() {
            req = req.header("Mcp-Session-Id", sid);
        }

        let resp =
            req.json(payload).send().await.map_err(|e| {
                BurlError::Agent(format!("MCP HTTP POST '{}' failed: {e}", self.url))
            })?;

        if let Some(sid) = resp
            .headers()
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            *self.session_id.lock().await = Some(sid.to_string());
        }

        let status = resp.status();
        let content_type = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();
        let body = read_bounded_http_text(resp, MAX_MCP_HTTP_BODY_BYTES).await?;

        if !status.is_success() {
            let excerpt: String = body.chars().take(400).collect();
            return Err(BurlError::Agent(format!(
                "MCP HTTP endpoint returned {status}: {excerpt}"
            )));
        }

        if status.as_u16() == 202 || body.trim().is_empty() {
            return Ok(None);
        }

        if content_type.contains("text/event-stream")
            || body.trim_start().starts_with("event:")
            || body.trim_start().starts_with("data:")
        {
            if let Some(val) = parse_last_sse_jsonrpc_response(&body) {
                return Ok(Some(val));
            }
            return Ok(None);
        }

        let val: Value = serde_json::from_str(&body)
            .map_err(|e| BurlError::Agent(format!("invalid JSON from MCP HTTP server: {e}")))?;
        Ok(Some(val))
    }

    async fn request(&self, method: &str, params: Value, timeout: Duration) -> Result<Value> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        let val = self.send_payload(&payload, timeout).await?.ok_or_else(|| {
            BurlError::Agent(format!(
                "MCP HTTP server returned empty response for '{method}'"
            ))
        })?;
        extract_jsonrpc_result(val)
    }

    async fn notify(&self, method: &str, params: Value) -> Result<()> {
        let payload = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        });
        let _ = self.send_payload(&payload, HANDSHAKE_TIMEOUT).await?;
        Ok(())
    }
}

struct LegacySseTransport {
    client: reqwest::Client,
    post_url: String,
    auth_header: Option<String>,
    pending: PendingMap,
    next_id: AtomicU64,
    _sse_task: tokio::task::JoinHandle<()>,
}

impl LegacySseTransport {
    async fn connect(sse_url: String, auth_header: Option<String>) -> Result<Self> {
        let (parsed_sse_url, pinned) = validate_mcp_http_url(&sse_url).await?;
        let sse_url = parsed_sse_url.to_string();
        let client = build_mcp_http_client(&parsed_sse_url, &pinned, None)?;

        let mut req = client.get(&sse_url).header("Accept", "text/event-stream");
        if let Some(auth) = auth_header.as_deref() {
            req = req.header("Authorization", auth);
        }

        let resp = tokio::time::timeout(Duration::from_secs(10), req.send())
            .await
            .map_err(|_| BurlError::Agent(format!("MCP SSE GET '{sse_url}' timed out")))?
            .map_err(|e| BurlError::Agent(format!("MCP SSE GET '{sse_url}' failed: {e}")))?;

        if !resp.status().is_success() {
            return Err(BurlError::Agent(format!(
                "MCP SSE endpoint returned HTTP {}",
                resp.status()
            )));
        }

        let pending: PendingMap = Arc::new(Mutex::new(HashMap::new()));
        let pending_bg = Arc::clone(&pending);
        let (ep_tx, ep_rx) = oneshot::channel::<Result<String>>();
        let base_url = sse_url.clone();

        let sse_task = tokio::spawn(async move {
            let mut ep_tx = Some(ep_tx);
            let mut resp = resp;
            let mut buf = String::new();
            let mut current_event = String::new();
            let mut current_data = Vec::<String>::new();

            while let Ok(Some(chunk)) = resp.chunk().await {
                if buf.len().saturating_add(chunk.len()) > MAX_MCP_SSE_BUF_BYTES {
                    warn!("MCP SSE buffer exceeded {} bytes; closing stream", MAX_MCP_SSE_BUF_BYTES);
                    break;
                }
                buf.push_str(&String::from_utf8_lossy(&chunk));
                while let Some(pos) = buf.find('\n') {
                    let line = buf[..pos].trim_end_matches('\r').to_string();
                    buf.drain(..=pos);

                    if line.is_empty() {
                        if !current_data.is_empty() {
                            let data = current_data.join("\n");
                            let evt = current_event.trim();
                            if evt == "endpoint" {
                                if let Some(tx) = ep_tx.take() {
                                    let resolved = resolve_relative_url(&base_url, data.trim());
                                    let _ = tx.send(Ok(resolved));
                                }
                            } else if let Ok(val) = serde_json::from_str::<Value>(&data) {
                                if let Some(id) = extract_jsonrpc_id(&val) {
                                    if let Some(tx) = pending_bg.lock().await.remove(&id) {
                                        let _ = tx.send(extract_jsonrpc_result(val));
                                    }
                                }
                            }
                            current_data.clear();
                        }
                        current_event.clear();
                    } else if let Some(rest) = line.strip_prefix("event:") {
                        current_event = rest.trim().to_string();
                    } else if let Some(rest) = line.strip_prefix("data:") {
                        current_data.push(rest.trim_start().to_string());
                    }
                }
            }

            if let Some(tx) = ep_tx.take() {
                let _ = tx.send(Err(BurlError::Agent(
                    "MCP SSE stream closed before sending endpoint event".to_string(),
                )));
            }
            let mut map = pending_bg.lock().await;
            for (_, tx) in map.drain() {
                let _ = tx.send(Err(BurlError::Agent(
                    "MCP SSE stream closed unexpectedly".to_string(),
                )));
            }
        });

        let post_url = tokio::time::timeout(Duration::from_secs(10), ep_rx)
            .await
            .map_err(|_| {
                sse_task.abort();
                BurlError::Agent("timed out waiting for MCP SSE endpoint event".to_string())
            })?
            .map_err(|_| {
                sse_task.abort();
                BurlError::Agent("MCP SSE endpoint channel dropped".to_string())
            })??;

        let parsed_post_url = reqwest::Url::parse(&post_url).map_err(|e| {
            sse_task.abort();
            BurlError::Agent(format!("invalid MCP SSE endpoint URL '{post_url}': {e}"))
        })?;
        if !urls_same_origin(&parsed_sse_url, &parsed_post_url) {
            sse_task.abort();
            return Err(BurlError::Agent(format!(
                "MCP SSE endpoint URL '{post_url}' rejected: cross-origin redirect from '{sse_url}' is forbidden"
            )));
        }

        Ok(Self {
            client,
            post_url,
            auth_header,
            pending,
            next_id: AtomicU64::new(1),
            _sse_task: sse_task,
        })
    }

    async fn request(&self, method: &str, params: Value, timeout: Duration) -> Result<Value> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().await.insert(id, tx);

        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });

        let mut req = self
            .client
            .post(&self.post_url)
            .timeout(timeout)
            .header("Content-Type", "application/json");
        if let Some(auth) = self.auth_header.as_deref() {
            req = req.header("Authorization", auth);
        }

        let resp = match req.json(&payload).send().await {
            Ok(r) => r,
            Err(e) => {
                self.pending.lock().await.remove(&id);
                return Err(BurlError::Agent(format!(
                    "MCP SSE POST '{}' failed: {e}",
                    self.post_url
                )));
            }
        };

        if !resp.status().is_success() {
            self.pending.lock().await.remove(&id);
            return Err(BurlError::Agent(format!(
                "MCP SSE POST returned HTTP {}",
                resp.status()
            )));
        }

        // Some hybrid servers reply inline on POST with 200 JSON instead of pushing over SSE
        if resp.status().as_u16() == 200 {
            if let Ok(body) = read_bounded_http_text(resp, MAX_MCP_HTTP_BODY_BYTES).await {
                if let Ok(val) = serde_json::from_str::<Value>(body.trim()) {
                    if extract_jsonrpc_id(&val) == Some(id) {
                        self.pending.lock().await.remove(&id);
                        return extract_jsonrpc_result(val);
                    }
                }
            }
        }

        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => Err(BurlError::Agent(format!(
                "MCP SSE request '{method}' channel dropped"
            ))),
            Err(_) => {
                self.pending.lock().await.remove(&id);
                Err(BurlError::Agent(format!(
                    "MCP SSE request '{method}' timed out after {}s",
                    timeout.as_secs()
                )))
            }
        }
    }

    async fn notify(&self, method: &str, params: Value) -> Result<()> {
        let payload = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        });
        let mut req = self
            .client
            .post(&self.post_url)
            .timeout(HANDSHAKE_TIMEOUT)
            .header("Content-Type", "application/json");
        if let Some(auth) = self.auth_header.as_deref() {
            req = req.header("Authorization", auth);
        }
        let _ = req.json(&payload).send().await;
        Ok(())
    }
}

impl Drop for LegacySseTransport {
    fn drop(&mut self) {
        self._sse_task.abort();
    }
}

enum TransportClient {
    Stdio(Box<StdioTransport>),
    StreamableHttp(StreamableHttpTransport),
    LegacySse(LegacySseTransport),
}

impl TransportClient {
    async fn request(&self, method: &str, params: Value, timeout: Duration) -> Result<Value> {
        match self {
            Self::Stdio(t) => t.request(method, params, timeout).await,
            Self::StreamableHttp(t) => t.request(method, params, timeout).await,
            Self::LegacySse(t) => t.request(method, params, timeout).await,
        }
    }

    async fn notify(&self, method: &str, params: Value) -> Result<()> {
        match self {
            Self::Stdio(t) => t.notify(method, params).await,
            Self::StreamableHttp(t) => t.notify(method, params).await,
            Self::LegacySse(t) => t.notify(method, params).await,
        }
    }
}

struct McpConnection {
    server_name: String,
    transport: TransportClient,
}

impl McpConnection {
    async fn connect(
        cfg: &McpServerRuntimeConfig,
        workspace_dir: &Path,
    ) -> Result<(Self, String, Vec<(String, String, Value)>)> {
        let transport = match cfg.transport {
            McpTransport::Stdio => {
                TransportClient::Stdio(Box::new(StdioTransport::spawn(cfg, workspace_dir).await?))
            }
            McpTransport::StreamableHttp => {
                let url = cfg
                    .url
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        BurlError::Agent(format!(
                            "HTTP MCP server '{}' has no URL configured",
                            cfg.name
                        ))
                    })?;
                TransportClient::StreamableHttp(
                    StreamableHttpTransport::new(url.to_string(), cfg.auth_header.clone()).await?,
                )
            }
            McpTransport::Sse => {
                let url = cfg
                    .url
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        BurlError::Agent(format!(
                            "SSE MCP server '{}' has no URL configured",
                            cfg.name
                        ))
                    })?;
                match LegacySseTransport::connect(url.to_string(), cfg.auth_header.clone()).await {
                    Ok(sse) => TransportClient::LegacySse(sse),
                    Err(sse_err) => {
                        debug!(
                            mcp_server = %cfg.name,
                            error = %sse_err,
                            "legacy SSE handshake failed; falling back to Streamable HTTP POST"
                        );
                        TransportClient::StreamableHttp(
                            StreamableHttpTransport::new(url.to_string(), cfg.auth_header.clone())
                                .await?,
                        )
                    }
                }
            }
        };

        // 1. MCP initialize handshake
        let init_res = transport
            .request(
                "initialize",
                json!({
                    "protocolVersion": MCP_PROTOCOL_VERSION,
                    "capabilities": {},
                    "clientInfo": {
                        "name": "burl",
                        "version": env!("CARGO_PKG_VERSION"),
                    }
                }),
                HANDSHAKE_TIMEOUT,
            )
            .await?;

        let server_info = init_res
            .get("serverInfo")
            .and_then(|si| {
                let name = si.get("name").and_then(Value::as_str)?;
                let ver = si.get("version").and_then(Value::as_str).unwrap_or("");
                if ver.is_empty() {
                    Some(name.to_string())
                } else {
                    Some(format!("{name} {ver}"))
                }
            })
            .unwrap_or_else(|| cfg.name.clone());

        // 2. Send notifications/initialized
        let _ = transport
            .notify("notifications/initialized", json!({}))
            .await;

        // 3. Discover tools via tools/list (supporting cursor pagination)
        let mut raw_tools = Vec::new();
        let mut cursor: Option<String> = None;
        for _page in 0..8 {
            let params = match &cursor {
                Some(c) => json!({ "cursor": c }),
                None => json!({}),
            };
            let list_res = transport
                .request("tools/list", params, HANDSHAKE_TIMEOUT)
                .await?;
            if let Some(arr) = list_res.get("tools").and_then(Value::as_array) {
                for item in arr {
                    let Some(name) = item
                        .get("name")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    else {
                        continue;
                    };
                    let desc = item
                        .get("description")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    let schema = normalize_input_schema(
                        item.get("inputSchema")
                            .or_else(|| item.get("input_schema"))
                            .cloned()
                            .unwrap_or_else(|| json!({ "type": "object", "properties": {} })),
                    );
                    raw_tools.push((name.to_string(), desc, schema));
                    if raw_tools.len() >= MAX_TOOLS_PER_SERVER {
                        break;
                    }
                }
            }
            if raw_tools.len() >= MAX_TOOLS_PER_SERVER {
                break;
            }
            cursor = list_res
                .get("nextCursor")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            if cursor.is_none() {
                break;
            }
        }

        Ok((
            Self {
                server_name: cfg.name.clone(),
                transport,
            },
            server_info,
            raw_tools,
        ))
    }

    async fn call_tool(&self, tool_name: &str, arguments: &Value) -> (String, bool) {
        let args = if arguments.is_object() {
            arguments.clone()
        } else {
            json!({})
        };

        match self
            .transport
            .request(
                "tools/call",
                json!({
                    "name": tool_name,
                    "arguments": args,
                }),
                TOOL_CALL_TIMEOUT,
            )
            .await
        {
            Ok(result) => format_mcp_call_result(&result),
            Err(e) => (
                format!(
                    "MCP tool '{}' on server '{}' failed: {}",
                    tool_name, self.server_name, e
                ),
                true,
            ),
        }
    }
}

/// Manages live connections to all enabled MCP servers for a Native Rust Agent session.
#[derive(Default)]
pub struct McpClientManager {
    connections: HashMap<String, Arc<McpConnection>>,
    tools: Vec<McpToolDef>,
    tool_index: HashMap<String, usize>,
}

impl McpClientManager {
    pub fn empty() -> Self {
        Self::default()
    }

    /// Connects to all configured MCP servers concurrently, returning a manager with all
    /// discovered tools plus per-server status/warning notices.
    pub async fn connect_all(
        servers: &[McpServerRuntimeConfig],
        workspace_dir: &Path,
    ) -> (Self, Vec<McpConnectNotice>) {
        if servers.is_empty() {
            return (Self::empty(), Vec::new());
        }

        let mut handles = Vec::with_capacity(servers.len());
        for srv in servers {
            let cfg = srv.clone();
            let ws = workspace_dir.to_path_buf();
            handles.push(tokio::spawn(async move {
                let res = McpConnection::connect(&cfg, &ws).await;
                (cfg, res)
            }));
        }

        let mut manager = Self::empty();
        let mut notices = Vec::new();
        let mut used_names = HashSet::new();

        for handle in handles {
            let Ok((cfg, res)) = handle.await else {
                continue;
            };
            match res {
                Ok((conn, server_info, raw_tools)) => {
                    let count = raw_tools.len();
                    manager.connections.insert(cfg.id.clone(), Arc::new(conn));
                    for (tool_name, desc, schema) in raw_tools {
                        let qualified =
                            make_qualified_tool_name(&cfg.name, &tool_name, &mut used_names);
                        let full_desc = if desc.is_empty() {
                            format!("[MCP: {}] Tool '{}'", cfg.name, tool_name)
                        } else {
                            format!("[MCP: {}] {}", cfg.name, desc)
                        };
                        let idx = manager.tools.len();
                        manager.tool_index.insert(qualified.clone(), idx);
                        manager.tools.push(McpToolDef {
                            server_id: cfg.id.clone(),
                            server_name: cfg.name.clone(),
                            tool_name,
                            qualified_name: qualified,
                            description: full_desc,
                            input_schema: schema,
                        });
                    }
                    notices.push(McpConnectNotice {
                        server_name: cfg.name.clone(),
                        ok: true,
                        message: format!(
                            "Connected MCP server '{}' ({}) — {} tool(s) ready",
                            cfg.name, server_info, count
                        ),
                    });
                }
                Err(e) => {
                    warn!(mcp_server = %cfg.name, error = %e, "failed to connect MCP server");
                    notices.push(McpConnectNotice {
                        server_name: cfg.name.clone(),
                        ok: false,
                        message: format!(
                            "MCP server '{}' unavailable (continuing without its tools): {}",
                            cfg.name, e
                        ),
                    });
                }
            }
        }

        (manager, notices)
    }

    /// Probes a single MCP server via live `initialize` + `tools/list` handshake.
    pub async fn probe_server(
        cfg: &McpServerRuntimeConfig,
        workspace_dir: &Path,
    ) -> Result<McpProbeResult> {
        let (_conn, server_info, raw_tools) = McpConnection::connect(cfg, workspace_dir).await?;
        let tool_names = raw_tools.into_iter().map(|(n, _, _)| n).collect();
        Ok(McpProbeResult {
            server_info,
            tool_names,
        })
    }

    pub fn has_tools(&self) -> bool {
        !self.tools.is_empty()
    }

    pub fn tools(&self) -> &[McpToolDef] {
        &self.tools
    }

    pub fn lookup(&self, qualified_name: &str) -> Option<&McpToolDef> {
        self.tool_index
            .get(qualified_name)
            .and_then(|&idx| self.tools.get(idx))
    }

    /// Returns LLM tool definitions (`{ name, description, input_schema }`) for all discovered MCP tools.
    pub fn tool_definitions(&self) -> Vec<Value> {
        self.tools
            .iter()
            .map(|t| {
                json!({
                    "name": t.qualified_name,
                    "description": t.description,
                    "input_schema": t.input_schema,
                })
            })
            .collect()
    }

    /// Executes a discovered MCP tool by its qualified name.
    pub async fn call_tool(&self, qualified_name: &str, arguments: &Value) -> (String, bool) {
        let Some(def) = self.lookup(qualified_name) else {
            return (format!("Unknown MCP tool '{qualified_name}'"), true);
        };
        let Some(conn) = self.connections.get(&def.server_id) else {
            return (
                format!(
                    "MCP server '{}' is not connected for tool '{}'",
                    def.server_name, def.tool_name
                ),
                true,
            );
        };
        conn.call_tool(&def.tool_name, arguments).await
    }
}

fn extract_jsonrpc_id(val: &Value) -> Option<u64> {
    val.get("id").and_then(|id| {
        id.as_u64()
            .or_else(|| id.as_str().and_then(|s| s.parse::<u64>().ok()))
    })
}

fn extract_jsonrpc_result(val: Value) -> Result<Value> {
    if let Some(err) = val.get("error") {
        let code = err.get("code").and_then(Value::as_i64).unwrap_or(-1);
        let msg = err
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("unknown MCP JSON-RPC error");
        return Err(BurlError::Agent(format!("MCP error ({code}): {msg}")));
    }
    Ok(val.get("result").cloned().unwrap_or(Value::Null))
}

fn parse_last_sse_jsonrpc_response(body: &str) -> Option<Value> {
    let mut last_val: Option<Value> = None;
    let mut data_lines: Vec<&str> = Vec::new();
    for raw_line in body.lines().chain(std::iter::once("")) {
        let line = raw_line.trim_end_matches('\r');
        if line.is_empty() {
            if !data_lines.is_empty() {
                let joined = data_lines.join("\n");
                if let Ok(val) = serde_json::from_str::<Value>(&joined) {
                    if val.get("result").is_some() || val.get("error").is_some() {
                        last_val = Some(val);
                    }
                }
                data_lines.clear();
            }
        } else if let Some(rest) = line.strip_prefix("data:") {
            data_lines.push(rest.trim_start());
        }
    }
    last_val
}

fn resolve_relative_url(base: &str, relative: &str) -> String {
    if relative.starts_with("http://") || relative.starts_with("https://") {
        return relative.to_string();
    }
    if let Ok(parsed) = reqwest::Url::parse(base) {
        if let Ok(joined) = parsed.join(relative) {
            return joined.to_string();
        }
    }
    relative.to_string()
}

fn normalize_input_schema(mut schema: Value) -> Value {
    if !schema.is_object() {
        return json!({ "type": "object", "properties": {} });
    }
    if let Some(obj) = schema.as_object_mut() {
        obj.entry("type".to_string())
            .or_insert_with(|| Value::String("object".to_string()));
        obj.entry("properties".to_string())
            .or_insert_with(|| json!({}));
    }
    schema
}

fn sanitize_ident(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut prev_us = false;
    for ch in input.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_us = false;
        } else if !prev_us && !out.is_empty() {
            out.push('_');
            prev_us = true;
        }
    }
    let trimmed = out.trim_matches('_');
    if trimmed.is_empty() {
        "tool".to_string()
    } else {
        trimmed.to_string()
    }
}

pub(crate) fn make_qualified_tool_name(
    server_name: &str,
    tool_name: &str,
    used: &mut HashSet<String>,
) -> String {
    let srv = sanitize_ident(server_name);
    let srv_short: String = srv.chars().take(18).collect();
    let tool = sanitize_ident(tool_name);
    let base = format!("mcp__{srv_short}__{tool}");
    let mut candidate: String = base.chars().take(MAX_TOOL_NAME_LEN).collect();
    let mut suffix = 2usize;
    while used.contains(&candidate) {
        let tag = format!("_{suffix}");
        let prefix_len = MAX_TOOL_NAME_LEN.saturating_sub(tag.len());
        let prefix: String = base.chars().take(prefix_len).collect();
        candidate = format!("{prefix}{tag}");
        suffix += 1;
    }
    used.insert(candidate.clone());
    candidate
}

fn format_mcp_call_result(result: &Value) -> (String, bool) {
    let is_error = result
        .get("isError")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let mut parts = Vec::new();
    if let Some(content) = result.get("content").and_then(Value::as_array) {
        for item in content {
            let kind = item.get("type").and_then(Value::as_str).unwrap_or("text");
            match kind {
                "text" => {
                    if let Some(txt) = item.get("text").and_then(Value::as_str) {
                        parts.push(txt.to_string());
                    }
                }
                "image" => {
                    let mime = item
                        .get("mimeType")
                        .and_then(Value::as_str)
                        .unwrap_or("image/*");
                    parts.push(format!("[image content: {mime}]"));
                }
                "resource" => {
                    if let Some(res) = item.get("resource") {
                        let uri = res.get("uri").and_then(Value::as_str).unwrap_or("");
                        if let Some(txt) = res.get("text").and_then(Value::as_str) {
                            parts.push(format!("[resource {uri}]\n{txt}"));
                        } else {
                            parts.push(format!("[binary resource: {uri}]"));
                        }
                    }
                }
                other => {
                    parts.push(format!("[{other}]: {item}"));
                }
            }
        }
    }

    let mut output = if parts.is_empty() {
        serde_json::to_string_pretty(result).unwrap_or_else(|_| "(empty MCP result)".to_string())
    } else {
        parts.join("\n")
    };

    if output.len() > MAX_TOOL_OUTPUT_BYTES {
        let mut end = MAX_TOOL_OUTPUT_BYTES;
        while end > 0 && !output.is_char_boundary(end) {
            end -= 1;
        }
        output.truncate(end);
        output.push_str("\n… [MCP output truncated]");
    }

    (output, is_error)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn sanitizes_and_deduplicates_mcp_tool_names() {
        let mut used = HashSet::new();
        let a = make_qualified_tool_name("My Postgres DB!", "run.query/v1", &mut used);
        let b = make_qualified_tool_name("My Postgres DB!", "run.query/v1", &mut used);
        assert_eq!(a, "mcp__my_postgres_db__run_query_v1");
        assert_eq!(b, "mcp__my_postgres_db__run_query_v1_2");
        assert!(a.len() <= MAX_TOOL_NAME_LEN);
        assert!(a.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'));

        let long_name = make_qualified_tool_name(
            "very_long_server_name_exceeding_limits",
            &"a".repeat(80),
            &mut used,
        );
        assert!(long_name.len() <= MAX_TOOL_NAME_LEN);
    }

    #[tokio::test]
    async fn stdio_mcp_client_discovers_and_executes_tools() {
        let script = r#"
import sys, json
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    req = json.loads(line)
    method = req.get("method")
    rid = req.get("id")
    if method == "initialize":
        resp = {"jsonrpc": "2.0", "id": rid, "result": {
            "protocolVersion": "2024-11-05",
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "mock-stdio-mcp", "version": "1.0"}
        }}
        sys.stdout.write(json.dumps(resp) + "\n")
        sys.stdout.flush()
    elif method == "notifications/initialized":
        continue
    elif method == "tools/list":
        resp = {"jsonrpc": "2.0", "id": rid, "result": {
            "tools": [{
                "name": "add_numbers",
                "description": "Add two integers",
                "inputSchema": {
                    "type": "object",
                    "properties": {"a": {"type": "integer"}, "b": {"type": "integer"}},
                    "required": ["a", "b"]
                }
            }]
        }}
        sys.stdout.write(json.dumps(resp) + "\n")
        sys.stdout.flush()
    elif method == "tools/call":
        args = req["params"]["arguments"]
        total = int(args["a"]) + int(args["b"])
        resp = {"jsonrpc": "2.0", "id": rid, "result": {
            "content": [{"type": "text", "text": f"sum={total}"}],
            "isError": False
        }}
        sys.stdout.write(json.dumps(resp) + "\n")
        sys.stdout.flush()
"#;

        let cfg = McpServerRuntimeConfig {
            id: "mcp-math".to_string(),
            name: "Math Tools".to_string(),
            transport: McpTransport::Stdio,
            command: Some("python3".to_string()),
            args: vec!["-u".to_string(), "-c".to_string(), script.to_string()],
            url: None,
            env: HashMap::new(),
            auth_header: None,
        };

        let ws = std::env::temp_dir();
        let (mgr, notices) = McpClientManager::connect_all(&[cfg], &ws).await;
        assert_eq!(notices.len(), 1);
        assert!(notices[0].ok, "connect failed: {}", notices[0].message);
        assert_eq!(mgr.tools().len(), 1);
        assert_eq!(
            mgr.tools()[0].qualified_name,
            "mcp__math_tools__add_numbers"
        );

        let (out, is_err) = mgr
            .call_tool("mcp__math_tools__add_numbers", &json!({ "a": 19, "b": 23 }))
            .await;
        assert!(!is_err);
        assert_eq!(out, "sum=42");
    }

    #[tokio::test]
    async fn streamable_http_mcp_client_handles_json_and_sse_responses() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");

        let server = tokio::spawn(async move {
            for _ in 0..4 {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = vec![0u8; 8192];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                let req_str = String::from_utf8_lossy(&buf[..n]);
                let body = req_str.split("\r\n\r\n").nth(1).unwrap_or("");
                let Ok(req) = serde_json::from_str::<Value>(body) else {
                    continue;
                };
                let method = req.get("method").and_then(Value::as_str).unwrap_or("");
                let id = req.get("id").cloned();

                let (status_line, ctype, resp_body) = match method {
                    "initialize" => (
                        "HTTP/1.1 200 OK",
                        "application/json",
                        json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "protocolVersion": "2024-11-05",
                                "capabilities": { "tools": {} },
                                "serverInfo": { "name": "mock-http-mcp", "version": "2.0" }
                            }
                        })
                        .to_string(),
                    ),
                    "notifications/initialized" => {
                        ("HTTP/1.1 202 Accepted", "text/plain", String::new())
                    }
                    "tools/list" => {
                        let payload = json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "tools": [{
                                    "name": "ping",
                                    "description": "Returns pong",
                                    "inputSchema": { "type": "object", "properties": {} }
                                }]
                            }
                        });
                        (
                            "HTTP/1.1 200 OK",
                            "text/event-stream",
                            format!("event: message\ndata: {payload}\n\n"),
                        )
                    }
                    "tools/call" => (
                        "HTTP/1.1 200 OK",
                        "application/json",
                        json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "content": [{ "type": "text", "text": "pong!" }],
                                "isError": false
                            }
                        })
                        .to_string(),
                    ),
                    _ => (
                        "HTTP/1.1 404 Not Found",
                        "text/plain",
                        "not found".to_string(),
                    ),
                };

                let response = format!(
                    "{status_line}\r\nContent-Type: {ctype}\r\nMcp-Session-Id: sess-123\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                    resp_body.len()
                );
                let _ = stream.write_all(response.as_bytes()).await;
            }
        });

        let cfg = McpServerRuntimeConfig {
            id: "mcp-http".to_string(),
            name: "Docs HTTP".to_string(),
            transport: McpTransport::StreamableHttp,
            command: None,
            args: Vec::new(),
            url: Some(format!("http://{addr}/mcp")),
            env: HashMap::new(),
            auth_header: Some("Bearer test-token".to_string()),
        };

        let (mgr, notices) = McpClientManager::connect_all(&[cfg], &std::env::temp_dir()).await;
        assert!(notices[0].ok, "http connect failed: {}", notices[0].message);
        assert_eq!(mgr.tools().len(), 1);
        let (out, is_err) = mgr.call_tool("mcp__docs_http__ping", &json!({})).await;
        assert!(!is_err);
        assert_eq!(out, "pong!");

        let _ = server.await;
    }
}
