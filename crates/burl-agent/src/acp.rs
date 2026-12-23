use crate::control::AgentControl;
use crate::tools::{canonical_rel_path_for_policy, ensure_writable_jailed_path, resolve_jailed_path};
use burl_core::{
    BurlError, EventPayload, Job, NoticeLevel, OutputStream, PlanEntry, PlanEntryStatus,
    PolicyAction, Result,
};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{ChildStdin, Command};
use tokio::sync::mpsc;
use tracing::{debug, warn};

#[cfg(unix)]
use std::os::unix::process::CommandExt;

/// Resolves the ACP server command `(program, args)` from explicit override,
/// `BURL_ACP_CMD`, or available local ACP-capable CLIs (`agy acp`, `opencode acp`).
pub fn resolve_acp_command(override_cmd: Option<&str>) -> Option<(String, Vec<String>)> {
    if let Some(raw) = override_cmd.map(str::trim).filter(|s| !s.is_empty()) {
        return split_command(raw);
    }

    if let Ok(raw) = std::env::var("BURL_ACP_CMD") {
        if !raw.trim().is_empty() {
            return split_command(raw.trim());
        }
    }

    if let Some(agy) = crate::resolve_binary(burl_core::AgentKind::Antigravity, None) {
        return Some((agy.display().to_string(), vec!["acp".to_string()]));
    }
    if let Some(opencode) = crate::resolve_binary(burl_core::AgentKind::OpenCode, None) {
        return Some((opencode.display().to_string(), vec!["acp".to_string()]));
    }

    None
}

fn split_command(raw: &str) -> Option<(String, Vec<String>)> {
    let mut parts = raw.split_whitespace();
    let program = parts.next()?.to_string();
    let args = parts.map(ToString::to_string).collect();
    Some((program, args))
}

