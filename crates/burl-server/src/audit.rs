use crate::redact::SecretRedactor;
use crate::workspace;
use burl_core::{
    sha256_hex, ApprovalOutcome, AuditChainVerification, EventPayload, FileChangeKind, Job,
    JobAuditSummary, JobCommandRun, JobFileChange, NewCommandRun, NewFileChange, PolicyEngine,
    Result,
};
use burl_store::JobStore;
use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::process::Command;
use tracing::{debug, warn};

const MAX_OUTPUT_EXCERPT_BYTES: usize = 4096;
const MAX_DIFF_PATCH_BYTES: usize = 16_384;
const MAX_RECONCILE_FILE_BYTES: u64 = 10 * 1024 * 1024;
const SIEM_QUEUE_CAPACITY: usize = 512;

#[derive(Debug, Clone, Default)]
pub struct AuditWebhookConfig {
    pub url: Option<String>,
    pub secret: Option<String>,
}

impl AuditWebhookConfig {
    pub fn is_enabled(&self) -> bool {
        self.url.as_deref().is_some_and(|u| !u.trim().is_empty())
    }
}

/// Service responsible for secret-scrubbed persistence, hash-chained audit logging,
/// optional SIEM webhook streaming, and compliance export formatting.
#[derive(Clone)]
pub struct AuditService {
    store: JobStore,
    redactor: Arc<SecretRedactor>,
    webhook: AuditWebhookConfig,
    siem_tx: Option<tokio::sync::mpsc::Sender<(&'static str, Value)>>,
}

impl AuditService {
    pub fn new(
        store: JobStore,
        redactor: Arc<SecretRedactor>,
        webhook: AuditWebhookConfig,
    ) -> Self {
        let siem_tx = webhook
            .url
            .clone()
            .map(|u| u.trim().to_string())
            .filter(|u| !u.is_empty())
            .map(|url| {
                let secret = webhook.secret.clone();
                let (tx, mut rx) = tokio::sync::mpsc::channel::<(&'static str, Value)>(SIEM_QUEUE_CAPACITY);
                burl_core::init_tls_provider();
                let client = reqwest::Client::builder()
                    .timeout(Duration::from_secs(10))
                    .redirect(reqwest::redirect::Policy::none())
                    .build()
                    .unwrap_or_else(|_| reqwest::Client::new());
                tokio::spawn(async move {
                    while let Some((event, record)) = rx.recv().await {
                        let body = json!({
                            "event": event,
                            "timestamp": Utc::now().to_rfc3339(),
                            "record": record,
                        });
                        let mut req = client.post(&url).json(&body);
                        if let Some(sec) = secret.as_deref().filter(|s| !s.is_empty()) {
                            req = req.header("X-Burl-Audit-Secret", sec);
                        }
                        match req.send().await {
                            Ok(resp) if resp.status().is_success() => {
                                debug!(event, "streamed audit record to SIEM webhook");
                            }
                            Ok(resp) => {
                                warn!(event, status = %resp.status(), "SIEM audit webhook returned non-2xx");
                            }
                            Err(e) => {
                                warn!(event, error = %e, "SIEM audit webhook delivery failed");
                            }
                        }
                    }
                });
                tx
            });
        Self {
            store,
            redactor,
            webhook,
            siem_tx,
        }
    }

    pub fn webhook_enabled(&self) -> bool {
        self.webhook.is_enabled()
    }

    pub async fn record_command(&self, mut entry: NewCommandRun) -> Result<JobCommandRun> {
        entry.job_title = self.redactor.redact_str(&entry.job_title);
        entry.repo_path = self.redactor.redact_str(&entry.repo_path);
        entry.command = self.redactor.redact_str(&entry.command);
        entry.working_dir = entry.working_dir.map(|w| self.redactor.redact_str(&w));
        entry.output_excerpt = entry
            .output_excerpt
            .map(|o| truncate_utf8(&self.redactor.redact_str(&o), MAX_OUTPUT_EXCERPT_BYTES));

        let saved = self.store.append_command_run(entry).await?;
        self.stream_siem("audit.command_run", serde_json::to_value(&saved).ok());
        Ok(saved)
    }

    pub async fn record_file_change(&self, mut entry: NewFileChange) -> Result<JobFileChange> {
        entry.job_title = self.redactor.redact_str(&entry.job_title);
        entry.repo_path = self.redactor.redact_str(&entry.repo_path);
        entry.diff_patch = entry
            .diff_patch
            .map(|d| truncate_utf8(&self.redactor.redact_str(&d), MAX_DIFF_PATCH_BYTES));

        let saved = self.store.append_file_change(entry).await?;
        self.stream_siem("audit.file_change", serde_json::to_value(&saved).ok());
        Ok(saved)
    }

    fn stream_siem(&self, event: &'static str, record: Option<Value>) {
        let Some(tx) = &self.siem_tx else {
            return;
        };
        let Some(record) = record else {
            return;
        };
        if let Err(err) = tx.try_send((event, record)) {
            warn!(event, error = %err, "SIEM audit queue full or closed; dropping record");
        }
    }
}

/// Correlates parsed `ToolCallStarted` / `ToolCallFinished` / `ApprovalResolved` events
/// emitted by external CLIs (Claude Code, OpenCode, Pi, Antigravity) and ACP sessions
/// into structured command & file-change audit entries.
pub struct CliEventAuditTracker {
    job: Job,
    working_dir: String,
    policy: Arc<PolicyEngine>,
    current_turn: Option<u32>,
    pending_tools: HashMap<String, PendingTool>,
    anon_counter: u64,
    approval_outcomes: HashMap<String, ApprovalOutcome>,
}

struct PendingTool {
    tool_name: String,
    event_seq: i64,
    turn: Option<u32>,
    started_at: DateTime<Utc>,
    command: Option<String>,
    working_dir: Option<String>,
    file_path: Option<String>,
    change_kind: Option<FileChangeKind>,
}

pub enum TrackedAuditEntry {
    Command(NewCommandRun),
    FileChange(NewFileChange),
}

impl CliEventAuditTracker {
    pub fn new(job: Job, working_dir: String, policy: Arc<PolicyEngine>) -> Self {
        Self {
            job,
            working_dir,
            policy,
            current_turn: None,
            pending_tools: HashMap::new(),
            anon_counter: 0,
            approval_outcomes: HashMap::new(),
        }
    }

