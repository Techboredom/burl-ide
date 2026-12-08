use crate::AgentKind;
use chrono::{DateTime, Utc};
use ring::digest::{Context, SHA256};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Genesis hash anchoring the first audit record (`chain_seq = 1`) for every job.
pub const AUDIT_GENESIS_HASH: &str =
    "0000000000000000000000000000000000000000000000000000000000000000";

const MAX_GLOB_PATTERN_CHARS: usize = 2048;
const MAX_GLOB_TEXT_CHARS: usize = 65_536;

/// Outcome of HITL / policy authorization for an audited command or file mutation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalOutcome {
    Auto,
    Approved,
    Denied,
    PolicyDenied,
}

impl ApprovalOutcome {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Approved => "approved",
            Self::Denied => "denied",
            Self::PolicyDenied => "policy_denied",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "approved" => Self::Approved,
            "denied" => Self::Denied,
            "policy_denied" => Self::PolicyDenied,
            _ => Self::Auto,
        }
    }
}

/// Kind of filesystem mutation captured in the audit ledger.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileChangeKind {
    Created,
    Modified,
    Deleted,
    Renamed,
}

impl FileChangeKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Created => "created",
            Self::Modified => "modified",
            Self::Deleted => "deleted",
            Self::Renamed => "renamed",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "created" => Self::Created,
            "deleted" => Self::Deleted,
            "renamed" => Self::Renamed,
            _ => Self::Modified,
        }
    }
}

/// Action taken when a pre-execution policy rule matches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PolicyAction {
    Allow,
    RequireApproval,
    Deny,
}

impl PolicyAction {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::RequireApproval => "require_approval",
            Self::Deny => "deny",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "allow" => Some(Self::Allow),
            "require_approval" => Some(Self::RequireApproval),
            "deny" => Some(Self::Deny),
            _ => None,
        }
    }

    fn priority(&self) -> u8 {
        match self {
            Self::Allow => 1,
            Self::RequireApproval => 2,
            Self::Deny => 3,
        }
    }
}

/// Scope targeted by a policy rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PolicyTarget {
    Command,
    Path,
}

/// Configurable pre-execution guardrail rule matching shell commands or workspace file paths.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyRule {
    pub id: String,
    pub name: String,
    pub target: PolicyTarget,
    pub pattern: String,
    pub action: PolicyAction,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

fn default_true() -> bool {
    true
}

/// Evaluation result returned by [`PolicyEngine`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyDecision {
    pub action: PolicyAction,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rule_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rule_name: Option<String>,
    pub reason: String,
}

impl PolicyDecision {
    fn allowed_default() -> Self {
        Self {
            action: PolicyAction::Allow,
            rule_id: None,
            rule_name: None,
            reason: "No blocking policy rule matched".to_string(),
        }
    }
}

/// Returns built-in starter policy rules protecting sensitive paths and destructive commands.
pub fn default_policy_rules() -> Vec<PolicyRule> {
    vec![
        PolicyRule {
            id: "builtin-env-files".to_string(),
            name: "Protect .env & Secret Files".to_string(),
            target: PolicyTarget::Path,
            pattern: "**/.env*".to_string(),
            action: PolicyAction::RequireApproval,
            enabled: true,
            description: Some(
                "Require human approval before creating or modifying .env files".to_string(),
            ),
        },
        PolicyRule {
            id: "builtin-ci-workflows".to_string(),
            name: "Protect CI/CD Workflows".to_string(),
            target: PolicyTarget::Path,
            pattern: ".github/workflows/**".to_string(),
            action: PolicyAction::RequireApproval,
            enabled: true,
            description: Some(
                "Require human approval before editing GitHub Actions workflows".to_string(),
            ),
        },
        PolicyRule {
            id: "builtin-force-push".to_string(),
            name: "Guard Git Force Push".to_string(),
            target: PolicyTarget::Command,
            pattern: "*git push*--force*".to_string(),
            action: PolicyAction::RequireApproval,
            enabled: true,
            description: Some(
                "Require human approval before force-pushing Git branches".to_string(),
            ),
        },
        PolicyRule {
            id: "builtin-root-wipe".to_string(),
            name: "Block Destructive Root Wipe".to_string(),
            target: PolicyTarget::Command,
            pattern: "*rm -rf /*".to_string(),
            action: PolicyAction::Deny,
            enabled: true,
            description: Some(
                "Deny commands attempting recursive deletion from filesystem root".to_string(),
            ),
        },
    ]
}

