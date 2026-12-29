use anyhow::{anyhow, bail, Context, Result};
use burl_core::{
    AgentKind, CreateJobRequest, EventPayload, Job, JobEvent, JobStatus, NoticeLevel, OutputStream,
};
use chrono::Utc;
use clap::Args;
use futures_util::{SinkExt, StreamExt};
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE};
use serde::{Deserialize, Serialize};
use std::io::{self, IsTerminal, Read, Write};
use std::path::PathBuf;
use std::time::Duration;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use uuid::Uuid;

#[derive(Args, Clone, Debug)]
pub struct ClientArgs {
    /// Base URL of the Burl server
    #[arg(long, env = "BURL_URL", default_value = "http://127.0.0.1:3080")]
    pub url: String,

    /// Bearer token for authenticating with the Burl server
    #[arg(long, env = "BURL_TOKEN")]
    pub token: Option<String>,

    /// Emit machine-readable JSON output
    #[arg(long, default_value_t = false)]
    pub json: bool,

    /// Optional PEM CA certificate file for verifying the Burl server's TLS certificate
    #[arg(long, env = "BURL_CA_CERT")]
    pub ca_cert: Option<PathBuf>,

    /// Skip TLS certificate verification (for self-signed LAN/dev certificates)
    #[arg(short = 'k', long = "insecure", env = "BURL_TLS_INSECURE", default_value_t = false)]
    pub insecure: bool,
}

#[derive(Args, Clone, Debug)]
pub struct RunArgs {
    #[command(flatten)]
    pub client: ClientArgs,

    /// Task prompt (or shell script for `custom-shell`). Pass `-` to read from stdin.
    pub prompt: Option<String>,

    /// Agent runtime (`claude-code`, `opencode`, `pi`, `antigravity`, `acp`, `native`, `custom-shell`, `plugin`)
    #[arg(short, long, default_value = "native")]
    pub agent: AgentKind,

    /// Declarative runtime plugin ID (e.g. `codex`, `gemini-cli`, `aider`); sets `--agent plugin` automatically
    #[arg(long)]
    pub plugin: Option<String>,

    /// Optional human-readable job title
    #[arg(short, long)]
    pub title: Option<String>,

    /// Repository path or remote git URL (defaults to server default repo)
    #[arg(short, long)]
    pub repo: Option<String>,

    /// Optional Project UUID to group this job under (inherits project files & default branch)
    #[arg(long)]
    pub project: Option<Uuid>,

    /// Optional Project Task UUID to link this job to
    #[arg(long)]
    pub task: Option<Uuid>,

    /// Base git branch/ref to branch the worktree from
    #[arg(short, long)]
    pub branch: Option<String>,

    /// Optional model override (e.g. `ollama/qwen2.5-coder:32b`)
    #[arg(short, long)]
    pub model: Option<String>,

    /// Binary path override (or shell command override for `custom-shell`)
    #[arg(short, long)]
    pub command: Option<String>,

    /// Gate mutating file edits & shell commands behind human approval
    #[arg(long, default_value_t = false)]
    pub require_approval: bool,

    /// Optional maximum turns guardrail
    #[arg(long)]
    pub max_turns: Option<u32>,

    /// Optional maximum estimated USD cost guardrail
    #[arg(long)]
    pub max_cost_usd: Option<f64>,

    /// Optional per-turn thinking / reasoning token budget (for reasoning models & vLLM)
    #[arg(long)]
    pub thinking_token_budget: Option<u32>,

    /// Optional orchestrator model for Native Orchestrator-Worker mode (e.g. `anthropic/claude-opus-4`, or `off` to disable server default)
    #[arg(long)]
    pub orchestrator_model: Option<String>,

    /// Optional per-turn thinking token budget for the orchestrator model
    #[arg(long)]
    pub orchestrator_thinking_token_budget: Option<u32>,

    /// Optional custom system prompt for the Native Rust Agent
    #[arg(long)]
    pub system_prompt: Option<String>,

    /// Replace the built-in default system prompt instead of appending `--system-prompt`
    #[arg(long, default_value_t = false)]
    pub system_prompt_replace: bool,

    /// Optional runner node tag requirements (repeatable or comma-separated, e.g. `--tag gpu --tag linux` or `--tag node:gpu-01`)
    #[arg(long = "tag", value_delimiter = ',')]
    pub tags: Vec<String>,

    /// Optional target execution queue (e.g. `default`, `gpu`, `batch`)
    #[arg(short = 'q', long)]
    pub queue: Option<String>,

    /// Enable Auto-Create Jobs (allows agent to spawn child jobs & auto-launch follow-ups on completion)
    #[arg(long, default_value_t = false, conflicts_with = "no_auto_spawn")]
    pub auto_spawn: bool,

    /// Explicitly disable Auto-Create Jobs even if enabled by default in server Settings
    #[arg(long, default_value_t = false, conflicts_with = "auto_spawn")]
    pub no_auto_spawn: bool,

    /// Optional maximum recursion depth when Auto-Create Jobs is enabled
    #[arg(long)]
    pub auto_spawn_max_depth: Option<u32>,

    /// Optional maximum child jobs per parent when Auto-Create Jobs is enabled
    #[arg(long)]
    pub auto_spawn_max_children: Option<u32>,

    /// Stream live logs until the job reaches a terminal state
    #[arg(short, long, default_value_t = false)]
    pub follow: bool,

    /// When following (`-f`), suppress structured metadata banners and print only output/messages
    #[arg(long, default_value_t = false)]
    pub raw: bool,
}

#[derive(Args, Clone, Debug)]
pub struct LsArgs {
    #[command(flatten)]
    pub client: ClientArgs,

    /// Filter by status (`active`, `queued`, `running`, `paused`, `succeeded`, `failed`, `cancelled`)
    #[arg(short, long)]
    pub status: Option<String>,

    /// Maximum number of jobs to display
    #[arg(short = 'n', long)]
    pub limit: Option<usize>,
}

#[derive(Args, Clone, Debug)]
pub struct LogsArgs {
    #[command(flatten)]
    pub client: ClientArgs,

    /// Job UUID or unique short UUID prefix
    pub job_id: String,

    /// Stream live events over WebSocket until job completion
    #[arg(short, long, default_value_t = false)]
    pub follow: bool,

    /// Start reading after this event sequence number
    #[arg(long, default_value_t = 0)]
    pub after_seq: u64,

    /// Maximum number of historical events to fetch when not following
    #[arg(short = 'n', long, default_value_t = 500)]
    pub limit: usize,

    /// Print only raw stdout/stderr and assistant text (omit status/tool/usage banners)
    #[arg(long, default_value_t = false)]
    pub raw: bool,
}

#[derive(Args, Clone, Debug)]
pub struct CancelArgs {
    #[command(flatten)]
    pub client: ClientArgs,

    /// Job UUID or unique short UUID prefix
    pub job_id: String,
}

#[derive(Args, Clone, Debug)]
pub struct AttachArgs {
    #[command(flatten)]
    pub client: ClientArgs,

    /// Job UUID or unique short UUID prefix
    pub job_id: String,
}

#[derive(Args, Clone, Debug)]
pub struct ContainerRunArgs {
    /// Toolchain preset ('rust', 'python', 'gcc', 'node', 'go') or full OCI container image reference
    #[arg(short, long)]
    pub image: String,

    /// Optional workspace-relative working directory (e.g. 'crates/app')
    #[arg(short, long)]
    pub workdir: Option<String>,

