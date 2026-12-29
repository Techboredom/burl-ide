use crate::control::AgentControl;
use crate::mcp::McpClientManager;
use crate::tools::{
    execute_tool, execute_tool_with_env, is_file_mutating_tool, is_parallel_read_only_tool,
    is_read_only_tool, orchestrator_tool_definitions, read_only_tool_definitions,
    resolve_jailed_path, tool_definitions, truncate_utf8,
};
use burl_core::{
    sha256_hex, ApprovalOutcome, BurlError, EventPayload, FileChangeKind, Job,
    McpServerRuntimeConfig, NoticeLevel, PlanEntry, PlanEntryStatus, PolicyAction, PolicyDecision,
    Result,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use tracing::debug;

const DEFAULT_COMPACT_THRESHOLD_TOKENS: u64 = 80_000;
const MAX_PROJECT_INSTRUCTIONS_BYTES: usize = 16_384;
const DEFAULT_MAX_RETRIES: u32 = 2;
const DEFAULT_BASE_BACKOFF_MS: u64 = 600;
const MAX_RETRY_DELAY_SECS: u64 = 30;
const DEFAULT_SUBAGENT_MAX_TURNS: u32 = 8;
const MAX_SUBAGENT_TURNS: u32 = 12;
const DEFAULT_WORKER_MAX_TURNS: u32 = 16;
const MAX_WORKER_TURNS: u32 = 32;
const MAX_SUBAGENT_CALLS_PER_TURN: usize = 16;
const MAX_CONCURRENT_SUBAGENTS_PER_BATCH: usize = 8;
const MAX_SUBAGENT_TASK_LABEL_BYTES: usize = 120;
const DEFAULT_NATIVE_SAFETY_MAX_TURNS: u32 = 500;
const DEFAULT_LLM_CONNECT_TIMEOUT_SECS: u64 = 30;
const DEFAULT_LLM_READ_TIMEOUT_SECS: u64 = 600;
const LOOP_CYCLE_NUDGE_STREAK: u32 = 2;
const LOOP_CYCLE_STOP_STREAK: u32 = 4;
const LOOP_ERROR_CYCLE_STOP_STREAK: u32 = 3;
const CONSECUTIVE_ERROR_NUDGE_TURNS: u32 = 3;
const CONSECUTIVE_ERROR_STOP_TURNS: u32 = 6;
const READONLY_SPIN_NUDGE_TURNS: u32 = 10;
const READONLY_SPIN_SECOND_NUDGE_TURNS: u32 = 18;
const READONLY_SPIN_STOP_TURNS: u32 = 24;
const REPEATED_READ_TARGET_NUDGE_COUNT: u32 = 3;
const LOOP_HISTORY_WINDOW: usize = 12;

fn default_max_retries() -> u32 {
    DEFAULT_MAX_RETRIES
}

fn default_base_backoff_ms() -> u64 {
    DEFAULT_BASE_BACKOFF_MS
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LlmProvider {
    Anthropic,
    OpenAiCompatible,
    Bifrost,
    Litellm,
    AwsBedrock,
    AzureFoundry,
    VertexAi,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NativeProviderConfig {
    pub provider: LlmProvider,
    pub base_url: String,
    pub api_key: String,
    pub model: String,
}

/// Complete routing, retry, compaction, and prompt profile configuration for the Native Rust Agent.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NativeRoutingConfig {
    pub primary: NativeProviderConfig,
    #[serde(default)]
    pub fallbacks: Vec<NativeProviderConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fast_provider: Option<NativeProviderConfig>,
    #[serde(default = "default_max_retries")]
    pub max_retries: u32,
    #[serde(default = "default_base_backoff_ms")]
    pub base_backoff_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compact_threshold_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_prompt_profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_system_prompt: Option<String>,
    /// When `true` and `custom_system_prompt` is non-empty, replaces the built-in default
    /// role prompt instead of appending to it.
    #[serde(default)]
    pub system_prompt_replace: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_token_budget: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orchestrator_provider: Option<NativeProviderConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orchestrator_thinking_token_budget: Option<u32>,
}

impl NativeRoutingConfig {
    pub fn from_primary(primary: NativeProviderConfig) -> Self {
        Self {
            primary,
            fallbacks: Vec::new(),
            fast_provider: None,
            max_retries: DEFAULT_MAX_RETRIES,
            base_backoff_ms: DEFAULT_BASE_BACKOFF_MS,
            compact_threshold_tokens: env_compact_threshold_tokens(),
            system_prompt_profile: env_non_empty("BURL_AGENT_PROFILE"),
            custom_system_prompt: env_non_empty("BURL_NATIVE_SYSTEM_PROMPT"),
            system_prompt_replace: env_flag_true("BURL_NATIVE_SYSTEM_PROMPT_REPLACE"),
            thinking_token_budget: None,
            orchestrator_provider: None,
            orchestrator_thinking_token_budget: None,
        }
    }

    pub fn is_orchestrated(&self) -> bool {
        self.orchestrator_provider.is_some()
    }

    pub fn for_orchestrator(&self) -> Self {
        let primary = self
            .orchestrator_provider
            .clone()
            .unwrap_or_else(|| self.primary.clone());
        let fallbacks = self
            .fallbacks
            .iter()
            .filter(|f| f.model != primary.model || f.base_url != primary.base_url)
            .cloned()
            .collect();
        Self {
            primary,
            fallbacks,
            fast_provider: self.fast_provider.clone(),
            max_retries: self.max_retries,
            base_backoff_ms: self.base_backoff_ms,
            compact_threshold_tokens: self.compact_threshold_tokens,
            system_prompt_profile: self.system_prompt_profile.clone(),
            custom_system_prompt: self.custom_system_prompt.clone(),
            system_prompt_replace: self.system_prompt_replace,
            thinking_token_budget: self
                .orchestrator_thinking_token_budget
                .filter(|&b| b > 0)
                .or_else(|| self.thinking_token_budget.filter(|&b| b > 0)),
            orchestrator_provider: None,
            orchestrator_thinking_token_budget: None,
        }
    }

    pub fn for_worker(&self) -> Self {
        Self {
            primary: self.primary.clone(),
            fallbacks: self.fallbacks.clone(),
            fast_provider: self.fast_provider.clone(),
            max_retries: self.max_retries,
            base_backoff_ms: self.base_backoff_ms,
            compact_threshold_tokens: self.compact_threshold_tokens,
            system_prompt_profile: None,
            custom_system_prompt: self.custom_system_prompt.clone(),
            system_prompt_replace: false,
            thinking_token_budget: self.thinking_token_budget.filter(|&b| b > 0),
            orchestrator_provider: None,
            orchestrator_thinking_token_budget: None,
        }
    }

    fn for_auxiliary(&self, max_retries: u32, include_parent_fallbacks: bool) -> Self {
        let primary = self
            .fast_provider
            .clone()
            .unwrap_or_else(|| self.primary.clone());
        let fallbacks = if self.fast_provider.is_some() {
            let mut fbs = vec![self.primary.clone()];
            if include_parent_fallbacks {
                fbs.extend(self.fallbacks.clone());
            }
            fbs
        } else {
            self.fallbacks.clone()
        };
        Self {
            primary,
            fallbacks,
            fast_provider: None,
            max_retries,
            base_backoff_ms: self.base_backoff_ms,
            compact_threshold_tokens: None,
            system_prompt_profile: None,
            custom_system_prompt: None,
            system_prompt_replace: false,
            thinking_token_budget: self.thinking_token_budget,
            orchestrator_provider: None,
            orchestrator_thinking_token_budget: None,
        }
    }
}

fn env_non_empty(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn env_flag_true(key: &str) -> bool {
    std::env::var(key)
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
}

fn env_compact_threshold_tokens() -> Option<u64> {
    std::env::var("BURL_NATIVE_COMPACT_TOKENS")
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .filter(|&v| v >= 2_000)
}

/// Resolves the per-read HTTP timeout for Native LLM requests (never a total wall-clock cap,
/// so long prefills and active SSE streams are not killed mid-turn).
/// Checks `BURL_LLM_READ_TIMEOUT_SECS` then `BURL_LLM_TIMEOUT_SECS` (in `extra_env` or process env).
/// Setting `0` disables the read timeout completely; defaults to `DEFAULT_LLM_READ_TIMEOUT_SECS` (600s).
fn resolve_llm_read_timeout(
    extra_env: &std::collections::HashMap<String, String>,
) -> Option<Duration> {
    let raw = ["BURL_LLM_READ_TIMEOUT_SECS", "BURL_LLM_TIMEOUT_SECS"]
        .into_iter()
        .find_map(|key| {
            extra_env
                .get(key)
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
                .or_else(|| env_non_empty(key))
        });

    match raw.and_then(|s| s.parse::<u64>().ok()) {
        Some(0) => None,
        Some(secs) => Some(Duration::from_secs(secs.max(10))),
        None => Some(Duration::from_secs(DEFAULT_LLM_READ_TIMEOUT_SECS)),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NativeMessage {
    pub role: String, // "user" | "assistant" | "tool"
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<NativeToolCall>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    #[serde(default)]
    pub is_error: bool,
}

impl NativeMessage {
    fn user(text: impl Into<String>) -> Self {
        Self {
            role: "user".to_string(),
            text: Some(text.into()),
            tool_calls: Vec::new(),
            tool_call_id: None,
            tool_name: None,
            is_error: false,
        }
    }

    fn assistant(text: Option<String>, tool_calls: Vec<NativeToolCall>) -> Self {
        Self {
            role: "assistant".to_string(),
            text,
            tool_calls,
            tool_call_id: None,
            tool_name: None,
            is_error: false,
        }
    }

    fn tool_result(id: String, name: String, output: String, is_error: bool) -> Self {
        Self {
            role: "tool".to_string(),
            text: Some(output),
            tool_calls: Vec::new(),
            tool_call_id: Some(id),
            tool_name: Some(name),
            is_error,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NativeToolCall {
    pub id: String,
    pub name: String,
    pub input: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NativeCheckpoint {
    pub provider: LlmProvider,
    pub model: String,
    pub turn: u32,
    pub total_input_tokens: u64,
    pub total_output_tokens: u64,
    pub estimated_cost_usd: Option<f64>,
    pub messages: Vec<NativeMessage>,
}

/// Detects whether a native LLM provider is configured via environment variables.
pub fn detect_native_provider(requested_model: Option<&str>) -> Option<NativeProviderConfig> {
    let req = requested_model.map(str::trim).filter(|s| !s.is_empty());

    // `env/<exact-model>` binds directly to the environment-configured provider without stripping
    // vendor slashes such as `openai/gpt-4o` (OpenRouter / LiteLLM style model IDs).
    let (req, skip_prefix_strip) = match req.and_then(|m| m.strip_prefix("env/")) {
        Some(rest) if !rest.trim().is_empty() => (Some(rest.trim()), true),
        _ => (req, false),
    };

    // Explicit provider prefixes: `anthropic/`, `openai/`, `ollama/`, `bifrost/`, `litellm/`, `bedrock/`, `azure/`, `vertex/`
    if !skip_prefix_strip {
        if let Some(m) = req {
            if let Some(model) = m.strip_prefix("anthropic/") {
                let api_key = std::env::var("ANTHROPIC_API_KEY").ok()?;
                let base_url = std::env::var("ANTHROPIC_BASE_URL")
                    .unwrap_or_else(|_| "https://api.anthropic.com".to_string());
                return Some(NativeProviderConfig {
                    provider: LlmProvider::Anthropic,
                    base_url,
                    api_key,
                    model: model.to_string(),
                });
            }
            if let Some(model) = m.strip_prefix("bifrost/") {
                let raw_url = env_non_empty("BIFROST_BASE_URL")
                    .or_else(|| env_non_empty("BURL_LLM_BASE_URL"))
                    .unwrap_or_else(|| "http://127.0.0.1:8080/v1".to_string());
                let clean = raw_url.trim_end_matches('/');
                let base_url = if clean.ends_with("/v1") {
                    clean.to_string()
                } else {
                    format!("{clean}/v1")
                };
                let api_key = env_non_empty("BIFROST_VIRTUAL_KEY")
                    .or_else(|| env_non_empty("BIFROST_API_KEY"))
                    .or_else(|| env_non_empty("BURL_LLM_API_KEY"))
                    .unwrap_or_default();
                return Some(NativeProviderConfig {
                    provider: LlmProvider::Bifrost,
                    base_url,
                    api_key,
                    model: model.to_string(),
                });
            }
            if let Some(model) = m.strip_prefix("litellm/") {
                let raw_url = env_non_empty("LITELLM_BASE_URL")
                    .or_else(|| env_non_empty("BURL_LLM_BASE_URL"))
                    .unwrap_or_else(|| "http://127.0.0.1:4000/v1".to_string());
                let clean = raw_url.trim_end_matches('/');
                let base_url = if clean.ends_with("/v1") {
                    clean.to_string()
                } else {
                    format!("{clean}/v1")
                };
                let api_key = env_non_empty("LITELLM_API_KEY")
                    .or_else(|| env_non_empty("LITELLM_MASTER_KEY"))
                    .or_else(|| env_non_empty("BURL_LLM_API_KEY"))
                    .unwrap_or_default();
                return Some(NativeProviderConfig {
                    provider: LlmProvider::Litellm,
                    base_url,
                    api_key,
                    model: model.to_string(),
                });
            }
            if let Some(model) = m
                .strip_prefix("bedrock/")
                .or_else(|| m.strip_prefix("aws-bedrock/"))
            {
                let region = env_non_empty("AWS_BEDROCK_REGION")
                    .or_else(|| env_non_empty("AWS_REGION"))
                    .or_else(|| env_non_empty("AWS_DEFAULT_REGION"))
                    .unwrap_or_else(|| "us-east-1".to_string());
                let base_url = env_non_empty("AWS_BEDROCK_ENDPOINT")
                    .map(|u| normalize_bedrock_base_url(&u))
                    .unwrap_or_else(|| normalize_bedrock_base_url(&region));
                let api_key = detect_bedrock_env_credentials().unwrap_or_default();
                return Some(NativeProviderConfig {
                    provider: LlmProvider::AwsBedrock,
                    base_url,
                    api_key,
                    model: model.to_string(),
                });
            }
            if let Some(model) = m
                .strip_prefix("azure/")
                .or_else(|| m.strip_prefix("azure-foundry/"))
            {
                let base_url = env_non_empty("AZURE_AI_FOUNDRY_ENDPOINT")
                    .or_else(|| env_non_empty("AZURE_OPENAI_ENDPOINT"))
                    .or_else(|| env_non_empty("BURL_LLM_BASE_URL"))
                    .unwrap_or_default();
                let api_key = env_non_empty("AZURE_AI_FOUNDRY_API_KEY")
                    .or_else(|| env_non_empty("AZURE_OPENAI_API_KEY"))
                    .or_else(|| env_non_empty("BURL_LLM_API_KEY"))
                    .unwrap_or_default();
                return Some(NativeProviderConfig {
                    provider: LlmProvider::AzureFoundry,
                    base_url,
                    api_key,
                    model: model.to_string(),
                });
            }
            if let Some(model) = m
                .strip_prefix("vertex/")
                .or_else(|| m.strip_prefix("vertex-ai/"))
            {
                let base_url = detect_vertex_env_base_url().unwrap_or_default();
                let api_key = env_non_empty("VERTEX_AI_API_KEY")
                    .or_else(|| env_non_empty("GOOGLE_OAUTH_ACCESS_TOKEN"))
                    .or_else(|| env_non_empty("BURL_LLM_API_KEY"))
                    .unwrap_or_default();
                return Some(NativeProviderConfig {
                    provider: LlmProvider::VertexAi,
                    base_url,
                    api_key,
                    model: model.to_string(),
                });
            }
            if let Some(model) = m.strip_prefix("openai/") {
                let api_key = std::env::var("OPENAI_API_KEY")
                    .or_else(|_| std::env::var("BURL_LLM_API_KEY"))
                    .ok()?;
                let base_url = std::env::var("OPENAI_BASE_URL")
                    .or_else(|_| std::env::var("BURL_LLM_BASE_URL"))
                    .unwrap_or_else(|_| "https://api.openai.com/v1".to_string());
                return Some(NativeProviderConfig {
                    provider: LlmProvider::OpenAiCompatible,
                    base_url,
                    api_key,
                    model: model.to_string(),
                });
            }
            if let Some(model) = m.strip_prefix("ollama/") {
                let base_url = std::env::var("OLLAMA_BASE_URL")
                    .or_else(|_| std::env::var("BURL_LLM_BASE_URL"))
                    .unwrap_or_else(|_| "http://127.0.0.1:11434/v1".to_string());
                let api_key =
                    std::env::var("BURL_LLM_API_KEY").unwrap_or_else(|_| "ollama".to_string());
                return Some(NativeProviderConfig {
                    provider: LlmProvider::OpenAiCompatible,
                    base_url,
                    api_key,
                    model: model.to_string(),
                });
            }
        }
    }

    let pick_model = |default: &str| {
        req.map(ToString::to_string)
            .or_else(|| env_non_empty("BURL_LLM_MODEL"))
            .unwrap_or_else(|| default.to_string())
    };

    // Bifrost AI Gateway (OpenAI-compatible with x-bf-vk virtual key auth)
    if let Some(raw_url) = env_non_empty("BIFROST_BASE_URL") {
        let clean = raw_url.trim_end_matches('/');
        let base_url = if clean.ends_with("/v1") {
            clean.to_string()
        } else {
            format!("{clean}/v1")
        };
        let api_key = env_non_empty("BIFROST_VIRTUAL_KEY")
            .or_else(|| env_non_empty("BIFROST_API_KEY"))
            .or_else(|| env_non_empty("BURL_LLM_API_KEY"))
            .unwrap_or_default();
        return Some(NativeProviderConfig {
            provider: LlmProvider::Bifrost,
            base_url,
            api_key,
            model: pick_model("openai/gpt-4o-mini"),
        });
    }

    // LiteLLM Proxy (OpenAI-compatible with Bearer auth)
    if let Some(raw_url) = env_non_empty("LITELLM_BASE_URL") {
        let clean = raw_url.trim_end_matches('/');
        let base_url = if clean.ends_with("/v1") {
            clean.to_string()
        } else {
            format!("{clean}/v1")
        };
        let api_key = env_non_empty("LITELLM_API_KEY")
            .or_else(|| env_non_empty("LITELLM_MASTER_KEY"))
            .or_else(|| env_non_empty("BURL_LLM_API_KEY"))
            .unwrap_or_default();
        return Some(NativeProviderConfig {
            provider: LlmProvider::Litellm,
            base_url,
            api_key,
            model: pick_model("gpt-4o-mini"),
        });
    }

    // Azure AI Foundry / Azure OpenAI
    if let Some(base_url) = env_non_empty("AZURE_AI_FOUNDRY_ENDPOINT")
        .or_else(|| env_non_empty("AZURE_OPENAI_ENDPOINT"))
    {
        if let Some(api_key) = env_non_empty("AZURE_AI_FOUNDRY_API_KEY")
            .or_else(|| env_non_empty("AZURE_OPENAI_API_KEY"))
            .or_else(|| env_non_empty("BURL_LLM_API_KEY"))
        {
            return Some(NativeProviderConfig {
                provider: LlmProvider::AzureFoundry,
                base_url,
                api_key,
                model: pick_model("gpt-4o"),
            });
        }
    }

    // Google Vertex AI (OpenAI-compatible endpoint)
    if let Some(base_url) = detect_vertex_env_base_url() {
        if let Some(api_key) = env_non_empty("VERTEX_AI_API_KEY")
            .or_else(|| env_non_empty("GOOGLE_OAUTH_ACCESS_TOKEN"))
        {
            return Some(NativeProviderConfig {
                provider: LlmProvider::VertexAi,
                base_url,
                api_key,
                model: pick_model("google/gemini-2.5-pro"),
            });
        }
    }

    // AWS Bedrock (Converse API with Bedrock Bearer key or AWS SigV4)
    if let Some(api_key) = detect_bedrock_env_credentials() {
        if env_non_empty("AWS_BEARER_TOKEN_BEDROCK").is_some()
            || env_non_empty("AWS_BEDROCK_REGION").is_some()
            || env_non_empty("AWS_BEDROCK_ENDPOINT").is_some()
        {
            let region = env_non_empty("AWS_BEDROCK_REGION")
                .or_else(|| env_non_empty("AWS_REGION"))
                .or_else(|| env_non_empty("AWS_DEFAULT_REGION"))
                .unwrap_or_else(|| "us-east-1".to_string());
            let base_url = env_non_empty("AWS_BEDROCK_ENDPOINT")
                .map(|u| normalize_bedrock_base_url(&u))
                .unwrap_or_else(|| normalize_bedrock_base_url(&region));
            return Some(NativeProviderConfig {
                provider: LlmProvider::AwsBedrock,
                base_url,
                api_key,
                model: pick_model("anthropic.claude-sonnet-4-20250514-v1:0"),
            });
        }
    }

    // Custom OpenAI-compatible endpoint (e.g., OpenRouter, vLLM, LiteLLM, local Ollama)
    if let Some(base_url) = env_non_empty("BURL_LLM_BASE_URL") {
        let api_key = env_non_empty("BURL_LLM_API_KEY")
            .or_else(|| env_non_empty("OPENAI_API_KEY"))
            .unwrap_or_default();
        return Some(NativeProviderConfig {
            provider: LlmProvider::OpenAiCompatible,
            base_url,
            api_key,
            model: pick_model("gpt-4o-mini"),
        });
    }

    // Default Anthropic
    if let Some(api_key) = env_non_empty("ANTHROPIC_API_KEY") {
        let base_url = env_non_empty("ANTHROPIC_BASE_URL")
            .unwrap_or_else(|| "https://api.anthropic.com".to_string());
        return Some(NativeProviderConfig {
            provider: LlmProvider::Anthropic,
            base_url,
            api_key,
            model: pick_model("claude-sonnet-4-20250514"),
        });
    }

    // Default OpenAI
    if let Some(api_key) = env_non_empty("OPENAI_API_KEY") {
        let base_url = env_non_empty("OPENAI_BASE_URL")
            .unwrap_or_else(|| "https://api.openai.com/v1".to_string());
        return Some(NativeProviderConfig {
            provider: LlmProvider::OpenAiCompatible,
            base_url,
            api_key,
            model: pick_model("gpt-4o-mini"),
        });
    }

    None
}

/// Detects primary, fallback chain (`BURL_LLM_FALLBACK_MODELS`), and fast/auxiliary model
/// (`BURL_LLM_FAST_MODEL`) from environment variables.
pub fn detect_native_routing(requested_model: Option<&str>) -> Option<NativeRoutingConfig> {
    let primary = detect_native_provider(requested_model)?;
    let mut cfg = NativeRoutingConfig::from_primary(primary);

    if let Ok(raw_fallbacks) = std::env::var("BURL_LLM_FALLBACK_MODELS") {
        for item in raw_fallbacks.split(',') {
            let spec = item.trim();
            if spec.is_empty() {
                continue;
            }
            if let Some(fb) = detect_native_provider(Some(spec)) {
                if fb.model != cfg.primary.model || fb.base_url != cfg.primary.base_url {
                    cfg.fallbacks.push(fb);
                }
            }
        }
    }

    if let Some(fast_spec) = env_non_empty("BURL_LLM_FAST_MODEL") {
        cfg.fast_provider = detect_native_provider(Some(&fast_spec));
    }

    if let Some(orch_spec) = env_non_empty("BURL_LLM_ORCHESTRATOR_MODEL") {
        if !matches!(orch_spec.to_ascii_lowercase().as_str(), "none" | "off") {
            cfg.orchestrator_provider = detect_native_provider(Some(&orch_spec));
        }
    }

    if let Some(orch_budget) = env_non_empty("BURL_LLM_ORCHESTRATOR_THINKING_BUDGET")
        .and_then(|s| s.parse::<u32>().ok())
        .filter(|&b| b > 0)
    {
        cfg.orchestrator_thinking_token_budget = Some(orch_budget);
    }

    Some(cfg)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditCommandCapture {
    pub turn: u32,
    pub tool_call_id: String,
    pub tool_name: String,
    pub command: String,
    pub working_dir: String,
    pub started_at: DateTime<Utc>,
    pub finished_at: DateTime<Utc>,
    pub duration_ms: i64,
    pub exit_code: Option<i32>,
    pub output_excerpt: Option<String>,
    pub approval_outcome: ApprovalOutcome,
    pub policy_action: Option<PolicyAction>,
    pub policy_rule: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditFileChangeCapture {
    pub turn: u32,
    pub tool_call_id: String,
    pub source: String,
    pub change_kind: FileChangeKind,
    pub path: String,
    pub before_sha256: Option<String>,
    pub after_sha256: Option<String>,
    pub added_lines: i32,
    pub removed_lines: i32,
    pub diff_patch: Option<String>,
    pub approval_outcome: ApprovalOutcome,
    pub policy_action: Option<PolicyAction>,
    pub policy_rule: Option<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "update_kind", content = "data", rename_all = "snake_case")]
pub enum NativeRuntimeUpdate {
    Event(EventPayload),
    Checkpoint(String),
    AuditCommand(AuditCommandCapture),
    AuditFileChange(AuditFileChangeCapture),
}

/// Runs (or resumes) the built-in Rust coding agent loop with full Phase 11 routing,
/// SSE streaming, parallel read-only tool execution, automatic context compaction,
/// project instruction loading, and native read-only sub-agent delegation.
pub async fn run_native_job_with_routing(
    job: &Job,
    workspace_dir: PathBuf,
    existing_checkpoint: Option<String>,
    followup_prompt: Option<String>,
    routing_override: Option<NativeRoutingConfig>,
    update_tx: mpsc::Sender<NativeRuntimeUpdate>,
    control: AgentControl,
) -> Result<()> {
    run_native_job_with_mcp(
        job,
        workspace_dir,
        existing_checkpoint,
        followup_prompt,
        routing_override,
        Vec::new(),
        update_tx,
        control,
    )
    .await
}

/// Runs (or resumes) the built-in Rust coding agent loop with live MCP server connections,
/// Phase 11 routing/streaming/sub-agents, and Phase 17 diagnostics & MCP tool execution.
#[allow(clippy::too_many_arguments)]
pub async fn run_native_job_with_mcp(
    job: &Job,
    workspace_dir: PathBuf,
    existing_checkpoint: Option<String>,
    followup_prompt: Option<String>,
    routing_override: Option<NativeRoutingConfig>,
    mcp_servers: Vec<McpServerRuntimeConfig>,
    update_tx: mpsc::Sender<NativeRuntimeUpdate>,
    control: AgentControl,
) -> Result<()> {
    run_native_job_with_mcp_and_env(
        job,
        workspace_dir,
        existing_checkpoint,
        followup_prompt,
        routing_override,
        mcp_servers,
        std::collections::HashMap::new(),
        update_tx,
        control,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn run_native_job_with_mcp_and_env(
    job: &Job,
    workspace_dir: PathBuf,
    existing_checkpoint: Option<String>,
    followup_prompt: Option<String>,
    routing_override: Option<NativeRoutingConfig>,
    mcp_servers: Vec<McpServerRuntimeConfig>,
    extra_env: std::collections::HashMap<String, String>,
    update_tx: mpsc::Sender<NativeRuntimeUpdate>,
    mut control: AgentControl,
) -> Result<()> {
    let extra_env = std::sync::Arc::new(extra_env);
    let mut routing = match routing_override {
        Some(r) => r,
        None => detect_native_routing(job.model.as_deref()).ok_or_else(|| {
            BurlError::Agent(
                "Native Rust agent requires a configured Model Provider in Settings or ANTHROPIC_API_KEY / OPENAI_API_KEY / BURL_LLM_BASE_URL"
                    .to_string(),
            )
        })?,
    };
    if let Some(budget) = job.thinking_token_budget.filter(|&b| b > 0) {
        routing.thinking_token_budget = Some(budget);
    }
    if let Some(budget) = job.orchestrator_thinking_token_budget.filter(|&b| b > 0) {
        routing.orchestrator_thinking_token_budget = Some(budget);
    }
    if let Some(sp) = job
        .system_prompt
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        routing.custom_system_prompt = Some(sp.to_string());
        routing.system_prompt_replace = job.system_prompt_replace;
    }
    let orchestrated = routing.is_orchestrated();
    let top_level_routing = if orchestrated {
        routing.for_orchestrator()
    } else {
        routing.clone()
    };

    let mut checkpoint = match existing_checkpoint {
        Some(raw) => {
            let mut cp: NativeCheckpoint = serde_json::from_str(&raw)
                .map_err(|e| BurlError::Agent(format!("corrupt checkpoint json: {e}")))?;
            if let Some(prompt) = followup_prompt.filter(|s| !s.trim().is_empty()) {
                let _ = update_tx
                    .send(NativeRuntimeUpdate::Event(EventPayload::AgentMessage {
                        role: "user".to_string(),
                        text: prompt.clone(),
                    }))
                    .await;
                cp.messages.push(NativeMessage::user(prompt));
            }
            let _ = update_tx
                .send(NativeRuntimeUpdate::Event(EventPayload::SystemNotice {
                    level: NoticeLevel::Info,
                    message: format!(
                        "Resumed native Rust agent ({}) from checkpoint at turn {}",
                        cp.model, cp.turn
                    ),
                }))
                .await;
            cp
        }
        None => {
            let mut route_note = if let Some(ref orch) = routing.orchestrator_provider {
                format!(
                    "Starting native Rust agent (Orchestrator: {:?} · {} → Worker: {:?} · {}) in {}",
                    orch.provider,
                    orch.model,
                    routing.primary.provider,
                    routing.primary.model,
                    workspace_dir.display()
                )
            } else {
                format!(
                    "Starting native Rust agent ({:?} · {}) in {}",
                    routing.primary.provider,
                    routing.primary.model,
                    workspace_dir.display()
                )
            };
            if !routing.fallbacks.is_empty() {
                route_note.push_str(&format!(" (+{} fallback)", routing.fallbacks.len()));
            }
            if let Some(ref fast) = routing.fast_provider {
                route_note.push_str(&format!(" · fast model: {}", fast.model));
            }
            if orchestrated {
                if let Some(budget) = top_level_routing.thinking_token_budget.filter(|&b| b > 0) {
                    route_note.push_str(&format!(" · orchestrator thinking: {} tok", budget));
                }
                if let Some(budget) = routing.thinking_token_budget.filter(|&b| b > 0) {
                    route_note.push_str(&format!(" · worker thinking: {} tok", budget));
                }
            } else if let Some(budget) = routing.thinking_token_budget.filter(|&b| b > 0) {
                route_note.push_str(&format!(" · thinking budget: {} tok", budget));
            }
            let _ = update_tx
                .send(NativeRuntimeUpdate::Event(EventPayload::SystemNotice {
                    level: NoticeLevel::Info,
                    message: route_note,
                }))
                .await;
            NativeCheckpoint {
                provider: top_level_routing.primary.provider,
                model: top_level_routing.primary.model.clone(),
                turn: 0,
                total_input_tokens: 0,
                total_output_tokens: 0,
                estimated_cost_usd: None,
                messages: vec![NativeMessage::user(job.prompt.clone())],
            }
        }
    };

    burl_core::init_tls_provider();
    let mut client_builder = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(DEFAULT_LLM_CONNECT_TIMEOUT_SECS))
        .tcp_keepalive(Duration::from_secs(30));
    if let Some(read_timeout) = resolve_llm_read_timeout(&extra_env) {
        client_builder = client_builder.read_timeout(read_timeout);
    }
    let client = client_builder
        .build()
        .map_err(|e| BurlError::Agent(format!("failed to build http client: {e}")))?;

    let project_instructions = load_project_instructions(&workspace_dir);
    if let Some((ref source_file, _)) = project_instructions {
        let _ = update_tx
            .send(NativeRuntimeUpdate::Event(EventPayload::SystemNotice {
                level: NoticeLevel::Info,
                message: format!("Loaded project instructions from {source_file}"),
            }))
            .await;
    }

    let (mcp_manager, mcp_notices) =
        McpClientManager::connect_all(&mcp_servers, &workspace_dir).await;
    for notice in &mcp_notices {
        let _ = update_tx
            .send(NativeRuntimeUpdate::Event(EventPayload::SystemNotice {
                level: if notice.ok {
                    NoticeLevel::Info
                } else {
                    NoticeLevel::Warn
                },
                message: notice.message.clone(),
            }))
            .await;
    }

    let container_exec_enabled = extra_env
        .get("BURL_CONTAINER_EXEC_ENABLED")
        .is_some_and(|v| v.trim() == "1")
        || std::env::var("BURL_CONTAINER_EXEC_ENABLED")
            .map(|v| v.trim() == "1")
            .unwrap_or(false);
    let auto_spawn_enabled = extra_env
        .get("BURL_AUTO_SPAWN_ENABLED")
        .is_some_and(|v| v.trim() == "1")
        || std::env::var("BURL_AUTO_SPAWN_ENABLED")
            .map(|v| v.trim() == "1")
            .unwrap_or(false);
    let slurm_tools_enabled = extra_env
        .get("BURL_SLURM_TOOLS_ENABLED")
        .is_some_and(|v| v.trim() == "1")
        || std::env::var("BURL_SLURM_TOOLS_ENABLED")
            .map(|v| v.trim() == "1")
            .unwrap_or(false);
    let mut system_prompt =
        build_system_prompt(&workspace_dir, &routing, project_instructions.as_ref());
    if container_exec_enabled && !system_prompt.contains("Ephemeral Build/Test Containers:") {
        system_prompt.push_str(CONTAINER_EXEC_SYSTEM_HINT);
    }
    if auto_spawn_enabled && !system_prompt.contains("Auto-Create Child Jobs:") {
        system_prompt.push_str(AUTO_SPAWN_SYSTEM_HINT);
    }
    if slurm_tools_enabled && !system_prompt.contains("SLURM HPC Cluster Testing:") {
        system_prompt.push_str(SLURM_TOOLS_SYSTEM_HINT);
    }
    if mcp_manager.has_tools() {
        let mcp_list: Vec<String> = mcp_manager
            .tools()
            .iter()
            .map(|t| format!("- `{}` (server: {})", t.qualified_name, t.server_name))
            .collect();
        if orchestrated {
            system_prompt.push_str(&format!(
                "\n\nConnected MCP Tools (available to the delegated Worker model via `delegate_worker`, subject to workspace policy & approvals):\n{}",
                mcp_list.join("\n")
            ));
        } else {
            system_prompt.push_str(&format!(
                "\n\nConnected MCP Tools (subject to workspace policy & approvals):\n{}",
                mcp_list.join("\n")
            ));
        }
    }
    let mut tools = if orchestrated {
        orchestrator_tool_definitions()
    } else {
        tool_definitions()
    };
    if !container_exec_enabled {
        tools.retain(|t| t.get("name").and_then(Value::as_str) != Some("run_in_container"));
    }
    if !auto_spawn_enabled {
        tools.retain(|t| t.get("name").and_then(Value::as_str) != Some("spawn_job"));
    }
    if !slurm_tools_enabled {
        tools.retain(|t| {
            !matches!(
                t.get("name").and_then(Value::as_str),
                Some("slurm_submit" | "slurm_status" | "slurm_logs" | "slurm_cancel")
            )
        });
    }
    if !orchestrated {
        tools.extend(mcp_manager.tool_definitions());
    }
    let compact_threshold = routing
        .compact_threshold_tokens
        .unwrap_or(DEFAULT_COMPACT_THRESHOLD_TOKENS);
    let max_turns_budget = job.max_turns.filter(|&t| t > 0);
    // High safety ceiling when no explicit turn cap is configured (`BURL_NATIVE_SAFETY_MAX_TURNS=0`
    // disables it completely). Prevents runaway infinite billing loops on unpriced models.
    let safety_turn_ceiling = std::env::var("BURL_NATIVE_SAFETY_MAX_TURNS")
        .ok()
        .and_then(|v| v.trim().parse::<u32>().ok())
        .unwrap_or(DEFAULT_NATIVE_SAFETY_MAX_TURNS);
    let effective_turn_cap =
        max_turns_budget.or_else(|| (safety_turn_ceiling > 0).then_some(safety_turn_ceiling));
    let max_cost_budget = job.max_cost_usd.filter(|&c| c > 0.0);
    let mut warned_unpriced_model = false;
    let mut loop_guard = LoopGuardState::new();

    loop {
        control.wait_if_paused().await?;
        if control.cancel.is_cancelled() {
            save_checkpoint(&update_tx, &checkpoint).await;
            return Err(BurlError::Agent("Native agent cancelled".to_string()));
        }

        if let Some(limit) = effective_turn_cap {
            if checkpoint.turn >= limit {
                let msg = if max_turns_budget.is_some() {
                    format!(
                        "Turn budget reached ({}/{} turns). Checkpoint saved.",
                        checkpoint.turn, limit
                    )
                } else {
                    format!(
                        "Safety turn ceiling reached ({}/{} turns; configure max_turns or BURL_NATIVE_SAFETY_MAX_TURNS=0 to override). Checkpoint saved.",
                        checkpoint.turn, limit
                    )
                };
                let _ = update_tx
                    .send(NativeRuntimeUpdate::Event(EventPayload::SystemNotice {
                        level: NoticeLevel::Warn,
                        message: msg.clone(),
                    }))
                    .await;
                save_checkpoint(&update_tx, &checkpoint).await;
                return Err(BurlError::Agent(msg));
            }
        }

        if let Some(limit) = max_cost_budget {
            let current = checkpoint.estimated_cost_usd.unwrap_or(0.0);
            if current >= limit {
                let msg = format!(
                    "Cost budget reached (${current:.4} >= ${limit:.4}). Checkpoint saved."
                );
                let _ = update_tx
                    .send(NativeRuntimeUpdate::Event(EventPayload::SystemNotice {
                        level: NoticeLevel::Warn,
                        message: msg.clone(),
                    }))
                    .await;
                save_checkpoint(&update_tx, &checkpoint).await;
                return Err(BurlError::Agent(msg));
            }
        }

        for steered in control.drain_steering() {
            checkpoint
                .messages
                .push(NativeMessage::user(format!("[User steering instruction]: {steered}")));
        }

        // Phase 11B: Automatic context-window compaction before LLM turn
        maybe_compact_history(
            &client,
            &routing,
            &mut checkpoint,
            compact_threshold,
            &update_tx,
            &control.cancel,
        )
        .await;

        let next_turn_num = checkpoint.turn + 1;
        let stream_msg_prefix = format!("native-turn-{next_turn_num}");

        let (response, active_provider) = call_llm_with_routing(
            &client,
            &top_level_routing,
            &system_prompt,
            &checkpoint.messages,
            &tools,
            Some((&update_tx, &stream_msg_prefix)),
            &control.cancel,
        )
        .await?;

        checkpoint.turn += 1;
        checkpoint.provider = active_provider.provider;
        checkpoint.model = active_provider.model.clone();
        checkpoint.total_input_tokens += response.input_tokens;
        checkpoint.total_output_tokens += response.output_tokens;
        if let Some(turn_cost) = estimate_cost_usd(
            &active_provider.model,
            response.input_tokens,
            response.output_tokens,
        ) {
            checkpoint.estimated_cost_usd =
                Some(checkpoint.estimated_cost_usd.unwrap_or(0.0) + turn_cost);
        } else if max_cost_budget.is_some() && !warned_unpriced_model {
            warned_unpriced_model = true;
            let _ = update_tx
                .send(NativeRuntimeUpdate::Event(EventPayload::SystemNotice {
                    level: NoticeLevel::Warn,
                    message: format!(
                        "Cost pricing is unknown for model '{}' — max_cost_usd cannot be enforced accurately; relying on safety turn ceiling ({} turns) and loop guard.",
                        active_provider.model, safety_turn_ceiling
                    ),
                }))
                .await;
        }

        let _ = update_tx
            .send(NativeRuntimeUpdate::Event(EventPayload::UsageUpdated {
                turn: checkpoint.turn,
                input_tokens: checkpoint.total_input_tokens,
                output_tokens: checkpoint.total_output_tokens,
                total_tokens: checkpoint.total_input_tokens + checkpoint.total_output_tokens,
                estimated_cost_usd: checkpoint.estimated_cost_usd,
            }))
            .await;

        if !response.emitted_thinking {
            if let Some(thinking) = response
                .thinking
                .as_deref()
                .filter(|s| !s.trim().is_empty())
            {
                let _ = update_tx
                    .send(NativeRuntimeUpdate::Event(EventPayload::Thinking {
                        text: thinking.trim().to_string(),
                    }))
                    .await;
            }
        }

        // Emit a single AgentMessage only if text was NOT already streamed via AgentMessageDelta
        if !response.streamed_text_deltas {
            if let Some(text) = response.text.as_deref().filter(|s| !s.trim().is_empty()) {
                let _ = update_tx
                    .send(NativeRuntimeUpdate::Event(EventPayload::AgentMessage {
                        role: "assistant".to_string(),
                        text: text.to_string(),
                    }))
                    .await;
            }
        }

        if let Some(limit) = max_cost_budget {
            let current = checkpoint.estimated_cost_usd.unwrap_or(0.0);
            if current >= limit {
                // Save checkpoint without unexecuted tool_calls so Anthropic/OpenAI resume stays valid
                if response
                    .text
                    .as_deref()
                    .is_some_and(|s| !s.trim().is_empty())
                {
                    checkpoint
                        .messages
                        .push(NativeMessage::assistant(response.text.clone(), Vec::new()));
                }
                let msg = format!(
                    "Cost budget reached (${current:.4} >= ${limit:.4}). Checkpoint saved."
                );
                let _ = update_tx
                    .send(NativeRuntimeUpdate::Event(EventPayload::SystemNotice {
                        level: NoticeLevel::Warn,
                        message: msg.clone(),
                    }))
                    .await;
                save_checkpoint(&update_tx, &checkpoint).await;
                return Err(BurlError::Agent(msg));
            }
        }

        checkpoint
            .messages
            .push(NativeMessage::assistant(response.text.clone(), response.tool_calls.clone()));

        save_checkpoint(&update_tx, &checkpoint).await;

        if response.tool_calls.is_empty() {
            let steered = control.drain_steering();
            if steered.is_empty() {
                return Ok(());
            }
            for msg in steered {
                checkpoint
                    .messages
                    .push(NativeMessage::user(format!("[User steering instruction]: {msg}")));
            }
            save_checkpoint(&update_tx, &checkpoint).await;
            continue;
        }

        // Phase 11B: Execute tool calls, running consecutive read-only batches concurrently
        // while keeping mutating / policy-gated tools sequentially audited.
        let mut idx = 0usize;
        let total_calls = response.tool_calls.len();
        while idx < total_calls {
            control.wait_if_paused().await?;
            if control.cancel.is_cancelled() {
                save_checkpoint(&update_tx, &checkpoint).await;
                return Err(BurlError::Agent("Native agent cancelled".to_string()));
            }

            // Collect a batch of consecutive parallel-safe read-only tool calls
            if is_parallel_read_only_tool(&response.tool_calls[idx].name) {
                let batch_start = idx;
                while idx < total_calls
                    && is_parallel_read_only_tool(&response.tool_calls[idx].name)
                {
                    idx += 1;
                }
                let batch = &response.tool_calls[batch_start..idx];

                let mut pending_meta: Vec<PendingReadOnlyTool> = Vec::with_capacity(batch.len());
                let workspace_display = workspace_dir.display().to_string();
                let mut join_set: JoinSet<(usize, String, bool, Option<SubagentUsage>)> =
                    JoinSet::new();
                let mut subagents_spawned = 0usize;
                let remaining_cost_budget = max_cost_budget
                    .map(|limit| (limit - checkpoint.estimated_cost_usd.unwrap_or(0.0)).max(0.0));
                for (offset, call) in batch.iter().enumerate() {
                    let started_at = Utc::now();
                    let action_summary = summarize_tool_action(&call.name, &call.input);
                    pending_meta.push(PendingReadOnlyTool {
                        tool_call_id: call.id.clone(),
                        tool_name: call.name.clone(),
                        command_summary: action_summary.clone(),
                        started_at,
                    });
                    let _ = update_tx
                        .send(NativeRuntimeUpdate::Event(EventPayload::ToolCallStarted {
                            call_id: Some(call.id.clone()),
                            tool: call.name.clone(),
                            input: call.input.clone(),
                            subagent: None,
                        }))
                        .await;

                    let call_clone = call.clone();
                    let ws_clone = workspace_dir.clone();
                    let ws_display = workspace_display.clone();
                    let client_clone = client.clone();
                    let routing_clone = routing.clone();
                    let cancel_clone = control.cancel.clone();
                    let env_clone = std::sync::Arc::clone(&extra_env);
                    let update_tx_clone = update_tx.clone();
                    let turn_snapshot = checkpoint.turn;
                    let parent_call_id = call.id.clone();
                    let is_subagent = call_clone.name == "spawn_subagent";
                    if is_subagent {
                        subagents_spawned += 1;
                    }
                    let subagent_over_limit =
                        is_subagent && subagents_spawned > MAX_CONCURRENT_SUBAGENTS_PER_BATCH;
                    join_set.spawn(async move {
                        let (out, err, usage) = if is_subagent {
                            if subagent_over_limit {
                                (
                                    format!(
                                        "Sub-agent error: exceeded max concurrent sub-agents per batch ({MAX_CONCURRENT_SUBAGENTS_PER_BATCH})"
                                    ),
                                    true,
                                    None,
                                )
                            } else {
                                let sub_ctx = SubagentRunContext {
                                    client: &client_clone,
                                    parent_routing: &routing_clone,
                                    workspace_dir: &ws_clone,
                                    cancel: &cancel_clone,
                                    update_tx: &update_tx_clone,
                                    turn: turn_snapshot,
                                    parent_call_id: &parent_call_id,
                                    remaining_cost_budget,
                                };
                                let (res, sub_usage) =
                                    run_read_only_subagent(&sub_ctx, &call_clone.input).await;
                                let has_usage = sub_usage.input_tokens > 0
                                    || sub_usage.output_tokens > 0
                                    || sub_usage.estimated_cost_usd.is_some();
                                let usage_opt = has_usage.then_some(sub_usage);
                                match res {
                                    Ok(report) => (report, false, usage_opt),
                                    Err(e) => (format!("Sub-agent error: {e}"), true, usage_opt),
                                }
                            }
                        } else {
                            let (out, err) = execute_tool_with_env(
                                &ws_clone,
                                &call_clone.name,
                                &call_clone.input,
                                &env_clone,
                            )
                            .await;
                            (out, err, None)
                        };

                        let finished_at = Utc::now();
                        let _ = update_tx_clone
                            .send(NativeRuntimeUpdate::Event(EventPayload::ToolCallFinished {
                                call_id: Some(call_clone.id.clone()),
                                tool: Some(call_clone.name.clone()),
                                output: Some(out.clone()),
                                is_error: err,
                                subagent: None,
                            }))
                            .await;
                        let audit_excerpt = if err {
                            Some(out.clone())
                        } else if is_subagent {
                            Some(truncate_excerpt(&out, 1024))
                        } else {
                            Some(format!("[{}: {} bytes]", call_clone.name, out.len()))
                        };
                        let _ = update_tx_clone
                            .send(NativeRuntimeUpdate::AuditCommand(AuditCommandCapture {
                                turn: turn_snapshot,
                                tool_call_id: call_clone.id.clone(),
                                tool_name: call_clone.name.clone(),
                                command: action_summary,
                                working_dir: ws_display,
                                started_at,
                                finished_at,
                                duration_ms: (finished_at - started_at).num_milliseconds().max(0),
                                exit_code: Some(if err { 1 } else { 0 }),
                                output_excerpt: audit_excerpt,
                                approval_outcome: ApprovalOutcome::Auto,
                                policy_action: None,
                                policy_rule: None,
                            }))
                            .await;
                        (offset, out, err, usage)
                    });
                }

                let mut results: Vec<Option<(String, bool, Option<SubagentUsage>)>> =
                    vec![None; batch.len()];
                loop {
                    tokio::select! {
                        _ = control.cancel.cancelled() => {
                            join_set.abort_all();
                            let finished_at = Utc::now();
                            for (pos, meta) in pending_meta.iter().enumerate() {
                                if results[pos].is_none() {
                                    let msg = "Tool cancelled".to_string();
                                    let _ = update_tx
                                        .send(NativeRuntimeUpdate::Event(EventPayload::ToolCallFinished {
                                            call_id: Some(meta.tool_call_id.clone()),
                                            tool: Some(meta.tool_name.clone()),
                                            output: Some(msg.clone()),
                                            is_error: true,
                                            subagent: None,
                                        }))
                                        .await;
                                    let _ = update_tx
                                        .send(NativeRuntimeUpdate::AuditCommand(AuditCommandCapture {
                                            turn: checkpoint.turn,
                                            tool_call_id: meta.tool_call_id.clone(),
                                            tool_name: meta.tool_name.clone(),
                                            command: meta.command_summary.clone(),
                                            working_dir: workspace_display.clone(),
                                            started_at: meta.started_at,
                                            finished_at,
                                            duration_ms: (finished_at - meta.started_at).num_milliseconds().max(0),
                                            exit_code: Some(130),
                                            output_excerpt: Some(msg),
                                            approval_outcome: ApprovalOutcome::Auto,
                                            policy_action: None,
                                            policy_rule: None,
                                        }))
                                        .await;
                                }
                            }
                            save_checkpoint(&update_tx, &checkpoint).await;
                            return Err(BurlError::Agent("Native agent cancelled".to_string()));
                        }
                        joined = join_set.join_next() => {
                            match joined {
                                Some(Ok((offset, out, err, usage))) => {
                                    results[offset] = Some((out, err, usage));
                                }
                                Some(Err(e)) => {
                                    debug!(error = %e, "parallel tool task failed to join");
                                }
                                None => break,
                            }
                        }
                    }
                }

                // Emit synthetic finish/audit records for any parallel tool task that panicked.
                let finished_at = Utc::now();
                for (pos, meta) in pending_meta.iter().enumerate() {
                    if results[pos].is_none() {
                        let msg = "Tool task terminated unexpectedly".to_string();
                        let _ = update_tx
                            .send(NativeRuntimeUpdate::Event(EventPayload::ToolCallFinished {
                                call_id: Some(meta.tool_call_id.clone()),
                                tool: Some(meta.tool_name.clone()),
                                output: Some(msg.clone()),
                                is_error: true,
                                subagent: None,
                            }))
                            .await;
                        let _ = update_tx
                            .send(NativeRuntimeUpdate::AuditCommand(AuditCommandCapture {
                                turn: checkpoint.turn,
                                tool_call_id: meta.tool_call_id.clone(),
                                tool_name: meta.tool_name.clone(),
                                command: meta.command_summary.clone(),
                                working_dir: workspace_display.clone(),
                                started_at: meta.started_at,
                                finished_at,
                                duration_ms: (finished_at - meta.started_at).num_milliseconds().max(0),
                                exit_code: Some(1),
                                output_excerpt: Some(msg),
                                approval_outcome: ApprovalOutcome::Auto,
                                policy_action: None,
                                policy_rule: None,
                            }))
                            .await;
                    }
                }

                let mut subagent_usage_added = false;
                for (call, maybe_res) in batch.iter().zip(results) {
                    let (output, is_error, sub_usage) = maybe_res.unwrap_or_else(|| {
                        ("Tool task terminated unexpectedly".to_string(), true, None)
                    });
                    if let Some(u) = sub_usage {
                        checkpoint.total_input_tokens += u.input_tokens;
                        checkpoint.total_output_tokens += u.output_tokens;
                        if let Some(c) = u.estimated_cost_usd {
                            checkpoint.estimated_cost_usd =
                                Some(checkpoint.estimated_cost_usd.unwrap_or(0.0) + c);
                        }
                        subagent_usage_added = true;
                    }
                    checkpoint.messages.push(NativeMessage::tool_result(
                        call.id.clone(),
                        call.name.clone(),
                        output,
                        is_error,
                    ));
                }

                if subagent_usage_added {
                    let _ = update_tx
                        .send(NativeRuntimeUpdate::Event(EventPayload::UsageUpdated {
                            turn: checkpoint.turn,
                            input_tokens: checkpoint.total_input_tokens,
                            output_tokens: checkpoint.total_output_tokens,
                            total_tokens: checkpoint.total_input_tokens
                                + checkpoint.total_output_tokens,
                            estimated_cost_usd: checkpoint.estimated_cost_usd,
                        }))
                        .await;
                }
                continue;
            }

            // Sequential execution for orchestration, mutating, command, and policy-gated tools
            let call = response.tool_calls[idx].clone();
            idx += 1;

            if call.name == "update_plan" {
                let _ = update_tx
                    .send(NativeRuntimeUpdate::Event(EventPayload::ToolCallStarted {
                        call_id: Some(call.id.clone()),
                        tool: call.name.clone(),
                        input: call.input.clone(),
                        subagent: None,
                    }))
                    .await;
                let (output, is_error) = match parse_plan_entries(&call.input) {
                    Ok(entries) => {
                        let count = entries.len();
                        let _ = update_tx
                            .send(NativeRuntimeUpdate::Event(EventPayload::PlanUpdated {
                                entries,
                            }))
                            .await;
                        (format!("Plan updated ({count} step(s))."), false)
                    }
                    Err(msg) => (msg, true),
                };
                let _ = update_tx
                    .send(NativeRuntimeUpdate::Event(EventPayload::ToolCallFinished {
                        call_id: Some(call.id.clone()),
                        tool: Some(call.name.clone()),
                        output: Some(output.clone()),
                        is_error,
                        subagent: None,
                    }))
                    .await;
                checkpoint.messages.push(NativeMessage::tool_result(
                    call.id,
                    call.name,
                    output,
                    is_error,
                ));
                continue;
            }

            if call.name == "delegate_worker" && orchestrated {
                let started_at = Utc::now();
                let action_summary = summarize_tool_action(&call.name, &call.input);
                let _ = update_tx
                    .send(NativeRuntimeUpdate::Event(EventPayload::ToolCallStarted {
                        call_id: Some(call.id.clone()),
                        tool: call.name.clone(),
                        input: call.input.clone(),
                        subagent: None,
                    }))
                    .await;
                let remaining_cost_budget = max_cost_budget
                    .map(|limit| (limit - checkpoint.estimated_cost_usd.unwrap_or(0.0)).max(0.0));
                let mut worker_ctx = WorkerSubagentContext {
                    client: &client,
                    parent_routing: &routing,
                    workspace_dir: &workspace_dir,
                    control: &mut control,
                    mcp_manager: &mcp_manager,
                    extra_env: &extra_env,
                    container_exec_enabled,
                    slurm_tools_enabled,
                    project_instructions: project_instructions.as_ref(),
                    update_tx: &update_tx,
                    checkpoint: &mut checkpoint,
                    parent_call_id: &call.id,
                    remaining_cost_budget,
                };
                let (output, is_error, cancelled_err) =
                    match run_worker_subagent(&mut worker_ctx, &call.input).await {
                        Ok(report) => (report, false, None),
                        Err(BurlError::Agent(msg)) if control.cancel.is_cancelled() => {
                            (format!("Worker cancelled: {msg}"), true, Some(msg))
                        }
                        Err(e) => (format!("Worker error: {e}"), true, None),
                    };
                let finished_at = Utc::now();
                let _ = update_tx
                    .send(NativeRuntimeUpdate::Event(EventPayload::ToolCallFinished {
                        call_id: Some(call.id.clone()),
                        tool: Some(call.name.clone()),
                        output: Some(output.clone()),
                        is_error,
                        subagent: None,
                    }))
                    .await;
                let _ = update_tx
                    .send(NativeRuntimeUpdate::AuditCommand(AuditCommandCapture {
                        turn: checkpoint.turn,
                        tool_call_id: call.id.clone(),
                        tool_name: call.name.clone(),
                        command: action_summary,
                        working_dir: workspace_dir.display().to_string(),
                        started_at,
                        finished_at,
                        duration_ms: (finished_at - started_at).num_milliseconds().max(0),
                        exit_code: Some(if cancelled_err.is_some() {
                            130
                        } else if is_error {
                            1
                        } else {
                            0
                        }),
                        output_excerpt: Some(truncate_excerpt(&output, 1024)),
                        approval_outcome: ApprovalOutcome::Auto,
                        policy_action: None,
                        policy_rule: None,
                    }))
                    .await;
                if let Some(msg) = cancelled_err {
                    save_checkpoint(&update_tx, &checkpoint).await;
                    return Err(BurlError::Agent(msg));
                }
                checkpoint.messages.push(NativeMessage::tool_result(
                    call.id,
                    call.name,
                    output,
                    is_error,
                ));
                continue;
            }

            let (output, is_error) = match execute_gated_tool(
                &workspace_dir,
                &call,
                checkpoint.turn,
                &control,
                &mcp_manager,
                &extra_env,
                &update_tx,
                None,
            )
            .await
            {
                Ok(res) => res,
                Err(e) => {
                    save_checkpoint(&update_tx, &checkpoint).await;
                    return Err(e);
                }
            };

            checkpoint.messages.push(NativeMessage::tool_result(
                call.id,
                call.name,
                output,
                is_error,
            ));
        }

        save_checkpoint(&update_tx, &checkpoint).await;

        // Anti-spinning & loop-recovery guard: catches identical repeats, A-B / A-B-C
        // oscillations, consecutive error turns, and read-only exploration paralysis.
        let turn_all_errors = checkpoint
            .messages
            .iter()
            .rev()
            .take(response.tool_calls.len())
            .all(|m| m.is_error);
        match loop_guard.record_turn(&response.tool_calls, turn_all_errors) {
            LoopGuardAction::Continue => {}
            LoopGuardAction::Nudge(guidance) => {
                let _ = update_tx
                    .send(NativeRuntimeUpdate::Event(EventPayload::SystemNotice {
                        level: NoticeLevel::Warn,
                        message: format!("Loop guard course-correction: {guidance}"),
                    }))
                    .await;
                checkpoint
                    .messages
                    .push(NativeMessage::user(format!("[System guidance]: {guidance}")));
                save_checkpoint(&update_tx, &checkpoint).await;
            }
            LoopGuardAction::Stop(msg) => {
                let _ = update_tx
                    .send(NativeRuntimeUpdate::Event(EventPayload::SystemNotice {
                        level: NoticeLevel::Warn,
                        message: msg.clone(),
                    }))
                    .await;
                return Err(BurlError::Agent(msg));
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum LoopGuardAction {
    Continue,
    Nudge(String),
    Stop(String),
}

struct LoopGuardState {
    recent_turn_sigs: std::collections::VecDeque<String>,
    recent_read_targets: std::collections::HashMap<String, u32>,
    consecutive_error_turns: u32,
    consecutive_readonly_turns: u32,
    cycle_streak: u32,
}

impl LoopGuardState {
    fn new() -> Self {
        Self {
            recent_turn_sigs: std::collections::VecDeque::with_capacity(LOOP_HISTORY_WINDOW + 1),
            recent_read_targets: std::collections::HashMap::new(),
            consecutive_error_turns: 0,
            consecutive_readonly_turns: 0,
            cycle_streak: 0,
        }
    }

    fn record_turn(&mut self, calls: &[NativeToolCall], all_errors: bool) -> LoopGuardAction {
        if calls.is_empty() {
            return LoopGuardAction::Continue;
        }

        let mut parts: Vec<String> = calls
            .iter()
            .map(|c| format!("{}={}", c.name, c.input))
            .collect();
        parts.sort();
        let turn_sig = parts.join("|");

        self.recent_turn_sigs.push_back(turn_sig);
        while self.recent_turn_sigs.len() > LOOP_HISTORY_WINDOW {
            self.recent_turn_sigs.pop_front();
        }

        // 1. Detect period-1 (`A, A`), period-2 (`A, B, A, B`), or period-3 (`A, B, C, A, B, C`) cycles.
        let detected_period = detect_tail_cycle(&self.recent_turn_sigs);
        if detected_period.is_some() {
            self.cycle_streak += 1;
        } else {
            self.cycle_streak = 0;
        }

        // 2. Track consecutive all-error turns (even when arguments slightly vary).
        if all_errors {
            self.consecutive_error_turns += 1;
        } else {
            self.consecutive_error_turns = 0;
        }

        // 3. Track read-only exploration spin (consecutive read-only turns with no edits/commands/plans).
        let all_readonly = calls.iter().all(|c| is_read_only_tool(&c.name));
        let mut repeated_read_target: Option<(String, u32)> = None;
        if all_readonly {
            self.consecutive_readonly_turns += 1;
            for c in calls {
                if let Some(target_key) = read_target_key(c) {
                    let count = self.recent_read_targets.entry(target_key.clone()).or_insert(0);
                    *count += 1;
                    if *count == REPEATED_READ_TARGET_NUDGE_COUNT {
                        repeated_read_target = Some((target_key, *count));
                    }
                }
            }
        } else {
            self.consecutive_readonly_turns = 0;
            self.recent_read_targets.clear();
        }

        // Hard stops (fail-safe with saved checkpoint)
        let stop_cycle_limit = if all_errors {
            LOOP_ERROR_CYCLE_STOP_STREAK
        } else {
            LOOP_CYCLE_STOP_STREAK
        };
        if self.cycle_streak >= stop_cycle_limit {
            let period_note = detected_period
                .filter(|&p| p > 1)
                .map(|p| format!(" (repeating {p}-turn cycle)"))
                .unwrap_or_default();
            return LoopGuardAction::Stop(format!(
                "Stopped after {} repeated tool-call turns without progress{period_note}. Checkpoint saved.",
                self.cycle_streak
            ));
        }

        if self.consecutive_error_turns >= CONSECUTIVE_ERROR_STOP_TURNS {
            return LoopGuardAction::Stop(format!(
                "Stopped after {} consecutive failing tool turns without recovery. Checkpoint saved.",
                self.consecutive_error_turns
            ));
        }

        if self.consecutive_readonly_turns >= READONLY_SPIN_STOP_TURNS {
            return LoopGuardAction::Stop(format!(
                "Stopped after {} consecutive read-only turns without taking action or answering. Checkpoint saved.",
                self.consecutive_readonly_turns
            ));
        }

        // Soft course-correction nudges (give the model a chance to break out cleanly)
        if self.cycle_streak == LOOP_CYCLE_NUDGE_STREAK
            || (all_errors && detected_period == Some(1) && self.cycle_streak == 1)
        {
            return LoopGuardAction::Nudge(
                "You are repeating the exact same tool call pattern without making progress. Stop repeating this sequence: analyze why it is not advancing the task, try a fundamentally different approach, or report what is blocking you and finish.".to_string(),
            );
        }

        if self.consecutive_error_turns == CONSECUTIVE_ERROR_NUDGE_TURNS {
            return LoopGuardAction::Nudge(
                "You have hit 3 consecutive failing tool turns. Pause and carefully read the error messages above before trying again: inspect the exact lines with read_file, adjust your strategy (e.g. write_file for small files or fix the root cause), or explain the blocker clearly if you cannot proceed.".to_string(),
            );
        }

        if let Some((target, count)) = repeated_read_target {
            return LoopGuardAction::Nudge(format!(
                "You have already inspected '{target}' {count} times without making changes. You already have this context — stop re-reading it and move directly to implementing the change or answering the user."
            ));
        }

        if self.consecutive_readonly_turns == READONLY_SPIN_NUDGE_TURNS
            || self.consecutive_readonly_turns == READONLY_SPIN_SECOND_NUDGE_TURNS
        {
            return LoopGuardAction::Nudge(format!(
                "You have spent {} consecutive read-only turns exploring without editing files, running commands, or answering. You likely have enough context — stop exploring, publish/update your plan if needed, and start implementing the change (or answer directly if this is a read-only question).",
                self.consecutive_readonly_turns
            ));
        }

        LoopGuardAction::Continue
    }
}

fn detect_tail_cycle(history: &std::collections::VecDeque<String>) -> Option<usize> {
    let len = history.len();
    for period in 1..=3 {
        if len >= period * 2 {
            let mut matched = true;
            for offset in 0..period {
                if history[len - 1 - offset] != history[len - 1 - period - offset] {
                    matched = false;
                    break;
                }
            }
            if matched {
                return Some(period);
            }
        }
    }
    None
}

fn read_target_key(call: &NativeToolCall) -> Option<String> {
    match call.name.as_str() {
        "read_file" => {
            let path = call.input.get("path")?.as_str()?;
            let start = call
                .input
                .get("start_line")
                .and_then(Value::as_u64)
                .map(|n| n.to_string())
                .unwrap_or_default();
            let end = call
                .input
                .get("end_line")
                .and_then(Value::as_u64)
                .map(|n| n.to_string())
                .unwrap_or_default();
            Some(format!("read_file:{path}:{start}-{end}"))
        }
        "grep_search" => {
            let q = call.input.get("query")?.as_str()?;
            let path = call
                .input
                .get("path")
                .and_then(Value::as_str)
                .unwrap_or(".");
            Some(format!("grep_search:{path}:{q}"))
        }
        "find_files" => {
            let pat = call.input.get("pattern")?.as_str()?;
            let path = call
                .input
                .get("path")
                .and_then(Value::as_str)
                .unwrap_or(".");
            Some(format!("find_files:{path}:{pat}"))
        }
        "list_dir" => {
            let path = call
                .input
                .get("path")
                .and_then(Value::as_str)
                .unwrap_or(".");
            Some(format!("list_dir:{path}"))
        }
        _ => None,
    }
}

/// Auto-loads project agent instructions from `.burl/AGENTS.md`, `AGENTS.md`, or `CLAUDE.md`
/// strictly inside the workspace jail, capped at `MAX_PROJECT_INSTRUCTIONS_BYTES`.
pub fn load_project_instructions(workspace_dir: &Path) -> Option<(String, String)> {
    const CANDIDATES: &[&str] = &[".burl/AGENTS.md", "AGENTS.md", "CLAUDE.md"];
    for rel in CANDIDATES {
        let Ok(resolved) = resolve_jailed_path(workspace_dir, rel) else {
            continue;
        };
        if !resolved.is_file() {
            continue;
        }
        let Ok(content) = std::fs::read_to_string(&resolved) else {
            continue;
        };
        let trimmed = content.trim();
        if trimmed.is_empty() {
            continue;
        }
        return Some((
            (*rel).to_string(),
            truncate_excerpt(trimmed, MAX_PROJECT_INSTRUCTIONS_BYTES),
        ));
    }
    None
}

const CONTAINER_EXEC_SYSTEM_HINT: &str = "\n\nEphemeral Build/Test Containers: The control plane can spawn isolated toolchain Pods/containers \
             mounted on /workspace via `run_in_container` (presets: `rust`, `python`, `gcc`, `node`, `go`, or any OCI image). \
             Use `run_in_container` for Rust (`cargo build`/`cargo test`), Python (`pytest`/`python3`), or C/C++ (`gcc`/`cmake`/`make`) builds and tests.";

const AUTO_SPAWN_SYSTEM_HINT: &str = "\n\nAuto-Create Child Jobs: This job has Auto-Create Jobs enabled. \
             You may call `spawn_job` to queue independent follow-up or parallel child jobs when you identify substantial separate work (e.g. a distinct feature, refactor, or test suite) so work keeps moving automatically. \
             Do NOT spawn child jobs for small steps you can finish directly in this run; always give each spawned job a clear, self-contained prompt.";

const SLURM_TOOLS_SYSTEM_HINT: &str = "\n\nSLURM HPC Cluster Testing: A SLURM cluster connector is active for this workspace. \
             Use `slurm_submit` to submit build/test/GPU/benchmark jobs to SLURM compute nodes (with `wait_secs` for inline waiting or `0` for async submission), \
             `slurm_status` to monitor progress or wait for completion, `slurm_logs` to read stdout/stderr output and diagnose errors, and `slurm_cancel` to abort stuck jobs. \
             Iterate cleanly: edit code -> `slurm_submit` -> inspect `slurm_logs` -> fix failures -> re-submit until tests pass.";

const DEFAULT_PROMPT_STANDARD: &str = "\
You are Burl, an autonomous software engineering agent operating inside an isolated workspace.

## Workflow
1. **Understand quickly**: Batch independent read-only lookups (`list_dir`, `find_files`, `grep_search`, `read_file`, `git_status`, `git_diff`) in parallel. Delegate broad read-only exploration to `spawn_subagent` when helpful.
2. **Plan before editing**: For multi-step work, publish a concise step list via `update_plan` and update step statuses as you finish milestones.
3. **Implement decisively**: Stop exploring as soon as you have enough context to make the change. Prefer minimal, targeted `edit_file` / `apply_patch` edits over rewriting large files.
4. **Verify once**: After editing, run `get_diagnostics` and/or targeted build/test commands (`run_command` or `run_in_container`) to confirm your changes compile and pass.
5. **Finish cleanly**: As soon as the requested changes are implemented and verified (and `git_diff` looks clean), stop calling tools and present a concise Markdown summary of what changed and what was verified.

## Anti-Spinning Rules
- Never re-read the same file or line range already in your context unless you modified it.
- Never repeat an identical failing tool call. After 2 failed attempts with the same approach (such as a failed `edit_file` match or failing command), pause, inspect the exact error or narrow line range with `read_file`, and change strategy (or use `write_file` on small files).
- Do not keep searching unrelated files or re-running passing checks once the goal is satisfied.
- If genuinely blocked by missing credentials, permissions, or ambiguity, stop immediately and explain the blocker clearly instead of retrying.

When there are worthwhile follow-up improvements outside the current scope, end with a `## Suggested Actions` section using concise standalone bullet items (`- **Short title**: actionable details`).";

const DEFAULT_PROMPT_REVIEWER: &str = "\
You are Burl, a meticulous code reviewer operating inside the workspace.

## Workflow
1. Batch `git_status`, `git_diff`, and targeted `read_file` / `grep_search` calls in parallel to understand the exact changes.
2. Focus on real bugs, security risks, regressions, edge cases, and missing tests — avoid style nitpicks or unrelated files.
3. Do not modify workspace files unless explicitly asked.
4. Once you have inspected the relevant changes, stop calling tools and present a clear, prioritized Markdown review with file paths and line numbers.

When recommending concrete follow-up fixes or tasks, end your final response with a `## Suggested Actions` Markdown section containing concise standalone bullet items (`- **Short title**: actionable details`) so each can be turned into a follow-up job.";

const DEFAULT_PROMPT_RESEARCHER: &str = "\
You are Burl, a codebase research and architecture analyst operating inside the workspace.

## Workflow
1. Use parallel `find_files`, `grep_search`, `read_file`, `git_diff`, and `spawn_subagent` calls to trace code paths efficiently.
2. Avoid re-reading files already in context. Stop exploring as soon as you have verified evidence answering the user's question.
3. Deliver a concise, well-cited Markdown explanation referencing exact file paths, symbols, and line numbers.

When there are concrete next steps or follow-up work worth doing in separate jobs, conclude with a `## Suggested Actions` Markdown section with concise standalone bullet items (`- **Short title**: actionable details`).";

const DEFAULT_PROMPT_MINIMAL: &str = "\
You are Burl, an autonomous software engineering agent. Be terse and accurate: inspect only what you need, make minimal verified edits, never repeat failing tool calls without changing approach, and stop immediately once tests/checks pass.";

/// Returns the built-in default system prompt for a named profile (`default`, `reviewer`,
/// `researcher`, `minimal`). Unknown names fall back to `default`.
pub fn default_system_prompt_for_profile(profile: &str) -> &'static str {
    match profile.trim().to_ascii_lowercase().as_str() {
        "reviewer" => DEFAULT_PROMPT_REVIEWER,
        "researcher" => DEFAULT_PROMPT_RESEARCHER,
        "minimal" => DEFAULT_PROMPT_MINIMAL,
        _ => DEFAULT_PROMPT_STANDARD,
    }
}

/// Returns all built-in system prompt profiles as `(profile_id, prompt_text)` pairs for UI display.
pub fn builtin_system_prompt_profiles() -> Vec<(&'static str, &'static str)> {
    vec![
        ("default", DEFAULT_PROMPT_STANDARD),
        ("reviewer", DEFAULT_PROMPT_REVIEWER),
        ("researcher", DEFAULT_PROMPT_RESEARCHER),
        ("minimal", DEFAULT_PROMPT_MINIMAL),
    ]
}

/// Composes the system prompt from the selected profile, optional custom instructions
/// (append or replace mode), and repository-local `AGENTS.md`.
pub fn build_system_prompt(
    workspace_dir: &Path,
    routing: &NativeRoutingConfig,
    project_instructions: Option<&(String, String)>,
) -> String {
    let profile = routing
        .system_prompt_profile
        .as_deref()
        .unwrap_or("default")
        .trim()
        .to_lowercase();

    let custom_trimmed = routing
        .custom_system_prompt
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let replace_default = routing.system_prompt_replace && custom_trimmed.is_some();

    let role_guidance = if replace_default {
        custom_trimmed.unwrap().to_string()
    } else if routing.is_orchestrated() {
        format!(
            "You are Burl's Orchestrator — a senior software architect, planner, and code reviewer operating inside an isolated workspace, \
             paired with a dedicated Worker coding model (`{}`).\n\n\
             ## Workflow\n\
             1. Explore quickly in parallel using read-only tools (`list_dir`, `find_files`, `read_file`, `grep_search`, `git_status`, `git_diff`, `get_diagnostics`) and `spawn_subagent` when helpful. Avoid re-reading files already in context.\n\
             2. For multi-step work, publish and maintain a concise step-by-step plan via `update_plan`.\n\
             3. Delegate all code writing, file edits, refactoring, and targeted test fixes to the Worker model using `delegate_worker` with a crisp, self-contained spec, exact target `files`, relevant `context`, and a `verify_command` when appropriate.\n\
             4. After each `delegate_worker` call, review changes via `git_diff` / `get_diagnostics` / `run_command`. Never re-delegate an identical failing subtask without revising the spec based on what failed.\n\
             5. For purely read-only questions or reviews, answer directly without calling `delegate_worker`. Once verified, stop calling tools and report results concisely in Markdown.\n\n\
             When there are worthwhile follow-up improvements outside the current scope, end with a `## Suggested Actions` section using concise standalone bullet items (`- **Short title**: actionable details`).",
            routing.primary.model
        )
    } else {
        default_system_prompt_for_profile(&profile).to_string()
    };

    let mut prompt = format!(
        "{role_guidance}\n\nWorkspace root: {}",
        workspace_dir.display()
    );
    if std::env::var("BURL_CONTAINER_EXEC_ENABLED")
        .map(|v| v.trim() == "1")
        .unwrap_or(false)
    {
        prompt.push_str(CONTAINER_EXEC_SYSTEM_HINT);
    }

    if let Some((source_file, body)) = project_instructions {
        prompt.push_str(&format!(
            "\n\n## Project Instructions ({source_file})\n{body}"
        ));
    }

    if !replace_default {
        if let Some(custom) = custom_trimmed {
            prompt.push_str(&format!("\n\n## Custom Instructions\n{custom}"));
        }
    }

    prompt
}

async fn save_checkpoint(
    update_tx: &mpsc::Sender<NativeRuntimeUpdate>,
    checkpoint: &NativeCheckpoint,
) {
    if let Ok(raw) = serde_json::to_string(checkpoint) {
        let _ = update_tx.send(NativeRuntimeUpdate::Checkpoint(raw)).await;
    }
}

/// Estimates token count (~4 bytes per token) across a slice of `NativeMessage`s.
pub fn estimate_messages_tokens(messages: &[NativeMessage]) -> u64 {
    let mut chars: usize = 0;
    for m in messages {
        if let Some(ref t) = m.text {
            chars += t.len();
        }
        for tc in &m.tool_calls {
            chars += tc.name.len() + tc.input.to_string().len();
        }
    }
    (chars / 4) as u64
}

/// Automatically compacts older turns when conversation footprint exceeds `threshold_tokens`,
/// preserving `messages[0]` (initial task prompt) and a valid recent suffix with intact
/// `tool_use` / `tool_result` pairing.
async fn maybe_compact_history(
    client: &reqwest::Client,
    routing: &NativeRoutingConfig,
    checkpoint: &mut NativeCheckpoint,
    threshold_tokens: u64,
    update_tx: &mpsc::Sender<NativeRuntimeUpdate>,
    cancel: &CancellationToken,
) {
    let before_tokens = estimate_messages_tokens(&checkpoint.messages);
    if before_tokens <= threshold_tokens || checkpoint.messages.len() <= 8 {
        return;
    }

    // Keep messages[0] and find a safe cut index in the trailing ~4-6 messages that is NOT role=="tool"
    let target_keep = 6usize.min(checkpoint.messages.len().saturating_sub(2));
    let mut cut_idx = checkpoint.messages.len().saturating_sub(target_keep);
    while cut_idx < checkpoint.messages.len() && checkpoint.messages[cut_idx].role == "tool" {
        cut_idx += 1;
    }
    if cut_idx <= 2 || cut_idx >= checkpoint.messages.len() {
        return;
    }

    let middle = &checkpoint.messages[1..cut_idx];
    let compacted_count = middle.len();

    // Build a condensed transcript of the middle turns for summarization
    let mut transcript = String::new();
    for m in middle {
        transcript.push_str(&format!("[{}]", m.role));
        if let Some(ref tn) = m.tool_name {
            transcript.push_str(&format!(" ({tn})"));
        }
        transcript.push_str(": ");
        if let Some(ref t) = m.text {
            transcript.push_str(&truncate_excerpt(t, 1200));
        }
        if !m.tool_calls.is_empty() {
            let names: Vec<&str> = m.tool_calls.iter().map(|c| c.name.as_str()).collect();
            transcript.push_str(&format!(" [called tools: {}]", names.join(", ")));
        }
        transcript.push('\n');
        if transcript.len() > 24_000 {
            transcript.push_str("… [older lines omitted]\n");
            break;
        }
    }

    // Use fast_provider if configured, else primary, with deterministic fallback
    let summarizer_routing = routing.for_auxiliary(1, false);

    let summary_messages = vec![NativeMessage::user(format!(
        "Summarize the following earlier agent work into a concise engineering handoff \
         preserving: (1) key files discovered/modified, (2) decisions made, (3) test/command results, \
         and (4) open TODOs. Keep it under 400 words.\n\n{transcript}"
    ))];

    let summary_text = match call_llm_with_routing(
        client,
        &summarizer_routing,
        "You summarize coding-agent conversation history accurately and concisely.",
        &summary_messages,
        &[],
        None,
        cancel,
    )
    .await
    {
        Ok((resp, used_cfg)) => {
            checkpoint.total_input_tokens += resp.input_tokens;
            checkpoint.total_output_tokens += resp.output_tokens;
            if let Some(c) =
                estimate_cost_usd(&used_cfg.model, resp.input_tokens, resp.output_tokens)
            {
                checkpoint.estimated_cost_usd =
                    Some(checkpoint.estimated_cost_usd.unwrap_or(0.0) + c);
            }
            if resp.input_tokens > 0 || resp.output_tokens > 0 {
                let _ = update_tx
                    .send(NativeRuntimeUpdate::Event(EventPayload::UsageUpdated {
                        turn: checkpoint.turn,
                        input_tokens: checkpoint.total_input_tokens,
                        output_tokens: checkpoint.total_output_tokens,
                        total_tokens: checkpoint.total_input_tokens
                            + checkpoint.total_output_tokens,
                        estimated_cost_usd: checkpoint.estimated_cost_usd,
                    }))
                    .await;
            }
            resp.text
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| deterministic_compaction_summary(middle))
        }
        Err(_) => deterministic_compaction_summary(middle),
    };

    let mut new_messages = Vec::with_capacity(checkpoint.messages.len() - compacted_count + 1);
    new_messages.push(checkpoint.messages[0].clone());
    new_messages.push(NativeMessage::user(format!(
        "[Conversation history compacted — {compacted_count} earlier messages summarized]:\n{summary_text}"
    )));
    new_messages.extend_from_slice(&checkpoint.messages[cut_idx..]);
    checkpoint.messages = new_messages;

    let after_tokens = estimate_messages_tokens(&checkpoint.messages);
    let _ = update_tx
        .send(NativeRuntimeUpdate::Event(EventPayload::SystemNotice {
            level: NoticeLevel::Info,
            message: format!(
                "Compacted conversation context ({compacted_count} messages summarized; ~{before_tokens} -> ~{after_tokens} est. tokens)"
            ),
        }))
        .await;
    save_checkpoint(update_tx, checkpoint).await;
}

fn deterministic_compaction_summary(middle: &[NativeMessage]) -> String {
    let mut lines = Vec::new();
    for m in middle {
        if !m.tool_calls.is_empty() {
            let calls: Vec<String> = m
                .tool_calls
                .iter()
                .map(|c| {
                    let arg = c
                        .input
                        .get("path")
                        .or_else(|| c.input.get("command"))
                        .or_else(|| c.input.get("pattern"))
                        .or_else(|| c.input.get("query"))
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    if arg.is_empty() {
                        c.name.clone()
                    } else {
                        format!("{}({})", c.name, truncate_excerpt(arg, 80))
                    }
                })
                .collect();
            lines.push(format!("- Actions: {}", calls.join(", ")));
        } else if m.role == "assistant" {
            if let Some(ref t) = m.text {
                let first = t.lines().next().unwrap_or("").trim();
                if !first.is_empty() {
                    lines.push(format!("- Note: {}", truncate_excerpt(first, 180)));
                }
            }
        }
    }
    if lines.is_empty() {
        format!("Summarized {} earlier turns.", middle.len())
    } else {
        truncate_excerpt(&lines.join("\n"), 2400)
    }
}

struct PendingReadOnlyTool {
    tool_call_id: String,
    tool_name: String,
    command_summary: String,
    started_at: DateTime<Utc>,
}

/// Summarizes a read-only, diagnostic, or delegation tool invocation as a compact one-line
/// action description for the audit trail (e.g. `read_file alpha.txt`, `grep_search "auth"`).
fn summarize_tool_action(name: &str, input: &Value) -> String {
    fn str_field<'a>(input: &'a Value, key: &str) -> &'a str {
        input.get(key).and_then(Value::as_str).unwrap_or("").trim()
    }
    match name {
        "list_dir" => {
            let path = str_field(input, "path");
            if path.is_empty() || path == "." {
                "list_dir .".to_string()
            } else {
                format!("list_dir {}", path)
            }
        }
        "find_files" => {
            let pattern = str_field(input, "pattern");
            let path = str_field(input, "path");
            if path.is_empty() {
                format!("find_files {pattern}")
            } else {
                format!("find_files {pattern} (in {path})")
            }
        }
        "read_file" => format!("read_file {}", str_field(input, "path")),
        "grep_search" => {
            let query = str_field(input, "query");
            let path = str_field(input, "path");
            if path.is_empty() {
                format!("grep_search \"{query}\"")
            } else {
                format!("grep_search \"{query}\" (in {path})")
            }
        }
        "git_status" => "git_status".to_string(),
        "git_diff" => {
            let path = str_field(input, "path");
            if path.is_empty() {
                "git_diff".to_string()
            } else {
                format!("git_diff {path}")
            }
        }
        "get_diagnostics" => {
            let path = str_field(input, "path");
            let lang = str_field(input, "language");
            match (path.is_empty(), lang.is_empty()) {
                (true, true) => "get_diagnostics".to_string(),
                (false, true) => format!("get_diagnostics {path}"),
                (true, false) => format!("get_diagnostics ({lang})"),
                (false, false) => format!("get_diagnostics {path} ({lang})"),
            }
        }
        "spawn_subagent" => {
            let task = str_field(input, "task");
            if task.is_empty() {
                "spawn_subagent".to_string()
            } else {
                format!("spawn_subagent \"{}\"", truncate_excerpt(task, 160))
            }
        }
        "delegate_worker" => {
            let task = str_field(input, "task");
            let files: Vec<&str> = input
                .get("files")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .take(4)
                        .collect()
                })
                .unwrap_or_default();
            if task.is_empty() {
                "delegate_worker".to_string()
            } else if files.is_empty() {
                format!("delegate_worker \"{}\"", truncate_excerpt(task, 160))
            } else {
                format!(
                    "delegate_worker \"{}\" [{}]",
                    truncate_excerpt(task, 140),
                    files.join(", ")
                )
            }
        }
        _ => format!("{name} {}", truncate_excerpt(&input.to_string(), 256)),
    }
}

#[derive(Clone)]
struct SubagentUsage {
    input_tokens: u64,
    output_tokens: u64,
    estimated_cost_usd: Option<f64>,
}

struct SubagentRunContext<'a> {
    client: &'a reqwest::Client,
    parent_routing: &'a NativeRoutingConfig,
    workspace_dir: &'a Path,
    cancel: &'a CancellationToken,
    update_tx: &'a mpsc::Sender<NativeRuntimeUpdate>,
    turn: u32,
    parent_call_id: &'a str,
    remaining_cost_budget: Option<f64>,
}

/// Executes an isolated, read-only native sub-agent loop (depth-1, no writes/shell/recursion)
/// and returns its final report (or error) plus all accumulated token/cost telemetry so tokens
/// spent before a mid-run error or cancellation are never lost.
async fn run_read_only_subagent(
    ctx: &SubagentRunContext<'_>,
    input: &Value,
) -> (Result<String>, SubagentUsage) {
    let client = ctx.client;
    let parent_routing = ctx.parent_routing;
    let workspace_dir = ctx.workspace_dir;
    let cancel = ctx.cancel;
    let update_tx = ctx.update_tx;
    let turn = ctx.turn;
    let parent_call_id = ctx.parent_call_id;

    let empty_usage = || SubagentUsage {
        input_tokens: 0,
        output_tokens: 0,
        estimated_cost_usd: None,
    };

    let Some(task) = input
        .get("task")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return (
            Err(BurlError::InvalidRequest("spawn_subagent requires 'task'".into())),
            empty_usage(),
        );
    };
    let extra_ctx = input
        .get("context")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let max_turns = input
        .get("max_turns")
        .and_then(Value::as_u64)
        .map(|n| (n as u32).clamp(1, MAX_SUBAGENT_TURNS))
        .unwrap_or(DEFAULT_SUBAGENT_MAX_TURNS);

    let task_label = truncate_utf8(task, MAX_SUBAGENT_TASK_LABEL_BYTES, "…");
    let workspace_display = workspace_dir.display().to_string();
    let mut sub_tool_seq = 0u32;

    let sub_routing = parent_routing.for_auxiliary(parent_routing.max_retries, true);

    let sub_system = format!(
        "You are a focused read-only research sub-agent operating inside '{}'. \
         You only have read-only inspection tools (list_dir, find_files, read_file, grep_search, \
         git_status, git_diff). Gather exact facts, file paths, and line numbers, \
         then return a concise, structured answer for the parent coding agent.",
        workspace_dir.display()
    );

    let initial_prompt = match extra_ctx {
        Some(ctx) => format!("Task: {task}\n\nContext:\n{ctx}"),
        None => format!("Task: {task}"),
    };

    let mut messages = vec![NativeMessage::user(initial_prompt)];
    let ro_tools = read_only_tool_definitions();

    let mut total_in = 0u64;
    let mut total_out = 0u64;
    let mut total_cost = 0.0f64;
    let mut has_cost = false;
    let mut final_text = String::new();
    let mut turns_used = 0u32;
    let mut last_model = sub_routing.primary.model.clone();

    for _ in 0..max_turns {
        if cancel.is_cancelled() {
            return (
                Err(BurlError::Agent("Sub-agent cancelled".into())),
                SubagentUsage {
                    input_tokens: total_in,
                    output_tokens: total_out,
                    estimated_cost_usd: has_cost.then_some(total_cost),
                },
            );
        }
        if let Some(remaining) = ctx.remaining_cost_budget {
            if has_cost && total_cost >= remaining {
                let _ = update_tx
                    .send(NativeRuntimeUpdate::Event(EventPayload::SystemNotice {
                        level: NoticeLevel::Warn,
                        message: "Sub-agent stopped early: parent job cost budget reached."
                            .to_string(),
                    }))
                    .await;
                break;
            }
        }
        let (resp, used_cfg) = match call_llm_with_routing(
            client,
            &sub_routing,
            &sub_system,
            &messages,
            &ro_tools,
            None,
            cancel,
        )
        .await
        {
            Ok(v) => v,
            Err(e) => {
                return (
                    Err(e),
                    SubagentUsage {
                        input_tokens: total_in,
                        output_tokens: total_out,
                        estimated_cost_usd: has_cost.then_some(total_cost),
                    },
                );
            }
        };

        turns_used += 1;
        last_model = used_cfg.model.clone();
        total_in += resp.input_tokens;
        total_out += resp.output_tokens;
        if let Some(c) = estimate_cost_usd(&used_cfg.model, resp.input_tokens, resp.output_tokens) {
            total_cost += c;
            has_cost = true;
        }
        if let Some(thinking) = resp
            .thinking
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let _ = update_tx
                .send(NativeRuntimeUpdate::Event(EventPayload::Thinking {
                    text: format!("[Sub-agent] {thinking}"),
                }))
                .await;
        }
        if let Some(ref t) = resp.text {
            if !t.trim().is_empty() {
                final_text = t.clone();
            }
        }

        messages.push(NativeMessage::assistant(
            resp.text.clone(),
            resp.tool_calls.clone(),
        ));

        if resp.tool_calls.is_empty() {
            break;
        }

        // Execute sub-agent's read-only tools (rejecting any non-read-only name defensively).
        // Each tool call is surfaced in the job timeline and audit trail so the
        // sub-agent's work is visible to the parent agent and the user.
        let mut pending_meta: Vec<PendingReadOnlyTool> = Vec::with_capacity(resp.tool_calls.len());
        let mut join_set: JoinSet<(usize, String, bool)> = JoinSet::new();
        for (offset, tc) in resp.tool_calls.iter().enumerate() {
            let ws = workspace_dir.to_path_buf();
            let tc_clone = tc.clone();
            let tool_call_id = format!("sub-t{turn}-{parent_call_id}-{sub_tool_seq}");
            sub_tool_seq += 1;
            let task_label_owned = task_label.clone();
            let update_tx_clone = update_tx.clone();
            let ws_display = workspace_display.clone();
            let started_at = Utc::now();
            let action_summary = summarize_tool_action(&tc_clone.name, &tc_clone.input);
            let over_turn_limit = offset >= MAX_SUBAGENT_CALLS_PER_TURN;

            pending_meta.push(PendingReadOnlyTool {
                tool_call_id: tool_call_id.clone(),
                tool_name: tc_clone.name.clone(),
                command_summary: action_summary.clone(),
                started_at,
            });

            let truncated_input = truncate_json_for_event(&tc_clone.input, 4096);
            let _ = update_tx
                .send(NativeRuntimeUpdate::Event(EventPayload::ToolCallStarted {
                    call_id: Some(tool_call_id.clone()),
                    tool: tc_clone.name.clone(),
                    input: truncated_input,
                    subagent: Some(task_label_owned.clone()),
                }))
                .await;

            join_set.spawn(async move {
                if over_turn_limit {
                    let msg = format!(
                        "Error: exceeded max tool calls per sub-agent turn ({MAX_SUBAGENT_CALLS_PER_TURN})"
                    );
                    let finished_at = Utc::now();
                    let _ = update_tx_clone
                        .send(NativeRuntimeUpdate::Event(EventPayload::ToolCallFinished {
                            call_id: Some(tool_call_id.clone()),
                            tool: Some(tc_clone.name.clone()),
                            output: Some(msg.clone()),
                            is_error: true,
                            subagent: Some(task_label_owned.clone()),
                        }))
                        .await;
                    let _ = update_tx_clone
                        .send(NativeRuntimeUpdate::AuditCommand(AuditCommandCapture {
                            turn,
                            tool_call_id: tool_call_id.clone(),
                            tool_name: format!("subagent:{}", tc_clone.name),
                            command: action_summary,
                            working_dir: ws_display,
                            started_at,
                            finished_at,
                            duration_ms: (finished_at - started_at).num_milliseconds().max(0),
                            exit_code: Some(1),
                            output_excerpt: Some(msg.clone()),
                            approval_outcome: ApprovalOutcome::Auto,
                            policy_action: None,
                            policy_rule: None,
                        }))
                        .await;
                    return (offset, msg, true);
                }
                if !is_read_only_tool(tc_clone.name.as_str()) {
                    let msg = format!(
                        "Error: tool '{}' is not permitted in read-only sub-agent",
                        tc_clone.name
                    );
                    let finished_at = Utc::now();
                    let _ = update_tx_clone
                        .send(NativeRuntimeUpdate::Event(EventPayload::ToolCallFinished {
                            call_id: Some(tool_call_id.clone()),
                            tool: Some(tc_clone.name.clone()),
                            output: Some(msg.clone()),
                            is_error: true,
                            subagent: Some(task_label_owned.clone()),
                        }))
                        .await;
                    let _ = update_tx_clone
                        .send(NativeRuntimeUpdate::AuditCommand(AuditCommandCapture {
                            turn,
                            tool_call_id: tool_call_id.clone(),
                            tool_name: format!("subagent:{}", tc_clone.name),
                            command: action_summary,
                            working_dir: ws_display,
                            started_at,
                            finished_at,
                            duration_ms: (finished_at - started_at).num_milliseconds().max(0),
                            exit_code: Some(1),
                            output_excerpt: Some(msg.clone()),
                            approval_outcome: ApprovalOutcome::Auto,
                            policy_action: None,
                            policy_rule: None,
                        }))
                        .await;
                    return (offset, msg, true);
                }
                let (out, err) = execute_tool(&ws, &tc_clone.name, &tc_clone.input).await;
                let finished_at = Utc::now();
                // Send full output (already bounded by execute_tool's MAX_OUTPUT_BYTES) so the
                // server's redactor sees complete secrets/PEM blocks before any truncation.
                let _ = update_tx_clone
                    .send(NativeRuntimeUpdate::Event(EventPayload::ToolCallFinished {
                        call_id: Some(tool_call_id.clone()),
                        tool: Some(tc_clone.name.clone()),
                        output: Some(out.clone()),
                        is_error: err,
                        subagent: Some(task_label_owned.clone()),
                    }))
                    .await;
                // Avoid dumping raw source/config file contents into the immutable audit ledger & SIEM:
                // record a concise metadata summary for successful read-only inspections, while still
                // capturing error messages (which the server redacts before truncating).
                let audit_excerpt = if err {
                    Some(out.clone())
                } else {
                    Some(format!("[{}: {} bytes]", tc_clone.name, out.len()))
                };
                let _ = update_tx_clone
                    .send(NativeRuntimeUpdate::AuditCommand(AuditCommandCapture {
                        turn,
                        tool_call_id: tool_call_id.clone(),
                        tool_name: format!("subagent:{}", tc_clone.name),
                        command: action_summary,
                        working_dir: ws_display,
                        started_at,
                        finished_at,
                        duration_ms: (finished_at - started_at).num_milliseconds().max(0),
                        exit_code: Some(if err { 1 } else { 0 }),
                        output_excerpt: audit_excerpt,
                        approval_outcome: ApprovalOutcome::Auto,
                        policy_action: None,
                        policy_rule: None,
                    }))
                    .await;
                (offset, out, err)
            });
        }

        let mut results: Vec<Option<(String, bool)>> = vec![None; resp.tool_calls.len()];
        loop {
            tokio::select! {
                _ = cancel.cancelled() => {
                    join_set.abort_all();
                    let finished_at = Utc::now();
                    for (idx, meta) in pending_meta.iter().enumerate() {
                        if results[idx].is_none() {
                            let msg = "Sub-agent tool cancelled".to_string();
                            let _ = update_tx
                                .send(NativeRuntimeUpdate::Event(EventPayload::ToolCallFinished {
                                    call_id: Some(meta.tool_call_id.clone()),
                                    tool: Some(meta.tool_name.clone()),
                                    output: Some(msg.clone()),
                                    is_error: true,
                                    subagent: Some(task_label.clone()),
                                }))
                                .await;
                            let _ = update_tx
                                .send(NativeRuntimeUpdate::AuditCommand(AuditCommandCapture {
                                    turn,
                                    tool_call_id: meta.tool_call_id.clone(),
                                    tool_name: format!("subagent:{}", meta.tool_name),
                                    command: meta.command_summary.clone(),
                                    working_dir: workspace_display.clone(),
                                    started_at: meta.started_at,
                                    finished_at,
                                    duration_ms: (finished_at - meta.started_at).num_milliseconds().max(0),
                                    exit_code: Some(130),
                                    output_excerpt: Some(msg),
                                    approval_outcome: ApprovalOutcome::Auto,
                                    policy_action: None,
                                    policy_rule: None,
                                }))
                                .await;
                        }
                    }
                    return (
                        Err(BurlError::Agent("Sub-agent cancelled".into())),
                        SubagentUsage {
                            input_tokens: total_in,
                            output_tokens: total_out,
                            estimated_cost_usd: has_cost.then_some(total_cost),
                        },
                    );
                }
                joined = join_set.join_next() => {
                    match joined {
                        Some(Ok((offset, out, err))) => results[offset] = Some((out, err)),
                        Some(Err(_)) => {}
                        None => break,
                    }
                }
            }
        }

        // Emit synthetic finish/audit records for any sub-agent tool task that panicked.
        let finished_at = Utc::now();
        for (idx, meta) in pending_meta.iter().enumerate() {
            if results[idx].is_none() {
                let msg = "Sub-agent tool failed unexpectedly".to_string();
                let _ = update_tx
                    .send(NativeRuntimeUpdate::Event(EventPayload::ToolCallFinished {
                        call_id: Some(meta.tool_call_id.clone()),
                        tool: Some(meta.tool_name.clone()),
                        output: Some(msg.clone()),
                        is_error: true,
                        subagent: Some(task_label.clone()),
                    }))
                    .await;
                let _ = update_tx
                    .send(NativeRuntimeUpdate::AuditCommand(AuditCommandCapture {
                        turn,
                        tool_call_id: meta.tool_call_id.clone(),
                        tool_name: format!("subagent:{}", meta.tool_name),
                        command: meta.command_summary.clone(),
                        working_dir: workspace_display.clone(),
                        started_at: meta.started_at,
                        finished_at,
                        duration_ms: (finished_at - meta.started_at).num_milliseconds().max(0),
                        exit_code: Some(1),
                        output_excerpt: Some(msg),
                        approval_outcome: ApprovalOutcome::Auto,
                        policy_action: None,
                        policy_rule: None,
                    }))
                    .await;
            }
        }

        for (tc, res) in resp.tool_calls.into_iter().zip(results) {
            let (out, is_err) = res.unwrap_or_else(|| ("Sub-agent tool failed".to_string(), true));
            messages.push(NativeMessage::tool_result(tc.id, tc.name, out, is_err));
        }
    }

    let report = if final_text.trim().is_empty() {
        format!(
            "[Sub-agent ({last_model}, {turns_used} turn(s), {} tok)]: completed without final text.",
            total_in + total_out
        )
    } else {
        format!(
            "[Sub-agent ({last_model}, {turns_used} turn(s), {} tok)]:\n{final_text}",
            total_in + total_out
        )
    };

    (
        Ok(report),
        SubagentUsage {
            input_tokens: total_in,
            output_tokens: total_out,
            estimated_cost_usd: has_cost.then_some(total_cost),
        },
    )
}

fn parse_plan_entries(input: &Value) -> std::result::Result<Vec<PlanEntry>, String> {
    let raw_entries = input
        .get("entries")
        .and_then(Value::as_array)
        .ok_or_else(|| "Error: update_plan requires an 'entries' array".to_string())?;
    let mut entries = Vec::with_capacity(raw_entries.len());
    for item in raw_entries {
        let content = item
            .get("content")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "Error: each plan entry requires non-empty 'content'".to_string())?
            .to_string();
        let status = match item
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("pending")
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "in_progress" | "in-progress" | "active" => PlanEntryStatus::InProgress,
            "completed" | "done" => PlanEntryStatus::Completed,
            _ => PlanEntryStatus::Pending,
        };
        let priority = item
            .get("priority")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        entries.push(PlanEntry {
            content,
            status,
            priority,
        });
    }
    Ok(entries)
}

#[allow(clippy::too_many_arguments)]
async fn execute_gated_tool(
    workspace_dir: &Path,
    call: &NativeToolCall,
    turn: u32,
    control: &AgentControl,
    mcp_manager: &McpClientManager,
    extra_env: &std::collections::HashMap<String, String>,
    update_tx: &mpsc::Sender<NativeRuntimeUpdate>,
    subagent_label: Option<&str>,
) -> Result<(String, bool)> {
    let is_cmd_tool = call.name == "run_command" || call.name == "run_in_container";
    let is_fetch_tool = call.name == "web_fetch";
    let is_diag_tool = call.name == "get_diagnostics";
    let is_file_tool = is_file_mutating_tool(&call.name);
    let mcp_tool_def = mcp_manager.lookup(&call.name).cloned();
    let is_mcp_tool = mcp_tool_def.is_some();
    let subagent_opt = subagent_label.map(ToString::to_string);

    let policy_decision: Option<PolicyDecision> = if is_cmd_tool {
        let cmd_str = call
            .input
            .get("command")
            .and_then(Value::as_str)
            .unwrap_or("");
        Some(control.policy.evaluate_command(cmd_str))
    } else if is_fetch_tool {
        let url_str = call.input.get("url").and_then(Value::as_str).unwrap_or("");
        Some(
            control
                .policy
                .evaluate_command(&format!("web_fetch {url_str}")),
        )
    } else if let Some(ref mdef) = mcp_tool_def {
        let compact_args = serde_json::to_string(&call.input).unwrap_or_default();
        Some(control.policy.evaluate_command(&format!(
            "mcp:{}:{} {}",
            mdef.server_name, mdef.tool_name, compact_args
        )))
    } else if is_file_tool {
        let raw_path = call.input.get("path").and_then(Value::as_str).unwrap_or("");
        let canonical_rel = crate::tools::canonical_rel_path_for_policy(workspace_dir, raw_path);
        Some(control.policy.evaluate_path(&canonical_rel))
    } else {
        None
    };

    let policy_action = policy_decision.as_ref().map(|d| d.action);
    let policy_rule = policy_decision.as_ref().and_then(|d| d.rule_name.clone());
    let started_at = Utc::now();

    let file_before: Option<(String, Option<Vec<u8>>)> = if is_file_tool {
        call.input.get("path").and_then(Value::as_str).map(|rel| {
            let before_bytes = resolve_jailed_path(workspace_dir, rel)
                .ok()
                .and_then(|p| std::fs::read(p).ok());
            let canonical_rel = crate::tools::canonical_rel_path_for_policy(workspace_dir, rel);
            (canonical_rel, before_bytes)
        })
    } else {
        None
    };

    let (output, is_error, approval_outcome) = if policy_action == Some(PolicyAction::Deny) {
        let reason = policy_decision
            .as_ref()
            .map(|d| d.reason.as_str())
            .unwrap_or("Blocked by policy");
        let rule_label = policy_rule.as_deref().unwrap_or("policy");
        let msg = format!(
            "Tool call '{}' blocked by policy rule '{}': {}",
            call.name, rule_label, reason
        );
        let _ = update_tx
            .send(NativeRuntimeUpdate::Event(EventPayload::SystemNotice {
                level: NoticeLevel::Warn,
                message: msg.clone(),
            }))
            .await;
        let _ = update_tx
            .send(NativeRuntimeUpdate::Event(EventPayload::ToolCallStarted {
                call_id: Some(call.id.clone()),
                tool: call.name.clone(),
                input: call.input.clone(),
                subagent: subagent_opt.clone(),
            }))
            .await;
        (msg, true, ApprovalOutcome::PolicyDenied)
    } else {
        let needs_approval = (control.require_approval
            && (is_file_tool || is_cmd_tool || is_fetch_tool || is_mcp_tool))
            || policy_action == Some(PolicyAction::RequireApproval);

        if needs_approval {
            let title = if policy_action == Some(PolicyAction::RequireApproval) {
                format!(
                    "Policy `{}` requires approval for `{}`",
                    policy_rule.as_deref().unwrap_or("guardrail"),
                    call.name
                )
            } else if let Some(lbl) = subagent_label {
                format!("Approve `{}` ({lbl})", call.name)
            } else {
                format!("Approve `{}` tool call", call.name)
            };
            let decision = control
                .request_approval(
                    call.id.clone(),
                    call.name.clone(),
                    title,
                    call.input.clone(),
                )
                .await?;

            if !decision.approved {
                let note = decision
                    .note
                    .as_deref()
                    .filter(|n| !n.trim().is_empty())
                    .map(|n| format!(" Reason: {n}"))
                    .unwrap_or_default();
                let _ = update_tx
                    .send(NativeRuntimeUpdate::Event(EventPayload::ToolCallStarted {
                        call_id: Some(call.id.clone()),
                        tool: call.name.clone(),
                        input: call.input.clone(),
                        subagent: subagent_opt.clone(),
                    }))
                    .await;
                (
                    format!("Tool call '{}' was denied by user.{note}", call.name),
                    true,
                    ApprovalOutcome::Denied,
                )
            } else {
                let _ = update_tx
                    .send(NativeRuntimeUpdate::Event(EventPayload::ToolCallStarted {
                        call_id: Some(call.id.clone()),
                        tool: call.name.clone(),
                        input: call.input.clone(),
                        subagent: subagent_opt.clone(),
                    }))
                    .await;
                let (out, err) = tokio::select! {
                    _ = control.cancel.cancelled() => {
                        return Err(BurlError::Agent("Native agent cancelled".to_string()));
                    }
                    res = async {
                        if is_mcp_tool {
                            mcp_manager.call_tool(&call.name, &call.input).await
                        } else {
                            execute_tool_with_env(workspace_dir, &call.name, &call.input, extra_env).await
                        }
                    } => res,
                };
                (out, err, ApprovalOutcome::Approved)
            }
        } else {
            let _ = update_tx
                .send(NativeRuntimeUpdate::Event(EventPayload::ToolCallStarted {
                    call_id: Some(call.id.clone()),
                    tool: call.name.clone(),
                    input: call.input.clone(),
                    subagent: subagent_opt.clone(),
                }))
                .await;
            let (out, err) = tokio::select! {
                _ = control.cancel.cancelled() => {
                    return Err(BurlError::Agent("Native agent cancelled".to_string()));
                }
                res = async {
                    if is_mcp_tool {
                        mcp_manager.call_tool(&call.name, &call.input).await
                    } else {
                        execute_tool_with_env(workspace_dir, &call.name, &call.input, extra_env).await
                    }
                } => res,
            };
            (out, err, ApprovalOutcome::Auto)
        }
    };

    let finished_at = Utc::now();
    let duration_ms = (finished_at - started_at).num_milliseconds().max(0);

    let _ = update_tx
        .send(NativeRuntimeUpdate::Event(EventPayload::ToolCallFinished {
            call_id: Some(call.id.clone()),
            tool: Some(call.name.clone()),
            output: Some(output.clone()),
            is_error,
            subagent: subagent_opt,
        }))
        .await;

    let audit_tool_name = match subagent_label {
        Some(_) => format!("worker:{}", call.name),
        None => call.name.clone(),
    };
    let audit_source = match subagent_label {
        Some(_) => format!("worker:tool:{}", call.name),
        None => format!("tool:{}", call.name),
    };

    if is_cmd_tool || is_fetch_tool || is_mcp_tool || is_diag_tool {
        let cmd_str = if is_cmd_tool {
            call.input
                .get("command")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string()
        } else if is_fetch_tool {
            format!(
                "web_fetch {}",
                call.input.get("url").and_then(Value::as_str).unwrap_or("")
            )
        } else if is_diag_tool {
            summarize_tool_action("get_diagnostics", &call.input)
        } else if let Some(ref mdef) = mcp_tool_def {
            let compact_args = serde_json::to_string(&call.input).unwrap_or_default();
            format!(
                "mcp:{}:{} {}",
                mdef.server_name,
                mdef.tool_name,
                truncate_excerpt(&compact_args, 512)
            )
        } else {
            call.name.clone()
        };
        let exit_code = if matches!(
            approval_outcome,
            ApprovalOutcome::Denied | ApprovalOutcome::PolicyDenied
        ) {
            None
        } else if is_cmd_tool {
            parse_tool_exit_code(&output).or(Some(if is_error { 1 } else { 0 }))
        } else {
            Some(if is_error { 1 } else { 0 })
        };
        let _ = update_tx
            .send(NativeRuntimeUpdate::AuditCommand(AuditCommandCapture {
                turn,
                tool_call_id: call.id.clone(),
                tool_name: audit_tool_name,
                command: cmd_str,
                working_dir: workspace_dir.display().to_string(),
                started_at,
                finished_at,
                duration_ms,
                exit_code,
                output_excerpt: Some(truncate_excerpt(&output, 4096)),
                approval_outcome,
                policy_action,
                policy_rule: policy_rule.clone(),
            }))
            .await;
    } else if let Some((rel_path, before_bytes)) = file_before {
        let was_blocked = matches!(
            approval_outcome,
            ApprovalOutcome::Denied | ApprovalOutcome::PolicyDenied
        );
        if was_blocked || !is_error {
            let after_bytes = if was_blocked {
                before_bytes.clone()
            } else {
                resolve_jailed_path(workspace_dir, &rel_path)
                    .ok()
                    .and_then(|p| std::fs::read(p).ok())
            };
            let change_kind = match (&before_bytes, &after_bytes) {
                (None, Some(_)) => FileChangeKind::Created,
                (Some(_), None) => FileChangeKind::Deleted,
                _ => FileChangeKind::Modified,
            };
            let before_sha256 = before_bytes.as_deref().map(sha256_hex);
            let after_sha256 = after_bytes.as_deref().map(sha256_hex);
            let (added_lines, removed_lines, diff_patch) = if was_blocked {
                (0, 0, None)
            } else {
                compute_simple_file_diff(
                    &rel_path,
                    before_bytes.as_deref(),
                    after_bytes.as_deref(),
                )
            };
            let _ = update_tx
                .send(NativeRuntimeUpdate::AuditFileChange(
                    AuditFileChangeCapture {
                        turn,
                        tool_call_id: call.id.clone(),
                        source: audit_source,
                        change_kind,
                        path: rel_path,
                        before_sha256,
                        after_sha256,
                        added_lines,
                        removed_lines,
                        diff_patch,
                        approval_outcome,
                        policy_action,
                        policy_rule: policy_rule.clone(),
                        created_at: finished_at,
                    },
                ))
                .await;
        }
    }

    Ok((output, is_error))
}

struct WorkerSubagentContext<'a> {
    client: &'a reqwest::Client,
    parent_routing: &'a NativeRoutingConfig,
    workspace_dir: &'a Path,
    control: &'a mut AgentControl,
    mcp_manager: &'a McpClientManager,
    extra_env: &'a std::collections::HashMap<String, String>,
    container_exec_enabled: bool,
    slurm_tools_enabled: bool,
    project_instructions: Option<&'a (String, String)>,
    update_tx: &'a mpsc::Sender<NativeRuntimeUpdate>,
    checkpoint: &'a mut NativeCheckpoint,
    parent_call_id: &'a str,
    remaining_cost_budget: Option<f64>,
}

/// Executes a scoped read/write coding subtask on the Worker model (`parent_routing.for_worker()`),
/// preserving full workspace policy guardrails, HITL approval gates, live token rollup,
/// audit trails (for both read-only and mutating tools), and timeline visibility
/// (`subagent: Some("worker: <task>")`).
async fn run_worker_subagent(
    ctx: &mut WorkerSubagentContext<'_>,
    input: &Value,
) -> Result<String> {
    let task = input
        .get("task")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| BurlError::InvalidRequest("delegate_worker requires 'task'".into()))?;
    let extra_ctx = input
        .get("context")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let verify_cmd = input
        .get("verify_command")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let files: Vec<String> = input
        .get("files")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default();
    let max_turns = input
        .get("max_turns")
        .and_then(Value::as_u64)
        .map(|n| (n as u32).clamp(1, MAX_WORKER_TURNS))
        .unwrap_or(DEFAULT_WORKER_MAX_TURNS);

    let task_label = format!(
        "worker: {}",
        truncate_utf8(task, MAX_SUBAGENT_TASK_LABEL_BYTES, "…")
    );
    let worker_routing = ctx.parent_routing.for_worker();

    let mut worker_system = format!(
        "You are a focused coding Worker agent operating inside '{}' on behalf of the Orchestrator.\n\
         Execute the assigned subtask cleanly and minimally using your workspace tools \
         (list_dir, find_files, read_file, grep_search, git_status, git_diff, get_diagnostics, \
         write_file, edit_file, apply_patch, delete_file, run_command, web_fetch).\n\
         - Batch independent read-only calls in parallel and never re-read files already in context.\n\
         - Never repeat an identical failing edit or command; re-read the exact lines or change approach after 2 failures.\n\
         - Stay strictly within the requested scope, verify once with builds/tests, and return immediately with a concise summary of files modified, commands run, and any caveats.",
        ctx.workspace_dir.display()
    );
    if ctx.container_exec_enabled {
        worker_system.push_str(CONTAINER_EXEC_SYSTEM_HINT);
    }
    if ctx.slurm_tools_enabled {
        worker_system.push_str(SLURM_TOOLS_SYSTEM_HINT);
    }
    if let Some((source_file, body)) = ctx.project_instructions {
        worker_system.push_str(&format!(
            "\n\n## Project Instructions ({source_file})\n{body}"
        ));
    }
    if let Some(custom) = worker_routing
        .custom_system_prompt
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        worker_system.push_str(&format!("\n\n## Custom Instructions\n{custom}"));
    }

    let mut worker_tools = tool_definitions();
    worker_tools.retain(|t| {
        let name = t.get("name").and_then(Value::as_str);
        name != Some("spawn_subagent")
            && name != Some("spawn_job")
            && name != Some("update_plan")
            && (ctx.container_exec_enabled || name != Some("run_in_container"))
            && (ctx.slurm_tools_enabled
                || !matches!(
                    name,
                    Some("slurm_submit" | "slurm_status" | "slurm_logs" | "slurm_cancel")
                ))
    });
    worker_tools.extend(ctx.mcp_manager.tool_definitions());

    let mut prompt_parts = vec![format!("Task:\n{task}")];
    if !files.is_empty() {
        prompt_parts.push(format!(
            "Target files:\n{}",
            files
                .iter()
                .map(|f| format!("- {f}"))
                .collect::<Vec<_>>()
                .join("\n")
        ));
    }
    if let Some(c) = extra_ctx {
        prompt_parts.push(format!("Context from Orchestrator:\n{c}"));
    }
    if let Some(cmd) = verify_cmd {
        prompt_parts.push(format!(
            "Verification command to run before finishing:\n`{cmd}`"
        ));
    }

    let mut messages = vec![NativeMessage::user(prompt_parts.join("\n\n"))];
    let mut total_in = 0u64;
    let mut total_out = 0u64;
    let mut total_cost = 0.0f64;
    let mut has_cost = false;
    let mut final_text = String::new();
    let mut turns_used = 0u32;
    let mut last_model = worker_routing.primary.model.clone();
    let mut worker_tool_seq = 0u32;

    for _ in 0..max_turns {
        ctx.control.wait_if_paused().await?;
        if ctx.control.cancel.is_cancelled() {
            return Err(BurlError::Agent("Worker cancelled".into()));
        }
        if let Some(remaining) = ctx.remaining_cost_budget {
            if has_cost && total_cost >= remaining {
                let _ = ctx
                    .update_tx
                    .send(NativeRuntimeUpdate::Event(EventPayload::SystemNotice {
                        level: NoticeLevel::Warn,
                        message: "Worker stopped early: parent job cost budget reached."
                            .to_string(),
                    }))
                    .await;
                break;
            }
        }

        let (resp, used_cfg) = call_llm_with_routing(
            ctx.client,
            &worker_routing,
            &worker_system,
            &messages,
            &worker_tools,
            None,
            &ctx.control.cancel,
        )
        .await?;

        turns_used += 1;
        last_model = used_cfg.model.clone();
        total_in += resp.input_tokens;
        total_out += resp.output_tokens;
        ctx.checkpoint.total_input_tokens += resp.input_tokens;
        ctx.checkpoint.total_output_tokens += resp.output_tokens;
        if let Some(c) = estimate_cost_usd(&used_cfg.model, resp.input_tokens, resp.output_tokens) {
            total_cost += c;
            has_cost = true;
            ctx.checkpoint.estimated_cost_usd =
                Some(ctx.checkpoint.estimated_cost_usd.unwrap_or(0.0) + c);
        }
        let _ = ctx
            .update_tx
            .send(NativeRuntimeUpdate::Event(EventPayload::UsageUpdated {
                turn: ctx.checkpoint.turn,
                input_tokens: ctx.checkpoint.total_input_tokens,
                output_tokens: ctx.checkpoint.total_output_tokens,
                total_tokens: ctx.checkpoint.total_input_tokens
                    + ctx.checkpoint.total_output_tokens,
                estimated_cost_usd: ctx.checkpoint.estimated_cost_usd,
            }))
            .await;
        if let Some(thinking) = resp
            .thinking
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let _ = ctx
                .update_tx
                .send(NativeRuntimeUpdate::Event(EventPayload::Thinking {
                    text: format!("[Worker] {thinking}"),
                }))
                .await;
        }
        if let Some(ref t) = resp.text {
            if !t.trim().is_empty() {
                final_text = t.clone();
            }
        }

        messages.push(NativeMessage::assistant(
            resp.text.clone(),
            resp.tool_calls.clone(),
        ));

        if resp.tool_calls.is_empty() {
            break;
        }

        let parent_turn = ctx.checkpoint.turn;
        let workspace_display = ctx.workspace_dir.display().to_string();
        let mut idx = 0usize;
        let total_calls = resp.tool_calls.len();
        while idx < total_calls {
            ctx.control.wait_if_paused().await?;
            if ctx.control.cancel.is_cancelled() {
                return Err(BurlError::Agent("Worker cancelled".into()));
            }

            if is_read_only_tool(&resp.tool_calls[idx].name) {
                let batch_start = idx;
                while idx < total_calls && is_read_only_tool(&resp.tool_calls[idx].name) {
                    idx += 1;
                }
                let batch = &resp.tool_calls[batch_start..idx];
                let mut pending_meta: Vec<PendingReadOnlyTool> = Vec::with_capacity(batch.len());
                let mut join_set: JoinSet<(usize, String, bool)> = JoinSet::new();

                for (offset, tc) in batch.iter().enumerate() {
                    let ws = ctx.workspace_dir.to_path_buf();
                    let ws_display = workspace_display.clone();
                    let tc_clone = tc.clone();
                    let tool_call_id = format!(
                        "wrk-t{}-{}-{}",
                        parent_turn, ctx.parent_call_id, worker_tool_seq
                    );
                    worker_tool_seq += 1;
                    let started_at = Utc::now();
                    let action_summary = summarize_tool_action(&tc_clone.name, &tc_clone.input);
                    pending_meta.push(PendingReadOnlyTool {
                        tool_call_id: tool_call_id.clone(),
                        tool_name: tc_clone.name.clone(),
                        command_summary: action_summary.clone(),
                        started_at,
                    });
                    let label_owned = task_label.clone();
                    let update_tx_clone = ctx.update_tx.clone();
                    let _ = ctx
                        .update_tx
                        .send(NativeRuntimeUpdate::Event(EventPayload::ToolCallStarted {
                            call_id: Some(tool_call_id.clone()),
                            tool: tc_clone.name.clone(),
                            input: truncate_json_for_event(&tc_clone.input, 4096),
                            subagent: Some(label_owned.clone()),
                        }))
                        .await;
                    join_set.spawn(async move {
                        let (out, err) = execute_tool(&ws, &tc_clone.name, &tc_clone.input).await;
                        let finished_at = Utc::now();
                        let _ = update_tx_clone
                            .send(NativeRuntimeUpdate::Event(EventPayload::ToolCallFinished {
                                call_id: Some(tool_call_id.clone()),
                                tool: Some(tc_clone.name.clone()),
                                output: Some(out.clone()),
                                is_error: err,
                                subagent: Some(label_owned),
                            }))
                            .await;
                        let audit_excerpt = if err {
                            Some(out.clone())
                        } else {
                            Some(format!("[{}: {} bytes]", tc_clone.name, out.len()))
                        };
                        let _ = update_tx_clone
                            .send(NativeRuntimeUpdate::AuditCommand(AuditCommandCapture {
                                turn: parent_turn,
                                tool_call_id,
                                tool_name: format!("worker:{}", tc_clone.name),
                                command: action_summary,
                                working_dir: ws_display,
                                started_at,
                                finished_at,
                                duration_ms: (finished_at - started_at).num_milliseconds().max(0),
                                exit_code: Some(if err { 1 } else { 0 }),
                                output_excerpt: audit_excerpt,
                                approval_outcome: ApprovalOutcome::Auto,
                                policy_action: None,
                                policy_rule: None,
                            }))
                            .await;
                        (offset, out, err)
                    });
                }

                let mut results: Vec<Option<(String, bool)>> = vec![None; batch.len()];
                loop {
                    tokio::select! {
                        _ = ctx.control.cancel.cancelled() => {
                            join_set.abort_all();
                            let finished_at = Utc::now();
                            for (pos, meta) in pending_meta.iter().enumerate() {
                                if results[pos].is_none() {
                                    let msg = "Worker tool cancelled".to_string();
                                    let _ = ctx
                                        .update_tx
                                        .send(NativeRuntimeUpdate::Event(EventPayload::ToolCallFinished {
                                            call_id: Some(meta.tool_call_id.clone()),
                                            tool: Some(meta.tool_name.clone()),
                                            output: Some(msg.clone()),
                                            is_error: true,
                                            subagent: Some(task_label.clone()),
                                        }))
                                        .await;
                                    let _ = ctx
                                        .update_tx
                                        .send(NativeRuntimeUpdate::AuditCommand(AuditCommandCapture {
                                            turn: parent_turn,
                                            tool_call_id: meta.tool_call_id.clone(),
                                            tool_name: format!("worker:{}", meta.tool_name),
                                            command: meta.command_summary.clone(),
                                            working_dir: workspace_display.clone(),
                                            started_at: meta.started_at,
                                            finished_at,
                                            duration_ms: (finished_at - meta.started_at).num_milliseconds().max(0),
                                            exit_code: Some(130),
                                            output_excerpt: Some(msg),
                                            approval_outcome: ApprovalOutcome::Auto,
                                            policy_action: None,
                                            policy_rule: None,
                                        }))
                                        .await;
                                }
                            }
                            return Err(BurlError::Agent("Worker cancelled".into()));
                        }
                        joined = join_set.join_next() => {
                            match joined {
                                Some(Ok((offset, out, err))) => results[offset] = Some((out, err)),
                                Some(Err(_)) => {}
                                None => break,
                            }
                        }
                    }
                }
                let finished_at = Utc::now();
                for (pos, meta) in pending_meta.iter().enumerate() {
                    if results[pos].is_none() {
                        let msg = "Tool task terminated unexpectedly".to_string();
                        let _ = ctx
                            .update_tx
                            .send(NativeRuntimeUpdate::Event(EventPayload::ToolCallFinished {
                                call_id: Some(meta.tool_call_id.clone()),
                                tool: Some(meta.tool_name.clone()),
                                output: Some(msg.clone()),
                                is_error: true,
                                subagent: Some(task_label.clone()),
                            }))
                            .await;
                        let _ = ctx
                            .update_tx
                            .send(NativeRuntimeUpdate::AuditCommand(AuditCommandCapture {
                                turn: parent_turn,
                                tool_call_id: meta.tool_call_id.clone(),
                                tool_name: format!("worker:{}", meta.tool_name),
                                command: meta.command_summary.clone(),
                                working_dir: workspace_display.clone(),
                                started_at: meta.started_at,
                                finished_at,
                                duration_ms: (finished_at - meta.started_at).num_milliseconds().max(0),
                                exit_code: Some(1),
                                output_excerpt: Some(msg),
                                approval_outcome: ApprovalOutcome::Auto,
                                policy_action: None,
                                policy_rule: None,
                            }))
                            .await;
                    }
                }
                for (tc, res) in batch.iter().zip(results) {
                    let (out, err) =
                        res.unwrap_or_else(|| ("Tool task terminated unexpectedly".into(), true));
                    messages.push(NativeMessage::tool_result(
                        tc.id.clone(),
                        tc.name.clone(),
                        out,
                        err,
                    ));
                }
                continue;
            }

            let mut tc = resp.tool_calls[idx].clone();
            idx += 1;
            let orig_id = tc.id.clone();
            tc.id = format!(
                "wrk-t{}-{}-{}",
                parent_turn, ctx.parent_call_id, worker_tool_seq
            );
            worker_tool_seq += 1;

            if tc.name == "delegate_worker" || tc.name == "update_plan" {
                messages.push(NativeMessage::tool_result(
                    orig_id,
                    tc.name,
                    "Error: tool is reserved for the Orchestrator".into(),
                    true,
                ));
                continue;
            }

            let (out, err) = execute_gated_tool(
                ctx.workspace_dir,
                &tc,
                parent_turn,
                ctx.control,
                ctx.mcp_manager,
                ctx.extra_env,
                ctx.update_tx,
                Some(&task_label),
            )
            .await?;

            messages.push(NativeMessage::tool_result(orig_id, tc.name, out, err));
        }
    }

    // Append concise workspace change overview so the Orchestrator immediately sees touched files
    let (git_status_out, git_status_err) =
        execute_tool(ctx.workspace_dir, "git_status", &json!({})).await;
    let status_section = if !git_status_err && !git_status_out.trim().is_empty() {
        format!(
            "\n\nWorkspace git status:\n{}",
            truncate_excerpt(git_status_out.trim(), 2048)
        )
    } else {
        String::new()
    };

    let body = if final_text.trim().is_empty() {
        "completed without final text.".to_string()
    } else {
        final_text
    };
    let report = format!(
        "[Worker ({last_model}, {turns_used} turn(s), {} tok)]:\n{body}{status_section}",
        total_in + total_out
    );

    Ok(report)
}