    pub fn observe(&mut self, event_seq: u64, payload: &EventPayload) -> Option<TrackedAuditEntry> {
        match payload {
            EventPayload::UsageUpdated { turn, .. } => {
                if *turn > 0 {
                    self.current_turn = Some(*turn);
                }
                None
            }
            EventPayload::ApprovalResolved {
                request_id,
                approved,
                ..
            } => {
                self.approval_outcomes.insert(
                    request_id.clone(),
                    if *approved {
                        ApprovalOutcome::Approved
                    } else {
                        ApprovalOutcome::Denied
                    },
                );
                None
            }
            EventPayload::ToolCallStarted {
                call_id,
                tool,
                input,
                ..
            } => {
                let command = extract_command_from_tool(tool, input);
                let file_info = extract_file_change_from_tool(tool, input);
                if command.is_none() && file_info.is_none() {
                    return None;
                }
                let key = call_id.clone().unwrap_or_else(|| {
                    self.anon_counter += 1;
                    format!("anon-{}", self.anon_counter)
                });
                let (file_path, change_kind) = match file_info {
                    Some((p, k)) => (
                        Some(relativize_to_working_dir(&p, &self.working_dir)),
                        Some(k),
                    ),
                    None => (None, None),
                };
                let tool_cwd = input
                    .get("Cwd")
                    .or_else(|| input.get("cwd"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string);
                if let Some(existing) = self.pending_tools.get_mut(&key) {
                    if existing.command.is_none() {
                        existing.command = command;
                    }
                    if existing.working_dir.is_none() {
                        existing.working_dir = tool_cwd;
                    }
                    if existing.file_path.is_none() {
                        existing.file_path = file_path;
                        existing.change_kind = change_kind;
                    }
                } else {
                    self.pending_tools.insert(
                        key,
                        PendingTool {
                            tool_name: tool.clone(),
                            event_seq: event_seq as i64,
                            turn: self.current_turn,
                            started_at: Utc::now(),
                            command,
                            working_dir: tool_cwd,
                            file_path,
                            change_kind,
                        },
                    );
                }
                None
            }
            EventPayload::ToolCallFinished {
                call_id,
                output,
                is_error,
                ..
            } => {
                let pending = if let Some(cid) = call_id {
                    self.pending_tools.remove(cid)
                } else {
                    // Match most recently opened pending tool if call_id omitted
                    let last_key = self
                        .pending_tools
                        .iter()
                        .max_by_key(|(_, v)| v.event_seq)
                        .map(|(k, _)| k.clone());
                    last_key.and_then(|k| self.pending_tools.remove(&k))
                }?;

                let finished_at = Utc::now();
                let duration_ms = (finished_at - pending.started_at).num_milliseconds().max(0);
                let approval_outcome = call_id
                    .as_ref()
                    .and_then(|cid| self.approval_outcomes.remove(cid))
                    .unwrap_or(ApprovalOutcome::Auto);

                if let Some(cmd_str) = pending.command {
                    let decision = self.policy.evaluate_command(&cmd_str);
                    let exit_code = output
                        .as_deref()
                        .and_then(parse_exit_code_from_output)
                        .or(Some(if *is_error { 1 } else { 0 }));
                    return Some(TrackedAuditEntry::Command(NewCommandRun {
                        job_id: self.job.id,
                        job_title: self.job.title.clone(),
                        repo_path: self.job.repo_path.clone(),
                        agent: self.job.agent,
                        event_seq: Some(pending.event_seq),
                        turn: pending.turn,
                        tool_call_id: call_id.clone(),
                        tool_name: pending.tool_name,
                        command: cmd_str,
                        working_dir: Some(
                            pending
                                .working_dir
                                .unwrap_or_else(|| self.working_dir.clone()),
                        ),
                        started_at: pending.started_at,
                        finished_at: Some(finished_at),
                        duration_ms: Some(duration_ms),
                        exit_code,
                        output_excerpt: output
                            .as_deref()
                            .map(|o| truncate_utf8(o, MAX_OUTPUT_EXCERPT_BYTES)),
                        approval_outcome,
                        policy_action: Some(decision.action),
                        policy_rule: decision.rule_name,
                        actor_id: self.job.created_by,
                        actor_name: self.job.created_by_name.clone(),
                    }));
                }

                if let (Some(path), Some(change_kind)) = (pending.file_path, pending.change_kind) {
                    if !*is_error {
                        let decision = self.policy.evaluate_path(&path);
                        return Some(TrackedAuditEntry::FileChange(NewFileChange {
                            job_id: self.job.id,
                            job_title: self.job.title.clone(),
                            repo_path: self.job.repo_path.clone(),
                            agent: self.job.agent,
                            event_seq: Some(pending.event_seq),
                            turn: pending.turn,
                            tool_call_id: call_id.clone(),
                            source: format!("tool:{}", pending.tool_name),
                            change_kind,
                            path,
                            old_path: None,
                            before_sha256: None,
                            after_sha256: None,
                            added_lines: 0,
                            removed_lines: 0,
                            diff_patch: None,
                            approval_outcome,
                            policy_action: Some(decision.action),
                            policy_rule: decision.rule_name,
                            actor_id: self.job.created_by,
                            actor_name: self.job.created_by_name.clone(),
                            created_at: finished_at,
                        }));
                    }
                }
                None
            }
            _ => None,
        }
    }
}

fn is_shell_tool_name(tool: &str) -> bool {
    let lower = tool.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "bash"
            | "shell"
            | "run_command"
            | "run_shell_command"
            | "execute_command"
            | "exec"
            | "terminal"
            | "command"
    ) || lower.contains("bash")
        || lower.contains("run_command")
}

fn extract_command_from_tool(tool: &str, input: &Value) -> Option<String> {
    if !is_shell_tool_name(tool) {
        return None;
    }
    input
        .get("command")
        .or_else(|| input.get("CommandLine"))
        .or_else(|| input.get("command_line"))
        .or_else(|| input.get("commandLine"))
        .or_else(|| input.get("cmd"))
        .or_else(|| input.get("script"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

fn extract_file_change_from_tool(tool: &str, input: &Value) -> Option<(String, FileChangeKind)> {
    let lower = tool.to_ascii_lowercase();
    let kind = match lower.as_str() {
        "write_file"
        | "write"
        | "create_file"
        | "write_to_file"
        | "edit_file"
        | "edit"
        | "multiedit"
        | "str_replace_editor"
        | "apply_patch"
        | "replace_file_content"
        | "multi_replace_file_content"
        | "sed_file"
        | "notebook_edit" => FileChangeKind::Modified,
        "delete_file" | "remove_file" => FileChangeKind::Deleted,
        _ => return None,
    };

    let path = input
        .get("path")
        .or_else(|| input.get("Path"))
        .or_else(|| input.get("file_path"))
        .or_else(|| input.get("filePath"))
        .or_else(|| input.get("FilePath"))
        .or_else(|| input.get("target_file"))
        .or_else(|| input.get("TargetFile"))
        .or_else(|| input.get("targetFile"))
        .or_else(|| input.get("notebook_path"))
        .or_else(|| input.get("NotebookPath"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_string();

    Some((path, kind))
}

fn relativize_to_working_dir(path: &str, working_dir: &str) -> String {
    let wd = working_dir.trim_end_matches('/');
    if !wd.is_empty() {
        if let Some(rest) = path.strip_prefix(wd) {
            if let Some(rel) = rest.strip_prefix('/') {
                if !rel.is_empty() {
                    return rel.to_string();
                }
            }
        }
    }
    path.to_string()
}

fn parse_exit_code_from_output(out: &str) -> Option<i32> {
    let first = out.lines().next()?.trim();
    if let Some(rest) = first.strip_prefix("exit_code:") {
        return rest.trim().parse::<i32>().ok();
    }
    if let Some(rest) = first.strip_prefix("Command exited with code ") {
        return rest.trim_end_matches('.').trim().parse::<i32>().ok();
    }
    None
}

/// Reconciles actual workspace filesystem mutations via `git status` & `git diff`
/// (supporting both local/PVC paths and K8s `pods/exec`) so indirect file changes
/// made by shell commands or external CLI agents are always captured with diffs and hashes.
pub async fn reconcile_workspace_git_changes(
    audit: &AuditService,
    job: &Job,
    ws_dir: &Path,
    policy: &PolicyEngine,
    already_recorded: &HashSet<(String, Option<String>)>,
) {
    let exec = workspace::WorkspaceExec::Local(ws_dir);
    let Ok(status) = workspace::git_status(exec).await else {
        return;
    };
    if !status.is_git_repo || status.files.is_empty() {
        return;
    }

    for f in status.files.iter().take(200) {
        let change_kind = if f.status.contains('?') || f.status.contains('A') {
            FileChangeKind::Created
        } else if f.status.contains('D') {
            FileChangeKind::Deleted
        } else if f.status.contains('R') {
            FileChangeKind::Renamed
        } else {
            FileChangeKind::Modified
        };

        let after_sha256 = if change_kind != FileChangeKind::Deleted {
            if let Ok(rel_norm) = burl_core::normalize_lexical_rel_path(&f.path) {
                let file_path = ws_dir.join(&rel_norm);
                match tokio::fs::symlink_metadata(&file_path).await {
                    Ok(meta)
                        if meta.is_file()
                            && !meta.file_type().is_symlink()
                            && meta.len() <= MAX_RECONCILE_FILE_BYTES =>
                    {
                        if let (Ok(canon_ws), Ok(canon_file)) = (
                            tokio::fs::canonicalize(ws_dir).await,
                            tokio::fs::canonicalize(&file_path).await,
                        ) {
                            if canon_file.starts_with(&canon_ws) {
                                tokio::fs::read(&canon_file)
                                    .await
                                    .ok()
                                    .map(|b| sha256_hex(&b))
                            } else {
                                None
                            }
                        } else {
                            None
                        }
                    }
                    _ => None,
                }
            } else {
                None
            }
        } else {
            None
        };

        // Skip if direct tool hook already recorded this exact file state
        if already_recorded.contains(&(f.path.clone(), after_sha256.clone())) {
            continue;
        }

        let before_sha256 = if change_kind != FileChangeKind::Created {
            git_head_file_sha256(ws_dir, &f.path).await
        } else {
            None
        };

        let diff_patch = workspace::git_diff(exec, Some(&f.path))
            .await
            .ok()
            .map(|d| d.diff)
            .filter(|d| !d.trim().is_empty());

        let (added_lines, removed_lines) = diff_patch
            .as_deref()
            .map(count_diff_lines)
            .unwrap_or((0, 0));

        let decision = policy.evaluate_path(&f.path);
        let _ = audit
            .record_file_change(NewFileChange {
                job_id: job.id,
                job_title: job.title.clone(),
                repo_path: job.repo_path.clone(),
                agent: job.agent,
                event_seq: None,
                turn: None,
                tool_call_id: None,
                source: "git_reconcile".to_string(),
                change_kind,
                path: f.path.clone(),
                old_path: None,
                before_sha256,
                after_sha256,
                added_lines,
                removed_lines,
                diff_patch,
                approval_outcome: ApprovalOutcome::Auto,
                policy_action: Some(decision.action),
                policy_rule: decision.rule_name,
                actor_id: job.created_by,
                actor_name: job.created_by_name.clone(),
                created_at: Utc::now(),
            })
            .await;
    }
}

/// Remote K8s `pods/exec` variant of post-run git reconciliation.
pub async fn reconcile_remote_git_changes(
    audit: &AuditService,
    runner: &dyn burl_core::JobRunner,
    job: &Job,
    policy: &PolicyEngine,
    already_recorded_paths: &HashSet<String>,
) {
    let exec = workspace::WorkspaceExec::Remote { runner, job_id: job.id };
    let Ok(status) = workspace::git_status(exec).await else {
        return;
    };
    if !status.is_git_repo || status.files.is_empty() {
        return;
    }

    for f in status.files.iter().take(200) {
        if already_recorded_paths.contains(&f.path) {
            continue;
        }
        let change_kind = if f.status.contains('?') || f.status.contains('A') {
            FileChangeKind::Created
        } else if f.status.contains('D') {
            FileChangeKind::Deleted
        } else if f.status.contains('R') {
            FileChangeKind::Renamed
        } else {
            FileChangeKind::Modified
        };
        let diff_patch = workspace::git_diff(exec, Some(&f.path))
            .await
            .ok()
            .map(|d| d.diff)
            .filter(|d| !d.trim().is_empty());
        let (added_lines, removed_lines) = diff_patch
            .as_deref()
            .map(count_diff_lines)
            .unwrap_or((0, 0));
        let decision = policy.evaluate_path(&f.path);

        let _ = audit
            .record_file_change(NewFileChange {
                job_id: job.id,
                job_title: job.title.clone(),
                repo_path: job.repo_path.clone(),
                agent: job.agent,
                event_seq: None,
                turn: None,
                tool_call_id: None,
                source: "git_reconcile".to_string(),
                change_kind,
                path: f.path.clone(),
                old_path: None,
                before_sha256: None,
                after_sha256: None,
                added_lines,
                removed_lines,
                diff_patch,
                approval_outcome: ApprovalOutcome::Auto,
                policy_action: Some(decision.action),
                policy_rule: decision.rule_name,
                actor_id: job.created_by,
                actor_name: job.created_by_name.clone(),
                created_at: Utc::now(),
            })
            .await;
    }
}

async fn git_head_file_sha256(ws_dir: &Path, rel_path: &str) -> Option<String> {
    let rel_norm = burl_core::normalize_lexical_rel_path(rel_path).ok()?;
    let spec = format!("HEAD:{rel_norm}");
    let mut cmd = Command::new("git");
    cmd.args(["show", &spec]).current_dir(ws_dir);
    burl_core::scrub_std_command_env(cmd.as_std_mut());
    let out = cmd.output().await.ok()?;
    if !out.status.success() || out.stdout.len() as u64 > MAX_RECONCILE_FILE_BYTES {
        return None;
    }
    Some(sha256_hex(&out.stdout))
}

pub fn count_diff_lines(diff: &str) -> (i32, i32) {
    let mut added = 0i32;
    let mut removed = 0i32;
    for line in diff.lines() {
        if line.starts_with("+++") || line.starts_with("---") {
            continue;
        }
        if line.starts_with('+') {
            added += 1;
        } else if line.starts_with('-') {
            removed += 1;
        }
    }
    (added, removed)
}

fn truncate_utf8(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &s[..end])
}

/// Formats audit records as pretty JSON.
pub fn export_audit_json(
    commands: &[JobCommandRun],
    file_changes: &[JobFileChange],
    chain: Option<&AuditChainVerification>,
) -> String {
    serde_json::to_string_pretty(&json!({
        "exported_at": Utc::now().to_rfc3339(),
        "chain": chain,
        "commands": commands,
        "file_changes": file_changes,
    }))
    .unwrap_or_else(|_| "{}".to_string())
}

enum AuditExportItem<'a> {
    Cmd(&'a JobCommandRun),
    File(&'a JobFileChange),
}

fn sorted_audit_items<'a>(
    commands: &'a [JobCommandRun],
    file_changes: &'a [JobFileChange],
) -> Vec<AuditExportItem<'a>> {
    let mut rows: Vec<(DateTime<Utc>, i64, AuditExportItem<'a>)> =
        Vec::with_capacity(commands.len() + file_changes.len());
    for c in commands {
        rows.push((c.started_at, c.chain_seq, AuditExportItem::Cmd(c)));
    }
    for f in file_changes {
        rows.push((f.created_at, f.chain_seq, AuditExportItem::File(f)));
    }
    rows.sort_by_key(|(ts, seq, _)| (*ts, *seq));
    rows.into_iter().map(|(_, _, item)| item).collect()
}

/// Formats audit records as newline-delimited JSON (JSONL), ordered by timestamp / chain_seq.
pub fn export_audit_jsonl(commands: &[JobCommandRun], file_changes: &[JobFileChange]) -> String {
    let mut out = String::new();
    for item in sorted_audit_items(commands, file_changes) {
        let (record_type, mut val) = match item {
            AuditExportItem::Cmd(c) => ("command_run", serde_json::to_value(c).unwrap_or(Value::Null)),
            AuditExportItem::File(f) => ("file_change", serde_json::to_value(f).unwrap_or(Value::Null)),
        };
        if let Some(obj) = val.as_object_mut() {
            obj.insert("record_type".into(), Value::String(record_type.into()));
        }
        if let Ok(line) = serde_json::to_string(&val) {
            out.push_str(&line);
            out.push('\n');
        }
    }
    out
}

/// Formats audit records as RFC-4180 CSV for spreadsheets & compliance archival.
pub fn export_audit_csv(commands: &[JobCommandRun], file_changes: &[JobFileChange]) -> String {
    let mut out = String::from(
        "record_type,timestamp,job_id,job_title,repo_path,agent,actor_name,chain_seq,event_seq,turn,tool_or_source,command_or_path,change_kind,exit_code,duration_ms,added_lines,removed_lines,before_sha256,after_sha256,approval_outcome,policy_action,policy_rule,entry_hash\n",
    );

    for item in sorted_audit_items(commands, file_changes) {
        let cols: Vec<String> = match item {
            AuditExportItem::Cmd(c) => vec![
                "command_run".into(),
                c.started_at.to_rfc3339(),
                c.job_id.to_string(),
                c.job_title.clone(),
                c.repo_path.clone(),
                c.agent.as_str().into(),
                c.actor_name.clone().unwrap_or_default(),
                c.chain_seq.to_string(),
                c.event_seq.map(|v| v.to_string()).unwrap_or_default(),
                c.turn.map(|v| v.to_string()).unwrap_or_default(),
                c.tool_name.clone(),
                c.command.clone(),
                String::new(),
                c.exit_code.map(|v| v.to_string()).unwrap_or_default(),
                c.duration_ms.map(|v| v.to_string()).unwrap_or_default(),
                String::new(),
                String::new(),
                String::new(),
                String::new(),
                c.approval_outcome.as_str().into(),
                c.policy_action
                    .map(|a| a.as_str().into())
                    .unwrap_or_default(),
                c.policy_rule.clone().unwrap_or_default(),
                c.entry_hash.clone(),
            ],
            AuditExportItem::File(f) => vec![
                "file_change".into(),
                f.created_at.to_rfc3339(),
                f.job_id.to_string(),
                f.job_title.clone(),
                f.repo_path.clone(),
                f.agent.as_str().into(),
                f.actor_name.clone().unwrap_or_default(),
                f.chain_seq.to_string(),
                f.event_seq.map(|v| v.to_string()).unwrap_or_default(),
                f.turn.map(|v| v.to_string()).unwrap_or_default(),
                f.source.clone(),
                f.path.clone(),
                f.change_kind.as_str().into(),
                String::new(),
                String::new(),
                f.added_lines.to_string(),
                f.removed_lines.to_string(),
                f.before_sha256.clone().unwrap_or_default(),
                f.after_sha256.clone().unwrap_or_default(),
                f.approval_outcome.as_str().into(),
                f.policy_action
                    .map(|a| a.as_str().into())
                    .unwrap_or_default(),
                f.policy_rule.clone().unwrap_or_default(),
                f.entry_hash.clone(),
            ],
        };
        let line: Vec<String> = cols.iter().map(|c| csv_escape(c)).collect();
        out.push_str(&line.join(","));
        out.push('\n');
    }
    out
}

pub fn export_job_summary(
    summary: &JobAuditSummary,
    format: &str,
) -> (&'static str, &'static str, String) {
    match format.to_ascii_lowercase().as_str() {
        "jsonl" | "ndjson" => (
            "application/x-ndjson; charset=utf-8",
            "jsonl",
            export_audit_jsonl(&summary.commands, &summary.file_changes),
        ),
        "csv" => (
            "text/csv; charset=utf-8",
            "csv",
            export_audit_csv(&summary.commands, &summary.file_changes),
        ),
        _ => (
            "application/json; charset=utf-8",
            "json",
            export_audit_json(
                &summary.commands,
                &summary.file_changes,
                Some(&summary.chain),
            ),
        ),
    }
}

fn csv_escape(field: &str) -> String {
    burl_core::csv_escape_safe(field)
}

#[cfg(test)]
mod tests {
    use super::*;
    use burl_core::{AgentKind, JobStatus, PolicyAction};
    use uuid::Uuid;

    #[test]
    fn cli_event_tracker_captures_commands_and_file_edits() {
        let job = Job {
            id: Uuid::new_v4(),
            title: "Audit test".into(),
            prompt: "Run tests".into(),
            agent: AgentKind::ClaudeCode,
            runtime_plugin_id: None,
            repo_path: "/repo".into(),
            base_branch: None,
            worktree_branch: None,
            workspace_path: Some("/repo".into()),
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
        let policy = Arc::new(PolicyEngine::new(burl_core::default_policy_rules()));
        let mut tracker = CliEventAuditTracker::new(job, "/repo".into(), policy);

        assert!(tracker
            .observe(
                2,
                &EventPayload::ToolCallStarted {
                    call_id: Some("c1".into()),
                    tool: "Bash".into(),
                    input: json!({ "command": "git push --force origin main" }),
                    subagent: None,
                }
            )
            .is_none());

        let entry = tracker
            .observe(
                3,
                &EventPayload::ToolCallFinished {
                    call_id: Some("c1".into()),
                    tool: Some("Bash".into()),
                    output: Some("exit_code: 0\nok".into()),
                    is_error: false,
                    subagent: None,
                },
            )
            .expect("should produce command audit entry");

        match entry {
            TrackedAuditEntry::Command(cmd) => {
                assert_eq!(cmd.command, "git push --force origin main");
                assert_eq!(cmd.event_seq, Some(2));
                assert_eq!(cmd.exit_code, Some(0));
                assert_eq!(cmd.policy_action, Some(PolicyAction::RequireApproval));
            }
            _ => panic!("expected command entry"),
        }
    }

    #[test]
    fn cli_event_tracker_captures_antigravity_stream_json_commands_and_files() {
        let job = Job {
            id: Uuid::new_v4(),
            title: "Antigravity audit test".into(),
            prompt: "Run tests and edit file".into(),
            agent: AgentKind::Antigravity,
            runtime_plugin_id: None,
            repo_path: "/repo".into(),
            base_branch: None,
            worktree_branch: None,
            workspace_path: Some("/repo".into()),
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
        let policy = Arc::new(PolicyEngine::new(burl_core::default_policy_rules()));
        let mut tracker = CliEventAuditTracker::new(job, "/repo".into(), policy);

        let lines = [
            r#"{"event":"step_update","step_update":{"conversation_id":"c1","step_index":2,"state":"ACTIVE","step_type":"tool","tool_name":"run_command","tool_info":{"name":"run_command","parameters":{"CommandLine":"echo hello_audit","Cwd":"/repo/sub"}}}}"#,
            r#"{"event":"step_update","step_update":{"conversation_id":"c1","step_index":2,"state":"DONE","step_type":"tool","tool_name":"run_command","duration_seconds":0.4,"tool_info":{"name":"run_command","parameters":{"CommandLine":"echo hello_audit","Cwd":"/repo/sub"},"output":"Command exited with code 0.\n\nCommand output:\nhello_audit\n"}}}"#,
            r#"{"event":"step_update","step_update":{"conversation_id":"c1","step_index":3,"state":"ACTIVE","step_type":"tool","tool_name":"write_file","tool_info":{"name":"write_file","parameters":{"Path":"/repo/src/lib.rs"}}}}"#,
            r#"{"event":"step_update","step_update":{"conversation_id":"c1","step_index":3,"state":"DONE","step_type":"tool","tool_name":"write_file","duration_seconds":0.2,"tool_info":{"name":"write_file","parameters":{"Path":"/repo/src/lib.rs"}}}}"#,
            r#"{"event":"step_update","step_update":{"conversation_id":"c1","step_index":4,"state":"ACTIVE","step_type":"tool","tool_name":"multi_replace_file_content","tool_info":{"name":"multi_replace_file_content","parameters":{"TargetFile":"/repo/Cargo.toml"}}}}"#,
            r#"{"event":"step_update","step_update":{"conversation_id":"c1","step_index":4,"state":"DONE","step_type":"tool","tool_name":"multi_replace_file_content","duration_seconds":0.1,"tool_info":{"name":"multi_replace_file_content","parameters":{"TargetFile":"/repo/Cargo.toml"}}}}"#,
            r#"{"event":"step_update","step_update":{"conversation_id":"c1","step_index":5,"state":"ACTIVE","step_type":"tool","tool_name":"run_command","tool_info":{"name":"run_command","parameters":{"CommandLine":"cargo test"}}}}"#,
            r#"{"event":"step_update","step_update":{"conversation_id":"c1","step_index":5,"state":"DONE","step_type":"tool","tool_name":"run_command","tool_info":{"name":"run_command","parameters":{"CommandLine":"cargo test"},"output":"Command exited with code 101.\n"}}}"#,
        ];

        let mut recorded = Vec::new();
        let mut seq = 1u64;
        for line in lines {
            for payload in burl_agent::parse_output_line(
                AgentKind::Antigravity,
                burl_core::OutputStream::Stdout,
                line,
            ) {
                if let Some(entry) = tracker.observe(seq, &payload) {
                    recorded.push(entry);
                }
                seq += 1;
            }
        }

        assert_eq!(recorded.len(), 4);
        match &recorded[0] {
            TrackedAuditEntry::Command(cmd) => {
                assert_eq!(cmd.agent, AgentKind::Antigravity);
                assert_eq!(cmd.tool_name, "run_command");
                assert_eq!(cmd.command, "echo hello_audit");
                assert_eq!(cmd.working_dir.as_deref(), Some("/repo/sub"));
                assert_eq!(cmd.exit_code, Some(0));
                assert!(cmd
                    .output_excerpt
                    .as_deref()
                    .is_some_and(|o| o.contains("hello_audit")));
            }
            _ => panic!("expected first audit entry to be command"),
        }
        match &recorded[1] {
            TrackedAuditEntry::FileChange(fc) => {
                assert_eq!(fc.agent, AgentKind::Antigravity);
                assert_eq!(fc.source, "tool:write_file");
                assert_eq!(fc.path, "src/lib.rs");
                assert_eq!(fc.change_kind, FileChangeKind::Modified);
            }
            _ => panic!("expected second audit entry to be file change"),
        }
        match &recorded[2] {
            TrackedAuditEntry::FileChange(fc) => {
                assert_eq!(fc.source, "tool:multi_replace_file_content");
                assert_eq!(fc.path, "Cargo.toml");
            }
            _ => panic!("expected third audit entry to be file change"),
        }
        match &recorded[3] {
            TrackedAuditEntry::Command(cmd) => {
                assert_eq!(cmd.command, "cargo test");
                assert_eq!(cmd.exit_code, Some(101));
            }
            _ => panic!("expected fourth audit entry to be failed command"),
        }
    }

    #[test]
    fn exports_jsonl_and_csv_cleanly() {
        let now = Utc::now();
        let cmd = JobCommandRun {
            id: Uuid::new_v4(),
            job_id: Uuid::new_v4(),
            job_title: "Fix, \"quote\"".into(),
            repo_path: "/repo".into(),
            agent: AgentKind::CustomShell,
            chain_seq: 1,
            event_seq: Some(4),
            turn: None,
            tool_call_id: None,
            tool_name: "custom-shell".into(),
            command: "echo hello".into(),
            working_dir: Some("/repo".into()),
            started_at: now,
            finished_at: Some(now),
            duration_ms: Some(15),
            exit_code: Some(0),
            output_excerpt: Some("hello".into()),
            approval_outcome: ApprovalOutcome::Auto,
            policy_action: Some(PolicyAction::Allow),
            policy_rule: None,
            actor_id: None,
            actor_name: None,
            prev_hash: burl_core::AUDIT_GENESIS_HASH.into(),
            entry_hash: "abc".into(),
        };
        let jsonl = export_audit_jsonl(std::slice::from_ref(&cmd), &[]);
        assert!(jsonl.contains("\"record_type\":\"command_run\""));
        let csv = export_audit_csv(&[cmd], &[]);
        assert!(csv.contains("\"Fix, \"\"quote\"\"\""));
    }
}
