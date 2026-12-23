use crate::redact::SecretRedactor;
use crate::settings::SettingsService;
use base64::engine::general_purpose::{URL_SAFE_NO_PAD, STANDARD as BASE64};
use base64::Engine;
use burl_core::{
    percent_encode_component, validate_auth_subpath, ActorContext, AgentKind, BurlError, Result,
};
use burl_store::JobStore;
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use regex::Regex;
use ring::digest::{digest, SHA256};
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::sync::RwLock;
use tracing::{debug, info, warn};
use uuid::Uuid;

pub const NS_PROVIDER_ACCOUNTS: &str = "provider_accounts";

// Standard OAuth client identifiers used by official CLI tools.
const GITHUB_COPILOT_CLIENT_ID: &str = "Iv1.b507a08c87ecfe98";
const OPENAI_CODEX_CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
const CLAUDE_CODE_CLIENT_ID: &str = "9d1c250a-e61b-44d9-88ed-5944d1962f5e";
const CLAUDE_CODE_REDIRECT_URI: &str = "https://console.anthropic.com/oauth/code/callback";
const CLAUDE_CODE_SCOPES: &str = "org:create_api_key user:profile user:inference";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProviderAuthKind {
    Claude,
    Openai,
    Google,
    Antigravity,
    Opencode,
    Pi,
    GithubCopilot,
}

impl ProviderAuthKind {
    pub fn all() -> &'static [ProviderAuthKind] {
        &[
            Self::Claude,
            Self::Openai,
            Self::Google,
            Self::Antigravity,
            Self::Opencode,
            Self::Pi,
            Self::GithubCopilot,
        ]
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Openai => "openai",
            Self::Google => "google",
            Self::Antigravity => "antigravity",
            Self::Opencode => "opencode",
            Self::Pi => "pi",
            Self::GithubCopilot => "github-copilot",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Claude => "Anthropic (Claude Code)",
            Self::Openai => "OpenAI (Codex CLI)",
            Self::Google => "Google (Gemini CLI)",
            Self::Antigravity => "Antigravity CLI",
            Self::Opencode => "OpenCode",
            Self::Pi => "Pi Coding Agent",
            Self::GithubCopilot => "GitHub Copilot",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Claude => "Claude Pro, Max, Team, or Enterprise subscription for Claude Code, OpenCode, and Pi.",
            Self::Openai => "ChatGPT Plus, Pro, Team, or Enterprise subscription for Codex CLI, OpenCode, and Pi.",
            Self::Google => "Google AI Pro / Ultra or Gemini Code Assist account for Gemini CLI.",
            Self::Antigravity => "Antigravity subscription account for `agy` and ACP sessions.",
            Self::Opencode => "OpenCode multi-provider subscription credentials (`auth.json`).",
            Self::Pi => "Pi Coding Agent multi-provider subscription credentials (`auth.json`).",
            Self::GithubCopilot => "GitHub Copilot subscription for OpenCode, Pi, and Copilot-enabled CLIs.",
        }
    }

    pub fn cli_clients(self) -> Vec<String> {
        match self {
            Self::Claude => vec!["claude-code".into(), "opencode".into(), "pi".into()],
            Self::Openai => vec!["codex".into(), "opencode".into(), "pi".into()],
            Self::Google => vec!["gemini-cli".into()],
            Self::Antigravity => vec!["antigravity".into(), "acp".into()],
            Self::Opencode => vec!["opencode".into(), "acp".into()],
            Self::Pi => vec!["pi".into()],
            Self::GithubCopilot => vec!["opencode".into(), "pi".into(), "copilot".into()],
        }
    }

    /// Relative credential file paths stored inside `<scope_dir>` (mounted at `/burl-auth` in containers/K8s).
    pub fn credential_rel_paths(self) -> &'static [&'static str] {
        match self {
            Self::Claude => &[".claude/.credentials.json", ".claude.json"],
            Self::Openai => &[".codex/auth.json"],
            Self::Google => &[".gemini/oauth_creds.json", ".gemini/google_accounts.json"],
            Self::Antigravity => &[
                ".gemini/antigravity-cli/antigravity-oauth-token",
                ".config/antigravity/credential-user-scope",
                ".gemini/antigravity-cli/credentials.json",
                ".gemini/antigravity-cli/auth.json",
                ".config/antigravity/auth.json",
            ],
            Self::Opencode => &[".local/share/opencode/auth.json"],
            Self::Pi => &[".pi/agent/auth.json"],
            Self::GithubCopilot => &[
                ".config/github-copilot/hosts.json",
                ".config/github-copilot/apps.json",
                ".config/gh/hosts.yml",
            ],
        }
    }

    /// Primary credential JSON file path used when importing raw credentials JSON.
    pub fn primary_json_rel_path(self) -> &'static str {
        match self {
            Self::Claude => ".claude/.credentials.json",
            Self::Openai => ".codex/auth.json",
            Self::Google => ".gemini/oauth_creds.json",
            Self::Antigravity => ".gemini/antigravity-cli/antigravity-oauth-token",
            Self::Opencode => ".local/share/opencode/auth.json",
            Self::Pi => ".pi/agent/auth.json",
            Self::GithubCopilot => ".config/github-copilot/hosts.json",
        }
    }

    /// Default interactive CLI login `(program, args)` for this provider.
    pub fn default_cli_login(self, variant: Option<&str>) -> (&'static str, Vec<&'static str>) {
        match (self, variant) {
            (Self::Claude, Some("setup-token")) => ("claude", vec!["setup-token"]),
            (Self::Claude, _) => ("claude", vec!["auth", "login"]),
            (Self::Openai, Some("browser")) => ("codex", vec!["login"]),
            (Self::Openai, _) => ("codex", vec!["login", "--device-auth"]),
            (Self::Google, _) => ("gemini", vec![]),
            (Self::Antigravity, _) => ("agy", vec!["login", "--no-browser"]),
            (Self::Opencode, _) => ("opencode", vec!["auth", "login"]),
            (Self::Pi, _) => ("pi", vec![]),
            (Self::GithubCopilot, _) => ("gh", vec!["auth", "login"]),
        }
    }

    pub fn cli_login_command_display(self) -> String {
        let (prog, args) = self.default_cli_login(None);
        if args.is_empty() {
            prog.to_string()
        } else {
            format!("{prog} {}", args.join(" "))
        }
    }

    pub fn web_oauth_kind(self) -> Option<&'static str> {
        match self {
            Self::GithubCopilot | Self::Openai => Some("device_code"),
            Self::Claude => Some("pkce_code_paste"),
            Self::Google | Self::Antigravity | Self::Opencode | Self::Pi => None,
        }
    }

    pub fn supports_token_paste(self) -> bool {
        matches!(self, Self::Claude | Self::GithubCopilot)
    }

    pub fn token_hint(self) -> Option<&'static str> {
        match self {
            Self::Claude => Some("Paste output of `claude setup-token` (`sk-ant-oat01-...`)"),
            Self::GithubCopilot => Some("Paste a GitHub Copilot OAuth token (`ghu_...` or `gho_...`)"),
            _ => None,
        }
    }

    pub fn json_import_hint(self) -> &'static str {
        match self {
            Self::Claude => "Paste contents of `~/.claude/.credentials.json`",
            Self::Openai => "Paste contents of `~/.codex/auth.json`",
            Self::Google => "Paste contents of `~/.gemini/oauth_creds.json`",
            Self::Antigravity => "Paste Antigravity credentials JSON",
            Self::Opencode => "Paste contents of `~/.local/share/opencode/auth.json`",
            Self::Pi => "Paste contents of `~/.pi/agent/auth.json`",
            Self::GithubCopilot => "Paste contents of `~/.config/github-copilot/hosts.json`",
        }
    }

    /// Maps an `AgentKind` (+ optional plugin ID) to the primary `ProviderAuthKind` it consumes.
    pub fn for_job(agent: AgentKind, plugin_id: Option<&str>) -> Option<Self> {
        match agent {
            AgentKind::ClaudeCode => Some(Self::Claude),
            AgentKind::OpenCode => Some(Self::Opencode),
            AgentKind::Pi => Some(Self::Pi),
            AgentKind::Antigravity | AgentKind::Acp => Some(Self::Antigravity),
            AgentKind::Plugin => match plugin_id.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
                Some("codex") | Some("codex-cli") | Some("openai-codex") => Some(Self::Openai),
                Some("gemini") | Some("gemini-cli") => Some(Self::Google),
                Some("copilot") | Some("github-copilot") => Some(Self::GithubCopilot),
                Some("claude") | Some("claude-code") => Some(Self::Claude),
                _ => None,
            },
            AgentKind::Native | AgentKind::CustomShell => None,
        }
    }
}

