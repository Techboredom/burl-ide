use crate::control::AgentControl;
use crate::tools::{execute_tool, resolve_jailed_path, tool_definitions};
use burl_core::{
    sha256_hex, ApprovalOutcome, BurlError, EventPayload, FileChangeKind, Job, NoticeLevel,
    PolicyAction, PolicyDecision, Result,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::PathBuf;
use tokio::sync::mpsc;
use tracing::debug;

const MAX_TURNS_PER_RUN: u32 = 30;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LlmProvider {
    Anthropic,
    OpenAiCompatible,
}

#[derive(Debug, Clone)]
pub struct NativeProviderConfig {
    pub provider: LlmProvider,
    pub base_url: String,
    pub api_key: String,
    pub model: String,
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

    // Explicit provider prefixes: `anthropic/<model>`, `openai/<model>`, `ollama/<model>`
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

    // Custom OpenAI-compatible endpoint (e.g., OpenRouter, vLLM, LiteLLM, local Ollama)
    if let Ok(base_url) = std::env::var("BURL_LLM_BASE_URL") {
        if !base_url.trim().is_empty() {
            let api_key = std::env::var("BURL_LLM_API_KEY")
                .or_else(|_| std::env::var("OPENAI_API_KEY"))
                .unwrap_or_default();
            let model = req
                .map(ToString::to_string)
                .or_else(|| std::env::var("BURL_LLM_MODEL").ok())
                .unwrap_or_else(|| "gpt-4o-mini".to_string());
            return Some(NativeProviderConfig {
                provider: LlmProvider::OpenAiCompatible,
                base_url,
                api_key,
                model,
            });
        }
    }

    // Default Anthropic
    if let Ok(api_key) = std::env::var("ANTHROPIC_API_KEY") {
        if !api_key.trim().is_empty() {
            let base_url = std::env::var("ANTHROPIC_BASE_URL")
                .unwrap_or_else(|_| "https://api.anthropic.com".to_string());
            let model = req
                .map(ToString::to_string)
                .or_else(|| std::env::var("BURL_LLM_MODEL").ok())
                .unwrap_or_else(|| "claude-sonnet-4-20250514".to_string());
            return Some(NativeProviderConfig {
                provider: LlmProvider::Anthropic,
                base_url,
                api_key,
                model,
            });
        }
    }

    // Default OpenAI
    if let Ok(api_key) = std::env::var("OPENAI_API_KEY") {
        if !api_key.trim().is_empty() {
            let base_url = std::env::var("OPENAI_BASE_URL")
                .unwrap_or_else(|_| "https://api.openai.com/v1".to_string());
            let model = req
                .map(ToString::to_string)
                .or_else(|| std::env::var("BURL_LLM_MODEL").ok())
                .unwrap_or_else(|| "gpt-4o-mini".to_string());
            return Some(NativeProviderConfig {
                provider: LlmProvider::OpenAiCompatible,
                base_url,
                api_key,
                model,
            });
        }
    }

    None
}

#[derive(Debug, Clone)]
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

#[derive(Debug, Clone)]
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

pub enum NativeRuntimeUpdate {
    Event(EventPayload),
    Checkpoint(String),
    AuditCommand(AuditCommandCapture),
    AuditFileChange(AuditFileChangeCapture),
}

/// Runs (or resumes) the built-in Rust coding agent loop inside `workspace_dir`.
pub async fn run_native_job(
    job: &Job,
    workspace_dir: PathBuf,
    existing_checkpoint: Option<String>,
    followup_prompt: Option<String>,
    update_tx: mpsc::Sender<NativeRuntimeUpdate>,
    control: AgentControl,
) -> Result<()> {
    run_native_job_with_config(
        job,
        workspace_dir,
        existing_checkpoint,
        followup_prompt,
        None,
        update_tx,
        control,
    )
    .await
}

/// Runs (or resumes) the built-in Rust coding agent loop using an explicit provider config
/// (e.g. configured via Burl Settings UI) or falling back to environment auto-detection.
pub async fn run_native_job_with_config(
    job: &Job,
    workspace_dir: PathBuf,
    existing_checkpoint: Option<String>,
    followup_prompt: Option<String>,
    provider_override: Option<NativeProviderConfig>,
    update_tx: mpsc::Sender<NativeRuntimeUpdate>,
    mut control: AgentControl,
) -> Result<()> {
    let config = match provider_override {
        Some(cfg) => cfg,
        None => detect_native_provider(job.model.as_deref()).ok_or_else(|| {
            BurlError::Agent(
                "Native Rust agent requires a configured Model Provider in Settings or ANTHROPIC_API_KEY / OPENAI_API_KEY / BURL_LLM_BASE_URL"
                    .to_string(),
            )
        })?,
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
                cp.messages.push(NativeMessage {
                    role: "user".to_string(),
                    text: Some(prompt),
                    tool_calls: Vec::new(),
                    tool_call_id: None,
                    tool_name: None,
                    is_error: false,
                });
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
            let _ = update_tx
                .send(NativeRuntimeUpdate::Event(EventPayload::SystemNotice {
                    level: NoticeLevel::Info,
                    message: format!(
                        "Starting native Rust agent ({:?} · {}) in {}",
                        config.provider,
                        config.model,
                        workspace_dir.display()
                    ),
                }))
                .await;
            NativeCheckpoint {
                provider: config.provider,
                model: config.model.clone(),
                turn: 0,
                total_input_tokens: 0,
                total_output_tokens: 0,
                estimated_cost_usd: None,
                messages: vec![NativeMessage {
                    role: "user".to_string(),
                    text: Some(job.prompt.clone()),
                    tool_calls: Vec::new(),
                    tool_call_id: None,
                    tool_name: None,
                    is_error: false,
                }],
            }
        }
    };

    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(180))
        .build()
        .map_err(|e| BurlError::Agent(format!("failed to build http client: {e}")))?;

    let system_prompt = format!(
        "You are Burl, an autonomous software engineering agent working inside the workspace '{}'. \
         Use the available tools (list_dir, read_file, write_file, edit_file, grep_search, run_command) \
         to inspect the codebase, make accurate changes, and verify your work. \
         Be concise, factual, and report final results clearly in Markdown.",
        workspace_dir.display()
    );

    let tools = tool_definitions();
    let max_turns_budget = job.max_turns.filter(|&t| t > 0);
    let max_cost_budget = job.max_cost_usd.filter(|&c| c > 0.0);
    let steps_per_run = max_turns_budget.unwrap_or(MAX_TURNS_PER_RUN).max(1);

    for _step in 0..steps_per_run {
        control.wait_if_paused().await?;
        if control.cancel.is_cancelled() {
            save_checkpoint(&update_tx, &checkpoint).await;
            return Err(BurlError::Agent("Native agent cancelled".to_string()));
        }

        if let Some(limit) = max_turns_budget {
            if checkpoint.turn >= limit {
                let msg = format!(
                    "Turn budget reached ({}/{} turns). Checkpoint saved.",
                    checkpoint.turn, limit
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
            checkpoint.messages.push(NativeMessage {
                role: "user".to_string(),
                text: Some(format!("[User steering instruction]: {steered}")),
                tool_calls: Vec::new(),
                tool_call_id: None,
                tool_name: None,
                is_error: false,
            });
        }

        let llm_fut = async {
            match config.provider {
                LlmProvider::Anthropic => {
                    call_anthropic(
                        &client,
                        &config,
                        &system_prompt,
                        &checkpoint.messages,
                        &tools,
                    )
                    .await
                }
                LlmProvider::OpenAiCompatible => {
                    call_openai(
                        &client,
                        &config,
                        &system_prompt,
                        &checkpoint.messages,
                        &tools,
                    )
                    .await
                }
            }
        };

        let response = tokio::select! {
            _ = control.cancel.cancelled() => {
                save_checkpoint(&update_tx, &checkpoint).await;
                return Err(BurlError::Agent("Native agent cancelled".to_string()));
            }
            res = llm_fut => res?,
        };

        checkpoint.turn += 1;
        checkpoint.total_input_tokens += response.input_tokens;
        checkpoint.total_output_tokens += response.output_tokens;
        checkpoint.estimated_cost_usd = estimate_cost_usd(
            &config.model,
            checkpoint.total_input_tokens,
            checkpoint.total_output_tokens,
        );

        let _ = update_tx
            .send(NativeRuntimeUpdate::Event(EventPayload::UsageUpdated {
                turn: checkpoint.turn,
                input_tokens: checkpoint.total_input_tokens,
                output_tokens: checkpoint.total_output_tokens,
                total_tokens: checkpoint.total_input_tokens + checkpoint.total_output_tokens,
                estimated_cost_usd: checkpoint.estimated_cost_usd,
            }))
            .await;

        if let Some(thinking) = response
            .thinking
            .as_deref()
            .filter(|s| !s.trim().is_empty())
        {
            let _ = update_tx
                .send(NativeRuntimeUpdate::Event(EventPayload::Thinking {
                    text: thinking.to_string(),
                }))
                .await;
        }

        if let Some(text) = response.text.as_deref().filter(|s| !s.trim().is_empty()) {
            let _ = update_tx
                .send(NativeRuntimeUpdate::Event(EventPayload::AgentMessage {
                    role: "assistant".to_string(),
                    text: text.to_string(),
                }))
                .await;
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
                    checkpoint.messages.push(NativeMessage {
                        role: "assistant".to_string(),
                        text: response.text.clone(),
                        tool_calls: Vec::new(),
                        tool_call_id: None,
                        tool_name: None,
                        is_error: false,
                    });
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

        checkpoint.messages.push(NativeMessage {
            role: "assistant".to_string(),
            text: response.text.clone(),
            tool_calls: response.tool_calls.clone(),
            tool_call_id: None,
            tool_name: None,
            is_error: false,
        });

        save_checkpoint(&update_tx, &checkpoint).await;

        if response.tool_calls.is_empty() {
            let steered = control.drain_steering();
            if steered.is_empty() {
                return Ok(());
            }
            for msg in steered {
                checkpoint.messages.push(NativeMessage {
                    role: "user".to_string(),
                    text: Some(format!("[User steering instruction]: {msg}")),
                    tool_calls: Vec::new(),
                    tool_call_id: None,
                    tool_name: None,
                    is_error: false,
                });
            }
            save_checkpoint(&update_tx, &checkpoint).await;
            continue;
        }

        // Execute each requested tool inside the jailed worktree
        for call in response.tool_calls {
            control.wait_if_paused().await?;
            if control.cancel.is_cancelled() {
                save_checkpoint(&update_tx, &checkpoint).await;
                return Err(BurlError::Agent("Native agent cancelled".to_string()));
            }

            let is_cmd_tool = call.name == "run_command";
            let is_file_tool = matches!(call.name.as_str(), "write_file" | "edit_file");

            // Evaluate Phase 8C pre-execution command & path policy guardrails
            let policy_decision: Option<PolicyDecision> = if is_cmd_tool {
                let cmd_str = call
                    .input
                    .get("command")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                Some(control.policy.evaluate_command(cmd_str))
            } else if is_file_tool {
                let path_str = call
                    .input
                    .get("path")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                Some(control.policy.evaluate_path(path_str))
            } else {
                None
            };

            let policy_action = policy_decision.as_ref().map(|d| d.action);
            let policy_rule = policy_decision.as_ref().and_then(|d| d.rule_name.clone());
            let started_at = Utc::now();

            // Snapshot file before mutation so we capture before_sha256 & unified diff
            let file_before: Option<(String, Option<Vec<u8>>)> = if is_file_tool {
                call.input
                    .get("path")
                    .and_then(Value::as_str)
                    .map(|rel| {
                        let before_bytes = resolve_jailed_path(&workspace_dir, rel)
                            .ok()
                            .and_then(|p| std::fs::read(p).ok());
                        (rel.to_string(), before_bytes)
                    })
            } else {
                None
            };

            let (output, is_error, approval_outcome) = if policy_action == Some(PolicyAction::Deny)
            {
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
                    }))
                    .await;
                (msg, true, ApprovalOutcome::PolicyDenied)
            } else {
                let needs_approval = (control.require_approval && (is_file_tool || is_cmd_tool))
                    || policy_action == Some(PolicyAction::RequireApproval);

                if needs_approval {
                    let title = if policy_action == Some(PolicyAction::RequireApproval) {
                        format!(
                            "Policy `{}` requires approval for `{}`",
                            policy_rule.as_deref().unwrap_or("guardrail"),
                            call.name
                        )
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
                            }))
                            .await;
                        let (out, err) = tokio::select! {
                            _ = control.cancel.cancelled() => {
                                save_checkpoint(&update_tx, &checkpoint).await;
                                return Err(BurlError::Agent("Native agent cancelled".to_string()));
                            }
                            res = execute_tool(&workspace_dir, &call.name, &call.input) => res,
                        };
                        (out, err, ApprovalOutcome::Approved)
                    }
                } else {
                    let _ = update_tx
                        .send(NativeRuntimeUpdate::Event(EventPayload::ToolCallStarted {
                            call_id: Some(call.id.clone()),
                            tool: call.name.clone(),
                            input: call.input.clone(),
                        }))
                        .await;
                    let (out, err) = tokio::select! {
                        _ = control.cancel.cancelled() => {
                            save_checkpoint(&update_tx, &checkpoint).await;
                            return Err(BurlError::Agent("Native agent cancelled".to_string()));
                        }
                        res = execute_tool(&workspace_dir, &call.name, &call.input) => res,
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
                }))
                .await;

            // Emit structured audit trail captures
            if is_cmd_tool {
                let cmd_str = call
                    .input
                    .get("command")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let exit_code = if matches!(
                    approval_outcome,
                    ApprovalOutcome::Denied | ApprovalOutcome::PolicyDenied
                ) {
                    None
                } else {
                    parse_tool_exit_code(&output).or(Some(if is_error { 1 } else { 0 }))
                };
                let _ = update_tx
                    .send(NativeRuntimeUpdate::AuditCommand(AuditCommandCapture {
                        turn: checkpoint.turn,
                        tool_call_id: call.id.clone(),
                        tool_name: call.name.clone(),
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
                        resolve_jailed_path(&workspace_dir, &rel_path)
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
                                turn: checkpoint.turn,
                                tool_call_id: call.id.clone(),
                                source: format!("tool:{}", call.name),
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

            checkpoint.messages.push(NativeMessage {
                role: "tool".to_string(),
                text: Some(output),
                tool_calls: Vec::new(),
                tool_call_id: Some(call.id),
                tool_name: Some(call.name),
                is_error,
            });
        }

        save_checkpoint(&update_tx, &checkpoint).await;
    }

    if let Some(limit) = max_turns_budget {
        let msg = format!(
            "Turn budget reached ({}/{} turns). Checkpoint saved.",
            checkpoint.turn, limit
        );
        let _ = update_tx
            .send(NativeRuntimeUpdate::Event(EventPayload::SystemNotice {
                level: NoticeLevel::Warn,
                message: msg.clone(),
            }))
            .await;
        return Err(BurlError::Agent(msg));
    }

    let _ = update_tx
        .send(NativeRuntimeUpdate::Event(EventPayload::SystemNotice {
            level: NoticeLevel::Warn,
            message: format!(
                "Reached max turns ({MAX_TURNS_PER_RUN}); checkpoint saved so you can resume."
            ),
        }))
        .await;
    Ok(())
}

async fn save_checkpoint(
    update_tx: &mpsc::Sender<NativeRuntimeUpdate>,
    checkpoint: &NativeCheckpoint,
) {
    if let Ok(raw) = serde_json::to_string(checkpoint) {
        let _ = update_tx.send(NativeRuntimeUpdate::Checkpoint(raw)).await;
    }
}

struct LlmTurnResponse {
    thinking: Option<String>,
    text: Option<String>,
    tool_calls: Vec<NativeToolCall>,
    input_tokens: u64,
    output_tokens: u64,
}

async fn call_anthropic(
    client: &reqwest::Client,
    config: &NativeProviderConfig,
    system_prompt: &str,
    messages: &[NativeMessage],
    tools: &[Value],
) -> Result<LlmTurnResponse> {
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
    let body = json!({
        "model": config.model,
        "max_tokens": 4096,
        "system": system_prompt,
        "messages": anthropic_messages,
        "tools": tools,
    });

    debug!(url = %url, model = %config.model, "calling Anthropic Messages API");

    let resp = client
        .post(&url)
        .header("x-api-key", &config.api_key)
        .header("anthropic-version", "2023-06-01")
        .json(&body)
        .send()
        .await
        .map_err(|e| BurlError::Agent(format!("Anthropic request failed: {e}")))?;

    let status = resp.status();
    let payload: Value = resp
        .json()
        .await
        .map_err(|e| BurlError::Agent(format!("Anthropic response parse failed: {e}")))?;

    if !status.is_success() {
        let err_msg = payload
            .pointer("/error/message")
            .and_then(Value::as_str)
            .unwrap_or("Anthropic API error");
        return Err(BurlError::Agent(format!("Anthropic ({status}): {err_msg}")));
    }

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
        .pointer("/usage/input_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let output_tokens = payload
        .pointer("/usage/output_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);

    Ok(LlmTurnResponse {
        thinking: (!thinking_parts.is_empty()).then(|| thinking_parts.join("\n")),
        text: (!text_parts.is_empty()).then(|| text_parts.join("\n")),
        tool_calls,
        input_tokens,
        output_tokens,
    })
}

async fn call_openai(
    client: &reqwest::Client,
    config: &NativeProviderConfig,
    system_prompt: &str,
    messages: &[NativeMessage],
    tools: &[Value],
) -> Result<LlmTurnResponse> {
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

    let url = format!("{}/chat/completions", config.base_url.trim_end_matches('/'));
    let body = json!({
        "model": config.model,
        "messages": oai_messages,
        "tools": oai_tools,
    });

    debug!(url = %url, model = %config.model, "calling OpenAI-compatible Chat API");

    let mut req = client.post(&url).json(&body);
    if !config.api_key.is_empty() {
        req = req.bearer_auth(&config.api_key);
    }

    let resp = req
        .send()
        .await
        .map_err(|e| BurlError::Agent(format!("LLM request failed: {e}")))?;

    let status = resp.status();
    let payload: Value = resp
        .json()
        .await
        .map_err(|e| BurlError::Agent(format!("LLM response parse failed: {e}")))?;

    if !status.is_success() {
        let err_msg = payload
            .pointer("/error/message")
            .and_then(Value::as_str)
            .unwrap_or("OpenAI-compatible API error");
        return Err(BurlError::Agent(format!("LLM ({status}): {err_msg}")));
    }

    let msg_obj = payload
        .pointer("/choices/0/message")
        .ok_or_else(|| BurlError::Agent("LLM response missing choices[0].message".into()))?;

    let text = msg_obj
        .get("content")
        .and_then(Value::as_str)
        .map(ToString::to_string);

    let thinking = msg_obj
        .get("reasoning_content")
        .or_else(|| msg_obj.get("reasoning"))
        .and_then(Value::as_str)
        .map(ToString::to_string);

    let mut tool_calls = Vec::new();
    if let Some(arr) = msg_obj.get("tool_calls").and_then(Value::as_array) {
        for tc in arr {
            let id = tc
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("call")
                .to_string();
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

    let input_tokens = payload
        .pointer("/usage/prompt_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let output_tokens = payload
        .pointer("/usage/completion_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);

    Ok(LlmTurnResponse {
        thinking,
        text,
        tool_calls,
        input_tokens,
        output_tokens,
    })
}

fn estimate_cost_usd(model: &str, input_tokens: u64, output_tokens: u64) -> Option<f64> {
    let m = model.to_lowercase();
    let (in_per_m, out_per_m) = if m.contains("claude-sonnet") || m.contains("claude-3-5-sonnet") {
        (3.0, 15.0)
    } else if m.contains("claude-opus") {
        (15.0, 75.0)
    } else if m.contains("claude-haiku") {
        (0.8, 4.0)
    } else if m.contains("gpt-4o-mini") {
        (0.15, 0.60)
    } else if m.contains("gpt-4o") || m.contains("gpt-4.1") {
        (2.50, 10.0)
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
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &s[..end])
}

fn compute_simple_file_diff(
    rel_path: &str,
    before: Option<&[u8]>,
    after: Option<&[u8]>,
) -> (i32, i32, Option<String>) {
    let before_str = before.and_then(|b| std::str::from_utf8(b).ok());
    let after_str = after.and_then(|b| std::str::from_utf8(b).ok());
    let (Some(b_lines), Some(a_lines)) = (
        before_str.map(|s| s.lines().collect::<Vec<_>>()).or_else(|| before.is_none().then(Vec::new)),
        after_str.map(|s| s.lines().collect::<Vec<_>>()).or_else(|| after.is_none().then(Vec::new)),
    ) else {
        return (0, 0, Some(format!("Binary files a/{rel_path} and b/{rel_path} differ")));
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