    /// Timeout in seconds (default 600, max 1800)
    #[arg(long, default_value_t = 600)]
    pub timeout: u64,

    /// Optional CPU limit override (e.g. '4')
    #[arg(long)]
    pub cpu: Option<String>,

    /// Optional memory limit override (e.g. '4Gi')
    #[arg(long)]
    pub memory: Option<String>,

    /// Control-plane base URL (auto-populated inside Burl agent Pods via BURL_CONTROL_PLANE_URL)
    #[arg(long, env = "BURL_CONTROL_PLANE_URL")]
    pub control_plane_url: String,

    /// Parent Job UUID (auto-populated inside Burl agent Pods via BURL_JOB_ID)
    #[arg(long, env = "BURL_JOB_ID")]
    pub job_id: Uuid,

    /// Scoped job exec token (auto-populated inside Burl agent Pods via BURL_JOB_EXEC_TOKEN)
    #[arg(long, env = "BURL_JOB_EXEC_TOKEN")]
    pub exec_token: String,

    /// Emit JSON response instead of raw output
    #[arg(long, default_value_t = false)]
    pub json: bool,

    /// Optional PEM CA certificate file for verifying the control-plane TLS certificate
    #[arg(long, env = "BURL_CA_CERT")]
    pub ca_cert: Option<PathBuf>,

    /// Skip TLS certificate verification when connecting to a self-signed control plane
    #[arg(short = 'k', long = "insecure", env = "BURL_TLS_INSECURE", default_value_t = false)]
    pub insecure: bool,

    /// Shell command to execute inside the ephemeral container (pass after `--`)
    #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true)]
    pub command: Vec<String>,
}

#[derive(Args, Clone, Debug)]
pub struct SpawnJobArgs {
    /// Short, descriptive title for the spawned child job
    #[arg(short, long)]
    pub title: Option<String>,

    /// Self-contained prompt / instructions for the child job
    #[arg(short, long)]
    pub prompt: String,

    /// Optional agent runtime override (defaults to parent job's agent)
    #[arg(short, long)]
    pub agent: Option<AgentKind>,

    /// Optional model override (defaults to parent job's model)
    #[arg(short, long)]
    pub model: Option<String>,

    /// Optional base git branch for the child job
    #[arg(short, long)]
    pub branch: Option<String>,

    /// Optional priority (`low`, `medium`, `high`, `urgent`) when linked to a Project task
    #[arg(long)]
    pub priority: Option<String>,

    /// Do not create a Project Task for this spawned job even when parent belongs to a Project
    #[arg(long, default_value_t = false)]
    pub no_task: bool,

    /// Control-plane base URL (auto-populated inside Burl jobs via BURL_CONTROL_PLANE_URL)
    #[arg(long, env = "BURL_CONTROL_PLANE_URL")]
    pub control_plane_url: String,

    /// Parent Job UUID (auto-populated inside Burl jobs via BURL_JOB_ID)
    #[arg(long, env = "BURL_JOB_ID")]
    pub job_id: Uuid,

    /// Scoped job spawn token (auto-populated inside Burl jobs via BURL_JOB_SPAWN_TOKEN)
    #[arg(long, env = "BURL_JOB_SPAWN_TOKEN")]
    pub spawn_token: String,

    /// Emit machine-readable JSON output
    #[arg(long, default_value_t = false)]
    pub json: bool,

    /// Optional PEM CA certificate file for verifying the control-plane TLS certificate
    #[arg(long, env = "BURL_CA_CERT")]
    pub ca_cert: Option<PathBuf>,

    /// Skip TLS certificate verification when connecting to a self-signed control plane
    #[arg(short = 'k', long = "insecure", env = "BURL_TLS_INSECURE", default_value_t = false)]
    pub insecure: bool,
}

#[derive(Args, Clone, Debug)]
pub struct SlurmArgs {
    /// Control-plane base URL (auto-populated inside Burl jobs via BURL_CONTROL_PLANE_URL)
    #[arg(long, env = "BURL_CONTROL_PLANE_URL")]
    pub control_plane_url: String,

    /// Parent Job UUID (auto-populated inside Burl jobs via BURL_JOB_ID)
    #[arg(long, env = "BURL_JOB_ID")]
    pub job_id: Uuid,

    /// Scoped job SLURM token (auto-populated inside Burl jobs via BURL_JOB_SLURM_TOKEN)
    #[arg(long, env = "BURL_JOB_SLURM_TOKEN")]
    pub slurm_token: String,

    /// Emit machine-readable JSON output
    #[arg(long, default_value_t = false)]
    pub json: bool,

    /// Optional PEM CA certificate file for verifying the control-plane TLS certificate
    #[arg(long, env = "BURL_CA_CERT")]
    pub ca_cert: Option<PathBuf>,

    /// Skip TLS certificate verification when connecting to a self-signed control plane
    #[arg(short = 'k', long = "insecure", env = "BURL_TLS_INSECURE", default_value_t = false)]
    pub insecure: bool,

    #[command(subcommand)]
    pub action: SlurmAction,
}

#[derive(Args, Clone, Debug)]
pub struct SlurmSubmitArgs {
    /// Optional SLURM job name
    #[arg(long)]
    pub name: Option<String>,
    /// Optional workspace-relative subdirectory
    #[arg(short, long)]
    pub workdir: Option<String>,
    /// Optional SLURM partition override
    #[arg(short, long)]
    pub partition: Option<String>,
    /// Optional SLURM account override
    #[arg(long)]
    pub account: Option<String>,
    /// Optional SLURM QoS override
    #[arg(long)]
    pub qos: Option<String>,
    /// Optional wall-clock limit (e.g. `00:30:00`)
    #[arg(long)]
    pub time: Option<String>,
    /// Optional memory allocation (e.g. `16G`)
    #[arg(long)]
    pub mem: Option<String>,
    /// Optional CPUs per task
    #[arg(long)]
    pub cpus: Option<u32>,
    /// Optional node count
    #[arg(long)]
    pub nodes: Option<u32>,
    /// Optional GPU allocation (e.g. `1` or `a100:2`)
    #[arg(long)]
    pub gpus: Option<String>,
    /// Optional generic resources (e.g. `gpu:a100:1`)
    #[arg(long)]
    pub gres: Option<String>,
    /// Optional Apptainer/Singularity image
    #[arg(long)]
    pub image: Option<String>,
    /// Seconds to wait inline for completion before returning (0 = async, max 300)
    #[arg(long, default_value_t = 0)]
    pub wait: u64,
    /// Shell command to execute on the SLURM compute node (pass after `--`)
    #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true)]
    pub command: Vec<String>,
}

#[derive(clap::Subcommand, Clone, Debug)]
pub enum SlurmAction {
    /// Submit a test/build/benchmark command to the SLURM cluster
    Submit(Box<SlurmSubmitArgs>),
    /// Check status of a submitted SLURM job (optionally waiting up to `--wait` seconds)
    Status {
        slurm_job_id: String,
        #[arg(long, default_value_t = 0)]
        wait: u64,
    },
    /// Fetch stdout/stderr logs for a submitted SLURM job
    Logs {
        slurm_job_id: String,
        #[arg(short = 'n', long, default_value_t = 200)]
        tail: usize,
    },
    /// Cancel a submitted SLURM job
    Cancel { slurm_job_id: String },
    /// List SLURM jobs submitted by this Burl job
    List,
}

#[derive(Debug, Deserialize)]
struct JobsEnvelope {
    jobs: Vec<Job>,
}