struct LlmTurnResponse {
    thinking: Option<String>,
    text: Option<String>,
    tool_calls: Vec<NativeToolCall>,
    input_tokens: u64,
    output_tokens: u64,
    streamed_text_deltas: bool,
    emitted_thinking: bool,
}

enum LlmCallError {
    Retryable {
        retry_after_secs: Option<u64>,
        message: String,
    },
    NonRetryable(String),
}

impl LlmCallError {
    fn message(&self) -> &str {
        match self {
            LlmCallError::Retryable { message, .. } => message,
            LlmCallError::NonRetryable(m) => m,
        }
    }
}

fn is_retryable_status(status: reqwest::StatusCode) -> bool {
    matches!(status.as_u16(), 408 | 429 | 500 | 502 | 503 | 504 | 529)
}

fn parse_retry_after_secs(headers: &reqwest::header::HeaderMap) -> Option<u64> {
    headers
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
        .map(|s| s.min(MAX_RETRY_DELAY_SECS))
}

/// Invokes the LLM across `[primary, ...fallbacks]` with exponential-backoff retries
/// on transient `429` / `5xx` / network errors and live SSE delta emission.
async fn call_llm_with_routing<'a>(
    client: &reqwest::Client,
    routing: &'a NativeRoutingConfig,
    system_prompt: &str,
    messages: &[NativeMessage],
    tools: &[Value],
    stream_ctx: Option<(&mpsc::Sender<NativeRuntimeUpdate>, &str)>,
    cancel: &CancellationToken,
) -> Result<(LlmTurnResponse, &'a NativeProviderConfig)> {
    let notice_tx = stream_ctx.map(|(tx, _)| tx);
    let mut candidates: Vec<&NativeProviderConfig> =
        Vec::with_capacity(1 + routing.fallbacks.len());
    candidates.push(&routing.primary);
    for fb in &routing.fallbacks {
        candidates.push(fb);
    }

    let mut last_err = String::from("No LLM providers configured");

    for (cand_idx, cfg) in candidates.iter().enumerate() {
        let max_attempts = routing.max_retries.saturating_add(1);
        for attempt in 0..max_attempts {
            if cancel.is_cancelled() {
                return Err(BurlError::Agent("Native agent cancelled".into()));
            }
            let msg_id = stream_ctx.map(|(_, prefix)| {
                if cand_idx == 0 && attempt == 0 {
                    prefix.to_string()
                } else {
                    format!("{prefix}-c{cand_idx}-a{attempt}")
                }
            });
            let delta_target = stream_ctx.map(|(tx, _)| (tx, msg_id.as_deref().unwrap_or("")));

            let thinking_budget = routing.thinking_token_budget.filter(|&b| b > 0);
            let call_fut = async {
                match cfg.provider {
                    LlmProvider::Anthropic => {
                        call_anthropic(
                            client,
                            cfg,
                            system_prompt,
                            messages,
                            tools,
                            thinking_budget,
                            delta_target,
                        )
                        .await
                    }
                    LlmProvider::AwsBedrock => {
                        call_bedrock_converse(
                            client,
                            cfg,
                            system_prompt,
                            messages,
                            tools,
                            thinking_budget,
                            delta_target,
                        )
                        .await
                    }
                    LlmProvider::OpenAiCompatible
                    | LlmProvider::Bifrost
                    | LlmProvider::Litellm
                    | LlmProvider::AzureFoundry
                    | LlmProvider::VertexAi => {
                        call_openai(
                            client,
                            cfg,
                            system_prompt,
                            messages,
                            tools,
                            thinking_budget,
                            delta_target,
                        )
                        .await
                    }
                }
            };

            let outcome = tokio::select! {
                _ = cancel.cancelled() => {
                    return Err(BurlError::Agent("Native agent cancelled".into()));
                }
                res = call_fut => res,
            };

            match outcome {
                Ok(resp) => return Ok((resp, *cfg)),
                Err(err) => {
                    last_err = err.message().to_string();
                    match err {
                        LlmCallError::Retryable {
                            retry_after_secs,
                            ref message,
                        } if attempt + 1 < max_attempts => {
                            let backoff_ms =
                                retry_after_secs.map(|s| s * 1000).unwrap_or_else(|| {
                                    routing
                                        .base_backoff_ms
                                        .saturating_mul(1u64 << attempt.min(5))
                                        .min(MAX_RETRY_DELAY_SECS * 1000)
                                });
                            if let Some(tx) = notice_tx {
                                let _ = tx
                                    .send(NativeRuntimeUpdate::Event(EventPayload::SystemNotice {
                                        level: NoticeLevel::Warn,
                                        message: format!(
                                            "Transient LLM error on '{}' ({}); retrying in {:.1}s ({}/{})",
                                            cfg.model,
                                            message,
                                            backoff_ms as f64 / 1000.0,
                                            attempt + 1,
                                            routing.max_retries
                                        ),
                                    }))
                                    .await;
                            }
                            tokio::select! {
                                _ = cancel.cancelled() => {
                                    return Err(BurlError::Agent("Native agent cancelled".into()));
                                }
                                _ = tokio::time::sleep(Duration::from_millis(backoff_ms)) => {}
                            }
                        }
                        _ => {
                            // Break retry loop for this provider and try next fallback if available
                            if let Some(next_cfg) = candidates.get(cand_idx + 1) {
                                if let Some(tx) = notice_tx {
                                    let _ = tx
                                        .send(NativeRuntimeUpdate::Event(
                                            EventPayload::SystemNotice {
                                                level: NoticeLevel::Warn,
                                                message: format!(
                                                    "Provider '{}' failed ({}); falling back to '{}'",
                                                    cfg.model, last_err, next_cfg.model
                                                ),
                                            },
                                        ))
                                        .await;
                                }
                            }
                            break;
                        }
                    }
                }
            }
        }
    }

    Err(BurlError::Agent(last_err))
}

