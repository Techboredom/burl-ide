use axum::body::Body;
use axum::extract::ws::{
    CloseFrame as AxumCloseFrame, Message as AxumWsMsg, WebSocket, WebSocketUpgrade,
};
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use burl_core::{constant_time_eq, BurlError, DetectedPort, JobRunner, PreviewEndpoint, Result};
use chrono::Utc;
use futures_util::{SinkExt, StreamExt};
use regex::Regex;
use ring::hmac;
use ring::rand::{SecureRandom, SystemRandom};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::net::IpAddr;
use std::process::Stdio;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;
use tokio::process::Command;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message as TungMsg;
use tracing::{debug, warn};
use uuid::Uuid;

const MAX_PROXY_REQ_BODY_BYTES: usize = 32 * 1024 * 1024;
const MAX_PROXY_RESP_BODY_BYTES: usize = 16 * 1024 * 1024;
const MAX_HTML_REWRITE_BYTES: usize = 4 * 1024 * 1024;
pub const PREVIEW_SESSION_COOKIE: &str = "burl_preview_session";
const PREVIEW_TICKET_TTL_SECS: i64 = 60;
const PREVIEW_SESSION_TTL_SECS: i64 = 15 * 60;
const MAX_CONSUMED_TICKETS: usize = 8192;
const TICKET_SIGN_DOMAIN: &str = "burl-preview-ticket-v1";
const SESSION_SIGN_DOMAIN: &str = "burl-preview-session-v1";

/// Local infrastructure / database / kubelet ports blocked from default preview proxying
/// unless explicitly listed in `--preview-allow-ports`.
const BLOCKED_INFRA_PORTS: &[u16] = &[
    22,    // SSH
    23,    // Telnet
    25,    // SMTP
    53,    // DNS
    111,   // RPC
    135,   // MSRPC
    139,   // NetBIOS
    445,   // SMB
    2375,  // Docker unencrypted daemon
    2376,  // Docker TLS daemon
    3306,  // MySQL
    5432,  // PostgreSQL
    6379,  // Redis
    6443,  // Kubernetes API server
    10250, // Kubelet API
    10255, // Kubelet read-only
    27017, // MongoDB
];

const HOP_BY_HOP_HEADERS: &[&str] = &[
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailers",
    "transfer-encoding",
    "upgrade",
];

#[derive(Debug, Clone)]
pub struct PreviewPolicy {
    pub enabled: bool,
    pub control_plane_port: u16,
    pub allow_ranges: Vec<(u16, u16)>,
    pub preview_domain: Option<String>,
    pub preview_port: Option<u16>,
}

impl PreviewPolicy {
    pub fn new(enabled: bool, control_plane_port: u16, allow_ranges: Vec<(u16, u16)>) -> Self {
        Self {
            enabled,
            control_plane_port,
            allow_ranges,
            preview_domain: None,
            preview_port: None,
        }
    }

    pub fn with_isolation(
        mut self,
        preview_domain: Option<String>,
        preview_port: Option<u16>,
    ) -> Self {
        self.preview_domain = preview_domain
            .map(|d| d.trim().trim_start_matches('.').to_ascii_lowercase())
            .filter(|d| !d.is_empty());
        self.preview_port = preview_port.filter(|&p| p != 0 && p != self.control_plane_port);
        self
    }

    /// Returns the active live-preview origin isolation mode:
    /// - `"domain"`: dedicated wildcard preview domain (`<job_id>-<port>.<preview_domain>`)
    /// - `"port"`: dedicated preview HTTP port on the same host
    /// - `"sandboxed"`: strict opaque-origin iframe sandbox fallback (no `allow-same-origin`)
    pub fn isolation_mode(&self) -> &'static str {
        if self.preview_domain.is_some() {
            "domain"
        } else if self.preview_port.is_some() {
            "port"
        } else {
            "sandboxed"
        }
    }

    /// Parses comma-separated ports or inclusive ranges such as `"3000-3999,5173,8000-8999"`.
    pub fn parse_port_ranges(spec: &str) -> Result<Vec<(u16, u16)>> {
        let mut ranges = Vec::new();
        for raw in spec.split(',') {
            let part = raw.trim();
            if part.is_empty() {
                continue;
            }
            if let Some((a, b)) = part.split_once('-') {
                let start: u16 = a.trim().parse().map_err(|_| {
                    BurlError::InvalidRequest(format!("invalid preview port '{a}' in '{part}'"))
                })?;
                let end: u16 = b.trim().parse().map_err(|_| {
                    BurlError::InvalidRequest(format!("invalid preview port '{b}' in '{part}'"))
                })?;
                if start == 0 || end == 0 || start > end {
                    return Err(BurlError::InvalidRequest(format!(
                        "invalid preview port range '{part}'"
                    )));
                }
                ranges.push((start, end));
            } else {
                let port: u16 = part.parse().map_err(|_| {
                    BurlError::InvalidRequest(format!("invalid preview port '{part}'"))
                })?;
                if port == 0 {
                    return Err(BurlError::InvalidRequest(
                        "preview port 0 is not allowed".to_string(),
                    ));
                }
                ranges.push((port, port));
            }
        }
        Ok(ranges)
    }

    pub fn is_port_allowed(&self, port: u16) -> Result<()> {
        if !self.enabled {
            return Err(BurlError::InvalidState(
                "live app preview proxy is disabled on this server".to_string(),
            ));
        }
        if port == 0 {
            return Err(BurlError::InvalidRequest("invalid port 0".to_string()));
        }
        if port == self.control_plane_port || self.preview_port == Some(port) {
            return Err(BurlError::InvalidRequest(format!(
                "port {port} is reserved by Burl's own server"
            )));
        }
        if !self.allow_ranges.is_empty() {
            let matched = self
                .allow_ranges
                .iter()
                .any(|&(lo, hi)| port >= lo && port <= hi);
            if !matched {
                return Err(BurlError::InvalidRequest(format!(
                    "port {port} is not in the server's --preview-allow-ports allowlist"
                )));
            }
            return Ok(());
        }
        if port < 1024 {
            return Err(BurlError::InvalidRequest(format!(
                "privileged port {port} (< 1024) is blocked by default; configure --preview-allow-ports to allow it"
            )));
        }
        if BLOCKED_INFRA_PORTS.contains(&port) {
            return Err(BurlError::InvalidRequest(format!(
                "port {port} is blocked by default for safety; configure --preview-allow-ports to allow it"
            )));
        }
        Ok(())
    }
}

