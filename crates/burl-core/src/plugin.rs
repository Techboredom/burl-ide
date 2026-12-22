use crate::error::{BurlError, Result};
use crate::job::AgentKind;
use crate::security::{
    is_blocked_child_env, validate_container_image_ref, validate_env_key, validate_model_name,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Wire protocol spoken by a declarative runtime plugin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RuntimePluginProtocol {
    /// Newline-delimited JSON events on stdout (Codex CLI, Gemini CLI, custom wrappers, etc.)
    #[default]
    StreamJson,
    /// Agent Client Protocol (JSON-RPC 2.0 over stdio)
    Acp,
    /// Line-oriented plain text CLI output (Aider, Goose, custom scripts)
    PlainText,
}

impl RuntimePluginProtocol {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::StreamJson => "stream-json",
            Self::Acp => "acp",
            Self::PlainText => "plain-text",
        }
    }
}

/// Optional JSON field mappings for `stream-json` runtime plugins.
/// Dot-separated paths (e.g. `"delta.text"` or `"item.text"`) are resolved safely.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamJsonMapping {
    #[serde(default)]
    pub type_field: Option<String>,
    #[serde(default)]
    pub text_delta_types: Vec<String>,
    #[serde(default)]
    pub text_field: Option<String>,
    #[serde(default)]
    pub assistant_types: Vec<String>,
    #[serde(default)]
    pub tool_use_types: Vec<String>,
    #[serde(default)]
    pub tool_name_field: Option<String>,
    #[serde(default)]
    pub tool_input_field: Option<String>,
    #[serde(default)]
    pub tool_result_types: Vec<String>,
    #[serde(default)]
    pub tool_output_field: Option<String>,
    #[serde(default)]
    pub error_types: Vec<String>,
    #[serde(default)]
    pub usage_input_field: Option<String>,
    #[serde(default)]
    pub usage_output_field: Option<String>,
    #[serde(default)]
    pub cost_field: Option<String>,
}

fn default_version_args() -> Vec<String> {
    vec!["--version".to_string()]
}

fn default_true() -> bool {
    true
}

/// Declarative specification for an external coding agent runtime plugin.
/// Can be stored in Burl's Settings DB or loaded from YAML/JSON manifest files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimePluginDef {
    pub id: String,
    pub display_name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub protocol: RuntimePluginProtocol,
    pub binary: String,
    /// Argv template tokens passed directly to the process (never shell-interpolated).
    /// Supports `{{prompt}}`, `{{model}}`, `{{workspace}}`, `{{max_turns}}`, `{{thinking_token_budget}}`, `{{branch}}`.
    #[serde(default)]
    pub args_template: Vec<String>,
    /// Optional flag used to pass `job.model` when `{{model}}` is not in `args_template` (e.g. `"--model"`).
    #[serde(default)]
    pub model_flag: Option<String>,
    /// Optional flag used to pass `job.max_turns` when `{{max_turns}}` is not in `args_template`.
    #[serde(default)]
    pub max_turns_flag: Option<String>,
    /// Arguments passed when probing the binary via Settings → Test Runtime.
    #[serde(default = "default_version_args")]
    pub version_args: Vec<String>,
    #[serde(default = "default_true")]
    pub supports_model: bool,
    #[serde(default)]
    pub default_model: Option<String>,
    /// Optional container image used when running this plugin on Kubernetes or Docker runners.
    #[serde(default)]
    pub k8s_image: Option<String>,
    #[serde(default)]
    pub env_vars: BTreeMap<String, String>,
    #[serde(default)]
    pub stream_json: Option<StreamJsonMapping>,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

/// Public API view of a registered runtime plugin (secrets masked to key names only).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuntimePluginPublic {
    pub id: String,
    pub display_name: String,
    pub description: String,
    pub protocol: RuntimePluginProtocol,
    pub binary: String,
    pub args_template: Vec<String>,
    pub model_flag: Option<String>,
    pub max_turns_flag: Option<String>,
    pub version_args: Vec<String>,
    pub supports_model: bool,
    pub default_model: Option<String>,
    pub k8s_image: Option<String>,
    pub env_vars: BTreeMap<String, String>,
    pub secret_env_keys: Vec<String>,
    pub stream_json: Option<StreamJsonMapping>,
    pub enabled: bool,
    /// Origin of this plugin definition: `"settings"` or `"file"`.
    pub source: String,
    pub available: bool,
    pub resolved_binary: Option<String>,
    pub updated_at: Option<DateTime<Utc>>,
}