/// Runs a job through an Agent Client Protocol (ACP) JSON-RPC 2.0 stdio server,
/// supporting HITL permission approvals, pause/resume, steering follow-up turns,
/// and optional pre-wrapped sandbox invocation (e.g. Bubblewrap `bwrap`).
#[allow(clippy::too_many_arguments)]
pub async fn run_acp_job_with_config(
    job: &Job,
    workspace_dir: PathBuf,
    binary_override: Option<&str>,
    extra_args: &[String],
    extra_env: &std::collections::BTreeMap<String, String>,
    event_tx: mpsc::Sender<EventPayload>,
    mut control: AgentControl,
    sandbox_exec: Option<(String, Vec<String>)>,
) -> Result<()> {
    let (spawn_program, spawn_args, display_cmd) = if let Some((wrap_bin, wrap_args)) = sandbox_exec
    {
        let label = format!("sandboxed ACP via `{wrap_bin}`");
        (wrap_bin, wrap_args, label)
    } else {
        let cmd_override = job.command_override.as_deref().or(binary_override);
        let (program, mut args) = resolve_acp_command(cmd_override).ok_or_else(|| {
            BurlError::Agent(
                "No ACP-capable agent CLI found (install `agy` or `opencode`, or set command_override / BURL_ACP_CMD)"
                    .to_string(),
            )
        })?;
        args.extend(extra_args.iter().cloned());
        let label = format!("`{} {}`", program, args.join(" "));
        (program, args, label)
    };

    let _ = event_tx
        .send(EventPayload::SystemNotice {
            level: NoticeLevel::Info,
            message: format!(
                "Starting ACP session via {} in {}",
                display_cmd,
                workspace_dir.display()
            ),
        })
        .await;

    let mut std_cmd = std::process::Command::new(&spawn_program);
    burl_core::scrub_std_command_env(&mut std_cmd);
    for (k, v) in extra_env {
        if k.eq_ignore_ascii_case("BURL_USER_HOME_DIR")
            || k.eq_ignore_ascii_case("BURL_USER_HOME_SUBPATH")
        {
            continue;
        }
        if burl_core::validate_env_key(k).is_ok()
            && !burl_core::is_blocked_child_env(k)
            && !v.contains('\0')
        {
            std_cmd.env(k, v);
        }
    }
    std_cmd
        .args(&spawn_args)
        .current_dir(&workspace_dir)
        .env("BURL_JOB_ID", job.id.to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    #[cfg(unix)]
    {
        std_cmd.process_group(0);
    }

    let mut tokio_cmd = Command::from(std_cmd);
    tokio_cmd.kill_on_drop(true);
    let mut child = tokio_cmd.spawn().map_err(|e| {
        BurlError::Agent(format!(
            "failed to spawn ACP server '{spawn_program}': {e}"
        ))
    })?;

    let pid = child.id();
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| BurlError::Agent("ACP child stdin unavailable".into()))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| BurlError::Agent("ACP child stdout unavailable".into()))?;
    let stderr = child.stderr.take();

    let stderr_task = stderr.map(|err| {
        let tx = event_tx.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(err).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if !line.trim().is_empty() {
                    let _ = tx
                        .send(EventPayload::RawOutput {
                            stream: OutputStream::Stderr,
                            text: line,
                        })
                        .await;
                }
            }
        })
    });

    let mut stdout_lines = BufReader::new(stdout).lines();
    let mut next_id: u64 = 1;
    let mut msg_buf = String::new();
    let mut thought_buf = String::new();

    // 1. JSON-RPC `initialize`
    let init_id = next_id;
    next_id += 1;
    send_rpc(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": init_id,
            "method": "initialize",
            "params": {
                "protocolVersion": 1,
                "clientCapabilities": {
                    "fs": {
                        "readTextFile": true,
                        "writeTextFile": true
                    },
                    "terminal": false
                },
                "clientInfo": {
                    "name": "burl",
                    "version": env!("CARGO_PKG_VERSION")
                }
            }
        }),
    )
    .await?;

    let init_resp = wait_for_response(
        init_id,
        &mut stdout_lines,
        &mut stdin,
        &workspace_dir,
        &event_tx,
        &mut msg_buf,
        &mut thought_buf,
        &mut control,
    )
    .await?;
    debug!(result = %init_resp, "ACP initialize succeeded");

    // 2. JSON-RPC `session/new`
    let new_session_id = next_id;
    next_id += 1;
    send_rpc(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": new_session_id,
            "method": "session/new",
            "params": {
                "cwd": workspace_dir.display().to_string(),
                "mcpServers": []
            }
        }),
    )
    .await?;

    let session_resp = wait_for_response(
        new_session_id,
        &mut stdout_lines,
        &mut stdin,
        &workspace_dir,
        &event_tx,
        &mut msg_buf,
        &mut thought_buf,
        &mut control,
    )
    .await?;

    let session_id = session_resp
        .get("sessionId")
        .and_then(Value::as_str)
        .ok_or_else(|| BurlError::Agent("ACP session/new response missing sessionId".into()))?
        .to_string();

    let _ = event_tx
        .send(EventPayload::SystemNotice {
            level: NoticeLevel::Info,
            message: format!("ACP session established ({session_id})"),
        })
        .await;

    // 3. Run initial prompt + any mid-run steering messages injected during execution
    let mut pending_prompts = vec![job.prompt.clone()];
    let mut final_res: Result<Value> = Ok(Value::Null);

    while let Some(prompt_text) = pending_prompts.pop() {
        control.wait_if_paused().await?;

        let prompt_id = next_id;
        next_id += 1;
        send_rpc(
            &mut stdin,
            &json!({
                "jsonrpc": "2.0",
                "id": prompt_id,
                "method": "session/prompt",
                "params": {
                    "sessionId": session_id,
                    "prompt": [
                        {
                            "type": "text",
                            "text": prompt_text
                        }
                    ]
                }
            }),
        )
        .await?;

        let prompt_res = wait_for_response(
            prompt_id,
            &mut stdout_lines,
            &mut stdin,
            &workspace_dir,
            &event_tx,
            &mut msg_buf,
            &mut thought_buf,
            &mut control,
        )
        .await;

        flush_buffers(&mut msg_buf, &mut thought_buf, &event_tx).await;

        match prompt_res {
            Ok(val) => {
                final_res = Ok(val);
                let steered = control.drain_steering();
                if !steered.is_empty() {
                    // Push in reverse so FIFO order is preserved when popping
                    for msg in steered.into_iter().rev() {
                        pending_prompts.push(msg);
                    }
                }
            }
            Err(e) => {
                final_res = Err(e);
                break;
            }
        }
    }

    if control.cancel.is_cancelled() {
        let _ = send_rpc(
            &mut stdin,
            &json!({
                "jsonrpc": "2.0",
                "method": "session/cancel",
                "params": { "sessionId": session_id }
            }),
        )
        .await;
    }

    drop(stdin);
    terminate_child(pid, &mut child).await;
    if let Some(t) = stderr_task {
        let _ = t.await;
    }

    match final_res {
        Ok(res) => {
            if let Some(stop_reason) = res.get("stopReason").and_then(Value::as_str) {
                let _ = event_tx
                    .send(EventPayload::SystemNotice {
                        level: NoticeLevel::Info,
                        message: format!("ACP turn completed (stopReason: {stop_reason})"),
                    })
                    .await;
            }
            Ok(())
        }
        Err(e) => Err(e),
    }
}