/// Manages short-lived stateless HMAC-SHA256 preview tickets and single-job/port scoped preview
/// sessions used to authenticate requests on isolated preview origins (`--preview-domain` /
/// `--preview-port`) without ever exposing the control-plane `burl_session` cookie.
///
/// Because tokens are signed using a shared key (`BURL_PREVIEW_SIGNING_SECRET` or derived from
/// `BURL_ENCRYPTION_KEY`), tickets minted on one HA replica verify seamlessly on any peer replica
/// without requiring sticky sessions.
pub struct PreviewTicketStore {
    rng: SystemRandom,
    signing_key: hmac::Key,
    /// Best-effort local consumed-nonce cache preventing replay of one-time tickets on the same replica.
    consumed_tickets: Mutex<HashMap<String, i64>>,
}

impl Default for PreviewTicketStore {
    fn default() -> Self {
        Self::new()
    }
}

impl PreviewTicketStore {
    /// Creates a store backed by an ephemeral random signing key (suitable for single-node tests).
    pub fn new() -> Self {
        let rng = SystemRandom::new();
        let mut key_bytes = [0u8; 32];
        rng.fill(&mut key_bytes)
            .expect("OS CSPRNG unavailable for preview signing key");
        Self {
            rng,
            signing_key: hmac::Key::new(hmac::HMAC_SHA256, &key_bytes),
            consumed_tickets: Mutex::new(HashMap::new()),
        }
    }

    /// Creates a store backed by a shared signing secret so tickets & sessions validate across HA replicas.
    pub fn with_signing_secret(secret: &str) -> Self {
        Self {
            rng: SystemRandom::new(),
            signing_key: hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes()),
            consumed_tickets: Mutex::new(HashMap::new()),
        }
    }

    fn random_nonce(&self) -> String {
        let mut bytes = [0u8; 16];
        self.rng
            .fill(&mut bytes)
            .expect("OS CSPRNG unavailable for preview nonce");
        burl_core::hex_encode(&bytes)
    }

    fn sign_token(&self, prefix: &str, domain: &str, payload: &str) -> String {
        let encoded = URL_SAFE_NO_PAD.encode(payload.as_bytes());
        let mut ctx = hmac::Context::with_key(&self.signing_key);
        ctx.update(domain.as_bytes());
        ctx.update(b":");
        ctx.update(encoded.as_bytes());
        let sig_hex = burl_core::hex_encode(ctx.sign().as_ref());
        format!("{prefix}.{encoded}.{sig_hex}")
    }

    fn verify_signed_payload(
        &self,
        token: &str,
        expected_prefix: &str,
        domain: &str,
    ) -> Option<(Uuid, u16, Uuid, i64, String)> {
        let mut parts = token.split('.');
        let prefix = parts.next()?;
        let encoded = parts.next()?;
        let sig_hex = parts.next()?;
        if parts.next().is_some() || prefix != expected_prefix {
            return None;
        }

        let mut ctx = hmac::Context::with_key(&self.signing_key);
        ctx.update(domain.as_bytes());
        ctx.update(b":");
        ctx.update(encoded.as_bytes());
        let expected_sig = burl_core::hex_encode(ctx.sign().as_ref());
        if !constant_time_eq(sig_hex.as_bytes(), expected_sig.as_bytes()) {
            return None;
        }

        let raw = URL_SAFE_NO_PAD.decode(encoded).ok()?;
        let payload = std::str::from_utf8(&raw).ok()?;
        let mut fields = payload.split(':');
        let job_id = Uuid::parse_str(fields.next()?).ok()?;
        let port = fields.next()?.parse::<u16>().ok()?;
        let user_id = Uuid::parse_str(fields.next()?).ok()?;
        let exp = fields.next()?.parse::<i64>().ok()?;
        let nonce = fields.next()?.to_string();
        if fields.next().is_some() || nonce.is_empty() {
            return None;
        }

        let now = Utc::now().timestamp();
        if exp <= now {
            return None;
        }
        Some((job_id, port, user_id, exp, nonce))
    }

    pub fn mint_ticket(&self, job_id: Uuid, port: u16, user_id: Uuid) -> String {
        let exp = Utc::now().timestamp() + PREVIEW_TICKET_TTL_SECS;
        let nonce = self.random_nonce();
        let payload = format!("{job_id}:{port}:{user_id}:{exp}:{nonce}");
        self.sign_token("v1t", TICKET_SIGN_DOMAIN, &payload)
    }

    /// Consumes a short-lived preview ticket for `(job_id, port)` and issues a stateless
    /// HMAC-signed `burl_preview_session` cookie value valid for 15 minutes across all replicas.
    pub fn exchange_ticket(&self, ticket: &str, job_id: Uuid, port: u16) -> Option<String> {
        let (tok_job_id, tok_port, user_id, exp, nonce) =
            self.verify_signed_payload(ticket, "v1t", TICKET_SIGN_DOMAIN)?;

        let now = Utc::now().timestamp();
        {
            let mut guard = self
                .consumed_tickets
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            guard.retain(|_, &mut e| e > now);
            if guard.contains_key(&nonce) {
                return None;
            }
            if guard.len() >= MAX_CONSUMED_TICKETS {
                if let Some(oldest) = guard
                    .iter()
                    .min_by_key(|(_, &e)| e)
                    .map(|(k, _)| k.clone())
                {
                    guard.remove(&oldest);
                }
            }
            // Fail-closed: consume valid ticket nonce even if job/port mismatches.
            guard.insert(nonce, exp);
        }

        if tok_job_id != job_id || tok_port != port {
            return None;
        }

        let session_exp = now + PREVIEW_SESSION_TTL_SECS;
        let session_nonce = self.random_nonce();
        let payload = format!("{job_id}:{port}:{user_id}:{session_exp}:{session_nonce}");
        Some(self.sign_token("v1s", SESSION_SIGN_DOMAIN, &payload))
    }

    /// Verifies a stateless HMAC-signed `burl_preview_session` cookie for `(job_id, port)`,
    /// returning the owning `user_id`.
    pub fn verify_session(&self, session_token: &str, job_id: Uuid, port: u16) -> Option<Uuid> {
        let (tok_job_id, tok_port, user_id, _, _) =
            self.verify_signed_payload(session_token, "v1s", SESSION_SIGN_DOMAIN)?;
        if tok_job_id != job_id || tok_port != port {
            return None;
        }
        Some(user_id)
    }
}

/// Extracts a named cookie value from the HTTP `Cookie` header(s).
pub fn extract_cookie_value(headers: &HeaderMap, cookie_name: &str) -> Option<String> {
    for val in headers.get_all(header::COOKIE) {
        let Ok(raw) = val.to_str() else { continue };
        for pair in raw.split(';') {
            let Some((k, v)) = pair.trim().split_once('=') else {
                continue;
            };
            if k.trim().eq_ignore_ascii_case(cookie_name) {
                let cleaned = v.trim();
                if !cleaned.is_empty() {
                    return Some(cleaned.to_string());
                }
            }
        }
    }
    None
}