async fn call_anthropic(
    client: &reqwest::Client,
    config: &NativeProviderConfig,
    system_prompt: &str,
    messages: &[NativeMessage],
    tools: &[Value],
    thinking_token_budget: Option<u32>,
    delta_ctx: Option<(&mpsc::Sender<NativeRuntimeUpdate>, &str)>,
) -> std::result::Result<LlmTurnResponse, LlmCallError> {
    let mut anthropic_messages: Vec<Value> = Vec::new();
    let mut pending_tool_results: Vec<Value> = Vec::new();

    for msg in messages {
        if msg.role == "tool" {
            pending_tool_results.push(json!({
                "type": "tool_result",
                "tool_use_id": msg.tool_call_id.clone().unwrap_or_default(),
                "content": msg.text.clone().unwrap_or_default(),
                "is_error": msg.is_error,
            }));
            continue;
        }

        if !pending_tool_results.is_empty() {
            anthropic_messages.push(json!({
                "role": "user",
                "content": std::mem::take(&mut pending_tool_results),
            }));
        }

        if msg.role == "assistant" {
            let mut blocks = Vec::new();
            if let Some(t) = msg.text.as_deref().filter(|s| !s.is_empty()) {
                blocks.push(json!({ "type": "text", "text": t }));
            }
            for tc in &msg.tool_calls {
                blocks.push(json!({
                    "type": "tool_use",
                    "id": tc.id,
                    "name": tc.name,
                    "input": tc.input,
                }));
            }
            anthropic_messages.push(json!({ "role": "assistant", "content": blocks }));
        } else {
            anthropic_messages.push(json!({
                "role": "user",
                "content": msg.text.clone().unwrap_or_default(),
            }));
        }
    }

    if !pending_tool_results.is_empty() {
        anthropic_messages.push(json!({
            "role": "user",
            "content": pending_tool_results,
        }));
    }

    let url = format!("{}/v1/messages", config.base_url.trim_end_matches('/'));
    let want_stream = delta_ctx.is_some();
    let max_tokens = match thinking_token_budget.filter(|&b| b > 0) {
        Some(budget) => 4096_u32.max(budget.saturating_add(4096)),
        None => 4096,
    };
    let mut body = json!({
        "model": config.model,
        "max_tokens": max_tokens,
        "system": system_prompt,
        "messages": anthropic_messages,
        "stream": want_stream,
    });
    if let Some(budget) = thinking_token_budget.filter(|&b| b > 0) {
        body["thinking"] = json!({
            "type": "enabled",
            "budget_tokens": budget,
        });
    }
    if !tools.is_empty() {
        body["tools"] = Value::Array(tools.to_vec());
    }

    debug!(url = %url, model = %config.model, stream = want_stream, "calling Anthropic Messages API");

    let req = client
        .post(&url)
        .header("x-api-key", &config.api_key)
        .header("anthropic-version", "2023-06-01")
        .json(&body);
    let (resp, is_sse) = send_llm_request(req, "Anthropic", "Anthropic API error").await?;
    if want_stream && is_sse {
        return parse_anthropic_sse_stream(resp, delta_ctx).await;
    }

    let payload: Value = resp
        .json()
        .await
        .map_err(|e| LlmCallError::NonRetryable(format!("Anthropic response parse failed: {e}")))?;
    parse_anthropic_json_response(&payload)
}

