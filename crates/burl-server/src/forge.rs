use crate::manager::JobManager;
use crate::settings::SettingsService;
use crate::workspace::GitCreatePrResponse;
use axum::http::HeaderMap;
use burl_core::{
    constant_time_eq, is_cloud_metadata_ip, percent_encode_component, sha256_hex, ActorContext,
    AgentKind, AuthMethod, BurlError, CreateJobRequest, EventPayload, Job, JobStatus,
    JobVisibility, Result, Role,
};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Instant;
use burl_store::JobStore;
use chrono::{DateTime, Utc};
use ring::hmac;
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::Duration;
use tracing::{info, warn};
use uuid::Uuid;

const NS_FORGE_INTEGRATIONS: &str = "forge_integrations";
const BOT_COMMENT_MARKER: &str = "<!-- burl-bot -->";
const WEBHOOK_REPLAY_WINDOW: Duration = Duration::from_secs(15 * 60);
const MAX_DELIVERY_CACHE: usize = 4096;

async fn validate_forge_api_origin(origin: &str) -> Result<()> {
    let parsed = reqwest::Url::parse(origin).map_err(|e| {
        BurlError::InvalidRequest(format!("invalid forge API origin '{origin}': {e}"))
    })?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(BurlError::InvalidRequest(
            "forge API origin must use http:// or https://".to_string(),
        ));
    }
    let host = parsed.host_str().ok_or_else(|| {
        BurlError::InvalidRequest("forge API origin missing host".to_string())
    })?;
    let port = parsed.port_or_known_default().unwrap_or(443);
    if let Ok(ip) = host.trim_matches(['[', ']']).parse::<std::net::IpAddr>() {
        if is_cloud_metadata_ip(ip) {
            return Err(BurlError::Forbidden(format!(
                "refusing to contact cloud metadata IP '{ip}'"
            )));
        }
    } else if let Ok(addrs) = tokio::net::lookup_host((host, port)).await {
        for addr in addrs {
            if is_cloud_metadata_ip(addr.ip()) {
                return Err(BurlError::Forbidden(format!(
                    "forge API host '{host}' resolved to cloud metadata IP {}",
                    addr.ip()
                )));
            }
        }
    }
    Ok(())
}

fn encode_owner_path(owner: &str) -> String {
    owner
        .split('/')
        .map(percent_encode_component)
        .collect::<Vec<_>>()
        .join("/")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ForgeKind {
    Forgejo,
    #[serde(alias = "github")]
    GitHub,
    #[serde(alias = "gitlab")]
    GitLab,
}

impl ForgeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Forgejo => "forgejo",
            Self::GitHub => "github",
            Self::GitLab => "gitlab",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Forgejo => "Forgejo / Gitea",
            Self::GitHub => "GitHub",
            Self::GitLab => "GitLab",
        }
    }
}

impl std::fmt::Display for ForgeKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedRemote {
    pub kind: ForgeKind,
    pub host: String,
    pub api_origin: String,
    pub owner: String,
    pub repo: String,
    pub full_path: String,
}

/// Parses HTTPS, HTTP, `ssh://`, and SCP-style (`git@host:owner/repo.git`) Git remote URLs
/// into forge API metadata.
pub fn parse_git_remote(url: &str, override_kind: Option<ForgeKind>) -> Option<ParsedRemote> {
    let trimmed = url.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return None;
    }

    let (scheme, authority, raw_path) = if let Some(rest) = trimmed.strip_prefix("https://") {
        let (auth, path) = rest.split_once('/')?;
        ("https", auth, path)
    } else if let Some(rest) = trimmed.strip_prefix("http://") {
        let (auth, path) = rest.split_once('/')?;
        ("http", auth, path)
    } else if let Some(rest) = trimmed.strip_prefix("ssh://") {
        let (auth, path) = rest.split_once('/')?;
        ("ssh", auth, path)
    } else if let Some((_, after_at)) = trimmed.split_once('@') {
        let (host, path) = after_at.split_once(':')?;
        ("ssh", host, path)
    } else {
        return None;
    };

    let host_port = authority.rsplit('@').next()?;
    let (host_raw, port_opt) = if let Some(bracketed) = host_port.strip_prefix('[') {
        let (h, rest) = bracketed.split_once(']')?;
        let p = rest.strip_prefix(':');
        (h, p)
    } else if let Some((h, p)) = host_port.split_once(':') {
        (h, Some(p))
    } else {
        (host_port, None)
    };

    let host = host_raw.trim().to_ascii_lowercase();
    if host.is_empty() {
        return None;
    }

    let clean_path = raw_path
        .trim_start_matches('/')
        .trim_end_matches('/')
        .strip_suffix(".git")
        .unwrap_or(raw_path.trim_start_matches('/').trim_end_matches('/'));
    let segments: Vec<&str> = clean_path
        .split('/')
        .filter(|s| !s.trim().is_empty())
        .collect();
    if segments.len() < 2 {
        return None;
    }

    let repo = segments[segments.len() - 1].to_string();
    let owner = segments[..segments.len() - 1].join("/");
    let full_path = segments.join("/");

    let kind = override_kind.unwrap_or_else(|| infer_forge_kind(&host));
    let api_origin = if scheme == "http" || scheme == "https" {
        match port_opt {
            Some(p) if !p.is_empty() => format!("{scheme}://{host}:{p}"),
            _ => format!("{scheme}://{host}"),
        }
    } else {
        // SSH URLs often carry non-HTTP ports (e.g., :22 or :2022); default the web API to https://host
        format!("https://{host}")
    };

    Some(ParsedRemote {
        kind,
        host,
        api_origin,
        owner,
        repo,
        full_path,
    })
}

fn infer_forge_kind(host: &str) -> ForgeKind {
    if host == "github.com" || host.ends_with(".github.com") {
        ForgeKind::GitHub
    } else if host == "gitlab.com" || host.contains("gitlab") {
        ForgeKind::GitLab
    } else {
        ForgeKind::Forgejo
    }
}

fn percent_encode_path_segment(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => {
                out.push_str(&format!("%{b:02X}"));
            }
        }
    }
    out
}