/// Parses a dedicated preview subdomain host of the form `<job_uuid>-<port>.<preview_domain>`.
pub fn parse_preview_host(host_header: &str, preview_domain: &str) -> Option<(Uuid, u16)> {
    let host_no_port = host_header
        .trim()
        .rsplit_once(':')
        .map(|(h, p)| if p.chars().all(|c| c.is_ascii_digit()) { h } else { host_header.trim() })
        .unwrap_or(host_header.trim())
        .to_ascii_lowercase();
    let domain = preview_domain.trim().trim_start_matches('.').to_ascii_lowercase();
    let suffix = format!(".{domain}");
    let label = host_no_port.strip_suffix(&suffix)?;
    if label.contains('.') {
        return None;
    }
    let (uuid_str, port_str) = label.rsplit_once('-')?;
    let job_id = Uuid::parse_str(uuid_str).ok()?;
    let port = port_str.parse::<u16>().ok()?;
    if port == 0 {
        return None;
    }
    Some((job_id, port))
}

/// Validates that a Kubernetes Pod IP cannot be abused to reach loopback, link-local,
/// IPv4-mapped/NAT64-embedded restricted ranges, or cloud metadata endpoints.
pub fn validate_pod_ip(ip: IpAddr) -> Result<IpAddr> {
    if burl_core::is_cloud_metadata_ip(ip) {
        return Err(BurlError::InvalidRequest(format!(
            "refusing to proxy preview traffic to cloud metadata IP '{ip}'"
        )));
    }
    match ip {
        IpAddr::V4(v4) => {
            if v4.is_unspecified()
                || v4.is_loopback()
                || v4.is_link_local()
                || v4.is_multicast()
                || v4.is_broadcast()
            {
                return Err(BurlError::InvalidRequest(format!(
                    "refusing to proxy preview traffic to restricted IP '{v4}'"
                )));
            }
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped().or_else(|| v6.to_ipv4()) {
                validate_pod_ip(IpAddr::V4(v4))?;
            }
            let segs = v6.segments();
            // NAT64 well-known prefix 64:ff9b::/96 embeds an IPv4 address in the final 32 bits
            if segs[0] == 0x0064
                && segs[1] == 0xff9b
                && segs[2] == 0
                && segs[3] == 0
                && segs[4] == 0
                && segs[5] == 0
            {
                let embedded = std::net::Ipv4Addr::new(
                    (segs[6] >> 8) as u8,
                    (segs[6] & 0xff) as u8,
                    (segs[7] >> 8) as u8,
                    (segs[7] & 0xff) as u8,
                );
                validate_pod_ip(IpAddr::V4(embedded))?;
            }
            let is_link_local = (segs[0] & 0xffc0) == 0xfe80;
            if v6.is_unspecified() || v6.is_loopback() || v6.is_multicast() || is_link_local {
                return Err(BurlError::InvalidRequest(format!(
                    "refusing to proxy preview traffic to restricted IPv6 '{v6}'"
                )));
            }
        }
    }
    Ok(ip)
}

pub fn build_preview_http_client() -> reqwest::Client {
    burl_core::init_tls_provider();
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(30))
        .build()
        .expect("failed to build hardened preview HTTP client")
}

// ---------------------------------------------------------------------------
// Listening TCP Port Detection
// ---------------------------------------------------------------------------

pub async fn detect_listening_ports(
    runner: &dyn JobRunner,
    job_id: Uuid,
    pty_pid: Option<u32>,
    policy: &PreviewPolicy,
) -> Result<Vec<DetectedPort>> {
    if !policy.enabled {
        return Ok(Vec::new());
    }

    let endpoint = runner.preview_endpoint(job_id).await;
    match endpoint {
        Ok(PreviewEndpoint::PodIp(_)) => detect_remote_pod_ports(runner, job_id, policy).await,
        Ok(PreviewEndpoint::Loopback) => {
            let job_pid = runner.active_pid(job_id).await;
            Ok(detect_local_ports(job_pid, pty_pid, policy).await)
        }
        Err(_) => {
            // Pod not running yet or already exited — return empty port list cleanly.
            Ok(Vec::new())
        }
    }
}