async fn send_rpc(stdin: &mut ChildStdin, msg: &Value) -> Result<()> {
    let mut line = serde_json::to_string(msg)
        .map_err(|e| BurlError::Agent(format!("failed to serialize ACP JSON-RPC: {e}")))?;
    line.push('\n');
    stdin.write_all(line.as_bytes()).await?;
    stdin.flush().await?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn wait_for_response(
    expected_id: u64,
    stdout_lines: &mut tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
    stdin: &mut ChildStdin,
    workspace_dir: &Path,
    event_tx: &mpsc::Sender<EventPayload>,
    msg_buf: &mut String,
    thought_buf: &mut String,
    control: &mut AgentControl,
) -> Result<Value> {
    let mut flush_interval = tokio::time::interval(std::time::Duration::from_millis(400));
    flush_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        tokio::select! {
            _ = control.cancel.cancelled() => {
                return Err(BurlError::Agent("ACP session cancelled".to_string()));
            }
            _ = flush_interval.tick() => {
                if msg_buf.contains("\n\n") || msg_buf.len() > 600 {
                    flush_text_buf(msg_buf, event_tx, false).await;
                }
                if thought_buf.contains("\n\n") || thought_buf.len() > 600 {
                    flush_text_buf(thought_buf, event_tx, true).await;
                }
            }
            line_res = stdout_lines.next_line() => {
                let line = match line_res? {
                    Some(l) => l,
                    None => {
                        return Err(BurlError::Agent(
                            "ACP server closed stdout unexpectedly before responding".into()
                        ));
                    }
                };

                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }

                let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
                    let _ = event_tx
                        .send(EventPayload::RawOutput {
                            stream: OutputStream::Stdout,
                            text: line,
                        })
                        .await;
                    continue;
                };

                if val.get("method").is_none() && val.get("id").is_some() {
                    let resp_id = val.get("id").and_then(Value::as_u64);
                    if resp_id == Some(expected_id) {
                        if let Some(err) = val.get("error") {
                            let msg = err
                                .get("message")
                                .and_then(Value::as_str)
                                .unwrap_or("ACP JSON-RPC error");
                            return Err(BurlError::Agent(format!("ACP error: {msg}")));
                        }
                        return Ok(val.get("result").cloned().unwrap_or(Value::Null));
                    }
                    continue;
                }

                if let (Some(req_id), Some(method)) = (val.get("id"), val.get("method").and_then(Value::as_str)) {
                    let params = val.get("params").cloned().unwrap_or(Value::Null);
                    flush_buffers(msg_buf, thought_buf, event_tx).await;
                    handle_agent_request(req_id, method, &params, stdin, workspace_dir, event_tx, control).await?;
                    continue;
                }

                if let Some(method) = val.get("method").and_then(Value::as_str) {
                    if method == "session/update" {
                        if let Some(params) = val.get("params") {
                            handle_session_update(params, msg_buf, thought_buf, event_tx).await;
                        }
                    }
                }
            }
        }
    }
}

