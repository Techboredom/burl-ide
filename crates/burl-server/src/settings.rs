use crate::ldap::{test_ldap_connection, LdapConfig, LdapConfigPublic, LdapTestResult};
use crate::redact::SecretRedactor;
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use burl_agent::native::{detect_native_provider, LlmProvider, NativeProviderConfig, NativeRoutingConfig};
use burl_agent::plugin::resolve_plugin_binary;
use burl_agent::resolve_binary;
use burl_core::{
    default_policy_rules, is_blocked_child_env, is_cloud_metadata_ip, scrub_std_command_env,
    validate_runtime_plugin, validate_runtime_plugin_id, ActorContext, AgentKind, AutoSpawnConfig,
    BurlError, JobQueueLimitsConfig, KnowledgeSourceKind, KnowledgeSourcePublic, McpServerPublic,
    McpServerRuntimeConfig, McpTransport, PolicyAction, PolicyEngine, PolicyRule, PolicyTarget,
    Result, RuntimePluginDef, RuntimePluginPublic, SpendLimitsConfig,
};
use burl_store::JobStore;
use chrono::{DateTime, Utc};
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM, NONCE_LEN};
use ring::digest::{digest, SHA256};
use ring::hmac;
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::process::Command;
use tracing::warn;
use uuid::Uuid;

const NS_GIT_CREDENTIALS: &str = "git_credentials";
const NS_MODEL_PROVIDERS: &str = "model_providers";
const NS_RUNTIME_CONFIGS: &str = "runtime_configs";
const NS_POLICY_RULES: &str = "policy_rules";
const NS_POLICY_META: &str = "policy_meta";
const NS_MCP_SERVERS: &str = "mcp_servers";
const NS_KNOWLEDGE_SOURCES: &str = "knowledge_sources";
const NS_RUNTIME_PLUGINS: &str = "runtime_plugins";
const NS_SPEND_LIMITS: &str = "spend_limits";
const NS_JOB_LIMITS: &str = "job_limits";
const NS_LDAP_CONFIG: &str = "ldap_config";
const NS_WORKSPACE_LOCATION: &str = "workspace_location";
const NS_AUTO_SPAWN: &str = "auto_spawn";
const NS_SLURM_CLUSTER: &str = "slurm_cluster";

/// Resolved SLURM cluster configuration (public fields + optional decrypted SSH private key).
#[derive(Debug, Clone, Default)]
pub struct ResolvedSlurmClusterConfig {
    pub public: burl_core::SlurmClusterConfigPublic,
    pub ssh_private_key_pem: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SlurmClusterConfigStored {
    public: burl_core::SlurmClusterConfigPublic,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ssh_private_key_enc: Option<String>,
}

/// Workspace location configuration. `default_workspace` overrides the startup-time
/// CLI default repo path for new jobs that don't specify their own repo/project.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct WorkspaceLocationConfig {
    /// Runtime-configured default workspace directory for jobs/projects, if set.
    /// When unset, jobs fall back to the startup-time CLI default repo path.
    pub default_workspace: Option<String>,
}

/// AES-256-GCM authenticated encryption box for secrets stored in SQLite / PostgreSQL.
pub struct SecretBox {
    key: LessSafeKey,
    rng: SystemRandom,
    source_label: &'static str,
    raw_secret_for_redactor: String,
}

impl SecretBox {
    #[cfg(test)]
    pub fn from_env_or_data_dir(explicit_key: Option<&str>, data_dir: &Path) -> Result<Self> {
        let key_path = data_dir.join(".burl-master.key");
        Self::from_env_or_key_path(explicit_key, &key_path)
    }

    pub fn from_env_or_key_path(explicit_key: Option<&str>, key_path: &Path) -> Result<Self> {
        let (key_bytes, source_label, raw_secret) = if let Some(raw) =
            explicit_key.map(str::trim).filter(|s| !s.is_empty())
        {
            let d = digest(&SHA256, raw.as_bytes());
            let mut arr = [0u8; 32];
            arr.copy_from_slice(d.as_ref());
            (arr, "env", raw.to_string())
        } else {
            warn!(
                key_file = %key_path.display(),
                "BURL_ENCRYPTION_KEY is not set; using local data-dir master key file. Set BURL_ENCRYPTION_KEY in production!"
            );
            let raw = if key_path.exists() {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = std::fs::set_permissions(
                        key_path,
                        std::fs::Permissions::from_mode(0o600),
                    );
                }
                std::fs::read_to_string(key_path)
                    .map_err(|e| BurlError::Store(format!("failed to read master key: {e}")))?
            } else {
                if let Some(parent) = key_path.parent() {
                    burl_core::ensure_private_dir(parent)?;
                }
                let rng = SystemRandom::new();
                let mut bytes = [0u8; 32];
                rng.fill(&mut bytes).map_err(|_| {
                    BurlError::Store("failed to generate encryption master key".to_string())
                })?;
                let encoded = BASE64.encode(bytes);
                write_restricted_file(key_path, encoded.as_bytes(), 0o600)?;
                encoded
            };
            let trimmed = raw.trim().to_string();
            let d = digest(&SHA256, trimmed.as_bytes());
            let mut arr = [0u8; 32];
            arr.copy_from_slice(d.as_ref());
            (arr, "data-dir-keyfile", trimmed)
        };

        let unbound = UnboundKey::new(&AES_256_GCM, &key_bytes)
            .map_err(|_| BurlError::Store("failed to initialize AES-256-GCM key".to_string()))?;
        Ok(Self {
            key: LessSafeKey::new(unbound),
            rng: SystemRandom::new(),
            source_label,
            raw_secret_for_redactor: raw_secret,
        })
    }

    pub fn source_label(&self) -> &'static str {
        self.source_label
    }

    pub fn encrypt(&self, plaintext: &str) -> Result<String> {
        self.encrypt_raw(plaintext, "v1:", Aad::from(&[][..]))
    }

    /// Encrypts `plaintext` bound to explicit `(namespace, record_key)` Associated Authenticated Data
    /// (`v2:` format) so ciphertexts cannot be transplanted between settings records.
    pub fn encrypt_with_aad(&self, plaintext: &str, namespace: &str, key: &str) -> Result<String> {
        let aad_bytes = format!("{namespace}:{key}");
        self.encrypt_raw(plaintext, "v2:", Aad::from(aad_bytes.as_bytes()))
    }

    fn encrypt_raw(&self, plaintext: &str, prefix: &str, aad: Aad<&[u8]>) -> Result<String> {
        let mut nonce_bytes = [0u8; NONCE_LEN];
        self.rng
            .fill(&mut nonce_bytes)
            .map_err(|_| BurlError::Store("RNG failure generating nonce".to_string()))?;
        let nonce = Nonce::assume_unique_for_key(nonce_bytes);
        let mut in_out = plaintext.as_bytes().to_vec();
        self.key
            .seal_in_place_append_tag(nonce, aad, &mut in_out)
            .map_err(|_| BurlError::Store("failed to encrypt secret".to_string()))?;

        let mut combined = Vec::with_capacity(NONCE_LEN + in_out.len());
        combined.extend_from_slice(&nonce_bytes);
        combined.extend_from_slice(&in_out);
        Ok(format!("{prefix}{}", BASE64.encode(combined)))
    }

    pub fn decrypt(&self, encoded: &str) -> Result<String> {
        let rest = encoded.strip_prefix("v1:").ok_or_else(|| {
            BurlError::Store("unsupported encrypted secret format".to_string())
        })?;
        self.decrypt_raw(rest, Aad::from(&[][..]))
    }

    pub fn decrypt_with_aad(&self, encoded: &str, namespace: &str, key: &str) -> Result<String> {
        if let Some(rest) = encoded.strip_prefix("v2:") {
            let aad_bytes = format!("{namespace}:{key}");
            self.decrypt_raw(rest, Aad::from(aad_bytes.as_bytes()))
        } else if let Some(rest) = encoded.strip_prefix("v1:") {
            self.decrypt_raw(rest, Aad::from(&[][..]))
        } else {
            Err(BurlError::Store(
                "unsupported encrypted secret format".to_string(),
            ))
        }
    }

    fn decrypt_raw(&self, b64: &str, aad: Aad<&[u8]>) -> Result<String> {
        let mut raw = BASE64
            .decode(b64)
            .map_err(|e| BurlError::Store(format!("corrupt base64 secret: {e}")))?;
        if raw.len() <= NONCE_LEN {
            return Err(BurlError::Store(
                "encrypted secret payload too short".to_string(),
            ));
        }
        let nonce_bytes: [u8; NONCE_LEN] = raw[..NONCE_LEN]
            .try_into()
            .map_err(|_| BurlError::Store("invalid nonce length".to_string()))?;
        let nonce = Nonce::assume_unique_for_key(nonce_bytes);
        let plaintext = self
            .key
            .open_in_place(nonce, aad, &mut raw[NONCE_LEN..])
            .map_err(|_| {
                BurlError::Store(
                    "failed to decrypt stored secret (check BURL_ENCRYPTION_KEY)".to_string(),
                )
            })?;
        String::from_utf8(plaintext.to_vec())
            .map_err(|e| BurlError::Store(format!("decrypted secret is not valid UTF-8: {e}")))
    }

    /// Computes a domain-separated HMAC-SHA256 hex digest using the shared master encryption key.
    /// Deterministic across HA replicas that share `BURL_ENCRYPTION_KEY`.
    pub fn hmac_hex(&self, domain: &str, message: &str) -> String {
        let key = hmac::Key::new(hmac::HMAC_SHA256, self.raw_secret_for_redactor.as_bytes());
        let mut ctx = hmac::Context::with_key(&key);
        ctx.update(domain.as_bytes());
        ctx.update(b":");
        ctx.update(message.as_bytes());
        let tag = ctx.sign();
        burl_core::hex_encode(tag.as_ref())
    }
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

// ---------------------------------------------------------------------------
// Git Credentials (HTTPS PATs & SSH Keys)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GitCredentialKind {
    HttpsToken,
    SshKey,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct GitCredentialStored {
    id: String,
    name: String,
    host: String,
    kind: GitCredentialKind,
    username: Option<String>,
    secret_enc: String,
    created_at: DateTime<Utc>,
    #[serde(default)]
    owner_user_id: Option<Uuid>,
    #[serde(default)]
    owner_name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitCredentialPublic {
    pub id: String,
    pub name: String,
    pub host: String,
    pub kind: GitCredentialKind,
    pub username: Option<String>,
    pub has_secret: bool,
    pub created_at: DateTime<Utc>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner_user_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner_name: Option<String>,
    pub scope: String,
}

#[derive(Debug, Deserialize)]
pub struct UpsertGitCredentialRequest {
    pub id: Option<String>,
    pub name: String,
    pub host: String,
    pub kind: GitCredentialKind,
    pub username: Option<String>,
    pub secret: Option<String>,
    #[serde(default)]
    pub personal: bool,
}

/// RAII temporary credential files (`GIT_ASKPASS` script or `0600` SSH key) automatically cleaned up on drop.
pub struct GitAuthEnv {
    envs: Vec<(String, String)>,
    temp_files: Vec<PathBuf>,
}

impl GitAuthEnv {
    pub fn apply_to(&self, cmd: &mut Command) {
        for (k, v) in &self.envs {
            cmd.env(k, v);
        }
    }
}

impl Drop for GitAuthEnv {
    fn drop(&mut self) {
        for p in &self.temp_files {
            let _ = std::fs::remove_file(p);
        }
    }
}

pub fn extract_git_host(url: &str) -> Option<String> {
    let trimmed = url.trim();
    if let Some(rest) = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .or_else(|| trimmed.strip_prefix("ssh://"))
    {
        let authority = rest.split('/').next()?;
        let host_port = authority.rsplit('@').next()?;
        let host = if let Some(bracketed) = host_port.strip_prefix('[') {
            bracketed.split(']').next()?
        } else {
            host_port.split(':').next()?
        };
        let clean = host.trim().to_ascii_lowercase();
        return (!clean.is_empty()).then_some(clean);
    }

    // SCP-like SSH syntax: `git@github.com:org/repo.git`
    if let Some((_, after_at)) = trimmed.split_once('@') {
        if let Some((host, _)) = after_at.split_once(':') {
            let clean = host.trim().to_ascii_lowercase();
            return (!clean.is_empty()).then_some(clean);
        }
    }
    None
}

/// Normalizes a user-supplied Git credential host input: accepts plain hostnames
/// (`quasar.techboredom.com`), wildcard (`*`), host:port (`quasar.techboredom.com:2022`),
/// or full URLs (`https://quasar.techboredom.com/org/repo`) and returns the lowercase host.
pub fn normalize_git_credential_host(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed == "*" {
        return Some("*".to_string());
    }
    if let Some(extracted) = extract_git_host(trimmed) {
        return Some(extracted);
    }
    let without_path = trimmed.split('/').next().unwrap_or("").trim();
    let host_only = if let Some(bracketed) = without_path.strip_prefix('[') {
        bracketed.split(']').next().unwrap_or("")
    } else {
        without_path.split(':').next().unwrap_or("")
    };
    let clean = host_only.trim().to_ascii_lowercase();
    if clean.is_empty() || clean.contains(char::is_whitespace) {
        None
    } else {
        Some(clean)
    }
}

fn is_ssh_git_url(url: &str) -> bool {
    let t = url.trim();
    t.starts_with("ssh://") || (t.contains('@') && t.contains(':') && !t.starts_with("http"))
}

fn posix_shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\"'\"'"))
}