async fn detect_remote_pod_ports(
    runner: &dyn JobRunner,
    job_id: Uuid,
    policy: &PreviewPolicy,
) -> Result<Vec<DetectedPort>> {
    let script = "cat /proc/net/tcp 2>/dev/null || true; echo '---TCP6---'; cat /proc/net/tcp6 2>/dev/null || true";
    let Some(out) = runner
        .exec_command(
            job_id,
            vec!["sh".to_string(), "-lc".to_string(), script.to_string()],
            None,
        )
        .await?
    else {
        return Ok(Vec::new());
    };
    if out.exit_code != 0 {
        return Ok(Vec::new());
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let mut parts = stdout.split("---TCP6---");
    let tcp4 = parts.next().unwrap_or("");
    let tcp6 = parts.next().unwrap_or("");

    let mut ports_map: BTreeMap<u16, DetectedPort> = BTreeMap::new();
    for (port, addr) in parse_proc_net_tcp(tcp4, false)
        .into_iter()
        .chain(parse_proc_net_tcp(tcp6, true))
    {
        if policy.is_port_allowed(port).is_ok() {
            ports_map.entry(port).or_insert_with(|| DetectedPort {
                port,
                process: None,
                pid: None,
                address: Some(addr),
                source: "pod".to_string(),
            });
        }
    }
    Ok(ports_map.into_values().collect())
}

async fn detect_local_ports(
    job_root_pid: Option<u32>,
    pty_root_pid: Option<u32>,
    policy: &PreviewPolicy,
) -> Vec<DetectedPort> {
    let ps_rows = collect_ps_table().await;
    let job_pids = job_root_pid
        .map(|root| expand_descendant_pids(root, &ps_rows))
        .unwrap_or_default();
    let pty_pids = pty_root_pid
        .map(|root| expand_descendant_pids(root, &ps_rows))
        .unwrap_or_default();

    let mut raw = collect_lsof_listeners().await;
    if raw.is_empty() {
        raw = collect_proc_listeners().await;
    }

    let source_priority = |src: &str| -> u8 {
        match src {
            "job_process" => 0,
            "terminal_pty" => 1,
            "pod" => 2,
            _ => 3,
        }
    };

    let mut by_port: HashMap<u16, DetectedPort> = HashMap::new();
    for item in raw {
        if policy.is_port_allowed(item.port).is_err() {
            continue;
        }
        let source = if item.pid.is_some_and(|p| job_pids.contains(&p)) {
            "job_process"
        } else if item.pid.is_some_and(|p| pty_pids.contains(&p)) {
            "terminal_pty"
        } else {
            "localhost"
        };

        let candidate = DetectedPort {
            port: item.port,
            process: item.process,
            pid: item.pid,
            address: item.address,
            source: source.to_string(),
        };

        match by_port.get(&item.port) {
            Some(existing)
                if source_priority(&existing.source) <= source_priority(&candidate.source) => {}
            _ => {
                by_port.insert(item.port, candidate);
            }
        }
    }

    let mut result: Vec<DetectedPort> = by_port.into_values().collect();
    result.sort_by(|a, b| {
        source_priority(&a.source)
            .cmp(&source_priority(&b.source))
            .then_with(|| a.port.cmp(&b.port))
    });
    result
}

#[derive(Debug, Clone)]
struct RawListener {
    port: u16,
    pid: Option<u32>,
    process: Option<String>,
    address: Option<String>,
}

async fn collect_ps_table() -> Vec<(u32, u32, u32)> {
    let Ok(out) = Command::new("ps")
        .args(["-eo", "pid=,ppid=,pgid="])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .await
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut rows = Vec::new();
    for line in text.lines() {
        let mut cols = line.split_whitespace();
        let (Some(p), Some(pp), Some(pg)) = (cols.next(), cols.next(), cols.next()) else {
            continue;
        };
        if let (Ok(pid), Ok(ppid), Ok(pgid)) =
            (p.parse::<u32>(), pp.parse::<u32>(), pg.parse::<u32>())
        {
            rows.push((pid, ppid, pgid));
        }
    }
    rows
}

fn expand_descendant_pids(root_pid: u32, ps_rows: &[(u32, u32, u32)]) -> HashSet<u32> {
    let mut set = HashSet::new();
    set.insert(root_pid);
    // Include any process sharing the root process group ID
    for &(pid, _ppid, pgid) in ps_rows {
        if pgid == root_pid {
            set.insert(pid);
        }
    }
    // BFS over parent->child edges
    let mut changed = true;
    while changed {
        changed = false;
        for &(pid, ppid, _pgid) in ps_rows {
            if set.contains(&ppid) && set.insert(pid) {
                changed = true;
            }
        }
    }
    set
}

async fn collect_lsof_listeners() -> Vec<RawListener> {
    let Ok(out) = Command::new("lsof")
        .args(["-nP", "-iTCP", "-sTCP:LISTEN", "-Fpcn"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .await
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    parse_lsof_listen_output(&String::from_utf8_lossy(&out.stdout))
}

fn parse_lsof_listen_output(stdout: &str) -> Vec<RawListener> {
    let mut out = Vec::new();
    let mut cur_pid: Option<u32> = None;
    let mut cur_cmd: Option<String> = None;

    for line in stdout.lines() {
        if let Some(rest) = line.strip_prefix('p') {
            cur_pid = rest.trim().parse::<u32>().ok();
            cur_cmd = None;
        } else if let Some(rest) = line.strip_prefix('c') {
            let cmd = rest.trim();
            if !cmd.is_empty() {
                cur_cmd = Some(cmd.to_string());
            }
        } else if let Some(rest) = line.strip_prefix('n') {
            let endpoint = rest.trim();
            if let Some((addr, port)) = split_host_port_endpoint(endpoint) {
                out.push(RawListener {
                    port,
                    pid: cur_pid,
                    process: cur_cmd.clone(),
                    address: Some(addr),
                });
            }
        }
    }
    out
}

fn split_host_port_endpoint(endpoint: &str) -> Option<(String, u16)> {
    // Examples: "*:5173", "127.0.0.1:3000", "[::1]:8080", "localhost:4173"
    let trimmed = endpoint.split("->").next()?.trim();
    let (host, port_str) = trimmed.rsplit_once(':')?;
    let port = port_str.trim().parse::<u16>().ok()?;
    let clean_host = host.trim_matches(|c| c == '[' || c == ']').to_string();
    Some((clean_host, port))
}

async fn collect_proc_listeners() -> Vec<RawListener> {
    let mut out = Vec::new();
    if let Ok(t4) = tokio::fs::read_to_string("/proc/net/tcp").await {
        for (port, addr) in parse_proc_net_tcp(&t4, false) {
            out.push(RawListener {
                port,
                pid: None,
                process: None,
                address: Some(addr),
            });
        }
    }
    if let Ok(t6) = tokio::fs::read_to_string("/proc/net/tcp6").await {
        for (port, addr) in parse_proc_net_tcp(&t6, true) {
            out.push(RawListener {
                port,
                pid: None,
                process: None,
                address: Some(addr),
            });
        }
    }
    out
}

/// Parses Linux `/proc/net/tcp` or `/proc/net/tcp6` entries in `LISTEN` state (`0A`).
fn parse_proc_net_tcp(content: &str, is_v6: bool) -> Vec<(u16, String)> {
    let mut out = Vec::new();
    for line in content.lines().skip(1) {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 4 {
            continue;
        }
        // State column 3 == "0A" means TCP_LISTEN
        if !cols[3].eq_ignore_ascii_case("0A") {
            continue;
        }
        let Some((hex_ip, hex_port)) = cols[1].split_once(':') else {
            continue;
        };
        let Ok(port) = u16::from_str_radix(hex_port, 16) else {
            continue;
        };
        let addr = if is_v6 {
            if hex_ip == "00000000000000000000000000000000" {
                "::".to_string()
            } else {
                "::1".to_string()
            }
        } else if let Ok(ip_u32) = u32::from_str_radix(hex_ip, 16) {
            let b = ip_u32.to_le_bytes();
            format!("{}.{}.{}.{}", b[0], b[1], b[2], b[3])
        } else {
            "127.0.0.1".to_string()
        };
        out.push((port, addr));
    }
    out
}

// ---------------------------------------------------------------------------
// Authenticated HTTP & WebSocket Reverse Proxy
// ---------------------------------------------------------------------------

pub struct ProxyContext<'a> {
    pub client: &'a reqwest::Client,
    pub runner: &'a dyn JobRunner,
    pub policy: &'a PreviewPolicy,
    pub trusted_auth_header: Option<&'a str>,
    pub job_id: Uuid,
    pub port: u16,
    pub subpath: String,
    pub query: Option<String>,
    /// Optional explicit URL path prefix (e.g. `""` on dedicated preview subdomain,
    /// `"/preview/{job_id}/{port}"` on dedicated preview port, or `None` for the default
    /// `"/api/v1/jobs/{job_id}/preview/{port}"` path).
    pub base_prefix: Option<String>,
}

fn preview_base_prefix(job_id: Uuid, port: u16) -> String {
    format!("/api/v1/jobs/{job_id}/preview/{port}")
}

fn is_hop_by_hop(name: &str) -> bool {
    HOP_BY_HOP_HEADERS
        .iter()
        .any(|h| h.eq_ignore_ascii_case(name))
}

/// Strips Burl control-plane session cookies from forwarded `Cookie` headers so untrusted apps
/// inside a preview iframe can never read a user's Burl authentication cookie.
fn is_reserved_burl_cookie(name: &str) -> bool {
    let key = name.trim();
    key.eq_ignore_ascii_case("burl_session")
        || key.eq_ignore_ascii_case("burl_oidc_state")
        || key.eq_ignore_ascii_case(PREVIEW_SESSION_COOKIE)
}

pub fn sanitize_cookie_header(raw: &str) -> Option<String> {
    let kept: Vec<&str> = raw
        .split(';')
        .map(str::trim)
        .filter(|pair| {
            let Some((k, _)) = pair.split_once('=') else {
                return !pair.is_empty();
            };
            !is_reserved_burl_cookie(k)
        })
        .filter(|s| !s.is_empty())
        .collect();
    if kept.is_empty() {
        None
    } else {
        Some(kept.join("; "))
    }
}

fn rewrite_location_header(raw: &str, base_prefix: &str, port: u16) -> String {
    let trimmed = raw.trim();
    // Already prefixed with our preview route
    if !base_prefix.is_empty() && trimmed.starts_with(base_prefix) {
        return trimmed.to_string();
    }
    // Root-relative redirect (e.g. `/login`) — avoid `//external.com`
    if trimmed.starts_with('/') && !trimmed.starts_with("//") {
        return format!("{base_prefix}{trimmed}");
    }
    // Self-redirect to `http://localhost:<port>/...` or `http://127.0.0.1:<port>/...`
    for host in ["localhost", "127.0.0.1", "[::1]"] {
        let origin = format!("http://{host}:{port}");
        if let Some(rest) = trimmed.strip_prefix(&origin) {
            if rest.is_empty() {
                return format!("{base_prefix}/");
            }
            if rest.starts_with('/') {
                return format!("{base_prefix}{rest}");
            }
        }
    }
    trimmed.to_string()
}

fn rewrite_set_cookie_header(raw: &str, base_prefix: &str) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    let mut saw_path = false;
    let cookie_path = if base_prefix.is_empty() {
        "/".to_string()
    } else {
        format!("{base_prefix}/")
    };
    for (idx, seg) in raw.split(';').enumerate() {
        let trimmed = seg.trim();
        if idx == 0 {
            let name = trimmed.split_once('=').map(|(k, _)| k).unwrap_or(trimmed);
            if is_reserved_burl_cookie(name) {
                return None;
            }
            parts.push(trimmed.to_string());
            continue;
        }
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("domain=") || lower.starts_with("domain ") {
            // Strip upstream Domain so cookie binds only to the preview origin/path
            continue;
        }
        if lower.starts_with("path=") || lower.starts_with("path ") {
            saw_path = true;
            parts.push(format!("Path={cookie_path}"));
            continue;
        }
        parts.push(trimmed.to_string());
    }
    if !saw_path {
        parts.push(format!("Path={cookie_path}"));
    }
    Some(parts.join("; "))
}

/// Rewrites root-relative HTML `href="/..."`, `src="/..."`, and `action="/..."` attributes
/// (excluding `//` protocol-relative URLs and already-prefixed `/api/v1/jobs/` paths) so common
/// dev servers work out of the box inside `/api/v1/jobs/{id}/preview/{port}/`.
pub fn rewrite_html_root_paths(html: &str, base_prefix: &str) -> String {
    static ATTR_RE: OnceLock<Regex> = OnceLock::new();
    let re = ATTR_RE.get_or_init(|| {
        Regex::new(r#"(?i)\b(href|src|action)\s*=\s*(["'])(/[^/"'][^"']*|/)(["'])"#)
            .expect("valid html rewrite regex")
    });
    re.replace_all(html, |caps: &regex::Captures<'_>| {
        let attr = &caps[1];
        let q1 = &caps[2];
        let path = &caps[3];
        let q2 = &caps[4];
        if path.starts_with("/api/v1/jobs/") {
            caps[0].to_string()
        } else {
            format!("{attr}={q1}{base_prefix}{path}{q2}")
        }
    })
    .into_owned()
}

fn build_upstream_urls(
    endpoint: &PreviewEndpoint,
    scheme: &str,
    port: u16,
    subpath: &str,
    query: Option<&str>,
) -> Result<Vec<(String, String)>> {
    let clean_subpath = subpath.trim_start_matches('/');
    let q_suffix = match query.filter(|q| !q.is_empty()) {
        Some(q) => format!("?{q}"),
        None => String::new(),
    };
    match endpoint {
        PreviewEndpoint::Loopback => Ok(vec![
            (
                format!("{scheme}://127.0.0.1:{port}/{clean_subpath}{q_suffix}"),
                format!("localhost:{port}"),
            ),
            (
                format!("{scheme}://[::1]:{port}/{clean_subpath}{q_suffix}"),
                format!("localhost:{port}"),
            ),
        ]),
        PreviewEndpoint::PodIp(ip) => {
            let safe_ip = validate_pod_ip(*ip)?;
            let host = match safe_ip {
                IpAddr::V4(v4) => format!("{v4}:{port}"),
                IpAddr::V6(v6) => format!("[{v6}]:{port}"),
            };
            Ok(vec![(
                format!("{scheme}://{host}/{clean_subpath}{q_suffix}"),
                host,
            )])
        }
    }
}

pub async fn proxy_http_request(
    ctx: ProxyContext<'_>,
    method: Method,
    req_headers: HeaderMap,
    body: Body,
) -> Result<Response> {
    ctx.policy.is_port_allowed(ctx.port)?;
    let endpoint = ctx.runner.preview_endpoint(ctx.job_id).await?;
    let candidates = build_upstream_urls(
        &endpoint,
        "http",
        ctx.port,
        &ctx.subpath,
        ctx.query.as_deref(),
    )?;

    let body_bytes = axum::body::to_bytes(body, MAX_PROXY_REQ_BODY_BYTES)
        .await
        .map_err(|e| BurlError::InvalidRequest(format!("preview request body too large: {e}")))?;

    let reqwest_method = reqwest::Method::from_bytes(method.as_str().as_bytes())
        .map_err(|_| BurlError::InvalidRequest(format!("unsupported HTTP method '{method}'")))?;

    let base_prefix = ctx
        .base_prefix
        .unwrap_or_else(|| preview_base_prefix(ctx.job_id, ctx.port));
    let mut last_err: Option<reqwest::Error> = None;
    let mut upstream_resp: Option<reqwest::Response> = None;

    for (idx, (url, host_header)) in candidates.iter().enumerate() {
        let mut builder = ctx
            .client
            .request(reqwest_method.clone(), url)
            .body(body_bytes.clone());

        for (name, value) in &req_headers {
            let n = name.as_str();
            if is_hop_by_hop(n)
                || n.eq_ignore_ascii_case("host")
                || n.eq_ignore_ascii_case("authorization")
                || n.eq_ignore_ascii_case("x-forwarded-user")
                || n.eq_ignore_ascii_case("x-forwarded-for")
                || n.eq_ignore_ascii_case("x-forwarded-host")
                || n.eq_ignore_ascii_case("x-forwarded-proto")
                || n.eq_ignore_ascii_case("x-real-ip")
                || n.eq_ignore_ascii_case("forwarded")
                || n.eq_ignore_ascii_case("content-length")
                || n.eq_ignore_ascii_case("accept-encoding")
                || ctx
                    .trusted_auth_header
                    .is_some_and(|th| n.eq_ignore_ascii_case(th))
            {
                continue;
            }
            if n.eq_ignore_ascii_case("cookie") {
                if let Ok(raw_cookie) = value.to_str() {
                    if let Some(clean_cookie) = sanitize_cookie_header(raw_cookie) {
                        builder = builder.header(header::COOKIE, clean_cookie);
                    }
                }
                continue;
            }
            builder = builder.header(name.clone(), value.clone());
        }

        // Request uncompressed content when HTML rewriting may apply so we don't corrupt gzip
        builder = builder
            .header(header::HOST, host_header.as_str())
            .header(header::ACCEPT_ENCODING, "identity");
        if !base_prefix.is_empty() {
            builder = builder.header("X-Forwarded-Prefix", base_prefix.as_str());
        }

        match builder.send().await {
            Ok(resp) => {
                upstream_resp = Some(resp);
                break;
            }
            Err(err) => {
                let can_retry_v6 = idx + 1 < candidates.len() && err.is_connect();
                last_err = Some(err);
                if !can_retry_v6 {
                    break;
                }
            }
        }
    }

    let Some(mut resp) = upstream_resp else {
        let detail = last_err
            .map(|e| e.to_string())
            .unwrap_or_else(|| "connection refused".to_string());
        return Ok((
            StatusCode::BAD_GATEWAY,
            axum::Json(serde_json::json!({
                "error": format!("Preview upstream on port {} is unreachable: {detail}", ctx.port),
            })),
        )
            .into_response());
    };

    let status = StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let upstream_headers = resp.headers().clone();
    let content_type = upstream_headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    let is_html = content_type.starts_with("text/html");

    let mut out_headers = HeaderMap::new();
    for (name, value) in &upstream_headers {
        let n = name.as_str();
        if is_hop_by_hop(n)
            || n.eq_ignore_ascii_case("x-frame-options")
            || n.eq_ignore_ascii_case("content-security-policy")
            || n.eq_ignore_ascii_case("content-security-policy-report-only")
            || (is_html && n.eq_ignore_ascii_case("content-length"))
        {
            continue;
        }
        if n.eq_ignore_ascii_case("location") {
            if let Ok(raw_loc) = value.to_str() {
                let rewritten = rewrite_location_header(raw_loc, &base_prefix, ctx.port);
                if let Ok(hv) = HeaderValue::from_str(&rewritten) {
                    out_headers.append(header::LOCATION, hv);
                    continue;
                }
            }
        }
        if n.eq_ignore_ascii_case("set-cookie") {
            if let Ok(raw_sc) = value.to_str() {
                if let Some(rewritten) = rewrite_set_cookie_header(raw_sc, &base_prefix) {
                    if let Ok(hv) = HeaderValue::from_str(&rewritten) {
                        out_headers.append(header::SET_COOKIE, hv);
                    }
                }
            }
            continue;
        }
        out_headers.append(name.clone(), value.clone());
    }

    // Ensure preview responses cannot MIME-sniff and always send same-origin Referer
    out_headers.insert(
        HeaderName::from_static("referrer-policy"),
        HeaderValue::from_static("same-origin"),
    );
    out_headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );

    if let Some(cl) = resp.content_length() {
        if cl as usize > MAX_PROXY_RESP_BODY_BYTES {
            return Ok((
                StatusCode::BAD_GATEWAY,
                axum::Json(serde_json::json!({
                    "error": format!(
                        "Preview upstream response exceeds maximum allowed size ({MAX_PROXY_RESP_BODY_BYTES} bytes)"
                    ),
                })),
            )
                .into_response());
        }
    }

    let mut bytes = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| BurlError::Runner(format!("failed reading preview upstream body: {e}")))?
    {
        if bytes.len().saturating_add(chunk.len()) > MAX_PROXY_RESP_BODY_BYTES {
            return Ok((
                StatusCode::BAD_GATEWAY,
                axum::Json(serde_json::json!({
                    "error": format!(
                        "Preview upstream response exceeds maximum allowed size ({MAX_PROXY_RESP_BODY_BYTES} bytes)"
                    ),
                })),
            )
                .into_response());
        }
        bytes.extend_from_slice(&chunk);
    }

    let final_body = if is_html && !base_prefix.is_empty() && bytes.len() <= MAX_HTML_REWRITE_BYTES
    {
        let html = String::from_utf8_lossy(&bytes);
        Body::from(rewrite_html_root_paths(&html, &base_prefix))
    } else {
        Body::from(bytes)
    };

    let mut response = Response::builder()
        .status(status)
        .body(final_body)
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
    *response.headers_mut() = out_headers;
    Ok(response)
}