impl fmt::Display for ProviderAuthKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ProviderAuthKind {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "claude" | "anthropic" | "claude-code" => Ok(Self::Claude),
            "openai" | "codex" | "chatgpt" => Ok(Self::Openai),
            "google" | "gemini" | "gemini-cli" => Ok(Self::Google),
            "antigravity" | "agy" => Ok(Self::Antigravity),
            "opencode" => Ok(Self::Opencode),
            "pi" => Ok(Self::Pi),
            "github-copilot" | "copilot" | "github" => Ok(Self::GithubCopilot),
            other => Err(format!("unknown model provider account '{other}'")),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderAuthMethod {
    OauthDevice,
    OauthPkce,
    OauthToken,
    CredentialsJson,
    CliLogin,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ProviderAccountStored {
    id: String,
    provider: ProviderAuthKind,
    scope: String,
    #[serde(default)]
    owner_user_id: Option<Uuid>,
    #[serde(default)]
    owner_name: Option<String>,
    auth_method: ProviderAuthMethod,
    #[serde(default)]
    account_label: Option<String>,
    #[serde(default)]
    subscription_type: Option<String>,
    #[serde(default)]
    expires_at: Option<DateTime<Utc>>,
    /// Relative path inside `<scope_dir>` -> AES-256-GCM encrypted file content.
    #[serde(default)]
    files_enc: BTreeMap<String, String>,
    /// Env var name -> AES-256-GCM encrypted value (e.g. `CLAUDE_CODE_OAUTH_TOKEN`).
    #[serde(default)]
    env_secrets_enc: BTreeMap<String, String>,
    updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderAccountPublic {
    pub id: String,
    pub provider: ProviderAuthKind,
    pub display_name: String,
    pub description: String,
    pub cli_clients: Vec<String>,
    pub scope: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner_user_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner_name: Option<String>,
    pub connected: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auth_method: Option<ProviderAuthMethod>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subscription_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<DateTime<Utc>>,
    pub expired: bool,
    pub storage_paths: Vec<String>,
    pub has_env_token: bool,
    pub supports_web_oauth: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub web_oauth_kind: Option<String>,
    pub supports_token_paste: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token_hint: Option<String>,
    pub json_import_hint: String,
    pub cli_login_command: String,
    pub cli_available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProviderAccountsListResponse {
    pub storage_dir: String,
    pub storage_kind: String,
    pub runner: String,
    pub k8s_pvc_configured: bool,
    pub can_manage_shared: bool,
    pub accounts: Vec<ProviderAccountPublic>,
}

#[derive(Debug, Deserialize)]
pub struct StartOAuthRequest {
    #[serde(default)]
    pub personal: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct StartOAuthResponse {
    pub flow_id: String,
    pub provider: ProviderAuthKind,
    pub scope: String,
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verification_uri: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub authorize_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub interval_secs: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_in_secs: Option<u64>,
    pub instructions: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct PollOAuthResponse {
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account: Option<ProviderAccountPublic>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct CompleteOAuthRequest {
    pub code: String,
}

#[derive(Debug, Deserialize)]
pub struct ImportProviderAccountRequest {
    #[serde(default)]
    pub personal: bool,
    /// `"token"` or `"json"`
    pub mode: String,
    #[serde(default)]
    pub token: Option<String>,
    #[serde(default)]
    pub credentials_json: Option<String>,
    #[serde(default)]
    pub account_label: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct SyncProviderAccountRequest {
    #[serde(default)]
    pub personal: bool,
}

#[derive(Debug, Clone)]
pub struct JobAuthEnv {
    /// Validated subpath under `<auth-store-dir>` (`"shared"` or `"users/<uuid>"`).
    pub auth_subpath: Option<String>,
    /// Environment variables to inject into the job process / container / Pod.
    pub env_vars: BTreeMap<String, String>,
}

#[derive(Debug, Clone)]
pub struct CliLoginPlan {
    pub provider: ProviderAuthKind,
    pub program: String,
    pub args: Vec<String>,
    pub env: HashMap<String, String>,
    pub auth_subpath: String,
    pub scope_dir: PathBuf,
    pub personal: bool,
    pub owner: Option<(Uuid, String)>,
}

#[derive(Debug, Clone)]
enum PendingOAuthFlowKind {
    GithubDevice {
        device_code: String,
    },
    OpenAiDevice {
        device_auth_id: String,
        user_code: String,
    },
    ClaudePkce {
        code_verifier: String,
        state: String,
    },
}

#[derive(Debug, Clone)]
struct PendingOAuthFlow {
    personal: bool,
    owner: Option<(Uuid, String)>,
    actor_user_id: Option<Uuid>,
    kind: PendingOAuthFlowKind,
    expires_at: DateTime<Utc>,
}

struct ResolvedAuthScope {
    scope: String,
    subpath: String,
    owner: Option<(Uuid, String)>,
}

pub struct ProviderAuthService {
    store: JobStore,
    settings: Arc<SettingsService>,
    redactor: Arc<SecretRedactor>,
    auth_store_dir: PathBuf,
    storage_kind: &'static str,
    runner_name: &'static str,
    k8s_pvc_configured: bool,
    http: reqwest::Client,
    pending_flows: RwLock<HashMap<String, PendingOAuthFlow>>,
}

impl ProviderAuthService {
    pub async fn new(
        store: JobStore,
        settings: Arc<SettingsService>,
        redactor: Arc<SecretRedactor>,
        auth_store_dir: PathBuf,
        storage_kind: &'static str,
        runner_name: &'static str,
        k8s_pvc_configured: bool,
    ) -> Result<Arc<Self>> {
        ensure_private_dir(&auth_store_dir)?;
        ensure_private_dir(&auth_store_dir.join("shared"))?;

        burl_core::init_tls_provider();
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .user_agent(format!("BurlIDE/{}", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| BurlError::Store(format!("provider-auth http client init failed: {e}")))?;

        let svc = Arc::new(Self {
            store,
            settings,
            redactor,
            auth_store_dir,
            storage_kind,
            runner_name,
            k8s_pvc_configured,
            http,
            pending_flows: RwLock::new(HashMap::new()),
        });

        svc.hydrate_on_startup().await;
        Ok(svc)
    }

    #[cfg(test)]
    pub fn auth_store_dir(&self) -> &Path {
        &self.auth_store_dir
    }

    fn is_containerized_runner(&self) -> bool {
        matches!(self.runner_name, "k8s-pod" | "container" | "docker" | "podman")
    }

    /// On server startup, registers all encrypted provider account tokens with `SecretRedactor`
    /// and materializes any missing credential files onto shared storage.
    async fn hydrate_on_startup(&self) {
        let Ok(rows) = self.store.list_settings(NS_PROVIDER_ACCOUNTS).await else {
            return;
        };
        let mut materialized = 0usize;
        for (key, raw) in rows {
            let Ok(rec) = serde_json::from_str::<ProviderAccountStored>(&raw) else {
                continue;
            };
            self.register_record_secrets(&rec, &key);
            if let Ok(subpath) = record_subpath(&rec) {
                if self.materialize_record_to_disk(&rec, &subpath, false).is_ok() {
                    materialized += 1;
                }
            }
        }
        if materialized > 0 {
            info!(
                accounts = materialized,
                dir = %self.auth_store_dir.display(),
                "hydrated provider subscription credentials into shared storage"
            );
        }
    }

    fn register_record_secrets(&self, rec: &ProviderAccountStored, key: &str) {
        for enc in rec.env_secrets_enc.values() {
            if let Ok(plain) = self
                .settings
                .decrypt_secret_with_aad(enc, NS_PROVIDER_ACCOUNTS, key)
            {
                self.redactor.register_secret(&plain);
            }
        }
        for enc in rec.files_enc.values() {
            if let Ok(plain) = self
                .settings
                .decrypt_secret_with_aad(enc, NS_PROVIDER_ACCOUNTS, key)
            {
                self.register_json_tokens(&plain);
            }
        }
    }

    fn register_json_tokens(&self, content: &str) {
        if let Ok(val) = serde_json::from_str::<Value>(content) {
            extract_secret_strings_from_json(&val, &self.redactor);
        } else if content.trim().len() >= 12 {
            self.redactor.register_secret(content.trim());
        }
    }

    fn resolve_scope(
        &self,
        actor: &ActorContext,
        personal: bool,
    ) -> Result<ResolvedAuthScope> {
        if personal {
            if !actor.role.can_create_jobs() {
                return Err(BurlError::Forbidden(format!(
                    "role '{}' cannot connect personal provider accounts",
                    actor.role
                )));
            }
            let uid = actor.user_id.ok_or_else(|| {
                BurlError::Forbidden(
                    "personal provider accounts require a persisted user account".to_string(),
                )
            })?;
            let subpath = validate_auth_subpath(&format!("users/{uid}"))?;
            Ok(ResolvedAuthScope {
                scope: "personal".to_string(),
                subpath,
                owner: Some((uid, actor.display_name.clone())),
            })
        } else {
            if !actor.role.can_manage_system() {
                return Err(BurlError::Forbidden(
                    "only Admin or Operator roles can manage shared team provider accounts"
                        .to_string(),
                ));
            }
            Ok(ResolvedAuthScope {
                scope: "shared".to_string(),
                subpath: "shared".to_string(),
                owner: None,
            })
        }
    }

    fn record_id(provider: ProviderAuthKind, owner_user_id: Option<Uuid>) -> String {
        match owner_user_id {
            Some(uid) => format!("user:{uid}:{}", provider.as_str()),
            None => format!("shared:{}", provider.as_str()),
        }
    }

    fn scope_dir(&self, subpath: &str) -> Result<PathBuf> {
        let valid = validate_auth_subpath(subpath)?;
        Ok(self.auth_store_dir.join(valid))
    }

    fn cli_available_for_provider(&self, provider: ProviderAuthKind) -> bool {
        if self.is_containerized_runner() {
            // In Docker/Podman/K8s modes, CLIs live inside the configured agent image.
            return true;
        }
        let (prog, _) = provider.default_cli_login(None);
        find_executable_on_path(prog)
    }

    fn build_public_view(
        &self,
        provider: ProviderAuthKind,
        scope: &str,
        owner_user_id: Option<Uuid>,
        owner_name: Option<String>,
        rec: Option<&ProviderAccountStored>,
        disk_files: Vec<String>,
    ) -> ProviderAccountPublic {
        let now = Utc::now();
        let connected = rec.is_some() || !disk_files.is_empty();
        let expires_at = rec.and_then(|r| r.expires_at);
        let expired = expires_at.is_some_and(|exp| exp <= now);
        let mut storage_paths: Vec<String> = rec
            .map(|r| r.files_enc.keys().cloned().collect())
            .unwrap_or_default();
        for f in disk_files {
            if !storage_paths.contains(&f) {
                storage_paths.push(f);
            }
        }
        storage_paths.sort();

        ProviderAccountPublic {
            id: Self::record_id(provider, owner_user_id),
            provider,
            display_name: provider.display_name().to_string(),
            description: provider.description().to_string(),
            cli_clients: provider.cli_clients(),
            scope: scope.to_string(),
            owner_user_id,
            owner_name,
            connected,
            auth_method: rec.map(|r| r.auth_method).or_else(|| {
                (!storage_paths.is_empty()).then_some(ProviderAuthMethod::CliLogin)
            }),
            account_label: rec.and_then(|r| r.account_label.clone()),
            subscription_type: rec.and_then(|r| r.subscription_type.clone()),
            expires_at,
            expired,
            storage_paths,
            has_env_token: rec.is_some_and(|r| !r.env_secrets_enc.is_empty()),
            supports_web_oauth: provider.web_oauth_kind().is_some(),
            web_oauth_kind: provider.web_oauth_kind().map(ToString::to_string),
            supports_token_paste: provider.supports_token_paste(),
            token_hint: provider.token_hint().map(ToString::to_string),
            json_import_hint: provider.json_import_hint().to_string(),
            cli_login_command: provider.cli_login_command_display(),
            cli_available: self.cli_available_for_provider(provider),
            updated_at: rec.map(|r| r.updated_at),
        }
    }

    fn scan_disk_files(&self, subpath: &str, provider: ProviderAuthKind) -> Vec<String> {
        let Ok(base) = self.scope_dir(subpath) else {
            return Vec::new();
        };
        let mut found = Vec::new();
        for rel in provider.credential_rel_paths() {
            let full = base.join(rel);
            if full.is_file() {
                if let Ok(meta) = std::fs::metadata(&full) {
                    if meta.len() > 0 {
                        found.push((*rel).to_string());
                    }
                }
            }
        }
        found
    }

    /// Lists shared team provider accounts and (when authenticated with a user ID) personal provider accounts.
    pub async fn list_accounts_for_actor(
        &self,
        actor: &ActorContext,
        personal_view: bool,
    ) -> Result<ProviderAccountsListResponse> {
        let rows = self.store.list_settings(NS_PROVIDER_ACCOUNTS).await?;
        let mut by_id: HashMap<String, ProviderAccountStored> = HashMap::new();
        for (k, raw) in rows {
            if let Ok(rec) = serde_json::from_str::<ProviderAccountStored>(&raw) {
                by_id.insert(k, rec);
            }
        }

        let (scope, subpath, owner_uid, owner_name) = if personal_view {
            let uid = actor.user_id.ok_or_else(|| {
                BurlError::Forbidden(
                    "personal provider accounts require a persisted user account".to_string(),
                )
            })?;
            (
                "personal",
                format!("users/{uid}"),
                Some(uid),
                Some(actor.display_name.clone()),
            )
        } else {
            ("shared", "shared".to_string(), None, None)
        };

        let mut accounts = Vec::new();
        for &provider in ProviderAuthKind::all() {
            let id = Self::record_id(provider, owner_uid);
            let rec = by_id.get(&id);
            let disk_files = self.scan_disk_files(&subpath, provider);
            accounts.push(self.build_public_view(
                provider,
                scope,
                owner_uid,
                owner_name.clone(),
                rec,
                disk_files,
            ));
        }

        Ok(ProviderAccountsListResponse {
            storage_dir: self.auth_store_dir.display().to_string(),
            storage_kind: self.storage_kind.to_string(),
            runner: self.runner_name.to_string(),
            k8s_pvc_configured: self.k8s_pvc_configured,
            can_manage_shared: actor.role.can_manage_system(),
            accounts,
        })
    }

    /// Persists an encrypted account record to DB, materializes its credential files to shared
    /// storage, and optionally mirrors compatible OAuth credentials into OpenCode / Pi auth stores.
    #[allow(clippy::too_many_arguments)]
    async fn save_account_credentials(
        &self,
        provider: ProviderAuthKind,
        scope: String,
        subpath: &str,
        owner: Option<(Uuid, String)>,
        auth_method: ProviderAuthMethod,
        account_label: Option<String>,
        subscription_type: Option<String>,
        expires_at: Option<DateTime<Utc>>,
        files_plain: BTreeMap<String, String>,
        env_secrets_plain: BTreeMap<String, String>,
    ) -> Result<ProviderAccountPublic> {
        let owner_user_id = owner.as_ref().map(|(u, _)| *u);
        let owner_name = owner.as_ref().map(|(_, n)| n.clone());
        let id = Self::record_id(provider, owner_user_id);

        let mut files_enc = BTreeMap::new();
        for (rel, content) in &files_plain {
            validate_rel_credential_path(rel)?;
            self.register_json_tokens(content);
            let enc = self
                .settings
                .encrypt_secret_with_aad(content, NS_PROVIDER_ACCOUNTS, &id)?;
            files_enc.insert(rel.clone(), enc);
        }

        let mut env_secrets_enc = BTreeMap::new();
        for (k, v) in &env_secrets_plain {
            let trimmed = v.trim();
            if trimmed.is_empty() {
                continue;
            }
            self.redactor.register_secret(trimmed);
            let enc = self
                .settings
                .encrypt_secret_with_aad(trimmed, NS_PROVIDER_ACCOUNTS, &id)?;
            env_secrets_enc.insert(k.clone(), enc);
        }

        let rec = ProviderAccountStored {
            id: id.clone(),
            provider,
            scope: scope.clone(),
            owner_user_id,
            owner_name: owner_name.clone(),
            auth_method,
            account_label,
            subscription_type,
            expires_at,
            files_enc,
            env_secrets_enc,
            updated_at: Utc::now(),
        };

        let encoded = serde_json::to_string(&rec)
            .map_err(|e| BurlError::Store(format!("serialize provider account failed: {e}")))?;
        self.store
            .upsert_setting(NS_PROVIDER_ACCOUNTS, &id, &encoded)
            .await?;

        self.materialize_record_to_disk(&rec, subpath, true)?;
        self.mirror_into_multi_provider_clis(provider, subpath, &files_plain);

        let disk_files = self.scan_disk_files(subpath, provider);
        Ok(self.build_public_view(provider, &scope, owner_user_id, owner_name, Some(&rec), disk_files))
    }

    fn materialize_record_to_disk(
        &self,
        rec: &ProviderAccountStored,
        subpath: &str,
        overwrite_existing: bool,
    ) -> Result<()> {
        let base = self.scope_dir(subpath)?;
        ensure_private_dir(&base)?;
        for (rel, enc) in &rec.files_enc {
            validate_rel_credential_path(rel)?;
            let target = base.join(rel);
            if !overwrite_existing && target.exists() {
                continue;
            }
            let plain = self
                .settings
                .decrypt_secret_with_aad(enc, NS_PROVIDER_ACCOUNTS, &rec.id)?;
            if let Some(parent) = target.parent() {
                ensure_private_dir(parent)?;
            }
            write_restricted_file(&target, plain.as_bytes(), 0o600)?;
        }
        Ok(())
    }

    /// When a user logs into Anthropic (Claude), OpenAI (Codex), or GitHub Copilot via Burl,
    /// also merge compatible OAuth entries into OpenCode (`~/.local/share/opencode/auth.json`)
    /// so OpenCode jobs can reuse the same subscription seamlessly without logging in twice.
    fn mirror_into_multi_provider_clis(
        &self,
        provider: ProviderAuthKind,
        subpath: &str,
        files_plain: &BTreeMap<String, String>,
    ) {
        let Ok(base) = self.scope_dir(subpath) else {
            return;
        };
        let opencode_path = base.join(".local/share/opencode/auth.json");
        let mut opencode_root: serde_json::Map<String, Value> = std::fs::read_to_string(&opencode_path)
            .ok()
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default();

        let mut changed = false;
        match provider {
            ProviderAuthKind::Claude => {
                if let Some(raw) = files_plain.get(".claude/.credentials.json") {
                    if let Ok(val) = serde_json::from_str::<Value>(raw) {
                        if let Some(oauth) = val.get("claudeAiOauth") {
                            let access = oauth.get("accessToken").and_then(Value::as_str);
                            let refresh = oauth.get("refreshToken").and_then(Value::as_str);
                            let expires = oauth.get("expiresAt").and_then(Value::as_i64);
                            if let Some(access_tok) = access {
                                opencode_root.insert(
                                    "anthropic".to_string(),
                                    json!({
                                        "type": "oauth",
                                        "access": access_tok,
                                        "refresh": refresh.unwrap_or(""),
                                        "expires": expires.unwrap_or(0),
                                    }),
                                );
                                changed = true;
                            }
                        }
                    }
                }
            }
            ProviderAuthKind::Openai => {
                if let Some(raw) = files_plain.get(".codex/auth.json") {
                    if let Ok(val) = serde_json::from_str::<Value>(raw) {
                        if let Some(tokens) = val.get("tokens") {
                            let access = tokens.get("access_token").and_then(Value::as_str);
                            let refresh = tokens.get("refresh_token").and_then(Value::as_str);
                            if let Some(access_tok) = access {
                                opencode_root.insert(
                                    "openai".to_string(),
                                    json!({
                                        "type": "oauth",
                                        "access": access_tok,
                                        "refresh": refresh.unwrap_or(""),
                                        "expires": 0,
                                    }),
                                );
                                changed = true;
                            }
                        }
                    }
                }
            }
            ProviderAuthKind::GithubCopilot => {
                if let Some(raw) = files_plain.get(".config/github-copilot/hosts.json") {
                    if let Ok(val) = serde_json::from_str::<Value>(raw) {
                        if let Some(tok) = val
                            .pointer("/github.com/oauth_token")
                            .and_then(Value::as_str)
                        {
                            opencode_root.insert(
                                "github-copilot".to_string(),
                                json!({
                                    "type": "oauth",
                                    "access": tok,
                                    "refresh": tok,
                                    "expires": 0,
                                }),
                            );
                            changed = true;
                        }
                    }
                }
            }
            _ => {}
        }

        if changed {
            if let Some(parent) = opencode_path.parent() {
                let _ = ensure_private_dir(parent);
            }
            if let Ok(pretty) = serde_json::to_string_pretty(&Value::Object(opencode_root)) {
                let _ = write_restricted_file(&opencode_path, format!("{pretty}\n").as_bytes(), 0o600);
            }
        }
    }

    // -----------------------------------------------------------------------
    // Built-in Web OAuth Flows (GitHub Copilot Device, OpenAI Device, Claude PKCE)
    // -----------------------------------------------------------------------

    async fn prune_expired_flows(&self) {
        let now = Utc::now();
        let mut map = self.pending_flows.write().await;
        map.retain(|_, f| f.expires_at > now);
    }

    pub async fn start_web_oauth(
        &self,
        provider: ProviderAuthKind,
        personal: bool,
        actor: &ActorContext,
    ) -> Result<StartOAuthResponse> {
        let ResolvedAuthScope { scope, owner, .. } = self.resolve_scope(actor, personal)?;
        self.prune_expired_flows().await;

        let flow_id = Uuid::new_v4().to_string();

        match provider {
            ProviderAuthKind::GithubCopilot => {
                let resp = self
                    .http
                    .post("https://github.com/login/device/code")
                    .header("Accept", "application/json")
                    .form(&[
                        ("client_id", GITHUB_COPILOT_CLIENT_ID),
                        ("scope", "read:user"),
                    ])
                    .send()
                    .await
                    .map_err(|e| {
                        BurlError::Agent(format!("failed to start GitHub Copilot device login: {e}"))
                    })?;

                if !resp.status().is_success() {
                    let body = resp.text().await.unwrap_or_default();
                    return Err(BurlError::Agent(format!(
                        "GitHub device code request failed: {}",
                        body.chars().take(240).collect::<String>()
                    )));
                }
                let val: Value = resp.json().await.map_err(|e| {
                    BurlError::Agent(format!("invalid GitHub device code response: {e}"))
                })?;

                let device_code = val
                    .get("device_code")
                    .and_then(Value::as_str)
                    .ok_or_else(|| BurlError::Agent("GitHub response missing device_code".into()))?
                    .to_string();
                let user_code = val
                    .get("user_code")
                    .and_then(Value::as_str)
                    .ok_or_else(|| BurlError::Agent("GitHub response missing user_code".into()))?
                    .to_string();
                let verification_uri = val
                    .get("verification_uri")
                    .and_then(Value::as_str)
                    .unwrap_or("https://github.com/login/device")
                    .to_string();
                let expires_in = val
                    .get("expires_in")
                    .and_then(Value::as_u64)
                    .unwrap_or(900)
                    .clamp(60, 1800);
                let interval = val
                    .get("interval")
                    .and_then(Value::as_u64)
                    .unwrap_or(5)
                    .clamp(3, 30);

                self.pending_flows.write().await.insert(
                    flow_id.clone(),
                    PendingOAuthFlow {
                        personal,
                        owner,
                        actor_user_id: actor.user_id,
                        kind: PendingOAuthFlowKind::GithubDevice { device_code },
                        expires_at: Utc::now() + ChronoDuration::seconds(expires_in as i64),
                    },
                );

                Ok(StartOAuthResponse {
                    flow_id,
                    provider,
                    scope,
                    kind: "device_code".to_string(),
                    verification_uri: Some(verification_uri),
                    user_code: Some(user_code),
                    authorize_url: None,
                    interval_secs: Some(interval),
                    expires_in_secs: Some(expires_in),
                    instructions:
                        "Open the GitHub verification page, enter the code above, and authorize GitHub Copilot. Burl will detect completion automatically."
                            .to_string(),
                })
            }

            ProviderAuthKind::Openai => {
                let resp = self
                    .http
                    .post("https://auth.openai.com/api/accounts/deviceauth/usercode")
                    .header("Accept", "application/json")
                    .json(&json!({ "client_id": OPENAI_CODEX_CLIENT_ID }))
                    .send()
                    .await
                    .map_err(|e| {
                        BurlError::Agent(format!(
                            "failed to start OpenAI Codex device login: {e}. You can also use Interactive CLI Login or Import auth.json."
                        ))
                    })?;

                if !resp.status().is_success() {
                    let status = resp.status();
                    let body = resp.text().await.unwrap_or_default();
                    return Err(BurlError::Agent(format!(
                        "OpenAI device auth returned HTTP {}: {}. Try Interactive CLI Login (`codex login --device-auth`) or Import `auth.json`.",
                        status.as_u16(),
                        body.chars().take(200).collect::<String>()
                    )));
                }
                let val: Value = resp.json().await.map_err(|e| {
                    BurlError::Agent(format!("invalid OpenAI device auth response: {e}"))
                })?;

                let device_auth_id = val
                    .get("device_auth_id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        BurlError::Agent("OpenAI response missing device_auth_id".into())
                    })?
                    .to_string();
                let user_code = val
                    .get("user_code")
                    .or_else(|| val.get("usercode"))
                    .and_then(Value::as_str)
                    .ok_or_else(|| BurlError::Agent("OpenAI response missing user_code".into()))?
                    .to_string();
                let interval = val
                    .get("interval")
                    .and_then(|v| {
                        v.as_u64()
                            .or_else(|| v.as_str().and_then(|s| s.parse::<u64>().ok()))
                    })
                    .unwrap_or(5)
                    .clamp(3, 30);
                let expires_in = 900u64;

                self.pending_flows.write().await.insert(
                    flow_id.clone(),
                    PendingOAuthFlow {
                        personal,
                        owner,
                        actor_user_id: actor.user_id,
                        kind: PendingOAuthFlowKind::OpenAiDevice {
                            device_auth_id,
                            user_code: user_code.clone(),
                        },
                        expires_at: Utc::now() + ChronoDuration::seconds(expires_in as i64),
                    },
                );

                Ok(StartOAuthResponse {
                    flow_id,
                    provider,
                    scope,
                    kind: "device_code".to_string(),
                    verification_uri: Some("https://auth.openai.com/codex/device".to_string()),
                    user_code: Some(user_code),
                    authorize_url: None,
                    interval_secs: Some(interval),
                    expires_in_secs: Some(expires_in),
                    instructions:
                        "Open the OpenAI device sign-in page, enter the code above, and sign in with your ChatGPT Plus / Pro / Team account. Burl will save `.codex/auth.json` to shared storage automatically."
                            .to_string(),
                })
            }

            ProviderAuthKind::Claude => {
                let code_verifier = random_urlsafe_token(32)?;
                let challenge_hash = digest(&SHA256, code_verifier.as_bytes());
                let code_challenge = URL_SAFE_NO_PAD.encode(challenge_hash.as_ref());
                let state = random_urlsafe_token(24)?;

                let authorize_url = format!(
                    "https://claude.ai/oauth/authorize?code=true&client_id={}&response_type=code&redirect_uri={}&scope={}&code_challenge={}&code_challenge_method=S256&state={}",
                    percent_encode_component(CLAUDE_CODE_CLIENT_ID),
                    percent_encode_component(CLAUDE_CODE_REDIRECT_URI),
                    percent_encode_component(CLAUDE_CODE_SCOPES),
                    percent_encode_component(&code_challenge),
                    percent_encode_component(&state),
                );

                self.pending_flows.write().await.insert(
                    flow_id.clone(),
                    PendingOAuthFlow {
                        personal,
                        owner,
                        actor_user_id: actor.user_id,
                        kind: PendingOAuthFlowKind::ClaudePkce {
                            code_verifier,
                            state,
                        },
                        expires_at: Utc::now() + ChronoDuration::minutes(15),
                    },
                );

                Ok(StartOAuthResponse {
                    flow_id,
                    provider,
                    scope,
                    kind: "pkce_code_paste".to_string(),
                    verification_uri: None,
                    user_code: None,
                    authorize_url: Some(authorize_url),
                    interval_secs: None,
                    expires_in_secs: Some(900),
                    instructions:
                        "Open the Anthropic sign-in page, authorize your Claude Pro / Max account, then copy the authorization code shown on the callback page and paste it below."
                            .to_string(),
                })
            }

            _ => Err(BurlError::InvalidRequest(format!(
                "built-in Web OAuth is not available for '{}'; use Interactive CLI Login or Credentials JSON import",
                provider.display_name()
            ))),
        }
    }

    pub async fn poll_web_oauth(
        &self,
        flow_id: &str,
        actor: &ActorContext,
    ) -> Result<PollOAuthResponse> {
        let flow = {
            let map = self.pending_flows.read().await;
            map.get(flow_id).cloned()
        };
        let Some(flow) = flow else {
            return Ok(PollOAuthResponse {
                status: "expired".to_string(),
                account: None,
                error: Some("OAuth session expired or not found; start a new sign-in.".to_string()),
            });
        };

        if flow.actor_user_id != actor.user_id && !actor.role.can_manage_system() {
            return Err(BurlError::Forbidden(
                "cannot poll another user's OAuth flow".to_string(),
            ));
        }

        if Utc::now() > flow.expires_at {
            self.pending_flows.write().await.remove(flow_id);
            return Ok(PollOAuthResponse {
                status: "expired".to_string(),
                account: None,
                error: Some("Device authorization code expired; please start again.".to_string()),
            });
        }

        let (scope, subpath) = scope_and_subpath_from_owner(flow.personal, flow.owner.as_ref())?;

        match flow.kind {
            PendingOAuthFlowKind::GithubDevice { device_code } => {
                let resp = self
                    .http
                    .post("https://github.com/login/oauth/access_token")
                    .header("Accept", "application/json")
                    .form(&[
                        ("client_id", GITHUB_COPILOT_CLIENT_ID),
                        ("device_code", device_code.as_str()),
                        ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                    ])
                    .send()
                    .await
                    .map_err(|e| BurlError::Agent(format!("GitHub token poll failed: {e}")))?;

                let val: Value = resp
                    .json()
                    .await
                    .map_err(|e| BurlError::Agent(format!("invalid GitHub poll JSON: {e}")))?;

                if let Some(err_code) = val.get("error").and_then(Value::as_str) {
                    return match err_code {
                        "authorization_pending" | "slow_down" => Ok(PollOAuthResponse {
                            status: "pending".to_string(),
                            account: None,
                            error: None,
                        }),
                        "expired_token" | "access_denied" => {
                            self.pending_flows.write().await.remove(flow_id);
                            Ok(PollOAuthResponse {
                                status: "expired".to_string(),
                                account: None,
                                error: Some(
                                    val.get("error_description")
                                        .and_then(Value::as_str)
                                        .unwrap_or(err_code)
                                        .to_string(),
                                ),
                            })
                        }
                        other => Ok(PollOAuthResponse {
                            status: "error".to_string(),
                            account: None,
                            error: Some(
                                val.get("error_description")
                                    .and_then(Value::as_str)
                                    .unwrap_or(other)
                                    .to_string(),
                            ),
                        }),
                    };
                }

                let access_token = val
                    .get("access_token")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        BurlError::Agent("GitHub OAuth response missing access_token".into())
                    })?
                    .to_string();

                let username = self.fetch_github_login(&access_token).await;
                let account = self
                    .store_github_copilot_token(
                        scope,
                        &subpath,
                        flow.owner,
                        ProviderAuthMethod::OauthDevice,
                        &access_token,
                        username,
                    )
                    .await?;

                self.pending_flows.write().await.remove(flow_id);
                Ok(PollOAuthResponse {
                    status: "completed".to_string(),
                    account: Some(account),
                    error: None,
                })
            }

            PendingOAuthFlowKind::OpenAiDevice {
                device_auth_id,
                user_code,
            } => {
                let resp = self
                    .http
                    .post("https://auth.openai.com/api/accounts/deviceauth/token")
                    .header("Accept", "application/json")
                    .json(&json!({
                        "device_auth_id": device_auth_id,
                        "user_code": user_code,
                    }))
                    .send()
                    .await
                    .map_err(|e| BurlError::Agent(format!("OpenAI device poll failed: {e}")))?;

                let status_code = resp.status();
                if status_code.as_u16() == 403 || status_code.as_u16() == 404 {
                    return Ok(PollOAuthResponse {
                        status: "pending".to_string(),
                        account: None,
                        error: None,
                    });
                }
                if !status_code.is_success() {
                    let body = resp.text().await.unwrap_or_default();
                    return Ok(PollOAuthResponse {
                        status: "error".to_string(),
                        account: None,
                        error: Some(format!(
                            "OpenAI device poll HTTP {}: {}",
                            status_code.as_u16(),
                            body.chars().take(200).collect::<String>()
                        )),
                    });
                }

                let auth_val: Value = resp.json().await.map_err(|e| {
                    BurlError::Agent(format!("invalid OpenAI device token response: {e}"))
                })?;

                let auth_code = auth_val
                    .get("authorization_code")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        BurlError::Agent("OpenAI response missing authorization_code".into())
                    })?;
                let code_verifier = auth_val
                    .get("code_verifier")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        BurlError::Agent("OpenAI response missing code_verifier".into())
                    })?;

                let token_resp = self
                    .http
                    .post("https://auth.openai.com/oauth/token")
                    .header("Accept", "application/json")
                    .form(&[
                        ("grant_type", "authorization_code"),
                        ("code", auth_code),
                        ("redirect_uri", "https://auth.openai.com/deviceauth/callback"),
                        ("client_id", OPENAI_CODEX_CLIENT_ID),
                        ("code_verifier", code_verifier),
                    ])
                    .send()
                    .await
                    .map_err(|e| BurlError::Agent(format!("OpenAI token exchange failed: {e}")))?;

                if !token_resp.status().is_success() {
                    let st = token_resp.status();
                    let body = token_resp.text().await.unwrap_or_default();
                    return Ok(PollOAuthResponse {
                        status: "error".to_string(),
                        account: None,
                        error: Some(format!(
                            "OpenAI token exchange HTTP {}: {}",
                            st.as_u16(),
                            body.chars().take(200).collect::<String>()
                        )),
                    });
                }

                let tok_val: Value = token_resp.json().await.map_err(|e| {
                    BurlError::Agent(format!("invalid OpenAI token JSON: {e}"))
                })?;

                let id_token = tok_val
                    .get("id_token")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let access_token = tok_val
                    .get("access_token")
                    .and_then(Value::as_str)
                    .ok_or_else(|| BurlError::Agent("OpenAI token response missing access_token".into()))?;
                let refresh_token = tok_val
                    .get("refresh_token")
                    .and_then(Value::as_str)
                    .unwrap_or_default();

                let jwt_meta = parse_jwt_claims_unverified(id_token);
                let email = jwt_meta
                    .as_ref()
                    .and_then(|c| c.get("email").and_then(Value::as_str))
                    .map(ToString::to_string);
                let account_id = jwt_meta
                    .as_ref()
                    .and_then(|c| {
                        c.pointer("/https:~1~1api.openai.com~1auth/chatgpt_account_id")
                            .or_else(|| c.get("sub"))
                            .and_then(Value::as_str)
                    })
                    .map(ToString::to_string);
                let plan = jwt_meta
                    .as_ref()
                    .and_then(|c| {
                        c.pointer("/https:~1~1api.openai.com~1auth/chatgpt_plan_type")
                            .and_then(Value::as_str)
                    })
                    .map(|p| format!("ChatGPT {p}"));
                let expires_at = tok_val
                    .get("expires_in")
                    .and_then(Value::as_i64)
                    .map(|secs| Utc::now() + ChronoDuration::seconds(secs));

                let codex_auth = json!({
                    "auth_mode": "chatgpt",
                    "OPENAI_API_KEY": Value::Null,
                    "tokens": {
                        "id_token": id_token,
                        "access_token": access_token,
                        "refresh_token": refresh_token,
                        "account_id": account_id,
                    },
                    "last_refresh": Utc::now().to_rfc3339(),
                });
                let pretty = serde_json::to_string_pretty(&codex_auth).unwrap_or_default();
                let mut files = BTreeMap::new();
                files.insert(".codex/auth.json".to_string(), format!("{pretty}\n"));

                let account = self
                    .save_account_credentials(
                        ProviderAuthKind::Openai,
                        scope,
                        &subpath,
                        flow.owner,
                        ProviderAuthMethod::OauthDevice,
                        email,
                        plan.or_else(|| Some("ChatGPT subscription".to_string())),
                        expires_at,
                        files,
                        BTreeMap::new(),
                    )
                    .await?;

                self.pending_flows.write().await.remove(flow_id);
                Ok(PollOAuthResponse {
                    status: "completed".to_string(),
                    account: Some(account),
                    error: None,
                })
            }

            PendingOAuthFlowKind::ClaudePkce { .. } => Err(BurlError::InvalidRequest(
                "Claude OAuth PKCE flow uses POST /complete with the authorization code rather than polling".to_string(),
            )),
        }
    }

    pub async fn complete_web_oauth(
        &self,
        flow_id: &str,
        raw_code: &str,
        actor: &ActorContext,
    ) -> Result<ProviderAccountPublic> {
        let flow = {
            let map = self.pending_flows.read().await;
            map.get(flow_id).cloned()
        }
        .ok_or_else(|| {
            BurlError::InvalidRequest(
                "OAuth session expired or not found; start a new sign-in.".to_string(),
            )
        })?;

        if flow.actor_user_id != actor.user_id && !actor.role.can_manage_system() {
            return Err(BurlError::Forbidden(
                "cannot complete another user's OAuth flow".to_string(),
            ));
        }

        if Utc::now() > flow.expires_at {
            self.pending_flows.write().await.remove(flow_id);
            return Err(BurlError::InvalidRequest(
                "OAuth sign-in session expired; please start again.".to_string(),
            ));
        }

        let (scope, subpath) = scope_and_subpath_from_owner(flow.personal, flow.owner.as_ref())?;

        match flow.kind {
            PendingOAuthFlowKind::ClaudePkce {
                code_verifier,
                state,
            } => {
                let (code, pasted_state) = parse_claude_oauth_code_input(raw_code)?;
                if let Some(st) = pasted_state.as_deref() {
                    if st != state {
                        return Err(BurlError::InvalidRequest(
                            "OAuth state mismatch; start a fresh Claude sign-in.".to_string(),
                        ));
                    }
                }

                let resp = self
                    .http
                    .post("https://console.anthropic.com/v1/oauth/token")
                    .header("Content-Type", "application/json")
                    .header("Accept", "application/json")
                    .json(&json!({
                        "grant_type": "authorization_code",
                        "client_id": CLAUDE_CODE_CLIENT_ID,
                        "code": code,
                        "state": state,
                        "redirect_uri": CLAUDE_CODE_REDIRECT_URI,
                        "code_verifier": code_verifier,
                    }))
                    .send()
                    .await
                    .map_err(|e| {
                        BurlError::Agent(format!(
                            "Anthropic OAuth token exchange failed: {e}. You can also paste a `claude setup-token` or use Interactive CLI Login."
                        ))
                    })?;

                if !resp.status().is_success() {
                    let status = resp.status();
                    let body = resp.text().await.unwrap_or_default();
                    return Err(BurlError::Agent(format!(
                        "Anthropic OAuth exchange returned HTTP {}: {}. Try `claude setup-token` or Interactive CLI Login.",
                        status.as_u16(),
                        body.chars().take(240).collect::<String>()
                    )));
                }

                let val: Value = resp.json().await.map_err(|e| {
                    BurlError::Agent(format!("invalid Anthropic OAuth JSON: {e}"))
                })?;

                let access_token = val
                    .get("access_token")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        BurlError::Agent("Anthropic response missing access_token".into())
                    })?;
                let refresh_token = val
                    .get("refresh_token")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let expires_in = val
                    .get("expires_in")
                    .and_then(Value::as_i64)
                    .unwrap_or(28_800);
                let expires_at = Utc::now() + ChronoDuration::seconds(expires_in);
                let expires_at_ms = expires_at.timestamp_millis();

                let email = val
                    .pointer("/account/email_address")
                    .or_else(|| val.pointer("/organization/name"))
                    .and_then(Value::as_str)
                    .map(ToString::to_string);
                let sub_type = val
                    .get("subscription_type")
                    .or_else(|| val.pointer("/organization/organization_type"))
                    .and_then(Value::as_str)
                    .map(ToString::to_string)
                    .or_else(|| Some("Claude subscription".to_string()));

                let creds_json = json!({
                    "claudeAiOauth": {
                        "accessToken": access_token,
                        "refreshToken": refresh_token,
                        "expiresAt": expires_at_ms,
                        "scopes": CLAUDE_CODE_SCOPES.split_whitespace().collect::<Vec<_>>(),
                        "subscriptionType": sub_type,
                    }
                });
                let pretty = serde_json::to_string_pretty(&creds_json).unwrap_or_default();
                let mut files = BTreeMap::new();
                files.insert(".claude/.credentials.json".to_string(), format!("{pretty}\n"));

                let account = self
                    .save_account_credentials(
                        ProviderAuthKind::Claude,
                        scope,
                        &subpath,
                        flow.owner,
                        ProviderAuthMethod::OauthPkce,
                        email,
                        sub_type,
                        Some(expires_at),
                        files,
                        BTreeMap::new(),
                    )
                    .await?;

                self.pending_flows.write().await.remove(flow_id);
                Ok(account)
            }
            _ => Err(BurlError::InvalidRequest(
                "this OAuth flow uses polling rather than manual code completion".to_string(),
            )),
        }
    }