#[derive(Debug, Deserialize)]
struct JobEnvelope {
    job: Job,
}

#[derive(Debug, Deserialize)]
struct EventsEnvelope {
    events: Vec<JobEvent>,
}

#[derive(Debug, Deserialize)]
struct ApiErrorBody {
    error: String,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum JobStreamFrame {
    Event { event: JobEvent },
    ReplayComplete { last_seq: u64 },
}

#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum TerminalClientFrame {
    Input { data: String },
    Resize { cols: u16, rows: u16 },
}

#[derive(Debug, Deserialize)]
struct TerminalServerFrame {
    #[serde(rename = "type")]
    kind: String,
    data: Option<String>,
}

struct BurlClient {
    base_url: String,
    token: Option<String>,
    http: reqwest::Client,
    tls: crate::tls::ClientTlsOptions,
}

impl BurlClient {
    fn new(args: &ClientArgs) -> Result<Self> {
        let base_url = normalize_base_url(&args.url)?;
        let token = args
            .token
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(ToString::to_string);
        if token.is_some() && is_insecure_non_loopback_http(&base_url) {
            eprintln!(
                "Warning: sending bearer token over unencrypted HTTP to non-loopback host '{}'; use https:// in production.",
                base_url
            );
        }
        let tls = crate::tls::ClientTlsOptions::new(args.ca_cert.clone(), args.insecure);
        let http = crate::tls::configure_reqwest_tls(
            reqwest::Client::builder().timeout(Duration::from_secs(30)),
            &tls,
        )?
        .build()
        .context("failed to build HTTP client")?;
        Ok(Self {
            base_url,
            token,
            http,
            tls,
        })
    }

    fn apply_auth(&self, req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match self.token.as_deref() {
            Some(tok) => req.header(AUTHORIZATION, format!("Bearer {tok}")),
            None => req,
        }
    }

    async fn parse_response<T: serde::de::DeserializeOwned>(resp: reqwest::Response) -> Result<T> {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            if let Ok(err) = serde_json::from_str::<ApiErrorBody>(&body) {
                bail!("server error ({}): {}", status.as_u16(), err.error);
            }
            let detail = body.trim();
            if detail.is_empty() {
                bail!("server returned HTTP {}", status.as_u16());
            }
            bail!("server error ({}): {}", status.as_u16(), detail);
        }
        serde_json::from_str::<T>(&body)
            .with_context(|| format!("failed to parse JSON response: {body}"))
    }

    async fn request_json<T: serde::de::DeserializeOwned>(
        &self,
        req: reqwest::RequestBuilder,
    ) -> Result<T> {
        let resp = self
            .apply_auth(req)
            .send()
            .await
            .with_context(|| format!("failed to reach Burl server at {}", self.base_url))?;
        Self::parse_response(resp).await
    }

    async fn list_jobs(&self) -> Result<Vec<Job>> {
        let env: JobsEnvelope = self
            .request_json(self.http.get(format!("{}/api/v1/jobs", self.base_url)))
            .await?;
        Ok(env.jobs)
    }

    async fn get_job(&self, id: Uuid) -> Result<Job> {
        let env: JobEnvelope = self
            .request_json(self.http.get(format!("{}/api/v1/jobs/{id}", self.base_url)))
            .await?;
        Ok(env.job)
    }

    async fn create_job(&self, req: &CreateJobRequest) -> Result<Job> {
        let env: JobEnvelope = self
            .request_json(
                self.http
                    .post(format!("{}/api/v1/jobs", self.base_url))
                    .header(CONTENT_TYPE, "application/json")
                    .json(req),
            )
            .await?;
        Ok(env.job)
    }

    async fn cancel_job(&self, id: Uuid) -> Result<Job> {
        let env: JobEnvelope = self
            .request_json(
                self.http
                    .post(format!("{}/api/v1/jobs/{id}/cancel", self.base_url)),
            )
            .await?;
        Ok(env.job)
    }

    async fn list_events(&self, id: Uuid, after_seq: u64, limit: usize) -> Result<Vec<JobEvent>> {
        let env: EventsEnvelope = self
            .request_json(self.http.get(format!(
                "{}/api/v1/jobs/{id}/events?after_seq={after_seq}&limit={limit}",
                self.base_url
            )))
            .await?;
        Ok(env.events)
    }

    async fn resolve_job_id(&self, raw: &str) -> Result<Uuid> {
        let trimmed = raw.trim();
        if let Ok(uuid) = Uuid::parse_str(trimmed) {
            return Ok(uuid);
        }
        let jobs = self.list_jobs().await?;
        resolve_job_id_from_list(trimmed, &jobs)
    }

    fn ws_request(
        &self,
        path: &str,
        query: &[(&str, String)],
    ) -> Result<tokio_tungstenite::tungstenite::http::Request<()>> {
        let ws_url = build_ws_url(&self.base_url, path, query)?;
        let mut req = ws_url
            .as_str()
            .into_client_request()
            .with_context(|| format!("invalid WebSocket URL: {ws_url}"))?;
        if let Some(tok) = self.token.as_deref() {
            let val = HeaderValue::from_str(&format!("Bearer {tok}"))
                .context("invalid characters in BURL_TOKEN")?;
            req.headers_mut().insert(AUTHORIZATION, val);
        }
        Ok(req)
    }
}

pub fn normalize_base_url(raw: &str) -> Result<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        bail!("--url (BURL_URL) cannot be empty");
    }
    if !(trimmed.starts_with("http://") || trimmed.starts_with("https://")) {
        bail!("--url must start with http:// or https:// (got '{trimmed}')");
    }
    Ok(trimmed.to_string())
}

pub fn build_ws_url(base_url: &str, path: &str, query: &[(&str, String)]) -> Result<String> {
    let trimmed = base_url.trim().trim_end_matches('/');
    let ws_base = if let Some(rest) = trimmed.strip_prefix("https://") {
        format!("wss://{rest}")
    } else if let Some(rest) = trimmed.strip_prefix("http://") {
        format!("ws://{rest}")
    } else if trimmed.starts_with("ws://") || trimmed.starts_with("wss://") {
        trimmed.to_string()
    } else {
        bail!("unsupported URL scheme: {base_url} (expected http://, https://, ws://, or wss://)");
    };
    let clean_path = if path.starts_with('/') {
        path.to_string()
    } else {
        format!("/{path}")
    };
    if query.is_empty() {
        Ok(format!("{ws_base}{clean_path}"))
    } else {
        let qs = query
            .iter()
            .map(|(k, v)| {
                format!(
                    "{}={}",
                    burl_core::percent_encode_component(k),
                    burl_core::percent_encode_component(v)
                )
            })
            .collect::<Vec<_>>()
            .join("&");
        Ok(format!("{ws_base}{clean_path}?{qs}"))
    }
}

fn is_insecure_non_loopback_http(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("http://") else {
        return false;
    };
    let authority = rest.split('/').next().unwrap_or("");
    let host_only = authority
        .rsplit_once('@')
        .map(|(_, h)| h)
        .unwrap_or(authority);
    let host = if let Some(inner) = host_only.strip_prefix('[') {
        inner.split(']').next().unwrap_or("")
    } else {
        host_only.split(':').next().unwrap_or("")
    };
    !matches!(
        host.to_ascii_lowercase().as_str(),
        "localhost" | "127.0.0.1" | "::1" | "0.0.0.0"
    )
}