/// Validates a runtime plugin ID slug and basic command safety invariants.
pub fn validate_runtime_plugin_id(id: &str) -> Result<String> {
    let trimmed = id.trim().to_ascii_lowercase();
    if trimmed.is_empty() || trimmed.len() > 64 {
        return Err(BurlError::InvalidRequest(
            "runtime plugin id must be 1..=64 characters".to_string(),
        ));
    }
    let mut chars = trimmed.chars();
    let first = chars.next().unwrap_or('_');
    if !first.is_ascii_alphanumeric() {
        return Err(BurlError::InvalidRequest(
            "runtime plugin id must start with an ASCII letter or digit".to_string(),
        ));
    }
    if !chars.all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        return Err(BurlError::InvalidRequest(
            "runtime plugin id may only contain lowercase letters, digits, '-' and '_'".to_string(),
        ));
    }
    if AgentKind::all().iter().any(|k| k.as_str() == trimmed) {
        return Err(BurlError::InvalidRequest(format!(
            "runtime plugin id '{trimmed}' conflicts with a built-in agent kind"
        )));
    }
    Ok(trimmed)
}

pub fn validate_runtime_plugin(def: &RuntimePluginDef) -> Result<()> {
    let _ = validate_runtime_plugin_id(&def.id)?;
    if def.display_name.trim().is_empty() {
        return Err(BurlError::InvalidRequest(
            "runtime plugin display_name cannot be empty".to_string(),
        ));
    }
    let bin = def.binary.trim();
    if bin.is_empty()
        || bin.starts_with('-')
        || bin.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(BurlError::InvalidRequest(format!(
            "invalid runtime plugin binary '{bin}'"
        )));
    }
    for flag in [def.model_flag.as_deref(), def.max_turns_flag.as_deref()]
        .into_iter()
        .flatten()
    {
        let f = flag.trim();
        if !f.is_empty() && f.chars().any(|c| c.is_control() || c.is_whitespace()) {
            return Err(BurlError::InvalidRequest(format!(
                "invalid runtime plugin flag '{f}'"
            )));
        }
    }
    if def.args_template.len() > 64 || def.version_args.len() > 32 {
        return Err(BurlError::InvalidRequest(
            "runtime plugin has too many arguments".to_string(),
        ));
    }
    for arg in def.args_template.iter().chain(def.version_args.iter()) {
        if arg.chars().any(|c| c.is_control()) {
            return Err(BurlError::InvalidRequest(
                "runtime plugin argument contains control characters".to_string(),
            ));
        }
    }
    if let Some(model) = def
        .default_model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        validate_model_name(model)?;
    }
    if let Some(image) = def
        .k8s_image
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        validate_container_image_ref(image)?;
    }
    if def.env_vars.len() > 64 {
        return Err(BurlError::InvalidRequest(
            "runtime plugin cannot define more than 64 env_vars".to_string(),
        ));
    }
    for (k, v) in &def.env_vars {
        validate_env_key(k)?;
        if is_blocked_child_env(k) {
            return Err(BurlError::InvalidRequest(format!(
                "runtime plugin env_var '{k}' is forbidden for security reasons"
            )));
        }
        if v.contains('\0') {
            return Err(BurlError::InvalidRequest(format!(
                "runtime plugin env_var '{k}' value cannot contain NUL bytes"
            )));
        }
    }
    Ok(())
}