async fn send_llm_request(
    req: reqwest::RequestBuilder,
    label: &str,
    fallback_err: &str,
) -> std::result::Result<(reqwest::Response, bool), LlmCallError> {
    let resp = req.send().await.map_err(|e| LlmCallError::Retryable {
        retry_after_secs: None,
        message: format!("{label} request failed: {e}"),
    })?;

    let status = resp.status();
    let retry_after = parse_retry_after_secs(resp.headers());
    let is_sse = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.to_ascii_lowercase().contains("text/event-stream"));

    if !status.is_success() {
        let raw_err = resp.text().await.unwrap_or_default();
        let err_msg = serde_json::from_str::<Value>(&raw_err)
            .ok()
            .and_then(|v| {
                v.pointer("/error/message")
                    .and_then(Value::as_str)
                    .map(ToString::to_string)
            })
            .unwrap_or_else(|| {
                if raw_err.trim().is_empty() {
                    fallback_err.to_string()
                } else {
                    truncate_excerpt(&raw_err, 300)
                }
            });
        let msg = format!("{label} ({status}): {err_msg}");
        return if is_retryable_status(status) {
            Err(LlmCallError::Retryable {
                retry_after_secs: retry_after,
                message: msg,
            })
        } else {
            Err(LlmCallError::NonRetryable(msg))
        };
    }

    Ok((resp, is_sse))
}