/// Strips non-SGR ANSI/OSC/C1 terminal control sequences from untrusted remote text
/// while preserving safe SGR color codes (`ESC [ ... m`) and standard whitespace.
fn sanitize_terminal_text(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b == 0x1b {
            if i + 1 >= bytes.len() {
                break;
            }
            match bytes[i + 1] {
                b'[' => {
                    // CSI sequence: allow only SGR (final byte 'm' and params in 0-9;:)
                    let start = i;
                    i += 2;
                    let params_start = i;
                    while i < bytes.len() && (0x20..=0x3f).contains(&bytes[i]) {
                        i += 1;
                    }
                    if i < bytes.len() {
                        let final_b = bytes[i];
                        let params = &bytes[params_start..i];
                        i += 1;
                        if final_b == b'm'
                            && params.iter().all(|c| c.is_ascii_digit() || *c == b';' || *c == b':')
                        {
                            out.push_str(&input[start..i]);
                        }
                    }
                }
                b']' | b'P' | b'^' | b'_' => {
                    // OSC / DCS / PM / APC: skip until BEL (0x07) or ST (ESC \)
                    i += 2;
                    while i < bytes.len() {
                        if bytes[i] == 0x07 {
                            i += 1;
                            break;
                        }
                        if bytes[i] == 0x1b && i + 1 < bytes.len() && bytes[i + 1] == b'\\' {
                            i += 2;
                            break;
                        }
                        i += 1;
                    }
                }
                _ => {
                    i += 2;
                }
            }
            continue;
        }
        // Decode valid UTF-8 char at i
        let ch = input[i..].chars().next().unwrap();
        let ch_len = ch.len_utf8();
        if ch == '\n' || ch == '\r' || ch == '\t' || (!ch.is_control()) {
            out.push(ch);
        }
        i += ch_len;
    }
    out
}

pub fn resolve_job_id_from_list(input: &str, jobs: &[Job]) -> Result<Uuid> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        bail!("job ID cannot be empty");
    }
    if let Ok(uuid) = Uuid::parse_str(trimmed) {
        return Ok(uuid);
    }
    let needle = trimmed.to_ascii_lowercase();
    let matches: Vec<&Job> = jobs
        .iter()
        .filter(|j| j.id.to_string().starts_with(&needle))
        .collect();
    match matches.len() {
        0 => bail!("no job found matching '{trimmed}'"),
        1 => Ok(matches[0].id),
        n => {
            let candidates = matches
                .iter()
                .take(5)
                .map(|j| format!("{} ({})", short_id(j.id), j.title))
                .collect::<Vec<_>>()
                .join(", ");
            bail!("ambiguous job ID prefix '{trimmed}' matches {n} jobs: {candidates}");
        }
    }
}

fn short_id(id: Uuid) -> String {
    id.to_string().chars().take(8).collect()
}

fn format_duration(job: &Job) -> String {
    let start = job.started_at.unwrap_or(job.created_at);
    let end = job.finished_at.unwrap_or_else(Utc::now);
    let secs = (end - start).num_seconds().max(0);
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        format!("{}m{}s", secs / 60, secs % 60)
    } else {
        format!("{}h{}m", secs / 3600, (secs % 3600) / 60)
    }
}

fn format_tokens(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{:.1}k", n as f64 / 1_000.0)
    } else {
        n.to_string()
    }
}

fn truncate_str(s: &str, max_chars: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= max_chars {
        s.to_string()
    } else if max_chars > 1 {
        let mut out: String = chars[..max_chars - 1].iter().collect();
        out.push('…');
        out
    } else {
        "…".to_string()
    }
}

pub async fn cmd_run(args: RunArgs) -> Result<()> {
    let client = BurlClient::new(&args.client)?;

    let prompt = match args.prompt.as_deref() {
        Some("-") => {
            let mut buf = String::new();
            io::stdin()
                .read_to_string(&mut buf)
                .context("failed to read prompt from stdin")?;
            buf
        }
        Some(p) => p.to_string(),
        None => {
            if args.command.is_some() {
                String::new()
            } else if !io::stdin().is_terminal() {
                let mut buf = String::new();
                io::stdin()
                    .read_to_string(&mut buf)
                    .context("failed to read prompt from stdin")?;
                buf
            } else {
                bail!(
                    "prompt is required (pass a prompt argument, `--command`, or pipe via stdin)"
                );
            }
        }
    };

    if prompt.trim().is_empty()
        && args
            .command
            .as_deref()
            .map(str::trim)
            .unwrap_or("")
            .is_empty()
    {
        bail!("prompt or --command cannot be empty");
    }

    let runtime_plugin_id = args
        .plugin
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let agent = if runtime_plugin_id.is_some() {
        AgentKind::Plugin
    } else {
        args.agent
    };

    let req = CreateJobRequest {
        title: args.title,
        prompt,
        agent,
        runtime_plugin_id,
        repo_path: args.repo,
        base_branch: args.branch,
        command_override: args.command,
        model: args.model,
        require_approval: args.require_approval,
        max_turns: args.max_turns,
        max_cost_usd: args.max_cost_usd,
        thinking_token_budget: args.thinking_token_budget,
        orchestrator_model: args.orchestrator_model,
        orchestrator_thinking_token_budget: args.orchestrator_thinking_token_budget,
        system_prompt: args.system_prompt,
        system_prompt_replace: args.system_prompt_replace,
        visibility: None,
        project_id: args.project,
        task_id: args.task,
        runner_tags: args.tags,
        queue: args.queue,
        auto_spawn_jobs: if args.auto_spawn {
            Some(true)
        } else if args.no_auto_spawn {
            Some(false)
        } else {
            None
        },
        auto_spawn_max_depth: args.auto_spawn_max_depth,
        auto_spawn_max_children: args.auto_spawn_max_children,
    };

    let job = client.create_job(&req).await?;

    if args.client.json && !args.follow {
        println!("{}", serde_json::to_string_pretty(&job)?);
        return Ok(());
    }

    if !args.client.json {
        eprintln!(
            "Launched job {} ({}) — {} [{}]",
            short_id(job.id),
            job.id,
            job.title,
            job.agent
        );
    }

    if args.follow {
        let final_status = stream_job_logs(&client, job.id, 0, args.raw, args.client.json).await?;
        if matches!(final_status, Some(JobStatus::Failed | JobStatus::Cancelled)) {
            std::process::exit(1);
        }
    }

    Ok(())
}

pub async fn cmd_ls(args: LsArgs) -> Result<()> {
    let client = BurlClient::new(&args.client)?;
    let mut jobs = client.list_jobs().await?;

    if let Some(filter) = args
        .status
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let lower = filter.to_ascii_lowercase();
        if lower == "active" {
            jobs.retain(|j| j.status.is_active());
        } else if lower == "terminal" || lower == "done" {
            jobs.retain(|j| j.status.is_terminal());
        } else {
            let parsed: JobStatus = lower
                .parse()
                .map_err(|_| anyhow!("invalid status filter '{filter}'"))?;
            jobs.retain(|j| j.status == parsed);
        }
    }

    if let Some(limit) = args.limit {
        jobs.truncate(limit);
    }

    if args.client.json {
        println!("{}", serde_json::to_string_pretty(&jobs)?);
        return Ok(());
    }

    if jobs.is_empty() {
        println!("No jobs found.");
        return Ok(());
    }

    println!("ID         STATUS             AGENT         DUR      USAGE          TITLE");
    for job in jobs {
        let total_tok = job.input_tokens + job.output_tokens;
        let usage = if total_tok > 0 {
            match job.estimated_cost_usd {
                Some(c) if c > 0.0 => format!("{} / ${:.3}", format_tokens(total_tok), c),
                _ => format!("{} tok", format_tokens(total_tok)),
            }
        } else {
            "-".to_string()
        };
        println!(
            "{:<10} {:<18} {:<13} {:<8} {:<14} {}",
            short_id(job.id),
            job.status.as_str(),
            job.agent.as_str(),
            format_duration(&job),
            usage,
            truncate_str(&job.title, 48),
        );
    }

    Ok(())
}