fn github_api_base(remote: &ParsedRemote) -> String {
    if remote.host == "github.com" {
        "https://api.github.com".to_string()
    } else {
        format!("{}/api/v3", remote.api_origin.trim_end_matches('/'))
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ForgeRemoteInfo {
    pub is_git_repo: bool,
    pub remote_url: Option<String>,
    pub forge_kind: Option<ForgeKind>,
    pub host: Option<String>,
    pub api_origin: Option<String>,
    pub owner: Option<String>,
    pub repo: Option<String>,
    pub head_branch: Option<String>,
    pub default_base: Option<String>,
    pub has_api_token: bool,
    pub gh_fallback_available: bool,
}

pub fn gh_cli_available() -> bool {
    std::env::var_os("PATH")
        .map(|paths| {
            std::env::split_paths(&paths).any(|dir| {
                let candidate = dir.join("gh");
                candidate.is_file()
            })
        })
        .unwrap_or(false)
}

/// Creates a Pull Request / Merge Request directly via the detected forge's REST API.
#[allow(clippy::too_many_arguments)]
pub async fn create_pull_request(
    http: &reqwest::Client,
    remote: &ParsedRemote,
    token: &str,
    head: &str,
    base: &str,
    title: &str,
    body: &str,
    draft: bool,
) -> Result<GitCreatePrResponse> {
    let origin = remote.api_origin.trim_end_matches('/');
    validate_forge_api_origin(origin).await?;
    let enc_owner = encode_owner_path(&remote.owner);
    let enc_repo = percent_encode_component(&remote.repo);
    let (resp, provider_label) = match remote.kind {
        ForgeKind::Forgejo => {
            let final_title = if draft
                && !title.starts_with("WIP:")
                && !title.starts_with("Draft:")
                && !title.starts_with("[WIP]")
            {
                format!("WIP: {title}")
            } else {
                title.to_string()
            };
            let url = format!(
                "{origin}/api/v1/repos/{enc_owner}/{enc_repo}/pulls"
            );
            let res = http
                .post(&url)
                .header("Authorization", format!("token {token}"))
                .header("Accept", "application/json")
                .header("User-Agent", "Burl-IDE")
                .json(&serde_json::json!({
                    "title": final_title,
                    "body": body,
                    "head": head,
                    "base": base,
                }))
                .send()
                .await
                .map_err(|e| BurlError::Runner(format!("Forgejo API request failed: {e}")))?;
            (res, "forgejo-api")
        }
        ForgeKind::GitHub => {
            let api_base = github_api_base(remote);
            let url = format!("{api_base}/repos/{enc_owner}/{enc_repo}/pulls");
            let res = http
                .post(&url)
                .header("Authorization", format!("Bearer {token}"))
                .header("Accept", "application/vnd.github+json")
                .header("X-GitHub-Api-Version", "2022-11-28")
                .header("User-Agent", "Burl-IDE")
                .json(&serde_json::json!({
                    "title": title,
                    "body": body,
                    "head": head,
                    "base": base,
                    "draft": draft,
                }))
                .send()
                .await
                .map_err(|e| BurlError::Runner(format!("GitHub API request failed: {e}")))?;
            (res, "github-api")
        }
        ForgeKind::GitLab => {
            let final_title = if draft && !title.starts_with("Draft:") && !title.starts_with("WIP:")
            {
                format!("Draft: {title}")
            } else {
                title.to_string()
            };
            let project_id = percent_encode_path_segment(&remote.full_path);
            let url = format!("{origin}/api/v4/projects/{project_id}/merge_requests");
            let res = http
                .post(&url)
                .header("PRIVATE-TOKEN", token)
                .header("Accept", "application/json")
                .header("User-Agent", "Burl-IDE")
                .json(&serde_json::json!({
                    "title": final_title,
                    "description": body,
                    "source_branch": head,
                    "target_branch": base,
                }))
                .send()
                .await
                .map_err(|e| BurlError::Runner(format!("GitLab API request failed: {e}")))?;
            (res, "gitlab-api")
        }
    };

    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        let msg = serde_json::from_str::<serde_json::Value>(&text)
            .ok()
            .and_then(|v| {
                v.get("message")
                    .and_then(|m| m.as_str())
                    .or_else(|| v.get("error").and_then(|m| m.as_str()))
                    .map(ToString::to_string)
            })
            .unwrap_or_else(|| text.chars().take(400).collect());
        return Err(BurlError::Runner(format!(
            "{} PR creation failed (HTTP {}): {}",
            remote.kind.display_name(),
            status.as_u16(),
            msg.trim()
        )));
    }

    let parsed: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
    let pr_url = parsed
        .get("html_url")
        .or_else(|| parsed.get("web_url"))
        .or_else(|| parsed.get("url"))
        .and_then(|v| v.as_str())
        .map(ToString::to_string);
    let number = parsed
        .get("number")
        .or_else(|| parsed.get("iid"))
        .and_then(|v| v.as_u64());

    let output = match (&pr_url, number) {
        (Some(u), Some(n)) => format!("Created {} #{n}: {u}", remote.kind.display_name()),
        (Some(u), None) => format!("Created {} PR: {u}", remote.kind.display_name()),
        _ => format!("Created {} pull request", remote.kind.display_name()),
    };

    Ok(GitCreatePrResponse {
        ok: true,
        url: pr_url,
        output,
        provider: Some(provider_label.to_string()),
    })
}

/// Posts a comment back to a Forgejo, GitHub, or GitLab issue or PR/MR.
pub async fn post_issue_comment(
    http: &reqwest::Client,
    remote: &ParsedRemote,
    token: &str,
    number: u64,
    is_merge_request: bool,
    body: &str,
) -> Result<()> {
    let origin = remote.api_origin.trim_end_matches('/');
    validate_forge_api_origin(origin).await?;
    let enc_owner = encode_owner_path(&remote.owner);
    let enc_repo = percent_encode_component(&remote.repo);
    let marked_body = if body.contains(BOT_COMMENT_MARKER) {
        body.to_string()
    } else {
        format!("{BOT_COMMENT_MARKER}\n{body}")
    };

    let resp = match remote.kind {
        ForgeKind::Forgejo => {
            let url = format!(
                "{origin}/api/v1/repos/{enc_owner}/{enc_repo}/issues/{number}/comments"
            );
            http.post(&url)
                .header("Authorization", format!("token {token}"))
                .header("Accept", "application/json")
                .header("User-Agent", "Burl-IDE")
                .json(&serde_json::json!({ "body": marked_body }))
                .send()
                .await
        }
        ForgeKind::GitHub => {
            let api_base = github_api_base(remote);
            let url = format!(
                "{api_base}/repos/{enc_owner}/{enc_repo}/issues/{number}/comments"
            );
            http.post(&url)
                .header("Authorization", format!("Bearer {token}"))
                .header("Accept", "application/vnd.github+json")
                .header("X-GitHub-Api-Version", "2022-11-28")
                .header("User-Agent", "Burl-IDE")
                .json(&serde_json::json!({ "body": marked_body }))
                .send()
                .await
        }
        ForgeKind::GitLab => {
            let project_id = percent_encode_path_segment(&remote.full_path);
            let kind_seg = if is_merge_request {
                "merge_requests"
            } else {
                "issues"
            };
            let url = format!("{origin}/api/v4/projects/{project_id}/{kind_seg}/{number}/notes");
            http.post(&url)
                .header("PRIVATE-TOKEN", token)
                .header("Accept", "application/json")
                .header("User-Agent", "Burl-IDE")
                .json(&serde_json::json!({ "body": marked_body }))
                .send()
                .await
        }
    }
    .map_err(|e| BurlError::Runner(format!("forge comment request failed: {e}")))?;

    if !resp.status().is_success() {
        let code = resp.status().as_u16();
        let text = resp.text().await.unwrap_or_default();
        return Err(BurlError::Runner(format!(
            "forge comment failed (HTTP {code}): {}",
            text.chars().take(240).collect::<String>()
        )));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Forge Webhook Integrations & Automated Bot Triggers
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ForgeIntegrationStored {
    id: String,
    name: String,
    forge_kind: ForgeKind,
    repo_path: String,
    #[serde(default)]
    api_base_url: Option<String>,
    #[serde(default = "default_mention")]
    trigger_mention: String,
    #[serde(default = "default_label")]
    trigger_label: String,
    #[serde(default = "default_true")]
    trigger_on_ci_failure: bool,
    #[serde(default = "default_true")]
    post_comments: bool,
    #[serde(default = "default_agent")]
    agent: AgentKind,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    base_branch: Option<String>,
    #[serde(default = "default_true")]
    enabled: bool,
    #[serde(default)]
    allowed_authors: Vec<String>,
    #[serde(default = "default_true")]
    require_approval: bool,
    secret_enc: String,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

fn default_mention() -> String {
    "@burl".to_string()
}

fn default_label() -> String {
    "burl".to_string()
}

fn default_true() -> bool {
    true
}

fn default_agent() -> AgentKind {
    AgentKind::Native
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ForgeIntegrationPublic {
    pub id: String,
    pub name: String,
    pub forge_kind: ForgeKind,
    pub repo_path: String,
    pub api_base_url: Option<String>,
    pub trigger_mention: String,
    pub trigger_label: String,
    pub trigger_on_ci_failure: bool,
    pub post_comments: bool,
    pub agent: AgentKind,
    pub model: Option<String>,
    pub base_branch: Option<String>,
    pub enabled: bool,
    #[serde(default)]
    pub allowed_authors: Vec<String>,
    #[serde(default = "default_true")]
    pub require_approval: bool,
    pub has_secret: bool,
    pub webhook_path: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl ForgeIntegrationStored {
    fn to_public(&self) -> ForgeIntegrationPublic {
        ForgeIntegrationPublic {
            id: self.id.clone(),
            name: self.name.clone(),
            forge_kind: self.forge_kind,
            repo_path: self.repo_path.clone(),
            api_base_url: self.api_base_url.clone(),
            trigger_mention: self.trigger_mention.clone(),
            trigger_label: self.trigger_label.clone(),
            trigger_on_ci_failure: self.trigger_on_ci_failure,
            post_comments: self.post_comments,
            agent: self.agent,
            model: self.model.clone(),
            base_branch: self.base_branch.clone(),
            enabled: self.enabled,
            allowed_authors: self.allowed_authors.clone(),
            require_approval: self.require_approval,
            has_secret: !self.secret_enc.is_empty(),
            webhook_path: format!("/api/v1/webhooks/forge/{}", self.id),
            created_at: self.created_at,
            updated_at: self.updated_at,
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct UpsertForgeIntegrationRequest {
    pub id: Option<String>,
    pub name: String,
    pub forge_kind: ForgeKind,
    pub repo_path: String,
    #[serde(default)]
    pub api_base_url: Option<String>,
    #[serde(default = "default_mention")]
    pub trigger_mention: String,
    #[serde(default = "default_label")]
    pub trigger_label: String,
    #[serde(default = "default_true")]
    pub trigger_on_ci_failure: bool,
    #[serde(default = "default_true")]
    pub post_comments: bool,
    #[serde(default = "default_agent")]
    pub agent: AgentKind,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub base_branch: Option<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub allowed_authors: Vec<String>,
    #[serde(default = "default_true")]
    pub require_approval: bool,
}

#[derive(Debug, Serialize)]
pub struct UpsertForgeIntegrationResponse {
    pub integration: ForgeIntegrationPublic,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub webhook_secret: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct ForgeWebhookOutcome {
    pub accepted: bool,
    pub action: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub job_id: Option<Uuid>,
}

#[derive(Debug, Clone)]
pub struct ParsedForgeTrigger {
    pub kind: String,
    pub title: String,
    pub prompt: String,
    pub branch: Option<String>,
    pub comment_target: Option<CommentTarget>,
    pub triggered_by: String,
}

#[derive(Debug, Clone)]
pub struct CommentTarget {
    pub remote: ParsedRemote,
    pub number: u64,
    pub is_merge_request: bool,
}

pub struct ForgeService {
    store: JobStore,
    settings: Arc<SettingsService>,
    jobs: Arc<JobManager>,
    http: reqwest::Client,
    delivery_cache: Mutex<HashMap<String, Instant>>,
}

impl ForgeService {
    pub fn new(
        store: JobStore,
        settings: Arc<SettingsService>,
        jobs: Arc<JobManager>,
    ) -> Result<Arc<Self>> {
        burl_core::init_tls_provider();
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(20))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| BurlError::Store(format!("forge http client init failed: {e}")))?;
        Ok(Arc::new(Self {
            store,
            settings,
            jobs,
            http,
            delivery_cache: Mutex::new(HashMap::new()),
        }))
    }

    fn check_and_record_delivery(&self, integration_id: &str, headers: &HeaderMap, body: &[u8]) -> Result<()> {
        let delivery_id = headers
            .get("x-github-delivery")
            .or_else(|| headers.get("x-forgejo-delivery"))
            .or_else(|| headers.get("x-gitea-delivery"))
            .or_else(|| headers.get("x-gitlab-event-uuid"))
            .and_then(|v| v.to_str().ok())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| sha256_hex(body));
        let key = format!("{integration_id}:{delivery_id}");
        let now = Instant::now();
        let mut cache = self.delivery_cache.lock().unwrap_or_else(|e| e.into_inner());
        cache.retain(|_, ts| now.saturating_duration_since(*ts) < WEBHOOK_REPLAY_WINDOW);
        if cache.contains_key(&key) {
            return Err(BurlError::InvalidRequest(
                "duplicate webhook delivery rejected (replay protection)".to_string(),
            ));
        }
        if cache.len() >= MAX_DELIVERY_CACHE {
            if let Some(oldest) = cache
                .iter()
                .min_by_key(|(_, ts)| *ts)
                .map(|(k, _)| k.clone())
            {
                cache.remove(&oldest);
            }
        }
        cache.insert(key, now);
        Ok(())
    }

    pub fn http(&self) -> &reqwest::Client {
        &self.http
    }

    pub async fn list_integrations(&self) -> Result<Vec<ForgeIntegrationPublic>> {
        let rows = self.store.list_settings(NS_FORGE_INTEGRATIONS).await?;
        let mut out: Vec<ForgeIntegrationPublic> = rows
            .into_iter()
            .filter_map(|(_, raw)| serde_json::from_str::<ForgeIntegrationStored>(&raw).ok())
            .map(|rec| rec.to_public())
            .collect();
        out.sort_by_key(|a| a.name.to_lowercase());
        Ok(out)
    }

    pub async fn upsert_integration(
        &self,
        req: UpsertForgeIntegrationRequest,
    ) -> Result<UpsertForgeIntegrationResponse> {
        let name = req.name.trim().to_string();
        if name.is_empty() {
            return Err(BurlError::InvalidRequest(
                "integration name cannot be empty".to_string(),
            ));
        }
        let repo_path = req.repo_path.trim().to_string();
        if repo_path.is_empty() {
            return Err(BurlError::InvalidRequest(
                "repository path or URL cannot be empty".to_string(),
            ));
        }

        let id = req
            .id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| Uuid::new_v4().to_string());

        let existing = self
            .store
            .get_setting(NS_FORGE_INTEGRATIONS, &id)
            .await?
            .and_then(|raw| serde_json::from_str::<ForgeIntegrationStored>(&raw).ok());

        let (secret_enc, returned_secret) = match &existing {
            Some(ex) => (ex.secret_enc.clone(), None),
            None => {
                let plain = generate_webhook_secret()?;
                let enc = self.settings.encrypt_secret(&plain)?;
                (enc, Some(plain))
            }
        };

        let now = Utc::now();
        let stored = ForgeIntegrationStored {
            id: id.clone(),
            name,
            forge_kind: req.forge_kind,
            repo_path,
            api_base_url: req
                .api_base_url
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| s.trim_end_matches('/').to_string()),
            trigger_mention: req.trigger_mention.trim().to_string(),
            trigger_label: req.trigger_label.trim().to_string(),
            trigger_on_ci_failure: req.trigger_on_ci_failure,
            post_comments: req.post_comments,
            agent: req.agent,
            model: req
                .model
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string),
            base_branch: req
                .base_branch
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string),
            enabled: req.enabled,
            allowed_authors: req
                .allowed_authors
                .into_iter()
                .map(|a| a.trim().to_string())
                .filter(|a| !a.is_empty())
                .collect(),
            require_approval: req.require_approval,
            secret_enc,
            created_at: existing.map(|e| e.created_at).unwrap_or(now),
            updated_at: now,
        };

        let json_str = serde_json::to_string(&stored)
            .map_err(|e| BurlError::Store(format!("serialize forge integration failed: {e}")))?;
        self.store
            .upsert_setting(NS_FORGE_INTEGRATIONS, &id, &json_str)
            .await?;

        Ok(UpsertForgeIntegrationResponse {
            integration: stored.to_public(),
            webhook_secret: returned_secret,
        })
    }

    pub async fn rotate_secret(&self, id: &str) -> Result<(ForgeIntegrationPublic, String)> {
        let raw = self
            .store
            .get_setting(NS_FORGE_INTEGRATIONS, id)
            .await?
            .ok_or_else(|| {
                BurlError::InvalidRequest(format!("forge integration '{id}' not found"))
            })?;
        let mut stored: ForgeIntegrationStored = serde_json::from_str(&raw)
            .map_err(|e| BurlError::Store(format!("invalid forge integration record: {e}")))?;

        let plain = generate_webhook_secret()?;
        stored.secret_enc = self.settings.encrypt_secret(&plain)?;
        stored.updated_at = Utc::now();

        let json_str = serde_json::to_string(&stored)
            .map_err(|e| BurlError::Store(format!("serialize forge integration failed: {e}")))?;
        self.store
            .upsert_setting(NS_FORGE_INTEGRATIONS, id, &json_str)
            .await?;

        Ok((stored.to_public(), plain))
    }

    pub async fn delete_integration(&self, id: &str) -> Result<bool> {
        self.store.delete_setting(NS_FORGE_INTEGRATIONS, id).await
    }

    pub async fn handle_webhook(
        self: &Arc<Self>,
        id: &str,
        headers: &HeaderMap,
        body: &[u8],
    ) -> Result<ForgeWebhookOutcome> {
        let raw = self
            .store
            .get_setting(NS_FORGE_INTEGRATIONS, id)
            .await?
            .ok_or_else(|| {
                BurlError::InvalidRequest(format!("forge integration '{id}' not found"))
            })?;
        let integration: ForgeIntegrationStored = serde_json::from_str(&raw)
            .map_err(|e| BurlError::Store(format!("corrupt forge integration record: {e}")))?;

        if !integration.enabled {
            return Ok(ForgeWebhookOutcome {
                accepted: false,
                action: "ignored".to_string(),
                reason: Some("integration is disabled".to_string()),
                job_id: None,
            });
        }

        let secret = self.settings.decrypt_secret(&integration.secret_enc)?;
        verify_forge_signature(integration.forge_kind, headers, body, &secret)?;
        self.check_and_record_delivery(&integration.id, headers, body)?;

        let event_header = extract_event_header(headers);
        let payload: serde_json::Value = serde_json::from_slice(body).map_err(|e| {
            BurlError::InvalidRequest(format!("webhook body is not valid JSON: {e}"))
        })?;

        // Verify the webhook payload repository matches the configured integration repository (if remote URL)
        if let Some(configured_remote) =
            parse_git_remote(&integration.repo_path, Some(integration.forge_kind))
        {
            if let Some(payload_remote) = extract_remote_from_payload(&integration, &payload) {
                if !payload_remote
                    .full_path
                    .eq_ignore_ascii_case(&configured_remote.full_path)
                    || !payload_remote
                        .host
                        .eq_ignore_ascii_case(&configured_remote.host)
                {
                    return Err(BurlError::Forbidden(
                        "webhook payload repository does not match configured forge integration"
                            .to_string(),
                    ));
                }
            }
        }

        let Some(trigger) = parse_forge_webhook_event(&integration, event_header, &payload) else {
            return Ok(ForgeWebhookOutcome {
                accepted: false,
                action: "ignored".to_string(),
                reason: Some(format!(
                    "event '{}' did not match mention, label, or CI failure triggers",
                    event_header.unwrap_or("unknown")
                )),
                job_id: None,
            });
        };

        if !integration.allowed_authors.is_empty()
            && trigger.kind != "ci_failure"
            && !integration
                .allowed_authors
                .iter()
                .any(|a| a.eq_ignore_ascii_case(&trigger.triggered_by))
        {
            return Ok(ForgeWebhookOutcome {
                accepted: false,
                action: "ignored".to_string(),
                reason: Some(format!(
                    "author '{}' is not in allowed_authors for this integration",
                    trigger.triggered_by
                )),
                job_id: None,
            });
        }

        let actor = ActorContext {
            user_id: None,
            username: format!("forge-bot:{}", trigger.triggered_by),
            display_name: format!("{} ({})", integration.name, trigger.triggered_by),
            email: None,
            avatar_url: None,
            role: Role::Developer,
            auth_method: AuthMethod::Loopback,
            scopes: None,
        };

        let req = CreateJobRequest {
            title: Some(trigger.title.clone()),
            prompt: trigger.prompt.clone(),
            agent: integration.agent,
            runtime_plugin_id: None,
            repo_path: Some(integration.repo_path.clone()),
            base_branch: trigger.branch.clone().or(integration.base_branch.clone()),
            command_override: None,
            model: integration.model.clone(),
            require_approval: integration.require_approval,
            max_turns: None,
            max_cost_usd: None,
            thinking_token_budget: None,
            orchestrator_model: None,
            orchestrator_thinking_token_budget: None,
            system_prompt: None,
            system_prompt_replace: false,
            visibility: Some(JobVisibility::Shared),
            project_id: None,
            task_id: None,
            runner_tags: Vec::new(),
            queue: None,
            auto_spawn_jobs: None,
            auto_spawn_max_depth: None,
            auto_spawn_max_children: None,
        };

        let job = self.jobs.create_and_start_job(req, &actor).await?;
        info!(
            integration_id = %integration.id,
            job_id = %job.id,
            trigger_kind = %trigger.kind,
            "forge webhook triggered job"
        );

        if integration.post_comments {
            if let Some(target) = trigger.comment_target {
                let svc = Arc::clone(self);
                let job_snapshot = job.clone();
                let trigger_kind = trigger.kind.clone();
                tokio::spawn(async move {
                    svc.track_and_comment_job(job_snapshot, target, trigger_kind)
                        .await;
                });
            }
        }

        Ok(ForgeWebhookOutcome {
            accepted: true,
            action: trigger.kind,
            reason: None,
            job_id: Some(job.id),
        })
    }

    async fn track_and_comment_job(&self, job: Job, target: CommentTarget, trigger_kind: String) {
        let token = match self
            .settings
            .resolve_git_token_for_host(&target.remote.host, None)
            .await
        {
            Ok(Some((tok, _))) => tok,
            Ok(None) => {
                warn!(
                    host = %target.remote.host,
                    job_id = %job.id,
                    "skipping forge comment-back: no global HTTPS token configured for host"
                );
                return;
            }
            Err(e) => {
                warn!(error = %e, "failed to resolve forge token for comment-back");
                return;
            }
        };

        let start_msg = format!(
            "🤖 **Burl** started job `{}` (`{trigger_kind}`) using `{}`.\n\nI'll post a summary here once the run completes.",
            &job.id.to_string()[..8],
            job.agent.as_str()
        );
        if let Err(e) = post_issue_comment(
            &self.http,
            &target.remote,
            &token,
            target.number,
            target.is_merge_request,
            &start_msg,
        )
        .await
        {
            warn!(error = %e, job_id = %job.id, "failed to post initial forge comment");
        }

        let mut rx = self.jobs.subscribe_job(job.id).await;
        let mut last_assistant_msg = String::new();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3600);

        loop {
            if let Ok(Some(current)) = self.jobs.store().get_job(job.id).await {
                if current.status.is_terminal() {
                    let final_msg = self.settings.redact_str(&format_completion_comment(&current, &last_assistant_msg));
                    if let Err(e) = post_issue_comment(
                        &self.http,
                        &target.remote,
                        &token,
                        target.number,
                        target.is_merge_request,
                        &final_msg,
                    )
                    .await
                    {
                        warn!(error = %e, job_id = %job.id, "failed to post completion forge comment");
                    }
                    break;
                }
            }

            let wait = tokio::time::timeout_at(deadline, rx.recv()).await;
            match wait {
                Ok(Ok(ev)) => match ev.payload {
                    EventPayload::AgentMessage { text, .. } if !text.trim().is_empty() => {
                        last_assistant_msg = text;
                    }
                    EventPayload::StatusChanged { to, .. } if to.is_terminal() => {
                        if let Ok(Some(current)) = self.jobs.store().get_job(job.id).await {
                            let final_msg = self
                                .settings
                                .redact_str(&format_completion_comment(&current, &last_assistant_msg));
                            let _ = post_issue_comment(
                                &self.http,
                                &target.remote,
                                &token,
                                target.number,
                                target.is_merge_request,
                                &final_msg,
                            )
                            .await;
                        }
                        break;
                    }
                    _ => {}
                },
                Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => continue,
                Ok(Err(tokio::sync::broadcast::error::RecvError::Closed)) => break,
                Err(_) => break,
            }
        }
    }
}

fn format_completion_comment(job: &Job, last_message: &str) -> String {
    let icon = match job.status {
        JobStatus::Succeeded => "✅",
        JobStatus::Failed => "❌",
        JobStatus::Cancelled => "⏹️",
        _ => "ℹ️",
    };
    let short_id = &job.id.to_string()[..8];
    let mut out = format!(
        "{icon} **Burl job `{short_id}` finished: `{}`**\n",
        job.status
    );
    if let Some(ref br) = job.worktree_branch {
        out.push_str(&format!("- **Branch:** `{br}`\n"));
    }
    if job.turns > 0 {
        out.push_str(&format!("- **Turns:** {}\n", job.turns));
    }
    if let Some(cost) = job.estimated_cost_usd {
        out.push_str(&format!("- **Estimated Cost:** ${cost:.4}\n"));
    }
    if let Some(ref err) = job.error_message {
        out.push_str(&format!("\n**Error:** `{err}`\n"));
    } else if !last_message.trim().is_empty() {
        let excerpt: String = last_message.trim().chars().take(1200).collect();
        out.push_str(&format!("\n### Summary\n{excerpt}\n"));
    }
    out
}

fn generate_webhook_secret() -> Result<String> {
    let mut bytes = [0u8; 24];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| BurlError::Store("failed to generate webhook secret".to_string()))?;
    let mut hex = String::with_capacity(48);
    for b in bytes {
        hex.push_str(&format!("{b:02x}"));
    }
    Ok(format!("burl_fwh_{hex}"))
}

fn extract_event_header(headers: &HeaderMap) -> Option<&str> {
    headers
        .get("x-forgejo-event")
        .or_else(|| headers.get("x-gitea-event"))
        .or_else(|| headers.get("x-github-event"))
        .or_else(|| headers.get("x-gitlab-event"))
        .and_then(|v| v.to_str().ok())
}

pub fn verify_forge_signature(
    kind: ForgeKind,
    headers: &HeaderMap,
    body: &[u8],
    secret: &str,
) -> Result<()> {
    match kind {
        ForgeKind::GitLab => {
            let gl_token = headers
                .get("x-gitlab-token")
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| {
                    BurlError::Unauthorized("missing X-Gitlab-Token webhook secret".to_string())
                })?;
            if constant_time_eq(gl_token.as_bytes(), secret.as_bytes()) {
                return Ok(());
            }
            return Err(BurlError::Unauthorized(
                "invalid X-Gitlab-Token webhook secret".to_string(),
            ));
        }
        ForgeKind::GitHub => {}
        ForgeKind::Forgejo => {}
    }

    let raw_sig = match kind {
        ForgeKind::GitHub => headers.get("x-hub-signature-256"),
        ForgeKind::Forgejo => headers
            .get("x-hub-signature-256")
            .or_else(|| headers.get("x-forgejo-signature"))
            .or_else(|| headers.get("x-gitea-signature")),
        ForgeKind::GitLab => unreachable!(),
    }
    .and_then(|v| v.to_str().ok())
    .map(str::trim)
    .ok_or_else(|| {
        BurlError::Unauthorized(format!(
            "missing {} webhook signature header",
            kind.display_name()
        ))
    })?;

    let supplied_hex = raw_sig
        .strip_prefix("sha256=")
        .unwrap_or(raw_sig)
        .to_ascii_lowercase();

    let key = hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes());
    let tag = hmac::sign(&key, body);
    let mut expected_hex = String::with_capacity(64);
    for b in tag.as_ref() {
        expected_hex.push_str(&format!("{b:02x}"));
    }

    if !constant_time_eq(supplied_hex.as_bytes(), expected_hex.as_bytes()) {
        return Err(BurlError::Unauthorized(
            "invalid webhook HMAC-SHA256 signature".to_string(),
        ));
    }
    Ok(())
}