// ---------------------------------------------------------------------------
// Model Providers & Live Discovery
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ModelProviderKind {
    Ollama,
    LmStudio,
    Vllm,
    Bifrost,
    Litellm,
    AwsBedrock,
    AzureFoundry,
    VertexAi,
    OpenaiCompatible,
    Anthropic,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ModelProviderStored {
    id: String,
    name: String,
    kind: ModelProviderKind,
    base_url: String,
    api_key_enc: Option<String>,
    default_model: Option<String>,
    is_default: bool,
    created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelProviderPublic {
    pub id: String,
    pub name: String,
    pub kind: ModelProviderKind,
    pub base_url: String,
    pub default_model: Option<String>,
    pub has_api_key: bool,
    pub is_default: bool,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Deserialize)]
pub struct UpsertModelProviderRequest {
    pub id: Option<String>,
    pub name: String,
    pub kind: ModelProviderKind,
    pub base_url: String,
    pub api_key: Option<String>,
    pub default_model: Option<String>,
    #[serde(default)]
    pub is_default: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoveredModel {
    pub id: String,
    pub provider_id: String,
    pub provider_name: String,
    pub provider_kind: ModelProviderKind,
    pub qualified_id: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProviderTestResult {
    pub ok: bool,
    pub latency_ms: u64,
    pub models: Vec<String>,
    pub error: Option<String>,
}

// ---------------------------------------------------------------------------
// External CLI Runtime Configs & Guided OpenCode / Pi Config Files
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
struct RuntimeConfigStored {
    kind: AgentKind,
    binary_path: Option<String>,
    default_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    orchestrator_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    orchestrator_thinking_token_budget: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    system_prompt_profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    system_prompt: Option<String>,
    #[serde(default)]
    system_prompt_replace: bool,
    #[serde(default)]
    extra_args: Vec<String>,
    #[serde(default)]
    env_vars: BTreeMap<String, String>,
    #[serde(default)]
    secret_env_enc: BTreeMap<String, String>,
    updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuntimeConfigPublic {
    pub kind: AgentKind,
    pub binary_path: Option<String>,
    pub default_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orchestrator_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orchestrator_thinking_token_budget: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_prompt_profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_prompt: Option<String>,
    #[serde(default)]
    pub system_prompt_replace: bool,
    pub extra_args: Vec<String>,
    pub env_vars: BTreeMap<String, String>,
    pub secret_env_keys: Vec<String>,
    pub updated_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Deserialize)]
pub struct UpsertRuntimeConfigRequest {
    pub binary_path: Option<String>,
    pub default_model: Option<String>,
    #[serde(default)]
    pub orchestrator_model: Option<String>,
    #[serde(default)]
    pub orchestrator_thinking_token_budget: Option<u32>,
    #[serde(default)]
    pub system_prompt_profile: Option<String>,
    #[serde(default)]
    pub system_prompt: Option<String>,
    #[serde(default)]
    pub system_prompt_replace: bool,
    #[serde(default)]
    pub extra_args: Vec<String>,
    #[serde(default)]
    pub env_vars: BTreeMap<String, String>,
    #[serde(default)]
    pub secret_env_vars: BTreeMap<String, String>,
    #[serde(default)]
    pub remove_secret_keys: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct ResolvedRuntimeConfig {
    pub binary_path: Option<String>,
    pub default_model: Option<String>,
    pub orchestrator_model: Option<String>,
    pub orchestrator_thinking_token_budget: Option<u32>,
    pub system_prompt_profile: Option<String>,
    pub system_prompt: Option<String>,
    pub system_prompt_replace: bool,
    pub extra_args: Vec<String>,
    pub env_vars: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RuntimeTestResult {
    pub ok: bool,
    pub kind: AgentKind,
    pub binary: Option<String>,
    pub version_output: Option<String>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CliConfigFileResponse {
    pub tool: String,
    pub path: String,
    pub exists: bool,
    pub content: String,
}

#[derive(Debug, Deserialize)]
pub struct WriteCliConfigRequest {
    pub content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct RuntimePluginStored {
    def: RuntimePluginDef,
    #[serde(default)]
    secret_env_enc: BTreeMap<String, String>,
    updated_at: DateTime<Utc>,
}

#[derive(Debug, Deserialize)]
pub struct UpsertRuntimePluginRequest {
    /// Optional raw YAML or JSON manifest text (takes precedence if non-empty).
    #[serde(default)]
    pub manifest: Option<String>,
    /// Structured plugin definition when creating/editing via the Settings form.
    #[serde(default)]
    pub plugin: Option<RuntimePluginDef>,
    #[serde(default)]
    pub secret_env_vars: BTreeMap<String, String>,
    #[serde(default)]
    pub remove_secret_keys: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct ResolvedRuntimePlugin {
    pub def: RuntimePluginDef,
    pub secret_env_vars: BTreeMap<String, String>,
}

#[derive(Debug, Serialize)]
pub struct RuntimePluginTestResult {
    pub ok: bool,
    pub id: String,
    pub binary: Option<String>,
    pub version_output: Option<String>,
    pub error: Option<String>,
}

// ---------------------------------------------------------------------------
// SettingsService
// ---------------------------------------------------------------------------

pub struct SettingsService {
    store: JobStore,
    secret_box: SecretBox,
    redactor: Arc<SecretRedactor>,
    http: reqwest::Client,
    plugins_dir: Option<PathBuf>,
    allowed_roots: Vec<PathBuf>,
    env_ldap: Option<LdapConfig>,
}

impl SettingsService {
    pub async fn new(
        store: JobStore,
        secret_box: SecretBox,
        redactor: Arc<SecretRedactor>,
    ) -> Result<Self> {
        burl_core::init_tls_provider();
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(8))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| BurlError::Store(format!("settings http client failed: {e}")))?;

        redactor.register_secret(&secret_box.raw_secret_for_redactor);

        let svc = Self {
            store,
            secret_box,
            redactor,
            http,
            plugins_dir: None,
            allowed_roots: Vec::new(),
            env_ldap: None,
        };
        svc.register_all_secrets_into_redactor().await;
        Ok(svc)
    }

    pub fn with_plugins_dir(mut self, dir: PathBuf) -> Self {
        self.plugins_dir = Some(dir);
        self
    }

    pub fn with_allowed_roots(mut self, roots: Vec<PathBuf>) -> Self {
        self.allowed_roots = roots;
        self
    }

    pub fn with_env_ldap(mut self, cfg: Option<LdapConfig>) -> Self {
        if let Some(ref c) = cfg {
            if let Some(ref pw) = c.bind_password {
                if !pw.is_empty() {
                    self.redactor.register_secret(pw);
                }
            }
        }
        self.env_ldap = cfg;
        self
    }

    pub fn redact_str(&self, input: &str) -> String {
        self.redactor.redact_str(input)
    }

    pub fn encryption_source(&self) -> &'static str {
        self.secret_box.source_label()
    }

    pub fn encrypt_secret(&self, plaintext: &str) -> Result<String> {
        self.redactor.register_secret(plaintext);
        self.secret_box.encrypt(plaintext)
    }

    pub fn decrypt_secret(&self, ciphertext: &str) -> Result<String> {
        let plain = self.secret_box.decrypt(ciphertext)?;
        self.redactor.register_secret(&plain);
        Ok(plain)
    }

    /// Derives a deterministic preview ticket/session signing secret shared across HA replicas.
    /// Honors explicit `BURL_PREVIEW_SIGNING_SECRET` when set; otherwise derives via HMAC from
    /// the shared master encryption key (`BURL_ENCRYPTION_KEY`).
    pub fn derive_preview_signing_secret(&self) -> String {
        if let Ok(explicit) = std::env::var("BURL_PREVIEW_SIGNING_SECRET") {
            let trimmed = explicit.trim();
            if !trimmed.is_empty() {
                self.redactor.register_secret(trimmed);
                return trimmed.to_string();
            }
        }
        let derived = self
            .secret_box
            .hmac_hex("burl-preview-signing-v1", "preview-ticket-session-key");
        self.redactor.register_secret(&derived);
        derived
    }

    /// Derives a job-scoped ephemeral container-exec token (deterministic across HA replicas).
    pub fn derive_job_exec_token(&self, job_id: Uuid) -> String {
        let tok = format!(
            "burl_exec_{}",
            self.secret_box
                .hmac_hex("burl-job-container-exec-v1", &job_id.to_string())
        );
        self.redactor.register_secret(&tok);
        tok
    }

    /// Constant-time verification of a job-scoped ephemeral container-exec token.
    pub fn verify_job_exec_token(&self, job_id: Uuid, provided: &str) -> bool {
        let expected = self.derive_job_exec_token(job_id);
        burl_core::constant_time_eq(provided.trim().as_bytes(), expected.as_bytes())
    }

    /// Derives a job-scoped auto-spawn token (deterministic across HA replicas).
    pub fn derive_job_spawn_token(&self, job_id: Uuid) -> String {
        let tok = format!(
            "burl_spawn_{}",
            self.secret_box
                .hmac_hex("burl-job-spawn-v1", &job_id.to_string())
        );
        self.redactor.register_secret(&tok);
        tok
    }

    /// Constant-time verification of a job-scoped auto-spawn token.
    pub fn verify_job_spawn_token(&self, job_id: Uuid, provided: &str) -> bool {
        let expected = self.derive_job_spawn_token(job_id);
        burl_core::constant_time_eq(provided.trim().as_bytes(), expected.as_bytes())
    }

    /// Derives a job-scoped SLURM cluster submission token (deterministic across HA replicas).
    pub fn derive_job_slurm_token(&self, job_id: Uuid) -> String {
        let tok = format!(
            "burl_slurm_{}",
            self.secret_box
                .hmac_hex("burl-job-slurm-v1", &job_id.to_string())
        );
        self.redactor.register_secret(&tok);
        tok
    }

    /// Constant-time verification of a job-scoped SLURM cluster submission token.
    pub fn verify_job_slurm_token(&self, job_id: Uuid, provided: &str) -> bool {
        let expected = self.derive_job_slurm_token(job_id);
        burl_core::constant_time_eq(provided.trim().as_bytes(), expected.as_bytes())
    }

    /// Derives a job-scoped git bundle transfer token for remote compute nodes (`burl node`).
    pub fn derive_job_bundle_token(&self, job_id: Uuid) -> String {
        let tok = format!(
            "burl_bndl_{}",
            self.secret_box
                .hmac_hex("burl-job-bundle-v1", &job_id.to_string())
        );
        self.redactor.register_secret(&tok);
        tok
    }

    /// Constant-time verification of a job-scoped git bundle transfer token.
    pub fn verify_job_bundle_token(&self, job_id: Uuid, provided: &str) -> bool {
        let expected = self.derive_job_bundle_token(job_id);
        burl_core::constant_time_eq(provided.trim().as_bytes(), expected.as_bytes())
    }

    pub fn encrypt_secret_with_aad(
        &self,
        plaintext: &str,
        namespace: &str,
        key: &str,
    ) -> Result<String> {
        self.redactor.register_secret(plaintext);
        self.secret_box.encrypt_with_aad(plaintext, namespace, key)
    }

    pub fn decrypt_secret_with_aad(
        &self,
        ciphertext: &str,
        namespace: &str,
        key: &str,
    ) -> Result<String> {
        let plain = self.secret_box.decrypt_with_aad(ciphertext, namespace, key)?;
        self.redactor.register_secret(&plain);
        Ok(plain)
    }

    /// Loads all stored secrets on startup and registers them into `SecretRedactor`
    /// so they can never leak into logs, timelines, checkpoints, or webhooks.
    async fn register_all_secrets_into_redactor(&self) {
        if let Ok(rows) = self.store.list_settings(NS_GIT_CREDENTIALS).await {
            for (key, json_str) in rows {
                if let Ok(rec) = serde_json::from_str::<GitCredentialStored>(&json_str) {
                    if let Ok(plain) = self.secret_box.decrypt_with_aad(&rec.secret_enc, NS_GIT_CREDENTIALS, &key) {
                        self.redactor.register_secret(&plain);
                    }
                }
            }
        }
        if let Ok(rows) = self.store.list_settings(NS_MODEL_PROVIDERS).await {
            for (key, json_str) in rows {
                if let Ok(rec) = serde_json::from_str::<ModelProviderStored>(&json_str) {
                    if let Some(enc) = rec.api_key_enc.as_deref() {
                        if let Ok(plain) = self.secret_box.decrypt_with_aad(enc, NS_MODEL_PROVIDERS, &key) {
                            self.redactor.register_secret(&plain);
                        }
                    }
                }
            }
        }
        if let Ok(rows) = self.store.list_settings(NS_RUNTIME_CONFIGS).await {
            for (key, json_str) in rows {
                if let Ok(rec) = serde_json::from_str::<RuntimeConfigStored>(&json_str) {
                    for enc in rec.secret_env_enc.values() {
                        if let Ok(plain) = self.secret_box.decrypt_with_aad(enc, NS_RUNTIME_CONFIGS, &key) {
                            self.redactor.register_secret(&plain);
                        }
                    }
                }
            }
        }
        if let Ok(rows) = self.store.list_settings(NS_MCP_SERVERS).await {
            for (key, json_str) in rows {
                if let Ok(rec) = serde_json::from_str::<McpServerStored>(&json_str) {
                    if let Some(enc) = rec.auth_header_enc.as_deref() {
                        if let Ok(plain) = self.secret_box.decrypt_with_aad(enc, NS_MCP_SERVERS, &key) {
                            self.redactor.register_secret(&plain);
                        }
                    }
                    for enc in rec.secret_env_enc.values() {
                        if let Ok(plain) = self.secret_box.decrypt_with_aad(enc, NS_MCP_SERVERS, &key) {
                            self.redactor.register_secret(&plain);
                        }
                    }
                }
            }
        }
        if let Ok(rows) = self.store.list_settings(NS_KNOWLEDGE_SOURCES).await {
            for (key, json_str) in rows {
                if let Ok(rec) = serde_json::from_str::<KnowledgeSourceStored>(&json_str) {
                    if let Some(enc) = rec.api_key_enc.as_deref() {
                        if let Ok(plain) = self.secret_box.decrypt_with_aad(enc, NS_KNOWLEDGE_SOURCES, &key) {
                            self.redactor.register_secret(&plain);
                        }
                    }
                }
            }
        }
        if let Ok(rows) = self.store.list_settings(NS_RUNTIME_PLUGINS).await {
            for (key, json_str) in rows {
                if let Ok(rec) = serde_json::from_str::<RuntimePluginStored>(&json_str) {
                    for enc in rec.secret_env_enc.values() {
                        if let Ok(plain) = self.secret_box.decrypt_with_aad(enc, NS_RUNTIME_PLUGINS, &key) {
                            self.redactor.register_secret(&plain);
                        }
                    }
                }
            }
        }
        // Also register Forge webhook secrets, WebPush VAPID/subscription secrets, and Pipeline webhook secrets
        for (ns, fields) in [
            ("forge_integrations", &["secret_enc"][..]),
            ("webpush_vapid", &["private_pkcs8_enc"][..]),
            ("push_subscriptions", &["p256dh_enc", "auth_enc"][..]),
        ] {
            if let Ok(rows) = self.store.list_settings(ns).await {
                for (key, json_str) in rows {
                    if let Ok(val) = serde_json::from_str::<Value>(&json_str) {
                        for field in fields {
                            if let Some(enc) = val.get(*field).and_then(Value::as_str) {
                                if let Ok(plain) = self.secret_box.decrypt_with_aad(enc, ns, &key) {
                                    self.redactor.register_secret(&plain);
                                }
                            }
                        }
                    }
                }
            }
        }
        if let Ok(pipes) = self.store.list_pipelines().await {
            for pipe in pipes {
                if let Ok(Some((_, Some(enc)))) = self.store.get_pipeline(pipe.id).await {
                    if let Ok(plain) = self.secret_box.decrypt(&enc) {
                        self.redactor.register_secret(&plain);
                    }
                }
            }
        }
    }

    // ---- Git Credentials ----

    pub async fn list_git_credentials_for_actor(
        &self,
        actor: &ActorContext,
    ) -> Result<Vec<GitCredentialPublic>> {
        let user_id = actor.user_id;
        let include_all_personal = actor.role.can_manage_system();
        let rows = self.store.list_settings(NS_GIT_CREDENTIALS).await?;
        let mut out = Vec::new();
        for (_, raw) in rows {
            if let Ok(rec) = serde_json::from_str::<GitCredentialStored>(&raw) {
                let visible = match rec.owner_user_id {
                    None => true,
                    Some(owner) => include_all_personal || user_id == Some(owner),
                };
                if !visible {
                    continue;
                }
                let scope = if rec.owner_user_id.is_some() {
                    "personal".to_string()
                } else {
                    "global".to_string()
                };
                out.push(GitCredentialPublic {
                    id: rec.id,
                    name: rec.name,
                    host: rec.host,
                    kind: rec.kind,
                    username: rec.username,
                    has_secret: !rec.secret_enc.is_empty(),
                    created_at: rec.created_at,
                    owner_user_id: rec.owner_user_id,
                    owner_name: rec.owner_name,
                    scope,
                });
            }
        }
        out.sort_by(|a, b| a.host.cmp(&b.host).then_with(|| a.name.cmp(&b.name)));
        Ok(out)
    }

    pub async fn upsert_git_credential_for_actor(
        &self,
        req: UpsertGitCredentialRequest,
        owner: Option<(Uuid, String)>,
        can_manage_global: bool,
    ) -> Result<GitCredentialPublic> {
        let name = req.name.trim().to_string();
        if name.is_empty() {
            return Err(BurlError::InvalidRequest(
                "credential name cannot be empty".to_string(),
            ));
        }
        let host = normalize_git_credential_host(&req.host).ok_or_else(|| {
            BurlError::InvalidRequest(
                "credential host must be a hostname (e.g. github.com) or '*'".to_string(),
            )
        })?;

        let id = req
            .id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| Uuid::new_v4().to_string());

        let existing = match self.store.get_setting(NS_GIT_CREDENTIALS, &id).await? {
            Some(raw) => serde_json::from_str::<GitCredentialStored>(&raw).ok(),
            None => None,
        };

        if let Some(ex) = &existing {
            match ex.owner_user_id {
                None => {
                    if !can_manage_global {
                        return Err(BurlError::Forbidden(
                            "only Admin/Operator roles can edit global Git credentials".to_string(),
                        ));
                    }
                }
                Some(ex_owner) => {
                    let caller_is_owner = owner.as_ref().is_some_and(|(u, _)| *u == ex_owner);
                    if !caller_is_owner && !can_manage_global {
                        return Err(BurlError::Forbidden(
                            "cannot modify another user's Git credential".to_string(),
                        ));
                    }
                }
            }
        }

        let (owner_user_id, owner_name) = if req.personal || !can_manage_global {
            match owner {
                Some((uid, uname)) => (Some(uid), Some(uname)),
                None => {
                    if !can_manage_global {
                        return Err(BurlError::Forbidden(
                            "personal Git credentials require a persisted user account".to_string(),
                        ));
                    }
                    (None, None)
                }
            }
        } else {
            (None, None)
        };

        let secret_enc = match req
            .secret
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(plain) => {
                self.redactor.register_secret(plain);
                self.secret_box.encrypt_with_aad(plain, NS_GIT_CREDENTIALS, &id)?
            }
            None => existing
                .as_ref()
                .map(|e| e.secret_enc.clone())
                .ok_or_else(|| {
                    BurlError::InvalidRequest("secret token or SSH key is required".to_string())
                })?,
        };

        let rec = GitCredentialStored {
            id: id.clone(),
            name,
            host,
            kind: req.kind,
            username: req
                .username
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string),
            secret_enc,
            created_at: existing.map(|e| e.created_at).unwrap_or_else(Utc::now),
            owner_user_id,
            owner_name,
        };

        let json_str = serde_json::to_string(&rec)
            .map_err(|e| BurlError::Store(format!("serialize git credential failed: {e}")))?;
        self.store
            .upsert_setting(NS_GIT_CREDENTIALS, &id, &json_str)
            .await?;

        let scope = if rec.owner_user_id.is_some() {
            "personal".to_string()
        } else {
            "global".to_string()
        };
        Ok(GitCredentialPublic {
            id: rec.id,
            name: rec.name,
            host: rec.host,
            kind: rec.kind,
            username: rec.username,
            has_secret: true,
            created_at: rec.created_at,
            owner_user_id: rec.owner_user_id,
            owner_name: rec.owner_name,
            scope,
        })
    }

    pub async fn delete_git_credential_for_actor(
        &self,
        id: &str,
        actor: &ActorContext,
    ) -> Result<bool> {
        if let Some(raw) = self.store.get_setting(NS_GIT_CREDENTIALS, id).await? {
            if let Ok(rec) = serde_json::from_str::<GitCredentialStored>(&raw) {
                let allowed = match rec.owner_user_id {
                    None => actor.role.can_manage_system(),
                    Some(owner) => actor.role.can_manage_system() || actor.user_id == Some(owner),
                };
                if !allowed {
                    return Err(BurlError::Forbidden(
                        "you do not have permission to delete this Git credential".to_string(),
                    ));
                }
            }
        }
        self.store.delete_setting(NS_GIT_CREDENTIALS, id).await
    }

    /// Removes all personal Git credentials owned strictly by `user_id` during user offboarding.
    /// Team-global credentials (`owner_user_id == None`) and other users' credentials are never touched.
    pub async fn purge_user_git_credentials(&self, user_id: Uuid) -> usize {
        let Ok(rows) = self.store.list_settings(NS_GIT_CREDENTIALS).await else {
            return 0;
        };
        let mut removed = 0usize;
        for (key, raw) in rows {
            if let Ok(rec) = serde_json::from_str::<GitCredentialStored>(&raw) {
                if rec.owner_user_id == Some(user_id)
                    && self
                        .store
                        .delete_setting(NS_GIT_CREDENTIALS, &key)
                        .await
                        .unwrap_or(false)
                {
                    removed += 1;
                }
            }
        }
        removed
    }

    /// Resolves a matching Git credential for `remote_url` (or explicit `credential_id`),
    /// preferring `user_id`'s personal credentials before falling back to global team credentials.
    pub async fn resolve_git_auth_for_user(
        &self,
        remote_url: Option<&str>,
        credential_id: Option<&str>,
        user_id: Option<Uuid>,
    ) -> Result<Option<GitAuthEnv>> {
        let rows = self.store.list_settings(NS_GIT_CREDENTIALS).await?;
        let creds: Vec<GitCredentialStored> = rows
            .into_iter()
            .filter_map(|(_, raw)| serde_json::from_str::<GitCredentialStored>(&raw).ok())
            .filter(|c| c.owner_user_id.is_none() || (user_id.is_some() && c.owner_user_id == user_id))
            .collect();
        if creds.is_empty() {
            return Ok(None);
        }

        let selected = if let Some(cid) = credential_id.map(str::trim).filter(|s| !s.is_empty()) {
            creds.into_iter().find(|c| c.id == cid)
        } else if let Some(url) = remote_url {
            let host = extract_git_host(url);
            let want_kind = if is_ssh_git_url(url) {
                GitCredentialKind::SshKey
            } else {
                GitCredentialKind::HttpsToken
            };
            let personal: Vec<&GitCredentialStored> = creds
                .iter()
                .filter(|c| user_id.is_some() && c.owner_user_id == user_id)
                .collect();
            let global: Vec<&GitCredentialStored> =
                creds.iter().filter(|c| c.owner_user_id.is_none()).collect();
            let find_match = |list: &[&GitCredentialStored]| -> Option<GitCredentialStored> {
                list.iter()
                    .find(|c| {
                        c.kind == want_kind
                            && host.as_deref().is_some_and(|h| {
                                normalize_git_credential_host(&c.host).as_deref() == Some(h)
                            })
                    })
                    .or_else(|| list.iter().find(|c| c.kind == want_kind && c.host == "*"))
                    .map(|c| (*c).clone())
            };
            find_match(&personal).or_else(|| find_match(&global))
        } else {
            None
        };

        let Some(cred) = selected else {
            return Ok(None);
        };

        let secret = self.secret_box.decrypt_with_aad(&cred.secret_enc, NS_GIT_CREDENTIALS, &cred.id)?;
        self.redactor.register_secret(&secret);
        let nonce = Uuid::new_v4();

        match cred.kind {
            GitCredentialKind::HttpsToken => {
                let username = cred
                    .username
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .unwrap_or("x-access-token");
                let askpass_path = std::env::temp_dir().join(format!("burl-askpass-{nonce}.sh"));
                let script = format!(
                    "#!/bin/sh\ncase \"$1\" in\n  *[Uu]sername*) printf '%s\\n' {} ;;\n  *) printf '%s\\n' {} ;;\nesac\n",
                    posix_shell_quote(username),
                    posix_shell_quote(&secret),
                );
                write_restricted_file(&askpass_path, script.as_bytes(), 0o700)?;
                Ok(Some(GitAuthEnv {
                    envs: vec![
                        ("GIT_TERMINAL_PROMPT".to_string(), "0".to_string()),
                        (
                            "GIT_ASKPASS".to_string(),
                            askpass_path.display().to_string(),
                        ),
                    ],
                    temp_files: vec![askpass_path],
                }))
            }
            GitCredentialKind::SshKey => {
                let key_path = std::env::temp_dir().join(format!("burl-sshkey-{nonce}"));
                let mut key_body = secret;
                if !key_body.ends_with('\n') {
                    key_body.push('\n');
                }
                write_restricted_file(&key_path, key_body.as_bytes(), 0o600)?;
                let ssh_cmd = format!(
                    "ssh -i {} -o IdentitiesOnly=yes -o BatchMode=yes -o StrictHostKeyChecking=accept-new",
                    posix_shell_quote(&key_path.display().to_string())
                );
                Ok(Some(GitAuthEnv {
                    envs: vec![
                        ("GIT_TERMINAL_PROMPT".to_string(), "0".to_string()),
                        ("GIT_SSH_COMMAND".to_string(), ssh_cmd),
                    ],
                    temp_files: vec![key_path],
                }))
            }
        }
    }

    /// Resolves an HTTPS Personal Access Token for `host` (e.g. `quasar.techboredom.com` or
    /// `github.com`) for Forge REST API calls, preferring `user_id`'s personal token before
    /// falling back to global team credentials.
    pub async fn resolve_git_token_for_host(
        &self,
        host: &str,
        user_id: Option<Uuid>,
    ) -> Result<Option<(String, Option<String>)>> {
        let host_clean = host.trim().to_ascii_lowercase();
        if host_clean.is_empty() {
            return Ok(None);
        }
        let rows = self.store.list_settings(NS_GIT_CREDENTIALS).await?;
        let creds: Vec<GitCredentialStored> = rows
            .into_iter()
            .filter_map(|(_, raw)| serde_json::from_str::<GitCredentialStored>(&raw).ok())
            .filter(|c| {
                c.kind == GitCredentialKind::HttpsToken
                    && (c.owner_user_id.is_none()
                        || (user_id.is_some() && c.owner_user_id == user_id))
            })
            .collect();
        if creds.is_empty() {
            return Ok(None);
        }

        let personal: Vec<&GitCredentialStored> = creds
            .iter()
            .filter(|c| user_id.is_some() && c.owner_user_id == user_id)
            .collect();
        let global: Vec<&GitCredentialStored> = creds
            .iter()
            .filter(|c| c.owner_user_id.is_none())
            .collect();

        let find_match = |list: &[&GitCredentialStored]| -> Option<GitCredentialStored> {
            list.iter()
                .copied()
                .find(|c| {
                    normalize_git_credential_host(&c.host).as_deref() == Some(host_clean.as_str())
                })
                .or_else(|| list.iter().copied().find(|c| c.host == "*"))
                .cloned()
        };

        let Some(cred) = find_match(&personal).or_else(|| find_match(&global)) else {
            return Ok(None);
        };
        let token = self.secret_box.decrypt_with_aad(&cred.secret_enc, NS_GIT_CREDENTIALS, &cred.id)?;
        self.redactor.register_secret(&token);
        Ok(Some((token, cred.username.clone())))
    }

    // ---- Model Providers ----

    pub async fn list_providers(&self) -> Result<Vec<ModelProviderPublic>> {
        let rows = self.store.list_settings(NS_MODEL_PROVIDERS).await?;
        let mut out = Vec::new();
        for (_, raw) in rows {
            if let Ok(rec) = serde_json::from_str::<ModelProviderStored>(&raw) {
                out.push(ModelProviderPublic {
                    id: rec.id,
                    name: rec.name,
                    kind: rec.kind,
                    base_url: rec.base_url,
                    default_model: rec.default_model,
                    has_api_key: rec.api_key_enc.is_some(),
                    is_default: rec.is_default,
                    created_at: rec.created_at,
                });
            }
        }
        out.sort_by(|a, b| {
            b.is_default
                .cmp(&a.is_default)
                .then_with(|| a.name.cmp(&b.name))
        });
        Ok(out)
    }

    pub async fn upsert_provider(
        &self,
        req: UpsertModelProviderRequest,
    ) -> Result<ModelProviderPublic> {
        let name = req.name.trim().to_string();
        let base_url = req.base_url.trim().trim_end_matches('/').to_string();
        if name.is_empty() {
            return Err(BurlError::InvalidRequest(
                "provider name cannot be empty".to_string(),
            ));
        }
        if !(base_url.starts_with("http://") || base_url.starts_with("https://")) {
            return Err(BurlError::InvalidRequest(
                "provider base_url must start with http:// or https://".to_string(),
            ));
        }

        let id = req
            .id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| Uuid::new_v4().to_string());

        let existing = match self.store.get_setting(NS_MODEL_PROVIDERS, &id).await? {
            Some(raw) => serde_json::from_str::<ModelProviderStored>(&raw).ok(),
            None => None,
        };

        let api_key_enc = match req.api_key.as_deref().map(str::trim) {
            Some("") => existing.as_ref().and_then(|e| e.api_key_enc.clone()),
            Some(plain) => {
                self.redactor.register_secret(plain);
                Some(self.secret_box.encrypt_with_aad(plain, NS_MODEL_PROVIDERS, &id)?)
            }
            None => existing.as_ref().and_then(|e| e.api_key_enc.clone()),
        };

        // If marked as default, unset previous defaults cleanly
        if req.is_default {
            for (other_id, raw) in self.store.list_settings(NS_MODEL_PROVIDERS).await? {
                if other_id == id {
                    continue;
                }
                if let Ok(mut other) = serde_json::from_str::<ModelProviderStored>(&raw) {
                    if other.is_default {
                        other.is_default = false;
                        if let Ok(encoded) = serde_json::to_string(&other) {
                            let _ = self
                                .store
                                .upsert_setting(NS_MODEL_PROVIDERS, &other_id, &encoded)
                                .await;
                        }
                    }
                }
            }
        }

        let rec = ModelProviderStored {
            id: id.clone(),
            name,
            kind: req.kind,
            base_url,
            api_key_enc,
            default_model: req
                .default_model
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string),
            is_default: req.is_default,
            created_at: existing.map(|e| e.created_at).unwrap_or_else(Utc::now),
        };

        let json_str = serde_json::to_string(&rec)
            .map_err(|e| BurlError::Store(format!("serialize provider failed: {e}")))?;
        self.store
            .upsert_setting(NS_MODEL_PROVIDERS, &id, &json_str)
            .await?;

        Ok(ModelProviderPublic {
            id: rec.id,
            name: rec.name,
            kind: rec.kind,
            base_url: rec.base_url,
            default_model: rec.default_model,
            has_api_key: rec.api_key_enc.is_some(),
            is_default: rec.is_default,
            created_at: rec.created_at,
        })
    }

    pub async fn delete_provider(&self, id: &str) -> Result<bool> {
        self.store.delete_setting(NS_MODEL_PROVIDERS, id).await
    }

    async fn fetch_provider_models(
        &self,
        rec: &ModelProviderStored,
    ) -> std::result::Result<Vec<String>, String> {
        if let Ok(parsed) = reqwest::Url::parse(&rec.base_url) {
            if let Some(host) = parsed.host_str() {
                if let Ok(ip) = host.trim_matches(['[', ']']).parse::<std::net::IpAddr>() {
                    if is_cloud_metadata_ip(ip) {
                        return Err("refusing to contact cloud metadata IP".to_string());
                    }
                } else if let Ok(addrs) = tokio::net::lookup_host((
                    host,
                    parsed.port_or_known_default().unwrap_or(443),
                ))
                .await
                {
                    if addrs.into_iter().any(|a| is_cloud_metadata_ip(a.ip())) {
                        return Err("provider host resolved to cloud metadata IP".to_string());
                    }
                }
            }
        }
        let api_key = match rec.api_key_enc.as_deref() {
            Some(enc) => self.secret_box.decrypt_with_aad(enc, NS_MODEL_PROVIDERS, &rec.id).ok(),
            None => None,
        };

        if rec.kind == ModelProviderKind::Ollama {
            let root = rec
                .base_url
                .trim_end_matches('/')
                .strip_suffix("/v1")
                .unwrap_or(rec.base_url.trim_end_matches('/'));
            let tags_url = format!("{root}/api/tags");
            if let Ok(resp) = self.http.get(&tags_url).send().await {
                if resp.status().is_success() {
                    if let Ok(val) = resp.json::<Value>().await {
                        if let Some(arr) = val.get("models").and_then(|v| v.as_array()) {
                            let models: Vec<String> = arr
                                .iter()
                                .filter_map(|m| {
                                    m.get("name")
                                        .or_else(|| m.get("model"))
                                        .and_then(|v| v.as_str())
                                        .map(ToString::to_string)
                                })
                                .collect();
                            return Ok(models);
                        }
                    }
                }
            }
        }

        if rec.kind == ModelProviderKind::AwsBedrock {
            let base = burl_agent::native::normalize_bedrock_base_url(&rec.base_url);
            let region = burl_agent::native::extract_bedrock_region(&base);
            let control_url = if base.contains("amazonaws.com") {
                format!("https://bedrock.{region}.amazonaws.com/foundation-models?byOutputModality=TEXT")
            } else {
                format!("{base}/foundation-models?byOutputModality=TEXT")
            };
            let mut req = self.http.get(&control_url);
            if let Some(k) = api_key.as_deref().filter(|s| !s.trim().is_empty()) {
                if let Some((ak, sk, st)) = burl_agent::native::parse_aws_sigv4_credentials(k) {
                    let sig_headers = burl_agent::native::sign_aws_sigv4(
                        "GET",
                        &control_url,
                        &region,
                        "bedrock",
                        ak,
                        sk,
                        st,
                        b"",
                    )?;
                    for (hk, hv) in sig_headers {
                        req = req.header(hk, hv);
                    }
                } else {
                    let tok = k
                        .trim()
                        .strip_prefix("bearer:")
                        .or_else(|| k.trim().strip_prefix("Bearer "))
                        .unwrap_or(k.trim());
                    req = req.bearer_auth(tok);
                }
            }
            let resp = req
                .send()
                .await
                .map_err(|e| format!("connection failed ({control_url}): {e}"))?;
            let status = resp.status();
            if status.is_success() {
                if let Ok(val) = resp.json::<Value>().await {
                    let mut models: Vec<String> = val
                        .get("modelSummaries")
                        .and_then(|v| v.as_array())
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|m| {
                                    m.get("modelId")
                                        .and_then(|v| v.as_str())
                                        .map(ToString::to_string)
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    models.sort();
                    models.dedup();
                    if !models.is_empty() {
                        return Ok(models);
                    }
                }
            } else if status.as_u16() == 401 {
                let txt = resp.text().await.unwrap_or_default();
                return Err(format!(
                    "HTTP 401 from {control_url}: {}",
                    txt.chars().take(180).collect::<String>()
                ));
            }
            // Runtime-only Bedrock API keys may lack control-plane ListFoundationModels permission (403);
            // return a curated catalog of Bedrock Converse models when the endpoint is reachable.
            return Ok(vec![
                "anthropic.claude-sonnet-4-20250514-v1:0".to_string(),
                "anthropic.claude-3-7-sonnet-20250219-v1:0".to_string(),
                "anthropic.claude-3-5-haiku-20241022-v1:0".to_string(),
                "amazon.nova-pro-v1:0".to_string(),
                "meta.llama3-3-70b-instruct-v1:0".to_string(),
            ]);
        }

        let models_url = match rec.kind {
            ModelProviderKind::Anthropic => {
                format!("{}/v1/models", rec.base_url.trim_end_matches('/'))
            }
            ModelProviderKind::AzureFoundry => {
                let clean = rec.base_url.trim().trim_end_matches('/');
                let (without_q, existing_q) = match clean.split_once('?') {
                    Some((p, q)) => (p.trim_end_matches('/'), Some(q)),
                    None => (clean, None),
                };
                if without_q.ends_with("/openai/v1") || without_q.ends_with("/v1") {
                    format!("{without_q}/models")
                } else if without_q.ends_with("/models") {
                    let q = existing_q.unwrap_or("api-version=2024-05-01-preview");
                    format!("{without_q}/info?{q}")
                } else {
                    let q = existing_q.unwrap_or("api-version=2024-10-21");
                    format!("{without_q}/openai/deployments?{q}")
                }
            }
            ModelProviderKind::VertexAi => {
                let norm = burl_agent::native::normalize_vertex_base_url(&rec.base_url);
                format!("{}/models", norm.trim_end_matches('/'))
            }
            _ => {
                if rec.base_url.trim_end_matches('/').ends_with("/v1") {
                    format!("{}/models", rec.base_url.trim_end_matches('/'))
                } else {
                    format!("{}/v1/models", rec.base_url.trim_end_matches('/'))
                }
            }
        };

        let mut req = self.http.get(&models_url);
        if rec.kind == ModelProviderKind::Anthropic {
            req = req.header("anthropic-version", "2023-06-01");
            if let Some(k) = api_key.as_deref() {
                req = req.header("x-api-key", k);
            }
        } else if rec.kind == ModelProviderKind::Bifrost {
            if let Some(k) = api_key.as_deref().filter(|s| !s.trim().is_empty()) {
                req = req.header("x-bf-vk", k);
            }
        } else if rec.kind == ModelProviderKind::AzureFoundry {
            if let Some(k) = api_key.as_deref().filter(|s| !s.trim().is_empty()) {
                if let Some(tok) = k
                    .strip_prefix("bearer:")
                    .or_else(|| k.strip_prefix("Bearer "))
                {
                    req = req.bearer_auth(tok.trim());
                } else {
                    req = req.header("api-key", k);
                }
            }
        } else if rec.kind == ModelProviderKind::VertexAi {
            if let Some(k) = api_key.as_deref().filter(|s| !s.trim().is_empty()) {
                if k.starts_with("AIza") {
                    req = req.header("x-goog-api-key", k);
                } else {
                    let tok = k
                        .strip_prefix("bearer:")
                        .or_else(|| k.strip_prefix("Bearer "))
                        .unwrap_or(k);
                    req = req.bearer_auth(tok.trim());
                }
            }
        } else if let Some(k) = api_key.as_deref().filter(|s| !s.trim().is_empty()) {
            req = req.bearer_auth(k);
        }

        let resp = req
            .send()
            .await
            .map_err(|e| format!("connection failed ({models_url}): {e}"))?;
        let status = resp.status();
        if !status.is_success() {
            // Vertex AI OpenAI-compatible endpoints often return 404 for GET /models; surface
            // curated Model Garden defaults when reachable while still failing on 401/403.
            if rec.kind == ModelProviderKind::VertexAi && status.as_u16() == 404 {
                return Ok(vec![
                    "google/gemini-2.5-pro".to_string(),
                    "google/gemini-2.5-flash".to_string(),
                    "google/gemini-2.0-flash".to_string(),
                    "anthropic/claude-sonnet-4-20250514".to_string(),
                ]);
            }
            let txt = resp.text().await.unwrap_or_default();
            return Err(format!(
                "HTTP {} from {}: {}",
                status.as_u16(),
                models_url,
                txt.chars().take(180).collect::<String>()
            ));
        }

        let val: Value = resp
            .json()
            .await
            .map_err(|e| format!("invalid JSON from {models_url}: {e}"))?;
        let mut models: Vec<String> = val
            .get("data")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|m| {
                        m.get("id")
                            .or_else(|| m.get("model"))
                            .and_then(|v| v.as_str())
                            .map(ToString::to_string)
                    })
                    .collect()
            })
            .unwrap_or_default();
        if models.is_empty() {
            if let Some(model_name) = val.get("model_name").and_then(|v| v.as_str()) {
                models.push(model_name.to_string());
            }
        }
        models.sort();
        models.dedup();
        Ok(models)
    }

    pub async fn test_provider(&self, id: &str) -> Result<ProviderTestResult> {
        let Some(raw) = self.store.get_setting(NS_MODEL_PROVIDERS, id).await? else {
            return Err(BurlError::InvalidRequest(format!(
                "provider '{id}' not found"
            )));
        };
        let rec: ModelProviderStored = serde_json::from_str(&raw)
            .map_err(|e| BurlError::Store(format!("corrupt provider record: {e}")))?;

        let started = Instant::now();
        match self.fetch_provider_models(&rec).await {
            Ok(models) => Ok(ProviderTestResult {
                ok: true,
                latency_ms: started.elapsed().as_millis() as u64,
                models,
                error: None,
            }),
            Err(err) => Ok(ProviderTestResult {
                ok: false,
                latency_ms: started.elapsed().as_millis() as u64,
                models: Vec::new(),
                error: Some(err),
            }),
        }
    }

    pub async fn discover_models(&self) -> Result<Vec<DiscoveredModel>> {
        let rows = self.store.list_settings(NS_MODEL_PROVIDERS).await?;
        let providers: Vec<ModelProviderStored> = rows
            .into_iter()
            .filter_map(|(_, raw)| serde_json::from_str::<ModelProviderStored>(&raw).ok())
            .collect();

        if providers.is_empty() {
            // Fall back to environment-configured provider so single-server setups still populate the picker
            if let Some(env_cfg) = detect_native_provider(None) {
                let (kind, pname, prefix) = match env_cfg.provider {
                    LlmProvider::Anthropic => (
                        ModelProviderKind::Anthropic,
                        "Environment (Anthropic)".to_string(),
                        "anthropic",
                    ),
                    LlmProvider::Bifrost => (
                        ModelProviderKind::Bifrost,
                        "Environment (Bifrost)".to_string(),
                        "bifrost",
                    ),
                    LlmProvider::Litellm => (
                        ModelProviderKind::Litellm,
                        "Environment (LiteLLM)".to_string(),
                        "litellm",
                    ),
                    LlmProvider::AwsBedrock => (
                        ModelProviderKind::AwsBedrock,
                        "Environment (AWS Bedrock)".to_string(),
                        "bedrock",
                    ),
                    LlmProvider::AzureFoundry => (
                        ModelProviderKind::AzureFoundry,
                        "Environment (Azure AI Foundry)".to_string(),
                        "azure",
                    ),
                    LlmProvider::VertexAi => (
                        ModelProviderKind::VertexAi,
                        "Environment (Google Vertex AI)".to_string(),
                        "vertex",
                    ),
                    LlmProvider::OpenAiCompatible => (
                        ModelProviderKind::OpenaiCompatible,
                        "Environment (OpenAI-Compatible)".to_string(),
                        "env",
                    ),
                };
                return Ok(vec![DiscoveredModel {
                    qualified_id: format!("{prefix}/{}", env_cfg.model),
                    id: env_cfg.model,
                    provider_id: prefix.to_string(),
                    provider_name: pname,
                    provider_kind: kind,
                }]);
            }
            return Ok(Vec::new());
        }

        let ollama_count = providers
            .iter()
            .filter(|p| p.kind == ModelProviderKind::Ollama)
            .count();
        let anthropic_count = providers
            .iter()
            .filter(|p| p.kind == ModelProviderKind::Anthropic)
            .count();
        let bifrost_count = providers
            .iter()
            .filter(|p| p.kind == ModelProviderKind::Bifrost)
            .count();
        let litellm_count = providers
            .iter()
            .filter(|p| p.kind == ModelProviderKind::Litellm)
            .count();
        let bedrock_count = providers
            .iter()
            .filter(|p| p.kind == ModelProviderKind::AwsBedrock)
            .count();
        let azure_count = providers
            .iter()
            .filter(|p| p.kind == ModelProviderKind::AzureFoundry)
            .count();
        let vertex_count = providers
            .iter()
            .filter(|p| p.kind == ModelProviderKind::VertexAi)
            .count();

        // Fetch models from all configured providers concurrently with a per-provider timeout
        // so one slow or unreachable endpoint never blocks the model picker.
        let futures = providers.iter().map(|rec| async move {
            let fetched = tokio::time::timeout(
                Duration::from_secs(4),
                self.fetch_provider_models(rec),
            )
            .await
            .ok()
            .and_then(|res| res.ok())
            .unwrap_or_default();
            (rec, fetched)
        });
        let results = futures_util::future::join_all(futures).await;

        let mut out = Vec::new();
        for (rec, fetched_models) in results {
            let prefix = match rec.kind {
                ModelProviderKind::Ollama if ollama_count == 1 => "ollama",
                ModelProviderKind::Anthropic if anthropic_count == 1 => "anthropic",
                ModelProviderKind::Bifrost if bifrost_count == 1 => "bifrost",
                ModelProviderKind::Litellm if litellm_count == 1 => "litellm",
                ModelProviderKind::AwsBedrock if bedrock_count == 1 => "bedrock",
                ModelProviderKind::AzureFoundry if azure_count == 1 => "azure",
                ModelProviderKind::VertexAi if vertex_count == 1 => "vertex",
                _ => rec.id.as_str(),
            };

            let mut ordered: Vec<String> = Vec::new();
            if let Some(def) = rec
                .default_model
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                ordered.push(def.to_string());
            }
            for m in fetched_models.into_iter().take(100) {
                if !ordered.iter().any(|existing| existing == &m) {
                    ordered.push(m);
                }
            }

            for m in ordered {
                out.push(DiscoveredModel {
                    qualified_id: format!("{prefix}/{m}"),
                    id: m,
                    provider_id: rec.id.clone(),
                    provider_name: rec.name.clone(),
                    provider_kind: rec.kind,
                });
            }
        }
        Ok(out)
    }

    /// Resolves the `NativeProviderConfig` for the Native Rust Agent by checking
    /// UI-configured providers first, then falling back to server environment variables.
    pub async fn resolve_native_provider(
        &self,
        requested_model: Option<&str>,
    ) -> Option<NativeProviderConfig> {
        let req = requested_model.map(str::trim).filter(|s| !s.is_empty());
        let rows = self
            .store
            .list_settings(NS_MODEL_PROVIDERS)
            .await
            .unwrap_or_default();
        let providers: Vec<ModelProviderStored> = rows
            .into_iter()
            .filter_map(|(_, raw)| serde_json::from_str(&raw).ok())
            .collect();

        if let Some(m) = req {
            // 1. Match explicit `<provider_id|name|kind>/<model>`
            if let Some((prefix, rest)) = m.split_once('/') {
                if prefix == "env" {
                    return detect_native_provider(Some(m));
                }
                let matched = providers
                    .iter()
                    .find(|p| p.id == prefix || p.name.eq_ignore_ascii_case(prefix))
                    .or_else(|| match prefix.to_ascii_lowercase().as_str() {
                        "ollama" => providers
                            .iter()
                            .find(|p| p.kind == ModelProviderKind::Ollama),
                        "anthropic" => providers
                            .iter()
                            .find(|p| p.kind == ModelProviderKind::Anthropic),
                        "bifrost" => providers
                            .iter()
                            .find(|p| p.kind == ModelProviderKind::Bifrost),
                        "litellm" => providers
                            .iter()
                            .find(|p| p.kind == ModelProviderKind::Litellm),
                        "bedrock" | "aws-bedrock" => providers
                            .iter()
                            .find(|p| p.kind == ModelProviderKind::AwsBedrock),
                        "azure" | "azure-foundry" => providers
                            .iter()
                            .find(|p| p.kind == ModelProviderKind::AzureFoundry),
                        "vertex" | "vertex-ai" => providers
                            .iter()
                            .find(|p| p.kind == ModelProviderKind::VertexAi),
                        "openai" => providers.iter().find(|p| {
                            matches!(
                                p.kind,
                                ModelProviderKind::OpenaiCompatible
                                    | ModelProviderKind::LmStudio
                                    | ModelProviderKind::Vllm
                            )
                        }),
                        _ => None,
                    });
                if let Some(rec) = matched {
                    return Some(self.provider_to_native_config(rec, Some(rest)));
                }
            }

            // 2. Match unqualified model name against any provider's configured default_model
            if let Some(rec) = providers.iter().find(|p| {
                p.default_model
                    .as_deref()
                    .is_some_and(|def| def.trim().eq_ignore_ascii_case(m))
            }) {
                return Some(self.provider_to_native_config(rec, Some(m)));
            }
        }

        // 3. Use configured default provider (or first configured provider)
        if let Some(rec) = providers
            .iter()
            .find(|p| p.is_default)
            .or_else(|| providers.first())
        {
            return Some(self.provider_to_native_config(rec, req));
        }

        // 4. Fall back to process environment variables
        detect_native_provider(req)
    }

    fn provider_to_native_config(
        &self,
        rec: &ModelProviderStored,
        model_override: Option<&str>,
    ) -> NativeProviderConfig {
        let api_key = rec
            .api_key_enc
            .as_deref()
            .and_then(|enc| self.secret_box.decrypt_with_aad(enc, NS_MODEL_PROVIDERS, &rec.id).ok())
            .unwrap_or_else(|| {
                if rec.kind == ModelProviderKind::Ollama {
                    "ollama".to_string()
                } else {
                    String::new()
                }
            });
        let provider = match rec.kind {
            ModelProviderKind::Anthropic => LlmProvider::Anthropic,
            ModelProviderKind::Bifrost => LlmProvider::Bifrost,
            ModelProviderKind::Litellm => LlmProvider::Litellm,
            ModelProviderKind::AwsBedrock => LlmProvider::AwsBedrock,
            ModelProviderKind::AzureFoundry => LlmProvider::AzureFoundry,
            ModelProviderKind::VertexAi => LlmProvider::VertexAi,
            _ => LlmProvider::OpenAiCompatible,
        };
        let base_url = ensure_v1_url(&rec.base_url, rec.kind);
        let model = model_override
            .map(ToString::to_string)
            .or_else(|| rec.default_model.clone())
            .unwrap_or_else(|| match rec.kind {
                ModelProviderKind::Anthropic => "claude-sonnet-4-20250514".to_string(),
                ModelProviderKind::Ollama => "qwen2.5-coder:latest".to_string(),
                ModelProviderKind::Bifrost => "openai/gpt-4o-mini".to_string(),
                ModelProviderKind::Litellm => "gpt-4o-mini".to_string(),
                ModelProviderKind::AwsBedrock => "anthropic.claude-sonnet-4-20250514-v1:0".to_string(),
                ModelProviderKind::AzureFoundry => "gpt-4o".to_string(),
                ModelProviderKind::VertexAi => "google/gemini-2.5-pro".to_string(),
                _ => "gpt-4o-mini".to_string(),
            });
        NativeProviderConfig {
            provider,
            base_url,
            api_key,
            model,
        }
    }

    /// Resolves the full Phase 11 [`NativeRoutingConfig`] (primary model, explicit + secondary
    /// Settings fallback providers, optional fast/auxiliary model for compaction & sub-agents,
    /// compaction threshold, and system prompt profile).
    pub async fn resolve_native_routing(
        &self,
        requested_model: Option<&str>,
        requested_orchestrator: Option<&str>,
    ) -> Option<NativeRoutingConfig> {
        let native_rt = self.resolve_runtime_config(AgentKind::Native).await;
        let effective_model = requested_model
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                native_rt
                    .as_ref()
                    .and_then(|rt| rt.default_model.as_deref())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            });

        let primary = self.resolve_native_provider(effective_model).await?;
        let mut cfg = NativeRoutingConfig::from_primary(primary.clone());

        let rt_env = |key: &str| -> Option<String> {
            native_rt
                .as_ref()
                .and_then(|rt| rt.env_vars.get(key))
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
                .or_else(|| {
                    std::env::var(key)
                        .ok()
                        .map(|v| v.trim().to_string())
                        .filter(|v| !v.is_empty())
                })
        };

        let mut push_unique = |cand: NativeProviderConfig| {
            let same_primary =
                cand.model == cfg.primary.model && cand.base_url == cfg.primary.base_url;
            let already = cfg
                .fallbacks
                .iter()
                .any(|f| f.model == cand.model && f.base_url == cand.base_url);
            if !same_primary && !already {
                cfg.fallbacks.push(cand);
            }
        };

        // 1. Explicit fallback models from Native runtime config or BURL_LLM_FALLBACK_MODELS
        if let Some(raw_fallbacks) = rt_env("BURL_LLM_FALLBACK_MODELS") {
            for spec in raw_fallbacks.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                if let Some(fb) = self.resolve_native_provider(Some(spec)).await {
                    push_unique(fb);
                }
            }
        }

        // 2. Secondary configured Model Providers in Settings UI act as automatic failover targets
        if let Ok(rows) = self.store.list_settings(NS_MODEL_PROVIDERS).await {
            let providers: Vec<ModelProviderStored> = rows
                .into_iter()
                .filter_map(|(_, raw)| serde_json::from_str(&raw).ok())
                .collect();
            for rec in &providers {
                push_unique(self.provider_to_native_config(rec, None));
            }
        }

        // 3. Fast/auxiliary model for compaction & read-only sub-agents
        if let Some(fast_spec) = rt_env("BURL_LLM_FAST_MODEL") {
            cfg.fast_provider = self.resolve_native_provider(Some(&fast_spec)).await;
        }

        // 3b. Optional Orchestrator model (per-job override or Native runtime default / env)
        let explicit_orch = requested_orchestrator
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let orchestrator_disabled = explicit_orch
            .is_some_and(|s| matches!(s.to_ascii_lowercase().as_str(), "none" | "off"));
        if !orchestrator_disabled {
            let orch_spec = explicit_orch
                .map(ToString::to_string)
                .or_else(|| {
                    native_rt
                        .as_ref()
                        .and_then(|rt| rt.orchestrator_model.clone())
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                })
                .or_else(|| rt_env("BURL_LLM_ORCHESTRATOR_MODEL"));
            if let Some(spec) = orch_spec {
                if !matches!(spec.to_ascii_lowercase().as_str(), "none" | "off") {
                    cfg.orchestrator_provider = self.resolve_native_provider(Some(&spec)).await;
                }
            }
        }
        cfg.orchestrator_thinking_token_budget = native_rt
            .as_ref()
            .and_then(|rt| rt.orchestrator_thinking_token_budget)
            .filter(|&b| b > 0)
            .or_else(|| {
                rt_env("BURL_LLM_ORCHESTRATOR_THINKING_BUDGET")
                    .and_then(|s| s.parse::<u32>().ok())
                    .filter(|&b| b > 0)
            });

        // 4. Optional compaction threshold & system prompt overrides
        if let Some(tok_str) = rt_env("BURL_NATIVE_COMPACT_TOKENS") {
            if let Ok(v) = tok_str.parse::<u64>() {
                if v >= 2_000 {
                    cfg.compact_threshold_tokens = Some(v);
                }
            }
        }
        if let Some(prof) = native_rt
            .as_ref()
            .and_then(|rt| rt.system_prompt_profile.clone())
            .or_else(|| rt_env("BURL_AGENT_PROFILE"))
        {
            cfg.system_prompt_profile = Some(prof);
        }
        if let Some(custom) = native_rt
            .as_ref()
            .and_then(|rt| rt.system_prompt.clone())
            .or_else(|| rt_env("BURL_NATIVE_SYSTEM_PROMPT"))
        {
            cfg.custom_system_prompt = Some(custom);
        }
        if native_rt
            .as_ref()
            .is_some_and(|rt| rt.system_prompt_replace)
            || rt_env("BURL_NATIVE_SYSTEM_PROMPT_REPLACE").is_some_and(|v| {
                matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes")
            })
        {
            cfg.system_prompt_replace = true;
        }

        Some(cfg)
    }


    // ---- External CLI Runtime Configs ----

    pub async fn list_runtime_configs(&self) -> Result<Vec<RuntimeConfigPublic>> {
        let rows = self.store.list_settings(NS_RUNTIME_CONFIGS).await?;
        let mut by_kind: BTreeMap<String, RuntimeConfigStored> = BTreeMap::new();
        for (k, raw) in rows {
            if let Ok(rec) = serde_json::from_str::<RuntimeConfigStored>(&raw) {
                by_kind.insert(k, rec);
            }
        }

        let mut out = Vec::new();
        for kind in [
            AgentKind::Native,
            AgentKind::ClaudeCode,
            AgentKind::OpenCode,
            AgentKind::Pi,
            AgentKind::Antigravity,
            AgentKind::Acp,
        ] {
            if let Some(rec) = by_kind.remove(kind.as_str()) {
                out.push(RuntimeConfigPublic {
                    kind,
                    binary_path: rec.binary_path,
                    default_model: rec.default_model,
                    orchestrator_model: rec.orchestrator_model,
                    orchestrator_thinking_token_budget: rec.orchestrator_thinking_token_budget,
                    system_prompt_profile: rec.system_prompt_profile,
                    system_prompt: rec.system_prompt,
                    system_prompt_replace: rec.system_prompt_replace,
                    extra_args: rec.extra_args,
                    env_vars: rec.env_vars,
                    secret_env_keys: rec.secret_env_enc.keys().cloned().collect(),
                    updated_at: Some(rec.updated_at),
                });
            } else {
                out.push(RuntimeConfigPublic {
                    kind,
                    binary_path: None,
                    default_model: None,
                    orchestrator_model: None,
                    orchestrator_thinking_token_budget: None,
                    system_prompt_profile: None,
                    system_prompt: None,
                    system_prompt_replace: false,
                    extra_args: Vec::new(),
                    env_vars: BTreeMap::new(),
                    secret_env_keys: Vec::new(),
                    updated_at: None,
                });
            }
        }
        Ok(out)
    }

    pub async fn upsert_runtime_config(
        &self,
        kind: AgentKind,
        req: UpsertRuntimeConfigRequest,
    ) -> Result<RuntimeConfigPublic> {
        let key = kind.as_str();
        let existing = match self.store.get_setting(NS_RUNTIME_CONFIGS, key).await? {
            Some(raw) => serde_json::from_str::<RuntimeConfigStored>(&raw).ok(),
            None => None,
        };

        let mut secret_env_enc = existing.map(|e| e.secret_env_enc).unwrap_or_default();

        for rm in &req.remove_secret_keys {
            secret_env_enc.remove(rm.trim());
        }

        for (env_k, env_v) in req.secret_env_vars {
            let clean_k = env_k.trim().to_string();
            let clean_v = env_v.trim().to_string();
            if clean_k.is_empty() || clean_v.is_empty() {
                continue;
            }
            if is_blocked_child_env(&clean_k) {
                return Err(BurlError::InvalidRequest(format!(
                    "cannot override control-plane secret '{clean_k}'"
                )));
            }
            self.redactor.register_secret(&clean_v);
            secret_env_enc.insert(clean_k, self.secret_box.encrypt_with_aad(&clean_v, NS_RUNTIME_CONFIGS, key)?);
        }

        let mut clean_env = BTreeMap::new();
        for (k, v) in req.env_vars {
            let ck = k.trim().to_string();
            if ck.is_empty() || is_blocked_child_env(&ck) {
                continue;
            }
            clean_env.insert(ck, v);
        }

        let rec = RuntimeConfigStored {
            kind,
            binary_path: req
                .binary_path
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string),
            default_model: req
                .default_model
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string),
            orchestrator_model: req
                .orchestrator_model
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string),
            orchestrator_thinking_token_budget: req
                .orchestrator_thinking_token_budget
                .filter(|&b| b > 0),
            system_prompt_profile: req
                .system_prompt_profile
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string),
            system_prompt: req
                .system_prompt
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string),
            system_prompt_replace: req.system_prompt_replace,
            extra_args: req
                .extra_args
                .into_iter()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect(),
            env_vars: clean_env,
            secret_env_enc,
            updated_at: Utc::now(),
        };

        let json_str = serde_json::to_string(&rec)
            .map_err(|e| BurlError::Store(format!("serialize runtime config failed: {e}")))?;
        self.store
            .upsert_setting(NS_RUNTIME_CONFIGS, key, &json_str)
            .await?;

        Ok(RuntimeConfigPublic {
            kind,
            binary_path: rec.binary_path,
            default_model: rec.default_model,
            orchestrator_model: rec.orchestrator_model,
            orchestrator_thinking_token_budget: rec.orchestrator_thinking_token_budget,
            system_prompt_profile: rec.system_prompt_profile,
            system_prompt: rec.system_prompt,
            system_prompt_replace: rec.system_prompt_replace,
            extra_args: rec.extra_args,
            env_vars: rec.env_vars,
            secret_env_keys: rec.secret_env_enc.keys().cloned().collect(),
            updated_at: Some(rec.updated_at),
        })
    }

    pub async fn resolve_runtime_config(&self, kind: AgentKind) -> Option<ResolvedRuntimeConfig> {
        let raw = self
            .store
            .get_setting(NS_RUNTIME_CONFIGS, kind.as_str())
            .await
            .ok()??;
        let rec: RuntimeConfigStored = serde_json::from_str(&raw).ok()?;
        let mut env_vars = rec.env_vars;
        for (k, enc) in rec.secret_env_enc {
            match self.secret_box.decrypt_with_aad(&enc, NS_RUNTIME_CONFIGS, kind.as_str()) {
                Ok(plain) => {
                    self.redactor.register_secret(&plain);
                    env_vars.insert(k, plain);
                }
                Err(e) => {
                    warn!(runtime = %kind, env_key = %k, error = %e, "failed to decrypt runtime secret");
                }
            }
        }
        Some(ResolvedRuntimeConfig {
            binary_path: rec.binary_path,
            default_model: rec.default_model,
            orchestrator_model: rec.orchestrator_model,
            orchestrator_thinking_token_budget: rec.orchestrator_thinking_token_budget,
            system_prompt_profile: rec.system_prompt_profile,
            system_prompt: rec.system_prompt,
            system_prompt_replace: rec.system_prompt_replace,
            extra_args: rec.extra_args,
            env_vars,
        })
    }

    pub async fn test_runtime(&self, kind: AgentKind) -> Result<RuntimeTestResult> {
        let cfg = self.resolve_runtime_config(kind).await;
        let binary_override = cfg.as_ref().and_then(|c| c.binary_path.as_deref());
        let resolved: Option<(String, String)> = if kind == AgentKind::Acp {
            burl_agent::acp::resolve_acp_command(binary_override).map(|(prog, args)| {
                let display = if args.is_empty() {
                    prog.clone()
                } else {
                    format!("{prog} {}", args.join(" "))
                };
                (prog, display)
            })
        } else {
            resolve_binary(kind, binary_override).map(|pb| {
                let s = pb.display().to_string();
                (s.clone(), s)
            })
        };
        let Some((program, bin)) = resolved else {
            return Ok(RuntimeTestResult {
                ok: false,
                kind,
                binary: None,
                version_output: None,
                error: Some(format!("executable for '{kind}' not found on PATH")),
            });
        };
        let mut cmd = Command::new(&program);
        scrub_std_command_env(cmd.as_std_mut());
        if let Some(c) = &cfg {
            for (k, v) in &c.env_vars {
                cmd.env(k, v);
            }
        }
        cmd.arg("--version")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        match tokio::time::timeout(Duration::from_secs(5), cmd.output()).await {
            Ok(Ok(out)) => {
                let text = format!(
                    "{}{}",
                    String::from_utf8_lossy(&out.stdout),
                    String::from_utf8_lossy(&out.stderr)
                )
                .trim()
                .to_string();
                Ok(RuntimeTestResult {
                    ok: out.status.success(),
                    kind,
                    binary: Some(bin),
                    version_output: (!text.is_empty()).then_some(self.redactor.redact_str(&text)),
                    error: if out.status.success() {
                        None
                    } else {
                        Some(format!("exited with {}", out.status))
                    },
                })
            }
            Ok(Err(e)) => Ok(RuntimeTestResult {
                ok: false,
                kind,
                binary: Some(bin),
                version_output: None,
                error: Some(format!("failed to execute: {e}")),
            }),
            Err(_) => Ok(RuntimeTestResult {
                ok: false,
                kind,
                binary: Some(bin),
                version_output: None,
                error: Some("version check timed out after 5s".to_string()),
            }),
        }
    }

    // ---- Pluggable Agent Runtimes (Phase 13) ----

    fn load_runtime_plugins_from_dir(dir: &Path) -> Vec<RuntimePluginDef> {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.to_ascii_lowercase())
                .unwrap_or_default();
            if !matches!(ext.as_str(), "yaml" | "yml" | "json") {
                continue;
            }
            let Ok(raw) = std::fs::read_to_string(&path) else {
                continue;
            };
            let parsed: std::result::Result<RuntimePluginDef, String> = if ext == "json" {
                serde_json::from_str(&raw).map_err(|e| e.to_string())
            } else {
                serde_yaml::from_str(&raw).map_err(|e| e.to_string())
            };
            match parsed {
                Ok(mut def) => {
                    if let Ok(norm_id) = validate_runtime_plugin_id(&def.id) {
                        def.id = norm_id;
                        if validate_runtime_plugin(&def).is_ok() {
                            out.push(def);
                        } else {
                            warn!(path = %path.display(), "ignoring invalid runtime plugin manifest");
                        }
                    } else {
                        warn!(path = %path.display(), "ignoring runtime plugin manifest with invalid id");
                    }
                }
                Err(e) => {
                    warn!(path = %path.display(), error = %e, "failed to parse runtime plugin manifest");
                }
            }
        }
        out
    }

    fn plugin_to_public(
        def: RuntimePluginDef,
        secret_env_keys: Vec<String>,
        source: &str,
        updated_at: Option<DateTime<Utc>>,
    ) -> RuntimePluginPublic {
        let resolved = resolve_plugin_binary(&def.binary);
        RuntimePluginPublic {
            id: def.id,
            display_name: def.display_name,
            description: def.description,
            protocol: def.protocol,
            binary: def.binary,
            args_template: def.args_template,
            model_flag: def.model_flag,
            max_turns_flag: def.max_turns_flag,
            version_args: def.version_args,
            supports_model: def.supports_model,
            default_model: def.default_model,
            k8s_image: def.k8s_image,
            env_vars: def.env_vars,
            secret_env_keys,
            stream_json: def.stream_json,
            enabled: def.enabled,
            source: source.to_string(),
            available: resolved.is_some(),
            resolved_binary: resolved.map(|p| p.display().to_string()),
            updated_at,
        }
    }

    pub async fn list_runtime_plugins(&self) -> Result<Vec<RuntimePluginPublic>> {
        let mut by_id: BTreeMap<String, RuntimePluginPublic> = BTreeMap::new();

        if let Some(dir) = self.plugins_dir.as_deref() {
            for def in Self::load_runtime_plugins_from_dir(dir) {
                let id = def.id.clone();
                by_id.insert(id, Self::plugin_to_public(def, Vec::new(), "file", None));
            }
        }

        let rows = self.store.list_settings(NS_RUNTIME_PLUGINS).await?;
        for (_, raw) in rows {
            if let Ok(rec) = serde_json::from_str::<RuntimePluginStored>(&raw) {
                let id = rec.def.id.clone();
                let secret_keys: Vec<String> = rec.secret_env_enc.keys().cloned().collect();
                by_id.insert(
                    id,
                    Self::plugin_to_public(rec.def, secret_keys, "settings", Some(rec.updated_at)),
                );
            }
        }

        let mut out: Vec<RuntimePluginPublic> = by_id.into_values().collect();
        out.sort_by_key(|p| p.display_name.to_lowercase());
        Ok(out)
    }

    pub async fn list_enabled_runtime_plugin_defs(&self) -> Vec<(RuntimePluginDef, String)> {
        let mut by_id: BTreeMap<String, (RuntimePluginDef, String)> = BTreeMap::new();
        if let Some(dir) = self.plugins_dir.as_deref() {
            for def in Self::load_runtime_plugins_from_dir(dir) {
                by_id.insert(def.id.clone(), (def, "file".to_string()));
            }
        }
        if let Ok(rows) = self.store.list_settings(NS_RUNTIME_PLUGINS).await {
            for (_, raw) in rows {
                if let Ok(rec) = serde_json::from_str::<RuntimePluginStored>(&raw) {
                    by_id.insert(rec.def.id.clone(), (rec.def, "settings".to_string()));
                }
            }
        }
        let mut out: Vec<(RuntimePluginDef, String)> = by_id
            .into_values()
            .filter(|(def, _)| def.enabled)
            .collect();
        out.sort_by_key(|(d, _)| d.display_name.to_lowercase());
        out
    }

    pub async fn resolve_runtime_plugin(
        &self,
        plugin_id: &str,
        repo_root: Option<&Path>,
        allow_repo_local: bool,
    ) -> Option<ResolvedRuntimePlugin> {
        let normalized = validate_runtime_plugin_id(plugin_id).ok()?;

        if let Ok(Some(raw)) = self
            .store
            .get_setting(NS_RUNTIME_PLUGINS, &normalized)
            .await
        {
            if let Ok(rec) = serde_json::from_str::<RuntimePluginStored>(&raw) {
                let mut secret_env_vars = BTreeMap::new();
                for (k, enc) in rec.secret_env_enc {
                    match self.secret_box.decrypt_with_aad(&enc, NS_RUNTIME_PLUGINS, &normalized) {
                        Ok(plain) => {
                            self.redactor.register_secret(&plain);
                            secret_env_vars.insert(k, plain);
                        }
                        Err(e) => {
                            warn!(plugin = %normalized, env_key = %k, error = %e, "failed to decrypt runtime plugin secret");
                        }
                    }
                }
                return Some(ResolvedRuntimePlugin {
                    def: rec.def,
                    secret_env_vars,
                });
            }
        }

        if let Some(dir) = self.plugins_dir.as_deref() {
            if let Some(def) = Self::load_runtime_plugins_from_dir(dir)
                .into_iter()
                .find(|d| d.id == normalized)
            {
                return Some(ResolvedRuntimePlugin {
                    def,
                    secret_env_vars: BTreeMap::new(),
                });
            }
        }

        if allow_repo_local {
            if let Some(repo) = repo_root {
                let repo_plugins = repo.join(".burl").join("runtimes");
                if let Some(def) = Self::load_runtime_plugins_from_dir(&repo_plugins)
                    .into_iter()
                    .find(|d| d.id == normalized)
                {
                    return Some(ResolvedRuntimePlugin {
                        def,
                        secret_env_vars: BTreeMap::new(),
                    });
                }
            }
        }

        None
    }

    pub async fn upsert_runtime_plugin(
        &self,
        req: UpsertRuntimePluginRequest,
    ) -> Result<RuntimePluginPublic> {
        let mut def = if let Some(raw) = req
            .manifest
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            serde_yaml::from_str::<RuntimePluginDef>(raw).map_err(|e| {
                BurlError::InvalidRequest(format!("invalid runtime plugin YAML/JSON manifest: {e}"))
            })?
        } else if let Some(plugin) = req.plugin {
            plugin
        } else {
            return Err(BurlError::InvalidRequest(
                "either 'plugin' or 'manifest' must be provided".to_string(),
            ));
        };

        def.id = validate_runtime_plugin_id(&def.id)?;
        def.display_name = def.display_name.trim().to_string();
        def.description = def.description.trim().to_string();
        def.binary = def.binary.trim().to_string();
        def.model_flag = def
            .model_flag
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        def.max_turns_flag = def
            .max_turns_flag
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        def.default_model = def
            .default_model
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        def.k8s_image = def
            .k8s_image
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        if def.version_args.is_empty() {
            def.version_args = vec!["--version".to_string()];
        }
        def.env_vars = def
            .env_vars
            .into_iter()
            .filter(|(k, _)| {
                let key = k.trim();
                !key.is_empty()
                    && !is_blocked_child_env(key)
            })
            .map(|(k, v)| (k.trim().to_string(), v))
            .collect();

        validate_runtime_plugin(&def)?;

        let existing = self
            .store
            .get_setting(NS_RUNTIME_PLUGINS, &def.id)
            .await?
            .and_then(|s| serde_json::from_str::<RuntimePluginStored>(&s).ok());
        let mut secret_env_enc = existing.map(|e| e.secret_env_enc).unwrap_or_default();

        for rm in req.remove_secret_keys {
            secret_env_enc.remove(rm.trim());
        }
        for (k, v) in req.secret_env_vars {
            let key = k.trim().to_string();
            let val = v.trim();
            if key.is_empty() || val.is_empty() {
                continue;
            }
            if is_blocked_child_env(&key)
            {
                return Err(BurlError::InvalidRequest(format!(
                    "environment variable '{key}' is reserved for control-plane security"
                )));
            }
            secret_env_enc.insert(key, self.secret_box.encrypt_with_aad(val, NS_RUNTIME_PLUGINS, &def.id)?);
            self.redactor.register_secret(val);
        }

        let now = Utc::now();
        let rec = RuntimePluginStored {
            def: def.clone(),
            secret_env_enc: secret_env_enc.clone(),
            updated_at: now,
        };
        let encoded = serde_json::to_string(&rec)
            .map_err(|e| BurlError::Store(format!("serialize runtime plugin failed: {e}")))?;
        self.store
            .upsert_setting(NS_RUNTIME_PLUGINS, &def.id, &encoded)
            .await?;

        Ok(Self::plugin_to_public(
            def,
            secret_env_enc.keys().cloned().collect(),
            "settings",
            Some(now),
        ))
    }

    // --- Phase 19: Monthly USD Spend Limits ---

    pub async fn get_spend_limits(&self) -> Result<SpendLimitsConfig> {
        let Some(raw) = self.store.get_setting(NS_SPEND_LIMITS, "config").await? else {
            return Ok(SpendLimitsConfig::default());
        };
        serde_json::from_str::<SpendLimitsConfig>(&raw)
            .map_err(|e| BurlError::Store(format!("corrupt spend_limits setting: {e}")))
    }

    pub async fn set_spend_limits(&self, mut cfg: SpendLimitsConfig) -> Result<SpendLimitsConfig> {
        if let Some(v) = cfg.global_monthly_usd {
            if !v.is_finite() || v < 0.0 {
                return Err(BurlError::InvalidRequest(
                    "global_monthly_usd must be a non-negative finite number".to_string(),
                ));
            }
            if v == 0.0 {
                cfg.global_monthly_usd = None;
            }
        }
        if let Some(v) = cfg.default_user_monthly_usd {
            if !v.is_finite() || v < 0.0 {
                return Err(BurlError::InvalidRequest(
                    "default_user_monthly_usd must be a non-negative finite number".to_string(),
                ));
            }
            if v == 0.0 {
                cfg.default_user_monthly_usd = None;
            }
        }
        let mut cleaned_overrides = BTreeMap::new();
        for (k, v) in cfg.per_user_monthly_usd {
            let key = k.trim().to_string();
            if key.is_empty() {
                continue;
            }
            if !v.is_finite() || v < 0.0 {
                return Err(BurlError::InvalidRequest(format!(
                    "per-user limit for '{key}' must be a non-negative finite number"
                )));
            }
            if v > 0.0 {
                cleaned_overrides.insert(key, v);
            }
        }
        cfg.per_user_monthly_usd = cleaned_overrides;
        if !cfg.warn_threshold_pct.is_finite() {
            cfg.warn_threshold_pct = 80.0;
        }
        cfg.warn_threshold_pct = cfg.warn_threshold_pct.clamp(1.0, 100.0);

        let encoded = serde_json::to_string(&cfg)
            .map_err(|e| BurlError::Store(format!("serialize spend_limits failed: {e}")))?;
        self.store
            .upsert_setting(NS_SPEND_LIMITS, "config", &encoded)
            .await?;
        Ok(cfg)
    }

    // --- Per-User Job Concurrency & Fair-Use Queue Limits ---

    pub async fn get_job_limits(&self) -> Result<JobQueueLimitsConfig> {
        let Some(raw) = self.store.get_setting(NS_JOB_LIMITS, "config").await? else {
            return Ok(JobQueueLimitsConfig::default());
        };
        serde_json::from_str::<JobQueueLimitsConfig>(&raw)
            .map_err(|e| BurlError::Store(format!("corrupt job_limits setting: {e}")))
    }

    pub async fn set_job_limits(
        &self,
        mut cfg: JobQueueLimitsConfig,
    ) -> Result<JobQueueLimitsConfig> {
        let mut cleaned_concurrent = BTreeMap::new();
        for (k, v) in cfg.per_user_max_concurrent {
            let key = k.trim().to_ascii_lowercase();
            if key.is_empty() {
                continue;
            }
            // Keep `0` as an explicit unlimited exemption overriding `default_user_max_concurrent`.
            cleaned_concurrent.insert(key, v);
        }
        cfg.per_user_max_concurrent = cleaned_concurrent;

        let mut cleaned_queued = BTreeMap::new();
        for (k, v) in cfg.per_user_max_queued {
            let key = k.trim().to_ascii_lowercase();
            if key.is_empty() {
                continue;
            }
            // Keep `0` as an explicit unlimited exemption overriding `default_user_max_queued`.
            cleaned_queued.insert(key, v);
        }
        cfg.per_user_max_queued = cleaned_queued;

        let mut cleaned_queue_conc = BTreeMap::new();
        for (k, v) in cfg.per_queue_max_concurrent {
            if let Some(q) = burl_core::normalize_queue_name(&k) {
                if v > 0 {
                    cleaned_queue_conc.insert(q, v);
                }
            }
        }
        cfg.per_queue_max_concurrent = cleaned_queue_conc;

        let mut cleaned_queue_user_conc = BTreeMap::new();
        for (k, v) in cfg.per_queue_user_max_concurrent {
            if let Some(q) = burl_core::normalize_queue_name(&k) {
                if v > 0 {
                    cleaned_queue_user_conc.insert(q, v);
                }
            }
        }
        cfg.per_queue_user_max_concurrent = cleaned_queue_user_conc;

        let encoded = serde_json::to_string(&cfg)
            .map_err(|e| BurlError::Store(format!("serialize job_limits failed: {e}")))?;
        self.store
            .upsert_setting(NS_JOB_LIMITS, "config", &encoded)
            .await?;
        Ok(cfg)
    }

    // --- Auto-Create / Auto-Spawn Jobs ---

    pub async fn get_auto_spawn_config(&self) -> Result<AutoSpawnConfig> {
        let Some(raw) = self.store.get_setting(NS_AUTO_SPAWN, "config").await? else {
            return Ok(AutoSpawnConfig::default());
        };
        serde_json::from_str::<AutoSpawnConfig>(&raw)
            .map(AutoSpawnConfig::sanitized)
            .map_err(|e| BurlError::Store(format!("corrupt auto_spawn setting: {e}")))
    }

    pub async fn set_auto_spawn_config(&self, cfg: AutoSpawnConfig) -> Result<AutoSpawnConfig> {
        let sanitized = cfg.sanitized();
        let encoded = serde_json::to_string(&sanitized)
            .map_err(|e| BurlError::Store(format!("serialize auto_spawn failed: {e}")))?;
        self.store
            .upsert_setting(NS_AUTO_SPAWN, "config", &encoded)
            .await?;
        Ok(sanitized)
    }

    // --- SLURM Cluster Connector ---

    pub async fn get_slurm_cluster_resolved(&self) -> Result<Option<ResolvedSlurmClusterConfig>> {
        let Some(raw) = self.store.get_setting(NS_SLURM_CLUSTER, "config").await? else {
            return Ok(None);
        };
        let stored: SlurmClusterConfigStored = serde_json::from_str(&raw)
            .map_err(|e| BurlError::Store(format!("corrupt slurm_cluster setting: {e}")))?;
        let ssh_private_key_pem = match stored.ssh_private_key_enc.as_deref() {
            Some(enc) => {
                let pem = self
                    .secret_box
                    .decrypt_with_aad(enc, NS_SLURM_CLUSTER, "config")?;
                self.redactor.register_secret(&pem);
                Some(pem)
            }
            None => None,
        };
        let mut public = stored.public;
        public.has_ssh_private_key = ssh_private_key_pem.is_some();
        Ok(Some(ResolvedSlurmClusterConfig {
            public,
            ssh_private_key_pem,
        }))
    }

    pub async fn set_slurm_cluster_config(
        &self,
        req: burl_core::UpsertSlurmClusterConfigRequest,
    ) -> Result<burl_core::SlurmClusterConfigPublic> {
        let existing_stored = self
            .store
            .get_setting(NS_SLURM_CLUSTER, "config")
            .await?
            .and_then(|raw| serde_json::from_str::<SlurmClusterConfigStored>(&raw).ok());

        let clean_opt = |opt: Option<String>| -> Option<String> {
            opt.as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
        };

        let ssh_host = clean_opt(req.ssh_host);
        if req.enabled && req.transport == burl_core::SlurmTransport::Ssh && ssh_host.is_none() {
            return Err(BurlError::InvalidRequest(
                "SLURM SSH transport requires an SSH login host".to_string(),
            ));
        }

        let ssh_private_key_enc = if req.clear_ssh_private_key {
            None
        } else if let Some(pem) = req
            .ssh_private_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            self.redactor.register_secret(pem);
            Some(
                self.secret_box
                    .encrypt_with_aad(pem, NS_SLURM_CLUSTER, "config")?,
            )
        } else {
            existing_stored.and_then(|s| s.ssh_private_key_enc)
        };

        let clean_bin = |val: String, fallback: &str| -> String {
            let t = val.trim();
            if t.is_empty() {
                fallback.to_string()
            } else {
                t.to_string()
            }
        };

        let public = burl_core::SlurmClusterConfigPublic {
            enabled: req.enabled,
            transport: req.transport,
            ssh_host,
            ssh_port: if req.ssh_port == 0 { 22 } else { req.ssh_port },
            ssh_user: clean_opt(req.ssh_user),
            has_ssh_private_key: ssh_private_key_enc.is_some(),
            remote_workdir: clean_opt(req.remote_workdir),
            partition: clean_opt(req.partition),
            account: clean_opt(req.account),
            qos: clean_opt(req.qos),
            time_limit: clean_opt(req.time_limit),
            mem: clean_opt(req.mem),
            cpus: req.cpus.filter(|&c| c > 0),
            gpus: clean_opt(req.gpus),
            gres: clean_opt(req.gres),
            container_image: clean_opt(req.container_image),
            container_runtime: clean_opt(req.container_runtime),
            extra_sbatch_args: req
                .extra_sbatch_args
                .into_iter()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect(),
            allowed_partitions: req
                .allowed_partitions
                .into_iter()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect(),
            sbatch_bin: clean_bin(req.sbatch_bin, "sbatch"),
            squeue_bin: clean_bin(req.squeue_bin, "squeue"),
            sacct_bin: clean_bin(req.sacct_bin, "sacct"),
            scancel_bin: clean_bin(req.scancel_bin, "scancel"),
            sinfo_bin: clean_bin(req.sinfo_bin, "sinfo"),
        };

        let stored = SlurmClusterConfigStored {
            public: public.clone(),
            ssh_private_key_enc,
        };
        let encoded = serde_json::to_string(&stored)
            .map_err(|e| BurlError::Store(format!("serialize slurm_cluster failed: {e}")))?;
        self.store
            .upsert_setting(NS_SLURM_CLUSTER, "config", &encoded)
            .await?;
        Ok(public)
    }

    // --- Workspace Location ---

    pub async fn get_workspace_location(&self) -> Result<WorkspaceLocationConfig> {
        let Some(raw) = self.store.get_setting(NS_WORKSPACE_LOCATION, "config").await? else {
            return Ok(WorkspaceLocationConfig::default());
        };
        serde_json::from_str::<WorkspaceLocationConfig>(&raw)
            .map_err(|e| BurlError::Store(format!("corrupt workspace_location setting: {e}")))
    }

    pub async fn set_workspace_location(
        &self,
        mut cfg: WorkspaceLocationConfig,
    ) -> Result<WorkspaceLocationConfig> {
        let trimmed = cfg
            .default_workspace
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        if let Some(ref p) = trimmed {
            if p.starts_with('-') {
                return Err(BurlError::InvalidRequest(
                    "workspace location cannot start with '-'".to_string(),
                ));
            }
            let canonical = std::fs::canonicalize(p).map_err(|_| {
                BurlError::InvalidRequest(format!(
                    "workspace location does not exist or is not a directory: {p}"
                ))
            })?;
            if !canonical.is_dir() {
                return Err(BurlError::InvalidRequest(format!(
                    "workspace location is not a directory: {p}"
                )));
            }
            // If allowed roots are configured, the path must resolve inside one of them.
            if !self.allowed_roots.is_empty() {
                let ok = self.allowed_roots.iter().any(|root| {
                    let r = std::fs::canonicalize(root).unwrap_or_else(|_| root.clone());
                    canonical.starts_with(&r)
                });
                if !ok {
                    return Err(BurlError::Forbidden(
                        "workspace location is outside the configured allowed roots".to_string(),
                    ));
                }
            }
            cfg.default_workspace = Some(canonical.display().to_string());
        } else {
            cfg.default_workspace = None;
        }

        let encoded = serde_json::to_string(&cfg)
            .map_err(|e| BurlError::Store(format!("serialize workspace_location failed: {e}")))?;
        self.store
            .upsert_setting(NS_WORKSPACE_LOCATION, "config", &encoded)
            .await?;
        Ok(cfg)
    }

    pub async fn delete_runtime_plugin(&self, id: &str) -> Result<bool> {
        let normalized = validate_runtime_plugin_id(id)?;
        self.store
            .delete_setting(NS_RUNTIME_PLUGINS, &normalized)
            .await
    }

    pub async fn test_runtime_plugin(&self, id: &str) -> Result<RuntimePluginTestResult> {
        let normalized = validate_runtime_plugin_id(id)?;
        let Some(resolved) = self.resolve_runtime_plugin(&normalized, None, false).await else {
            return Err(BurlError::InvalidRequest(format!(
                "runtime plugin '{normalized}' not found"
            )));
        };

        let Some(bin_path) = resolve_plugin_binary(&resolved.def.binary) else {
            return Ok(RuntimePluginTestResult {
                ok: false,
                id: normalized,
                binary: None,
                version_output: None,
                error: Some(format!(
                    "executable '{}' not found on PATH",
                    resolved.def.binary
                )),
            });
        };
        let bin_str = bin_path.display().to_string();

        let mut cmd = Command::new(&bin_path);
        scrub_std_command_env(cmd.as_std_mut());
        for (k, v) in &resolved.def.env_vars {
            cmd.env(k, v);
        }
        for (k, v) in &resolved.secret_env_vars {
            cmd.env(k, v);
        }
        if resolved.def.version_args.is_empty() {
            cmd.arg("--version");
        } else {
            cmd.args(&resolved.def.version_args);
        }
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        match tokio::time::timeout(Duration::from_secs(5), cmd.output()).await {
            Ok(Ok(out)) => {
                let text = format!(
                    "{}{}",
                    String::from_utf8_lossy(&out.stdout),
                    String::from_utf8_lossy(&out.stderr)
                )
                .trim()
                .to_string();
                Ok(RuntimePluginTestResult {
                    ok: out.status.success(),
                    id: normalized,
                    binary: Some(bin_str),
                    version_output: (!text.is_empty()).then_some(self.redactor.redact_str(&text)),
                    error: if out.status.success() {
                        None
                    } else {
                        Some(format!("exited with {}", out.status))
                    },
                })
            }
            Ok(Err(e)) => Ok(RuntimePluginTestResult {
                ok: false,
                id: normalized,
                binary: Some(bin_str),
                version_output: None,
                error: Some(format!("failed to execute: {e}")),
            }),
            Err(_) => Ok(RuntimePluginTestResult {
                ok: false,
                id: normalized,
                binary: Some(bin_str),
                version_output: None,
                error: Some("version check timed out after 5s".to_string()),
            }),
        }
    }

    // ---- Guided OpenCode / Pi Config File Editor ----

    fn cli_config_path(tool: &str) -> Result<PathBuf> {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or_else(|| BurlError::InvalidState("HOME directory not set".to_string()))?;
        match tool.trim().to_ascii_lowercase().as_str() {
            "opencode" => Ok(home.join(".config").join("opencode").join("opencode.json")),
            "pi" => Ok(home.join(".pi").join("agent").join("models.json")),
            other => Err(BurlError::InvalidRequest(format!(
                "unsupported CLI config tool '{other}' (expected 'opencode' or 'pi')"
            ))),
        }
    }

    pub fn read_cli_config(&self, tool: &str) -> Result<CliConfigFileResponse> {
        let path = Self::cli_config_path(tool)?;
        let exists = path.exists();
        let content = if exists {
            std::fs::read_to_string(&path)?
        } else if tool.eq_ignore_ascii_case("opencode") {
            serde_json::to_string_pretty(&json!({
                "$schema": "https://opencode.ai/config.json",
                "provider": {}
            }))
            .unwrap_or_else(|_| "{}".to_string())
        } else {
            serde_json::to_string_pretty(&json!({ "providers": {} }))
                .unwrap_or_else(|_| "{}".to_string())
        };
        Ok(CliConfigFileResponse {
            tool: tool.to_ascii_lowercase(),
            path: path.display().to_string(),
            exists,
            content,
        })
    }

    pub fn write_cli_config(&self, tool: &str, content: &str) -> Result<CliConfigFileResponse> {
        let parsed: Value = serde_json::from_str(content)
            .map_err(|e| BurlError::InvalidRequest(format!("invalid JSON configuration: {e}")))?;
        let pretty = serde_json::to_string_pretty(&parsed)
            .map_err(|e| BurlError::Store(format!("format JSON failed: {e}")))?;
        let path = Self::cli_config_path(tool)?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        write_restricted_file(&path, format!("{pretty}\n").as_bytes(), 0o600)?;
        Ok(CliConfigFileResponse {
            tool: tool.to_ascii_lowercase(),
            path: path.display().to_string(),
            exists: true,
            content: pretty,
        })
    }

    /// Generates a merged OpenCode or Pi JSON configuration populated with Burl's
    /// configured local/cloud providers (without overwriting unrelated keys).
    pub async fn sync_cli_config_from_providers(
        &self,
        tool: &str,
    ) -> Result<CliConfigFileResponse> {
        let current = self.read_cli_config(tool)?;
        let mut root: Value = serde_json::from_str(&current.content).unwrap_or_else(|_| json!({}));
        let rows = self.store.list_settings(NS_MODEL_PROVIDERS).await?;
        let providers: Vec<ModelProviderStored> = rows
            .into_iter()
            .filter_map(|(_, raw)| serde_json::from_str(&raw).ok())
            .collect();

        if tool.eq_ignore_ascii_case("opencode") {
            let map = root.as_object_mut().ok_or_else(|| {
                BurlError::InvalidRequest("config root must be a JSON object".to_string())
            })?;
            let prov_obj = map
                .entry("provider")
                .or_insert_with(|| json!({}))
                .as_object_mut()
                .ok_or_else(|| {
                    BurlError::InvalidRequest("'provider' field must be an object".to_string())
                })?;

            for p in providers {
                let slug = slugify_id(&p.name);
                let mut opts = json!({ "baseURL": ensure_v1_url(&p.base_url, p.kind) });
                if let Some(enc) = p.api_key_enc.as_deref() {
                    if let Ok(plain) = self.secret_box.decrypt_with_aad(enc, NS_MODEL_PROVIDERS, &p.id) {
                        if p.kind == ModelProviderKind::Bifrost {
                            if !plain.trim().is_empty() {
                                opts["apiKey"] = json!(plain);
                                opts["headers"] = json!({ "x-bf-vk": plain });
                            }
                        } else {
                            opts["apiKey"] = json!(plain);
                        }
                    }
                }
                let mut models = serde_json::Map::new();
                if let Some(dm) = p.default_model.as_deref() {
                    models.insert(dm.to_string(), json!({ "name": dm }));
                }
                prov_obj.insert(
                    slug,
                    json!({
                        "npm": if p.kind == ModelProviderKind::Anthropic { "@ai-sdk/anthropic" } else { "@ai-sdk/openai-compatible" },
                        "name": p.name,
                        "options": opts,
                        "models": models,
                    }),
                );
            }
        } else if tool.eq_ignore_ascii_case("pi") {
            let map = root.as_object_mut().ok_or_else(|| {
                BurlError::InvalidRequest("config root must be a JSON object".to_string())
            })?;
            let prov_obj = map
                .entry("providers")
                .or_insert_with(|| json!({}))
                .as_object_mut()
                .ok_or_else(|| {
                    BurlError::InvalidRequest("'providers' field must be an object".to_string())
                })?;

            for p in providers {
                let slug = slugify_id(&p.name);
                let raw_key = p
                    .api_key_enc
                    .as_deref()
                    .and_then(|enc| self.secret_box.decrypt_with_aad(enc, NS_MODEL_PROVIDERS, &p.id).ok());
                let api_key = raw_key.clone().unwrap_or_else(|| "local".to_string());
                let models = match p.default_model.as_deref() {
                    Some(dm) => json!([{ "id": dm }]),
                    None => json!([]),
                };
                let mut entry = json!({
                    "baseUrl": ensure_v1_url(&p.base_url, p.kind),
                    "api": if p.kind == ModelProviderKind::Anthropic { "anthropic-messages" } else { "openai-completions" },
                    "apiKey": api_key,
                    "models": models,
                });
                if p.kind == ModelProviderKind::Bifrost {
                    if let Some(vk) = raw_key.filter(|s| !s.trim().is_empty()) {
                        entry["headers"] = json!({ "x-bf-vk": vk });
                    }
                }
                prov_obj.insert(slug, entry);
            }
        } else {
            return Err(BurlError::InvalidRequest(format!(
                "unsupported CLI config tool '{tool}'"
            )));
        }

        let pretty = serde_json::to_string_pretty(&root)
            .map_err(|e| BurlError::Store(format!("format JSON failed: {e}")))?;
        self.write_cli_config(tool, &pretty)
    }

    // ---- Command & Path Policy Guardrails (Phase 8C) ----

    async fn ensure_default_policies_seeded(&self) -> Result<()> {
        if self
            .store
            .get_setting(NS_POLICY_META, "seeded")
            .await?
            .is_some()
        {
            return Ok(());
        }
        for rule in default_policy_rules() {
            let raw = serde_json::to_string(&rule)
                .map_err(|e| BurlError::Store(format!("serialize default policy failed: {e}")))?;
            self.store
                .upsert_setting(NS_POLICY_RULES, &rule.id, &raw)
                .await?;
        }
        self.store
            .upsert_setting(NS_POLICY_META, "seeded", "true")
            .await?;
        Ok(())
    }

    pub async fn list_policy_rules(&self) -> Result<Vec<PolicyRule>> {
        self.ensure_default_policies_seeded().await?;
        let rows = self.store.list_settings(NS_POLICY_RULES).await?;
        let mut out: Vec<PolicyRule> = rows
            .into_iter()
            .filter_map(|(_, raw)| serde_json::from_str(&raw).ok())
            .collect();
        out.sort_by_key(|r| r.name.to_lowercase());
        Ok(out)
    }

    pub async fn policy_engine(&self) -> Arc<PolicyEngine> {
        let rules = self.list_policy_rules().await.unwrap_or_else(|e| {
            warn!(error = %e, "failed to load policy rules; falling back to defaults");
            default_policy_rules()
        });
        Arc::new(PolicyEngine::new(rules))
    }

    pub async fn upsert_policy_rule(&self, req: UpsertPolicyRuleRequest) -> Result<PolicyRule> {
        self.ensure_default_policies_seeded().await?;
        let name = req.name.trim().to_string();
        let pattern = req.pattern.trim().to_string();
        if name.is_empty() {
            return Err(BurlError::InvalidRequest(
                "policy rule name cannot be empty".to_string(),
            ));
        }
        if pattern.is_empty() {
            return Err(BurlError::InvalidRequest(
                "policy rule pattern cannot be empty".to_string(),
            ));
        }
        let id = req
            .id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| format!("pol-{}", &Uuid::new_v4().simple().to_string()[..10]));

        let rule = PolicyRule {
            id: id.clone(),
            name,
            target: req.target,
            pattern,
            action: req.action,
            enabled: req.enabled,
            description: req
                .description
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string),
        };
        let raw = serde_json::to_string(&rule)
            .map_err(|e| BurlError::Store(format!("serialize policy rule failed: {e}")))?;
        self.store
            .upsert_setting(NS_POLICY_RULES, &id, &raw)
            .await?;
        Ok(rule)
    }

    pub async fn delete_policy_rule(&self, id: &str) -> Result<bool> {
        self.ensure_default_policies_seeded().await?;
        self.store.delete_setting(NS_POLICY_RULES, id).await
    }

    pub async fn reset_default_policy_rules(&self) -> Result<Vec<PolicyRule>> {
        let existing = self.store.list_settings(NS_POLICY_RULES).await?;
        for (k, _) in existing {
            let _ = self.store.delete_setting(NS_POLICY_RULES, &k).await;
        }
        for rule in default_policy_rules() {
            let raw = serde_json::to_string(&rule)
                .map_err(|e| BurlError::Store(format!("serialize default policy failed: {e}")))?;
            self.store
                .upsert_setting(NS_POLICY_RULES, &rule.id, &raw)
                .await?;
        }
        self.store
            .upsert_setting(NS_POLICY_META, "seeded", "true")
            .await?;
        self.list_policy_rules().await
    }

    // ---- Phase 10C: MCP Servers ----

    pub async fn list_mcp_servers(&self) -> Result<Vec<McpServerPublic>> {
        let rows = self.store.list_settings(NS_MCP_SERVERS).await?;
        let mut out: Vec<McpServerPublic> = rows
            .into_iter()
            .filter_map(|(_, raw)| serde_json::from_str::<McpServerStored>(&raw).ok())
            .map(|r| r.to_public())
            .collect();
        out.sort_by_key(|s| s.name.to_lowercase());
        Ok(out)
    }

    pub async fn upsert_mcp_server(&self, req: UpsertMcpServerRequest) -> Result<McpServerPublic> {
        let name = req.name.trim().to_string();
        if name.is_empty() {
            return Err(BurlError::InvalidRequest("MCP server name cannot be empty".to_string()));
        }
        match req.transport {
            McpTransport::Stdio => {
                if req.command.as_deref().map(str::trim).unwrap_or("").is_empty() {
                    return Err(BurlError::InvalidRequest(
                        "stdio MCP server requires a non-empty command".to_string(),
                    ));
                }
            }
            McpTransport::Sse | McpTransport::StreamableHttp => {
                let url = req.url.as_deref().map(str::trim).unwrap_or("");
                if !url.starts_with("http://") && !url.starts_with("https://") {
                    return Err(BurlError::InvalidRequest(
                        "HTTP/SSE MCP server requires a valid http(s):// URL".to_string(),
                    ));
                }
            }
        }

        let id = req
            .id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| format!("mcp-{}-{}", slugify_id(&name), &Uuid::new_v4().simple().to_string()[..6]));

        let existing = self
            .store
            .get_setting(NS_MCP_SERVERS, &id)
            .await?
            .and_then(|raw| serde_json::from_str::<McpServerStored>(&raw).ok());

        let now = Utc::now();
        let mut secret_env_enc = existing
            .as_ref()
            .map(|e| e.secret_env_enc.clone())
            .unwrap_or_default();
        for key in &req.remove_secret_env_keys {
            secret_env_enc.remove(key);
        }
        for (k, v) in &req.secret_env {
            let key = k.trim();
            if key.is_empty() || is_blocked_child_env(key) {
                continue;
            }
            if !v.is_empty() {
                secret_env_enc.insert(key.to_string(), self.encrypt_secret_with_aad(v, NS_MCP_SERVERS, &id)?);
            }
        }

        let auth_header_enc = if req.clear_auth_header {
            None
        } else if let Some(val) = req.auth_header.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(self.encrypt_secret_with_aad(val, NS_MCP_SERVERS, &id)?)
        } else {
            existing.as_ref().and_then(|e| e.auth_header_enc.clone())
        };

        let env: std::collections::HashMap<String, String> = req
            .env
            .into_iter()
            .filter(|(k, _)| !k.trim().is_empty() && !is_blocked_child_env(k.trim()))
            .map(|(k, v)| (k.trim().to_string(), v))
            .collect();

        let stored = McpServerStored {
            id: id.clone(),
            name,
            description: req.description.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()),
            transport: req.transport,
            command: req.command.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()),
            args: req.args,
            url: req.url.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()),
            env,
            secret_env_enc,
            auth_header_enc,
            enabled: req.enabled,
            created_at: existing.map(|e| e.created_at).unwrap_or(now),
            updated_at: now,
        };

        let raw = serde_json::to_string(&stored)
            .map_err(|e| BurlError::Store(format!("serialize mcp server failed: {e}")))?;
        self.store.upsert_setting(NS_MCP_SERVERS, &id, &raw).await?;
        Ok(stored.to_public())
    }

    pub async fn delete_mcp_server(&self, id: &str) -> Result<bool> {
        self.store.delete_setting(NS_MCP_SERVERS, id).await
    }

    fn mcp_stored_to_runtime(&self, rec: &McpServerStored) -> McpServerRuntimeConfig {
        let mut env = rec.env.clone();
        for (k, enc) in &rec.secret_env_enc {
            if let Ok(plain) = self.decrypt_secret_with_aad(enc, NS_MCP_SERVERS, &rec.id) {
                env.insert(k.clone(), plain);
            }
        }
        let auth_header = rec
            .auth_header_enc
            .as_deref()
            .and_then(|enc| self.decrypt_secret_with_aad(enc, NS_MCP_SERVERS, &rec.id).ok());
        McpServerRuntimeConfig {
            id: rec.id.clone(),
            name: rec.name.clone(),
            transport: rec.transport,
            command: rec.command.clone(),
            args: rec.args.clone(),
            url: rec.url.clone(),
            env,
            auth_header,
        }
    }

    /// Resolves all enabled MCP servers into decrypted `McpServerRuntimeConfig` values
    /// for live tool discovery and execution in the Native Rust Agent (and `burl worker`).
    pub async fn resolve_enabled_mcp_servers(&self) -> Result<Vec<McpServerRuntimeConfig>> {
        let rows = self.store.list_settings(NS_MCP_SERVERS).await?;
        let mut out = Vec::new();
        for (_, raw) in rows {
            if let Ok(rec) = serde_json::from_str::<McpServerStored>(&raw) {
                if rec.enabled {
                    out.push(self.mcp_stored_to_runtime(&rec));
                }
            }
        }
        out.sort_by_key(|a| a.name.to_lowercase());
        Ok(out)
    }

    pub async fn test_mcp_server(&self, id: &str) -> Result<IntegrationTestResult> {
        let raw = self
            .store
            .get_setting(NS_MCP_SERVERS, id)
            .await?
            .ok_or_else(|| BurlError::InvalidRequest(format!("MCP server '{id}' not found")))?;
        let rec: McpServerStored = serde_json::from_str(&raw)
            .map_err(|e| BurlError::Store(format!("corrupt mcp server record: {e}")))?;

        let started = Instant::now();
        let runtime_cfg = self.mcp_stored_to_runtime(&rec);
        let ws = std::env::temp_dir();
        match burl_agent::mcp::McpClientManager::probe_server(&runtime_cfg, &ws).await {
            Ok(probe) => {
                let preview = if probe.tool_names.is_empty() {
                    "0 tools".to_string()
                } else {
                    let sample: Vec<&str> = probe
                        .tool_names
                        .iter()
                        .take(5)
                        .map(String::as_str)
                        .collect();
                    let extra = probe.tool_names.len().saturating_sub(sample.len());
                    if extra > 0 {
                        format!(
                            "{} tools ({}, +{} more)",
                            probe.tool_names.len(),
                            sample.join(", "),
                            extra
                        )
                    } else {
                        format!("{} tool(s): {}", probe.tool_names.len(), sample.join(", "))
                    }
                };
                Ok(IntegrationTestResult {
                    ok: true,
                    latency_ms: started.elapsed().as_millis() as u64,
                    message: format!("MCP handshake OK ({}) — {}", probe.server_info, preview),
                })
            }
            Err(e) => Ok(IntegrationTestResult {
                ok: false,
                latency_ms: started.elapsed().as_millis() as u64,
                message: format!("MCP handshake failed: {e}"),
            }),
        }
    }

    // ---- Phase 10C: Knowledge Sources ----

    pub async fn list_knowledge_sources(&self) -> Result<Vec<KnowledgeSourcePublic>> {
        let rows = self.store.list_settings(NS_KNOWLEDGE_SOURCES).await?;
        let mut out: Vec<KnowledgeSourcePublic> = rows
            .into_iter()
            .filter_map(|(_, raw)| serde_json::from_str::<KnowledgeSourceStored>(&raw).ok())
            .map(|r| r.to_public())
            .collect();
        out.sort_by_key(|k| k.name.to_lowercase());
        Ok(out)
    }

    pub async fn upsert_knowledge_source(
        &self,
        req: UpsertKnowledgeSourceRequest,
    ) -> Result<KnowledgeSourcePublic> {
        let name = req.name.trim().to_string();
        if name.is_empty() {
            return Err(BurlError::InvalidRequest(
                "Knowledge source name cannot be empty".to_string(),
            ));
        }

        let id = req
            .id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| format!("ks-{}-{}", slugify_id(&name), &Uuid::new_v4().simple().to_string()[..6]));

        let existing = self
            .store
            .get_setting(NS_KNOWLEDGE_SOURCES, &id)
            .await?
            .and_then(|raw| serde_json::from_str::<KnowledgeSourceStored>(&raw).ok());

        let api_key_enc = if req.clear_api_key {
            None
        } else if let Some(val) = req.api_key.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(self.encrypt_secret_with_aad(val, NS_KNOWLEDGE_SOURCES, &id)?)
        } else {
            existing.as_ref().and_then(|e| e.api_key_enc.clone())
        };

        let now = Utc::now();
        let stored = KnowledgeSourceStored {
            id: id.clone(),
            name,
            description: req.description.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()),
            kind: req.kind,
            endpoint: req.endpoint.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()),
            collection_or_index: req
                .collection_or_index
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            embedding_model: req
                .embedding_model
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            mcp_server_id: req
                .mcp_server_id
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            api_key_enc,
            config: req.config.unwrap_or_else(|| json!({})),
            enabled: req.enabled,
            created_at: existing.map(|e| e.created_at).unwrap_or(now),
            updated_at: now,
        };

        let raw = serde_json::to_string(&stored)
            .map_err(|e| BurlError::Store(format!("serialize knowledge source failed: {e}")))?;
        self.store
            .upsert_setting(NS_KNOWLEDGE_SOURCES, &id, &raw)
            .await?;
        Ok(stored.to_public())
    }

    pub async fn delete_knowledge_source(&self, id: &str) -> Result<bool> {
        self.store.delete_setting(NS_KNOWLEDGE_SOURCES, id).await
    }

    pub async fn test_knowledge_source(&self, id: &str) -> Result<IntegrationTestResult> {
        let raw = self
            .store
            .get_setting(NS_KNOWLEDGE_SOURCES, id)
            .await?
            .ok_or_else(|| BurlError::InvalidRequest(format!("Knowledge source '{id}' not found")))?;
        let rec: KnowledgeSourceStored = serde_json::from_str(&raw)
            .map_err(|e| BurlError::Store(format!("corrupt knowledge source record: {e}")))?;

        let started = Instant::now();
        match rec.kind {
            KnowledgeSourceKind::DocsMcp => {
                if let Some(mcp_id) = rec.mcp_server_id.as_deref() {
                    return self.test_mcp_server(mcp_id).await;
                }
                Ok(IntegrationTestResult {
                    ok: false,
                    latency_ms: started.elapsed().as_millis() as u64,
                    message: "No linked MCP server configured".to_string(),
                })
            }
            KnowledgeSourceKind::LocalDocs => {
                let p = rec.endpoint.as_deref().unwrap_or("").trim();
                let canon = if p.is_empty() {
                    None
                } else {
                    std::fs::canonicalize(p).ok()
                };
                let allowed = match (&canon, self.allowed_roots.is_empty()) {
                    (Some(c), false) => self.allowed_roots.iter().any(|root| {
                        let r = std::fs::canonicalize(root).unwrap_or_else(|_| root.clone());
                        c.starts_with(&r)
                    }),
                    (Some(c), true) => {
                        let s = c.to_string_lossy();
                        !["/etc", "/proc", "/sys", "/dev", "/root", "/boot", "/var/run"]
                            .iter()
                            .any(|f| s == *f || s.starts_with(&format!("{f}/")))
                    }
                    (None, _) => false,
                };
                let ok = canon.is_some() && allowed;
                Ok(IntegrationTestResult {
                    ok,
                    latency_ms: started.elapsed().as_millis() as u64,
                    message: if ok {
                        format!("Local docs path '{}' is accessible", p)
                    } else if canon.is_some() {
                        "Local docs path is outside allowed roots".to_string()
                    } else {
                        format!("Local docs path '{}' does not exist", p)
                    },
                })
            }
            KnowledgeSourceKind::PgVector => {
                let dsn = rec.endpoint.as_deref().unwrap_or("");
                let valid = dsn.starts_with("postgres://") || dsn.starts_with("postgresql://");
                Ok(IntegrationTestResult {
                    ok: valid,
                    latency_ms: started.elapsed().as_millis() as u64,
                    message: if valid {
                        format!(
                            "pgvector DSN configured (collection/table: {})",
                            rec.collection_or_index.as_deref().unwrap_or("default")
                        )
                    } else {
                        "Expected a postgres:// or postgresql:// connection URL".to_string()
                    },
                })
            }
            KnowledgeSourceKind::Qdrant | KnowledgeSourceKind::Weaviate | KnowledgeSourceKind::HttpSearch => {
                let base = rec.endpoint.as_deref().unwrap_or("").trim_end_matches('/');
                if !base.starts_with("http://") && !base.starts_with("https://") {
                    return Ok(IntegrationTestResult {
                        ok: false,
                        latency_ms: started.elapsed().as_millis() as u64,
                        message: "Endpoint must start with http:// or https://".to_string(),
                    });
                }
                if let Ok(parsed) = reqwest::Url::parse(base) {
                    if let Some(host) = parsed.host_str() {
                        let blocked = if let Ok(ip) =
                            host.trim_matches(['[', ']']).parse::<std::net::IpAddr>()
                        {
                            is_cloud_metadata_ip(ip)
                        } else if let Ok(addrs) = tokio::net::lookup_host((
                            host,
                            parsed.port_or_known_default().unwrap_or(443),
                        ))
                        .await
                        {
                            addrs.into_iter().any(|a| is_cloud_metadata_ip(a.ip()))
                        } else {
                            false
                        };
                        if blocked {
                            return Ok(IntegrationTestResult {
                                ok: false,
                                latency_ms: started.elapsed().as_millis() as u64,
                                message: "Refusing to probe cloud metadata endpoint".to_string(),
                            });
                        }
                    }
                }
                let probe_url = match rec.kind {
                    KnowledgeSourceKind::Qdrant => format!("{base}/collections"),
                    KnowledgeSourceKind::Weaviate => format!("{base}/v1/.well-known/ready"),
                    _ => base.to_string(),
                };
                let mut req = self.http.get(&probe_url);
                if let Some(enc) = rec.api_key_enc.as_deref() {
                    if let Ok(key) = self.decrypt_secret_with_aad(enc, NS_KNOWLEDGE_SOURCES, &rec.id) {
                        match rec.kind {
                            KnowledgeSourceKind::Qdrant => req = req.header("api-key", key),
                            _ => req = req.header("Authorization", format!("Bearer {key}")),
                        }
                    }
                }
                match req.timeout(Duration::from_secs(8)).send().await {
                    Ok(resp) => Ok(IntegrationTestResult {
                        ok: resp.status().is_success(),
                        latency_ms: started.elapsed().as_millis() as u64,
                        message: format!("Probe {} returned HTTP {}", probe_url, resp.status().as_u16()),
                    }),
                    Err(e) => Ok(IntegrationTestResult {
                        ok: false,
                        latency_ms: started.elapsed().as_millis() as u64,
                        message: format!("Probe {} failed: {e}", probe_url),
                    }),
                }
            }
        }
    }

    /// Resolves configured MCP servers and Knowledge Sources referenced by a pipeline/step into
    /// runtime environment variables (`BURL_MCP_SERVERS_JSON`, `BURL_KNOWLEDGE_SOURCES_JSON`, plus
    /// per-source endpoint/collection/secret env vars) with all decrypted secrets registered in
    /// `SecretRedactor`.
    pub async fn resolve_pipeline_integrations_env(
        &self,
        mcp_refs: &[String],
        knowledge_refs: &[String],
    ) -> Result<std::collections::HashMap<String, String>> {
        let mut env = std::collections::HashMap::new();
        let all_mcp: Vec<McpServerStored> = self
            .store
            .list_settings(NS_MCP_SERVERS)
            .await?
            .into_iter()
            .filter_map(|(_, raw)| serde_json::from_str::<McpServerStored>(&raw).ok())
            .filter(|m| m.enabled)
            .collect();
        let all_ks: Vec<KnowledgeSourceStored> = self
            .store
            .list_settings(NS_KNOWLEDGE_SOURCES)
            .await?
            .into_iter()
            .filter_map(|(_, raw)| serde_json::from_str::<KnowledgeSourceStored>(&raw).ok())
            .filter(|k| k.enabled)
            .collect();

        let matches_ref = |refs: &[String], id: &str, name: &str| -> bool {
            refs.iter().any(|r| {
                let rt = r.trim();
                rt == "*" || rt.eq_ignore_ascii_case(id) || rt.eq_ignore_ascii_case(name)
            })
        };

        let mut selected_ks_json = Vec::new();
        let mut linked_mcp_ids = std::collections::HashSet::new();
        for ks in &all_ks {
            if knowledge_refs.is_empty() || !matches_ref(knowledge_refs, &ks.id, &ks.name) {
                continue;
            }
            if let Some(mid) = &ks.mcp_server_id {
                linked_mcp_ids.insert(mid.clone());
            }
            let env_prefix = format!(
                "BURL_KS_{}",
                slugify_id(&ks.name).replace('-', "_").to_ascii_uppercase()
            );
            if let Some(ep) = &ks.endpoint {
                env.insert(format!("{env_prefix}_ENDPOINT"), ep.clone());
            }
            if let Some(col) = &ks.collection_or_index {
                env.insert(format!("{env_prefix}_COLLECTION"), col.clone());
            }
            if let Some(emb) = &ks.embedding_model {
                env.insert(format!("{env_prefix}_EMBEDDING_MODEL"), emb.clone());
            }
            if let Some(enc) = ks.api_key_enc.as_deref() {
                if let Ok(plain) = self.decrypt_secret_with_aad(enc, NS_KNOWLEDGE_SOURCES, &ks.id) {
                    env.insert(format!("{env_prefix}_API_KEY"), plain);
                }
            }
            selected_ks_json.push(json!({
                "id": ks.id,
                "name": ks.name,
                "kind": ks.kind,
                "endpoint": ks.endpoint,
                "collection_or_index": ks.collection_or_index,
                "embedding_model": ks.embedding_model,
                "mcp_server_id": ks.mcp_server_id,
                "env_prefix": env_prefix,
                "config": ks.config,
            }));
        }

        let mut selected_mcp_json = Vec::new();
        for mcp in &all_mcp {
            let explicit = !mcp_refs.is_empty() && matches_ref(mcp_refs, &mcp.id, &mcp.name);
            let linked = linked_mcp_ids.contains(&mcp.id);
            if !explicit && !linked {
                continue;
            }
            let env_prefix = format!(
                "BURL_MCP_{}",
                slugify_id(&mcp.name).replace('-', "_").to_ascii_uppercase()
            );
            if let Some(url) = &mcp.url {
                env.insert(format!("{env_prefix}_URL"), url.clone());
            }
            if let Some(enc) = mcp.auth_header_enc.as_deref() {
                if let Ok(plain) = self.decrypt_secret_with_aad(enc, NS_MCP_SERVERS, &mcp.id) {
                    env.insert(format!("{env_prefix}_AUTH_HEADER"), plain);
                }
            }
            for (k, v) in &mcp.env {
                env.insert(k.clone(), v.clone());
            }
            for (k, enc) in &mcp.secret_env_enc {
                if let Ok(plain) = self.decrypt_secret_with_aad(enc, NS_MCP_SERVERS, &mcp.id) {
                    env.insert(k.clone(), plain);
                }
            }
            selected_mcp_json.push(json!({
                "id": mcp.id,
                "name": mcp.name,
                "transport": mcp.transport,
                "command": mcp.command,
                "args": mcp.args,
                "url": mcp.url,
                "env_prefix": env_prefix,
            }));
        }

        if !selected_mcp_json.is_empty() {
            env.insert(
                "BURL_MCP_SERVERS_JSON".to_string(),
                serde_json::to_string(&selected_mcp_json).unwrap_or_else(|_| "[]".to_string()),
            );
        }
        if !selected_ks_json.is_empty() {
            env.insert(
                "BURL_KNOWLEDGE_SOURCES_JSON".to_string(),
                serde_json::to_string(&selected_ks_json).unwrap_or_else(|_| "[]".to_string()),
            );
        }
        Ok(env)
    }

    // -----------------------------------------------------------------------
    // LDAP Directory Authentication Settings
    // -----------------------------------------------------------------------

    /// Resolves the effective LDAP configuration (database setting overrides CLI/env fallback).
    pub async fn resolve_ldap_config(&self) -> Result<(LdapConfig, &'static str)> {
        if let Some(raw) = self.store.get_setting(NS_LDAP_CONFIG, "default").await? {
            if let Ok(stored) = serde_json::from_str::<LdapConfigStored>(&raw) {
                let bind_password = match stored.bind_password_enc.as_deref() {
                    Some(enc) => Some(self.decrypt_secret_with_aad(enc, NS_LDAP_CONFIG, "default")?),
                    None => None,
                };
                return Ok((
                    LdapConfig {
                        enabled: stored.enabled,
                        url: stored.url,
                        start_tls: stored.start_tls,
                        insecure_skip_verify: stored.insecure_skip_verify,
                        ca_cert_pem: stored.ca_cert_pem,
                        bind_dn: stored.bind_dn,
                        bind_password,
                        user_base_dn: stored.user_base_dn,
                        user_filter: stored.user_filter,
                        user_dn_template: stored.user_dn_template,
                        username_attr: stored.username_attr,
                        display_name_attr: stored.display_name_attr,
                        email_attr: stored.email_attr,
                        group_attr: stored.group_attr,
                        group_base_dn: stored.group_base_dn,
                        group_filter: stored.group_filter,
                        admin_groups: stored.admin_groups,
                        operator_groups: stored.operator_groups,
                        developer_groups: stored.developer_groups,
                        approver_groups: stored.approver_groups,
                        viewer_groups: stored.viewer_groups,
                        default_role: stored.default_role,
                    },
                    "settings",
                ));
            }
        }
        if let Some(ref env_cfg) = self.env_ldap {
            return Ok((env_cfg.clone(), "env"));
        }
        Ok((LdapConfig::default(), "none"))
    }

    pub async fn ldap_enabled(&self) -> bool {
        self.resolve_ldap_config()
            .await
            .map(|(cfg, _)| cfg.is_usable())
            .unwrap_or(false)
    }

    pub async fn get_ldap_config_public(&self) -> Result<LdapConfigPublic> {
        let (cfg, source) = self.resolve_ldap_config().await?;
        Ok(cfg.to_public(source))
    }

    pub async fn upsert_ldap_config(&self, req: UpsertLdapConfigRequest) -> Result<LdapConfigPublic> {
        let (existing, _) = self.resolve_ldap_config().await?;
        let merged = merge_ldap_request(&existing, req);
        if merged.enabled {
            let url = merged.url.trim();
            if !(url.starts_with("ldap://") || url.starts_with("ldaps://")) {
                return Err(BurlError::InvalidRequest(
                    "LDAP URL must start with ldap:// or ldaps://".to_string(),
                ));
            }
            if merged.user_base_dn.trim().is_empty()
                && merged
                    .user_dn_template
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .is_none()
            {
                return Err(BurlError::InvalidRequest(
                    "LDAP requires either user_base_dn or user_dn_template".to_string(),
                ));
            }
        }

        let bind_password_enc = match merged.bind_password.as_deref().filter(|s| !s.is_empty()) {
            Some(plain) => Some(self.encrypt_secret_with_aad(plain, NS_LDAP_CONFIG, "default")?),
            None => None,
        };
        let stored = LdapConfigStored {
            enabled: merged.enabled,
            url: merged.url.clone(),
            start_tls: merged.start_tls,
            insecure_skip_verify: merged.insecure_skip_verify,
            ca_cert_pem: merged.ca_cert_pem.clone(),
            bind_dn: merged.bind_dn.clone(),
            bind_password_enc,
            user_base_dn: merged.user_base_dn.clone(),
            user_filter: merged.user_filter.clone(),
            user_dn_template: merged.user_dn_template.clone(),
            username_attr: merged.username_attr.clone(),
            display_name_attr: merged.display_name_attr.clone(),
            email_attr: merged.email_attr.clone(),
            group_attr: merged.group_attr.clone(),
            group_base_dn: merged.group_base_dn.clone(),
            group_filter: merged.group_filter.clone(),
            admin_groups: merged.admin_groups.clone(),
            operator_groups: merged.operator_groups.clone(),
            developer_groups: merged.developer_groups.clone(),
            approver_groups: merged.approver_groups.clone(),
            viewer_groups: merged.viewer_groups.clone(),
            default_role: merged.default_role,
        };
        let raw = serde_json::to_string(&stored)
            .map_err(|e| BurlError::Store(format!("serialize ldap config failed: {e}")))?;
        self.store
            .upsert_setting(NS_LDAP_CONFIG, "default", &raw)
            .await?;
        Ok(merged.to_public("settings"))
    }

    pub async fn test_ldap(
        &self,
        override_req: Option<UpsertLdapConfigRequest>,
        test_username: Option<&str>,
    ) -> Result<LdapTestResult> {
        let (existing, _) = self.resolve_ldap_config().await?;
        let mut cfg = match override_req {
            Some(req) => merge_ldap_request(&existing, req),
            None => existing,
        };
        cfg.enabled = true;
        Ok(test_ldap_connection(&cfg, test_username).await)
    }
}