async fn handle_session_update(
    params: &Value,
    msg_buf: &mut String,
    thought_buf: &mut String,
    event_tx: &mpsc::Sender<EventPayload>,
) {
    let Some(update) = params.get("update") else {
        return;
    };
    let kind = update
        .get("sessionUpdate")
        .and_then(Value::as_str)
        .unwrap_or("");

    match kind {
        "agent_message_chunk" => {
            flush_text_buf(thought_buf, event_tx, true).await;
            if let Some(text) = update.pointer("/content/text").and_then(Value::as_str) {
                msg_buf.push_str(text);
            }
        }
        "agent_thought_chunk" => {
            flush_text_buf(msg_buf, event_tx, false).await;
            if let Some(text) = update.pointer("/content/text").and_then(Value::as_str) {
                thought_buf.push_str(text);
            }
        }
        "tool_call" => {
            flush_buffers(msg_buf, thought_buf, event_tx).await;
            let call_id = update
                .get("toolCallId")
                .and_then(Value::as_str)
                .map(ToString::to_string);
            let tool = update
                .get("title")
                .or_else(|| update.get("kind"))
                .and_then(Value::as_str)
                .unwrap_or("tool")
                .to_string();
            let input = update
                .get("rawInput")
                .cloned()
                .unwrap_or_else(|| update.clone());
            let _ = event_tx
                .send(EventPayload::ToolCallStarted {
                    call_id,
                    tool,
                    input,
                    subagent: None,
                })
                .await;
        }
        "tool_call_update" => {
            let status = update.get("status").and_then(Value::as_str).unwrap_or("");
            if status == "completed" || status == "failed" {
                flush_buffers(msg_buf, thought_buf, event_tx).await;
                let call_id = update
                    .get("toolCallId")
                    .and_then(Value::as_str)
                    .map(ToString::to_string);
                let tool = update
                    .get("title")
                    .and_then(Value::as_str)
                    .map(ToString::to_string);
                let output = extract_acp_tool_output(update);
                let _ = event_tx
                    .send(EventPayload::ToolCallFinished {
                        call_id,
                        tool,
                        output,
                        is_error: status == "failed",
                        subagent: None,
                    })
                    .await;
            }
        }
        "plan" => {
            flush_buffers(msg_buf, thought_buf, event_tx).await;
            if let Some(raw_entries) = update.get("entries").and_then(Value::as_array) {
                let entries = raw_entries
                    .iter()
                    .filter_map(|item| {
                        let content = item.get("content")?.as_str()?.to_string();
                        let status = match item.get("status").and_then(Value::as_str) {
                            Some("completed") => PlanEntryStatus::Completed,
                            Some("in_progress") => PlanEntryStatus::InProgress,
                            _ => PlanEntryStatus::Pending,
                        };
                        let priority = item
                            .get("priority")
                            .and_then(Value::as_str)
                            .map(ToString::to_string);
                        Some(PlanEntry {
                            content,
                            status,
                            priority,
                        })
                    })
                    .collect::<Vec<_>>();

                if !entries.is_empty() {
                    let _ = event_tx.send(EventPayload::PlanUpdated { entries }).await;
                }
            }
        }
        _ => {}
    }
}

fn extract_acp_tool_output(update: &Value) -> Option<String> {
    if let Some(raw) = update.get("rawOutput") {
        if let Some(s) = raw.as_str() {
            return Some(s.to_string());
        }
        return Some(serde_json::to_string_pretty(raw).unwrap_or_else(|_| raw.to_string()));
    }
    if let Some(arr) = update.get("content").and_then(Value::as_array) {
        let parts: Vec<String> = arr
            .iter()
            .filter_map(|item| {
                item.pointer("/content/text")
                    .or_else(|| item.get("text"))
                    .and_then(Value::as_str)
                    .map(ToString::to_string)
            })
            .collect();
        if !parts.is_empty() {
            return Some(parts.join("\n"));
        }
    }
    None
}