fn contains_mention(body: &str, mention: &str) -> bool {
    let needle = mention.trim().to_ascii_lowercase();
    if needle.is_empty() {
        return false;
    }
    let lower = body.to_ascii_lowercase();
    for (idx, _) in lower.match_indices(&needle) {
        let before_ok = idx == 0
            || lower[..idx]
                .chars()
                .next_back()
                .is_some_and(|c| !c.is_alphanumeric() && c != '_' && c != '-');
        let after_idx = idx + needle.len();
        let after_ok = after_idx >= lower.len()
            || lower[after_idx..]
                .chars()
                .next()
                .is_some_and(|c| !c.is_alphanumeric() && c != '_' && c != '-');
        if before_ok && after_ok {
            return true;
        }
    }
    false
}

fn extract_remote_from_payload(
    integration: &ForgeIntegrationStored,
    payload: &serde_json::Value,
) -> Option<ParsedRemote> {
    let url = payload
        .pointer("/repository/html_url")
        .or_else(|| payload.pointer("/repository/clone_url"))
        .or_else(|| payload.pointer("/project/web_url"))
        .or_else(|| payload.pointer("/project/git_http_url"))
        .and_then(|v| v.as_str())
        .or(Some(integration.repo_path.as_str()))?;

    let mut parsed = parse_git_remote(url, Some(integration.forge_kind))?;
    if let Some(ref custom_api) = integration.api_base_url {
        parsed.api_origin = custom_api.trim_end_matches('/').to_string();
    }
    Some(parsed)
}