/// Community starter runtime plugin manifests importable with one click in Settings.
pub fn starter_runtime_plugins() -> Vec<RuntimePluginDef> {
    vec![
        RuntimePluginDef {
            id: "codex".to_string(),
            display_name: "OpenAI Codex CLI".to_string(),
            description: "OpenAI Codex CLI in non-interactive JSON event streaming mode (`codex exec --json`)".to_string(),
            protocol: RuntimePluginProtocol::StreamJson,
            binary: "codex".to_string(),
            args_template: vec![
                "exec".to_string(),
                "--json".to_string(),
                "--full-auto".to_string(),
                "--skip-git-repo-check".to_string(),
                "{{prompt}}".to_string(),
            ],
            model_flag: Some("--model".to_string()),
            max_turns_flag: None,
            version_args: vec!["--version".to_string()],
            supports_model: true,
            default_model: None,
            k8s_image: None,
            env_vars: BTreeMap::new(),
            stream_json: Some(StreamJsonMapping {
                type_field: Some("type".to_string()),
                text_delta_types: vec![
                    "item.delta".to_string(),
                    "agent_message_delta".to_string(),
                ],
                text_field: Some("item.text".to_string()),
                assistant_types: vec!["item.completed".to_string(), "agent_message".to_string()],
                tool_use_types: vec!["command_execution".to_string(), "tool_use".to_string()],
                tool_name_field: Some("item.type".to_string()),
                tool_input_field: Some("item.command".to_string()),
                tool_result_types: vec!["tool_result".to_string()],
                tool_output_field: Some("item.aggregated_output".to_string()),
                error_types: vec!["error".to_string(), "turn.failed".to_string()],
                usage_input_field: Some("usage.input_tokens".to_string()),
                usage_output_field: Some("usage.output_tokens".to_string()),
                cost_field: None,
            }),
            enabled: true,
        },
        RuntimePluginDef {
            id: "gemini-cli".to_string(),
            display_name: "Gemini CLI".to_string(),
            description: "Google Gemini CLI in headless stream-json mode (`gemini -p ... --output-format stream-json`)".to_string(),
            protocol: RuntimePluginProtocol::StreamJson,
            binary: "gemini".to_string(),
            args_template: vec![
                "-p".to_string(),
                "{{prompt}}".to_string(),
                "--output-format".to_string(),
                "stream-json".to_string(),
                "--yolo".to_string(),
            ],
            model_flag: Some("--model".to_string()),
            max_turns_flag: None,
            version_args: vec!["--version".to_string()],
            supports_model: true,
            default_model: None,
            k8s_image: None,
            env_vars: BTreeMap::new(),
            stream_json: None,
            enabled: true,
        },
        RuntimePluginDef {
            id: "aider".to_string(),
            display_name: "Aider".to_string(),
            description: "Aider AI pair programmer in non-interactive message mode".to_string(),
            protocol: RuntimePluginProtocol::PlainText,
            binary: "aider".to_string(),
            args_template: vec![
                "--yes-always".to_string(),
                "--no-auto-commits".to_string(),
                "--no-pretty".to_string(),
                "--message".to_string(),
                "{{prompt}}".to_string(),
            ],
            model_flag: Some("--model".to_string()),
            max_turns_flag: None,
            version_args: vec!["--version".to_string()],
            supports_model: true,
            default_model: None,
            k8s_image: None,
            env_vars: BTreeMap::new(),
            stream_json: None,
            enabled: true,
        },
        RuntimePluginDef {
            id: "goose".to_string(),
            display_name: "Goose".to_string(),
            description: "Block Goose coding agent CLI in headless run mode".to_string(),
            protocol: RuntimePluginProtocol::PlainText,
            binary: "goose".to_string(),
            args_template: vec![
                "run".to_string(),
                "--text".to_string(),
                "{{prompt}}".to_string(),
            ],
            model_flag: None,
            max_turns_flag: None,
            version_args: vec!["--version".to_string()],
            supports_model: false,
            default_model: None,
            k8s_image: None,
            env_vars: BTreeMap::new(),
            stream_json: None,
            enabled: true,
        },
        RuntimePluginDef {
            id: "custom-acp".to_string(),
            display_name: "Custom ACP Agent".to_string(),
            description: "Plug in any Agent Client Protocol (JSON-RPC 2.0 stdio) compatible agent binary".to_string(),
            protocol: RuntimePluginProtocol::Acp,
            binary: "my-acp-agent".to_string(),
            args_template: vec!["acp".to_string()],
            model_flag: None,
            max_turns_flag: None,
            version_args: vec!["--version".to_string()],
            supports_model: false,
            default_model: None,
            k8s_image: None,
            env_vars: BTreeMap::new(),
            stream_json: None,
            enabled: true,
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_plugin_ids_and_all_starters() {
        assert_eq!(validate_runtime_plugin_id("Codex").unwrap(), "codex");
        assert!(validate_runtime_plugin_id("claude-code").is_err());
        assert!(validate_runtime_plugin_id("native").is_err());
        assert!(validate_runtime_plugin_id("-bad").is_err());
        assert!(validate_runtime_plugin_id("bad id").is_err());

        for starter in starter_runtime_plugins() {
            validate_runtime_plugin(&starter).expect("starter plugin should validate");
        }
    }

    #[test]
    fn rejects_dangerous_plugin_env_vars_and_images() {
        let mut def = starter_runtime_plugins().remove(0);
        def.env_vars
            .insert("LD_PRELOAD".to_string(), "/tmp/evil.so".to_string());
        assert!(validate_runtime_plugin(&def).is_err());

        def.env_vars.clear();
        def.env_vars
            .insert("burl_token".to_string(), "leak".to_string());
        assert!(validate_runtime_plugin(&def).is_err());

        def.env_vars.clear();
        def.k8s_image = Some("--privileged".to_string());
        assert!(validate_runtime_plugin(&def).is_err());

        def.k8s_image = Some("ghcr.io/burl/agent:v1.1".to_string());
        def.env_vars
            .insert("SAFE_VAR".to_string(), "1".to_string());
        assert!(validate_runtime_plugin(&def).is_ok());
    }
}