async fn handle_agent_request(
    req_id: &Value,
    method: &str,
    params: &Value,
    stdin: &mut ChildStdin,
    workspace_dir: &Path,
    event_tx: &mpsc::Sender<EventPayload>,
    control: &AgentControl,
) -> Result<()> {
    match method {
        "fs/read_text_file" => {
            let path_str = params.get("path").and_then(Value::as_str).unwrap_or("");
            match resolve_jailed_path(workspace_dir, path_str)
                .and_then(|p| std::fs::read_to_string(p).map_err(BurlError::Io))
            {
                Ok(content) => {
                    send_rpc(
                        stdin,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": req_id,
                            "result": { "content": content }
                        }),
                    )
                    .await?;
                }
                Err(e) => {
                    send_rpc(
                        stdin,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": req_id,
                            "error": { "code": -32000, "message": e.to_string() }
                        }),
                    )
                    .await?;
                }
            }
        }
        "fs/write_text_file" => {
            let path_str = params.get("path").and_then(Value::as_str).unwrap_or("");
            let content = params.get("content").and_then(Value::as_str).unwrap_or("");
            let canonical_rel = canonical_rel_path_for_policy(workspace_dir, path_str);
            let policy = control.policy.evaluate_path(&canonical_rel);
            if policy.action == PolicyAction::Deny {
                let msg = format!(
                    "Write to '{}' blocked by policy rule '{}': {}",
                    path_str,
                    policy.rule_name.as_deref().unwrap_or("policy"),
                    policy.reason
                );
                let _ = event_tx
                    .send(EventPayload::SystemNotice {
                        level: NoticeLevel::Warn,
                        message: msg.clone(),
                    })
                    .await;
                send_rpc(
                    stdin,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "error": { "code": -32001, "message": msg }
                    }),
                )
                .await?;
                return Ok(());
            }
            if policy.action == PolicyAction::RequireApproval {
                let approval_id = format!("acp-write-{req_id}");
                let decision = control
                    .request_approval(
                        approval_id,
                        "write_file".to_string(),
                        format!(
                            "Policy `{}` requires approval to write `{}`",
                            policy.rule_name.as_deref().unwrap_or("guardrail"),
                            path_str
                        ),
                        json!({ "path": path_str }),
                    )
                    .await?;
                if !decision.approved {
                    send_rpc(
                        stdin,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": req_id,
                            "error": { "code": -32001, "message": "Write denied by user" }
                        }),
                    )
                    .await?;
                    return Ok(());
                }
            }
            let res = ensure_writable_jailed_path(workspace_dir, path_str).and_then(|p| {
                if let Some(parent) = p.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::write(p, content)?;
                Ok(())
            });
            match res {
                Ok(()) => {
                    send_rpc(
                        stdin,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": req_id,
                            "result": {}
                        }),
                    )
                    .await?;
                }
                Err(e) => {
                    send_rpc(
                        stdin,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": req_id,
                            "error": { "code": -32000, "message": e.to_string() }
                        }),
                    )
                    .await?;
                }
            }
        }
        "session/request_permission" => {
            let title = params
                .pointer("/toolCall/title")
                .and_then(Value::as_str)
                .unwrap_or("tool action")
                .to_string();
            let allow_option = params
                .get("options")
                .and_then(Value::as_array)
                .and_then(|opts| {
                    opts.iter()
                        .find(|o| {
                            matches!(
                                o.get("kind").and_then(Value::as_str),
                                Some("allow_once") | Some("allow_always")
                            )
                        })
                        .or_else(|| opts.first())
                        .and_then(|o| o.get("optionId"))
                        .and_then(Value::as_str)
                })
                .unwrap_or("allow_once")
                .to_string();

            let reject_option = params
                .get("options")
                .and_then(Value::as_array)
                .and_then(|opts| {
                    opts.iter()
                        .find(|o| {
                            matches!(
                                o.get("kind").and_then(Value::as_str),
                                Some("reject_once") | Some("reject_always")
                            )
                        })
                        .and_then(|o| o.get("optionId"))
                        .and_then(Value::as_str)
                })
                .map(ToString::to_string);

            let perm_cmd = params
                .pointer("/toolCall/rawInput/command")
                .and_then(Value::as_str)
                .unwrap_or(&title);
            let perm_policy = control.policy.evaluate_command(perm_cmd);
            if perm_policy.action == PolicyAction::Deny {
                let _ = event_tx
                    .send(EventPayload::SystemNotice {
                        level: NoticeLevel::Warn,
                        message: format!(
                            "ACP action '{}' blocked by policy rule '{}'",
                            title,
                            perm_policy.rule_name.as_deref().unwrap_or("policy")
                        ),
                    })
                    .await;
                let outcome = if let Some(rej) = reject_option {
                    json!({ "outcome": "selected", "optionId": rej })
                } else {
                    json!({ "outcome": "cancelled" })
                };
                send_rpc(
                    stdin,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "result": { "outcome": outcome }
                    }),
                )
                .await?;
            } else if control.require_approval || perm_policy.action == PolicyAction::RequireApproval {
                let approval_id = format!("acp-{req_id}");
                let input = params
                    .get("toolCall")
                    .cloned()
                    .unwrap_or_else(|| params.clone());
                let decision = control
                    .request_approval(approval_id, "acp_permission".to_string(), title, input)
                    .await?;

                let outcome = if decision.approved {
                    json!({ "outcome": "selected", "optionId": allow_option })
                } else if let Some(rej) = reject_option {
                    json!({ "outcome": "selected", "optionId": rej })
                } else {
                    json!({ "outcome": "cancelled" })
                };

                send_rpc(
                    stdin,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "result": { "outcome": outcome }
                    }),
                )
                .await?;
            } else {
                let _ = event_tx
                    .send(EventPayload::SystemNotice {
                        level: NoticeLevel::Info,
                        message: format!(
                            "ACP permission auto-approved for '{title}' ({allow_option})"
                        ),
                    })
                    .await;

                send_rpc(
                    stdin,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "result": {
                            "outcome": {
                                "outcome": "selected",
                                "optionId": allow_option
                            }
                        }
                    }),
                )
                .await?;
            }
        }
        other => {
            warn!(method = other, "unhandled ACP agent request");
            send_rpc(
                stdin,
                &json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "error": { "code": -32601, "message": format!("method not implemented: {other}") }
                }),
            )
            .await?;
        }
    }
    Ok(())
}