pub struct WsProxyParams {
    pub runner: std::sync::Arc<dyn JobRunner>,
    pub policy: PreviewPolicy,
    pub job_id: Uuid,
    pub port: u16,
    pub subpath: String,
    pub query: Option<String>,
}

pub async fn proxy_websocket_upgrade(
    ws: WebSocketUpgrade,
    req_headers: &HeaderMap,
    params: WsProxyParams,
) -> Result<Response> {
    let WsProxyParams {
        runner,
        policy,
        job_id,
        port,
        subpath,
        query,
    } = params;
    policy.is_port_allowed(port)?;
    let endpoint = runner.preview_endpoint(job_id).await?;
    let candidates = build_upstream_urls(&endpoint, "ws", port, &subpath, query.as_deref())?;

    let protocols: Vec<String> = req_headers
        .get(header::SEC_WEBSOCKET_PROTOCOL)
        .and_then(|v| v.to_str().ok())
        .map(|s| {
            s.split(',')
                .map(|p| p.trim().to_string())
                .filter(|p| !p.is_empty())
                .collect()
        })
        .unwrap_or_default();

    let mut ws_builder = ws;
    if !protocols.is_empty() {
        ws_builder = ws_builder.protocols(protocols.clone());
    }

    Ok(ws_builder.on_upgrade(move |client_ws| async move {
        if let Err(err) = bridge_preview_ws(client_ws, candidates, protocols).await {
            debug!(job_id = %job_id, port, error = %err, "preview websocket bridge closed");
        }
    }))
}

