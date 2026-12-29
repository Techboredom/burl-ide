use crate::{find_executable, parse_output_line, safe_cli_prompt_arg};
use burl_core::{
    validate_model_name, validate_runtime_plugin, AgentKind, AgentPresetInfo, BurlError,
    EventPayload, Job, LaunchSpec, NoticeLevel, OutputStream, Result, RuntimePluginDef,
    RuntimePluginProtocol, StreamJsonMapping,
};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Resolves a runtime plugin's binary on the local host `PATH` (or absolute/relative path).
pub fn resolve_plugin_binary(binary: &str) -> Option<PathBuf> {
    let trimmed = binary.trim();
    if trimmed.is_empty() {
        return None;
    }
    find_executable(trimmed)
}

/// Converts a declarative `RuntimePluginDef` into an `AgentPresetInfo` for `/api/v1/agents`.
pub fn plugin_to_preset_info(plugin: &RuntimePluginDef, source: &str) -> AgentPresetInfo {
    let resolved = resolve_plugin_binary(&plugin.binary);
    AgentPresetInfo {
        kind: AgentKind::Plugin,
        display_name: plugin.display_name.clone(),
        description: plugin.description.clone(),
        default_binary: plugin.binary.clone(),
        resolved_binary: resolved.as_ref().map(|p| p.display().to_string()),
        available: resolved.is_some(),
        supports_model: plugin.supports_model,
        plugin_id: Some(plugin.id.clone()),
        protocol: Some(plugin.protocol.as_str().to_string()),
        source: Some(source.to_string()),
    }
}

/// Renders argv tokens for an ACP runtime plugin (omitting prompt, which is sent over JSON-RPC).
pub fn render_acp_plugin_args(
    plugin: &RuntimePluginDef,
    job: &Job,
    workspace_dir: &Path,
) -> Result<Vec<String>> {
    validate_runtime_plugin(plugin)?;
    let effective_model = effective_plugin_model(plugin, job)?;
    let branch = job
        .worktree_branch
        .as_deref()
        .or(job.base_branch.as_deref())
        .unwrap_or("");
    let workspace = workspace_dir.display().to_string();
    let max_turns = job.max_turns.filter(|&t| t > 0).map(|t| t.to_string());
    let thinking_budget = job
        .thinking_token_budget
        .filter(|&b| b > 0)
        .map(|b| b.to_string());

    let mut args = Vec::new();
    for token in &plugin.args_template {
        if token.contains("{{prompt}}") {
            continue;
        }
        if let Some(rendered) = render_token(
            token,
            "",
            effective_model.as_deref(),
            &workspace,
            max_turns.as_deref(),
            thinking_budget.as_deref(),
            branch,
        ) {
            args.push(rendered);
        }
    }
    Ok(args)
}