fn finalize_tool_builders(
    tool_builders: BTreeMap<usize, (String, String, String)>,
) -> Vec<NativeToolCall> {
    tool_builders
        .into_values()
        .filter(|(_, name, _)| !name.is_empty())
        .map(|(id, name, raw_json)| {
            let trimmed = raw_json.trim();
            let input = if trimmed.is_empty() {
                json!({})
            } else {
                serde_json::from_str(trimmed).unwrap_or_else(|_| json!({ "raw": trimmed }))
            };
            NativeToolCall { id, name, input }
        })
        .collect()
}

fn parse_sse_data_line(line: &str) -> Option<Value> {
    let data = line.strip_prefix("data:")?.trim();
    if data.is_empty() || data == "[DONE]" {
        return None;
    }
    serde_json::from_str::<Value>(data).ok()
}

async fn consume_sse_json<F, Fut>(
    mut resp: reqwest::Response,
    label: &str,
    mut on_event: F,
) -> std::result::Result<(), LlmCallError>
where
    F: FnMut(Value) -> Fut,
    Fut: std::future::Future<Output = std::result::Result<(), LlmCallError>>,
{
    let mut line_buf = String::new();
    let mut byte_remainder: Vec<u8> = Vec::new();

    while let Some(chunk) = resp.chunk().await.map_err(|e| LlmCallError::Retryable {
        retry_after_secs: None,
        message: format!("{label} stream read error: {e}"),
    })? {
        byte_remainder.extend_from_slice(&chunk);
        let valid_up_to = match std::str::from_utf8(&byte_remainder) {
            Ok(s) => s.len(),
            Err(e) => e.valid_up_to(),
        };
        if valid_up_to > 0 {
            let valid_str = std::str::from_utf8(&byte_remainder[..valid_up_to]).unwrap_or("");
            line_buf.push_str(valid_str);
            byte_remainder.drain(..valid_up_to);
        }

        while let Some(nl) = line_buf.find('\n') {
            let line = line_buf[..nl].trim_end_matches('\r').to_string();
            line_buf.drain(..=nl);
            if let Some(ev) = parse_sse_data_line(&line) {
                on_event(ev).await?;
            }
        }
    }

    if !byte_remainder.is_empty() {
        line_buf.push_str(&String::from_utf8_lossy(&byte_remainder));
    }
    let trailing = line_buf.trim_end_matches('\r');
    if let Some(ev) = parse_sse_data_line(trailing) {
        on_event(ev).await?;
    }
    Ok(())
}