/// Deterministic policy engine evaluating command strings and workspace paths against rules.
/// Precedence when multiple enabled rules match: `Deny` > `RequireApproval` > `Allow`.
#[derive(Debug, Clone, Default)]
pub struct PolicyEngine {
    rules: Vec<PolicyRule>,
}

impl PolicyEngine {
    pub fn new(rules: Vec<PolicyRule>) -> Self {
        Self { rules }
    }

    pub fn rules(&self) -> &[PolicyRule] {
        &self.rules
    }

    fn evaluate(
        &self,
        target: PolicyTarget,
        label: &str,
        matches_rule: impl Fn(&PolicyRule) -> bool,
    ) -> PolicyDecision {
        let winning = self
            .rules
            .iter()
            .filter(|r| r.enabled && r.target == target && matches_rule(r))
            .max_by_key(|r| r.action.priority());
        match winning {
            Some(rule) => PolicyDecision {
                action: rule.action,
                rule_id: Some(rule.id.clone()),
                rule_name: Some(rule.name.clone()),
                reason: rule
                    .description
                    .clone()
                    .unwrap_or_else(|| format!("Matched {label} rule '{}'", rule.pattern)),
            },
            None => PolicyDecision::allowed_default(),
        }
    }

    pub fn evaluate_command(&self, command: &str) -> PolicyDecision {
        self.evaluate(PolicyTarget::Command, "command", |r| {
            command_pattern_match(&r.pattern, command)
        })
    }

    pub fn evaluate_path(&self, path: &str) -> PolicyDecision {
        let normalized = normalize_rel_path(path);
        self.evaluate(PolicyTarget::Path, "path", |r| {
            path_glob_match(&r.pattern, &normalized)
        })
    }
}

/// Lexically normalizes a path for policy glob matching: converts `\` to `/`,
/// strips repeated `./` and empty segments, resolves internal `..` segments, and
/// strips leading `/` so paths like `././.env`, `a/../.env`, and `.github//workflows/ci.yml`
/// cannot bypass path guardrails.
fn normalize_rel_path(path: &str) -> String {
    let replaced = path.trim().replace('\\', "/");
    let mut stack: Vec<&str> = Vec::new();
    for seg in replaced.split('/') {
        match seg {
            "" | "." => continue,
            ".." => {
                if !stack.is_empty() {
                    stack.pop();
                }
            }
            other => stack.push(other),
        }
    }
    stack.join("/")
}

/// Glob matcher supporting `*` (any chars except `/`), `**` (any chars including `/`), and `?`.
/// Also supports leading `**/` matching root-level files (e.g. `**/.env*` matches `.env` and `app/.env.local`).
/// Case-insensitive so `.ENV` matches `**/.env*` on case-insensitive filesystems as well.
pub fn path_glob_match(pattern: &str, text: &str) -> bool {
    let pat = normalize_rel_path(pattern).to_ascii_lowercase();
    let txt = normalize_rel_path(text).to_ascii_lowercase();
    if pat.is_empty() {
        return false;
    }
    if let Some(rest) = pat.strip_prefix("**/") {
        if glob_match_chars(rest, &txt, true) {
            return true;
        }
    }
    glob_match_chars(&pat, &txt, true)
}

/// Command pattern matcher: case-insensitive glob if pattern contains `*` or `?`,
/// otherwise case-insensitive substring match.
fn command_pattern_match(pattern: &str, command: &str) -> bool {
    let pat = pattern.trim().to_ascii_lowercase();
    if pat.is_empty() {
        return false;
    }
    let cmd = command.to_ascii_lowercase();
    if pat.contains('*') || pat.contains('?') {
        glob_match_chars(&pat, &cmd, false)
    } else {
        cmd.contains(&pat)
    }
}