/// Builds a concrete `LaunchSpec` for executing a CLI runtime plugin (`stream-json` or `plain-text`).
pub fn build_plugin_launch_spec(
    plugin: &RuntimePluginDef,
    job: &Job,
    workspace_dir: PathBuf,
    resolve_locally: bool,
) -> Result<LaunchSpec> {
    validate_runtime_plugin(plugin)?;
    if plugin.protocol == RuntimePluginProtocol::Acp {
        return Err(BurlError::Agent(format!(
            "runtime plugin '{}' uses ACP protocol and must run via the ACP runner",
            plugin.id
        )));
    }

    let mut env_vars = HashMap::new();
    env_vars.insert("BURL_JOB_ID".to_string(), job.id.to_string());
    env_vars.insert(
        "BURL_AGENT".to_string(),
        AgentKind::Plugin.as_str().to_string(),
    );
    env_vars.insert("BURL_RUNTIME_PLUGIN".to_string(), plugin.id.clone());
    env_vars.insert("TERM".to_string(), "dumb".to_string());
    env_vars.insert("NO_COLOR".to_string(), "1".to_string());
    if let Some(budget) = job.thinking_token_budget.filter(|&b| b > 0) {
        env_vars.insert("BURL_THINKING_TOKEN_BUDGET".to_string(), budget.to_string());
    }

    for (k, v) in &plugin.env_vars {
        let key = k.trim();
        if burl_core::validate_env_key(key).is_err()
            || burl_core::is_blocked_child_env(key)
            || v.contains('\0')
        {
            continue;
        }
        env_vars.insert(key.to_string(), v.clone());
    }

    let effective_model = effective_plugin_model(plugin, job)?;
    let requested_binary = job
        .command_override
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(plugin.binary.trim());

    if requested_binary.starts_with('-')
        || requested_binary
            .chars()
            .any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(BurlError::InvalidRequest(format!(
            "invalid runtime plugin binary '{requested_binary}'"
        )));
    }

    let program = if resolve_locally {
        find_executable(requested_binary)
            .map(|p| p.display().to_string())
            .ok_or_else(|| {
                BurlError::Agent(format!(
                    "runtime plugin '{}' executable '{}' not found on PATH",
                    plugin.id, requested_binary
                ))
            })?
    } else {
        requested_binary.to_string()
    };

    let prompt_arg = safe_cli_prompt_arg(&job.prompt);
    let workspace = workspace_dir.display().to_string();
    let max_turns = job.max_turns.filter(|&t| t > 0).map(|t| t.to_string());
    let thinking_budget = job
        .thinking_token_budget
        .filter(|&b| b > 0)
        .map(|b| b.to_string());
    let branch = job
        .worktree_branch
        .as_deref()
        .or(job.base_branch.as_deref())
        .unwrap_or("");

    let mut used_model_placeholder = false;
    let mut used_max_turns_placeholder = false;
    let mut args = Vec::new();

    for token in &plugin.args_template {
        if token.contains("{{model}}") {
            used_model_placeholder = true;
        }
        if token.contains("{{max_turns}}") {
            used_max_turns_placeholder = true;
        }
        if let Some(rendered) = render_token(
            token,
            &prompt_arg,
            effective_model.as_deref(),
            &workspace,
            max_turns.as_deref(),
            thinking_budget.as_deref(),
            branch,
        ) {
            args.push(rendered);
        }
    }

    if !used_model_placeholder && plugin.supports_model {
        if let (Some(flag), Some(model)) = (
            plugin
                .model_flag
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty()),
            effective_model.as_deref(),
        ) {
            args.push(flag.to_string());
            args.push(model.to_string());
        }
    }

    if !used_max_turns_placeholder {
        if let (Some(flag), Some(turns)) = (
            plugin
                .max_turns_flag
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty()),
            max_turns.as_deref(),
        ) {
            args.push(flag.to_string());
            args.push(turns.to_string());
        }
    }

    args.retain(|s| !s.is_empty());

    Ok(LaunchSpec {
        program,
        args,
        env: env_vars,
        cwd: workspace_dir,
    })
}

fn effective_plugin_model(plugin: &RuntimePluginDef, job: &Job) -> Result<Option<String>> {
    let raw = job
        .model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            plugin
                .default_model
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        });
    match raw {
        Some(m) => {
            validate_model_name(m)?;
            Ok(Some(m.to_string()))
        }
        None => Ok(None),
    }
}

fn render_token(
    token: &str,
    prompt_arg: &str,
    model: Option<&str>,
    workspace: &str,
    max_turns: Option<&str>,
    thinking_token_budget: Option<&str>,
    branch: &str,
) -> Option<String> {
    if token.contains("{{model}}") && model.is_none() {
        return None;
    }
    if token.contains("{{max_turns}}") && max_turns.is_none() {
        return None;
    }
    if token.contains("{{thinking_token_budget}}") && thinking_token_budget.is_none() {
        return None;
    }
    if token == "{{branch}}" && branch.is_empty() {
        return None;
    }
    if token == "{{prompt}}" {
        return Some(prompt_arg.to_string());
    }
    let out = token
        .replace("{{prompt}}", prompt_arg)
        .replace("{{model}}", model.unwrap_or(""))
        .replace("{{workspace}}", workspace)
        .replace("{{max_turns}}", max_turns.unwrap_or(""))
        .replace("{{thinking_token_budget}}", thinking_token_budget.unwrap_or(""))
        .replace("{{branch}}", branch);
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

/// Parses a single stdout/stderr line from a declarative runtime plugin into unified `EventPayload`s.
pub fn parse_plugin_output_line(
    plugin: &RuntimePluginDef,
    stream: OutputStream,
    line: &str,
) -> Vec<EventPayload> {
    if plugin.protocol == RuntimePluginProtocol::PlainText {
        return vec![EventPayload::RawOutput {
            stream,
            text: line.to_string(),
        }];
    }

    let trimmed = line.trim();
    if stream == OutputStream::Stdout && trimmed.starts_with('{') && trimmed.ends_with('}') {
        if let Ok(json) = serde_json::from_str::<Value>(trimmed) {
            if let Some(mapping) = plugin.stream_json.as_ref() {
                if let Some(events) = parse_mapped_stream_json(&json, mapping) {
                    return events;
                }
            }
        }
    }

    parse_output_line(AgentKind::Plugin, stream, line)
}

fn lookup_path<'a>(value: &'a Value, path: &str) -> Option<&'a Value> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut cur = value;
    for segment in trimmed.split('.') {
        if let Ok(idx) = segment.parse::<usize>() {
            cur = cur.get(idx)?;
        } else {
            cur = cur.get(segment)?;
        }
    }
    Some(cur)
}