async fn flush_text_buf(buf: &mut String, event_tx: &mpsc::Sender<EventPayload>, is_thought: bool) {
    if !buf.trim().is_empty() {
        let text = std::mem::take(buf);
        let payload = if is_thought {
            EventPayload::Thinking { text }
        } else {
            EventPayload::AgentMessage {
                role: "assistant".to_string(),
                text,
            }
        };
        let _ = event_tx.send(payload).await;
    } else {
        buf.clear();
    }
}

async fn flush_buffers(
    msg_buf: &mut String,
    thought_buf: &mut String,
    event_tx: &mpsc::Sender<EventPayload>,
) {
    flush_text_buf(thought_buf, event_tx, true).await;
    flush_text_buf(msg_buf, event_tx, false).await;
}

async fn terminate_child(pid: Option<u32>, child: &mut tokio::process::Child) {
    let wait_ok = tokio::time::timeout(std::time::Duration::from_secs(2), child.wait()).await;
    if wait_ok.is_ok() {
        return;
    }

    #[cfg(unix)]
    if let Some(pid) = pid {
        let pgid = format!("-{pid}");
        let _ = Command::new("/bin/kill")
            .args(["-TERM", &pgid])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await;
        if tokio::time::timeout(std::time::Duration::from_secs(2), child.wait())
            .await
            .is_err()
        {
            let _ = Command::new("/bin/kill")
                .args(["-KILL", &pgid])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .await;
            let _ = child.wait().await;
        }
        return;
    }

    let _ = child.kill().await;
    let _ = child.wait().await;
}
