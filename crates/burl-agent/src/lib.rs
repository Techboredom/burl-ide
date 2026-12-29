pub mod acp;
pub mod control;
pub mod diagnostics;
pub mod mcp;
pub mod native;
pub mod plugin;
pub mod tools;
pub mod worker_protocol;

use burl_core::{
    validate_model_name, AgentKind, AgentPresetInfo, BurlError, EventPayload, Job, LaunchSpec,
    NoticeLevel, OutputStream, Result,
};
use serde_json::Value;
use std::collections::HashMap;
use std::env;
use std::path::{Path, PathBuf};

/// Returns all supported agent presets with live availability detection on this host.
pub fn list_presets() -> Vec<AgentPresetInfo> {
    AgentKind::built_ins()
        .iter()
        .copied()
        .map(preset_info)
        .collect()
}

pub fn preset_info(kind: AgentKind) -> AgentPresetInfo {
    match kind {
        AgentKind::Acp => {
            let resolved = acp::resolve_acp_command(None);
            return AgentPresetInfo {
                kind,
                display_name: "ACP Agent".to_string(),
                description:
                    "Agent Client Protocol (JSON-RPC) with structured plans, thoughts, and tool calls"
                        .to_string(),
                default_binary: "agy acp".to_string(),
                available: resolved.is_some(),
                resolved_binary: resolved.map(|(p, a)| {
                    if a.is_empty() {
                        p
                    } else {
                        format!("{p} {}", a.join(" "))
                    }
                }),
                supports_model: false,
                plugin_id: None,
                protocol: Some("acp".to_string()),
                source: Some("builtin".to_string()),
            };
        }
        AgentKind::Native => {
            let detected = native::detect_native_provider(None);
            return AgentPresetInfo {
                kind,
                display_name: "Native Rust Agent".to_string(),
                description:
                    "Built-in Rust agent with SSE streaming, parallel tools, compaction, sub-agents, and K8s worker support"
                        .to_string(),
                default_binary: "ANTHROPIC_API_KEY / OPENAI_API_KEY / BURL_LLM_BASE_URL"
                    .to_string(),
                available: detected.is_some(),
                resolved_binary: detected.map(|c| format!("{:?} · {}", c.provider, c.model)),
                supports_model: true,
                plugin_id: None,
                protocol: Some("native".to_string()),
                source: Some("builtin".to_string()),
            };
        }
        AgentKind::Plugin => {
            return AgentPresetInfo {
                kind,
                display_name: "Runtime Plugin".to_string(),
                description: "Declarative external agent runtime plugin".to_string(),
                default_binary: String::new(),
                available: false,
                resolved_binary: None,
                supports_model: true,
                plugin_id: None,
                protocol: None,
                source: Some("plugin".to_string()),
            };
        }
        _ => {}
    }

    let resolved = resolve_binary(kind, None);
    let (display_name, description, default_binary, supports_model) = match kind {
        AgentKind::ClaudeCode => (
            "Claude Code",
            "Anthropic Claude Code CLI with stream-json structured events",
            "claude",
            true,
        ),
        AgentKind::OpenCode => (
            "OpenCode",
            "OpenCode CLI agent with non-interactive JSON event stream",
            "opencode",
            true,
        ),
        AgentKind::Pi => (
            "Pi",
            "Pi coding agent CLI in JSON streaming mode",
            "pi",
            true,
        ),
        AgentKind::Antigravity => (
            "Antigravity",
            "Antigravity CLI agent (`agy -p ... --output-format stream-json`)",
            "agy",
            true,
        ),
        AgentKind::CustomShell => (
            "Custom Shell",
            "Run any shell command or long-running script inside an isolated workspace",
            "/bin/sh",
            false,
        ),
        AgentKind::Acp | AgentKind::Native | AgentKind::Plugin => unreachable!(),
    };

    AgentPresetInfo {
        kind,
        display_name: display_name.to_string(),
        description: description.to_string(),
        default_binary: default_binary.to_string(),
        available: resolved.is_some(),
        resolved_binary: resolved.map(|p| p.display().to_string()),
        supports_model,
        plugin_id: None,
        protocol: Some(if kind == AgentKind::CustomShell { "plain-text" } else { "stream-json" }.to_string()),
        source: Some("builtin".to_string()),
    }
}

fn env_var_for_kind(kind: AgentKind) -> Option<&'static str> {
    match kind {
        AgentKind::ClaudeCode => Some("BURL_CLAUDE_BIN"),
        AgentKind::OpenCode => Some("BURL_OPENCODE_BIN"),
        AgentKind::Pi => Some("BURL_PI_BIN"),
        AgentKind::Antigravity => Some("BURL_ANTIGRAVITY_BIN"),
        AgentKind::Acp | AgentKind::Native | AgentKind::CustomShell | AgentKind::Plugin => None,
    }
}

fn binary_candidates(kind: AgentKind) -> &'static [&'static str] {
    match kind {
        AgentKind::ClaudeCode => &["claude"],
        AgentKind::OpenCode => &["opencode"],
        AgentKind::Pi => &["pi"],
        AgentKind::Antigravity => &["agy", "antigravity"],
        AgentKind::CustomShell => &["/bin/sh", "sh"],
        AgentKind::Acp | AgentKind::Native | AgentKind::Plugin => &[],
    }
}