async fn parse_anthropic_sse_stream(
    resp: reqwest::Response,
    delta_ctx: Option<(&mpsc::Sender<NativeRuntimeUpdate>, &str)>,
) -> std::result::Result<LlmTurnResponse, LlmCallError> {
    let mut thinking_buf = String::new();
    let mut text_buf = String::new();
    let mut streamed_text_deltas = false;
    let mut tool_builders: BTreeMap<usize, (String, String, String)> = BTreeMap::new();
    let mut input_tokens = 0u64;
    let mut output_tokens = 0u64;

    consume_sse_json(resp, "Anthropic", |ev| {
        let mut delta_to_emit: Option<String> = None;
        let mut err_to_return: Option<LlmCallError> = None;

        match ev.get("type").and_then(Value::as_str) {
            Some("message_start") => {
                if let Some(usage) = ev.pointer("/message/usage") {
                    let total_in = extract_anthropic_input_tokens(usage);
                    if total_in > 0 {
                        input_tokens = input_tokens.max(total_in);
                    }
                    if let Some(u) = usage.get("output_tokens").and_then(json_u64) {
                        output_tokens = output_tokens.max(u);
                    }
                }
            }
            Some("message_delta") => {
                if let Some(usage) = ev.get("usage") {
                    if let Some(u) = usage.get("output_tokens").and_then(json_u64) {
                        output_tokens = output_tokens.max(u);
                    }
                    let total_in = extract_anthropic_input_tokens(usage);
                    if total_in > 0 {
                        input_tokens = input_tokens.max(total_in);
                    }
                }
            }
            Some("content_block_start") => {
                let index = ev.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                if let Some(cb) = ev.get("content_block") {
                    match cb.get("type").and_then(Value::as_str) {
                        Some("tool_use") => {
                            let id = cb
                                .get("id")
                                .and_then(Value::as_str)
                                .unwrap_or("call")
                                .to_string();
                            let name = cb
                                .get("name")
                                .and_then(Value::as_str)
                                .unwrap_or("tool")
                                .to_string();
                            let initial = cb
                                .get("input")
                                .filter(|v| v.as_object().is_some_and(|o| !o.is_empty()))
                                .map(|v| v.to_string())
                                .unwrap_or_default();
                            tool_builders.insert(index, (id, name, initial));
                        }
                        Some("text") => {
                            if let Some(t) = cb
                                .get("text")
                                .and_then(Value::as_str)
                                .filter(|s| !s.is_empty())
                            {
                                text_buf.push_str(t);
                                delta_to_emit = Some(t.to_string());
                            }
                        }
                        Some("thinking") => {
                            if let Some(t) = cb.get("thinking").and_then(Value::as_str) {
                                thinking_buf.push_str(t);
                            }
                        }
                        _ => {}
                    }
                }
            }
            Some("content_block_delta") => {
                let index = ev.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                if let Some(delta) = ev.get("delta") {
                    match delta.get("type").and_then(Value::as_str) {
                        Some("text_delta") => {
                            if let Some(t) = delta
                                .get("text")
                                .and_then(Value::as_str)
                                .filter(|s| !s.is_empty())
                            {
                                text_buf.push_str(t);
                                delta_to_emit = Some(t.to_string());
                            }
                        }
                        Some("thinking_delta") => {
                            if let Some(t) = delta.get("thinking").and_then(Value::as_str) {
                                thinking_buf.push_str(t);
                            }
                        }
                        Some("input_json_delta") => {
                            if let Some(part) = delta.get("partial_json").and_then(Value::as_str) {
                                if let Some(entry) = tool_builders.get_mut(&index) {
                                    entry.2.push_str(part);
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            Some("error") => {
                let msg = ev
                    .pointer("/error/message")
                    .and_then(Value::as_str)
                    .unwrap_or("Anthropic stream error")
                    .to_string();
                err_to_return = Some(LlmCallError::Retryable {
                    retry_after_secs: None,
                    message: msg,
                });
            }
            _ => {}
        }

        if delta_to_emit.is_some() && delta_ctx.is_some() {
            streamed_text_deltas = true;
        }
        async move {
            if let Some(err) = err_to_return {
                return Err(err);
            }
            if let (Some(piece), Some((tx, msg_id))) = (delta_to_emit, delta_ctx) {
                let _ = tx
                    .send(NativeRuntimeUpdate::Event(EventPayload::AgentMessageDelta {
                        message_id: Some(msg_id.to_string()),
                        role: "assistant".to_string(),
                        delta: piece,
                    }))
                    .await;
            }
            Ok(())
        }
    })
    .await?;

    Ok(LlmTurnResponse {
        thinking: (!thinking_buf.is_empty()).then_some(thinking_buf),
        text: (!text_buf.is_empty()).then_some(text_buf),
        tool_calls: finalize_tool_builders(tool_builders),
        input_tokens,
        output_tokens,
        streamed_text_deltas,
        emitted_thinking: false,
    })
}

fn parse_anthropic_json_response(
    payload: &Value,
) -> std::result::Result<LlmTurnResponse, LlmCallError> {
    let mut thinking_parts = Vec::new();
    let mut text_parts = Vec::new();
    let mut tool_calls = Vec::new();

    if let Some(content) = payload.get("content").and_then(Value::as_array) {
        for block in content {
            match block.get("type").and_then(Value::as_str) {
                Some("thinking") => {
                    if let Some(t) = block.get("thinking").and_then(Value::as_str) {
                        thinking_parts.push(t.to_string());
                    }
                }
                Some("text") => {
                    if let Some(t) = block.get("text").and_then(Value::as_str) {
                        text_parts.push(t.to_string());
                    }
                }
                Some("tool_use") => {
                    let id = block
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or("call")
                        .to_string();
                    let name = block
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("tool")
                        .to_string();
                    let input = block.get("input").cloned().unwrap_or_else(|| json!({}));
                    tool_calls.push(NativeToolCall { id, name, input });
                }
                _ => {}
            }
        }
    }

    let input_tokens = payload
        .get("usage")
        .map(extract_anthropic_input_tokens)
        .unwrap_or(0);
    let output_tokens = payload
        .pointer("/usage/output_tokens")
        .and_then(json_u64)
        .unwrap_or(0);

    Ok(LlmTurnResponse {
        thinking: (!thinking_parts.is_empty()).then(|| thinking_parts.join("\n")),
        text: (!text_parts.is_empty()).then(|| text_parts.join("\n")),
        tool_calls,
        input_tokens,
        output_tokens,
        streamed_text_deltas: false,
        emitted_thinking: false,
    })
}

async fn call_openai(
    client: &reqwest::Client,
    config: &NativeProviderConfig,
    system_prompt: &str,
    messages: &[NativeMessage],
    tools: &[Value],
    thinking_token_budget: Option<u32>,
    delta_ctx: Option<(&mpsc::Sender<NativeRuntimeUpdate>, &str)>,
) -> std::result::Result<LlmTurnResponse, LlmCallError> {
    let mut oai_messages = vec![json!({
        "role": "system",
        "content": system_prompt,
    })];

    for msg in messages {
        match msg.role.as_str() {
            "tool" => {
                oai_messages.push(json!({
                    "role": "tool",
                    "tool_call_id": msg.tool_call_id.clone().unwrap_or_default(),
                    "content": msg.text.clone().unwrap_or_default(),
                }));
            }
            "assistant" => {
                let mut m = json!({
                    "role": "assistant",
                    "content": msg.text,
                });
                if !msg.tool_calls.is_empty() {
                    let tcs: Vec<Value> = msg
                        .tool_calls
                        .iter()
                        .map(|tc| {
                            json!({
                                "id": tc.id,
                                "type": "function",
                                "function": {
                                    "name": tc.name,
                                    "arguments": tc.input.to_string(),
                                }
                            })
                        })
                        .collect();
                    m["tool_calls"] = Value::Array(tcs);
                }
                oai_messages.push(m);
            }
            _ => {
                oai_messages.push(json!({
                    "role": "user",
                    "content": msg.text.clone().unwrap_or_default(),
                }));
            }
        }
    }

    let oai_tools: Vec<Value> = tools
        .iter()
        .map(|t| {
            json!({
                "type": "function",
                "function": {
                    "name": t["name"],
                    "description": t["description"],
                    "parameters": t["input_schema"],
                }
            })
        })
        .collect();

    let url = match config.provider {
        LlmProvider::AzureFoundry => build_azure_chat_url(&config.base_url, &config.model),
        LlmProvider::VertexAi => {
            let norm = normalize_vertex_base_url(&config.base_url);
            if norm.ends_with("/chat/completions") {
                norm
            } else {
                format!("{}/chat/completions", norm.trim_end_matches('/'))
            }
        }
        _ => format!("{}/chat/completions", config.base_url.trim_end_matches('/')),
    };
    let want_stream = delta_ctx.is_some();
    let mut body = json!({
        "model": config.model,
        "messages": oai_messages,
        "stream": want_stream,
    });
    if want_stream {
        body["stream_options"] = json!({ "include_usage": true });
    }
    if !oai_tools.is_empty() {
        body["tools"] = Value::Array(oai_tools);
    }
    if let Some(budget) = thinking_token_budget.filter(|&b| b > 0) {
        body["thinking_token_budget"] = json!(budget);
    }

    debug!(url = %url, model = %config.model, stream = want_stream, "calling OpenAI-compatible Chat API");

    let mut req = client.post(&url).json(&body);
    if !config.api_key.is_empty() {
        match config.provider {
            LlmProvider::Bifrost => {
                req = req.header("x-bf-vk", &config.api_key);
            }
            LlmProvider::AzureFoundry => {
                if let Some(tok) = config
                    .api_key
                    .strip_prefix("bearer:")
                    .or_else(|| config.api_key.strip_prefix("Bearer "))
                {
                    req = req.bearer_auth(tok.trim());
                } else {
                    req = req.header("api-key", &config.api_key);
                }
            }
            LlmProvider::VertexAi => {
                if config.api_key.starts_with("AIza") {
                    req = req.header("x-goog-api-key", &config.api_key);
                } else {
                    let tok = config
                        .api_key
                        .strip_prefix("bearer:")
                        .or_else(|| config.api_key.strip_prefix("Bearer "))
                        .unwrap_or(&config.api_key);
                    req = req.bearer_auth(tok.trim());
                }
            }
            _ => {
                req = req.bearer_auth(&config.api_key);
            }
        }
    }

    let (resp, is_sse) = send_llm_request(req, "LLM", "OpenAI-compatible API error").await?;
    let mut turn = if want_stream && is_sse {
        parse_openai_sse_stream(resp, delta_ctx).await?
    } else {
        let payload: Value = resp
            .json()
            .await
            .map_err(|e| LlmCallError::NonRetryable(format!("LLM response parse failed: {e}")))?;
        parse_openai_json_response(&payload)?
    };

    // Fallback token estimation when an OpenAI-compatible server (e.g. vLLM/llama.cpp/Ollama
    // or a proxy) omits `usage` in streaming SSE or returns 0 for prompt/completion counts.
    if turn.input_tokens == 0 {
        turn.input_tokens = estimate_openai_request_tokens(&body);
    }
    if turn.output_tokens == 0 {
        turn.output_tokens = estimate_turn_output_tokens(&turn);
    }
    Ok(turn)
}

// ---------------------------------------------------------------------------
// Cloud LLM Providers: AWS Bedrock (Converse + SigV4), Azure AI Foundry, Vertex AI
// ---------------------------------------------------------------------------

fn detect_bedrock_env_credentials() -> Option<String> {
    if let Some(tok) = env_non_empty("AWS_BEARER_TOKEN_BEDROCK") {
        return Some(tok);
    }
    if let (Some(ak), Some(sk)) = (
        env_non_empty("AWS_ACCESS_KEY_ID"),
        env_non_empty("AWS_SECRET_ACCESS_KEY"),
    ) {
        if let Some(st) = env_non_empty("AWS_SESSION_TOKEN") {
            return Some(format!("{ak}:{sk}:{st}"));
        }
        return Some(format!("{ak}:{sk}"));
    }
    None
}

fn detect_vertex_env_base_url() -> Option<String> {
    if let Some(raw) = env_non_empty("VERTEX_AI_BASE_URL") {
        return Some(normalize_vertex_base_url(&raw));
    }
    let project = env_non_empty("GOOGLE_CLOUD_PROJECT")?;
    let location =
        env_non_empty("GOOGLE_CLOUD_LOCATION").unwrap_or_else(|| "us-central1".to_string());
    Some(normalize_vertex_base_url(&format!(
        "projects/{project}/locations/{location}"
    )))
}

/// Normalizes an AWS Bedrock runtime base URL or bare region name (e.g. `us-east-1`).
pub fn normalize_bedrock_base_url(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return "https://bedrock-runtime.us-east-1.amazonaws.com".to_string();
    }
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        trimmed.to_string()
    } else {
        format!("https://bedrock-runtime.{trimmed}.amazonaws.com")
    }
}

/// Extracts the AWS region from a Bedrock endpoint URL (default `us-east-1`).
pub fn extract_bedrock_region(base_url: &str) -> String {
    let clean = base_url.trim();
    if let Ok(parsed) = reqwest::Url::parse(clean) {
        if let Some(host) = parsed.host_str() {
            let parts: Vec<&str> = host.split('.').collect();
            if parts.len() >= 4
                && (parts[0] == "bedrock-runtime" || parts[0] == "bedrock")
                && parts[2] == "amazonaws"
            {
                return parts[1].to_string();
            }
        }
    }
    env_non_empty("AWS_BEDROCK_REGION")
        .or_else(|| env_non_empty("AWS_REGION"))
        .or_else(|| env_non_empty("AWS_DEFAULT_REGION"))
        .unwrap_or_else(|| "us-east-1".to_string())
}

/// Parses `ACCESS_KEY:SECRET_KEY[:SESSION_TOKEN]` into AWS SigV4 credentials.
/// Returns `None` for Bedrock Bearer API keys (e.g. `ABSK...` or `bearer:...`).
pub fn parse_aws_sigv4_credentials(api_key: &str) -> Option<(&str, &str, Option<&str>)> {
    let trimmed = api_key.trim();
    if trimmed.is_empty()
        || trimmed.starts_with("bearer:")
        || trimmed.starts_with("Bearer ")
        || trimmed.starts_with("ABSK")
    {
        return None;
    }
    let mut parts = trimmed.splitn(3, ':');
    let ak = parts.next()?.trim();
    let sk = parts.next()?.trim();
    let st = parts.next().map(str::trim).filter(|s| !s.is_empty());
    if ak.is_empty() || sk.is_empty() {
        return None;
    }
    Some((ak, sk, st))
}

/// Normalizes a Google Vertex AI OpenAI-compatible endpoint URL or `projects/<p>/locations/<l>` shorthand.
pub fn normalize_vertex_base_url(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return String::new();
    }
    if let Some(rest) = trimmed.strip_prefix("projects/") {
        let location = rest
            .split('/')
            .nth(2)
            .filter(|s| !s.is_empty())
            .unwrap_or("us-central1");
        let host = if location.eq_ignore_ascii_case("global") {
            "aiplatform.googleapis.com".to_string()
        } else {
            format!("{location}-aiplatform.googleapis.com")
        };
        return format!("https://{host}/v1beta1/{trimmed}/endpoints/openapi");
    }
    if trimmed.contains("/endpoints/openapi")
        || trimmed.ends_with("/v1")
        || trimmed.ends_with("/v1beta1")
        || trimmed.ends_with("/chat/completions")
    {
        trimmed.to_string()
    } else if trimmed.contains("/projects/") && trimmed.contains("/locations/") {
        format!("{trimmed}/endpoints/openapi")
    } else {
        trimmed.to_string()
    }
}

/// Resolves the chat completions URL for Azure AI Foundry (`/openai/v1`, `/models`) or
/// classic Azure OpenAI deployment URLs (`https://<res>.openai.azure.com`).
pub fn build_azure_chat_url(base_url: &str, model: &str) -> String {
    let trimmed = base_url.trim();
    let (without_query, existing_query) = match trimmed.split_once('?') {
        Some((p, q)) => (p.trim_end_matches('/'), Some(q)),
        None => (trimmed.trim_end_matches('/'), None),
    };
    let api_version = env_non_empty("AZURE_OPENAI_API_VERSION")
        .unwrap_or_else(|| "2024-10-21".to_string());

    if without_query.ends_with("/chat/completions") {
        return match existing_query {
            Some(q) => format!("{without_query}?{q}"),
            None => without_query.to_string(),
        };
    }
    if without_query.ends_with("/openai/v1") || without_query.ends_with("/v1") {
        return match existing_query {
            Some(q) => format!("{without_query}/chat/completions?{q}"),
            None => format!("{without_query}/chat/completions"),
        };
    }
    if without_query.ends_with("/models") {
        let q = existing_query
            .map(ToString::to_string)
            .unwrap_or_else(|| "api-version=2024-05-01-preview".to_string());
        return format!("{without_query}/chat/completions?{q}");
    }
    let encoded_deployment = aws_uri_encode(model, true);
    let q = existing_query
        .map(ToString::to_string)
        .unwrap_or_else(|| format!("api-version={api_version}"));
    format!("{without_query}/openai/deployments/{encoded_deployment}/chat/completions?{q}")
}

fn aws_uri_encode(input: &str, encode_slash: bool) -> String {
    let mut out = String::with_capacity(input.len() + 8);
    for b in input.as_bytes() {
        let is_unreserved = b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~');
        if is_unreserved || (!encode_slash && *b == b'/') {
            out.push(*b as char);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> Vec<u8> {
    let k = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, key);
    ring::hmac::sign(&k, data).as_ref().to_vec()
}

/// Computes AWS Signature Version 4 headers (`x-amz-date`, `x-amz-content-sha256`,
/// optional `x-amz-security-token`, and `authorization`) for an HTTP request.
#[allow(clippy::too_many_arguments)]
pub fn sign_aws_sigv4(
    method: &str,
    url: &str,
    region: &str,
    service: &str,
    access_key: &str,
    secret_key: &str,
    session_token: Option<&str>,
    payload: &[u8],
) -> std::result::Result<Vec<(String, String)>, String> {
    let now = Utc::now();
    let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
    let date_stamp = now.format("%Y%m%d").to_string();
    sign_aws_sigv4_at(
        method,
        url,
        region,
        service,
        access_key,
        secret_key,
        session_token,
        payload,
        &amz_date,
        &date_stamp,
    )
}

#[allow(clippy::too_many_arguments)]
fn sign_aws_sigv4_at(
    method: &str,
    url: &str,
    region: &str,
    service: &str,
    access_key: &str,
    secret_key: &str,
    session_token: Option<&str>,
    payload: &[u8],
    amz_date: &str,
    date_stamp: &str,
) -> std::result::Result<Vec<(String, String)>, String> {
    let parsed = reqwest::Url::parse(url).map_err(|e| format!("invalid AWS URL '{url}': {e}"))?;
    let host = match (parsed.host_str(), parsed.port()) {
        (Some(h), Some(p)) => format!("{h}:{p}"),
        (Some(h), None) => h.to_string(),
        _ => return Err(format!("missing host in AWS URL '{url}'")),
    };

    let raw_path = parsed.path();
    let canonical_uri = if raw_path.is_empty() {
        "/".to_string()
    } else {
        raw_path
            .split('/')
            .map(|seg| aws_uri_encode(&percent_decode_segment(seg), true))
            .collect::<Vec<_>>()
            .join("/")
    };

    let mut q_pairs: Vec<(String, String)> = parsed
        .query_pairs()
        .map(|(k, v)| (aws_uri_encode(&k, true), aws_uri_encode(&v, true)))
        .collect();
    q_pairs.sort();
    let canonical_query = q_pairs
        .into_iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("&");

    let payload_hash = sha256_hex(payload);

    let mut headers_to_sign: Vec<(&str, String)> = vec![
        ("host", host),
        ("x-amz-content-sha256", payload_hash.clone()),
        ("x-amz-date", amz_date.to_string()),
    ];
    if let Some(st) = session_token.map(str::trim).filter(|s| !s.is_empty()) {
        headers_to_sign.push(("x-amz-security-token", st.to_string()));
    }
    headers_to_sign.sort_by(|a, b| a.0.cmp(b.0));

    let canonical_headers = headers_to_sign
        .iter()
        .map(|(k, v)| format!("{k}:{}\n", v.trim()))
        .collect::<String>();
    let signed_headers = headers_to_sign
        .iter()
        .map(|(k, _)| *k)
        .collect::<Vec<_>>()
        .join(";");

    let canonical_request = format!(
        "{}\n{}\n{}\n{}\n{}\n{}",
        method.to_ascii_uppercase(),
        canonical_uri,
        canonical_query,
        canonical_headers,
        signed_headers,
        payload_hash
    );

    let credential_scope = format!("{date_stamp}/{region}/{service}/aws4_request");
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{amz_date}\n{credential_scope}\n{}",
        sha256_hex(canonical_request.as_bytes())
    );

    let k_date = hmac_sha256(format!("AWS4{secret_key}").as_bytes(), date_stamp.as_bytes());
    let k_region = hmac_sha256(&k_date, region.as_bytes());
    let k_service = hmac_sha256(&k_region, service.as_bytes());
    let k_signing = hmac_sha256(&k_service, b"aws4_request");
    let signature = burl_core::hex_encode(&hmac_sha256(&k_signing, string_to_sign.as_bytes()));

    let authorization = format!(
        "AWS4-HMAC-SHA256 Credential={access_key}/{credential_scope}, SignedHeaders={signed_headers}, Signature={signature}"
    );

    let mut out: Vec<(String, String)> = headers_to_sign
        .into_iter()
        .filter(|(k, _)| *k != "host")
        .map(|(k, v)| (k.to_string(), v))
        .collect();
    out.push(("authorization".to_string(), authorization));
    Ok(out)
}

fn percent_decode_segment(seg: &str) -> String {
    let bytes = seg.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (
                (bytes[i + 1] as char).to_digit(16),
                (bytes[i + 2] as char).to_digit(16),
            ) {
                out.push(((hi << 4) | lo) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Calls AWS Bedrock's native Converse API (`/model/{modelId}/converse`) with either
/// Bedrock API Key Bearer authentication or AWS Signature Version 4 signing.
async fn call_bedrock_converse(
    client: &reqwest::Client,
    config: &NativeProviderConfig,
    system_prompt: &str,
    messages: &[NativeMessage],
    tools: &[Value],
    thinking_token_budget: Option<u32>,
    delta_ctx: Option<(&mpsc::Sender<NativeRuntimeUpdate>, &str)>,
) -> std::result::Result<LlmTurnResponse, LlmCallError> {
    let mut bedrock_messages: Vec<Value> = Vec::new();
    let mut idx = 0;
    while idx < messages.len() {
        let msg = &messages[idx];
        match msg.role.as_str() {
            "tool" => {
                let mut content_blocks = Vec::new();
                while idx < messages.len() && messages[idx].role == "tool" {
                    let tm = &messages[idx];
                    content_blocks.push(json!({
                        "toolResult": {
                            "toolUseId": tm.tool_call_id.clone().unwrap_or_default(),
                            "content": [{ "text": tm.text.clone().unwrap_or_default() }],
                            "status": if tm.is_error { "error" } else { "success" },
                        }
                    }));
                    idx += 1;
                }
                bedrock_messages.push(json!({
                    "role": "user",
                    "content": content_blocks,
                }));
            }
            "assistant" => {
                let mut content_blocks = Vec::new();
                if let Some(ref text) = msg.text {
                    if !text.is_empty() {
                        content_blocks.push(json!({ "text": text }));
                    }
                }
                for tc in &msg.tool_calls {
                    let input_obj = if tc.input.is_object() {
                        tc.input.clone()
                    } else {
                        json!({})
                    };
                    content_blocks.push(json!({
                        "toolUse": {
                            "toolUseId": tc.id,
                            "name": tc.name,
                            "input": input_obj,
                        }
                    }));
                }
                if content_blocks.is_empty() {
                    content_blocks.push(json!({ "text": "" }));
                }
                bedrock_messages.push(json!({
                    "role": "assistant",
                    "content": content_blocks,
                }));
                idx += 1;
            }
            _ => {
                bedrock_messages.push(json!({
                    "role": "user",
                    "content": [{ "text": msg.text.clone().unwrap_or_default() }],
                }));
                idx += 1;
            }
        }
    }

    let mut body = json!({
        "system": [{ "text": system_prompt }],
        "messages": bedrock_messages,
        "inferenceConfig": {
            "maxTokens": 8192
        }
    });

    if !tools.is_empty() {
        let tool_specs: Vec<Value> = tools
            .iter()
            .map(|t| {
                json!({
                    "toolSpec": {
                        "name": t["name"],
                        "description": t["description"],
                        "inputSchema": {
                            "json": t["input_schema"]
                        }
                    }
                })
            })
            .collect();
        body["toolConfig"] = json!({ "tools": tool_specs });
    }

    if let Some(budget) = thinking_token_budget.filter(|&b| b >= 1024) {
        if config.model.to_ascii_lowercase().contains("claude") {
            let max_tokens = (budget + 8192).min(64_000);
            body["inferenceConfig"]["maxTokens"] = json!(max_tokens);
            body["additionalModelRequestFields"] = json!({
                "thinking": {
                    "type": "enabled",
                    "budget_tokens": budget,
                }
            });
        }
    }

    let base = normalize_bedrock_base_url(&config.base_url);
    let encoded_model = aws_uri_encode(&config.model, true);
    let url = format!("{base}/model/{encoded_model}/converse");
    let body_bytes = serde_json::to_vec(&body)
        .map_err(|e| LlmCallError::NonRetryable(format!("Bedrock request encode failed: {e}")))?;

    debug!(url = %url, model = %config.model, "calling AWS Bedrock Converse API");

    let mut req = client
        .post(&url)
        .header("content-type", "application/json")
        .body(body_bytes.clone());

    if let Some((ak, sk, st)) = parse_aws_sigv4_credentials(&config.api_key) {
        let region = extract_bedrock_region(&base);
        let sig_headers =
            sign_aws_sigv4("POST", &url, &region, "bedrock", ak, sk, st, &body_bytes)
                .map_err(LlmCallError::NonRetryable)?;
        for (k, v) in sig_headers {
            req = req.header(k, v);
        }
    } else if !config.api_key.trim().is_empty() {
        let tok = config
            .api_key
            .trim()
            .strip_prefix("bearer:")
            .or_else(|| config.api_key.trim().strip_prefix("Bearer "))
            .unwrap_or(config.api_key.trim());
        req = req.bearer_auth(tok);
    }

    let (resp, _is_sse) = send_llm_request(req, "Bedrock", "AWS Bedrock Converse API error").await?;
    let payload: Value = resp
        .json()
        .await
        .map_err(|e| LlmCallError::NonRetryable(format!("Bedrock response parse failed: {e}")))?;

    let mut text_parts = Vec::new();
    let mut thinking_parts = Vec::new();
    let mut tool_calls = Vec::new();

    if let Some(blocks) = payload
        .pointer("/output/message/content")
        .and_then(Value::as_array)
    {
        for block in blocks {
            if let Some(t) = block.get("text").and_then(Value::as_str) {
                if !t.is_empty() {
                    text_parts.push(t.to_string());
                }
            }
            if let Some(rt) = block
                .pointer("/reasoningContent/reasoningText/text")
                .and_then(Value::as_str)
            {
                if !rt.trim().is_empty() {
                    thinking_parts.push(rt.trim().to_string());
                }
            }
            if let Some(tu) = block.get("toolUse") {
                let id = tu
                    .get("toolUseId")
                    .and_then(Value::as_str)
                    .unwrap_or("bedrock-tool")
                    .to_string();
                let name = tu
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let input = tu.get("input").cloned().unwrap_or_else(|| json!({}));
                if !name.is_empty() {
                    tool_calls.push(NativeToolCall { id, name, input });
                }
            }
        }
    }

    let text = if text_parts.is_empty() {
        None
    } else {
        Some(text_parts.join("\n"))
    };
    let thinking = if thinking_parts.is_empty() {
        None
    } else {
        Some(thinking_parts.join("\n"))
    };

    let mut streamed_text_deltas = false;
    if let (Some((tx, msg_id)), Some(ref full_text)) = (delta_ctx, &text) {
        if !full_text.is_empty() {
            let _ = tx
                .send(NativeRuntimeUpdate::Event(EventPayload::AgentMessageDelta {
                    message_id: Some(msg_id.to_string()),
                    role: "assistant".to_string(),
                    delta: full_text.clone(),
                }))
                .await;
            streamed_text_deltas = true;
        }
    }

    let input_tokens = payload
        .pointer("/usage/inputTokens")
        .and_then(json_u64)
        .unwrap_or(0);
    let output_tokens = payload
        .pointer("/usage/outputTokens")
        .and_then(json_u64)
        .unwrap_or(0);

    Ok(LlmTurnResponse {
        text,
        thinking,
        tool_calls,
        input_tokens,
        output_tokens,
        streamed_text_deltas,
        emitted_thinking: false,
    })
}

fn json_u64(val: &Value) -> Option<u64> {
    val.as_u64()
        .or_else(|| val.as_i64().filter(|&n| n >= 0).map(|n| n as u64))
        .or_else(|| {
            val.as_f64()
                .filter(|f| f.is_finite() && *f >= 0.0)
                .map(|f| f.round() as u64)
        })
}

fn extract_anthropic_input_tokens(usage: &Value) -> u64 {
    let base = usage.get("input_tokens").and_then(json_u64).unwrap_or(0);
    let cache_create = usage
        .get("cache_creation_input_tokens")
        .and_then(json_u64)
        .unwrap_or(0);
    let cache_read = usage
        .get("cache_read_input_tokens")
        .and_then(json_u64)
        .unwrap_or(0);
    base.saturating_add(cache_create).saturating_add(cache_read)
}

/// Extracts `(input_tokens, output_tokens)` from OpenAI-compatible SSE chunks and JSON responses,
/// supporting standard OpenAI (`usage.prompt_tokens`/`completion_tokens`), proxy aliases
/// (`usage.input_tokens`/`output_tokens`), `total_tokens` derivation, llama.cpp (`timings.prompt_n`
/// / `predicted_n`), and Ollama (`prompt_eval_count` / `eval_count`).
fn extract_openai_usage_from_value(ev: &Value) -> (u64, u64) {
    let mut in_tok = 0u64;
    let mut out_tok = 0u64;

    for usage in [
        ev.get("usage"),
        ev.pointer("/x_groq/usage"),
        ev.pointer("/choices/0/usage"),
    ]
    .into_iter()
    .flatten()
    {
        if usage.is_null() {
            continue;
        }
        let mut p = usage
            .get("prompt_tokens")
            .or_else(|| usage.get("input_tokens"))
            .or_else(|| usage.get("prompt_eval_count"))
            .and_then(json_u64)
            .unwrap_or(0);
        let mut c = usage
            .get("completion_tokens")
            .or_else(|| usage.get("output_tokens"))
            .or_else(|| usage.get("eval_count"))
            .and_then(json_u64)
            .unwrap_or(0);
        if c == 0 {
            c = usage
                .pointer("/completion_tokens_details/reasoning_tokens")
                .or_else(|| usage.pointer("/output_tokens_details/reasoning_tokens"))
                .and_then(json_u64)
                .unwrap_or(0);
        }
        if let Some(total) = usage.get("total_tokens").and_then(json_u64) {
            if p > 0 && c == 0 && total >= p {
                c = total.saturating_sub(p);
            } else if c > 0 && p == 0 && total >= c {
                p = total.saturating_sub(c);
            }
        }
        in_tok = in_tok.max(p);
        out_tok = out_tok.max(c);
    }

    // llama.cpp (`llama-server`) reports exact counts under `timings`
    if let Some(timings) = ev.get("timings") {
        if let Some(p) = timings.get("prompt_n").and_then(json_u64) {
            in_tok = in_tok.max(p);
        }
        if let Some(c) = timings.get("predicted_n").and_then(json_u64) {
            out_tok = out_tok.max(c);
        }
    }

    // Ollama native fields if forwarded
    if let Some(p) = ev.get("prompt_eval_count").and_then(json_u64) {
        in_tok = in_tok.max(p);
    }
    if let Some(c) = ev.get("eval_count").and_then(json_u64) {
        out_tok = out_tok.max(c);
    }

    (in_tok, out_tok)
}

fn estimate_bytes_tokens(bytes: usize) -> u64 {
    if bytes == 0 {
        0
    } else {
        (bytes as u64).div_ceil(4)
    }
}

fn estimate_openai_request_tokens(body: &Value) -> u64 {
    let mut bytes = 0usize;
    if let Some(msgs) = body.get("messages").and_then(Value::as_array) {
        for m in msgs {
            bytes += m.to_string().len();
        }
    }
    if let Some(tools) = body.get("tools").and_then(Value::as_array) {
        for t in tools {
            bytes += t.to_string().len();
        }
    }
    estimate_bytes_tokens(bytes)
}

fn estimate_turn_output_tokens(resp: &LlmTurnResponse) -> u64 {
    let mut bytes = 0usize;
    if let Some(ref th) = resp.thinking {
        bytes += th.len();
    }
    if let Some(ref txt) = resp.text {
        bytes += txt.len();
    }
    for tc in &resp.tool_calls {
        bytes += tc.name.len() + tc.input.to_string().len();
    }
    estimate_bytes_tokens(bytes)
}

#[derive(Default)]
struct ThinkStreamSplitter {
    in_think: bool,
    close_tag: &'static str,
    pending: String,
    saw_unopened_close: bool,
}

impl ThinkStreamSplitter {
    fn find_ascii_ci(haystack: &str, needle_lower: &str) -> Option<usize> {
        let h = haystack.as_bytes();
        let n = needle_lower.as_bytes();
        if n.is_empty() || h.len() < n.len() {
            return None;
        }
        for i in 0..=(h.len() - n.len()) {
            if h[i..i + n.len()].eq_ignore_ascii_case(n) {
                return Some(i);
            }
        }
        None
    }

    fn trailing_partial_tag_len(s: &str, tags: &[&str]) -> usize {
        let b = s.as_bytes();
        let max_len = tags.iter().map(|t| t.len().saturating_sub(1)).max().unwrap_or(0);
        let check_max = max_len.min(b.len());
        for len in (1..=check_max).rev() {
            let start = b.len() - len;
            if !s.is_char_boundary(start) {
                continue;
            }
            let suffix = &b[start..];
            if tags
                .iter()
                .any(|tag| tag.len() > len && tag.as_bytes()[..len].eq_ignore_ascii_case(suffix))
            {
                return len;
            }
        }
        0
    }

    /// Feeds a streamed `content` delta, splitting inline `<think>...</think>`, `<thought>...</thought>`,
    /// and template-prefilled unopened `...</think>` sections into `thinking_buf` while returning
    /// only visible non-thinking text in `visible_delta`.
    fn push(
        &mut self,
        chunk: &str,
        text_buf: &mut String,
        thinking_buf: &mut String,
        visible_delta: &mut String,
    ) {
        self.pending.push_str(chunk);

        loop {
            if self.in_think {
                if let Some(pos) = Self::find_ascii_ci(&self.pending, self.close_tag) {
                    thinking_buf.push_str(&self.pending[..pos]);
                    let after = pos + self.close_tag.len();
                    self.pending.drain(..after);
                    self.in_think = false;
                    // Trim a single leading newline immediately after `</think>`
                    if self.pending.starts_with("\r\n") {
                        self.pending.drain(..2);
                    } else if self.pending.starts_with('\n') {
                        self.pending.drain(..1);
                    }
                    continue;
                }
                let keep = Self::trailing_partial_tag_len(&self.pending, &[self.close_tag]);
                let flush_end = self.pending.len() - keep;
                if flush_end > 0 {
                    thinking_buf.push_str(&self.pending[..flush_end]);
                    self.pending.drain(..flush_end);
                }
                break;
            } else {
                const TAGS: &[&str] = &["<think>", "<thought>", "</think>", "</thought>"];
                let earliest = TAGS
                    .iter()
                    .filter_map(|&t| Self::find_ascii_ci(&self.pending, t).map(|pos| (pos, t)))
                    .min_by_key(|(pos, _)| *pos);

                if let Some((pos, tag)) = earliest {
                    if tag == "<think>" || tag == "<thought>" {
                        if pos > 0 {
                            let pre = &self.pending[..pos];
                            text_buf.push_str(pre);
                            visible_delta.push_str(pre);
                        }
                        self.pending.drain(..pos + tag.len());
                        self.in_think = true;
                        self.close_tag = if tag == "<think>" {
                            "</think>"
                        } else {
                            "</thought>"
                        };
                        continue;
                    } else {
                        // Unopened `</think>` / `</thought>`: the model's chat template pre-filled `<think>`
                        // in the prompt, so everything emitted so far belongs to thinking.
                        if !text_buf.is_empty() {
                            thinking_buf.push_str(text_buf);
                            text_buf.clear();
                        }
                        if pos > 0 {
                            thinking_buf.push_str(&self.pending[..pos]);
                        }
                        visible_delta.clear();
                        self.pending.drain(..pos + tag.len());
                        self.saw_unopened_close = true;
                        if self.pending.starts_with("\r\n") {
                            self.pending.drain(..2);
                        } else if self.pending.starts_with('\n') {
                            self.pending.drain(..1);
                        }
                        continue;
                    }
                }

                let keep = Self::trailing_partial_tag_len(&self.pending, TAGS);
                let flush_end = self.pending.len() - keep;
                if flush_end > 0 {
                    let piece = &self.pending[..flush_end];
                    text_buf.push_str(piece);
                    visible_delta.push_str(piece);
                    self.pending.drain(..flush_end);
                }
                break;
            }
        }
    }

    fn finish(
        &mut self,
        text_buf: &mut String,
        thinking_buf: &mut String,
        visible_delta: &mut String,
    ) {
        if self.pending.is_empty() {
            return;
        }
        if self.in_think {
            thinking_buf.push_str(&self.pending);
        } else {
            text_buf.push_str(&self.pending);
            visible_delta.push_str(&self.pending);
        }
        self.pending.clear();
    }
}

/// Splits inline `<think>...</think>` / `<thought>...</thought>` (and unopened `...</think>`)
/// from a complete assistant response string, merging any extracted reasoning with `existing_thinking`.
fn split_inline_think_tags(
    raw_text: Option<String>,
    existing_thinking: Option<String>,
) -> (Option<String>, Option<String>) {
    let mut thinking_buf = existing_thinking.unwrap_or_default();
    let Some(content) = raw_text else {
        let th = (!thinking_buf.trim().is_empty()).then(|| thinking_buf.trim().to_string());
        return (None, th);
    };
    let mut text_buf = String::new();
    let mut inline_thinking = String::new();
    let mut scratch = String::new();
    let mut splitter = ThinkStreamSplitter::default();
    splitter.push(&content, &mut text_buf, &mut inline_thinking, &mut scratch);
    splitter.finish(&mut text_buf, &mut inline_thinking, &mut scratch);

    if !inline_thinking.trim().is_empty() {
        if !thinking_buf.trim().is_empty() {
            thinking_buf.push('\n');
        }
        thinking_buf.push_str(inline_thinking.trim());
    }

    let final_text = (!text_buf.trim().is_empty()).then(|| text_buf.trim().to_string());
    let final_thinking =
        (!thinking_buf.trim().is_empty()).then(|| thinking_buf.trim().to_string());
    (final_text, final_thinking)
}

async fn parse_openai_sse_stream(
    resp: reqwest::Response,
    delta_ctx: Option<(&mpsc::Sender<NativeRuntimeUpdate>, &str)>,
) -> std::result::Result<LlmTurnResponse, LlmCallError> {
    let mut text_buf = String::new();
    let mut thinking_buf = String::new();
    let mut streamed_text_deltas = false;
    let mut emitted_thinking = false;
    let mut think_splitter = ThinkStreamSplitter::default();
    let mut tool_builders: BTreeMap<usize, (String, String, String)> = BTreeMap::new();
    let mut input_tokens = 0u64;
    let mut output_tokens = 0u64;

    consume_sse_json(resp, "LLM", |ev| {
        let mut delta_to_emit: Option<String> = None;
        let mut thinking_to_emit: Option<String> = None;

        let (in_tok, out_tok) = extract_openai_usage_from_value(&ev);
        if in_tok > 0 {
            input_tokens = input_tokens.max(in_tok);
        }
        if out_tok > 0 {
            output_tokens = output_tokens.max(out_tok);
        }

        if let Some(delta) = ev.pointer("/choices/0/delta") {
            if let Some(r) = delta
                .get("reasoning_content")
                .or_else(|| delta.get("reasoning"))
                .or_else(|| delta.get("thinking"))
                .and_then(Value::as_str)
            {
                thinking_buf.push_str(r);
            }

            if let Some(content) = delta
                .get("content")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                let mut visible = String::new();
                think_splitter.push(content, &mut text_buf, &mut thinking_buf, &mut visible);
                if !visible.is_empty() {
                    // Flush completed thinking card right before the first visible answer token
                    // so Thinking appears above the assistant response in Timeline and Chat.
                    if !emitted_thinking && !thinking_buf.trim().is_empty() && delta_ctx.is_some() {
                        thinking_to_emit = Some(thinking_buf.trim().to_string());
                        emitted_thinking = true;
                    }
                    delta_to_emit = Some(visible);
                }
            }

            if let Some(tcs) = delta.get("tool_calls").and_then(Value::as_array) {
                if !tcs.is_empty()
                    && !emitted_thinking
                    && !thinking_buf.trim().is_empty()
                    && delta_ctx.is_some()
                {
                    thinking_to_emit = Some(thinking_buf.trim().to_string());
                    emitted_thinking = true;
                }
                for (pos, tc) in tcs.iter().enumerate() {
                    let index = tc
                        .get("index")
                        .and_then(Value::as_u64)
                        .map(|n| n as usize)
                        .unwrap_or(pos);
                    let entry = tool_builders
                        .entry(index)
                        .or_insert_with(|| (format!("call_{index}"), String::new(), String::new()));
                    if let Some(id) = tc
                        .get("id")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        entry.0 = id.to_string();
                    }
                    if let Some(name) = tc
                        .pointer("/function/name")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        entry.1.push_str(name);
                    }
                    if let Some(args) = tc.pointer("/function/arguments").and_then(Value::as_str) {
                        entry.2.push_str(args);
                    }
                }
            }
        }

        if delta_to_emit.is_some() && delta_ctx.is_some() {
            streamed_text_deltas = true;
        }
        let effective_msg_id = delta_ctx.map(|(_, id)| {
            if think_splitter.saw_unopened_close {
                format!("{id}-post")
            } else {
                id.to_string()
            }
        });
        async move {
            if let (Some(th), Some((tx, _))) = (thinking_to_emit, delta_ctx) {
                let _ = tx
                    .send(NativeRuntimeUpdate::Event(EventPayload::Thinking {
                        text: th,
                    }))
                    .await;
            }
            if let (Some(piece), Some((tx, _))) = (delta_to_emit, delta_ctx) {
                let _ = tx
                    .send(NativeRuntimeUpdate::Event(EventPayload::AgentMessageDelta {
                        message_id: effective_msg_id,
                        role: "assistant".to_string(),
                        delta: piece,
                    }))
                    .await;
            }
            Ok(())
        }
    })
    .await?;

    let mut trailing_visible = String::new();
    think_splitter.finish(&mut text_buf, &mut thinking_buf, &mut trailing_visible);
    if !trailing_visible.is_empty() {
        if let Some((tx, msg_id)) = delta_ctx {
            if !emitted_thinking && !thinking_buf.trim().is_empty() {
                let _ = tx
                    .send(NativeRuntimeUpdate::Event(EventPayload::Thinking {
                        text: thinking_buf.trim().to_string(),
                    }))
                    .await;
                emitted_thinking = true;
            }
            let _ = tx
                .send(NativeRuntimeUpdate::Event(EventPayload::AgentMessageDelta {
                    message_id: Some(msg_id.to_string()),
                    role: "assistant".to_string(),
                    delta: trailing_visible,
                }))
                .await;
            streamed_text_deltas = true;
        }
    }

    let trimmed_thinking = thinking_buf.trim();
    Ok(LlmTurnResponse {
        thinking: (!trimmed_thinking.is_empty()).then(|| trimmed_thinking.to_string()),
        text: (!text_buf.is_empty()).then_some(text_buf),
        tool_calls: finalize_tool_builders(tool_builders),
        input_tokens,
        output_tokens,
        streamed_text_deltas,
        emitted_thinking,
    })
}

fn parse_openai_json_response(
    payload: &Value,
) -> std::result::Result<LlmTurnResponse, LlmCallError> {
    let msg_obj = payload.pointer("/choices/0/message").ok_or_else(|| {
        LlmCallError::NonRetryable("LLM response missing choices[0].message".into())
    })?;

    let raw_text = msg_obj
        .get("content")
        .and_then(Value::as_str)
        .map(ToString::to_string);

    let raw_thinking = msg_obj
        .get("reasoning_content")
        .or_else(|| msg_obj.get("reasoning"))
        .or_else(|| msg_obj.get("thinking"))
        .and_then(Value::as_str)
        .map(ToString::to_string);

    let (text, thinking) = split_inline_think_tags(raw_text, raw_thinking);

    let mut tool_calls = Vec::new();
    if let Some(arr) = msg_obj.get("tool_calls").and_then(Value::as_array) {
        for (idx, tc) in arr.iter().enumerate() {
            let id = tc
                .get("id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .unwrap_or_else(|| format!("call_{idx}"));
            let name = tc
                .pointer("/function/name")
                .and_then(Value::as_str)
                .unwrap_or("tool")
                .to_string();
            let raw_args = tc
                .pointer("/function/arguments")
                .and_then(Value::as_str)
                .unwrap_or("{}");
            let input =
                serde_json::from_str(raw_args).unwrap_or_else(|_| json!({ "raw": raw_args }));
            tool_calls.push(NativeToolCall { id, name, input });
        }
    }

    let (input_tokens, output_tokens) = extract_openai_usage_from_value(payload);

    Ok(LlmTurnResponse {
        thinking,
        text,
        tool_calls,
        input_tokens,
        output_tokens,
        streamed_text_deltas: false,
        emitted_thinking: false,
    })
}

fn truncate_json_for_event(val: &Value, max_bytes: usize) -> Value {
    let encoded = val.to_string();
    if encoded.len() <= max_bytes {
        return val.clone();
    }
    json!({ "_truncated": truncate_utf8(&encoded, max_bytes, "…") })
}

fn estimate_cost_usd(model: &str, input_tokens: u64, output_tokens: u64) -> Option<f64> {
    let m = model.to_lowercase();
    let (in_per_m, out_per_m) = if m.contains("claude") && m.contains("opus") {
        (15.0, 75.0)
    } else if m.contains("claude") && m.contains("sonnet") {
        (3.0, 15.0)
    } else if m.contains("claude") && m.contains("haiku") {
        (0.8, 4.0)
    } else if m.contains("gpt-5-mini") || m.contains("gpt-5-nano") {
        (0.25, 2.0)
    } else if m.contains("gpt-5") {
        (1.25, 10.0)
    } else if m.contains("o3-mini") || m.contains("o4-mini") || m.contains("o1-mini") {
        (1.10, 4.40)
    } else if m.contains("o3") || m.contains("o1") {
        (10.0, 40.0)
    } else if m.contains("gpt-4o-mini") || m.contains("gpt-4.1-mini") || m.contains("gpt-4.1-nano")
    {
        (0.15, 0.60)
    } else if m.contains("gpt-4o") || m.contains("gpt-4.1") {
        (2.50, 10.0)
    } else if m.contains("gemini-2.5-pro") || m.contains("gemini-1.5-pro") {
        (1.25, 10.0)
    } else if m.contains("gemini") && m.contains("flash") {
        (0.15, 0.60)
    } else if m.contains("deepseek-r1") || m.contains("deepseek-reasoner") {
        (0.55, 2.19)
    } else if m.contains("deepseek") {
        (0.27, 1.10)
    } else {
        return None;
    };

    Some(
        (input_tokens as f64 / 1_000_000.0) * in_per_m
            + (output_tokens as f64 / 1_000_000.0) * out_per_m,
    )
}

fn parse_tool_exit_code(output: &str) -> Option<i32> {
    let first = output.lines().next()?;
    first.strip_prefix("exit_code:")?.trim().parse::<i32>().ok()
}

fn truncate_excerpt(s: &str, max_bytes: usize) -> String {
    truncate_utf8(s, max_bytes, "…")
}

fn compute_simple_file_diff(
    rel_path: &str,
    before: Option<&[u8]>,
    after: Option<&[u8]>,
) -> (i32, i32, Option<String>) {
    let before_str = before.and_then(|b| std::str::from_utf8(b).ok());
    let after_str = after.and_then(|b| std::str::from_utf8(b).ok());
    let (Some(b_lines), Some(a_lines)) = (
        before_str
            .map(|s| s.lines().collect::<Vec<_>>())
            .or_else(|| before.is_none().then(Vec::new)),
        after_str
            .map(|s| s.lines().collect::<Vec<_>>())
            .or_else(|| after.is_none().then(Vec::new)),
    ) else {
        return (
            0,
            0,
            Some(format!("Binary files a/{rel_path} and b/{rel_path} differ")),
        );
    };

    // Trim common prefix and suffix for compact hunk representation
    let mut prefix = 0;
    let min_len = b_lines.len().min(a_lines.len());
    while prefix < min_len && b_lines[prefix] == a_lines[prefix] {
        prefix += 1;
    }
    let mut suffix = 0;
    while suffix < (b_lines.len() - prefix)
        && suffix < (a_lines.len() - prefix)
        && b_lines[b_lines.len() - 1 - suffix] == a_lines[a_lines.len() - 1 - suffix]
    {
        suffix += 1;
    }

    let b_mid = &b_lines[prefix..b_lines.len() - suffix];
    let a_mid = &a_lines[prefix..a_lines.len() - suffix];
    let removed = b_mid.len() as i32;
    let added = a_mid.len() as i32;
    if removed == 0 && added == 0 {
        return (0, 0, None);
    }

    let ctx_start = prefix.saturating_sub(3);
    let ctx_end_b = (b_lines.len() - suffix + 3).min(b_lines.len());
    let ctx_end_a = (a_lines.len() - suffix + 3).min(a_lines.len());

    let mut patch = String::new();
    patch.push_str(&format!("--- a/{rel_path}\n+++ b/{rel_path}\n"));
    patch.push_str(&format!(
        "@@ -{},{} +{},{} @@\n",
        ctx_start + 1,
        ctx_end_b - ctx_start,
        ctx_start + 1,
        ctx_end_a - ctx_start
    ));
    for line in &b_lines[ctx_start..prefix] {
        patch.push(' ');
        patch.push_str(line);
        patch.push('\n');
    }
    for line in b_mid {
        patch.push('-');
        patch.push_str(line);
        patch.push('\n');
    }
    for line in a_mid {
        patch.push('+');
        patch.push_str(line);
        patch.push('\n');
    }
    for line in &b_lines[b_lines.len() - suffix..ctx_end_b] {
        patch.push(' ');
        patch.push_str(line);
        patch.push('\n');
    }

    (added, removed, Some(truncate_excerpt(&patch, 16_384)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use burl_core::{AgentKind, JobStatus, JobVisibility, PolicyEngine};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::sync::watch;
    use uuid::Uuid;

    fn test_job(prompt: &str) -> Job {
        Job {
            id: Uuid::new_v4(),
            title: "Native test".to_string(),
            prompt: prompt.to_string(),
            agent: AgentKind::Native,
            runtime_plugin_id: None,
            repo_path: ".".to_string(),
            base_branch: None,
            worktree_branch: None,
            workspace_path: None,
            command_override: None,
            model: None,
            status: JobStatus::Running,
            exit_code: None,
            error_message: None,
            created_at: Utc::now(),
            started_at: Some(Utc::now()),
            finished_at: None,
            last_seq: 0,
            turns: 0,
            input_tokens: 0,
            output_tokens: 0,
            estimated_cost_usd: None,
            has_checkpoint: false,
            require_approval: false,
            max_turns: Some(8),
            max_cost_usd: None,
            thinking_token_budget: None,
            orchestrator_model: None,
            orchestrator_thinking_token_budget: None,
            system_prompt: None,
            system_prompt_replace: false,
            created_by: None,
            created_by_name: None,
            visibility: JobVisibility::Shared,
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

    fn test_control() -> (
        AgentControl,
        mpsc::Receiver<crate::control::ApprovalRequest>,
    ) {
        let (_pause_tx, pause_rx) = watch::channel(false);
        let (_steer_tx, steer_rx) = mpsc::channel(8);
        let (approval_tx, approval_rx) = mpsc::channel(8);
        (
            AgentControl {
                cancel: CancellationToken::new(),
                pause_rx,
                steer_rx,
                approval_tx,
                require_approval: false,
                policy: Arc::new(PolicyEngine::new(Vec::new())),
            },
            approval_rx,
        )
    }

    async fn spawn_mock_http(
        responses: Vec<(u16, &'static str, String)>,
    ) -> (String, Arc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let counter = Arc::new(AtomicUsize::new(0));
        let counter_bg = counter.clone();

        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let idx = counter_bg.fetch_add(1, Ordering::SeqCst);
                let resp = responses
                    .get(idx)
                    .or_else(|| responses.last())
                    .cloned()
                    .unwrap_or((200, "application/json", "{}".to_string()));
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 65536];
                    let _ = sock.read(&mut buf).await;
                    let status_text = match resp.0 {
                        200 => "OK",
                        429 => "Too Many Requests",
                        500 => "Internal Server Error",
                        _ => "Error",
                    };
                    let header = format!(
                        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        resp.0,
                        status_text,
                        resp.1,
                        resp.2.len()
                    );
                    let _ = sock.write_all(header.as_bytes()).await;
                    let _ = sock.write_all(resp.2.as_bytes()).await;
                    let _ = sock.shutdown().await;
                });
            }
        });

        (format!("http://{addr}"), counter)
    }

    #[tokio::test]
    async fn streams_openai_sse_parallel_tools_and_subagent_rollup() {
        let ws = std::env::temp_dir().join(format!("burl-native-sse-{}", Uuid::new_v4()));
        std::fs::create_dir_all(ws.join(".burl")).unwrap();
        std::fs::write(ws.join(".burl/AGENTS.md"), "Always cite exact files.").unwrap();
        std::fs::write(ws.join("alpha.txt"), "hello alpha\n").unwrap();
        std::fs::write(ws.join("beta.txt"), "hello beta\n").unwrap();

        // Turn 1: parent calls read_file(alpha), read_file(beta), and spawn_subagent in parallel!
        let turn1_sse = concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"Checking \"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"files...\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c1\",\"function\":{\"name\":\"read_file\",\"arguments\":\"{\\\"path\\\":\\\"alpha.txt\\\"}\"}}]}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":1,\"id\":\"c2\",\"function\":{\"name\":\"read_file\",\"arguments\":\"{\\\"path\\\":\\\"beta.txt\\\"}\"}}]}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":2,\"id\":\"c3\",\"function\":{\"name\":\"spawn_subagent\",\"arguments\":\"{\\\"task\\\":\\\"summarize alpha\\\"}\"}}]}}]}\n\n",
            "data: {\"usage\":{\"prompt_tokens\":100,\"completion_tokens\":25}}\n\n",
            "data: [DONE]\n\n"
        )
        .to_string();

        // Turn 2: parent receives all 3 tool results and finishes with streamed answer
        let turn2_sse = concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"All \"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"done!\"}}]}\n\n",
            "data: {\"usage\":{\"prompt_tokens\":200,\"completion_tokens\":30}}\n\n",
            "data: [DONE]\n\n"
        )
        .to_string();

        // Fast model server handles the sub-agent call
        let subagent_json = json!({
            "choices": [{ "message": { "role": "assistant", "content": "Sub-agent verified alpha.txt" } }],
            "usage": { "prompt_tokens": 40, "completion_tokens": 10 }
        })
        .to_string();

        let (primary_url, _) = spawn_mock_http(vec![
            (200, "text/event-stream", turn1_sse),
            (200, "text/event-stream", turn2_sse),
        ])
        .await;
        let (fast_url, fast_hits) =
            spawn_mock_http(vec![(200, "application/json", subagent_json)]).await;

        let routing = NativeRoutingConfig {
            primary: NativeProviderConfig {
                provider: LlmProvider::OpenAiCompatible,
                base_url: primary_url,
                api_key: "test".into(),
                model: "gpt-4o-mini".into(),
            },
            fallbacks: Vec::new(),
            fast_provider: Some(NativeProviderConfig {
                provider: LlmProvider::OpenAiCompatible,
                base_url: fast_url,
                api_key: "test".into(),
                model: "gpt-4o-mini".into(),
            }),
            max_retries: 1,
            base_backoff_ms: 10,
            compact_threshold_tokens: None,
            system_prompt_profile: Some("default".into()),
            custom_system_prompt: None,
            system_prompt_replace: false,
            thinking_token_budget: None,
            orchestrator_provider: None,
            orchestrator_thinking_token_budget: None,
        };

        let (tx, mut rx) = mpsc::channel(128);
        let (control, _app_rx) = test_control();
        let job = test_job("Inspect alpha and beta");

        run_native_job_with_routing(&job, ws.clone(), None, None, Some(routing), tx, control)
            .await
            .unwrap();

        let mut deltas = String::new();
        let mut loaded_agents_md = false;
        let mut last_total_tokens = 0u64;
        while let Ok(upd) = rx.try_recv() {
            if let NativeRuntimeUpdate::Event(ev) = upd {
                match ev {
                    EventPayload::AgentMessageDelta { delta, .. } => deltas.push_str(&delta),
                    EventPayload::SystemNotice { message, .. }
                        if message.contains(".burl/AGENTS.md") =>
                    {
                        loaded_agents_md = true;
                    }
                    EventPayload::UsageUpdated { total_tokens, .. } => {
                        last_total_tokens = total_tokens;
                    }
                    _ => {}
                }
            }
        }

        assert!(loaded_agents_md);
        assert_eq!(deltas, "Checking files...All done!");
        assert_eq!(fast_hits.load(Ordering::SeqCst), 1);
        // 100+25 (turn1) + 40+10 (subagent) + 200+30 (turn2) = 405
        assert_eq!(last_total_tokens, 405);

        let _ = std::fs::remove_dir_all(&ws);
    }

    #[tokio::test]
    async fn subagent_tool_calls_emit_timeline_and_audit_events() {
        let ws = std::env::temp_dir().join(format!("burl-native-subagent-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::write(ws.join("alpha.txt"), "hello alpha\n").unwrap();

        // Parent calls spawn_subagent; fast model first requests a read_file, then answers.
        let turn1_sse = concat!(
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c3\",\"function\":{\"name\":\"spawn_subagent\",\"arguments\":\"{\\\"task\\\":\\\"summarize alpha\\\"}\"}}]}}]}\n\n",
            "data: {\"usage\":{\"prompt_tokens\":100,\"completion_tokens\":25}}\n\n",
            "data: [DONE]\n\n"
        )
        .to_string();
        let turn2_sse = concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"Result\"}}]}\n\n",
            "data: {\"usage\":{\"prompt_tokens\":200,\"completion_tokens\":30}}\n\n",
            "data: [DONE]\n\n"
        )
        .to_string();

        let subagent_turn1 = json!({
            "choices": [{ "message": {
                "role": "assistant",
                "content": null,
                "tool_calls": [{
                    "id": "s1",
                    "type": "function",
                    "function": { "name": "read_file", "arguments": "{\"path\":\"alpha.txt\"}" }
                }]
            } }],
            "usage": { "prompt_tokens": 40, "completion_tokens": 10 }
        })
        .to_string();
        let subagent_turn2 = json!({
            "choices": [{ "message": { "role": "assistant", "content": "alpha is hello alpha" } }],
            "usage": { "prompt_tokens": 60, "completion_tokens": 10 }
        })
        .to_string();

        let (primary_url, _) = spawn_mock_http(vec![
            (200, "text/event-stream", turn1_sse),
            (200, "text/event-stream", turn2_sse),
        ])
        .await;
        let (fast_url, _fast_hits) = spawn_mock_http(vec![
            (200, "application/json", subagent_turn1),
            (200, "application/json", subagent_turn2),
        ])
        .await;

        let routing = NativeRoutingConfig {
            primary: NativeProviderConfig {
                provider: LlmProvider::OpenAiCompatible,
                base_url: primary_url,
                api_key: "test".into(),
                model: "gpt-4o-mini".into(),
            },
            fallbacks: Vec::new(),
            fast_provider: Some(NativeProviderConfig {
                provider: LlmProvider::OpenAiCompatible,
                base_url: fast_url,
                api_key: "test".into(),
                model: "gpt-4o-mini".into(),
            }),
            max_retries: 1,
            base_backoff_ms: 10,
            compact_threshold_tokens: None,
            system_prompt_profile: Some("default".into()),
            custom_system_prompt: None,
            system_prompt_replace: false,
            thinking_token_budget: None,
            orchestrator_provider: None,
            orchestrator_thinking_token_budget: None,
        };

        let (tx, mut rx) = mpsc::channel(128);
        let (control, _app_rx) = test_control();
        let job = test_job("Summarize alpha");

        run_native_job_with_routing(&job, ws.clone(), None, None, Some(routing), tx, control)
            .await
            .unwrap();

        let mut saw_subagent_started = false;
        let mut saw_subagent_finished = false;
        let mut saw_audit_cmd = false;
        while let Ok(upd) = rx.try_recv() {
            match upd {
                NativeRuntimeUpdate::Event(EventPayload::ToolCallStarted {
                    tool,
                    subagent: Some(task),
                    ..
                }) if tool == "read_file" && task == "summarize alpha" => {
                    saw_subagent_started = true;
                }
                NativeRuntimeUpdate::Event(EventPayload::ToolCallFinished {
                    subagent: Some(task),
                    ..
                }) if task == "summarize alpha" => {
                    saw_subagent_finished = true;
                }
                NativeRuntimeUpdate::AuditCommand(cap)
                    if cap.tool_name == "subagent:read_file"
                        && cap.command.contains("alpha.txt")
                        && cap.approval_outcome == ApprovalOutcome::Auto =>
                {
                    saw_audit_cmd = true;
                }
                _ => {}
            }
        }

        assert!(saw_subagent_started, "expected a timeline ToolCallStarted event for the sub-agent's tool call");
        assert!(saw_subagent_finished, "expected a timeline ToolCallFinished event for the sub-agent's tool call");
        assert!(saw_audit_cmd, "expected an audit command record for the sub-agent's tool call");

        let _ = std::fs::remove_dir_all(&ws);
    }

    #[tokio::test]
    async fn retries_429_and_falls_back_to_secondary_provider() {
        let ws = std::env::temp_dir().join(format!("burl-native-fb-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&ws).unwrap();

        // Primary returns 429 twice -> exhausts retries -> falls back to Anthropic SSE fallback
        let (primary_url, primary_hits) = spawn_mock_http(vec![
            (
                429,
                "application/json",
                r#"{"error":{"message":"rate limited"}}"#.into(),
            ),
            (
                429,
                "application/json",
                r#"{"error":{"message":"still rate limited"}}"#.into(),
            ),
        ])
        .await;

        let anthropic_sse = concat!(
            "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":55}}}\n\n",
            "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Recovered via fallback!\"}}\n\n",
            "data: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":12}}\n\n"
        )
        .to_string();

        let (fallback_url, fallback_hits) =
            spawn_mock_http(vec![(200, "text/event-stream", anthropic_sse)]).await;

        let routing = NativeRoutingConfig {
            primary: NativeProviderConfig {
                provider: LlmProvider::OpenAiCompatible,
                base_url: primary_url,
                api_key: "k1".into(),
                model: "gpt-4o".into(),
            },
            fallbacks: vec![NativeProviderConfig {
                provider: LlmProvider::Anthropic,
                base_url: fallback_url,
                api_key: "k2".into(),
                model: "claude-haiku-3-5".into(),
            }],
            fast_provider: None,
            max_retries: 1,
            base_backoff_ms: 10,
            compact_threshold_tokens: None,
            system_prompt_profile: None,
            custom_system_prompt: None,
            system_prompt_replace: false,
            thinking_token_budget: None,
            orchestrator_provider: None,
            orchestrator_thinking_token_budget: None,
        };

        let (tx, mut rx) = mpsc::channel(128);
        let (control, _app_rx) = test_control();
        let job = test_job("Say hello");

        run_native_job_with_routing(&job, ws.clone(), None, None, Some(routing), tx, control)
            .await
            .unwrap();

        assert_eq!(primary_hits.load(Ordering::SeqCst), 2);
        assert_eq!(fallback_hits.load(Ordering::SeqCst), 1);

        let mut saw_fallback_notice = false;
        let mut streamed = String::new();
        while let Ok(upd) = rx.try_recv() {
            if let NativeRuntimeUpdate::Event(ev) = upd {
                match ev {
                    EventPayload::SystemNotice { message, .. }
                        if message.contains("falling back") =>
                    {
                        saw_fallback_notice = true;
                    }
                    EventPayload::AgentMessageDelta { delta, .. } => streamed.push_str(&delta),
                    _ => {}
                }
            }
        }
        assert!(saw_fallback_notice);
        assert_eq!(streamed, "Recovered via fallback!");

        let _ = std::fs::remove_dir_all(&ws);
    }

    #[tokio::test]
    async fn compacts_long_conversation_history_cleanly() {
        let (sum_url, _) = spawn_mock_http(vec![(
            200,
            "application/json",
            json!({
                "choices": [{ "message": { "role": "assistant", "content": "Concise summary of earlier edits." } }],
                "usage": { "prompt_tokens": 50, "completion_tokens": 15 }
            })
            .to_string(),
        )])
        .await;

        let routing = NativeRoutingConfig::from_primary(NativeProviderConfig {
            provider: LlmProvider::OpenAiCompatible,
            base_url: sum_url,
            api_key: "k".into(),
            model: "gpt-4o-mini".into(),
        });

        let mut messages = vec![NativeMessage {
            role: "user".into(),
            text: Some("Original objective".into()),
            tool_calls: Vec::new(),
            tool_call_id: None,
            tool_name: None,
            is_error: false,
        }];
        let big = "x".repeat(2000);
        for i in 0..10 {
            messages.push(NativeMessage {
                role: "assistant".into(),
                text: Some(format!("step {i} {big}")),
                tool_calls: Vec::new(),
                tool_call_id: None,
                tool_name: None,
                is_error: false,
            });
            messages.push(NativeMessage {
                role: "user".into(),
                text: Some(format!("reply {i}")),
                tool_calls: Vec::new(),
                tool_call_id: None,
                tool_name: None,
                is_error: false,
            });
        }

        let mut cp = NativeCheckpoint {
            provider: LlmProvider::OpenAiCompatible,
            model: "gpt-4o-mini".into(),
            turn: 10,
            total_input_tokens: 0,
            total_output_tokens: 0,
            estimated_cost_usd: None,
            messages,
        };

        let (tx, mut rx) = mpsc::channel(32);
        let cancel = CancellationToken::new();
        burl_core::init_tls_provider();
        let client = reqwest::Client::new();

        maybe_compact_history(&client, &routing, &mut cp, 1000, &tx, &cancel).await;

        assert!(cp.messages.len() < 12);
        assert_eq!(cp.messages[0].text.as_deref(), Some("Original objective"));
        assert!(cp.messages[1]
            .text
            .as_deref()
            .unwrap_or("")
            .contains("Concise summary of earlier edits."));
        let mut saw_notice = false;
        while let Ok(upd) = rx.try_recv() {
            if let NativeRuntimeUpdate::Event(EventPayload::SystemNotice { message, .. }) = upd {
                if message.contains("Compacted conversation context") {
                    saw_notice = true;
                }
            }
        }
        assert!(saw_notice);
    }

    #[tokio::test]
    async fn runs_beyond_30_turns_when_max_turns_is_none_and_enforces_explicit_limit() {
        let ws = std::env::temp_dir().join(format!("burl-native-turns-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::write(ws.join("hello.txt"), "hi\n").unwrap();

        let tool_turn_resp = |i: usize| {
            let body = serde_json::json!({
                "choices": [{
                    "message": {
                        "role": "assistant",
                        "content": "",
                        "tool_calls": [{
                            "id": format!("call_{i}"),
                            "type": "function",
                            "function": {
                                "name": "write_file",
                                "arguments": serde_json::json!({
                                    "path": format!("step_{i}.txt"),
                                    "content": format!("step {i}\n")
                                }).to_string()
                            }
                        }]
                    },
                    "finish_reason": "tool_calls"
                }],
                "usage": { "prompt_tokens": 10, "completion_tokens": 5 }
            })
            .to_string();
            (200u16, "application/json", body)
        };
        let final_resp = (
            200u16,
            "application/json",
            serde_json::json!({
                "choices": [{
                    "message": { "role": "assistant", "content": "Finished after 33 turns." },
                    "finish_reason": "stop"
                }],
                "usage": { "prompt_tokens": 10, "completion_tokens": 5 }
            })
            .to_string(),
        );

        // 1. Default max_turns = None runs past the old 30-turn cap cleanly
        let mut responses: Vec<_> = (0..32).map(tool_turn_resp).collect();
        responses.push(final_resp.clone());
        let (base_url, calls) = spawn_mock_http(responses).await;
        let routing = NativeRoutingConfig {
            primary: NativeProviderConfig {
                provider: LlmProvider::OpenAiCompatible,
                base_url,
                api_key: "test".into(),
                model: "test-model".into(),
            },
            fallbacks: Vec::new(),
            fast_provider: None,
            max_retries: 0,
            base_backoff_ms: 1,
            compact_threshold_tokens: Some(1_000_000),
            system_prompt_profile: None,
            custom_system_prompt: None,
            system_prompt_replace: false,
            thinking_token_budget: None,
            orchestrator_provider: None,
            orchestrator_thinking_token_budget: None,
        };

        let mut job = test_job("Run 33 turns");
        job.max_turns = None;
        let (tx, mut rx) = mpsc::channel(256);
        let drain = tokio::spawn(async move { while rx.recv().await.is_some() {} });
        let (ctrl, _app_rx) = test_control();
        run_native_job_with_routing(&job, ws.clone(), None, None, Some(routing), tx, ctrl)
            .await
            .expect("unlimited default max_turns should run 33 turns without failing");
        let _ = drain.await;
        assert_eq!(calls.load(Ordering::SeqCst), 33);

        // 2. Explicit max_turns = Some(2) still enforces the budget
        let limited_responses = vec![tool_turn_resp(0), tool_turn_resp(1), final_resp];
        let (lim_url, lim_calls) = spawn_mock_http(limited_responses).await;
        let lim_routing = NativeRoutingConfig {
            primary: NativeProviderConfig {
                provider: LlmProvider::OpenAiCompatible,
                base_url: lim_url,
                api_key: "test".into(),
                model: "test-model".into(),
            },
            fallbacks: Vec::new(),
            fast_provider: None,
            max_retries: 0,
            base_backoff_ms: 1,
            compact_threshold_tokens: Some(1_000_000),
            system_prompt_profile: None,
            custom_system_prompt: None,
            system_prompt_replace: false,
            thinking_token_budget: None,
            orchestrator_provider: None,
            orchestrator_thinking_token_budget: None,
        };
        let mut lim_job = test_job("Run limited turns");
        lim_job.max_turns = Some(2);
        let (tx2, mut rx2) = mpsc::channel(64);
        let drain2 = tokio::spawn(async move { while rx2.recv().await.is_some() {} });
        let (ctrl2, _app_rx2) = test_control();
        let err = run_native_job_with_routing(
            &lim_job,
            ws.clone(),
            None,
            None,
            Some(lim_routing),
            tx2,
            ctrl2,
        )
        .await
        .expect_err("explicit max_turns=2 should stop at 2 turns");
        let _ = drain2.await;
        assert!(err.to_string().contains("Turn budget reached (2/2 turns)"));
        assert_eq!(lim_calls.load(Ordering::SeqCst), 2);

        let _ = std::fs::remove_dir_all(&ws);
    }

    #[test]
    fn event_payload_back_compat_and_expanded_model_pricing() {
        // Legacy ToolCallStarted/ToolCallFinished JSON without `subagent` deserializes cleanly
        let legacy_start = r#"{"kind":"tool_call_started","call_id":"c1","tool":"read_file","input":{"path":"a.rs"}}"#;
        let parsed_start: EventPayload = serde_json::from_str(legacy_start).unwrap();
        assert!(matches!(
            parsed_start,
            EventPayload::ToolCallStarted { subagent: None, .. }
        ));

        let legacy_finish = r#"{"kind":"tool_call_finished","call_id":"c1","tool":"read_file","output":"ok","is_error":false}"#;
        let parsed_finish: EventPayload = serde_json::from_str(legacy_finish).unwrap();
        assert!(matches!(
            parsed_finish,
            EventPayload::ToolCallFinished { subagent: None, .. }
        ));

        // Expanded pricing covers Claude 3.7/3.5/4, GPT-5, o3/o4, Gemini, DeepSeek, and OpenRouter prefixes
        for model in [
            "claude-3-7-sonnet-20250219",
            "claude-3-5-haiku-20241022",
            "anthropic/claude-opus-4",
            "gpt-5",
            "openai/gpt-5-mini",
            "o3-mini",
            "gemini-2.5-pro",
            "google/gemini-2.5-flash",
            "deepseek/deepseek-r1",
        ] {
            assert!(
                estimate_cost_usd(model, 1000, 500).is_some(),
                "expected pricing estimate for {model}"
            );
        }
    }

    #[tokio::test]
    async fn native_agent_forwards_thinking_token_budget_to_openai_and_anthropic() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        async fn spawn_capture_server(response_body: &'static str) -> (String, tokio::sync::oneshot::Receiver<Value>) {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let (tx, rx) = tokio::sync::oneshot::channel();
            tokio::spawn(async move {
                if let Ok((mut stream, _)) = listener.accept().await {
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 4096];
                    let mut header_end = None;
                    let mut content_len = 0usize;
                    loop {
                        let n = stream.read(&mut tmp).await.unwrap_or(0);
                        if n == 0 {
                            break;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                        if header_end.is_none() {
                            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                                header_end = Some(pos + 4);
                                let hdr = String::from_utf8_lossy(&buf[..pos]);
                                for line in hdr.lines() {
                                    if let Some((k, v)) = line.split_once(':') {
                                        if k.eq_ignore_ascii_case("content-length") {
                                            content_len = v.trim().parse().unwrap_or(0);
                                        }
                                    }
                                }
                            }
                        }
                        if let Some(end) = header_end {
                            if buf.len() >= end + content_len {
                                break;
                            }
                        }
                    }
                    let body = header_end
                        .map(|end| &buf[end..buf.len().min(end + content_len)])
                        .unwrap_or(&[]);
                    let parsed: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
                    let _ = tx.send(parsed);
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        response_body.len(),
                        response_body
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                }
            });
            (format!("http://{addr}"), rx)
        }

        let ws = std::env::temp_dir().join(format!("burl-native-think-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&ws).unwrap();

        // 1. OpenAI-compatible (e.g. vLLM) receives `thinking_token_budget`
        let oai_resp = r#"{"choices":[{"message":{"role":"assistant","content":"Done"}}],"usage":{"prompt_tokens":10,"completion_tokens":5}}"#;
        let (oai_url, oai_body_rx) = spawn_capture_server(oai_resp).await;
        let mut oai_job = test_job("Think briefly");
        oai_job.thinking_token_budget = Some(4096);
        let oai_routing = NativeRoutingConfig::from_primary(NativeProviderConfig {
            provider: LlmProvider::OpenAiCompatible,
            base_url: oai_url,
            api_key: "test".into(),
            model: "nemochonk".into(),
        });
        let (tx, mut rx) = mpsc::channel(64);
        let drain = tokio::spawn(async move { while rx.recv().await.is_some() {} });
        let (ctrl, _app_rx) = test_control();
        run_native_job_with_routing(&oai_job, ws.clone(), None, None, Some(oai_routing), tx, ctrl)
            .await
            .unwrap();
        let _ = drain.await;
        let oai_body = oai_body_rx.await.unwrap();
        assert_eq!(oai_body["thinking_token_budget"], json!(4096));

        // 2. Anthropic Messages API receives `thinking: { type: "enabled", budget_tokens }` and raised `max_tokens`
        let anth_resp = r#"{"content":[{"type":"text","text":"Done"}],"usage":{"input_tokens":10,"output_tokens":5}}"#;
        let (anth_url, anth_body_rx) = spawn_capture_server(anth_resp).await;
        let mut anth_job = test_job("Think briefly");
        anth_job.thinking_token_budget = Some(6000);
        let anth_routing = NativeRoutingConfig::from_primary(NativeProviderConfig {
            provider: LlmProvider::Anthropic,
            base_url: anth_url,
            api_key: "test".into(),
            model: "claude-sonnet-4-20250514".into(),
        });
        let (tx2, mut rx2) = mpsc::channel(64);
        let drain2 = tokio::spawn(async move { while rx2.recv().await.is_some() {} });
        let (ctrl2, _app_rx2) = test_control();
        run_native_job_with_routing(&anth_job, ws.clone(), None, None, Some(anth_routing), tx2, ctrl2)
            .await
            .unwrap();
        let _ = drain2.await;
        let anth_body = anth_body_rx.await.unwrap();
        assert_eq!(
            anth_body["thinking"],
            json!({ "type": "enabled", "budget_tokens": 6000 })
        );
        assert_eq!(anth_body["max_tokens"], json!(10096));

        let _ = std::fs::remove_dir_all(&ws);
    }

    #[tokio::test]
    async fn orchestrator_updates_plan_delegates_to_worker_and_audits_file_edits() {
        let ws = std::env::temp_dir().join(format!("burl-native-orch-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&ws).unwrap();

        // Orchestrator Turn 1: publishes plan via `update_plan` and delegates edit via `delegate_worker`
        let orch_turn1 = json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": "Planning and delegating to worker.",
                    "tool_calls": [
                        {
                            "id": "orch_c1",
                            "type": "function",
                            "function": {
                                "name": "update_plan",
                                "arguments": json!({
                                    "entries": [
                                        { "content": "Create hello.txt", "status": "in_progress" },
                                        { "content": "Review changes", "status": "pending" }
                                    ]
                                }).to_string()
                            }
                        },
                        {
                            "id": "orch_c2",
                            "type": "function",
                            "function": {
                                "name": "delegate_worker",
                                "arguments": json!({
                                    "task": "Create hello.txt with greeting",
                                    "files": ["hello.txt"]
                                }).to_string()
                            }
                        }
                    ]
                }
            }],
            "usage": { "prompt_tokens": 120, "completion_tokens": 40 }
        })
        .to_string();
        // Orchestrator Turn 2: marks plan complete and finishes
        let orch_turn2 = json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": "Worker created hello.txt and everything looks good."
                }
            }],
            "usage": { "prompt_tokens": 180, "completion_tokens": 20 }
        })
        .to_string();

        // Worker Turn 1: writes hello.txt
        let worker_turn1 = json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [{
                        "id": "wrk_c1",
                        "type": "function",
                        "function": {
                            "name": "write_file",
                            "arguments": json!({
                                "path": "hello.txt",
                                "content": "hello from worker\n"
                            }).to_string()
                        }
                    }]
                }
            }],
            "usage": { "prompt_tokens": 80, "completion_tokens": 30 }
        })
        .to_string();
        // Worker Turn 2: reports completion back to orchestrator
        let worker_turn2 = json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": "Created hello.txt successfully."
                }
            }],
            "usage": { "prompt_tokens": 90, "completion_tokens": 15 }
        })
        .to_string();

        let (orch_url, orch_hits) = spawn_mock_http(vec![
            (200, "application/json", orch_turn1),
            (200, "application/json", orch_turn2),
        ])
        .await;
        let (worker_url, worker_hits) = spawn_mock_http(vec![
            (200, "application/json", worker_turn1),
            (200, "application/json", worker_turn2),
        ])
        .await;

        let mut routing = NativeRoutingConfig::from_primary(NativeProviderConfig {
            provider: LlmProvider::OpenAiCompatible,
            base_url: worker_url,
            api_key: "test".into(),
            model: "worker-local-7b".into(),
        });
        routing.orchestrator_provider = Some(NativeProviderConfig {
            provider: LlmProvider::OpenAiCompatible,
            base_url: orch_url,
            api_key: "test".into(),
            model: "orchestrator-pro".into(),
        });
        routing.thinking_token_budget = Some(4096);
        routing.orchestrator_thinking_token_budget = Some(16384);

        // Verify per-role routing helper budgets
        assert_eq!(routing.for_orchestrator().thinking_token_budget, Some(16384));
        assert_eq!(routing.for_worker().thinking_token_budget, Some(4096));

        let (tx, mut rx) = mpsc::channel(128);
        let (control, _app_rx) = test_control();
        let job = test_job("Create hello.txt");

        run_native_job_with_routing(&job, ws.clone(), None, None, Some(routing), tx, control)
            .await
            .unwrap();

        assert_eq!(orch_hits.load(Ordering::SeqCst), 2);
        assert_eq!(worker_hits.load(Ordering::SeqCst), 2);
        assert_eq!(
            std::fs::read_to_string(ws.join("hello.txt")).unwrap(),
            "hello from worker\n"
        );

        let mut saw_plan = false;
        let mut saw_worker_tool = false;
        let mut saw_worker_audit = false;
        let mut last_total_tokens = 0u64;
        while let Ok(upd) = rx.try_recv() {
            match upd {
                NativeRuntimeUpdate::Event(EventPayload::PlanUpdated { entries })
                    if entries.len() == 2 && entries[0].content == "Create hello.txt" =>
                {
                    saw_plan = true;
                }
                NativeRuntimeUpdate::Event(EventPayload::ToolCallStarted {
                    tool,
                    subagent: Some(label),
                    ..
                }) if tool == "write_file" && label.starts_with("worker:") => {
                    saw_worker_tool = true;
                }
                NativeRuntimeUpdate::Event(EventPayload::UsageUpdated { total_tokens, .. }) => {
                    last_total_tokens = total_tokens;
                }
                NativeRuntimeUpdate::AuditFileChange(fc)
                    if fc.path == "hello.txt" && fc.source == "worker:tool:write_file" =>
                {
                    saw_worker_audit = true;
                }
                _ => {}
            }
        }

        assert!(saw_plan, "expected PlanUpdated event from orchestrator");
        assert!(saw_worker_tool, "expected worker write_file timeline event");
        assert!(saw_worker_audit, "expected worker AuditFileChange event");
        // (120+40) + (80+30) + (90+15) + (180+20) = 575
        assert_eq!(last_total_tokens, 575);

        let _ = std::fs::remove_dir_all(&ws);
    }

    #[tokio::test]
    async fn audits_top_level_read_only_tools_diagnostics_and_normalizes_file_paths() {
        let ws = std::env::temp_dir().join(format!("burl-native-audit-ro-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::write(ws.join("notes.txt"), "secret-ish body line\n").unwrap();

        let turn1 = json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [
                        {
                            "id": "ro_1",
                            "type": "function",
                            "function": {
                                "name": "read_file",
                                "arguments": json!({ "path": "notes.txt" }).to_string()
                            }
                        },
                        {
                            "id": "wr_1",
                            "type": "function",
                            "function": {
                                "name": "write_file",
                                "arguments": json!({
                                    "path": "./nested/out.txt",
                                    "content": "hello normalized\n"
                                }).to_string()
                            }
                        },
                        {
                            "id": "dg_1",
                            "type": "function",
                            "function": {
                                "name": "get_diagnostics",
                                "arguments": json!({ "path": "nested" }).to_string()
                            }
                        }
                    ]
                }
            }],
            "usage": { "prompt_tokens": 100, "completion_tokens": 40 }
        })
        .to_string();
        let turn2 = json!({
            "choices": [{ "message": { "role": "assistant", "content": "Done." } }],
            "usage": { "prompt_tokens": 120, "completion_tokens": 10 }
        })
        .to_string();

        let (base_url, _) = spawn_mock_http(vec![
            (200, "application/json", turn1),
            (200, "application/json", turn2),
        ])
        .await;
        let routing = NativeRoutingConfig::from_primary(NativeProviderConfig {
            provider: LlmProvider::OpenAiCompatible,
            base_url,
            api_key: "test".into(),
            model: "nemochonk".into(),
        });
        let (tx, mut rx) = mpsc::channel(128);
        let (control, _app_rx) = test_control();
        let job = test_job("Inspect, edit, and run diagnostics");

        run_native_job_with_routing(&job, ws.clone(), None, None, Some(routing), tx, control)
            .await
            .unwrap();

        let mut saw_read_audit = false;
        let mut saw_diag_audit = false;
        let mut saw_normalized_file_audit = false;
        while let Ok(upd) = rx.try_recv() {
            match upd {
                NativeRuntimeUpdate::AuditCommand(cmd) if cmd.tool_name == "read_file" => {
                    assert_eq!(cmd.command, "read_file notes.txt");
                    assert_eq!(cmd.exit_code, Some(0));
                    // Raw file body must not be dumped into the audit ledger excerpt
                    assert!(
                        cmd.output_excerpt
                            .as_deref()
                            .is_some_and(|e| e.starts_with("[read_file:") && !e.contains("secret-ish")),
                        "unexpected read_file audit excerpt: {:?}",
                        cmd.output_excerpt
                    );
                    saw_read_audit = true;
                }
                NativeRuntimeUpdate::AuditCommand(cmd) if cmd.tool_name == "get_diagnostics" => {
                    assert_eq!(cmd.command, "get_diagnostics nested");
                    saw_diag_audit = true;
                }
                NativeRuntimeUpdate::AuditFileChange(fc)
                    if fc.source == "tool:write_file" && fc.path == "nested/out.txt" =>
                {
                    saw_normalized_file_audit = true;
                }
                _ => {}
            }
        }

        assert!(saw_read_audit, "expected top-level read_file AuditCommand");
        assert!(saw_diag_audit, "expected get_diagnostics AuditCommand");
        assert!(
            saw_normalized_file_audit,
            "expected normalized repo-relative path 'nested/out.txt' in AuditFileChange"
        );

        let _ = std::fs::remove_dir_all(&ws);
    }

    #[tokio::test]
    async fn audits_worker_read_only_tools_delegate_worker_and_preserves_partial_worker_tokens() {
        let ws = std::env::temp_dir().join(format!("burl-native-wrk-audit-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::write(ws.join("src.txt"), "initial\n").unwrap();

        let orch_turn1 = json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": "Delegating.",
                    "tool_calls": [{
                        "id": "orch_1",
                        "type": "function",
                        "function": {
                            "name": "delegate_worker",
                            "arguments": json!({
                                "task": "Inspect src.txt",
                                "files": ["src.txt"]
                            }).to_string()
                        }
                    }]
                }
            }],
            "usage": { "prompt_tokens": 100, "completion_tokens": 20 }
        })
        .to_string();
        let orch_turn2 = json!({
            "choices": [{ "message": { "role": "assistant", "content": "Handled worker error." } }],
            "usage": { "prompt_tokens": 150, "completion_tokens": 15 }
        })
        .to_string();

        // Worker turn 1 calls read_file, then turn 2 fails with a non-retryable 400.
        // Turn 1's tokens (75+25=100) must still be rolled up into UsageUpdated!
        let worker_turn1 = json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [{
                        "id": "w_ro_1",
                        "type": "function",
                        "function": {
                            "name": "read_file",
                            "arguments": json!({ "path": "src.txt" }).to_string()
                        }
                    }]
                }
            }],
            "usage": { "prompt_tokens": 75, "completion_tokens": 25 }
        })
        .to_string();

        let (orch_url, _) = spawn_mock_http(vec![
            (200, "application/json", orch_turn1),
            (200, "application/json", orch_turn2),
        ])
        .await;
        let (worker_url, _) = spawn_mock_http(vec![
            (200, "application/json", worker_turn1),
            (400, "application/json", r#"{"error":{"message":"bad request"}}"#.into()),
        ])
        .await;

        let mut routing = NativeRoutingConfig::from_primary(NativeProviderConfig {
            provider: LlmProvider::OpenAiCompatible,
            base_url: worker_url,
            api_key: "test".into(),
            model: "nemochonk".into(),
        });
        routing.max_retries = 0;
        routing.orchestrator_provider = Some(NativeProviderConfig {
            provider: LlmProvider::OpenAiCompatible,
            base_url: orch_url,
            api_key: "test".into(),
            model: "orchestrator-pro".into(),
        });

        let (tx, mut rx) = mpsc::channel(128);
        let (control, _app_rx) = test_control();
        let job = test_job("Inspect src.txt");

        run_native_job_with_routing(&job, ws.clone(), None, None, Some(routing), tx, control)
            .await
            .unwrap();

        let mut saw_worker_read_audit = false;
        let mut saw_delegate_audit = false;
        let mut usage_totals = Vec::new();
        while let Ok(upd) = rx.try_recv() {
            match upd {
                NativeRuntimeUpdate::AuditCommand(cmd) if cmd.tool_name == "worker:read_file" => {
                    assert_eq!(cmd.command, "read_file src.txt");
                    saw_worker_read_audit = true;
                }
                NativeRuntimeUpdate::AuditCommand(cmd) if cmd.tool_name == "delegate_worker" => {
                    assert!(cmd.command.contains("Inspect src.txt"));
                    assert_eq!(cmd.exit_code, Some(1));
                    saw_delegate_audit = true;
                }
                NativeRuntimeUpdate::Event(EventPayload::UsageUpdated { total_tokens, .. }) => {
                    usage_totals.push(total_tokens);
                }
                _ => {}
            }
        }

        assert!(saw_worker_read_audit, "expected worker:read_file AuditCommand");
        assert!(saw_delegate_audit, "expected delegate_worker AuditCommand");
        // Orch T1 (120) -> Worker T1 live (220) -> Orch T2 (385), preserving Worker T1 despite T2 error
        assert_eq!(usage_totals, vec![120, 220, 385]);

        let _ = std::fs::remove_dir_all(&ws);
    }

    #[tokio::test]
    async fn counts_tokens_across_openai_usage_variants_and_sse_without_usage() {
        // 1. Unit tests for OpenAI-compatible usage extractor variants
        assert_eq!(
            extract_openai_usage_from_value(&json!({
                "usage": { "input_tokens": 300, "output_tokens": 75 }
            })),
            (300, 75)
        );
        assert_eq!(
            extract_openai_usage_from_value(&json!({
                "usage": { "prompt_tokens": 200, "total_tokens": 260 }
            })),
            (200, 60)
        );
        assert_eq!(
            extract_openai_usage_from_value(&json!({
                "timings": { "prompt_n": 412, "predicted_n": 88 }
            })),
            (412, 88)
        );
        assert_eq!(
            extract_openai_usage_from_value(&json!({
                "prompt_eval_count": 510.0,
                "eval_count": 90.0
            })),
            (510, 90)
        );

        // 2. End-to-end streaming SSE without any `usage` field (e.g. local vLLM/llama.cpp/Ollama
        // ignoring `stream_options.include_usage`) falls back to non-zero token estimation.
        let ws = std::env::temp_dir().join(format!("burl-native-sse-nousage-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&ws).unwrap();

        let sse_no_usage = concat!(
            "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"Thinking through the problem carefully...\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"Here is the final answer from nemochonk.\"}}]}\n\n",
            "data: [DONE]\n\n"
        )
        .to_string();

        let (base_url, _) =
            spawn_mock_http(vec![(200, "text/event-stream", sse_no_usage)]).await;
        let routing = NativeRoutingConfig::from_primary(NativeProviderConfig {
            provider: LlmProvider::OpenAiCompatible,
            base_url,
            api_key: "test".into(),
            model: "nemochonk".into(),
        });

        let (tx, mut rx) = mpsc::channel(64);
        let (control, _app_rx) = test_control();
        let job = test_job("Explain how the audit trail works");

        run_native_job_with_routing(&job, ws.clone(), None, None, Some(routing), tx, control)
            .await
            .unwrap();

        let mut seen_usage: Option<(u64, u64, u64)> = None;
        while let Ok(upd) = rx.try_recv() {
            if let NativeRuntimeUpdate::Event(EventPayload::UsageUpdated {
                input_tokens,
                output_tokens,
                total_tokens,
                ..
            }) = upd
            {
                seen_usage = Some((input_tokens, output_tokens, total_tokens));
            }
        }

        let (in_tok, out_tok, total_tok) =
            seen_usage.expect("expected UsageUpdated even when SSE omits usage");
        assert!(in_tok > 0, "expected estimated input_tokens > 0, got {in_tok}");
        assert!(out_tok > 0, "expected estimated output_tokens > 0, got {out_tok}");
        assert_eq!(total_tok, in_tok + out_tok);

        let _ = std::fs::remove_dir_all(&ws);
    }

    #[tokio::test]
    async fn extracts_inline_think_tags_in_sse_json_and_worker_turns() {
        // 1. Complete JSON helper handles <think>...</think>, <thought>...</thought>, and unopened </think>
        let (txt, th) = split_inline_think_tags(
            Some("<think>Plan step 1\nPlan step 2</think>\nFinal answer.".into()),
            None,
        );
        assert_eq!(th.as_deref(), Some("Plan step 1\nPlan step 2"));
        assert_eq!(txt.as_deref(), Some("Final answer."));

        let (txt2, th2) = split_inline_think_tags(
            Some("Template-prefilled reasoning\n</think>\nVisible reply.".into()),
            None,
        );
        assert_eq!(th2.as_deref(), Some("Template-prefilled reasoning"));
        assert_eq!(txt2.as_deref(), Some("Visible reply."));

        // 2. Streaming SSE splits `<think>...</think>` even when tags cross chunk boundaries,
        // emitting Thinking BEFORE the streamed assistant answer deltas without leaking `<think>` text!
        let ws = std::env::temp_dir().join(format!("burl-native-think-tags-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&ws).unwrap();

        let chunked_sse = concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"<thi\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"nk>Checking audit \"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"trail</thi\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"nk>\\nHere is \"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"the answer.\"}}]}\n\n",
            "data: {\"usage\":{\"prompt_tokens\":80,\"completion_tokens\":30}}\n\n",
            "data: [DONE]\n\n"
        )
        .to_string();

        let (base_url, _) =
            spawn_mock_http(vec![(200, "text/event-stream", chunked_sse)]).await;
        let routing = NativeRoutingConfig::from_primary(NativeProviderConfig {
            provider: LlmProvider::OpenAiCompatible,
            base_url,
            api_key: "test".into(),
            model: "nemochonk".into(),
        });

        let (tx, mut rx) = mpsc::channel(64);
        let (control, _app_rx) = test_control();
        let job = test_job("Summarize findings");

        run_native_job_with_routing(&job, ws.clone(), None, None, Some(routing), tx, control)
            .await
            .unwrap();

        let mut order: Vec<&'static str> = Vec::new();
        let mut thinking_texts = Vec::new();
        let mut streamed_answer = String::new();
        while let Ok(upd) = rx.try_recv() {
            match upd {
                NativeRuntimeUpdate::Event(EventPayload::Thinking { text }) => {
                    order.push("thinking");
                    thinking_texts.push(text);
                }
                NativeRuntimeUpdate::Event(EventPayload::AgentMessageDelta { delta, .. }) => {
                    order.push("delta");
                    streamed_answer.push_str(&delta);
                }
                _ => {}
            }
        }

        assert_eq!(thinking_texts, vec!["Checking audit trail"]);
        assert_eq!(streamed_answer, "Here is the answer.");
        assert_eq!(
            order.first().copied(),
            Some("thinking"),
            "expected Thinking event to precede streamed answer deltas: {order:?}"
        );

        let _ = std::fs::remove_dir_all(&ws);
    }

    #[test]
    fn resolves_llm_read_timeout_from_env_and_supports_disable() {
        let mut env = std::collections::HashMap::new();
        assert_eq!(
            resolve_llm_read_timeout(&env),
            Some(Duration::from_secs(DEFAULT_LLM_READ_TIMEOUT_SECS))
        );

        env.insert("BURL_LLM_TIMEOUT_SECS".into(), "900".into());
        assert_eq!(resolve_llm_read_timeout(&env), Some(Duration::from_secs(900)));

        env.insert("BURL_LLM_READ_TIMEOUT_SECS".into(), "0".into());
        assert_eq!(resolve_llm_read_timeout(&env), None);

        env.insert("BURL_LLM_READ_TIMEOUT_SECS".into(), "3".into());
        assert_eq!(resolve_llm_read_timeout(&env), Some(Duration::from_secs(10)));
    }

    #[tokio::test]
    async fn call_openai_sends_x_bf_vk_header_for_bifrost_provider() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_task = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 8192];
            let n = sock.read(&mut buf).await.unwrap();
            let req_text = String::from_utf8_lossy(&buf[..n]).to_string();
            let has_vk = req_text
                .lines()
                .any(|l| l.to_ascii_lowercase().starts_with("x-bf-vk: sk-bf-agent-key"));
            let has_auth = req_text
                .lines()
                .any(|l| l.to_ascii_lowercase().starts_with("authorization:"));
            assert!(has_vk, "expected x-bf-vk header in request:\n{req_text}");
            assert!(!has_auth, "unexpected Authorization header for Bifrost:\n{req_text}");
            assert!(
                req_text.contains("paddock/nemochonk-nano-95b-a7b"),
                "expected Bifrost prefixed model in body:\n{req_text}"
            );
            let body = r#"{"choices":[{"message":{"role":"assistant","content":"OK"}}],"usage":{"prompt_tokens":10,"completion_tokens":2}}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
        });

        burl_core::init_tls_provider();
        let client = reqwest::Client::new();
        let cfg = NativeProviderConfig {
            provider: LlmProvider::Bifrost,
            base_url: format!("http://{addr}/v1"),
            api_key: "sk-bf-agent-key".into(),
            model: "paddock/nemochonk-nano-95b-a7b".into(),
        };
        let turn = call_openai(
            &client,
            &cfg,
            "You are a test.",
            &[NativeMessage::user("hi")],
            &[],
            None,
            None,
        )
        .await
        .unwrap_or_else(|e| panic!("call_openai failed: {}", e.message()));
        server_task.await.unwrap();
        assert_eq!(turn.text.as_deref(), Some("OK"));
    }

    #[test]
    fn build_system_prompt_supports_profiles_append_and_replace() {
        let ws = Path::new("/tmp/ws-test");
        let mut routing = NativeRoutingConfig::from_primary(NativeProviderConfig {
            provider: LlmProvider::OpenAiCompatible,
            base_url: "http://localhost".into(),
            api_key: "k".into(),
            model: "test-model".into(),
        });
        routing.system_prompt_profile = Some("default".into());
        routing.custom_system_prompt = None;
        routing.system_prompt_replace = false;

        let default_p = build_system_prompt(ws, &routing, None);
        assert!(default_p.contains("## Anti-Spinning Rules"));
        assert!(default_p.contains("Workspace root: /tmp/ws-test"));

        routing.custom_system_prompt = Some("Always run cargo fmt.".into());
        let appended = build_system_prompt(ws, &routing, None);
        assert!(appended.contains("## Anti-Spinning Rules"));
        assert!(appended.contains("## Custom Instructions\nAlways run cargo fmt."));

        routing.system_prompt_replace = true;
        let proj = ("AGENTS.md".to_string(), "Repo rule 1".to_string());
        let replaced = build_system_prompt(ws, &routing, Some(&proj));
        assert!(!replaced.contains("## Anti-Spinning Rules"));
        assert!(replaced.starts_with("Always run cargo fmt."));
        assert!(replaced.contains("Workspace root: /tmp/ws-test"));
        assert!(replaced.contains("## Project Instructions (AGENTS.md)\nRepo rule 1"));
        assert!(!replaced.contains("## Custom Instructions"));

        assert_eq!(builtin_system_prompt_profiles().len(), 4);
    }

    #[test]
    fn loop_guard_detects_oscillations_consecutive_errors_and_readonly_spin() {
        let mk = |name: &str, input: serde_json::Value| NativeToolCall {
            id: "c".into(),
            name: name.into(),
            input,
        };

        // 1. Period-2 oscillation: A -> B -> A -> B nudges then stops
        let mut guard = LoopGuardState::new();
        let a = vec![mk("read_file", json!({ "path": "a.rs" }))];
        let b = vec![mk(
            "edit_file",
            json!({ "path": "a.rs", "old_text": "x", "new_text": "y" }),
        )];
        assert_eq!(guard.record_turn(&a, false), LoopGuardAction::Continue);
        assert_eq!(guard.record_turn(&b, false), LoopGuardAction::Continue);
        assert_eq!(guard.record_turn(&a, false), LoopGuardAction::Continue);
        assert_eq!(guard.record_turn(&b, false), LoopGuardAction::Continue); // streak=1
        assert!(matches!(
            guard.record_turn(&a, false),
            LoopGuardAction::Nudge(_)
        )); // streak=2
        assert_eq!(guard.record_turn(&b, false), LoopGuardAction::Continue); // streak=3
        assert!(matches!(
            guard.record_turn(&a, false),
            LoopGuardAction::Stop(_)
        )); // streak=4

        // 2. Consecutive all-error turns with varying inputs nudge at 3, stop at 6
        let mut err_guard = LoopGuardState::new();
        for i in 1..=6 {
            let call = vec![mk(
                "run_command",
                json!({ "command": format!("cargo test case_{i}") }),
            )];
            let act = err_guard.record_turn(&call, true);
            match i {
                3 => assert!(matches!(act, LoopGuardAction::Nudge(_)), "turn {i}: {act:?}"),
                6 => assert!(matches!(act, LoopGuardAction::Stop(_)), "turn {i}: {act:?}"),
                _ => assert_eq!(act, LoopGuardAction::Continue, "turn {i}: {act:?}"),
            }
        }

        // 3. Repeated reads of the same file during a read-only streak trigger a nudge at count=3
        let mut ro_guard = LoopGuardState::new();
        let r1 = vec![mk("read_file", json!({ "path": "src/main.rs" }))];
        let r2 = vec![mk("grep_search", json!({ "query": "foo" }))];
        let r3 = vec![mk("list_dir", json!({ "path": "." }))];
        assert_eq!(ro_guard.record_turn(&r1, false), LoopGuardAction::Continue);
        assert_eq!(ro_guard.record_turn(&r2, false), LoopGuardAction::Continue);
        assert_eq!(ro_guard.record_turn(&r1, false), LoopGuardAction::Continue);
        assert_eq!(ro_guard.record_turn(&r3, false), LoopGuardAction::Continue);
        assert!(matches!(
            ro_guard.record_turn(&r1, false),
            LoopGuardAction::Nudge(_)
        ));
    }

    #[tokio::test]
    async fn cloud_providers_url_normalization_sigv4_and_bedrock_converse_work() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        assert_eq!(
            normalize_bedrock_base_url("us-west-2"),
            "https://bedrock-runtime.us-west-2.amazonaws.com"
        );
        assert_eq!(
            extract_bedrock_region("https://bedrock-runtime.eu-central-1.amazonaws.com"),
            "eu-central-1"
        );
        assert_eq!(
            normalize_vertex_base_url("projects/my-proj/locations/us-central1"),
            "https://us-central1-aiplatform.googleapis.com/v1beta1/projects/my-proj/locations/us-central1/endpoints/openapi"
        );
        assert_eq!(
            normalize_vertex_base_url("projects/my-proj/locations/global"),
            "https://aiplatform.googleapis.com/v1beta1/projects/my-proj/locations/global/endpoints/openapi"
        );
        assert_eq!(
            build_azure_chat_url("https://myres.services.ai.azure.com/openai/v1", "gpt-4o"),
            "https://myres.services.ai.azure.com/openai/v1/chat/completions"
        );
        assert_eq!(
            build_azure_chat_url("https://myres.openai.azure.com", "my-deploy"),
            "https://myres.openai.azure.com/openai/deployments/my-deploy/chat/completions?api-version=2024-10-21"
        );
        assert_eq!(
            parse_aws_sigv4_credentials("AKIAIOSFODNN7EXAMPLE:wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY:sess123"),
            Some((
                "AKIAIOSFODNN7EXAMPLE",
                "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
                Some("sess123")
            ))
        );
        assert_eq!(parse_aws_sigv4_credentials("ABSKbedrock-api-key-123"), None);

        // Deterministic AWS SigV4 signature verification
        let hdrs = sign_aws_sigv4_at(
            "POST",
            "https://bedrock-runtime.us-east-1.amazonaws.com/model/anthropic.claude-sonnet-4-20250514-v1%3A0/converse",
            "us-east-1",
            "bedrock",
            "AKIAEXAMPLE",
            "SECRETEXAMPLE",
            Some("TOKEN123"),
            b"{\"messages\":[]}",
            "20261229T050000Z",
            "20261229",
        )
        .unwrap();
        let auth = hdrs
            .iter()
            .find(|(k, _)| k == "authorization")
            .map(|(_, v)| v.as_str())
            .unwrap();
        assert!(auth.starts_with("AWS4-HMAC-SHA256 Credential=AKIAEXAMPLE/20261229/us-east-1/bedrock/aws4_request"));
        assert!(auth.contains("SignedHeaders=host;x-amz-content-sha256;x-amz-date;x-amz-security-token"));

        // Live mock Bedrock Converse round-trip with SigV4 + toolUse response
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_task = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 8192];
            let n = sock.read(&mut buf).await.unwrap();
            let req_text = String::from_utf8_lossy(&buf[..n]).to_string();
            assert!(
                req_text.contains("/model/anthropic.claude-sonnet-4-20250514-v1%3A0/converse"),
                "unexpected path:\n{req_text}"
            );
            let lower = req_text.to_ascii_lowercase();
            assert!(lower.contains("authorization: aws4-hmac-sha256"), "{req_text}");
            assert!(lower.contains("x-amz-date:"), "{req_text}");
            let body = r#"{"output":{"message":{"role":"assistant","content":[{"text":"Done!"},{"toolUse":{"toolUseId":"tu_1","name":"read_file","input":{"path":"README.md"}}}]}},"usage":{"inputTokens":42,"outputTokens":17}}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
        });

        burl_core::init_tls_provider();
        let client = reqwest::Client::new();
        let cfg = NativeProviderConfig {
            provider: LlmProvider::AwsBedrock,
            base_url: format!("http://{addr}"),
            api_key: "AKIAEXAMPLE:SECRETEXAMPLE".into(),
            model: "anthropic.claude-sonnet-4-20250514-v1:0".into(),
        };
        let turn = call_bedrock_converse(
            &client,
            &cfg,
            "You are helpful.",
            &[NativeMessage::user("hi")],
            &[],
            None,
            None,
        )
        .await
        .unwrap_or_else(|e| panic!("bedrock converse failed: {}", e.message()));
        server_task.await.unwrap();
        assert_eq!(turn.text.as_deref(), Some("Done!"));
        assert_eq!(turn.tool_calls.len(), 1);
        assert_eq!(turn.tool_calls[0].name, "read_file");
        assert_eq!(turn.input_tokens, 42);
        assert_eq!(turn.output_tokens, 17);
    }
}