pub async fn cmd_cancel(args: CancelArgs) -> Result<()> {
    let client = BurlClient::new(&args.client)?;
    let job_id = client.resolve_job_id(&args.job_id).await?;
    let job = client.cancel_job(job_id).await?;

    if args.client.json {
        println!("{}", serde_json::to_string_pretty(&job)?);
    } else {
        println!(
            "Cancelled job {} ({}) — status: {}",
            short_id(job.id),
            job.title,
            job.status
        );
    }
    Ok(())
}

struct LogPrinter {
    raw_only: bool,
    json_mode: bool,
    in_delta_stream: bool,
    last_delta_text: String,
}

impl LogPrinter {
    fn new(raw_only: bool, json_mode: bool) -> Self {
        Self {
            raw_only,
            json_mode,
            in_delta_stream: false,
            last_delta_text: String::new(),
        }
    }

    fn flush_delta_newline(&mut self) {
        if self.in_delta_stream {
            println!();
            let _ = io::stdout().flush();
            self.in_delta_stream = false;
        }
    }

    fn print_event(&mut self, ev: &JobEvent) {
        if self.json_mode {
            if let Ok(line) = serde_json::to_string(ev) {
                println!("{line}");
            }
            return;
        }

        if let EventPayload::AgentMessageDelta { delta, .. } = &ev.payload {
            if !self.in_delta_stream {
                self.in_delta_stream = true;
                self.last_delta_text.clear();
            }
            let safe_delta = sanitize_terminal_text(delta);
            self.last_delta_text.push_str(&safe_delta);
            print!("{safe_delta}");
            let _ = io::stdout().flush();
            return;
        }

        // Deduplicate finalized agent message if it exactly repeats the delta stream we just printed
        if let EventPayload::AgentMessage { role, text } = &ev.payload {
            if role != "user" && !self.last_delta_text.is_empty() {
                let norm_delta = self.last_delta_text.trim();
                let norm_final = text.trim();
                if !norm_delta.is_empty()
                    && (norm_final == norm_delta || norm_final.starts_with(norm_delta))
                {
                    if let Some(remainder) = norm_final.strip_prefix(norm_delta) {
                        if !remainder.is_empty() {
                            print!("{}", sanitize_terminal_text(remainder));
                        }
                    }
                    self.flush_delta_newline();
                    self.last_delta_text.clear();
                    return;
                }
            }
        }

        if !matches!(ev.payload, EventPayload::UsageUpdated { .. }) {
            self.flush_delta_newline();
            self.last_delta_text.clear();
        } else {
            self.flush_delta_newline();
        }

        if let Some(line) = format_event_line(ev, self.raw_only) {
            let safe_line = sanitize_terminal_text(&line);
            if matches!(
                ev.payload,
                EventPayload::RawOutput {
                    stream: OutputStream::Stderr,
                    ..
                }
            ) {
                eprintln!("{safe_line}");
            } else {
                println!("{safe_line}");
            }
        }
    }

    fn finish(&mut self) {
        self.flush_delta_newline();
    }
}

pub fn format_event_line(ev: &JobEvent, raw_only: bool) -> Option<String> {
    match &ev.payload {
        EventPayload::RawOutput { text, .. } => Some(text.clone()),
        EventPayload::AgentMessage { role, text } => {
            if raw_only {
                Some(text.clone())
            } else {
                Some(format!("[{role}] {text}"))
            }
        }
        EventPayload::AgentMessageDelta { delta, .. } => Some(delta.clone()),
        EventPayload::StatusChanged { to, message, .. } => {
            if raw_only {
                return None;
            }
            match message {
                Some(m) if !m.trim().is_empty() => Some(format!("[status:{to}] {m}")),
                _ => Some(format!("[status:{to}]")),
            }
        }
        EventPayload::Thinking { text } => {
            if raw_only {
                None
            } else {
                let first = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
                Some(format!("[thinking] {}", truncate_str(first.trim(), 100)))
            }
        }
        EventPayload::PlanUpdated { entries } => {
            if raw_only {
                None
            } else {
                Some(format!("[plan] {} step(s)", entries.len()))
            }
        }
        EventPayload::ToolCallStarted { tool, input, .. } => {
            if raw_only {
                None
            } else {
                let summary = serde_json::to_string(input).unwrap_or_default();
                Some(format!(
                    "[tool:start] {tool} {}",
                    truncate_str(&summary, 100)
                ))
            }
        }
        EventPayload::ToolCallFinished {
            tool,
            is_error,
            output,
            ..
        } => {
            if raw_only {
                None
            } else {
                let name = tool.as_deref().unwrap_or("tool");
                let state = if *is_error { "error" } else { "ok" };
                let preview = output
                    .as_deref()
                    .and_then(|o| o.lines().find(|l| !l.trim().is_empty()))
                    .map(|l| format!(" — {}", truncate_str(l.trim(), 90)))
                    .unwrap_or_default();
                Some(format!("[tool:{state}] {name}{preview}"))
            }
        }
        EventPayload::ApprovalRequested {
            request_id,
            tool,
            title,
            ..
        } => {
            if raw_only {
                None
            } else {
                Some(format!(
                    "[approval:requested] {title} ({tool}, request_id={request_id})"
                ))
            }
        }
        EventPayload::ApprovalResolved { approved, note, .. } => {
            if raw_only {
                None
            } else {
                let verb = if *approved { "approved" } else { "denied" };
                match note {
                    Some(n) if !n.trim().is_empty() => Some(format!("[approval:{verb}] {n}")),
                    _ => Some(format!("[approval:{verb}]")),
                }
            }
        }
        EventPayload::SteeringInjected { message, .. } => {
            if raw_only {
                None
            } else {
                Some(format!("[steering] {message}"))
            }
        }
        EventPayload::UsageUpdated {
            turn,
            input_tokens,
            output_tokens,
            estimated_cost_usd,
            ..
        } => {
            if raw_only {
                None
            } else {
                let cost = estimated_cost_usd
                    .map(|c| format!(" · ${c:.4}"))
                    .unwrap_or_default();
                Some(format!(
                    "[usage] turn {turn} · in {} / out {}{}",
                    format_tokens(*input_tokens),
                    format_tokens(*output_tokens),
                    cost
                ))
            }
        }
        EventPayload::SystemNotice { level, message } => {
            if raw_only {
                None
            } else {
                let lvl = match level {
                    NoticeLevel::Info => "info",
                    NoticeLevel::Warn => "warn",
                    NoticeLevel::Error => "error",
                };
                Some(format!("[notice:{lvl}] {message}"))
            }
        }
    }
}

pub async fn cmd_logs(args: LogsArgs) -> Result<()> {
    let client = BurlClient::new(&args.client)?;
    let job_id = client.resolve_job_id(&args.job_id).await?;

    if !args.follow {
        let events = client
            .list_events(job_id, args.after_seq, args.limit)
            .await?;
        let mut printer = LogPrinter::new(args.raw, args.client.json);
        for ev in &events {
            printer.print_event(ev);
        }
        printer.finish();
        return Ok(());
    }

    let final_status =
        stream_job_logs(&client, job_id, args.after_seq, args.raw, args.client.json).await?;
    if matches!(final_status, Some(JobStatus::Failed | JobStatus::Cancelled)) {
        std::process::exit(1);
    }
    Ok(())
}