/// Iterative O(m * n) time, O(n) space glob matcher (zero recursion, bounded input size).
/// Prevents stack overflow and quadratic heap allocations on crafted inputs.
fn glob_match_chars(pattern: &str, text: &str, path_mode: bool) -> bool {
    let p: Vec<char> = pattern.chars().take(MAX_GLOB_PATTERN_CHARS).collect();
    let t: Vec<char> = text.chars().take(MAX_GLOB_TEXT_CHARS).collect();
    let m = p.len();
    let n = t.len();

    // Tokenize pattern into atomic match ops so `**/` and `**` are single steps.
    #[derive(Clone, Copy)]
    enum Token {
        DoubleStarSlash, // `**/` -> matches zero or more chars including `/`, or empty
        DoubleStar,      // `**`  -> matches zero or more chars including `/`
        Star,            // `*`   -> matches zero or more chars (no `/` in path_mode)
        Question,        // `?`   -> matches 1 char (no `/` in path_mode)
        Literal(char),
    }

    let mut tokens: Vec<Token> = Vec::with_capacity(m);
    let mut i = 0;
    while i < m {
        if p[i] == '*' {
            if path_mode && i + 1 < m && p[i + 1] == '*' {
                if i + 2 < m && p[i + 2] == '/' {
                    tokens.push(Token::DoubleStarSlash);
                    i += 3;
                } else {
                    tokens.push(Token::DoubleStar);
                    i += 2;
                }
            } else {
                // Collapse consecutive single `*` in command mode (or path mode)
                if !matches!(tokens.last(), Some(Token::Star)) {
                    tokens.push(Token::Star);
                }
                i += 1;
            }
        } else if p[i] == '?' {
            tokens.push(Token::Question);
            i += 1;
        } else {
            tokens.push(Token::Literal(p[i]));
            i += 1;
        }
    }

    // Bottom-up DP over `tokens[tok_idx..]` matching `t[ti..]`:
    // `next[ti]` holds result for `tok_idx + 1`, `curr[ti]` holds result for `tok_idx`.
    let mut next = vec![false; n + 1];
    next[n] = true;
    let mut curr = vec![false; n + 1];

    for tok in tokens.into_iter().rev() {
        curr.fill(false);
        match tok {
            Token::DoubleStarSlash => {
                // Can match empty (`next[ti]`) OR consume any char and stay in DoubleStarSlash (`curr[ti + 1]`)
                // Wait: `**/` matches empty OR `anything + '/'`!
                // Note: original semantics allowed `**/` to match zero segments (`dp(pi+3, ti)`) OR
                // `**` matching zero chars followed by literal `/` (`dp(pi+2, ti)`), OR consuming any char `t[ti]`.
                // To match exact original behavior: `**/foo` matches `foo`, `/foo`, `a/b/foo`, and `a/foo` (NOT `afoo`).
                // Original `dp(pi+2, ti)` required matching the `/` if `**` matched empty; `dp(pi+3, ti)` skipped `**/`.
                // Wait: in original code, `dp(pi, ti+1)` stayed at `pi` (`**/`), so `**/foo` could consume `a` and then
                // skip `**/` at `foo`, matching `afoo`! Let's fix that too OR keep strict segment boundary:
                // Actually `**/` should match empty (at start or after `/`), OR consume up to a `/`!
                // Wait: let's check tests: `path_glob_match("**/.env*", ".env")` -> stripped leading `**/`
                // `path_glob_match("a/**/b", "a/b")` and `path_glob_match("a/**/b", "a/x/y/b")`:
                // If `DoubleStarSlash` allows:
                // - zero segments: `next[ti]` (since preceding `/` already ended the segment or we're at start)
                // - consume any char `t[ti]` and continue ONLY if we hit a `/` before transitioning to `next`?
                // Let's keep `curr[n] = next[n]`, and for `ti` from `n-1` down to `0`:
                // If `t[ti] == '/'`, we can finish matching `**/` at `ti + 1` (`next[ti + 1]`).
                // Plus we can always skip `**/` at `ti` if `ti == 0 || t[ti - 1] == '/'` (or `next[ti]`).
                // Even simpler: represent `**/` as `DoubleStar` + optional `/`? No, track a second boolean `after_slash`?
                // Easy: track whether any suffix `j >= ti` has `t[j] == '/' && next[j + 1]`!
                let mut can_finish_after_slash = false;
                curr[n] = next[n];
                for ti in (0..n).rev() {
                    if t[ti] == '/' && next[ti + 1] {
                        can_finish_after_slash = true;
                    }
                    curr[ti] = next[ti] || can_finish_after_slash;
                }
            }
            Token::DoubleStar => {
                curr[n] = next[n];
                for ti in (0..n).rev() {
                    curr[ti] = next[ti] || curr[ti + 1];
                }
            }
            Token::Star => {
                curr[n] = next[n];
                for ti in (0..n).rev() {
                    let take = (!path_mode || t[ti] != '/') && curr[ti + 1];
                    curr[ti] = next[ti] || take;
                }
            }
            Token::Question => {
                for ti in (0..n).rev() {
                    curr[ti] = (!path_mode || t[ti] != '/') && next[ti + 1];
                }
            }
            Token::Literal(c) => {
                for ti in (0..n).rev() {
                    curr[ti] = t[ti] == c && next[ti + 1];
                }
            }
        }
        std::mem::swap(&mut next, &mut curr);
    }

    next[0]
}