/// Resolves the executable path for an agent preset on the local host, checking explicit override,
/// `BURL_<AGENT>_BIN` env var, and system `PATH`.
fn is_valid_binary_override(bin: &str) -> bool {
    !bin.is_empty()
        && !bin.starts_with('-')
        && !bin.chars().any(|c| c.is_control() || c.is_whitespace())
}

pub fn resolve_binary(kind: AgentKind, override_bin: Option<&str>) -> Option<PathBuf> {
    if let Some(custom) = override_bin.map(str::trim).filter(|s| !s.is_empty()) {
        if !is_valid_binary_override(custom) {
            return None;
        }
        return find_executable(custom);
    }

    if let Some(key) = env_var_for_kind(kind) {
        if let Ok(val) = env::var(key) {
            if let Some(found) = find_executable(&val) {
                return Some(found);
            }
        }
    }

    binary_candidates(kind)
        .iter()
        .find_map(|candidate| find_executable(candidate))
}

/// Resolves the executable program name for a remote runner (e.g. Kubernetes agent Pod)
/// without probing the control-plane host filesystem.
pub fn resolve_remote_program(kind: AgentKind, override_bin: Option<&str>) -> Option<String> {
    if let Some(custom) = override_bin.map(str::trim).filter(|s| !s.is_empty()) {
        if !is_valid_binary_override(custom) {
            return None;
        }
        return Some(custom.to_string());
    }
    if let Some(key) = env_var_for_kind(kind) {
        if let Ok(val) = env::var(key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    binary_candidates(kind).first().map(|s| (*s).to_string())
}

fn is_executable_file(path: &Path) -> bool {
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

pub(crate) fn find_executable(name: &str) -> Option<PathBuf> {
    let candidate = Path::new(name);
    if candidate.components().count() > 1 || candidate.is_absolute() {
        return is_executable_file(candidate).then(|| candidate.to_path_buf());
    }

    let path_var = env::var_os("PATH")?;
    for dir in env::split_paths(&path_var) {
        let full = dir.join(name);
        if is_executable_file(&full) {
            return Some(full);
        }
    }
    None
}

/// Ensures a prompt passed as a CLI argument cannot be misinterpreted as a CLI option flag.
pub(crate) fn safe_cli_prompt_arg(prompt: &str) -> String {
    if prompt.starts_with('-') {
        format!(" {prompt}")
    } else {
        prompt.to_string()
    }
}

/// Builds a concrete `LaunchSpec` for executing an external CLI `Job` inside `workspace_dir`.
///
/// When `resolve_locally` is `true` (e.g. `local-worktree` runner), the binary is resolved on the
/// control-plane host's `PATH`. When `resolve_locally` is `false` (e.g. `k8s-pod` runner), the
/// program name (`command_override`, `BURL_*_BIN`, or preset default) is passed through directly so
/// it resolves inside the remote agent container image.
pub fn build_launch_spec_with_resolution(
    job: &Job,
    workspace_dir: PathBuf,
    resolve_locally: bool,
) -> Result<LaunchSpec> {
    let mut env_vars = HashMap::new();
    env_vars.insert("BURL_JOB_ID".to_string(), job.id.to_string());
    env_vars.insert("BURL_AGENT".to_string(), job.agent.as_str().to_string());
    env_vars.insert("TERM".to_string(), "dumb".to_string());
    env_vars.insert("NO_COLOR".to_string(), "1".to_string());
    if let Some(budget) = job.thinking_token_budget.filter(|&b| b > 0) {
        env_vars.insert("BURL_THINKING_TOKEN_BUDGET".to_string(), budget.to_string());
        if job.agent == AgentKind::ClaudeCode {
            env_vars.insert("MAX_THINKING_TOKENS".to_string(), budget.to_string());
        }
    }

    if job.agent == AgentKind::CustomShell {
        let script = job
            .command_override
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(job.prompt.as_str());

        if script.trim().is_empty() {
            return Err(BurlError::InvalidRequest(
                "custom-shell job requires a command or prompt".to_string(),
            ));
        }

        return Ok(LaunchSpec {
            program: "/bin/sh".to_string(),
            args: vec!["-lc".to_string(), script.to_string()],
            env: env_vars,
            cwd: workspace_dir,
        });
    }

    if matches!(job.agent, AgentKind::Acp | AgentKind::Native | AgentKind::Plugin) {
        return Err(BurlError::Agent(format!(
            "agent '{}' runs via structured runtime rather than LaunchSpec",
            job.agent
        )));
    }

    let validated_model = match job
        .model
        .as_deref()
        .map(str::trim)
        .filter(|m| !m.is_empty())
    {
        Some(m) => {
            validate_model_name(m)?;
            Some(m.to_string())
        }
        None => None,
    };

    let program = if resolve_locally {
        resolve_binary(job.agent, job.command_override.as_deref())
            .map(|p| p.display().to_string())
            .ok_or_else(|| {
                BurlError::Agent(format!(
                    "agent '{}' executable not found on PATH (set command_override or BURL_*_BIN env var)",
                    job.agent
                ))
            })?
    } else {
        let prog = resolve_remote_program(job.agent, job.command_override.as_deref()).ok_or_else(
            || {
                BurlError::Agent(format!(
                    "agent '{}' has no executable configured for remote runner",
                    job.agent
                ))
            },
        )?;
        if prog.starts_with('-') || prog.chars().any(|c| c.is_control() || c.is_whitespace()) {
            return Err(BurlError::InvalidRequest(format!(
                "invalid command_override binary '{prog}'"
            )));
        }
        prog
    };

    let prompt_arg = safe_cli_prompt_arg(&job.prompt);

    let (mut args, trailing_prompt) = match job.agent {
        AgentKind::ClaudeCode => {
            let mut a = vec![
                "-p".to_string(),
                prompt_arg.clone(),
                "--output-format".to_string(),
                "stream-json".to_string(),
                "--verbose".to_string(),
                "--include-partial-messages".to_string(),
            ];
            if !job.require_approval {
                a.push("--dangerously-skip-permissions".to_string());
            }
            (a, false)
        }
        AgentKind::OpenCode => (
            vec!["run".to_string(), "--format".to_string(), "json".to_string()],
            true,
        ),
        AgentKind::Pi => (
            vec!["-p".to_string(), "--mode".to_string(), "json".to_string()],
            true,
        ),
        AgentKind::Antigravity => {
            let mut a = vec![
                "-p".to_string(),
                prompt_arg.clone(),
                "--output-format".to_string(),
                "stream-json".to_string(),
            ];
            if !job.require_approval {
                a.push("--dangerously-skip-permissions".to_string());
            }
            (a, false)
        }
        AgentKind::Acp | AgentKind::Native | AgentKind::CustomShell | AgentKind::Plugin => unreachable!(),
    };
    if let Some(model) = validated_model {
        args.push("--model".to_string());
        args.push(model);
    }
    if job.agent == AgentKind::ClaudeCode {
        if let Some(max_turns) = job.max_turns.filter(|&t| t > 0) {
            args.push("--max-turns".to_string());
            args.push(max_turns.to_string());
        }
    }
    if trailing_prompt {
        args.push(prompt_arg);
    }

    args.retain(|s| !s.is_empty());

    Ok(LaunchSpec {
        program,
        args,
        env: env_vars,
        cwd: workspace_dir,
    })
}

/// Parses a single stdout/stderr line from an external agent into one or more
/// unified `EventPayload`s. Automatically extracts structured JSON-lines events
/// (Claude stream-json, Antigravity stream-json, OpenCode/Pi JSON streams) and
/// falls back to `RawOutput`.
pub fn parse_output_line(_agent: AgentKind, stream: OutputStream, line: &str) -> Vec<EventPayload> {
    let trimmed = line.trim();
    if stream == OutputStream::Stdout && trimmed.starts_with('{') && trimmed.ends_with('}') {
        if let Ok(json) = serde_json::from_str::<Value>(trimmed) {
            if let Some(events) =
                parse_antigravity_event_json(&json).or_else(|| parse_structured_json(&json))
            {
                return events;
            }
        }
    }

    vec![EventPayload::RawOutput {
        stream,
        text: line.to_string(),
    }]
}

/// Parses Antigravity (`agy -p ... --output-format stream-json`) JSON-lines events
/// which use an `"event"` discriminator (`init`, `step_update`, `result`, `error`).
fn parse_antigravity_event_json(json: &Value) -> Option<Vec<EventPayload>> {
    let event_kind = json.get("event")?.as_str()?;
    let mut out = Vec::new();

    match event_kind {
        "init" => Some(out),
        "result" => {
            let res = json.get("result")?;
            if let Some(text) = res.get("response").and_then(Value::as_str) {
                if !text.trim().is_empty() {
                    out.push(EventPayload::AgentMessage {
                        role: "assistant".to_string(),
                        text: text.to_string(),
                    });
                }
            }
            if let Some(err) = res.get("error").and_then(Value::as_str) {
                if !err.trim().is_empty() {
                    out.push(EventPayload::SystemNotice {
                        level: NoticeLevel::Error,
                        message: err.to_string(),
                    });
                }
            }
            if let Some(usage) = res.get("usage") {
                let turn = res
                    .get("num_turns")
                    .and_then(Value::as_u64)
                    .map(|n| n.max(1) as u32)
                    .unwrap_or(1);
                push_usage_event(usage, turn, None, &mut out);
            }
            Some(out)
        }
        "step_update" => {
            let su = json.get("step_update")?;
            let step_type = su.get("step_type").and_then(Value::as_str).unwrap_or("");
            let state = su.get("state").and_then(Value::as_str).unwrap_or("");
            let delta = su.get("text_delta").and_then(Value::as_str);

            // Stream live token-by-token text_delta into coalesced assistant message bubbles.
            if let Some(delta) = delta {
                if !delta.is_empty() && step_type != "thinking" {
                    let message_id = su
                        .get("step_index")
                        .and_then(Value::as_u64)
                        .map(|i| format!("agy-step-{i}"));
                    out.push(EventPayload::AgentMessageDelta {
                        message_id,
                        role: "assistant".to_string(),
                        delta: delta.to_string(),
                    });
                }
            }

            if step_type == "user_input" {
                return Some(out);
            }

            if delta.is_some()
                || matches!(step_type, "agent_response" | "thinking" | "planner_response")
            {
                if state == "DONE" {
                    if let Some(thought) = su
                        .get("thinking")
                        .and_then(Value::as_str)
                        .filter(|t| !t.trim().is_empty())
                    {
                        out.push(EventPayload::Thinking {
                            text: thought.to_string(),
                        });
                    }
                }
                return Some(out);
            }

            let step_idx = su.get("step_index").and_then(Value::as_u64);
            let call_id = su
                .get("tool_call_id")
                .or_else(|| su.pointer("/tool_info/call_id"))
                .and_then(Value::as_str)
                .map(ToString::to_string)
                .or_else(|| step_idx.map(|i| format!("step-{i}")));
            let tool_name = su
                .get("tool_name")
                .or_else(|| su.pointer("/tool_info/name"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty());

            // Tool invocation started (`state == "ACTIVE"` / `"RUNNING"` / `"STARTED"`).
            if (step_type == "tool" || tool_name.is_some())
                && matches!(state, "ACTIVE" | "RUNNING" | "STARTED")
            {
                if let Some(name) = tool_name {
                    let input = su
                        .pointer("/tool_info/parameters")
                        .or_else(|| su.pointer("/tool_info/input"))
                        .or_else(|| su.get("parameters"))
                        .cloned()
                        .unwrap_or(Value::Null);
                    out.push(EventPayload::ToolCallStarted {
                        call_id,
                        tool: name.to_string(),
                        input,
                        subagent: None,
                    });
                }
                return Some(out);
            }

            // Emit structured tool completion (real tool name, output & error state) when a step finishes.
            let is_terminal = matches!(
                state,
                "DONE" | "ERROR" | "FAILED" | "CANCELLED" | "CANCELED" | "DENIED"
            );
            if is_terminal && (!step_type.is_empty() || tool_name.is_some()) {
                let effective_tool = tool_name.unwrap_or(step_type);
                let tool_output = su
                    .pointer("/tool_info/output")
                    .or_else(|| su.get("output"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty());
                let tool_error = su
                    .pointer("/tool_info/error")
                    .or_else(|| su.get("error"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty());

                let output = if let Some(out_str) = tool_output {
                    out_str.to_string()
                } else if let Some(err_str) = tool_error {
                    err_str.to_string()
                } else {
                    let dur = su
                        .get("duration_seconds")
                        .and_then(Value::as_f64)
                        .map(|d| format!(" ({d:.1}s)"))
                        .unwrap_or_default();
                    match step_idx {
                        Some(i) => format!("Step #{i}: {effective_tool} completed{dur}"),
                        None => format!("{effective_tool} completed{dur}"),
                    }
                };

                let nonzero_exit = tool_output
                    .and_then(|o| o.lines().next())
                    .and_then(|first| first.trim().strip_prefix("Command exited with code "))
                    .and_then(|rest| rest.trim_end_matches('.').trim().parse::<i32>().ok())
                    .is_some_and(|code| code != 0);

                let is_error = matches!(
                    state,
                    "ERROR" | "FAILED" | "CANCELLED" | "CANCELED" | "DENIED"
                ) || su
                    .pointer("/tool_info/is_error")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                    || tool_error.is_some()
                    || nonzero_exit;

                out.push(EventPayload::ToolCallFinished {
                    call_id,
                    tool: Some(effective_tool.to_string()),
                    output: Some(output),
                    is_error,
                    subagent: None,
                });
            }
            Some(out)
        }
        "error" => {
            push_error_notice(json, "Antigravity reported an error", &mut out);
            Some(out)
        }
        _ => None,
    }
}

fn push_error_notice(json: &Value, default_msg: &str, out: &mut Vec<EventPayload>) {
    let msg = json
        .get("message")
        .or_else(|| json.pointer("/error/message"))
        .and_then(Value::as_str)
        .unwrap_or(default_msg)
        .to_string();
    out.push(EventPayload::SystemNotice {
        level: NoticeLevel::Error,
        message: msg,
    });
}

fn push_usage_event(
    usage: &Value,
    turn: u32,
    estimated_cost_usd: Option<f64>,
    out: &mut Vec<EventPayload>,
) {
    let input_tokens = usage.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
    let output_tokens = usage.get("output_tokens").and_then(Value::as_u64).unwrap_or(0);
    let total_tokens = usage
        .get("total_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(input_tokens + output_tokens);
    if input_tokens > 0 || output_tokens > 0 || total_tokens > 0 || estimated_cost_usd.is_some() {
        out.push(EventPayload::UsageUpdated {
            turn,
            input_tokens,
            output_tokens,
            total_tokens,
            estimated_cost_usd,
        });
    }
}

fn parse_structured_json(json: &Value) -> Option<Vec<EventPayload>> {
    let event_type = json.get("type")?.as_str()?;
    let mut out = Vec::new();

    match event_type {
        // Claude Code / Antigravity stream-json `assistant` message containing thinking, text & tool_use blocks
        "assistant" => {
            if let Some(content) = json.pointer("/message/content").and_then(Value::as_array) {
                for block in content {
                    match block.get("type").and_then(Value::as_str) {
                        Some("thinking") => {
                            if let Some(t) = block
                                .get("thinking")
                                .or_else(|| block.get("text"))
                                .and_then(Value::as_str)
                            {
                                if !t.trim().is_empty() {
                                    out.push(EventPayload::Thinking {
                                        text: t.to_string(),
                                    });
                                }
                            }
                        }
                        Some("text") => {
                            if let Some(text) = block.get("text").and_then(Value::as_str) {
                                if !text.trim().is_empty() {
                                    out.push(EventPayload::AgentMessage {
                                        role: "assistant".to_string(),
                                        text: text.to_string(),
                                    });
                                }
                            }
                        }
                        Some("tool_use") => {
                            let tool = block
                                .get("name")
                                .and_then(Value::as_str)
                                .unwrap_or("tool")
                                .to_string();
                            let call_id = block
                                .get("id")
                                .and_then(Value::as_str)
                                .map(ToString::to_string);
                            let input = block.get("input").cloned().unwrap_or(Value::Null);
                            out.push(EventPayload::ToolCallStarted {
                                call_id,
                                tool,
                                input,
                                subagent: None,
                            });
                        }
                        _ => {}
                    }
                }
            } else if let Some(text) = json.get("text").and_then(Value::as_str) {
                out.push(EventPayload::AgentMessage {
                    role: "assistant".to_string(),
                    text: text.to_string(),
                });
            }
        }
        // Claude Code / Antigravity stream-json `user` message carrying tool_result blocks
        "user" => {
            if let Some(content) = json.pointer("/message/content").and_then(Value::as_array) {
                for block in content {
                    if block.get("type").and_then(Value::as_str) == Some("tool_result") {
                        let call_id = block
                            .get("tool_use_id")
                            .and_then(Value::as_str)
                            .map(ToString::to_string);
                        let is_error = block
                            .get("is_error")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        let output = extract_content_text(block.get("content"));
                        out.push(EventPayload::ToolCallFinished {
                            call_id,
                            tool: None,
                            output,
                            is_error,
                            subagent: None,
                        });
                    }
                }
            }
        }
        "thinking" => {
            if let Some(text) = json
                .get("thinking")
                .or_else(|| json.get("text"))
                .and_then(Value::as_str)
            {
                if !text.trim().is_empty() {
                    out.push(EventPayload::Thinking {
                        text: text.to_string(),
                    });
                }
            }
        }
        // Claude Code `--include-partial-messages` streaming wrapper (`stream_event`)
        "stream_event" => {
            if let Some(inner) = json.get("event") {
                extract_anthropic_stream_delta(inner, &mut out);
            }
        }
        // Direct Anthropic SSE `content_block_delta` frames
        "content_block_delta" => {
            extract_anthropic_stream_delta(json, &mut out);
        }
        // Direct token delta frames (OpenCode / Pi / custom structured streams)
        "text_delta" => {
            if let Some(delta) = json
                .get("delta")
                .or_else(|| json.get("text"))
                .and_then(Value::as_str)
            {
                if !delta.is_empty() {
                    let message_id = json
                        .get("message_id")
                        .and_then(Value::as_str)
                        .map(ToString::to_string);
                    let role = json
                        .get("role")
                        .and_then(Value::as_str)
                        .unwrap_or("assistant")
                        .to_string();
                    out.push(EventPayload::AgentMessageDelta {
                        message_id,
                        role,
                        delta: delta.to_string(),
                    });
                }
            }
        }
        // Generic / OpenCode / Pi message or text events
        "text" | "message" | "message_update" => {
            if json
                .pointer("/assistantMessageEvent/type")
                .and_then(Value::as_str)
                == Some("text_delta")
            {
                if let Some(delta) = json
                    .pointer("/assistantMessageEvent/delta")
                    .and_then(Value::as_str)
                {
                    if !delta.is_empty() {
                        out.push(EventPayload::AgentMessageDelta {
                            message_id: json
                                .get("message_id")
                                .and_then(Value::as_str)
                                .map(ToString::to_string),
                            role: "assistant".to_string(),
                            delta: delta.to_string(),
                        });
                    }
                }
            } else if let Some(text) = json
                .get("text")
                .or_else(|| json.pointer("/part/text"))
                .or_else(|| json.get("content"))
                .and_then(Value::as_str)
            {
                if !text.trim().is_empty() {
                    out.push(EventPayload::AgentMessage {
                        role: json
                            .get("role")
                            .and_then(Value::as_str)
                            .unwrap_or("assistant")
                            .to_string(),
                        text: text.to_string(),
                    });
                }
            }
        }
        // Generic / OpenCode / Pi tool_use & tool_call events
        "tool_use" | "tool_call" | "tool_execution_start" => {
            let tool = json
                .get("tool")
                .or_else(|| json.get("name"))
                .or_else(|| json.pointer("/part/tool"))
                .and_then(Value::as_str)
                .unwrap_or("tool")
                .to_string();
            let call_id = json
                .get("call_id")
                .or_else(|| json.get("id"))
                .or_else(|| json.pointer("/part/callID"))
                .and_then(Value::as_str)
                .map(ToString::to_string);
            let input = json
                .get("input")
                .or_else(|| json.get("args"))
                .or_else(|| json.pointer("/part/state/input"))
                .cloned()
                .unwrap_or(Value::Null);
            out.push(EventPayload::ToolCallStarted {
                call_id,
                tool,
                input,
                subagent: None,
            });
        }
        "tool_result" | "tool_execution_end" => {
            let call_id = json
                .get("call_id")
                .or_else(|| json.get("id"))
                .and_then(Value::as_str)
                .map(ToString::to_string);
            let tool = json
                .get("tool")
                .or_else(|| json.get("name"))
                .and_then(Value::as_str)
                .map(ToString::to_string);
            let is_error = json
                .get("is_error")
                .or_else(|| json.get("isError"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let output = extract_content_text(json.get("output").or_else(|| json.get("result")));
            out.push(EventPayload::ToolCallFinished {
                call_id,
                tool,
                output,
                is_error,
                subagent: None,
            });
        }
        "result" => {
            if let Some(text) = json.get("result").and_then(Value::as_str) {
                if !text.trim().is_empty() {
                    out.push(EventPayload::AgentMessage {
                        role: "result".to_string(),
                        text: text.to_string(),
                    });
                }
            }
            if let Some(usage) = json.get("usage") {
                let turns = json.get("num_turns").and_then(Value::as_u64).unwrap_or(1) as u32;
                let cost = json
                    .get("total_cost_usd")
                    .or_else(|| json.get("cost_usd"))
                    .and_then(Value::as_f64);
                push_usage_event(usage, turns, cost, &mut out);
            }
        }
        "system" => {
            let subtype = json
                .get("subtype")
                .and_then(Value::as_str)
                .unwrap_or("info");
            let msg = json
                .get("message")
                .and_then(Value::as_str)
                .map(ToString::to_string)
                .unwrap_or_else(|| format!("agent system event: {subtype}"));
            out.push(EventPayload::SystemNotice {
                level: NoticeLevel::Info,
                message: msg,
            });
        }
        "error" => push_error_notice(json, "agent reported an error", &mut out),
        _ => return None,
    }

    Some(out)
}

fn extract_anthropic_stream_delta(event: &Value, out: &mut Vec<EventPayload>) {
    if event.get("type").and_then(Value::as_str) != Some("content_block_delta") {
        return;
    }
    let Some(delta_obj) = event.get("delta") else {
        return;
    };
    if delta_obj.get("type").and_then(Value::as_str) == Some("text_delta") {
        if let Some(text) = delta_obj.get("text").and_then(Value::as_str) {
            if !text.is_empty() {
                let message_id = event
                    .get("index")
                    .and_then(Value::as_u64)
                    .map(|idx| format!("stream-block-{idx}"));
                out.push(EventPayload::AgentMessageDelta {
                    message_id,
                    role: "assistant".to_string(),
                    delta: text.to_string(),
                });
            }
        }
    }
}

fn extract_content_text(val: Option<&Value>) -> Option<String> {
    let val = val?;
    if let Some(s) = val.as_str() {
        return Some(s.to_string());
    }
    if let Some(arr) = val.as_array() {
        let parts: Vec<&str> = arr
            .iter()
            .filter_map(|item| item.get("text").and_then(Value::as_str))
            .collect();
        if !parts.is_empty() {
            return Some(parts.join("\n"));
        }
    }
    Some(val.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use burl_core::JobStatus;
    use chrono::Utc;
    use uuid::Uuid;

    fn sample_job(agent: AgentKind) -> Job {
        Job {
            id: Uuid::new_v4(),
            title: "Test job".to_string(),
            prompt: "Fix unit tests".to_string(),
            agent,
            runtime_plugin_id: None,
            repo_path: "https://github.com/example/repo.git".to_string(),
            base_branch: None,
            worktree_branch: None,
            workspace_path: None,
            command_override: None,
            model: Some("claude-sonnet-4-20250514".to_string()),
            status: JobStatus::Queued,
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
            max_turns: Some(12),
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
    fn builds_remote_launch_spec_without_local_binary_lookup() {
        let job = sample_job(AgentKind::ClaudeCode);
        let spec =
            build_launch_spec_with_resolution(&job, PathBuf::from("/workspace"), false).unwrap();
        assert_eq!(spec.program, "claude");
        assert!(spec.args.contains(&"--max-turns".to_string()));
        assert!(spec.args.contains(&"12".to_string()));
        assert!(spec.args.contains(&"--model".to_string()));

        let mut custom = sample_job(AgentKind::Pi);
        custom.command_override = Some("/opt/bin/pi-custom".to_string());
        let pi_spec =
            build_launch_spec_with_resolution(&custom, PathBuf::from("/workspace"), false).unwrap();
        assert_eq!(pi_spec.program, "/opt/bin/pi-custom");

        // Rejects flag-injected binary override in remote mode
        custom.command_override = Some("--bad-flag".to_string());
        assert!(
            build_launch_spec_with_resolution(&custom, PathBuf::from("/workspace"), false).is_err()
        );
    }

    #[test]
    fn parses_claude_assistant_and_tool_use() {
        let line = r#"{"type":"assistant","message":{"content":[{"type":"thinking","thinking":"Checking tree"},{"type":"text","text":"Inspecting repo"},{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"ls"}}]}}"#;
        let events = parse_output_line(AgentKind::ClaudeCode, OutputStream::Stdout, line);
        assert_eq!(events.len(), 3);
        assert!(matches!(events[0], EventPayload::Thinking { .. }));
        assert!(matches!(events[1], EventPayload::AgentMessage { .. }));
        assert!(matches!(events[2], EventPayload::ToolCallStarted { .. }));
    }

    #[test]
    fn parses_result_usage_telemetry() {
        let line = r#"{"type":"result","result":"Done!","num_turns":3,"total_cost_usd":0.042,"usage":{"input_tokens":1200,"output_tokens":450}}"#;
        let events = parse_output_line(AgentKind::Antigravity, OutputStream::Stdout, line);
        assert_eq!(events.len(), 2);
        assert!(matches!(events[0], EventPayload::AgentMessage { .. }));
        assert!(matches!(
            events[1],
            EventPayload::UsageUpdated {
                turn: 3,
                input_tokens: 1200,
                output_tokens: 450,
                total_tokens: 1650,
                ..
            }
        ));
    }

    #[test]
    fn parses_antigravity_stream_json_deltas_and_result() {
        let delta = r#"{"event":"step_update","step_update":{"conversation_id":"c1","step_index":14,"state":"ACTIVE","step_type":"agent_response","text_delta":"hello "}}"#;
        let delta_events = parse_output_line(AgentKind::Antigravity, OutputStream::Stdout, delta);
        assert_eq!(delta_events.len(), 1);
        assert!(matches!(
            &delta_events[0],
            EventPayload::AgentMessageDelta { message_id, role, delta }
                if message_id.as_deref() == Some("agy-step-14")
                && role == "assistant"
                && delta == "hello "
        ));

        let result = r###"{"event":"result","result":{"conversation_id":"c1","status":"SUCCESS","response":"## Summary\nAll good!","usage":{"input_tokens":14196,"output_tokens":1525,"thinking_tokens":407,"total_tokens":15721}}}"###;
        let res_events = parse_output_line(AgentKind::Antigravity, OutputStream::Stdout, result);
        assert_eq!(res_events.len(), 2);
        assert!(matches!(
            &res_events[0],
            EventPayload::AgentMessage { role, text } if role == "assistant" && text.contains("Summary")
        ));
        assert!(matches!(
            res_events[1],
            EventPayload::UsageUpdated {
                input_tokens: 14196,
                output_tokens: 1525,
                total_tokens: 15721,
                ..
            }
        ));
    }

    #[test]
    fn parses_antigravity_tool_steps_for_audit_and_ui() {
        let init_line = r#"{"event":"init","conversation_id":"c1","init":{"cwd":"/repo","tools":["run_command","write_to_file"]}}"#;
        assert!(parse_output_line(AgentKind::Antigravity, OutputStream::Stdout, init_line).is_empty());

        let user_input = r#"{"event":"step_update","step_update":{"conversation_id":"c1","step_index":0,"state":"DONE","step_type":"user_input"}}"#;
        assert!(parse_output_line(AgentKind::Antigravity, OutputStream::Stdout, user_input).is_empty());

        let cmd_start = r#"{"event":"step_update","step_update":{"conversation_id":"c1","step_index":2,"state":"ACTIVE","step_type":"tool","tool_name":"run_command","tool_info":{"name":"run_command","parameters":{"CommandLine":"cargo test"}}}}"#;
        let start_events = parse_output_line(AgentKind::Antigravity, OutputStream::Stdout, cmd_start);
        assert_eq!(start_events.len(), 1);
        assert!(matches!(
            &start_events[0],
            EventPayload::ToolCallStarted { call_id, tool, input, .. }
                if call_id.as_deref() == Some("step-2")
                && tool == "run_command"
                && input.get("CommandLine").and_then(Value::as_str) == Some("cargo test")
        ));

        let cmd_done = r#"{"event":"step_update","step_update":{"conversation_id":"c1","step_index":2,"state":"DONE","step_type":"tool","tool_name":"run_command","duration_seconds":0.59,"tool_info":{"name":"run_command","parameters":{"CommandLine":"cargo test"},"output":"Command exited with code 0.\n\nCommand output:\nok\n"}}}"#;
        let done_events = parse_output_line(AgentKind::Antigravity, OutputStream::Stdout, cmd_done);
        assert_eq!(done_events.len(), 1);
        assert!(matches!(
            &done_events[0],
            EventPayload::ToolCallFinished { call_id, tool, output, is_error, .. }
                if call_id.as_deref() == Some("step-2")
                && tool.as_deref() == Some("run_command")
                && output.as_deref().is_some_and(|o| o.contains("Command exited with code 0."))
                && !*is_error
        ));

        let cmd_fail = r#"{"event":"step_update","step_update":{"conversation_id":"c1","step_index":3,"state":"DONE","step_type":"tool","tool_name":"run_command","tool_info":{"name":"run_command","parameters":{"CommandLine":"false"},"output":"Command exited with code 1.\n"}}}"#;
        let fail_events = parse_output_line(AgentKind::Antigravity, OutputStream::Stdout, cmd_fail);
        assert_eq!(fail_events.len(), 1);
        assert!(matches!(
            &fail_events[0],
            EventPayload::ToolCallFinished { is_error: true, .. }
        ));
    }

    #[test]
    fn falls_back_to_raw_output_for_plain_lines() {
        let events = parse_output_line(AgentKind::CustomShell, OutputStream::Stdout, "hello world");
        assert_eq!(events.len(), 1);
        assert!(matches!(
            &events[0],
            EventPayload::RawOutput {
                stream: OutputStream::Stdout,
                text
            } if text == "hello world"
        ));
    }

    #[test]
    fn parses_claude_and_pi_text_deltas() {
        let claude_delta = r#"{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Streaming..."}}}"#;
        let events = parse_output_line(AgentKind::ClaudeCode, OutputStream::Stdout, claude_delta);
        assert_eq!(events.len(), 1);
        assert!(matches!(
            &events[0],
            EventPayload::AgentMessageDelta { message_id, role, delta }
                if message_id.as_deref() == Some("stream-block-0")
                && role == "assistant"
                && delta == "Streaming..."
        ));

        let claude_start = r#"{"type":"stream_event","event":{"type":"message_start","message":{"id":"msg_1"}}}"#;
        let start_events =
            parse_output_line(AgentKind::ClaudeCode, OutputStream::Stdout, claude_start);
        assert!(start_events.is_empty());

        let pi_delta = r#"{"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"world"}}"#;
        let pi_events = parse_output_line(AgentKind::Pi, OutputStream::Stdout, pi_delta);
        assert_eq!(pi_events.len(), 1);
        assert!(matches!(
            &pi_events[0],
            EventPayload::AgentMessageDelta { role, delta, .. }
                if role == "assistant" && delta == "world"
        ));
    }

    #[test]
    fn guards_leading_dash_prompts_from_flag_injection() {
        assert_eq!(safe_cli_prompt_arg("- fix bug"), " - fix bug");
        assert_eq!(safe_cli_prompt_arg("--help"), " --help");
        assert_eq!(safe_cli_prompt_arg("normal prompt"), "normal prompt");
    }

    #[test]
    fn headless_cli_agents_respect_require_approval_for_skip_permissions() {
        for kind in [AgentKind::Antigravity, AgentKind::ClaudeCode] {
            let mut job = Job {
                id: Uuid::new_v4(),
                title: "test".to_string(),
                prompt: "Run tests".to_string(),
                agent: kind,
                runtime_plugin_id: None,
                repo_path: "https://example.com/repo.git".to_string(),
                base_branch: None,
                worktree_branch: None,
                workspace_path: None,
                command_override: None,
                model: None,
                status: burl_core::JobStatus::Queued,
                exit_code: None,
                error_message: None,
                created_at: chrono::Utc::now(),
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
            };

            let spec =
                build_launch_spec_with_resolution(&job, PathBuf::from("/workspace"), false)
                    .unwrap();
            assert!(
                spec.args.iter().any(|a| a == "--dangerously-skip-permissions"),
                "expected --dangerously-skip-permissions for {kind:?} when require_approval=false"
            );

            job.require_approval = true;
            let strict_spec =
                build_launch_spec_with_resolution(&job, PathBuf::from("/workspace"), false)
                    .unwrap();
            assert!(
                !strict_spec
                    .args
                    .iter()
                    .any(|a| a == "--dangerously-skip-permissions"),
                "did not expect --dangerously-skip-permissions for {kind:?} when require_approval=true"
            );
        }
    }

    #[test]
    fn cli_launch_spec_forwards_thinking_token_budget_env() {
        let mut job = Job {
            id: Uuid::new_v4(),
            title: "think test".to_string(),
            prompt: "Solve puzzle".to_string(),
            agent: AgentKind::ClaudeCode,
            runtime_plugin_id: None,
            repo_path: "https://example.com/repo.git".to_string(),
            base_branch: None,
            worktree_branch: None,
            workspace_path: None,
            command_override: None,
            model: None,
            status: burl_core::JobStatus::Queued,
            exit_code: None,
            error_message: None,
            created_at: chrono::Utc::now(),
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
            thinking_token_budget: Some(4096),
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
        };

        let spec =
            build_launch_spec_with_resolution(&job, PathBuf::from("/workspace"), false).unwrap();
        assert!(spec
            .env
            .iter()
            .any(|(k, v)| k == "BURL_THINKING_TOKEN_BUDGET" && v == "4096"));
        assert!(spec
            .env
            .iter()
            .any(|(k, v)| k == "MAX_THINKING_TOKENS" && v == "4096"));

        job.agent = AgentKind::Antigravity;
        let non_claude_spec =
            build_launch_spec_with_resolution(&job, PathBuf::from("/workspace"), false).unwrap();
        assert!(non_claude_spec
            .env
            .iter()
            .any(|(k, v)| k == "BURL_THINKING_TOKEN_BUDGET" && v == "4096"));
        assert!(!non_claude_spec
            .env
            .iter()
            .any(|(k, _)| k == "MAX_THINKING_TOKENS"));

        job.thinking_token_budget = None;
        job.agent = AgentKind::ClaudeCode;
        let uncapped_spec =
            build_launch_spec_with_resolution(&job, PathBuf::from("/workspace"), false).unwrap();
        assert!(!uncapped_spec
            .env
            .iter()
            .any(|(k, _)| k == "BURL_THINKING_TOKEN_BUDGET" || k == "MAX_THINKING_TOKENS"));
    }
}