async fn stream_job_logs(
    client: &BurlClient,
    job_id: Uuid,
    initial_after_seq: u64,
    raw_only: bool,
    json_mode: bool,
) -> Result<Option<JobStatus>> {
    let mut last_seq = initial_after_seq;
    let mut printer = LogPrinter::new(raw_only, json_mode);
    let mut terminal_status: Option<JobStatus> = None;
    let mut reconnect_attempts = 0u32;

    loop {
        let req = client.ws_request(
            &format!("/api/v1/jobs/{job_id}/stream"),
            &[("after_seq", last_seq.to_string())],
        )?;

        let ws_conn = tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                printer.finish();
                return Ok(terminal_status);
            }
            res = crate::tls::connect_ws_async(req, &client.tls) => res,
        };

        let (mut ws, _) = match ws_conn {
            Ok(pair) => {
                reconnect_attempts = 0;
                pair
            }
            Err(e) => {
                reconnect_attempts += 1;
                if reconnect_attempts > 5 {
                    printer.finish();
                    return Err(anyhow!("failed to connect to job stream: {e}"));
                }
                let backoff = Duration::from_millis(500 * u64::from(reconnect_attempts));
                tokio::time::sleep(backoff).await;
                continue;
            }
        };

        let mut replayed = false;
        let mut disconnect_reason: Option<String> = None;

        loop {
            let next_msg = tokio::select! {
                _ = tokio::signal::ctrl_c() => {
                    let _ = ws.close(None).await;
                    printer.finish();
                    return Ok(terminal_status);
                }
                msg = ws.next() => msg,
            };

            match next_msg {
                Some(Ok(WsMessage::Text(txt))) => {
                    if let Ok(frame) = serde_json::from_str::<JobStreamFrame>(&txt) {
                        match frame {
                            JobStreamFrame::Event { event } => {
                                if event.seq <= last_seq {
                                    continue;
                                }
                                last_seq = event.seq;
                                if let EventPayload::StatusChanged { to, .. } = event.payload {
                                    if to.is_terminal() {
                                        terminal_status = Some(to);
                                    }
                                }
                                printer.print_event(&event);
                                if replayed && terminal_status.is_some() {
                                    let _ = ws.close(None).await;
                                    printer.finish();
                                    return Ok(terminal_status);
                                }
                            }
                            JobStreamFrame::ReplayComplete {
                                last_seq: server_seq,
                            } => {
                                replayed = true;
                                if server_seq > last_seq {
                                    last_seq = server_seq;
                                }
                                // Check whether the job was already terminal before we started listening
                                if terminal_status.is_none() {
                                    if let Ok(job) = client.get_job(job_id).await {
                                        if job.status.is_terminal() {
                                            terminal_status = Some(job.status);
                                        }
                                    }
                                }
                                if terminal_status.is_some() {
                                    let _ = ws.close(None).await;
                                    printer.finish();
                                    return Ok(terminal_status);
                                }
                            }
                        }
                    }
                }
                Some(Ok(WsMessage::Ping(payload))) => {
                    let _ = ws.send(WsMessage::Pong(payload)).await;
                }
                Some(Ok(WsMessage::Close(_))) | None => {
                    break;
                }
                Some(Err(e)) => {
                    disconnect_reason = Some(e.to_string());
                    break;
                }
                _ => {}
            }
        }

        // Verify if the job finished before deciding whether to reconnect
        if let Ok(job) = client.get_job(job_id).await {
            if job.status.is_terminal() {
                printer.finish();
                return Ok(Some(job.status));
            }
        }

        reconnect_attempts += 1;
        if reconnect_attempts > 5 {
            printer.finish();
            if let Some(err) = disconnect_reason {
                bail!("job stream disconnected: {err}");
            }
            return Ok(terminal_status);
        }
        tokio::time::sleep(Duration::from_millis(500 * u64::from(reconnect_attempts))).await;
    }
}

#[cfg(unix)]
struct RawModeGuard {
    fd: libc::c_int,
    original: libc::termios,
}

#[cfg(unix)]
impl RawModeGuard {
    fn enter() -> Option<Self> {
        let fd = libc::STDIN_FILENO;
        unsafe {
            if libc::isatty(fd) != 1 {
                return None;
            }
            let mut orig: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(fd, &mut orig) != 0 {
                return None;
            }
            let mut raw = orig;
            libc::cfmakeraw(&mut raw);
            if libc::tcsetattr(fd, libc::TCSANOW, &raw) != 0 {
                return None;
            }
            Some(Self { fd, original: orig })
        }
    }
}

#[cfg(unix)]
impl Drop for RawModeGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = libc::tcsetattr(self.fd, libc::TCSANOW, &self.original);
        }
    }
}

#[cfg(unix)]
fn detect_terminal_size() -> (u16, u16) {
    unsafe {
        let mut ws: libc::winsize = std::mem::zeroed();
        if libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &mut ws) == 0
            && ws.ws_col > 0
            && ws.ws_row > 0
        {
            return (ws.ws_col, ws.ws_row);
        }
    }
    (80, 24)
}

#[cfg(not(unix))]
fn detect_terminal_size() -> (u16, u16) {
    (80, 24)
}

pub async fn cmd_attach(args: AttachArgs) -> Result<()> {
    let client = BurlClient::new(&args.client)?;
    let job_id = client.resolve_job_id(&args.job_id).await?;
    let (cols, rows) = detect_terminal_size();

    let req = client.ws_request(
        &format!("/api/v1/jobs/{job_id}/terminal"),
        &[("cols", cols.to_string()), ("rows", rows.to_string())],
    )?;

    let (ws, _) = crate::tls::connect_ws_async(req, &client.tls)
        .await
        .with_context(|| format!("failed to attach terminal for job {}", short_id(job_id)))?;

    eprintln!(
        "Attached to job {} ({cols}x{rows}). Press Ctrl+] to detach.",
        short_id(job_id)
    );

    #[cfg(unix)]
    let _raw_guard = RawModeGuard::enter();

    let (mut ws_tx, mut ws_rx) = ws.split();

    // Send initial resize frame
    let init_resize = serde_json::to_string(&TerminalClientFrame::Resize { cols, rows })?;
    let _ = ws_tx.send(WsMessage::Text(init_resize.into())).await;

    let (stdin_tx, mut stdin_rx) = tokio::sync::mpsc::channel::<Vec<u8>>(64);

    // Blocking stdin reader thread (detached on drop/exit)
    std::thread::spawn(move || {
        let mut stdin = io::stdin();
        let mut buf = [0u8; 1024];
        loop {
            match stdin.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if stdin_tx.blocking_send(buf[..n].to_vec()).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });

    #[cfg(unix)]
    let mut sigwinch =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::window_change()).ok();

    let mut detached = false;

    loop {
        #[cfg(unix)]
        let winch_fut = async {
            match sigwinch.as_mut() {
                Some(sig) => sig.recv().await,
                None => std::future::pending().await,
            }
        };
        #[cfg(not(unix))]
        let winch_fut = std::future::pending::<Option<()>>();

        tokio::select! {
            Some(bytes) = stdin_rx.recv() => {
                // Ctrl+] (ASCII GS, 0x1d) cleanly detaches without killing the remote PTY
                if bytes.contains(&0x1d) {
                    detached = true;
                    break;
                }
                let data = String::from_utf8_lossy(&bytes).to_string();
                if let Ok(json) = serde_json::to_string(&TerminalClientFrame::Input { data }) {
                    if ws_tx.send(WsMessage::Text(json.into())).await.is_err() {
                        break;
                    }
                }
            }
            Some(()) = winch_fut => {
                let (c, r) = detect_terminal_size();
                if let Ok(json) = serde_json::to_string(&TerminalClientFrame::Resize { cols: c, rows: r }) {
                    let _ = ws_tx.send(WsMessage::Text(json.into())).await;
                }
            }
            msg = ws_rx.next() => {
                match msg {
                    Some(Ok(WsMessage::Text(txt))) => {
                        if let Ok(frame) = serde_json::from_str::<TerminalServerFrame>(&txt) {
                            if frame.kind == "output" {
                                if let Some(data) = frame.data {
                                    let mut stdout = io::stdout();
                                    let _ = stdout.write_all(data.as_bytes());
                                    let _ = stdout.flush();
                                }
                            }
                        }
                    }
                    Some(Ok(WsMessage::Ping(p))) => {
                        let _ = ws_tx.send(WsMessage::Pong(p)).await;
                    }
                    Some(Ok(WsMessage::Close(_))) | None => break,
                    Some(Err(_)) => break,
                    _ => {}
                }
            }
        }
    }

    let _ = ws_tx.close().await;

    #[cfg(unix)]
    drop(_raw_guard);

    if detached {
        eprintln!("\r\nDetached from job {}.", short_id(job_id));
    } else {
        eprintln!("\r\nTerminal session closed.");
    }
    Ok(())
}