/// Persisted audit record of a command executed (or attempted) by an agent.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobCommandRun {
    pub id: Uuid,
    pub job_id: Uuid,
    pub job_title: String,
    pub repo_path: String,
    pub agent: AgentKind,
    pub chain_seq: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub event_seq: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    pub tool_name: String,
    pub command: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub working_dir: Option<String>,
    pub started_at: DateTime<Utc>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_excerpt: Option<String>,
    pub approval_outcome: ApprovalOutcome,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub policy_action: Option<PolicyAction>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub policy_rule: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor_name: Option<String>,
    pub prev_hash: String,
    pub entry_hash: String,
}

/// Persisted audit record of a file mutation performed (or attempted) by an agent.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobFileChange {
    pub id: Uuid,
    pub job_id: Uuid,
    pub job_title: String,
    pub repo_path: String,
    pub agent: AgentKind,
    pub chain_seq: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub event_seq: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    pub source: String,
    pub change_kind: FileChangeKind,
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub before_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after_sha256: Option<String>,
    pub added_lines: i32,
    pub removed_lines: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diff_patch: Option<String>,
    pub approval_outcome: ApprovalOutcome,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub policy_action: Option<PolicyAction>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub policy_rule: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor_name: Option<String>,
    pub created_at: DateTime<Utc>,
    pub prev_hash: String,
    pub entry_hash: String,
}

/// Input payload used to append a command run to the hash-chained audit ledger.
#[derive(Debug, Clone)]
pub struct NewCommandRun {
    pub job_id: Uuid,
    pub job_title: String,
    pub repo_path: String,
    pub agent: AgentKind,
    pub event_seq: Option<i64>,
    pub turn: Option<u32>,
    pub tool_call_id: Option<String>,
    pub tool_name: String,
    pub command: String,
    pub working_dir: Option<String>,
    pub started_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
    pub duration_ms: Option<i64>,
    pub exit_code: Option<i32>,
    pub output_excerpt: Option<String>,
    pub approval_outcome: ApprovalOutcome,
    pub policy_action: Option<PolicyAction>,
    pub policy_rule: Option<String>,
    pub actor_id: Option<Uuid>,
    pub actor_name: Option<String>,
}

/// Input payload used to append a file mutation to the hash-chained audit ledger.
#[derive(Debug, Clone)]
pub struct NewFileChange {
    pub job_id: Uuid,
    pub job_title: String,
    pub repo_path: String,
    pub agent: AgentKind,
    pub event_seq: Option<i64>,
    pub turn: Option<u32>,
    pub tool_call_id: Option<String>,
    pub source: String,
    pub change_kind: FileChangeKind,
    pub path: String,
    pub old_path: Option<String>,
    pub before_sha256: Option<String>,
    pub after_sha256: Option<String>,
    pub added_lines: i32,
    pub removed_lines: i32,
    pub diff_patch: Option<String>,
    pub approval_outcome: ApprovalOutcome,
    pub policy_action: Option<PolicyAction>,
    pub policy_rule: Option<String>,
    pub actor_id: Option<Uuid>,
    pub actor_name: Option<String>,
    pub created_at: DateTime<Utc>,
}