    async fn fetch_github_login(&self, token: &str) -> Option<String> {
        let resp = self
            .http
            .get("https://api.github.com/user")
            .bearer_auth(token)
            .header("Accept", "application/vnd.github+json")
            .send()
            .await
            .ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let val: Value = resp.json().await.ok()?;
        val.get("login")
            .and_then(Value::as_str)
            .map(ToString::to_string)
    }

    async fn store_github_copilot_token(
        &self,
        scope: String,
        subpath: &str,
        owner: Option<(Uuid, String)>,
        method: ProviderAuthMethod,
        token: &str,
        username: Option<String>,
    ) -> Result<ProviderAccountPublic> {
        let hosts = json!({
            "github.com": {
                "user": username.clone().unwrap_or_else(|| "copilot-user".to_string()),
                "oauth_token": token,
                "githubAppId": GITHUB_COPILOT_CLIENT_ID,
            }
        });
        let apps = json!({
            format!("github.com:{GITHUB_COPILOT_CLIENT_ID}"): {
                "user": username.clone().unwrap_or_else(|| "copilot-user".to_string()),
                "oauth_token": token,
                "githubAppId": GITHUB_COPILOT_CLIENT_ID,
            }
        });
        let mut files = BTreeMap::new();
        files.insert(
            ".config/github-copilot/hosts.json".to_string(),
            format!("{}\n", serde_json::to_string_pretty(&hosts).unwrap_or_default()),
        );
        files.insert(
            ".config/github-copilot/apps.json".to_string(),
            format!("{}\n", serde_json::to_string_pretty(&apps).unwrap_or_default()),
        );
        self.save_account_credentials(
            ProviderAuthKind::GithubCopilot,
            scope,
            subpath,
            owner,
            method,
            username,
            Some("GitHub Copilot".to_string()),
            None,
            files,
            BTreeMap::new(),
        )
        .await
    }