async fn bridge_preview_ws(
    client_ws: WebSocket,
    candidates: Vec<(String, String)>,
    protocols: Vec<String>,
) -> std::result::Result<(), String> {
    let mut upstream_stream = None;
    let mut last_err = String::new();

    for (url, host_header) in &candidates {
        let mut req = url
            .as_str()
            .into_client_request()
            .map_err(|e| format!("invalid upstream ws url: {e}"))?;
        if let Ok(hv) = HeaderValue::from_str(host_header) {
            req.headers_mut().insert(header::HOST, hv);
        }
        if !protocols.is_empty() {
            if let Ok(hv) = HeaderValue::from_str(&protocols.join(", ")) {
                req.headers_mut().insert(header::SEC_WEBSOCKET_PROTOCOL, hv);
            }
        }
        let tls_opts = crate::tls::ClientTlsOptions::from_env();
        match crate::tls::connect_ws_async(req, &tls_opts).await {
            Ok((stream, _resp)) => {
                upstream_stream = Some(stream);
                break;
            }
            Err(e) => {
                last_err = e.to_string();
            }
        }
    }

    let Some(upstream) = upstream_stream else {
        warn!(error = %last_err, "preview websocket upstream connection failed");
        return Err(last_err);
    };

    let (mut client_tx, mut client_rx) = client_ws.split();
    let (mut up_tx, mut up_rx) = upstream.split();

    loop {
        tokio::select! {
            msg = client_rx.next() => {
                match msg {
                    Some(Ok(AxumWsMsg::Text(t))) => {
                        if up_tx.send(TungMsg::Text(t.to_string().into())).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(AxumWsMsg::Binary(b))) => {
                        if up_tx.send(TungMsg::Binary(b.to_vec().into())).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(AxumWsMsg::Ping(p))) => {
                        if up_tx.send(TungMsg::Ping(p.to_vec().into())).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(AxumWsMsg::Pong(p))) => {
                        if up_tx.send(TungMsg::Pong(p.to_vec().into())).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(AxumWsMsg::Close(_))) | None => {
                        let _ = up_tx.send(TungMsg::Close(None)).await;
                        break;
                    }
                    Some(Err(_)) => break,
                }
            }
            msg = up_rx.next() => {
                match msg {
                    Some(Ok(TungMsg::Text(t))) => {
                        if client_tx.send(AxumWsMsg::Text(t.to_string().into())).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(TungMsg::Binary(b))) => {
                        if client_tx.send(AxumWsMsg::Binary(b.to_vec().into())).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(TungMsg::Ping(p))) => {
                        if client_tx.send(AxumWsMsg::Ping(p.to_vec().into())).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(TungMsg::Pong(p))) => {
                        if client_tx.send(AxumWsMsg::Pong(p.to_vec().into())).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(TungMsg::Close(frame))) => {
                        let axum_frame = frame.map(|f| AxumCloseFrame {
                            code: f.code.into(),
                            reason: f.reason.to_string().into(),
                        });
                        let _ = client_tx.send(AxumWsMsg::Close(axum_frame)).await;
                        break;
                    }
                    Some(Ok(TungMsg::Frame(_))) => {}
                    Some(Err(_)) | None => break,
                }
            }
        }
    }

    Ok(())
}