/// Query filter for cross-job and per-job audit ledger endpoints.
#[derive(Debug, Clone, Default)]
pub struct AuditQueryFilter {
    pub job_id: Option<Uuid>,
    pub repo: Option<String>,
    pub agent: Option<AgentKind>,
    pub path_glob: Option<String>,
    pub command: Option<String>,
    pub exit_status: Option<String>,
    pub since: Option<DateTime<Utc>>,
    pub until: Option<DateTime<Utc>>,
    pub limit: Option<i64>,
}

/// Integrity report for a job's SHA-256 tamper-evident audit chain.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditChainVerification {
    pub valid: bool,
    pub total_entries: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head_hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub broken_at_seq: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Combined per-job audit trail response.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobAuditSummary {
    pub job_id: Uuid,
    pub commands: Vec<JobCommandRun>,
    pub file_changes: Vec<JobFileChange>,
    pub chain: AuditChainVerification,
}

fn finish_sha256_hex(ctx: Context) -> String {
    use std::fmt::Write as _;
    let digest = ctx.finish();
    let mut hex = String::with_capacity(64);
    for b in digest.as_ref() {
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

/// Computes lowercase hex SHA-256 digest of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut ctx = Context::new(&SHA256);
    ctx.update(bytes);
    finish_sha256_hex(ctx)
}

fn push_field(ctx: &mut Context, label: &str, val: &str) {
    ctx.update(label.as_bytes());
    ctx.update(b"=");
    ctx.update(&(val.len() as u64).to_be_bytes());
    ctx.update(b":");
    ctx.update(val.as_bytes());
    ctx.update(b"\n");
}

fn push_command_v1_fields(ctx: &mut Context, cmd: &JobCommandRun) {
    push_field(ctx, "kind", "command_run");
    push_field(ctx, "prev_hash", &cmd.prev_hash);
    push_field(ctx, "chain_seq", &cmd.chain_seq.to_string());
    push_field(ctx, "id", &cmd.id.to_string());
    push_field(ctx, "job_id", &cmd.job_id.to_string());
    push_field(ctx, "agent", cmd.agent.as_str());
    push_field(ctx, "tool_name", &cmd.tool_name);
    push_field(ctx, "command", &cmd.command);
    push_field(
        ctx,
        "working_dir",
        cmd.working_dir.as_deref().unwrap_or(""),
    );
    push_field(ctx, "started_at", &cmd.started_at.to_rfc3339());
    push_field(
        ctx,
        "exit_code",
        &cmd.exit_code.map(|c| c.to_string()).unwrap_or_default(),
    );
    push_field(
        ctx,
        "output_excerpt",
        cmd.output_excerpt.as_deref().unwrap_or(""),
    );
    push_field(ctx, "approval", cmd.approval_outcome.as_str());
    push_field(
        ctx,
        "policy_action",
        cmd.policy_action.map(|a| a.as_str()).unwrap_or(""),
    );
    push_field(
        ctx,
        "policy_rule",
        cmd.policy_rule.as_deref().unwrap_or(""),
    );
}

fn compute_command_entry_hash_v1(cmd: &JobCommandRun) -> String {
    let mut ctx = Context::new(&SHA256);
    push_command_v1_fields(&mut ctx, cmd);
    finish_sha256_hex(ctx)
}

/// Computes the deterministic SHA-256 hash linking a command run entry to `prev_hash`,
/// covering all forensic fields including actor attribution, job metadata, and timings.
pub fn compute_command_entry_hash(cmd: &JobCommandRun) -> String {
    let mut ctx = Context::new(&SHA256);
    push_command_v1_fields(&mut ctx, cmd);
    push_field(&mut ctx, "schema_version", "2");
    push_field(&mut ctx, "job_title", &cmd.job_title);
    push_field(&mut ctx, "repo_path", &cmd.repo_path);
    push_field(
        &mut ctx,
        "event_seq",
        &cmd.event_seq.map(|v| v.to_string()).unwrap_or_default(),
    );
    push_field(
        &mut ctx,
        "turn",
        &cmd.turn.map(|v| v.to_string()).unwrap_or_default(),
    );
    push_field(
        &mut ctx,
        "tool_call_id",
        cmd.tool_call_id.as_deref().unwrap_or(""),
    );
    push_field(
        &mut ctx,
        "finished_at",
        &cmd.finished_at
            .map(|t| t.to_rfc3339())
            .unwrap_or_default(),
    );
    push_field(
        &mut ctx,
        "duration_ms",
        &cmd.duration_ms.map(|v| v.to_string()).unwrap_or_default(),
    );
    push_field(
        &mut ctx,
        "actor_id",
        &cmd.actor_id.map(|id| id.to_string()).unwrap_or_default(),
    );
    push_field(
        &mut ctx,
        "actor_name",
        cmd.actor_name.as_deref().unwrap_or(""),
    );
    finish_sha256_hex(ctx)
}

fn push_file_change_v1_fields(ctx: &mut Context, fc: &JobFileChange) {
    push_field(ctx, "kind", "file_change");
    push_field(ctx, "prev_hash", &fc.prev_hash);
    push_field(ctx, "chain_seq", &fc.chain_seq.to_string());
    push_field(ctx, "id", &fc.id.to_string());
    push_field(ctx, "job_id", &fc.job_id.to_string());
    push_field(ctx, "agent", fc.agent.as_str());
    push_field(ctx, "source", &fc.source);
    push_field(ctx, "change_kind", fc.change_kind.as_str());
    push_field(ctx, "path", &fc.path);
    push_field(ctx, "old_path", fc.old_path.as_deref().unwrap_or(""));
    push_field(
        ctx,
        "before_sha256",
        fc.before_sha256.as_deref().unwrap_or(""),
    );
    push_field(
        ctx,
        "after_sha256",
        fc.after_sha256.as_deref().unwrap_or(""),
    );
    push_field(ctx, "added_lines", &fc.added_lines.to_string());
    push_field(ctx, "removed_lines", &fc.removed_lines.to_string());
    push_field(
        ctx,
        "diff_patch",
        fc.diff_patch.as_deref().unwrap_or(""),
    );
    push_field(ctx, "approval", fc.approval_outcome.as_str());
    push_field(
        ctx,
        "policy_action",
        fc.policy_action.map(|a| a.as_str()).unwrap_or(""),
    );
    push_field(
        ctx,
        "policy_rule",
        fc.policy_rule.as_deref().unwrap_or(""),
    );
    push_field(ctx, "created_at", &fc.created_at.to_rfc3339());
}

fn compute_file_change_entry_hash_v1(fc: &JobFileChange) -> String {
    let mut ctx = Context::new(&SHA256);
    push_file_change_v1_fields(&mut ctx, fc);
    finish_sha256_hex(ctx)
}

/// Computes the deterministic SHA-256 hash linking a file change entry to `prev_hash`,
/// covering all forensic fields including actor attribution and job metadata.
pub fn compute_file_change_entry_hash(fc: &JobFileChange) -> String {
    let mut ctx = Context::new(&SHA256);
    push_file_change_v1_fields(&mut ctx, fc);
    push_field(&mut ctx, "schema_version", "2");
    push_field(&mut ctx, "job_title", &fc.job_title);
    push_field(&mut ctx, "repo_path", &fc.repo_path);
    push_field(
        &mut ctx,
        "event_seq",
        &fc.event_seq.map(|v| v.to_string()).unwrap_or_default(),
    );
    push_field(
        &mut ctx,
        "turn",
        &fc.turn.map(|v| v.to_string()).unwrap_or_default(),
    );
    push_field(
        &mut ctx,
        "tool_call_id",
        fc.tool_call_id.as_deref().unwrap_or(""),
    );
    push_field(
        &mut ctx,
        "actor_id",
        &fc.actor_id.map(|id| id.to_string()).unwrap_or_default(),
    );
    push_field(
        &mut ctx,
        "actor_name",
        fc.actor_name.as_deref().unwrap_or(""),
    );
    finish_sha256_hex(ctx)
}

/// Verifies the contiguous per-job SHA-256 hash chain across both command runs and file changes.
/// Accepts both v2 (full-forensic) and legacy v1 entry digests for seamless backward compatibility.
pub fn verify_job_audit_chain(
    commands: &[JobCommandRun],
    file_changes: &[JobFileChange],
) -> AuditChainVerification {
    enum EntryRef<'a> {
        Cmd(&'a JobCommandRun),
        File(&'a JobFileChange),
    }

    let mut entries: Vec<(i64, EntryRef<'_>)> =
        Vec::with_capacity(commands.len() + file_changes.len());
    for c in commands {
        entries.push((c.chain_seq, EntryRef::Cmd(c)));
    }
    for f in file_changes {
        entries.push((f.chain_seq, EntryRef::File(f)));
    }
    entries.sort_by_key(|(seq, _)| *seq);

    if entries.is_empty() {
        return AuditChainVerification {
            valid: true,
            total_entries: 0,
            head_hash: None,
            broken_at_seq: None,
            error: None,
        };
    }

    let mut expected_prev = AUDIT_GENESIS_HASH.to_string();

    for (expected_seq, (seq, entry)) in (1_i64..).zip(entries.iter()) {
        if *seq != expected_seq {
            return AuditChainVerification {
                valid: false,
                total_entries: entries.len(),
                head_hash: Some(expected_prev),
                broken_at_seq: Some(*seq),
                error: Some(format!(
                    "Non-contiguous audit chain: expected seq {expected_seq}, found {seq}"
                )),
            };
        }

        let (prev_hash, stored_hash, recomputed_v2, recomputed_v1) = match entry {
            EntryRef::Cmd(c) => (
                c.prev_hash.as_str(),
                c.entry_hash.as_str(),
                compute_command_entry_hash(c),
                compute_command_entry_hash_v1(c),
            ),
            EntryRef::File(f) => (
                f.prev_hash.as_str(),
                f.entry_hash.as_str(),
                compute_file_change_entry_hash(f),
                compute_file_change_entry_hash_v1(f),
            ),
        };

        if prev_hash != expected_prev {
            return AuditChainVerification {
                valid: false,
                total_entries: entries.len(),
                head_hash: Some(expected_prev),
                broken_at_seq: Some(*seq),
                error: Some(format!(
                    "Chain link mismatch at seq {seq}: prev_hash does not match prior entry_hash"
                )),
            };
        }

        if stored_hash != recomputed_v2 && stored_hash != recomputed_v1 {
            return AuditChainVerification {
                valid: false,
                total_entries: entries.len(),
                head_hash: Some(expected_prev),
                broken_at_seq: Some(*seq),
                error: Some(format!(
                    "Entry digest mismatch at seq {seq}: record content was altered"
                )),
            };
        }

        expected_prev = stored_hash.to_string();
    }

    AuditChainVerification {
        valid: true,
        total_entries: entries.len(),
        head_hash: Some(expected_prev),
        broken_at_seq: None,
        error: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_glob_and_command_patterns_match_accurately() {
        assert!(path_glob_match("**/.env*", ".env"));
        assert!(path_glob_match("**/.env*", ".env.local"));
        assert!(path_glob_match("**/.env*", "services/api/.env.production"));
        // Normalization bypass resistance: repeated `./`, `..`, `//`, and case variations
        assert!(path_glob_match("**/.env*", "././.env"));
        assert!(path_glob_match("**/.env*", "subdir/../.env"));
        assert!(path_glob_match("**/.env*", "services//api/.ENV.local"));
        assert!(!path_glob_match("**/.env*", "src/environment.rs"));

        assert!(path_glob_match(
            ".github/workflows/**",
            ".github/workflows/ci.yml"
        ));
        assert!(path_glob_match(
            ".github/workflows/**",
            "./.github//workflows/nested/deploy.yaml"
        ));
        assert!(path_glob_match(
            ".github/workflows/**",
            "foo/../.github/workflows/ci.yml"
        ));
        assert!(!path_glob_match(".github/workflows/**", "src/workflows.rs"));

        assert!(command_pattern_match("*rm -rf /*", "sudo rm -rf /"));
        assert!(command_pattern_match(
            "*git push*--force*",
            "git push origin main --force"
        ));
        assert!(command_pattern_match(
            "drop table",
            "psql -c 'DROP TABLE users;'"
        ));
        assert!(!command_pattern_match("*rm -rf /*", "rm -rf ./target"));
    }

    #[test]
    fn policy_engine_enforces_deny_over_approval_over_allow() {
        let rules = vec![
            PolicyRule {
                id: "r1".into(),
                name: "Allow git".into(),
                target: PolicyTarget::Command,
                pattern: "git *".into(),
                action: PolicyAction::Allow,
                enabled: true,
                description: None,
            },
            PolicyRule {
                id: "r2".into(),
                name: "Approve push".into(),
                target: PolicyTarget::Command,
                pattern: "*git push*".into(),
                action: PolicyAction::RequireApproval,
                enabled: true,
                description: None,
            },
            PolicyRule {
                id: "r3".into(),
                name: "Deny force push".into(),
                target: PolicyTarget::Command,
                pattern: "*--force*".into(),
                action: PolicyAction::Deny,
                enabled: true,
                description: None,
            },
        ];
        let engine = PolicyEngine::new(rules);

        let d1 = engine.evaluate_command("git status");
        assert_eq!(d1.action, PolicyAction::Allow);

        let d2 = engine.evaluate_command("git push origin feat");
        assert_eq!(d2.action, PolicyAction::RequireApproval);
        assert_eq!(d2.rule_id.as_deref(), Some("r2"));

        let d3 = engine.evaluate_command("git push --force origin main");
        assert_eq!(d3.action, PolicyAction::Deny);
        assert_eq!(d3.rule_id.as_deref(), Some("r3"));
    }

    #[test]
    fn audit_hash_chain_verifies_and_detects_tampering() {
        let job_id = Uuid::new_v4();
        let actor_id = Uuid::new_v4();
        let now = Utc::now();

        let mut cmd = JobCommandRun {
            id: Uuid::new_v4(),
            job_id,
            job_title: "Test".into(),
            repo_path: "/repo".into(),
            agent: AgentKind::Native,
            chain_seq: 1,
            event_seq: Some(5),
            turn: Some(1),
            tool_call_id: Some("call_1".into()),
            tool_name: "run_command".into(),
            command: "cargo test".into(),
            working_dir: Some("/repo".into()),
            started_at: now,
            finished_at: Some(now),
            duration_ms: Some(120),
            exit_code: Some(0),
            output_excerpt: Some("ok".into()),
            approval_outcome: ApprovalOutcome::Auto,
            policy_action: Some(PolicyAction::Allow),
            policy_rule: None,
            actor_id: Some(actor_id),
            actor_name: Some("alice".into()),
            prev_hash: AUDIT_GENESIS_HASH.to_string(),
            entry_hash: String::new(),
        };
        cmd.entry_hash = compute_command_entry_hash(&cmd);

        let mut fc = JobFileChange {
            id: Uuid::new_v4(),
            job_id,
            job_title: "Test".into(),
            repo_path: "/repo".into(),
            agent: AgentKind::Native,
            chain_seq: 2,
            event_seq: Some(7),
            turn: Some(1),
            tool_call_id: Some("call_2".into()),
            source: "tool:edit_file".into(),
            change_kind: FileChangeKind::Modified,
            path: "src/lib.rs".into(),
            old_path: None,
            before_sha256: Some(sha256_hex(b"old")),
            after_sha256: Some(sha256_hex(b"new")),
            added_lines: 1,
            removed_lines: 1,
            diff_patch: Some("-old\n+new\n".into()),
            approval_outcome: ApprovalOutcome::Approved,
            policy_action: Some(PolicyAction::RequireApproval),
            policy_rule: Some("Protect src".into()),
            actor_id: Some(actor_id),
            actor_name: Some("alice".into()),
            created_at: now,
            prev_hash: cmd.entry_hash.clone(),
            entry_hash: String::new(),
        };
        fc.entry_hash = compute_file_change_entry_hash(&fc);

        let ok = verify_job_audit_chain(&[cmd.clone()], &[fc.clone()]);
        assert!(ok.valid, "{ok:?}");
        assert_eq!(ok.total_entries, 2);
        assert_eq!(ok.head_hash.as_deref(), Some(fc.entry_hash.as_str()));

        // Tamper with command text
        let mut tampered_cmd = cmd.clone();
        tampered_cmd.command = "rm -rf /".into();
        let bad = verify_job_audit_chain(&[tampered_cmd], &[fc.clone()]);
        assert!(!bad.valid);
        assert_eq!(bad.broken_at_seq, Some(1));

        // Tamper with actor attribution (must be detected by v2 hash)
        let mut tampered_actor = cmd.clone();
        tampered_actor.actor_name = Some("bob".into());
        let bad_actor = verify_job_audit_chain(&[tampered_actor], &[fc]);
        assert!(!bad_actor.valid);
        assert_eq!(bad_actor.broken_at_seq, Some(1));
    }
}