    // -----------------------------------------------------------------------
    // Direct Token / Credentials JSON Import
    // -----------------------------------------------------------------------

    pub async fn import_account(
        &self,
        provider: ProviderAuthKind,
        req: ImportProviderAccountRequest,
        actor: &ActorContext,
    ) -> Result<ProviderAccountPublic> {
        let ResolvedAuthScope {
            scope,
            subpath,
            owner,
        } = self.resolve_scope(actor, req.personal)?;
        let label_override = req
            .account_label
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);

        match req.mode.trim().to_ascii_lowercase().as_str() {
            "token" => {
                let raw_token = req
                    .token
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        BurlError::InvalidRequest("OAuth token cannot be empty".to_string())
                    })?;
                if raw_token.contains('\0') || raw_token.contains('\n') || raw_token.contains('\r')
                {
                    return Err(BurlError::InvalidRequest(
                        "OAuth token cannot contain newlines or control characters".to_string(),
                    ));
                }

                match provider {
                    ProviderAuthKind::Claude => {
                        let mut env_secrets = BTreeMap::new();
                        env_secrets.insert(
                            "CLAUDE_CODE_OAUTH_TOKEN".to_string(),
                            raw_token.to_string(),
                        );
                        self.save_account_credentials(
                            provider,
                            scope,
                            &subpath,
                            owner,
                            ProviderAuthMethod::OauthToken,
                            label_override.or_else(|| Some("Claude setup-token".to_string())),
                            Some("Claude subscription".to_string()),
                            None,
                            BTreeMap::new(),
                            env_secrets,
                        )
                        .await
                    }
                    ProviderAuthKind::GithubCopilot => {
                        let login = self.fetch_github_login(raw_token).await;
                        self.store_github_copilot_token(
                            scope,
                            &subpath,
                            owner,
                            ProviderAuthMethod::OauthToken,
                            raw_token,
                            label_override.or(login),
                        )
                        .await
                    }
                    _ => Err(BurlError::InvalidRequest(format!(
                        "token paste mode is not supported for '{}'; use Credentials JSON import or Interactive CLI Login",
                        provider.display_name()
                    ))),
                }
            }
            "json" => {
                let raw_json = req
                    .credentials_json
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        BurlError::InvalidRequest("credentials_json cannot be empty".to_string())
                    })?;
                if raw_json.len() > 256 * 1024 {
                    return Err(BurlError::InvalidRequest(
                        "credentials JSON exceeds 256 KB limit".to_string(),
                    ));
                }
                let parsed: Value = serde_json::from_str(raw_json).map_err(|e| {
                    BurlError::InvalidRequest(format!("invalid credentials JSON: {e}"))
                })?;
                if !parsed.is_object() {
                    return Err(BurlError::InvalidRequest(
                        "credentials JSON must be a JSON object".to_string(),
                    ));
                }

                let pretty = serde_json::to_string_pretty(&parsed)
                    .map_err(|e| BurlError::Store(format!("format JSON failed: {e}")))?;
                let (detected_label, detected_sub, detected_exp) =
                    inspect_credential_metadata(provider, &parsed);

                let mut files = BTreeMap::new();
                files.insert(
                    provider.primary_json_rel_path().to_string(),
                    format!("{pretty}\n"),
                );

                self.save_account_credentials(
                    provider,
                    scope,
                    &subpath,
                    owner,
                    ProviderAuthMethod::CredentialsJson,
                    label_override.or(detected_label),
                    detected_sub,
                    detected_exp,
                    files,
                    BTreeMap::new(),
                )
                .await
            }
            other => Err(BurlError::InvalidRequest(format!(
                "unsupported import mode '{other}' (expected 'token' or 'json')"
            ))),
        }
    }

    // -----------------------------------------------------------------------
    // Disk Sync (after Interactive CLI Login or Token Refresh during Jobs)
    // -----------------------------------------------------------------------

    pub async fn sync_account_from_disk(
        &self,
        provider: ProviderAuthKind,
        personal: bool,
        actor: &ActorContext,
    ) -> Result<ProviderAccountPublic> {
        let ResolvedAuthScope {
            scope,
            subpath,
            owner,
        } = self.resolve_scope(actor, personal)?;
        self.sync_provider_scope_from_disk(provider, &scope, &subpath, owner)
            .await
    }

    pub async fn sync_provider_scope_from_disk(
        &self,
        provider: ProviderAuthKind,
        scope: &str,
        subpath: &str,
        owner: Option<(Uuid, String)>,
    ) -> Result<ProviderAccountPublic> {
        let base = self.scope_dir(subpath)?;
        let owner_uid = owner.as_ref().map(|(u, _)| *u);
        let owner_name = owner.as_ref().map(|(_, n)| n.clone());
        let id = Self::record_id(provider, owner_uid);

        let existing = self
            .store
            .get_setting(NS_PROVIDER_ACCOUNTS, &id)
            .await?
            .and_then(|s| serde_json::from_str::<ProviderAccountStored>(&s).ok());

        let mut files_plain = BTreeMap::new();
        let mut detected_label: Option<String> = None;
        let mut detected_sub: Option<String> = None;
        let mut detected_exp: Option<DateTime<Utc>> = None;

        for rel in provider.credential_rel_paths() {
            let full = base.join(rel);
            if full.is_file() {
                if let Ok(content) = std::fs::read_to_string(&full) {
                    if !content.trim().is_empty() && content.len() <= 512 * 1024 {
                        if let Ok(val) = serde_json::from_str::<Value>(&content) {
                            let (lbl, sub, exp) = inspect_credential_metadata(provider, &val);
                            if detected_label.is_none() {
                                detected_label = lbl;
                            }
                            if detected_sub.is_none() {
                                detected_sub = sub;
                            }
                            if detected_exp.is_none() {
                                detected_exp = exp;
                            }
                        }
                        files_plain.insert((*rel).to_string(), content);
                    }
                }
            }
        }

        if files_plain.is_empty() {
            // No files found on disk; return current DB state (e.g. env-token only or disconnected).
            return Ok(self.build_public_view(
                provider,
                scope,
                owner_uid,
                owner_name,
                existing.as_ref(),
                Vec::new(),
            ));
        }

        // Preserve any existing env_secrets (e.g. CLAUDE_CODE_OAUTH_TOKEN)
        let mut env_secrets_plain = BTreeMap::new();
        if let Some(ref ex) = existing {
            for (k, enc) in &ex.env_secrets_enc {
                if let Ok(plain) = self
                    .settings
                    .decrypt_secret_with_aad(enc, NS_PROVIDER_ACCOUNTS, &ex.id)
                {
                    env_secrets_plain.insert(k.clone(), plain);
                }
            }
        }

        let auth_method = existing
            .as_ref()
            .map(|e| e.auth_method)
            .unwrap_or(ProviderAuthMethod::CliLogin);
        let account_label = detected_label.or_else(|| existing.as_ref().and_then(|e| e.account_label.clone()));
        let subscription_type =
            detected_sub.or_else(|| existing.as_ref().and_then(|e| e.subscription_type.clone()));
        let expires_at = detected_exp.or_else(|| existing.as_ref().and_then(|e| e.expires_at));

        self.save_account_credentials(
            provider,
            scope.to_string(),
            subpath,
            owner,
            auth_method,
            account_label,
            subscription_type,
            expires_at,
            files_plain,
            env_secrets_plain,
        )
        .await
    }

    /// Background sync invoked after a job completes to capture any OAuth token refreshes
    /// written by the CLI back into encrypted DB storage & `SecretRedactor`.
    pub async fn sync_after_job(
        &self,
        agent: AgentKind,
        plugin_id: Option<&str>,
        auth_subpath: &str,
        owner_user_id: Option<Uuid>,
        owner_name: Option<String>,
    ) {
        let Ok(subpath) = validate_auth_subpath(auth_subpath) else {
            return;
        };
        let (scope, owner) = if subpath == "shared" {
            ("shared", None)
        } else {
            let Some(uid) = owner_user_id else {
                return;
            };
            ("personal", Some((uid, owner_name.unwrap_or_else(|| "User".to_string()))))
        };

        let mut providers_to_check = Vec::new();
        if let Some(primary) = ProviderAuthKind::for_job(agent, plugin_id) {
            providers_to_check.push(primary);
        } else {
            providers_to_check.extend_from_slice(ProviderAuthKind::all());
        }

        for p in providers_to_check {
            if !self.scan_disk_files(&subpath, p).is_empty() {
                if let Err(e) = self
                    .sync_provider_scope_from_disk(p, scope, &subpath, owner.clone())
                    .await
                {
                    debug!(provider = %p, error = %e, "post-job provider auth sync skipped");
                }
            }
        }
    }

    pub async fn delete_account(
        &self,
        provider: ProviderAuthKind,
        personal: bool,
        actor: &ActorContext,
    ) -> Result<bool> {
        let ResolvedAuthScope { subpath, owner, .. } = self.resolve_scope(actor, personal)?;
        let owner_uid = owner.map(|(u, _)| u);
        let id = Self::record_id(provider, owner_uid);

        let deleted_db = self
            .store
            .delete_setting(NS_PROVIDER_ACCOUNTS, &id)
            .await?;

        let mut deleted_file = false;
        if let Ok(base) = self.scope_dir(&subpath) {
            for rel in provider.credential_rel_paths() {
                let p = base.join(rel);
                if p.is_file() && std::fs::remove_file(&p).is_ok() {
                    deleted_file = true;
                }
            }
        }

        Ok(deleted_db || deleted_file)
    }

    // -----------------------------------------------------------------------
    // Interactive CLI Login Plan
    // -----------------------------------------------------------------------

    pub async fn build_cli_login_plan(
        &self,
        provider: ProviderAuthKind,
        personal: bool,
        variant: Option<&str>,
        actor: &ActorContext,
    ) -> Result<CliLoginPlan> {
        let ResolvedAuthScope { subpath, owner, .. } = self.resolve_scope(actor, personal)?;
        let scope_dir = self.scope_dir(&subpath)?;
        ensure_private_dir(&scope_dir)?;
        prepare_scope_subdirs(&scope_dir)?;

        let (default_prog, default_args) = provider.default_cli_login(variant);
        let mut program = default_prog.to_string();

        // Respect configured binary override in Settings -> Runtimes for built-in CLI tools
        if let Some(agent_kind) = match provider {
            ProviderAuthKind::Claude => Some(AgentKind::ClaudeCode),
            ProviderAuthKind::Opencode => Some(AgentKind::OpenCode),
            ProviderAuthKind::Pi => Some(AgentKind::Pi),
            ProviderAuthKind::Antigravity => Some(AgentKind::Antigravity),
            _ => None,
        } {
            if let Some(rt) = self.settings.resolve_runtime_config(agent_kind).await {
                if let Some(bin) = rt.binary_path.as_deref().map(str::trim).filter(|s| !s.is_empty())
                {
                    program = bin.to_string();
                }
            }
        }

        if !self.is_containerized_runner() && !find_executable_on_path(&program) {
            return Err(BurlError::Agent(format!(
                "CLI binary '{program}' not found on PATH. Install `{program}` on the server or use built-in Web OAuth / Token Import."
            )));
        }

        let env_root = if self.is_containerized_runner() {
            "/burl-auth".to_string()
        } else {
            scope_dir.display().to_string()
        };

        let mut env = build_auth_env_vars(&env_root, self.is_containerized_runner() || provider == ProviderAuthKind::Antigravity);
        env.insert("NO_BROWSER".to_string(), "true".to_string());
        env.insert("BROWSER".to_string(), "echo".to_string());

        Ok(CliLoginPlan {
            provider,
            program,
            args: default_args.into_iter().map(ToString::to_string).collect(),
            env,
            auth_subpath: subpath,
            scope_dir,
            personal,
            owner,
        })
    }

    // -----------------------------------------------------------------------
    // Job Execution Integration
    // -----------------------------------------------------------------------

    /// Resolves the active provider auth scope and environment variables for a job.
    ///
    /// Precedence:
    /// 1. If the job's owner has a personal account connected for the job's provider/CLI, use `users/<uid>`.
    /// 2. Else if a shared team account is connected (for that provider or in general), use `shared`.
    /// 3. Else if the job's owner has any personal account connected, use `users/<uid>`.
    /// 4. In containerized/K8s modes, always fall back to `shared` so `/burl-auth` is mounted as a writable home.
    ///    In local mode, only inject tool-specific env overrides when credentials actually exist in Burl storage
    ///    so pre-existing host `~/.claude` / `~/.codex` logins continue working untouched.
    pub async fn prepare_job_auth(
        &self,
        agent: AgentKind,
        plugin_id: Option<&str>,
        created_by: Option<Uuid>,
        is_containerized: bool,
    ) -> JobAuthEnv {
        let rows = self
            .store
            .list_settings(NS_PROVIDER_ACCOUNTS)
            .await
            .unwrap_or_default();
        let all_records: Vec<ProviderAccountStored> = rows
            .into_iter()
            .filter_map(|(_, raw)| serde_json::from_str(&raw).ok())
            .collect();

        let target_provider = ProviderAuthKind::for_job(agent, plugin_id);

        let user_subpath = created_by.map(|uid| format!("users/{uid}"));
        let user_has_target = match (created_by, target_provider) {
            (Some(uid), Some(tp)) => {
                let id = Self::record_id(tp, Some(uid));
                all_records.iter().any(|r| r.id == id)
                    || user_subpath
                        .as_deref()
                        .is_some_and(|sp| !self.scan_disk_files(sp, tp).is_empty())
            }
            _ => false,
        };
        let shared_has_target = match target_provider {
            Some(tp) => {
                let id = Self::record_id(tp, None);
                all_records.iter().any(|r| r.id == id)
                    || !self.scan_disk_files("shared", tp).is_empty()
            }
            None => false,
        };
        let user_has_any = created_by.is_some_and(|uid| {
            all_records.iter().any(|r| r.owner_user_id == Some(uid))
                || user_subpath.as_deref().is_some_and(|sp| {
                    ProviderAuthKind::all()
                        .iter()
                        .any(|&p| !self.scan_disk_files(sp, p).is_empty())
                })
        });
        let shared_has_any = all_records.iter().any(|r| r.owner_user_id.is_none())
            || ProviderAuthKind::all()
                .iter()
                .any(|&p| !self.scan_disk_files("shared", p).is_empty());

        let selected_subpath: Option<String> = if user_has_target {
            user_subpath.clone()
        } else if shared_has_target {
            Some("shared".to_string())
        } else if user_has_any {
            user_subpath.clone()
        } else if shared_has_any || is_containerized {
            Some("shared".to_string())
        } else {
            None
        };

        let Some(subpath) = selected_subpath else {
            return JobAuthEnv {
                auth_subpath: None,
                env_vars: BTreeMap::new(),
            };
        };

        // Ensure DB-backed records for the selected scope are materialized on disk
        let selected_owner_uid = subpath
            .strip_prefix("users/")
            .and_then(|s| Uuid::parse_str(s).ok());
        let scoped_records: Vec<&ProviderAccountStored> = all_records
            .iter()
            .filter(|r| r.owner_user_id == selected_owner_uid)
            .collect();

        if let Ok(dir) = self.scope_dir(&subpath) {
            let _ = ensure_private_dir(&dir);
            let _ = prepare_scope_subdirs(&dir);
        }
        for rec in &scoped_records {
            if let Err(e) = self.materialize_record_to_disk(rec, &subpath, false) {
                warn!(account = %rec.id, error = %e, "failed materializing provider auth to shared storage");
            }
        }

        let mut env_vars = BTreeMap::new();

        if is_containerized {
            env_vars.insert("BURL_AUTH_SUBPATH".to_string(), subpath.clone());
            // Do NOT force `HOME=/burl-auth`: the container/K8s runner sets `HOME=/home/burl`
            // when the user's persistent virtual home drive is mounted (falling back to `/burl-auth`
            // when `--ephemeral-job-home` is enabled). That way a user falling back to `shared` team
            // provider credentials keeps their own isolated `/home/burl` as `$HOME`.
            for (k, v) in build_auth_env_vars("/burl-auth", false) {
                env_vars.insert(k, v);
            }
            if created_by.is_some() && subpath == "shared" {
                env_vars.insert("XDG_CACHE_HOME".to_string(), "/home/burl/.cache".to_string());
                env_vars.insert(
                    "XDG_STATE_HOME".to_string(),
                    "/home/burl/.local/state".to_string(),
                );
            }
        } else if let Ok(dir) = self.scope_dir(&subpath) {
            let root_str = dir.display().to_string();
            env_vars.insert("BURL_AUTH_DIR".to_string(), root_str.clone());

            // In local mode, only override tool-specific config dirs for providers that actually
            // have saved credentials in Burl's shared storage (leaving unconfigured host CLIs intact).
            let has_provider = |p: ProviderAuthKind| -> bool {
                scoped_records.iter().any(|r| r.provider == p && !r.files_enc.is_empty())
                    || !self.scan_disk_files(&subpath, p).is_empty()
            };

            if has_provider(ProviderAuthKind::Claude) {
                env_vars.insert(
                    "CLAUDE_CONFIG_DIR".to_string(),
                    format!("{root_str}/.claude"),
                );
            }
            if has_provider(ProviderAuthKind::Openai) {
                env_vars.insert("CODEX_HOME".to_string(), format!("{root_str}/.codex"));
            }
            if has_provider(ProviderAuthKind::Google) {
                env_vars.insert("GEMINI_CLI_HOME".to_string(), root_str.clone());
            }
            if has_provider(ProviderAuthKind::Pi) {
                env_vars.insert(
                    "PI_CODING_AGENT_DIR".to_string(),
                    format!("{root_str}/.pi/agent"),
                );
            }
            if has_provider(ProviderAuthKind::Opencode)
                || has_provider(ProviderAuthKind::GithubCopilot)
                || has_provider(ProviderAuthKind::Antigravity)
            {
                env_vars.insert(
                    "XDG_CONFIG_HOME".to_string(),
                    format!("{root_str}/.config"),
                );
                env_vars.insert(
                    "XDG_DATA_HOME".to_string(),
                    format!("{root_str}/.local/share"),
                );
                env_vars.insert(
                    "XDG_STATE_HOME".to_string(),
                    format!("{root_str}/.local/state"),
                );
            }
        }

        // Inject encrypted env-token secrets (e.g. CLAUDE_CODE_OAUTH_TOKEN) for matching/scoped accounts
        for rec in &scoped_records {
            if let Some(tp) = target_provider {
                if rec.provider != tp
                    && !matches!(
                        (tp, rec.provider),
                        (ProviderAuthKind::Opencode, ProviderAuthKind::Claude)
                            | (ProviderAuthKind::Opencode, ProviderAuthKind::Openai)
                            | (ProviderAuthKind::Opencode, ProviderAuthKind::GithubCopilot)
                            | (ProviderAuthKind::Pi, ProviderAuthKind::Claude)
                            | (ProviderAuthKind::Pi, ProviderAuthKind::Openai)
                            | (ProviderAuthKind::Pi, ProviderAuthKind::GithubCopilot)
                    )
                {
                    continue;
                }
            }
            for (k, enc) in &rec.env_secrets_enc {
                if burl_core::validate_env_key(k).is_ok() && !burl_core::is_blocked_child_env(k) {
                    if let Ok(plain) = self
                        .settings
                        .decrypt_secret_with_aad(enc, NS_PROVIDER_ACCOUNTS, &rec.id)
                    {
                        self.redactor.register_secret(&plain);
                        env_vars.insert(k.clone(), plain);
                    }
                }
            }
        }

        JobAuthEnv {
            auth_subpath: Some(subpath),
            env_vars,
        }
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn build_auth_env_vars(root: &str, set_home: bool) -> HashMap<String, String> {
    let mut env = HashMap::new();
    let trimmed = root.trim_end_matches('/');
    if set_home {
        env.insert("HOME".to_string(), trimmed.to_string());
    }
    env.insert("BURL_AUTH_DIR".to_string(), trimmed.to_string());
    env.insert("CLAUDE_CONFIG_DIR".to_string(), format!("{trimmed}/.claude"));
    env.insert("CODEX_HOME".to_string(), format!("{trimmed}/.codex"));
    env.insert("GEMINI_CLI_HOME".to_string(), trimmed.to_string());
    env.insert(
        "PI_CODING_AGENT_DIR".to_string(),
        format!("{trimmed}/.pi/agent"),
    );
    env.insert("XDG_CONFIG_HOME".to_string(), format!("{trimmed}/.config"));
    env.insert(
        "XDG_DATA_HOME".to_string(),
        format!("{trimmed}/.local/share"),
    );
    env.insert(
        "XDG_STATE_HOME".to_string(),
        format!("{trimmed}/.local/state"),
    );
    env.insert("XDG_CACHE_HOME".to_string(), format!("{trimmed}/.cache"));
    env
}

fn prepare_scope_subdirs(scope_dir: &Path) -> Result<()> {
    for sub in [
        ".claude",
        ".codex",
        ".gemini",
        ".gemini/antigravity-cli",
        ".pi/agent",
        ".config/opencode",
        ".config/github-copilot",
        ".config/antigravity",
        ".local/share/opencode",
        ".local/state",
        ".cache",
    ] {
        ensure_private_dir(&scope_dir.join(sub))?;
    }
    Ok(())
}

fn ensure_private_dir(path: &Path) -> Result<()> {
    std::fs::create_dir_all(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

fn write_restricted_file(path: &Path, content: &[u8], _mode: u32) -> Result<()> {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(_mode)
            .open(path)?;
        file.write_all(content)?;
        file.flush()?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(_mode))?;
    }
    #[cfg(not(unix))]
    {
        std::fs::write(path, content)?;
    }
    Ok(())
}

fn validate_rel_credential_path(rel: &str) -> Result<()> {
    if rel.is_empty()
        || rel.starts_with('/')
        || rel.contains("..")
        || rel.contains('\\')
        || rel.contains('\0')
    {
        return Err(BurlError::InvalidRequest(format!(
            "invalid relative credential path '{rel}'"
        )));
    }
    Ok(())
}

fn record_subpath(rec: &ProviderAccountStored) -> Result<String> {
    match rec.owner_user_id {
        Some(uid) => validate_auth_subpath(&format!("users/{uid}")),
        None => Ok("shared".to_string()),
    }
}

fn scope_and_subpath_from_owner(
    personal: bool,
    owner: Option<&(Uuid, String)>,
) -> Result<(String, String)> {
    if personal {
        let (uid, _) = owner.ok_or_else(|| {
            BurlError::InvalidState("personal OAuth flow missing owner user_id".to_string())
        })?;
        Ok((
            "personal".to_string(),
            validate_auth_subpath(&format!("users/{uid}"))?,
        ))
    } else {
        Ok(("shared".to_string(), "shared".to_string()))
    }
}

fn random_urlsafe_token(num_bytes: usize) -> Result<String> {
    let rng = SystemRandom::new();
    let mut bytes = vec![0u8; num_bytes];
    rng.fill(&mut bytes)
        .map_err(|_| BurlError::Store("RNG failure generating OAuth verifier".to_string()))?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

fn parse_claude_oauth_code_input(raw: &str) -> Result<(String, Option<String>)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(BurlError::InvalidRequest(
            "authorization code cannot be empty".to_string(),
        ));
    }
    // Support full callback URL (e.g. `https://console.anthropic.com/oauth/code/callback?code=...&state=...`)
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        if let Ok(url) = reqwest::Url::parse(trimmed) {
            let mut code = None;
            let mut state = None;
            for (k, v) in url.query_pairs() {
                if k == "code" {
                    code = Some(v.to_string());
                } else if k == "state" {
                    state = Some(v.to_string());
                }
            }
            if let Some(c) = code.filter(|s| !s.is_empty()) {
                return Ok((c, state.filter(|s| !s.is_empty())));
            }
        }
    }
    // Support `code#state` format displayed by Anthropic's OAuth callback page
    if let Some((c, s)) = trimmed.split_once('#') {
        let code = c.trim();
        let st = s.trim();
        if code.is_empty() {
            return Err(BurlError::InvalidRequest(
                "authorization code cannot be empty".to_string(),
            ));
        }
        return Ok((code.to_string(), (!st.is_empty()).then(|| st.to_string())));
    }
    Ok((trimmed.to_string(), None))
}