/// Helper to check whether a `Referer` header came from a Burl preview iframe, and if so,
/// return the job prefix `/api/v1/jobs/<id>/preview/` it originated from.
pub fn extract_preview_referer_prefix(headers: &HeaderMap) -> Option<String> {
    let referer = headers.get(header::REFERER)?.to_str().ok()?;
    let uri: Uri = referer.parse().ok()?;
    let path = uri.path();
    // Match `/api/v1/jobs/<uuid>/preview/`
    let rest = path.strip_prefix("/api/v1/jobs/")?;
    let (job_id_str, after_job) = rest.split_once('/')?;
    if Uuid::parse_str(job_id_str).is_err() {
        return None;
    }
    if after_job == "preview" || after_job.starts_with("preview/") {
        Some(format!("/api/v1/jobs/{job_id_str}/preview/"))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, Ipv6Addr};

    #[test]
    fn port_policy_blocks_control_plane_privileged_and_infra_ports_by_default() {
        let policy = PreviewPolicy::new(true, 8787, Vec::new());
        assert!(policy.is_port_allowed(3000).is_ok());
        assert!(policy.is_port_allowed(5173).is_ok());
        assert!(policy.is_port_allowed(8080).is_ok());

        // Control plane port blocked
        assert!(policy.is_port_allowed(8787).is_err());
        // Privileged ports blocked
        assert!(policy.is_port_allowed(22).is_err());
        assert!(policy.is_port_allowed(80).is_err());
        // Infrastructure ports blocked
        assert!(policy.is_port_allowed(5432).is_err());
        assert!(policy.is_port_allowed(6379).is_err());
        assert!(policy.is_port_allowed(2375).is_err());
    }

    #[test]
    fn port_policy_respects_explicit_allowlist_ranges() {
        let ranges = PreviewPolicy::parse_port_ranges("3000-3010, 5173, 8080").unwrap();
        let policy = PreviewPolicy::new(true, 8787, ranges);
        assert!(policy.is_port_allowed(3000).is_ok());
        assert!(policy.is_port_allowed(3005).is_ok());
        assert!(policy.is_port_allowed(5173).is_ok());
        assert!(policy.is_port_allowed(8080).is_ok());
        assert!(policy.is_port_allowed(4000).is_err());
        assert!(policy.is_port_allowed(8787).is_err());

        let disabled = PreviewPolicy::new(false, 8787, Vec::new());
        assert!(disabled.is_port_allowed(3000).is_err());
    }

    #[test]
    fn pod_ip_validation_blocks_loopback_and_cloud_metadata() {
        assert!(validate_pod_ip(IpAddr::V4(Ipv4Addr::new(10, 244, 1, 15))).is_ok());
        assert!(validate_pod_ip(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1))).is_err());
        assert!(validate_pod_ip(IpAddr::V4(Ipv4Addr::new(169, 254, 169, 254))).is_err());
        assert!(validate_pod_ip(IpAddr::V4(Ipv4Addr::UNSPECIFIED)).is_err());
        assert!(validate_pod_ip(IpAddr::V6(Ipv6Addr::LOCALHOST)).is_err());
    }

    #[test]
    fn parses_lsof_and_proc_net_tcp_listening_ports() {
        let lsof_sample = "p4242\ncnode\nn*:5173\np9001\ncpython3\nn127.0.0.1:8000\nn[::1]:8001\n";
        let parsed = parse_lsof_listen_output(lsof_sample);
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[0].port, 5173);
        assert_eq!(parsed[0].pid, Some(4242));
        assert_eq!(parsed[0].process.as_deref(), Some("node"));
        assert_eq!(parsed[1].port, 8000);
        assert_eq!(parsed[2].port, 8001);

        let proc_sample = "  sl  local_address rem_address   st tx_queue rx_queue\n   0: 0100007F:0BB8 00000000:0000 0A 00000000:00000000\n   1: 00000000:1435 00000000:0000 01 00000000:00000000\n";
        let tcp_ports = parse_proc_net_tcp(proc_sample, false);
        assert_eq!(tcp_ports, vec![(3000, "127.0.0.1".to_string())]);
    }

    #[test]
    fn rewrites_html_root_paths_locations_and_strips_burl_cookies() {
        let prefix = "/api/v1/jobs/11111111-1111-1111-1111-111111111111/preview/5173";
        let html = r#"<script type="module" src="/@vite/client"></script><link href="/assets/app.css"><a href="//cdn.example.com/a.js">cdn</a><form action="/submit"></form>"#;
        let out = rewrite_html_root_paths(html, prefix);
        assert!(out.contains(&format!("src=\"{prefix}/@vite/client\"")));
        assert!(out.contains(&format!("href=\"{prefix}/assets/app.css\"")));
        assert!(out.contains("href=\"//cdn.example.com/a.js\""));
        assert!(out.contains(&format!("action=\"{prefix}/submit\"")));

        assert_eq!(
            rewrite_location_header("/dashboard", prefix, 5173),
            format!("{prefix}/dashboard")
        );
        assert_eq!(
            rewrite_location_header("http://localhost:5173/login", prefix, 5173),
            format!("{prefix}/login")
        );
        assert_eq!(
            rewrite_location_header("https://external.example.com/ok", prefix, 5173),
            "https://external.example.com/ok"
        );

        assert_eq!(
            sanitize_cookie_header("burl_session=secret123; app_theme=dark; burl_oidc_state=xyz"),
            Some("app_theme=dark".to_string())
        );
        assert_eq!(sanitize_cookie_header("burl_session=secret123"), None);

        let mut headers = HeaderMap::new();
        headers.insert(
            header::REFERER,
            HeaderValue::from_str(&format!("http://localhost:8787{prefix}/index.html")).unwrap(),
        );
        assert_eq!(
            extract_preview_referer_prefix(&headers).as_deref(),
            Some("/api/v1/jobs/11111111-1111-1111-1111-111111111111/preview/")
        );

        // Upstream Set-Cookie attempting to overwrite Burl session cookies is dropped
        assert!(rewrite_set_cookie_header("burl_session=evil; Path=/", prefix).is_none());
        assert!(rewrite_set_cookie_header("burl_preview_session=evil; Path=/", prefix).is_none());
        assert!(rewrite_set_cookie_header("app_sid=ok; Domain=evil.com; Path=/", prefix).is_some());
    }

    #[test]
    fn preview_ticket_store_and_host_routing_enforce_job_port_scope() {
        let store = PreviewTicketStore::new();
        let job_a = Uuid::new_v4();
        let job_b = Uuid::new_v4();
        let user_id = Uuid::new_v4();

        let ticket = store.mint_ticket(job_a, 5173, user_id);
        // Wrong port or wrong job cannot exchange ticket
        assert!(store.exchange_ticket(&ticket, job_a, 3000).is_none());
        // Ticket was consumed on first attempt (fail-closed single-use)
        assert!(store.exchange_ticket(&ticket, job_a, 5173).is_none());

        let ticket2 = store.mint_ticket(job_a, 5173, user_id);
        let session = store.exchange_ticket(&ticket2, job_a, 5173).unwrap();
        assert_eq!(store.verify_session(&session, job_a, 5173), Some(user_id));
        assert_eq!(store.verify_session(&session, job_a, 3000), None);
        assert_eq!(store.verify_session(&session, job_b, 5173), None);

        let host = format!("{job_a}-5173.preview.burl.local:8443");
        assert_eq!(
            parse_preview_host(&host, "preview.burl.local"),
            Some((job_a, 5173))
        );
        assert_eq!(
            parse_preview_host("nested.sub.preview.burl.local", "preview.burl.local"),
            None
        );

        // IPv4-mapped metadata IPv6 is blocked
        let mapped_meta: IpAddr = "::ffff:169.254.169.254".parse().unwrap();
        assert!(validate_pod_ip(mapped_meta).is_err());
    }

    #[test]
    fn stateless_hmac_preview_tickets_and_sessions_work_across_replicas() {
        let secret = "shared-ha-cluster-preview-secret-0123456789abcdef";
        let replica_a = PreviewTicketStore::with_signing_secret(secret);
        let replica_b = PreviewTicketStore::with_signing_secret(secret);
        let other_cluster = PreviewTicketStore::with_signing_secret("different-cluster-secret");

        let job_id = Uuid::new_v4();
        let user_id = Uuid::new_v4();

        // Replica A mints a ticket; Replica B exchanges it without shared RAM
        let ticket = replica_a.mint_ticket(job_id, 5173, user_id);
        assert!(ticket.starts_with("v1t."));

        // Another cluster with a different secret rejects the ticket
        assert!(other_cluster.exchange_ticket(&ticket, job_id, 5173).is_none());

        // Tampered signature is rejected
        let tampered = format!("{ticket}0");
        assert!(replica_b.exchange_ticket(&tampered, job_id, 5173).is_none());

        // Replica B exchanges ticket -> session cookie, which Replica A verifies statelessly
        let session = replica_b.exchange_ticket(&ticket, job_id, 5173).unwrap();
        assert!(session.starts_with("v1s."));
        assert_eq!(replica_a.verify_session(&session, job_id, 5173), Some(user_id));
        assert_eq!(replica_b.verify_session(&session, job_id, 5173), Some(user_id));

        // Ticket cannot be swapped for a session token or verified under wrong cluster/port
        assert_eq!(replica_a.verify_session(&ticket, job_id, 5173), None);
        assert_eq!(other_cluster.verify_session(&session, job_id, 5173), None);
        assert_eq!(replica_a.verify_session(&session, job_id, 3000), None);
    }
}