fn clean_opt_str(v: Option<String>) -> Option<String> {
    v.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

fn clean_group_list(groups: Vec<String>) -> Vec<String> {
    groups
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

fn merge_ldap_request(existing: &LdapConfig, req: UpsertLdapConfigRequest) -> LdapConfig {
    let defaults = LdapConfig::default();
    let bind_password = if req.clear_bind_password {
        None
    } else if let Some(pw) = req.bind_password.filter(|s| !s.is_empty()) {
        Some(pw)
    } else {
        existing.bind_password.clone()
    };
    let ca_cert_pem = if req.clear_ca_cert {
        None
    } else if let Some(pem) = clean_opt_str(req.ca_cert_pem) {
        Some(pem)
    } else {
        existing.ca_cert_pem.clone()
    };

    let non_empty_or = |val: String, fallback: String| -> String {
        let t = val.trim();
        if t.is_empty() {
            fallback
        } else {
            t.to_string()
        }
    };

    LdapConfig {
        enabled: req.enabled,
        url: req.url.trim().to_string(),
        start_tls: req.start_tls,
        insecure_skip_verify: req.insecure_skip_verify,
        ca_cert_pem,
        bind_dn: clean_opt_str(req.bind_dn),
        bind_password,
        user_base_dn: req.user_base_dn.trim().to_string(),
        user_filter: non_empty_or(req.user_filter, defaults.user_filter),
        user_dn_template: clean_opt_str(req.user_dn_template),
        username_attr: non_empty_or(req.username_attr, defaults.username_attr),
        display_name_attr: non_empty_or(req.display_name_attr, defaults.display_name_attr),
        email_attr: non_empty_or(req.email_attr, defaults.email_attr),
        group_attr: non_empty_or(req.group_attr, defaults.group_attr),
        group_base_dn: clean_opt_str(req.group_base_dn),
        group_filter: non_empty_or(req.group_filter, defaults.group_filter),
        admin_groups: clean_group_list(req.admin_groups),
        operator_groups: clean_group_list(req.operator_groups),
        developer_groups: clean_group_list(req.developer_groups),
        approver_groups: clean_group_list(req.approver_groups),
        viewer_groups: clean_group_list(req.viewer_groups),
        default_role: req.default_role.unwrap_or(existing.default_role),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct LdapConfigStored {
    enabled: bool,
    url: String,
    start_tls: bool,
    insecure_skip_verify: bool,
    ca_cert_pem: Option<String>,
    bind_dn: Option<String>,
    bind_password_enc: Option<String>,
    user_base_dn: String,
    user_filter: String,
    user_dn_template: Option<String>,
    username_attr: String,
    display_name_attr: String,
    email_attr: String,
    group_attr: String,
    group_base_dn: Option<String>,
    group_filter: String,
    admin_groups: Vec<String>,
    operator_groups: Vec<String>,
    developer_groups: Vec<String>,
    approver_groups: Vec<String>,
    viewer_groups: Vec<String>,
    default_role: burl_core::Role,
}

#[derive(Debug, Clone, Deserialize)]
pub struct UpsertLdapConfigRequest {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub start_tls: bool,
    #[serde(default)]
    pub insecure_skip_verify: bool,
    #[serde(default)]
    pub ca_cert_pem: Option<String>,
    #[serde(default)]
    pub clear_ca_cert: bool,
    #[serde(default)]
    pub bind_dn: Option<String>,
    #[serde(default)]
    pub bind_password: Option<String>,
    #[serde(default)]
    pub clear_bind_password: bool,
    #[serde(default)]
    pub user_base_dn: String,
    #[serde(default)]
    pub user_filter: String,
    #[serde(default)]
    pub user_dn_template: Option<String>,
    #[serde(default)]
    pub username_attr: String,
    #[serde(default)]
    pub display_name_attr: String,
    #[serde(default)]
    pub email_attr: String,
    #[serde(default)]
    pub group_attr: String,
    #[serde(default)]
    pub group_base_dn: Option<String>,
    #[serde(default)]
    pub group_filter: String,
    #[serde(default)]
    pub admin_groups: Vec<String>,
    #[serde(default)]
    pub operator_groups: Vec<String>,
    #[serde(default)]
    pub developer_groups: Vec<String>,
    #[serde(default)]
    pub approver_groups: Vec<String>,
    #[serde(default)]
    pub viewer_groups: Vec<String>,
    #[serde(default)]
    pub default_role: Option<burl_core::Role>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct McpServerStored {
    id: String,
    name: String,
    description: Option<String>,
    transport: McpTransport,
    command: Option<String>,
    args: Vec<String>,
    url: Option<String>,
    env: std::collections::HashMap<String, String>,
    secret_env_enc: std::collections::HashMap<String, String>,
    auth_header_enc: Option<String>,
    enabled: bool,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

impl McpServerStored {
    fn to_public(&self) -> McpServerPublic {
        let mut secret_env_keys: Vec<String> = self.secret_env_enc.keys().cloned().collect();
        secret_env_keys.sort();
        McpServerPublic {
            id: self.id.clone(),
            name: self.name.clone(),
            description: self.description.clone(),
            transport: self.transport,
            command: self.command.clone(),
            args: self.args.clone(),
            url: self.url.clone(),
            env: self.env.clone(),
            secret_env_keys,
            has_auth_header: self.auth_header_enc.is_some(),
            enabled: self.enabled,
            created_at: self.created_at,
            updated_at: self.updated_at,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct UpsertMcpServerRequest {
    #[serde(default)]
    pub id: Option<String>,
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    pub transport: McpTransport,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub env: std::collections::HashMap<String, String>,
    #[serde(default)]
    pub secret_env: std::collections::HashMap<String, String>,
    #[serde(default)]
    pub remove_secret_env_keys: Vec<String>,
    #[serde(default)]
    pub auth_header: Option<String>,
    #[serde(default)]
    pub clear_auth_header: bool,
    #[serde(default = "default_policy_enabled")]
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct KnowledgeSourceStored {
    id: String,
    name: String,
    description: Option<String>,
    kind: KnowledgeSourceKind,
    endpoint: Option<String>,
    collection_or_index: Option<String>,
    embedding_model: Option<String>,
    mcp_server_id: Option<String>,
    api_key_enc: Option<String>,
    config: Value,
    enabled: bool,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

impl KnowledgeSourceStored {
    fn to_public(&self) -> KnowledgeSourcePublic {
        KnowledgeSourcePublic {
            id: self.id.clone(),
            name: self.name.clone(),
            description: self.description.clone(),
            kind: self.kind,
            endpoint: self.endpoint.clone(),
            collection_or_index: self.collection_or_index.clone(),
            embedding_model: self.embedding_model.clone(),
            mcp_server_id: self.mcp_server_id.clone(),
            has_api_key: self.api_key_enc.is_some(),
            config: self.config.clone(),
            enabled: self.enabled,
            created_at: self.created_at,
            updated_at: self.updated_at,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct UpsertKnowledgeSourceRequest {
    #[serde(default)]
    pub id: Option<String>,
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    pub kind: KnowledgeSourceKind,
    #[serde(default)]
    pub endpoint: Option<String>,
    #[serde(default)]
    pub collection_or_index: Option<String>,
    #[serde(default)]
    pub embedding_model: Option<String>,
    #[serde(default)]
    pub mcp_server_id: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub clear_api_key: bool,
    #[serde(default)]
    pub config: Option<Value>,
    #[serde(default = "default_policy_enabled")]
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct IntegrationTestResult {
    pub ok: bool,
    pub latency_ms: u64,
    pub message: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct UpsertPolicyRuleRequest {
    #[serde(default)]
    pub id: Option<String>,
    pub name: String,
    pub target: PolicyTarget,
    pub pattern: String,
    pub action: PolicyAction,
    #[serde(default = "default_policy_enabled")]
    pub enabled: bool,
    #[serde(default)]
    pub description: Option<String>,
}

fn default_policy_enabled() -> bool {
    true
}

fn ensure_v1_url(base_url: &str, kind: ModelProviderKind) -> String {
    let clean = base_url.trim().trim_end_matches('/');
    match kind {
        ModelProviderKind::AwsBedrock => burl_agent::native::normalize_bedrock_base_url(clean),
        ModelProviderKind::VertexAi => burl_agent::native::normalize_vertex_base_url(clean),
        ModelProviderKind::AzureFoundry | ModelProviderKind::Anthropic => clean.to_string(),
        _ => {
            if clean.ends_with("/v1") {
                clean.to_string()
            } else {
                format!("{clean}/v1")
            }
        }
    }
}

fn slugify_id(name: &str) -> String {
    let s: String = name
        .to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let trimmed = s.trim_matches('-').to_string();
    if trimmed.is_empty() {
        "custom".to_string()
    } else {
        trimmed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_box_encrypts_decrypts_and_detects_tampering() {
        let dir = std::env::temp_dir().join(format!("burl-secbox-{}", Uuid::new_v4()));
        let sb = SecretBox::from_env_or_data_dir(Some("unit-test-master-secret"), &dir).unwrap();
        let enc = sb.encrypt("ghp_super_secret_token_1234567890").unwrap();
        assert!(enc.starts_with("v1:"));
        assert!(!enc.contains("ghp_super_secret"));
        let dec = sb.decrypt(&enc).unwrap();
        assert_eq!(dec, "ghp_super_secret_token_1234567890");

        // Tampering with ciphertext must fail authentication
        let mut tampered = enc.clone();
        let last = tampered.pop().unwrap();
        tampered.push(if last == 'A' { 'B' } else { 'A' });
        assert!(sb.decrypt(&tampered).is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn extracts_git_hosts_from_https_and_ssh_urls() {
        assert_eq!(
            extract_git_host("https://github.com/org/repo.git").as_deref(),
            Some("github.com")
        );
        assert_eq!(
            extract_git_host("https://user@gitlab.example.com:8443/team/app").as_deref(),
            Some("gitlab.example.com")
        );
        assert_eq!(
            extract_git_host("git@github.com:org/repo.git").as_deref(),
            Some("github.com")
        );
        assert_eq!(
            extract_git_host("ssh://git@code.internal.dev:2222/repo.git").as_deref(),
            Some("code.internal.dev")
        );
        assert_eq!(
            normalize_git_credential_host("quasar.techboredom.com:2022").as_deref(),
            Some("quasar.techboredom.com")
        );
        assert_eq!(
            normalize_git_credential_host("https://quasar.techboredom.com/Helve/Helve-App.git")
                .as_deref(),
            Some("quasar.techboredom.com")
        );
        assert_eq!(normalize_git_credential_host("*").as_deref(), Some("*"));
    }

    #[tokio::test]
    async fn settings_service_persists_credentials_and_providers_encrypted() {
        let dir = std::env::temp_dir().join(format!("burl-settings-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = JobStore::connect_sqlite(&dir.join("burl.db"))
            .await
            .unwrap();
        let sb = SecretBox::from_env_or_data_dir(None, &dir).unwrap();
        let redactor = Arc::new(SecretRedactor::new(Vec::new()));
        let svc = SettingsService::new(store.clone(), sb, Arc::clone(&redactor))
            .await
            .unwrap();

        let cred = svc
            .upsert_git_credential_for_actor(
                UpsertGitCredentialRequest {
                    id: None,
                    name: "GitHub PAT".to_string(),
                    host: "github.com".to_string(),
                    kind: GitCredentialKind::HttpsToken,
                    username: Some("octocat".to_string()),
                    secret: Some("ghp_my_private_pat_token_1234567890".to_string()),
                    personal: false,
                },
                None,
                true,
            )
            .await
            .unwrap();
        assert!(cred.has_secret);
        // Secret is auto-registered into SecretRedactor
        assert_eq!(
            redactor.redact_str("leaked ghp_my_private_pat_token_1234567890 here"),
            "leaked [REDACTED:SECRET] here"
        );
        // Stored JSON must NOT contain plaintext secret
        let raw_row = store
            .get_setting(NS_GIT_CREDENTIALS, &cred.id)
            .await
            .unwrap()
            .unwrap();
        assert!(!raw_row.contains("ghp_my_private_pat"));

        // Ephemeral askpass guard creates & cleans up file on drop
        let askpass_path = {
            let auth = svc
                .resolve_git_auth_for_user(Some("https://github.com/org/repo.git"), None, None)
                .await
                .unwrap()
                .expect("should match github.com credential");
            assert_eq!(auth.temp_files.len(), 1);
            assert!(auth.temp_files[0].exists());
            auth.temp_files[0].clone()
        };
        assert!(!askpass_path.exists());

        // Provider resolution
        let prov = svc
            .upsert_provider(UpsertModelProviderRequest {
                id: None,
                name: "Local Ollama".to_string(),
                kind: ModelProviderKind::Ollama,
                base_url: "http://127.0.0.1:11434".to_string(),
                api_key: None,
                default_model: Some("qwen2.5-coder:32b".to_string()),
                is_default: true,
            })
            .await
            .unwrap();
        let resolved = svc.resolve_native_provider(None).await.unwrap();
        assert_eq!(resolved.base_url, "http://127.0.0.1:11434/v1");
        assert_eq!(resolved.model, "qwen2.5-coder:32b");
        assert!(svc.delete_provider(&prov.id).await.unwrap());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn bifrost_provider_discovers_models_with_virtual_key_and_preserves_slashes() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_task = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 4096];
            let n = sock.read(&mut buf).await.unwrap();
            let req_text = String::from_utf8_lossy(&buf[..n]).to_string();
            let has_vk = req_text
                .lines()
                .any(|l| l.to_ascii_lowercase().starts_with("x-bf-vk: sk-bf-test-virtual-key"));
            let has_auth = req_text
                .lines()
                .any(|l| l.to_ascii_lowercase().starts_with("authorization:"));
            let body = if has_vk && !has_auth {
                r#"{"object":"list","data":[{"id":"paddock/nemochonk-nano-95b-a7b"},{"id":"vllm/muse-glimmer-1.5-30b"}]}"#
            } else {
                r#"{"error":{"message":"missing x-bf-vk"}}"#
            };
            let status = if has_vk && !has_auth { "200 OK" } else { "401 Unauthorized" };
            let resp = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
        });

        burl_core::init_tls_provider();
        let dir = std::env::temp_dir().join(format!("burl-bifrost-{}", Uuid::new_v4()));
        let store = JobStore::connect_sqlite(&dir.join("burl.db")).await.unwrap();
        let sb = SecretBox::from_env_or_data_dir(Some("unit-test-secret"), &dir).unwrap();
        let redactor = Arc::new(SecretRedactor::new(Vec::new()));
        let svc = SettingsService::new(store, sb, redactor).await.unwrap();

        let prov = svc
            .upsert_provider(UpsertModelProviderRequest {
                id: None,
                name: "Bifrost Gateway".to_string(),
                kind: ModelProviderKind::Bifrost,
                base_url: format!("http://{addr}"),
                api_key: Some("sk-bf-test-virtual-key".to_string()),
                default_model: Some("paddock/nemochonk-nano-95b-a7b".to_string()),
                is_default: true,
            })
            .await
            .unwrap();

        let discovered = svc.discover_models().await.unwrap();
        server_task.await.unwrap();
        let qids: Vec<&str> = discovered.iter().map(|m| m.qualified_id.as_str()).collect();
        assert_eq!(
            qids,
            vec![
                "bifrost/paddock/nemochonk-nano-95b-a7b",
                "bifrost/vllm/muse-glimmer-1.5-30b",
            ]
        );

        let resolved = svc
            .resolve_native_provider(Some("bifrost/paddock/nemochonk-nano-95b-a7b"))
            .await
            .unwrap();
        assert_eq!(resolved.provider, LlmProvider::Bifrost);
        assert_eq!(resolved.base_url, format!("http://{addr}/v1"));
        assert_eq!(resolved.api_key, "sk-bf-test-virtual-key");
        assert_eq!(resolved.model, "paddock/nemochonk-nano-95b-a7b");

        let resolved_unqualified = svc
            .resolve_native_provider(Some("vllm/muse-glimmer-1.5-30b"))
            .await
            .unwrap();
        assert_eq!(resolved_unqualified.provider, LlmProvider::Bifrost);
        assert_eq!(resolved_unqualified.model, "vllm/muse-glimmer-1.5-30b");

        assert!(svc.delete_provider(&prov.id).await.unwrap());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn runtime_plugins_load_from_yaml_files_and_persist_encrypted_secrets() {
        let dir = std::env::temp_dir().join(format!("burl-plugins-{}", Uuid::new_v4()));
        let plugins_dir = dir.join("plugins").join("runtimes");
        std::fs::create_dir_all(&plugins_dir).unwrap();
        std::fs::write(
            plugins_dir.join("echo-file.yaml"),
            r#"
id: echo-file
display_name: Echo File Plugin
description: Loaded from drop-in YAML
protocol: plain-text
binary: /bin/echo
args_template:
  - "{{prompt}}"
version_args:
  - "ok"
"#,
        )
        .unwrap();

        let store = JobStore::connect_sqlite(&dir.join("burl.db"))
            .await
            .unwrap();
        let sb = SecretBox::from_env_or_data_dir(None, &dir).unwrap();
        let redactor = Arc::new(SecretRedactor::new(Vec::new()));
        let svc = SettingsService::new(store.clone(), sb, Arc::clone(&redactor))
            .await
            .unwrap()
            .with_plugins_dir(plugins_dir);

        let listed = svc.list_runtime_plugins().await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, "echo-file");
        assert_eq!(listed[0].source, "file");

        // Upsert via YAML manifest + encrypted secret env var
        let mut secrets = BTreeMap::new();
        secrets.insert("OPENAI_API_KEY".to_string(), "sk-plugin-secret-999888777".to_string());
        let saved = svc
            .upsert_runtime_plugin(UpsertRuntimePluginRequest {
                manifest: Some(
                    r#"
id: my-codex
display_name: My Codex
protocol: stream-json
binary: /bin/echo
args_template: ["{{prompt}}"]
version_args: ["v1.0.0"]
"#
                    .to_string(),
                ),
                plugin: None,
                secret_env_vars: secrets,
                remove_secret_keys: Vec::new(),
            })
            .await
            .unwrap();
        assert_eq!(saved.id, "my-codex");
        assert_eq!(saved.source, "settings");
        assert_eq!(saved.secret_env_keys, vec!["OPENAI_API_KEY".to_string()]);
        assert_eq!(
            redactor.redact_str("key=sk-plugin-secret-999888777"),
            "key=[REDACTED:SECRET]"
        );

        let raw_db = store
            .get_setting(NS_RUNTIME_PLUGINS, "my-codex")
            .await
            .unwrap()
            .unwrap();
        assert!(!raw_db.contains("sk-plugin-secret-999888777"));

        let resolved = svc.resolve_runtime_plugin("my-codex", None, false).await.unwrap();
        assert_eq!(
            resolved.secret_env_vars.get("OPENAI_API_KEY").map(String::as_str),
            Some("sk-plugin-secret-999888777")
        );

        let test_res = svc.test_runtime_plugin("my-codex").await.unwrap();
        assert!(test_res.ok);
        assert_eq!(test_res.version_output.as_deref(), Some("v1.0.0"));

        assert!(svc.delete_runtime_plugin("my-codex").await.unwrap());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn secret_box_aad_rejects_cross_record_transplantation() {
        let dir = std::env::temp_dir().join(format!("burl-aad-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let sb = SecretBox::from_env_or_data_dir(None, &dir).unwrap();

        let ct_v2 = sb
            .encrypt_with_aad("super-secret-value", NS_GIT_CREDENTIALS, "cred-1")
            .unwrap();
        assert!(ct_v2.starts_with("v2:"));
        assert_eq!(
            sb.decrypt_with_aad(&ct_v2, NS_GIT_CREDENTIALS, "cred-1").unwrap(),
            "super-secret-value"
        );
        // Transplanting to another key or namespace must fail authentication
        assert!(sb.decrypt_with_aad(&ct_v2, NS_GIT_CREDENTIALS, "cred-2").is_err());
        assert!(sb.decrypt_with_aad(&ct_v2, NS_MODEL_PROVIDERS, "cred-1").is_err());

        // Legacy v1 ciphertexts remain readable through decrypt_with_aad
        let ct_v1 = sb.encrypt("legacy-secret").unwrap();
        assert!(ct_v1.starts_with("v1:"));
        assert_eq!(
            sb.decrypt_with_aad(&ct_v1, NS_GIT_CREDENTIALS, "any-key").unwrap(),
            "legacy-secret"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn workspace_location_validates_path_and_persists_canonical_form() {
        let dir = std::env::temp_dir().join(format!("burl-ws-loc-{}", Uuid::new_v4()));
        let ws = dir.join("workspace-dir");
        std::fs::create_dir_all(&ws).unwrap();
        let store = JobStore::connect_sqlite(&dir.join("burl.db"))
            .await
            .unwrap();
        let sb = SecretBox::from_env_or_data_dir(None, &dir).unwrap();
        let redactor = Arc::new(SecretRedactor::new(Vec::new()));
        let svc = SettingsService::new(store.clone(), sb, Arc::clone(&redactor))
            .await
            .unwrap();

        // Setting an empty location stores a clean default
        let cleared = svc
            .set_workspace_location(WorkspaceLocationConfig {
                default_workspace: None,
            })
            .await
            .unwrap();
        assert_eq!(cleared.default_workspace, None);

        // Reject a non-existent path
        let err = svc
            .set_workspace_location(WorkspaceLocationConfig {
                default_workspace: Some(dir.join("does-not-exist").display().to_string()),
            })
            .await
            .unwrap_err();
        assert!(err.to_string().contains("does not exist"));

        // Persist a valid directory in canonical form
        let configured = svc
            .set_workspace_location(WorkspaceLocationConfig {
                default_workspace: Some(ws.display().to_string()),
            })
            .await
            .unwrap();
        let canonical = std::fs::canonicalize(&ws).unwrap();
        assert_eq!(
            configured.default_workspace.as_deref(),
            Some(canonical.display().to_string().as_str())
        );

        let loaded = svc.get_workspace_location().await.unwrap();
        assert_eq!(loaded.default_workspace, configured.default_workspace);

        // A non-directory must be rejected
        let file = dir.join("not-a-dir");
        std::fs::write(&file, "x").unwrap();
        let err = svc
            .set_workspace_location(WorkspaceLocationConfig {
                default_workspace: Some(file.display().to_string()),
            })
            .await
            .unwrap_err();
        assert!(err.to_string().contains("not a directory"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn workspace_location_enforces_allowed_roots_and_job_limits_preserves_zero_exemption() {
        let dir = std::env::temp_dir().join(format!("burl-ws-roots-{}", Uuid::new_v4()));
        let allowed = dir.join("data");
        let sibling_prefix = dir.join("data2");
        let inside = allowed.join("proj");
        std::fs::create_dir_all(&inside).unwrap();
        std::fs::create_dir_all(&sibling_prefix).unwrap();

        let store = JobStore::connect_sqlite(&dir.join("burl.db"))
            .await
            .unwrap();
        let sb = SecretBox::from_env_or_data_dir(None, &dir).unwrap();
        let redactor = Arc::new(SecretRedactor::new(Vec::new()));
        let svc = SettingsService::new(store, sb, redactor)
            .await
            .unwrap()
            .with_allowed_roots(vec![allowed.clone()]);

        // Inside allowed root succeeds
        let ok = svc
            .set_workspace_location(WorkspaceLocationConfig {
                default_workspace: Some(inside.display().to_string()),
            })
            .await
            .unwrap();
        assert!(ok.default_workspace.is_some());

        // Sibling `/data2` must NOT pass prefix check against `/data`
        let err = svc
            .set_workspace_location(WorkspaceLocationConfig {
                default_workspace: Some(sibling_prefix.display().to_string()),
            })
            .await
            .unwrap_err();
        assert!(matches!(err, BurlError::Forbidden(_)));

        // Symlink inside `/data` pointing to `/data2` must also be rejected
        #[cfg(unix)]
        {
            let link = allowed.join("escape");
            std::os::unix::fs::symlink(&sibling_prefix, &link).unwrap();
            let sym_err = svc
                .set_workspace_location(WorkspaceLocationConfig {
                    default_workspace: Some(link.display().to_string()),
                })
                .await
                .unwrap_err();
            assert!(matches!(sym_err, BurlError::Forbidden(_)));
        }

        // Job limits: lowercases keys and preserves 0 = explicit unlimited exemption
        let mut cfg = JobQueueLimitsConfig::default();
        cfg.per_user_max_concurrent.insert("Alice".to_string(), 0);
        cfg.per_user_max_queued.insert("Bob".to_string(), 0);
        let saved = svc.set_job_limits(cfg).await.unwrap();
        assert_eq!(saved.per_user_max_concurrent.get("alice"), Some(&0));
        assert_eq!(saved.per_user_max_queued.get("bob"), Some(&0));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