fn parse_forge_webhook_event(
    integration: &ForgeIntegrationStored,
    event_header: Option<&str>,
    payload: &serde_json::Value,
) -> Option<ParsedForgeTrigger> {
    let event = event_header.unwrap_or("").trim().to_ascii_lowercase();
    let object_kind = payload
        .get("object_kind")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    // 1. Issue / PR Comment mention trigger (Forgejo, Gitea, GitHub, GitLab)
    if event == "issue_comment" || event == "note hook" || object_kind == "note" {
        if event == "issue_comment" {
            let action = payload.get("action").and_then(|v| v.as_str()).unwrap_or("");
            if action != "created" {
                return None;
            }
        }
        let comment_body = payload
            .pointer("/comment/body")
            .or_else(|| payload.pointer("/object_attributes/note"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if comment_body.contains(BOT_COMMENT_MARKER) {
            return None;
        }
        if !contains_mention(comment_body, &integration.trigger_mention) {
            return None;
        }

        let number = payload
            .pointer("/issue/number")
            .or_else(|| payload.pointer("/issue/iid"))
            .or_else(|| payload.pointer("/merge_request/iid"))
            .and_then(|v| v.as_u64())?;
        let is_mr = payload.pointer("/issue/pull_request").is_some()
            || payload.pointer("/merge_request").is_some();
        let issue_title = payload
            .pointer("/issue/title")
            .or_else(|| payload.pointer("/merge_request/title"))
            .and_then(|v| v.as_str())
            .unwrap_or("Issue");
        let issue_body = payload
            .pointer("/issue/body")
            .or_else(|| payload.pointer("/issue/description"))
            .or_else(|| payload.pointer("/merge_request/description"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let branch = payload
            .pointer("/merge_request/source_branch")
            .and_then(|v| v.as_str())
            .map(ToString::to_string);
        let author = payload
            .pointer("/comment/user/login")
            .or_else(|| payload.pointer("/sender/login"))
            .or_else(|| payload.pointer("/user/username"))
            .and_then(|v| v.as_str())
            .unwrap_or("user")
            .to_string();

        let prompt = format!(
            "Triggered via {} comment by @{author} on #{} ({issue_title}):\n\n## Instruction\n{}\n\n## Context\n{}\n",
            integration.forge_kind.display_name(),
            number,
            comment_body.trim(),
            if issue_body.trim().is_empty() {
                "(no description provided)"
            } else {
                issue_body.trim()
            }
        );

        let comment_target =
            extract_remote_from_payload(integration, payload).map(|remote| CommentTarget {
                remote,
                number,
                is_merge_request: is_mr,
            });

        return Some(ParsedForgeTrigger {
            kind: "comment_mention".to_string(),
            title: format!("#{number}: {issue_title}"),
            prompt,
            branch,
            comment_target,
            triggered_by: author,
        });
    }

    // 2. Issue Label trigger (Forgejo, Gitea, GitHub, GitLab)
    if (event == "issues" || event == "issue hook" || object_kind == "issue")
        && !integration.trigger_label.trim().is_empty()
    {
        let target_label = integration.trigger_label.trim().to_ascii_lowercase();
        let matched = if event == "issues" {
            let action = payload.get("action").and_then(|v| v.as_str()).unwrap_or("");
            if action != "labeled" && action != "label_updated" {
                false
            } else {
                let single_match = payload
                    .pointer("/label/name")
                    .and_then(|v| v.as_str())
                    .is_some_and(|l| l.eq_ignore_ascii_case(&target_label));
                let list_match = payload
                    .pointer("/issue/labels")
                    .and_then(|v| v.as_array())
                    .is_some_and(|arr| {
                        arr.iter().any(|l| {
                            l.get("name")
                                .and_then(|n| n.as_str())
                                .is_some_and(|n| n.eq_ignore_ascii_case(&target_label))
                        })
                    });
                single_match || (action == "label_updated" && list_match)
            }
        } else {
            let action = payload
                .pointer("/object_attributes/action")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            (action == "open" || action == "update")
                && payload
                    .get("labels")
                    .and_then(|v| v.as_array())
                    .is_some_and(|arr| {
                        arr.iter().any(|l| {
                            l.get("title")
                                .and_then(|n| n.as_str())
                                .is_some_and(|n| n.eq_ignore_ascii_case(&target_label))
                        })
                    })
        };

        if !matched {
            return None;
        }

        let number = payload
            .pointer("/issue/number")
            .or_else(|| payload.pointer("/object_attributes/iid"))
            .and_then(|v| v.as_u64())?;
        let issue_title = payload
            .pointer("/issue/title")
            .or_else(|| payload.pointer("/object_attributes/title"))
            .and_then(|v| v.as_str())
            .unwrap_or("Issue");
        let issue_body = payload
            .pointer("/issue/body")
            .or_else(|| payload.pointer("/object_attributes/description"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let author = payload
            .pointer("/sender/login")
            .or_else(|| payload.pointer("/user/username"))
            .and_then(|v| v.as_str())
            .unwrap_or("user")
            .to_string();

        let prompt = format!(
            "Resolve {} issue #{number}: {issue_title}\n\n## Issue Description\n{}\n\nImplement the fix or feature cleanly, add tests where appropriate, and verify the build passes.",
            integration.forge_kind.display_name(),
            if issue_body.trim().is_empty() {
                "(no description provided)"
            } else {
                issue_body.trim()
            }
        );

        let comment_target =
            extract_remote_from_payload(integration, payload).map(|remote| CommentTarget {
                remote,
                number,
                is_merge_request: false,
            });

        return Some(ParsedForgeTrigger {
            kind: "issue_labeled".to_string(),
            title: format!("Issue #{number}: {issue_title}"),
            prompt,
            branch: None,
            comment_target,
            triggered_by: author,
        });
    }

    // 3. CI / Workflow / Pipeline failure trigger
    if integration.trigger_on_ci_failure {
        // GitHub / Forgejo workflow_run failure
        if event == "workflow_run" {
            let action = payload.get("action").and_then(|v| v.as_str()).unwrap_or("");
            let conclusion = payload
                .pointer("/workflow_run/conclusion")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if action != "completed" || conclusion != "failure" {
                return None;
            }
            let wf_name = payload
                .pointer("/workflow_run/name")
                .and_then(|v| v.as_str())
                .unwrap_or("CI Workflow");
            let branch = payload
                .pointer("/workflow_run/head_branch")
                .and_then(|v| v.as_str())
                .map(ToString::to_string);
            let sha = payload
                .pointer("/workflow_run/head_sha")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let run_url = payload
                .pointer("/workflow_run/html_url")
                .and_then(|v| v.as_str())
                .unwrap_or("");

            let prompt = format!(
                "CI workflow '{wf_name}' failed on branch `{}` (commit `{}`).\nWorkflow run URL: {run_url}\n\nInvestigate the failure by reproducing tests/lint/build locally, fix the root cause, and verify all checks pass.",
                branch.as_deref().unwrap_or("default"),
                sha.chars().take(12).collect::<String>()
            );
            return Some(ParsedForgeTrigger {
                kind: "ci_failure".to_string(),
                title: format!("Fix CI: {wf_name}"),
                prompt,
                branch,
                comment_target: None,
                triggered_by: "ci-bot".to_string(),
            });
        }

        // GitLab Pipeline Hook failure
        if event == "pipeline hook" || object_kind == "pipeline" {
            let status = payload
                .pointer("/object_attributes/status")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if status != "failed" {
                return None;
            }
            let branch = payload
                .pointer("/object_attributes/ref")
                .and_then(|v| v.as_str())
                .map(ToString::to_string);
            let sha = payload
                .pointer("/object_attributes/sha")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let pipe_id = payload
                .pointer("/object_attributes/id")
                .and_then(|v| v.as_u64())
                .unwrap_or(0);

            let prompt = format!(
                "GitLab CI pipeline #{pipe_id} failed on branch `{}` (commit `{}`).\n\nReproduce the failing tests/lint/build locally, fix the root cause, and verify checks pass.",
                branch.as_deref().unwrap_or("default"),
                sha.chars().take(12).collect::<String>()
            );
            return Some(ParsedForgeTrigger {
                kind: "ci_failure".to_string(),
                title: format!("Fix GitLab CI #{pipe_id}"),
                prompt,
                branch,
                comment_target: None,
                triggered_by: "ci-bot".to_string(),
            });
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    #[test]
    fn parses_forgejo_github_and_gitlab_remotes() {
        let fj = parse_git_remote(
            "ssh://git@quasar.techboredom.com:2022/Burl/BurlIDE.git",
            None,
        )
        .unwrap();
        assert_eq!(fj.kind, ForgeKind::Forgejo);
        assert_eq!(fj.host, "quasar.techboredom.com");
        assert_eq!(fj.api_origin, "https://quasar.techboredom.com");
        assert_eq!(fj.owner, "Burl");
        assert_eq!(fj.repo, "BurlIDE");

        let gh = parse_git_remote("git@github.com:Techboredom/burl-ide.git", None).unwrap();
        assert_eq!(gh.kind, ForgeKind::GitHub);
        assert_eq!(gh.owner, "Techboredom");
        assert_eq!(gh.repo, "burl-ide");

        let gl =
            parse_git_remote("https://gitlab.example.com:8443/team/sub/app.git", None).unwrap();
        assert_eq!(gl.kind, ForgeKind::GitLab);
        assert_eq!(gl.api_origin, "https://gitlab.example.com:8443");
        assert_eq!(gl.owner, "team/sub");
        assert_eq!(gl.repo, "app");
        assert_eq!(gl.full_path, "team/sub/app");
    }

    #[test]
    fn verifies_forgejo_github_and_gitlab_signatures() {
        let body = br#"{"action":"created"}"#;
        let secret = "super-secret-value";
        let key = hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes());
        let tag = hmac::sign(&key, body);
        let hex: String = tag.as_ref().iter().map(|b| format!("{b:02x}")).collect();

        let mut h_fj = HeaderMap::new();
        h_fj.insert("x-forgejo-signature", HeaderValue::from_str(&hex).unwrap());
        assert!(verify_forge_signature(ForgeKind::Forgejo, &h_fj, body, secret).is_ok());

        let mut h_gh = HeaderMap::new();
        h_gh.insert(
            "x-hub-signature-256",
            HeaderValue::from_str(&format!("sha256={hex}")).unwrap(),
        );
        assert!(verify_forge_signature(ForgeKind::GitHub, &h_gh, body, secret).is_ok());

        let mut h_gl = HeaderMap::new();
        h_gl.insert("x-gitlab-token", HeaderValue::from_static(secret));
        assert!(verify_forge_signature(ForgeKind::GitLab, &h_gl, body, secret).is_ok());

        let mut h_bad = HeaderMap::new();
        h_bad.insert("x-forgejo-signature", HeaderValue::from_static("deadbeef"));
        assert!(verify_forge_signature(ForgeKind::Forgejo, &h_bad, body, secret).is_err());
    }

    #[test]
    fn parses_mention_label_and_ci_failure_triggers_and_ignores_bot_loop() {
        let now = Utc::now();
        let integ = ForgeIntegrationStored {
            id: "i1".to_string(),
            name: "Forgejo Burl".to_string(),
            forge_kind: ForgeKind::Forgejo,
            repo_path: "https://quasar.techboredom.com/Burl/BurlIDE.git".to_string(),
            api_base_url: None,
            trigger_mention: "@burl".to_string(),
            trigger_label: "burl".to_string(),
            trigger_on_ci_failure: true,
            post_comments: true,
            agent: AgentKind::Native,
            model: None,
            base_branch: None,
            enabled: true,
            allowed_authors: Vec::new(),
            require_approval: true,
            secret_enc: "enc".to_string(),
            created_at: now,
            updated_at: now,
        };

        let comment_payload = serde_json::json!({
            "action": "created",
            "issue": { "number": 42, "title": "Fix parser", "body": "Crashes on empty input" },
            "comment": { "body": "@burl please add a regression test", "user": { "login": "alice" } },
            "repository": { "html_url": "https://quasar.techboredom.com/Burl/BurlIDE" }
        });
        let trig = parse_forge_webhook_event(&integ, Some("issue_comment"), &comment_payload)
            .expect("should match @burl mention");
        assert_eq!(trig.kind, "comment_mention");
        assert_eq!(trig.comment_target.unwrap().number, 42);

        // Bot's own comment must be ignored even if it includes @burl
        let bot_payload = serde_json::json!({
            "action": "created",
            "issue": { "number": 42, "title": "Fix parser" },
            "comment": { "body": "<!-- burl-bot -->\n@burl started job" }
        });
        assert!(parse_forge_webhook_event(&integ, Some("issue_comment"), &bot_payload).is_none());

        // Label trigger
        let label_payload = serde_json::json!({
            "action": "labeled",
            "label": { "name": "burl" },
            "issue": { "number": 7, "title": "Add dark mode", "body": "Details" },
            "sender": { "login": "bob" }
        });
        let lbl = parse_forge_webhook_event(&integ, Some("issues"), &label_payload)
            .expect("should match label");
        assert_eq!(lbl.kind, "issue_labeled");

        // CI failure trigger
        let ci_payload = serde_json::json!({
            "action": "completed",
            "workflow_run": {
                "name": "CI",
                "conclusion": "failure",
                "head_branch": "feat/auth",
                "head_sha": "abcdef1234567890",
                "html_url": "https://github.com/Techboredom/burl-ide/actions/runs/1"
            }
        });
        let ci = parse_forge_webhook_event(&integ, Some("workflow_run"), &ci_payload)
            .expect("should match CI failure");
        assert_eq!(ci.kind, "ci_failure");
        assert_eq!(ci.branch.as_deref(), Some("feat/auth"));
    }
}