fn value_as_nonempty_str(v: &Value) -> Option<String> {
    match v {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        _ => None,
    }
}

fn matches_any_type(candidates: &[String], actual: &str) -> bool {
    candidates.iter().any(|c| c.eq_ignore_ascii_case(actual))
}

fn parse_mapped_stream_json(
    json: &Value,
    mapping: &StreamJsonMapping,
) -> Option<Vec<EventPayload>> {
    let type_path = mapping.type_field.as_deref().unwrap_or("type");
    let event_type = lookup_path(json, type_path)
        .and_then(Value::as_str)
        .unwrap_or("");
    let nested_item_type = lookup_path(json, "item.type")
        .and_then(Value::as_str)
        .unwrap_or("");

    let mut out = Vec::new();
    let mut matched = false;

    // 1. Streaming text deltas
    if !event_type.is_empty() && matches_any_type(&mapping.text_delta_types, event_type) {
        matched = true;
        let text = mapping
            .text_field
            .as_deref()
            .and_then(|p| lookup_path(json, p))
            .and_then(value_as_nonempty_str)
            .or_else(|| json.get("delta").and_then(value_as_nonempty_str))
            .or_else(|| json.get("text").and_then(value_as_nonempty_str));
        if let Some(delta) = text {
            out.push(EventPayload::AgentMessageDelta {
                message_id: lookup_path(json, "item.id")
                    .or_else(|| json.get("id"))
                    .and_then(Value::as_str)
                    .map(ToString::to_string),
                role: "assistant".to_string(),
                delta,
            });
        }
    }

    // 2. Tool call started / finished (top-level event_type or nested item.type)
    let is_tool_use = (!event_type.is_empty()
        && matches_any_type(&mapping.tool_use_types, event_type))
        || (!nested_item_type.is_empty()
            && matches_any_type(&mapping.tool_use_types, nested_item_type));
    let is_tool_result = (!event_type.is_empty()
        && matches_any_type(&mapping.tool_result_types, event_type))
        || (!nested_item_type.is_empty()
            && matches_any_type(&mapping.tool_result_types, nested_item_type));

    if is_tool_use {
        matched = true;
        let tool = mapping
            .tool_name_field
            .as_deref()
            .and_then(|p| lookup_path(json, p))
            .and_then(Value::as_str)
            .or_else(|| json.get("tool").and_then(Value::as_str))
            .or_else(|| json.get("name").and_then(Value::as_str))
            .unwrap_or("tool")
            .to_string();
        let input = mapping
            .tool_input_field
            .as_deref()
            .and_then(|p| lookup_path(json, p))
            .cloned()
            .unwrap_or_else(|| json!({}));
        let call_id = lookup_path(json, "item.id")
            .or_else(|| json.get("call_id"))
            .or_else(|| json.get("id"))
            .and_then(Value::as_str)
            .map(ToString::to_string);

        out.push(EventPayload::ToolCallStarted {
            call_id: call_id.clone(),
            tool: tool.clone(),
            input,
            subagent: None,
        });

        // If the same event already carries aggregated output (e.g., Codex item.completed command_execution),
        // also emit ToolCallFinished so the UI shows the command output inline.
        if let Some(output_val) = mapping
            .tool_output_field
            .as_deref()
            .and_then(|p| lookup_path(json, p))
        {
            let output_str = match output_val {
                Value::String(s) => Some(s.clone()),
                Value::Null => None,
                other => Some(other.to_string()),
            };
            if output_str.is_some() {
                let is_error = lookup_path(json, "item.exit_code")
                    .and_then(Value::as_i64)
                    .map(|c| c != 0)
                    .or_else(|| json.get("is_error").and_then(Value::as_bool))
                    .unwrap_or(false);
                out.push(EventPayload::ToolCallFinished {
                    call_id,
                    tool: Some(tool),
                    output: output_str,
                    is_error,
                    subagent: None,
                });
            }
        }
    } else if is_tool_result {
        matched = true;
        let tool = mapping
            .tool_name_field
            .as_deref()
            .and_then(|p| lookup_path(json, p))
            .and_then(Value::as_str)
            .map(ToString::to_string);
        let output = mapping
            .tool_output_field
            .as_deref()
            .and_then(|p| lookup_path(json, p))
            .or_else(|| json.get("output"))
            .or_else(|| json.get("result"))
            .and_then(|v| match v {
                Value::String(s) => Some(s.clone()),
                Value::Null => None,
                other => Some(other.to_string()),
            });
        let call_id = lookup_path(json, "item.id")
            .or_else(|| json.get("call_id"))
            .or_else(|| json.get("id"))
            .and_then(Value::as_str)
            .map(ToString::to_string);
        let is_error = json
            .get("is_error")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        out.push(EventPayload::ToolCallFinished {
            call_id,
            tool,
            output,
            is_error,
            subagent: None,
        });
    } else if !event_type.is_empty() && matches_any_type(&mapping.assistant_types, event_type) {
        matched = true;
        let text = mapping
            .text_field
            .as_deref()
            .and_then(|p| lookup_path(json, p))
            .and_then(value_as_nonempty_str)
            .or_else(|| json.get("text").and_then(value_as_nonempty_str))
            .or_else(|| json.get("message").and_then(value_as_nonempty_str));
        if let Some(text) = text {
            if !text.trim().is_empty() {
                out.push(EventPayload::AgentMessage {
                    role: "assistant".to_string(),
                    text,
                });
            }
        }
    }

    // 3. Error events
    if !event_type.is_empty() && matches_any_type(&mapping.error_types, event_type) {
        matched = true;
        let msg = lookup_path(json, "error.message")
            .and_then(value_as_nonempty_str)
            .or_else(|| json.get("message").and_then(value_as_nonempty_str))
            .or_else(|| json.get("error").and_then(value_as_nonempty_str))
            .or_else(|| {
                mapping
                    .text_field
                    .as_deref()
                    .and_then(|p| lookup_path(json, p))
                    .and_then(value_as_nonempty_str)
            })
            .unwrap_or_else(|| json.to_string());
        out.push(EventPayload::SystemNotice {
            level: NoticeLevel::Error,
            message: msg,
        });
    }

    // 4. Token usage & cost
    let input_tokens = mapping
        .usage_input_field
        .as_deref()
        .and_then(|p| lookup_path(json, p))
        .and_then(Value::as_u64);
    let output_tokens = mapping
        .usage_output_field
        .as_deref()
        .and_then(|p| lookup_path(json, p))
        .and_then(Value::as_u64);
    let cost = mapping
        .cost_field
        .as_deref()
        .and_then(|p| lookup_path(json, p))
        .and_then(Value::as_f64);

    if input_tokens.is_some() || output_tokens.is_some() || cost.is_some() {
        matched = true;
        let inp = input_tokens.unwrap_or(0);
        let outp = output_tokens.unwrap_or(0);
        out.push(EventPayload::UsageUpdated {
            turn: 1,
            input_tokens: inp,
            output_tokens: outp,
            total_tokens: inp.saturating_add(outp),
            estimated_cost_usd: cost,
        });
    }

    if matched && !out.is_empty() {
        Some(out)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use burl_core::{starter_runtime_plugins, JobStatus, JobVisibility};
    use chrono::Utc;
    use std::collections::BTreeMap;
    use uuid::Uuid;

    fn sample_plugin_job(plugin_id: &str, prompt: &str, model: Option<&str>) -> Job {
        Job {
            id: Uuid::new_v4(),
            title: "Plugin test".to_string(),
            prompt: prompt.to_string(),
            agent: AgentKind::Plugin,
            runtime_plugin_id: Some(plugin_id.to_string()),
            repo_path: "/tmp/repo".to_string(),
            base_branch: Some("main".to_string()),
            worktree_branch: Some("burl/test".to_string()),
            workspace_path: Some("/tmp/ws".to_string()),
            command_override: None,
            model: model.map(ToString::to_string),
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
            max_turns: Some(5),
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

    #[test]
    fn builds_plugin_launch_spec_with_template_and_flag_safety() {
        let mut codex = starter_runtime_plugins()
            .into_iter()
            .find(|p| p.id == "codex")
            .unwrap();
        codex.max_turns_flag = Some("--max-turns".to_string());
        let job = sample_plugin_job("codex", "--leading-dash prompt", Some("o4-mini"));
        codex.env_vars = BTreeMap::from([
            ("CUSTOM_FLAG".to_string(), "1".to_string()),
            ("BURL_TOKEN".to_string(), "forbidden".to_string()),
        ]);
        assert!(build_plugin_launch_spec(&codex, &job, PathBuf::from("/tmp/ws"), false).is_err());

        codex.env_vars.remove("BURL_TOKEN");
        let spec = build_plugin_launch_spec(&codex, &job, PathBuf::from("/tmp/ws"), false).unwrap();

        assert_eq!(spec.program, "codex");
        assert_eq!(
            spec.args,
            vec![
                "exec",
                "--json",
                "--full-auto",
                "--skip-git-repo-check",
                " --leading-dash prompt",
                "--model",
                "o4-mini",
                "--max-turns",
                "5"
            ]
        );
        assert_eq!(spec.env.get("CUSTOM_FLAG").map(String::as_str), Some("1"));
        assert!(!spec.env.contains_key("BURL_TOKEN"));
        assert_eq!(
            spec.env.get("BURL_RUNTIME_PLUGIN").map(String::as_str),
            Some("codex")
        );
    }

    #[test]
    fn parses_codex_stream_json_events() {
        let codex = starter_runtime_plugins()
            .into_iter()
            .find(|p| p.id == "codex")
            .unwrap();

        let msg_line = r#"{"type":"item.completed","item":{"id":"i1","type":"agent_message","text":"All tests pass."}}"#;
        let events = parse_plugin_output_line(&codex, OutputStream::Stdout, msg_line);
        assert!(matches!(
            events.as_slice(),
            [EventPayload::AgentMessage { text, .. }] if text == "All tests pass."
        ));

        let cmd_line = r#"{"type":"item.completed","item":{"id":"c1","type":"command_execution","command":"cargo test","aggregated_output":"ok","exit_code":0}}"#;
        let cmd_events = parse_plugin_output_line(&codex, OutputStream::Stdout, cmd_line);
        assert_eq!(cmd_events.len(), 2);
        assert!(matches!(
            cmd_events[0],
            EventPayload::ToolCallStarted { .. }
        ));
        assert!(matches!(
            cmd_events[1],
            EventPayload::ToolCallFinished {
                is_error: false,
                ..
            }
        ));

        let usage_line =
            r#"{"type":"turn.completed","usage":{"input_tokens":120,"output_tokens":45}}"#;
        let usage_events = parse_plugin_output_line(&codex, OutputStream::Stdout, usage_line);
        assert!(matches!(
            usage_events.as_slice(),
            [EventPayload::UsageUpdated {
                input_tokens: 120,
                output_tokens: 45,
                total_tokens: 165,
                ..
            }]
        ));
    }

    #[test]
    fn parses_plain_text_plugin_as_raw_output() {
        let aider = starter_runtime_plugins()
            .into_iter()
            .find(|p| p.id == "aider")
            .unwrap();
        let events = parse_plugin_output_line(&aider, OutputStream::Stdout, r#"{"not":"parsed"}"#);
        assert!(matches!(
            events.as_slice(),
            [EventPayload::RawOutput { text, .. }] if text == r#"{"not":"parsed"}"#
        ));
    }
}