pub async fn cmd_container_run(args: ContainerRunArgs) -> Result<()> {
    let command = if args.command.len() == 1 {
        args.command[0].clone()
    } else {
        args.command
            .iter()
            .map(|a| burl_core::shell_single_quote(a))
            .collect::<Vec<_>>()
            .join(" ")
    };

    let base = normalize_base_url(&args.control_plane_url)?;
    let url = format!("{base}/api/v1/worker/jobs/{}/container-exec", args.job_id);
    let tls_opts = crate::tls::ClientTlsOptions::new(args.ca_cert.clone(), args.insecure);
    let client = crate::tls::configure_reqwest_tls(
        reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(args.timeout.clamp(10, 1800) + 60)),
        &tls_opts,
    )?
    .build()
    .context("failed to build HTTP client")?;

    let resp = client
        .post(&url)
        .bearer_auth(args.exec_token.trim())
        .json(&serde_json::json!({
            "image": args.image,
            "command": command,
            "workdir": args.workdir,
            "timeout_secs": args.timeout,
            "cpu_limit": args.cpu,
            "memory_limit": args.memory,
        }))
        .send()
        .await
        .with_context(|| format!("failed to contact Burl control plane at {url}"))?;

    if !resp.status().is_success() {
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        bail!("container-run failed ({status}): {text}");
    }

    let res: burl_core::ContainerExecResult = resp
        .json()
        .await
        .context("failed to parse container-exec response")?;

    if args.json {
        println!("{}", serde_json::to_string_pretty(&res)?);
    } else {
        print!("{}", res.output);
        if !res.output.is_empty() && !res.output.ends_with('\n') {
            println!();
        }
    }

    if res.exit_code != 0 {
        std::process::exit(res.exit_code);
    }
    Ok(())
}

pub async fn cmd_spawn_job(args: SpawnJobArgs) -> Result<()> {
    let base = normalize_base_url(&args.control_plane_url)?;
    let url = format!("{base}/api/v1/worker/jobs/{}/spawn-job", args.job_id);
    let tls_opts = crate::tls::ClientTlsOptions::new(args.ca_cert.clone(), args.insecure);
    let client = crate::tls::configure_reqwest_tls(
        reqwest::Client::builder().timeout(std::time::Duration::from_secs(60)),
        &tls_opts,
    )?
    .build()
    .context("failed to build HTTP client")?;

    let payload = burl_core::SpawnChildJobRequest {
        title: args.title,
        prompt: args.prompt,
        agent: args.agent,
        model: args.model,
        base_branch: args.branch,
        create_project_task: Some(!args.no_task),
        priority: args.priority,
        queue: None,
        runner_tags: None,
    };

    let resp = client
        .post(&url)
        .bearer_auth(args.spawn_token.trim())
        .json(&payload)
        .send()
        .await
        .with_context(|| format!("failed to contact Burl control plane at {url}"))?;

    if !resp.status().is_success() {
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        bail!("spawn-job failed ({status}): {text}");
    }

    let res: burl_core::SpawnChildJobResponse = resp
        .json()
        .await
        .context("failed to parse spawn-job response")?;

    if args.json {
        println!("{}", serde_json::to_string_pretty(&res)?);
    } else {
        println!(
            "Spawned child job {} ({}) — {} [depth {}, {} slot(s) remaining]",
            short_id(res.job_id),
            res.job_id,
            res.title,
            res.spawn_depth,
            res.remaining_children
        );
    }
    Ok(())
}