fn parse_jwt_claims_unverified(jwt: &str) -> Option<Value> {
    let mut parts = jwt.split('.');
    let _header = parts.next()?;
    let payload_b64 = parts.next()?;
    let decoded = URL_SAFE_NO_PAD
        .decode(payload_b64)
        .or_else(|_| BASE64.decode(payload_b64))
        .ok()?;
    serde_json::from_slice(&decoded).ok()
}

fn inspect_credential_metadata(
    provider: ProviderAuthKind,
    val: &Value,
) -> (Option<String>, Option<String>, Option<DateTime<Utc>>) {
    match provider {
        ProviderAuthKind::Claude => {
            let oauth = val.get("claudeAiOauth").unwrap_or(val);
            let sub = oauth
                .get("subscriptionType")
                .and_then(Value::as_str)
                .map(ToString::to_string)
                .or_else(|| Some("Claude subscription".to_string()));
            let exp = oauth
                .get("expiresAt")
                .and_then(Value::as_i64)
                .and_then(DateTime::<Utc>::from_timestamp_millis);
            let email = val
                .pointer("/oauthAccount/emailAddress")
                .and_then(Value::as_str)
                .map(ToString::to_string);
            (email, sub, exp)
        }
        ProviderAuthKind::Openai => {
            let id_tok = val
                .pointer("/tokens/id_token")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let claims = parse_jwt_claims_unverified(id_tok);
            let email = claims
                .as_ref()
                .and_then(|c| c.get("email").and_then(Value::as_str))
                .map(ToString::to_string);
            let plan = claims
                .as_ref()
                .and_then(|c| {
                    c.pointer("/https:~1~1api.openai.com~1auth/chatgpt_plan_type")
                        .and_then(Value::as_str)
                })
                .map(|p| format!("ChatGPT {p}"))
                .or_else(|| {
                    val.get("auth_mode")
                        .and_then(Value::as_str)
                        .map(|m| format!("OpenAI ({m})"))
                });
            let exp = claims
                .as_ref()
                .and_then(|c| c.get("exp").and_then(Value::as_i64))
                .and_then(|s| DateTime::<Utc>::from_timestamp(s, 0));
            (email, plan, exp)
        }
        ProviderAuthKind::Google => {
            let id_tok = val.get("id_token").and_then(Value::as_str).unwrap_or_default();
            let claims = parse_jwt_claims_unverified(id_tok);
            let email = claims
                .as_ref()
                .and_then(|c| c.get("email").and_then(Value::as_str))
                .or_else(|| val.get("active").and_then(Value::as_str))
                .map(ToString::to_string);
            let exp = val
                .get("expiry_date")
                .and_then(Value::as_i64)
                .and_then(DateTime::<Utc>::from_timestamp_millis);
            (email, Some("Google account".to_string()), exp)
        }
        ProviderAuthKind::GithubCopilot => {
            let user = val
                .as_object()
                .and_then(|m| m.values().next())
                .and_then(|entry| entry.get("user"))
                .and_then(Value::as_str)
                .map(ToString::to_string);
            (user, Some("GitHub Copilot".to_string()), None)
        }
        ProviderAuthKind::Opencode | ProviderAuthKind::Pi => {
            let keys: Vec<String> = val
                .as_object()
                .map(|m| m.keys().take(4).cloned().collect())
                .unwrap_or_default();
            let label = (!keys.is_empty()).then(|| keys.join(", "));
            (label, Some("Multi-provider OAuth".to_string()), None)
        }
        ProviderAuthKind::Antigravity => {
            let email = val
                .get("email")
                .or_else(|| val.pointer("/account/email"))
                .and_then(Value::as_str)
                .map(ToString::to_string);
            (email, Some("Antigravity".to_string()), None)
        }
    }
}