pub async fn cmd_slurm(args: SlurmArgs) -> Result<()> {
    let base = normalize_base_url(&args.control_plane_url)?;
    let tls_opts = crate::tls::ClientTlsOptions::new(args.ca_cert.clone(), args.insecure);
    let client = crate::tls::configure_reqwest_tls(
        reqwest::Client::builder().timeout(std::time::Duration::from_secs(360)),
        &tls_opts,
    )?
    .build()
    .context("failed to build HTTP client")?;
    let tok = args.slurm_token.trim();

    match args.action {
        SlurmAction::Submit(sub) => {
            let SlurmSubmitArgs {
                name,
                workdir,
                partition,
                account,
                qos,
                time,
                mem,
                cpus,
                nodes,
                gpus,
                gres,
                image,
                wait,
                command,
            } = *sub;
            let cmd_str = if command.len() == 1 {
                command[0].clone()
            } else {
                command
                    .iter()
                    .map(|a| burl_core::shell_single_quote(a))
                    .collect::<Vec<_>>()
                    .join(" ")
            };
            let url = format!("{base}/api/v1/worker/jobs/{}/slurm/submit", args.job_id);
            let payload = burl_core::SlurmSubmitRequest {
                command: cmd_str,
                name,
                workdir,
                partition,
                account,
                qos,
                time_limit: time,
                mem,
                cpus,
                nodes,
                gpus,
                gres,
                container_image: image,
                env: std::collections::HashMap::new(),
                wait_secs: (wait > 0).then_some(wait),
            };
            let resp = client.post(&url).bearer_auth(tok).json(&payload).send().await?;
            if !resp.status().is_success() {
                bail!("slurm submit failed ({}): {}", resp.status(), resp.text().await.unwrap_or_default());
            }
            let info: burl_core::SlurmSubmittedJobInfo = resp.json().await?;
            if args.json {
                println!("{}", serde_json::to_string_pretty(&info)?);
            } else {
                println!("SLURM job {} ({}) — state: {}", info.slurm_job_id, info.name, info.state);
                if let Some(code) = info.exit_code {
                    println!("exit_code: {code}");
                }
                if let Some(tail) = info.output_tail {
                    println!("--- output ---\n{tail}");
                }
            }
        }
        SlurmAction::Status { slurm_job_id, wait } => {
            let url = format!(
                "{base}/api/v1/worker/jobs/{}/slurm/{}/status?wait_secs={}",
                args.job_id, slurm_job_id, wait
            );
            let resp = client.get(&url).bearer_auth(tok).send().await?;
            if !resp.status().is_success() {
                bail!("slurm status failed ({}): {}", resp.status(), resp.text().await.unwrap_or_default());
            }
            let info: burl_core::SlurmSubmittedJobInfo = resp.json().await?;
            if args.json {
                println!("{}", serde_json::to_string_pretty(&info)?);
            } else {
                println!(
                    "SLURM job {} ({}) — state: {}{}{}",
                    info.slurm_job_id,
                    info.name,
                    info.state,
                    info.node_list.as_deref().map(|n| format!(" node={n}")).unwrap_or_default(),
                    info.exit_code.map(|c| format!(" exit={c}")).unwrap_or_default()
                );
                if let Some(tail) = info.output_tail {
                    println!("--- output ---\n{tail}");
                }
            }
        }
        SlurmAction::Logs { slurm_job_id, tail } => {
            let url = format!(
                "{base}/api/v1/worker/jobs/{}/slurm/{}/logs?tail_lines={}",
                args.job_id, slurm_job_id, tail
            );
            let resp = client.get(&url).bearer_auth(tok).send().await?;
            if !resp.status().is_success() {
                bail!("slurm logs failed ({}): {}", resp.status(), resp.text().await.unwrap_or_default());
            }
            let logs: burl_core::SlurmJobLogsResponse = resp.json().await?;
            if args.json {
                println!("{}", serde_json::to_string_pretty(&logs)?);
            } else {
                print!("{}", logs.output);
                if !logs.output.is_empty() && !logs.output.ends_with('\n') {
                    println!();
                }
            }
        }
        SlurmAction::Cancel { slurm_job_id } => {
            let url = format!(
                "{base}/api/v1/worker/jobs/{}/slurm/{}/cancel",
                args.job_id, slurm_job_id
            );
            let resp = client.post(&url).bearer_auth(tok).send().await?;
            if !resp.status().is_success() {
                bail!("slurm cancel failed ({}): {}", resp.status(), resp.text().await.unwrap_or_default());
            }
            let info: burl_core::SlurmSubmittedJobInfo = resp.json().await?;
            if args.json {
                println!("{}", serde_json::to_string_pretty(&info)?);
            } else {
                println!("Cancelled SLURM job {} (state: {})", info.slurm_job_id, info.state);
            }
        }
        SlurmAction::List => {
            let url = format!("{base}/api/v1/worker/jobs/{}/slurm/jobs", args.job_id);
            let resp = client.get(&url).bearer_auth(tok).send().await?;
            if !resp.status().is_success() {
                bail!("slurm list failed ({}): {}", resp.status(), resp.text().await.unwrap_or_default());
            }
            let val: serde_json::Value = resp.json().await?;
            if args.json {
                println!("{}", serde_json::to_string_pretty(&val)?);
            } else if let Some(arr) = val.get("jobs").and_then(|v| v.as_array()) {
                if arr.is_empty() {
                    println!("No SLURM jobs submitted by this Burl job.");
                } else {
                    for j in arr {
                        println!(
                            "{}\t{}\t{}\t{}",
                            j.get("slurm_job_id").and_then(|v| v.as_str()).unwrap_or("-"),
                            j.get("state").and_then(|v| v.as_str()).unwrap_or("-"),
                            j.get("name").and_then(|v| v.as_str()).unwrap_or("-"),
                            j.get("node_list").and_then(|v| v.as_str()).unwrap_or("-")
                        );
                    }
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_job(id: Uuid, title: &str) -> Job {
        Job {
            id,
            title: title.to_string(),
            prompt: "test".to_string(),
            agent: AgentKind::CustomShell,
            runtime_plugin_id: None,
            repo_path: "/tmp".to_string(),
            base_branch: None,
            worktree_branch: None,
            workspace_path: None,
            command_override: None,
            model: None,
            status: JobStatus::Running,
            exit_code: None,
            error_message: None,
            created_at: Utc::now(),
            started_at: None,
            finished_at: None,
            last_seq: 0,
            turns: 0,
            input_tokens: 0,
            output_tokens: 0,
            estimated_cost_usd: None,
            has_checkpoint: false,
            require_approval: false,
            max_turns: None,
            max_cost_usd: None,
            thinking_token_budget: None,
            orchestrator_model: None,
            orchestrator_thinking_token_budget: None,
            system_prompt: None,
            system_prompt_replace: false,
            created_by: None,
            created_by_name: None,
            visibility: burl_core::JobVisibility::Shared,
            comparison_id: None,
            project_id: None,
            task_id: None,
            runner_tags: Vec::new(),
            queue: None,
            assigned_node_id: None,
            assigned_node_name: None,
            auto_spawn_jobs: false,
            auto_spawn_max_depth: None,
            auto_spawn_max_children: None,
            parent_job_id: None,
            spawn_depth: 0,
            applied_to_project_at: None,
            applied_commit_sha: None,
        }
    }

    #[test]
    fn builds_ws_urls_for_http_and_https() {
        assert_eq!(
            build_ws_url(
                "http://127.0.0.1:3080/",
                "/api/v1/jobs/123/stream",
                &[("after_seq", "42".to_string())]
            )
            .unwrap(),
            "ws://127.0.0.1:3080/api/v1/jobs/123/stream?after_seq=42"
        );
        assert_eq!(
            build_ws_url("https://burl.example.com", "api/v1/jobs/123/terminal", &[]).unwrap(),
            "wss://burl.example.com/api/v1/jobs/123/terminal"
        );
        assert!(normalize_base_url("ftp://example.com").is_err());
    }

    #[test]
    fn resolves_exact_and_short_prefix_job_ids() {
        let id1 = Uuid::parse_str("11111111-aaaa-4bbb-8ccc-000000000001").unwrap();
        let id2 = Uuid::parse_str("11112222-aaaa-4bbb-8ccc-000000000002").unwrap();
        let jobs = vec![sample_job(id1, "First"), sample_job(id2, "Second")];

        assert_eq!(
            resolve_job_id_from_list(&id1.to_string(), &jobs).unwrap(),
            id1
        );
        assert_eq!(resolve_job_id_from_list("11112", &jobs).unwrap(), id2);
        assert!(resolve_job_id_from_list("1111", &jobs).is_err()); // ambiguous
        assert!(resolve_job_id_from_list("deadbeef", &jobs).is_err()); // not found
    }

    #[test]
    fn formats_structured_and_raw_events() {
        let ev_raw = JobEvent {
            job_id: Uuid::new_v4(),
            seq: 1,
            ts: Utc::now(),
            payload: EventPayload::RawOutput {
                stream: OutputStream::Stdout,
                text: "hello world".to_string(),
            },
        };
        assert_eq!(
            format_event_line(&ev_raw, false).as_deref(),
            Some("hello world")
        );
        assert_eq!(
            format_event_line(&ev_raw, true).as_deref(),
            Some("hello world")
        );

        let ev_status = JobEvent {
            job_id: Uuid::new_v4(),
            seq: 2,
            ts: Utc::now(),
            payload: EventPayload::StatusChanged {
                from: Some(JobStatus::Queued),
                to: JobStatus::Running,
                message: Some("started".to_string()),
            },
        };
        assert_eq!(
            format_event_line(&ev_status, false).as_deref(),
            Some("[status:running] started")
        );
        assert_eq!(format_event_line(&ev_status, true), None);
    }
}