fn extract_secret_strings_from_json(val: &Value, redactor: &SecretRedactor) {
    match val {
        Value::Object(map) => {
            for (k, v) in map {
                let kl = k.to_ascii_lowercase();
                let is_secret_key = kl.contains("token")
                    || kl.contains("secret")
                    || kl.contains("key")
                    || kl == "access"
                    || kl == "refresh"
                    || kl == "password";
                if is_secret_key {
                    if let Some(s) = v.as_str() {
                        let t = s.trim();
                        if t.len() >= 12 {
                            redactor.register_secret(t);
                        }
                    }
                }
                extract_secret_strings_from_json(v, redactor);
            }
        }
        Value::Array(items) => {
            for item in items {
                extract_secret_strings_from_json(item, redactor);
            }
        }
        _ => {}
    }
}

fn find_executable_on_path(name: &str) -> bool {
    let candidate = Path::new(name);
    if candidate.components().count() > 1 || candidate.is_absolute() {
        return is_exec(candidate);
    }
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    for dir in std::env::split_paths(&path_var) {
        if is_exec(&dir.join(name)) {
            return true;
        }
    }
    false
}

fn is_exec(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        (meta.permissions().mode() & 0o111) != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Strips ANSI CSI/OSC escape sequences and extracts any HTTPS sign-in URLs and device codes
/// from interactive CLI login terminal output so the Web UI can render clickable buttons.
pub fn extract_login_hints_from_terminal_chunk(raw: &str) -> (Vec<String>, Option<String>) {
    static ANSI_RE: OnceLock<Regex> = OnceLock::new();
    static URL_RE: OnceLock<Regex> = OnceLock::new();
    static CODE_RE: OnceLock<Regex> = OnceLock::new();

    let ansi_re = ANSI_RE.get_or_init(|| {
        Regex::new(r"\x1b\[[0-9;?]*[A-Za-z]|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)").unwrap()
    });
    let url_re = URL_RE
        .get_or_init(|| Regex::new(r"https://[A-Za-z0-9._~:/?#\[\]@!$&'()*+,;=%-]+").unwrap());
    let code_re = CODE_RE.get_or_init(|| {
        Regex::new(r"(?i)(?:code|enter)\s*[:\s]+\s*([A-Z0-9]{4}-[A-Z0-9]{4,5})\b").unwrap()
    });

    let clean = ansi_re.replace_all(raw, "");
    let mut urls = Vec::new();
    for m in url_re.find_iter(&clean) {
        let u = m
            .as_str()
            .trim_end_matches(['.', ',', ')', ']', '>', '"', '\'']);
        if !u.is_empty() && !urls.iter().any(|existing| existing == u) {
            urls.push(u.to_string());
        }
    }
    let user_code = code_re
        .captures(&clean)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string());

    (urls, user_code)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::SecretBox;
    use burl_core::{AuthMethod, Role};

    async fn test_service() -> (Arc<ProviderAuthService>, PathBuf) {
        let tmp = std::env::temp_dir().join(format!("burl-pauth-test-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();
        let store = JobStore::connect_sqlite(&tmp.join("burl.db")).await.unwrap();
        let redactor = Arc::new(SecretRedactor::new(Vec::<String>::new()));
        let secret_box = SecretBox::from_env_or_data_dir(Some("unit-test-master-key"), &tmp).unwrap();
        let settings = Arc::new(
            SettingsService::new(store.clone(), secret_box, Arc::clone(&redactor))
                .await
                .unwrap(),
        );
        let auth_dir = tmp.join("provider-auth");
        let svc = ProviderAuthService::new(
            store,
            settings,
            redactor,
            auth_dir,
            "local-data-dir",
            "local-worktree",
            false,
        )
        .await
        .unwrap();
        (svc, tmp)
    }

    #[tokio::test]
    async fn imports_materializes_redacts_and_resolves_shared_and_personal_accounts() {
        let (svc, tmp) = test_service().await;
        let admin = ActorContext::synthetic_admin(AuthMethod::Loopback);
        let dev_uid = Uuid::new_v4();
        let dev = ActorContext {
            user_id: Some(dev_uid),
            username: "alice".to_string(),
            display_name: "Alice".to_string(),
            email: Some("alice@example.com".to_string()),
            avatar_url: None,
            role: Role::Developer,
            auth_method: AuthMethod::SessionCookie,
            scopes: None,
        };

        // Developer cannot write shared accounts
        assert!(svc
            .import_account(
                ProviderAuthKind::Claude,
                ImportProviderAccountRequest {
                    personal: false,
                    mode: "token".to_string(),
                    token: Some("sk-ant-oat01-shared-secret-token-123456".to_string()),
                    credentials_json: None,
                    account_label: None,
                },
                &dev,
            )
            .await
            .is_err());

        // Admin imports shared Claude setup-token
        let claude_shared = svc
            .import_account(
                ProviderAuthKind::Claude,
                ImportProviderAccountRequest {
                    personal: false,
                    mode: "token".to_string(),
                    token: Some("sk-ant-oat01-shared-secret-token-123456".to_string()),
                    credentials_json: None,
                    account_label: Some("Team Max".to_string()),
                },
                &admin,
            )
            .await
            .unwrap();
        assert!(claude_shared.connected);
        assert!(claude_shared.has_env_token);
        assert_eq!(claude_shared.scope, "shared");
        assert_eq!(claude_shared.account_label.as_deref(), Some("Team Max"));

        // Developer imports personal Codex auth.json
        let codex_json = json!({
            "auth_mode": "chatgpt",
            "tokens": {
                "access_token": "eyJ-super-secret-codex-access-token-999999",
                "refresh_token": "rt-super-secret-codex-refresh-token-888888",
                "id_token": ""
            }
        });
        let codex_personal = svc
            .import_account(
                ProviderAuthKind::Openai,
                ImportProviderAccountRequest {
                    personal: true,
                    mode: "json".to_string(),
                    token: None,
                    credentials_json: Some(codex_json.to_string()),
                    account_label: Some("Alice Plus".to_string()),
                },
                &dev,
            )
            .await
            .unwrap();
        assert!(codex_personal.connected);
        assert_eq!(codex_personal.scope, "personal");
        assert!(svc
            .auth_store_dir()
            .join(format!("users/{dev_uid}/.codex/auth.json"))
            .is_file());
        // OpenCode mirror should also be populated in Alice's personal scope
        assert!(svc
            .auth_store_dir()
            .join(format!("users/{dev_uid}/.local/share/opencode/auth.json"))
            .is_file());

        // Redactor must scrub imported secrets
        let redacted = svc
            .redactor
            .redact_str("leaked=eyJ-super-secret-codex-access-token-999999");
        assert!(!redacted.contains("eyJ-super-secret-codex-access-token-999999"));

        // Job auth resolution for Alice's Codex plugin job picks her personal scope
        let codex_env = svc
            .prepare_job_auth(AgentKind::Plugin, Some("codex"), Some(dev_uid), false)
            .await;
        assert_eq!(
            codex_env.auth_subpath.as_deref(),
            Some(format!("users/{dev_uid}").as_str())
        );
        assert!(codex_env.env_vars.contains_key("CODEX_HOME"));

        // Job auth resolution for Alice's Claude job falls back to shared team Claude token
        let claude_env = svc
            .prepare_job_auth(AgentKind::ClaudeCode, None, Some(dev_uid), false)
            .await;
        assert_eq!(claude_env.auth_subpath.as_deref(), Some("shared"));
        assert_eq!(
            claude_env
                .env_vars
                .get("CLAUDE_CODE_OAUTH_TOKEN")
                .map(String::as_str),
            Some("sk-ant-oat01-shared-secret-token-123456")
        );

        // Containerized mode sets BURL_AUTH_SUBPATH and tool-specific vars without clobbering HOME
        let k8s_env = svc
            .prepare_job_auth(AgentKind::Plugin, Some("codex"), Some(dev_uid), true)
            .await;
        assert_eq!(
            k8s_env.env_vars.get("BURL_AUTH_SUBPATH").map(String::as_str),
            Some(format!("users/{dev_uid}").as_str())
        );
        assert_eq!(
            k8s_env.env_vars.get("CODEX_HOME").map(String::as_str),
            Some("/burl-auth/.codex")
        );
        assert!(!k8s_env.env_vars.contains_key("HOME"));

        // Containerized fallback to shared team auth preserves user-private XDG cache/state paths
        let k8s_shared_fallback = svc
            .prepare_job_auth(AgentKind::ClaudeCode, None, Some(dev_uid), true)
            .await;
        assert_eq!(
            k8s_shared_fallback
                .env_vars
                .get("BURL_AUTH_SUBPATH")
                .map(String::as_str),
            Some("shared")
        );
        assert!(!k8s_shared_fallback.env_vars.contains_key("HOME"));
        assert_eq!(
            k8s_shared_fallback
                .env_vars
                .get("XDG_CACHE_HOME")
                .map(String::as_str),
            Some("/home/burl/.cache")
        );
        assert_eq!(
            k8s_shared_fallback
                .env_vars
                .get("XDG_STATE_HOME")
                .map(String::as_str),
            Some("/home/burl/.local/state")
        );

        // Deleting personal Codex account removes file from shared storage
        assert!(svc
            .delete_account(ProviderAuthKind::Openai, true, &dev)
            .await
            .unwrap());
        assert!(!svc
            .auth_store_dir()
            .join(format!("users/{dev_uid}/.codex/auth.json"))
            .exists());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn parses_claude_codes_and_terminal_login_hints() {
        assert_eq!(
            parse_claude_oauth_code_input("abc123#state456").unwrap(),
            ("abc123".to_string(), Some("state456".to_string()))
        );
        assert_eq!(
            parse_claude_oauth_code_input(
                "https://console.anthropic.com/oauth/code/callback?code=xyz&state=st9"
            )
            .unwrap(),
            ("xyz".to_string(), Some("st9".to_string()))
        );

        let sample = "\x1b[32mOpen https://auth.openai.com/codex/device and enter code: ABCD-EF12\x1b[0m\n";
        let (urls, code) = extract_login_hints_from_terminal_chunk(sample);
        assert_eq!(urls, vec!["https://auth.openai.com/codex/device".to_string()]);
        assert_eq!(code.as_deref(), Some("ABCD-EF12"));
    }
}
