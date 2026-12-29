use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobStatus {
    Queued,
    Provisioning,
    Running,
    WaitingForInput,
    Paused,
    Succeeded,
    Failed,
    Cancelled,
}

impl JobStatus {
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Succeeded | Self::Failed | Self::Cancelled)
    }

    pub fn is_active(self) -> bool {
        matches!(
            self,
            Self::Queued
                | Self::Provisioning
                | Self::Running
                | Self::WaitingForInput
                | Self::Paused
        )
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Provisioning => "provisioning",
            Self::Running => "running",
            Self::WaitingForInput => "waiting_for_input",
            Self::Paused => "paused",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }
}

impl fmt::Display for JobStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for JobStatus {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s {
            "queued" => Ok(Self::Queued),
            "provisioning" => Ok(Self::Provisioning),
            "running" => Ok(Self::Running),
            "waiting_for_input" => Ok(Self::WaitingForInput),
            "paused" => Ok(Self::Paused),
            "succeeded" => Ok(Self::Succeeded),
            "failed" => Ok(Self::Failed),
            "cancelled" => Ok(Self::Cancelled),
            other => Err(format!("unknown job status: {other}")),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AgentKind {
    ClaudeCode,
    #[serde(rename = "opencode")]
    OpenCode,
    Pi,
    Antigravity,
    Acp,
    Native,
    CustomShell,
    Plugin,
}

impl AgentKind {
    pub fn all() -> &'static [AgentKind] {
        &[
            Self::ClaudeCode,
            Self::OpenCode,
            Self::Pi,
            Self::Antigravity,
            Self::Acp,
            Self::Native,
            Self::CustomShell,
            Self::Plugin,
        ]
    }

    pub fn built_ins() -> &'static [AgentKind] {
        &[
            Self::ClaudeCode,
            Self::OpenCode,
            Self::Pi,
            Self::Antigravity,
            Self::Acp,
            Self::Native,
            Self::CustomShell,
        ]
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude-code",
            Self::OpenCode => "opencode",
            Self::Pi => "pi",
            Self::Antigravity => "antigravity",
            Self::Acp => "acp",
            Self::Native => "native",
            Self::CustomShell => "custom-shell",
            Self::Plugin => "plugin",
        }
    }
}

impl fmt::Display for AgentKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for AgentKind {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s {
            "claude-code" | "claude" => Ok(Self::ClaudeCode),
            "opencode" | "open-code" => Ok(Self::OpenCode),
            "pi" => Ok(Self::Pi),
            "antigravity" | "agy" => Ok(Self::Antigravity),
            "acp" => Ok(Self::Acp),
            "native" | "burl-native" => Ok(Self::Native),
            "custom-shell" | "shell" => Ok(Self::CustomShell),
            "plugin" => Ok(Self::Plugin),
            other => Err(format!("unknown agent kind: {other}")),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentPresetInfo {
    pub kind: AgentKind,
    pub display_name: String,
    pub description: String,
    pub default_binary: String,
    pub resolved_binary: Option<String>,
    pub available: bool,
    pub supports_model: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobVisibility {
    #[default]
    Shared,
    Private,
}

impl JobVisibility {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Shared => "shared",
            Self::Private => "private",
        }
    }
}

impl FromStr for JobVisibility {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "shared" | "" => Ok(Self::Shared),
            "private" => Ok(Self::Private),
            other => Err(format!("unknown job visibility '{other}'")),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Job {
    pub id: Uuid,
    pub title: String,
    pub prompt: String,
    pub agent: AgentKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_plugin_id: Option<String>,
    pub repo_path: String,
    pub base_branch: Option<String>,
    pub worktree_branch: Option<String>,
    pub workspace_path: Option<String>,
    pub command_override: Option<String>,
    pub model: Option<String>,
    pub status: JobStatus,
    pub exit_code: Option<i32>,
    pub error_message: Option<String>,
    pub created_at: DateTime<Utc>,
    pub started_at: Option<DateTime<Utc>>,
    pub finished_at: Option<DateTime<Utc>>,
    pub last_seq: u64,
    #[serde(default)]
    pub turns: u32,
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub estimated_cost_usd: Option<f64>,
    #[serde(default)]
    pub has_checkpoint: bool,
    #[serde(default)]
    pub require_approval: bool,
    #[serde(default)]
    pub max_turns: Option<u32>,
    #[serde(default)]
    pub max_cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_token_budget: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orchestrator_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orchestrator_thinking_token_budget: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_prompt: Option<String>,
    #[serde(default)]
    pub system_prompt_replace: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_by: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_by_name: Option<String>,
    #[serde(default)]
    pub visibility: JobVisibility,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comparison_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub runner_tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assigned_node_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assigned_node_name: Option<String>,
    /// When `true`, the agent may spawn child jobs mid-run (`spawn_job` / `burl spawn-job`)
    /// and Burl will auto-launch follow-up suggestions or the next Project task on completion.
    #[serde(default)]
    pub auto_spawn_jobs: bool,
    /// Optional per-job maximum recursion depth for auto-spawned child jobs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_spawn_max_depth: Option<u32>,
    /// Optional per-job maximum child jobs this job (and descendants) may spawn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_spawn_max_children: Option<u32>,
    /// Parent job UUID if this job was automatically or agent-spawned by another job.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_job_id: Option<Uuid>,
    /// Recursion depth in the auto-spawn tree (`0` = root job).
    #[serde(default)]
    pub spawn_depth: u32,
    /// Timestamp when this job's branch was applied/merged into its Project.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applied_to_project_at: Option<DateTime<Utc>>,
    /// Resulting commit SHA recorded when this job was applied to its Project.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applied_commit_sha: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateJobRequest {
    pub title: Option<String>,
    pub prompt: String,
    pub agent: AgentKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_plugin_id: Option<String>,
    pub repo_path: Option<String>,
    pub base_branch: Option<String>,
    pub command_override: Option<String>,
    pub model: Option<String>,
    #[serde(default)]
    pub require_approval: bool,
    #[serde(default)]
    pub max_turns: Option<u32>,
    #[serde(default)]
    pub max_cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_token_budget: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orchestrator_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orchestrator_thinking_token_budget: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_prompt: Option<String>,
    #[serde(default)]
    pub system_prompt_replace: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visibility: Option<JobVisibility>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<Uuid>,
    #[serde(default)]
    pub runner_tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue: Option<String>,
    /// Explicit per-job opt-in/opt-out for Auto-Create Jobs. When `None`, uses the server default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_spawn_jobs: Option<bool>,
    /// Optional per-job maximum recursion depth for auto-spawned child jobs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_spawn_max_depth: Option<u32>,
    /// Optional per-job maximum child jobs per parent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_spawn_max_children: Option<u32>,
}

fn default_auto_spawn_max_depth() -> u32 {
    2
}

fn default_auto_spawn_max_children() -> u32 {
    3
}

fn default_auto_spawn_hard_max_depth() -> u32 {
    5
}

fn default_auto_spawn_hard_max_children() -> u32 {
    10
}

fn default_true_auto_spawn() -> bool {
    true
}

/// Global default settings and safety caps for Auto-Create / Auto-Spawn Jobs.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AutoSpawnConfig {
    /// Whether newly launched jobs default to `auto_spawn_jobs = true` when not explicitly set.
    #[serde(default)]
    pub default_enabled: bool,
    /// Default max recursion depth (`0` = root job cannot spawn; `2` = root -> child -> grandchild).
    #[serde(default = "default_auto_spawn_max_depth")]
    pub default_max_depth: u32,
    /// Default max child jobs a single parent job may spawn.
    #[serde(default = "default_auto_spawn_max_children")]
    pub default_max_children: u32,
    /// Server-wide hard ceiling on spawn depth even if a job requests higher.
    #[serde(default = "default_auto_spawn_hard_max_depth")]
    pub hard_max_depth: u32,
    /// Server-wide hard ceiling on child jobs per parent.
    #[serde(default = "default_auto_spawn_hard_max_children")]
    pub hard_max_children: u32,
    /// When an auto-spawn job succeeds without having spawned children mid-run,
    /// automatically launch extracted Suggested Actions (up to the child budget).
    #[serde(default = "default_true_auto_spawn")]
    pub auto_spawn_on_completion: bool,
    /// When an auto-spawn job linked to a Project succeeds and has no extracted
    /// suggested actions, automatically launch the next `Todo` task in that Project.
    #[serde(default = "default_true_auto_spawn")]
    pub auto_spawn_next_project_task: bool,
    /// Automatically stage & commit changes made by autonomous jobs (`auto_spawn_jobs = true`)
    /// to a branch upon completion so chained tasks accumulate cleanly on a reviewable branch.
    #[serde(default = "default_true_auto_spawn")]
    pub auto_commit_to_branch: bool,
}

impl Default for AutoSpawnConfig {
    fn default() -> Self {
        Self {
            default_enabled: false,
            default_max_depth: default_auto_spawn_max_depth(),
            default_max_children: default_auto_spawn_max_children(),
            hard_max_depth: default_auto_spawn_hard_max_depth(),
            hard_max_children: default_auto_spawn_hard_max_children(),
            auto_spawn_on_completion: true,
            auto_spawn_next_project_task: true,
            auto_commit_to_branch: true,
        }
    }
}

impl AutoSpawnConfig {
    /// Clamps limits into safe operational bounds.
    pub fn sanitized(mut self) -> Self {
        self.hard_max_depth = self.hard_max_depth.clamp(1, 10);
        self.hard_max_children = self.hard_max_children.clamp(1, 50);
        self.default_max_depth = self.default_max_depth.min(self.hard_max_depth);
        self.default_max_children = self
            .default_max_children
            .clamp(1, self.hard_max_children);
        self
    }

    pub fn effective_max_depth(&self, requested: Option<u32>) -> u32 {
        requested
            .unwrap_or(self.default_max_depth)
            .min(self.hard_max_depth)
    }

    pub fn effective_max_children(&self, requested: Option<u32>) -> u32 {
        requested
            .unwrap_or(self.default_max_children)
            .clamp(1, self.hard_max_children)
    }
}

/// Request sent by an active job (via `spawn_job` tool or `burl spawn-job` CLI)
/// to spawn a child/follow-up job on the Burl control plane.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpawnChildJobRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<AgentKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_branch: Option<String>,
    /// When `true` (default) and the parent belongs to a Project, creates and links a Project Task.
    #[serde(default)]
    pub create_project_task: Option<bool>,
    /// Optional priority (`low`, `medium`, `high`, `urgent`) for the linked Project Task.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runner_tags: Option<Vec<String>>,
}

/// Response returned to an active job after spawning a child job.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpawnChildJobResponse {
    pub job_id: Uuid,
    pub title: String,
    pub status: JobStatus,
    pub spawn_depth: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<Uuid>,
    pub remaining_children: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResumeJobRequest {
    pub prompt: Option<String>,
}

fn default_true_rewind() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TurnCheckpointInfo {
    pub job_id: Uuid,
    pub turn: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_head_sha: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_tree_sha: Option<String>,
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimated_cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RewindJobRequest {
    pub turn: u32,
    #[serde(default = "default_true_rewind")]
    pub restore_workspace: bool,
    #[serde(default)]
    pub prompt: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SteerJobRequest {
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApprovalDecisionRequest {
    pub approved: bool,
    pub note: Option<String>,
}

// --- Phase 18: Parallel "Best-of-N" / Model Arena Comparisons ---

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComparisonVariantSpec {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub agent: AgentKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_plugin_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_override: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateComparisonRequest {
    #[serde(default)]
    pub title: Option<String>,
    pub prompt: String,
    #[serde(default)]
    pub repo_path: Option<String>,
    #[serde(default)]
    pub base_branch: Option<String>,
    #[serde(default)]
    pub require_approval: bool,
    #[serde(default)]
    pub max_turns: Option<u32>,
    #[serde(default)]
    pub max_cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_token_budget: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orchestrator_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orchestrator_thinking_token_budget: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visibility: Option<JobVisibility>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<Uuid>,
    pub variants: Vec<ComparisonVariantSpec>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobComparison {
    pub id: Uuid,
    pub title: String,
    pub prompt: String,
    pub repo_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub winner_job_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_by: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_by_name: Option<String>,
    #[serde(default)]
    pub visibility: JobVisibility,
    pub created_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<Uuid>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComparisonVariantSummary {
    pub job: Job,
    pub variant_label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_secs: Option<i64>,
    pub files_changed: usize,
    pub added_lines: usize,
    pub removed_lines: usize,
    #[serde(default)]
    pub diff_files: Vec<String>,
    pub commands_total: usize,
    pub commands_failed: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_command_exit_code: Option<i32>,
    pub is_winner: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComparisonDetail {
    pub comparison: JobComparison,
    pub variants: Vec<ComparisonVariantSummary>,
    pub overall_status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PromoteWinnerRequest {
    pub winner_job_id: Uuid,
    #[serde(default)]
    pub cleanup_losers: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_kind_serde_matches_as_str() {
        for &kind in AgentKind::all() {
            let serialized = serde_json::to_string(&kind).unwrap();
            assert_eq!(serialized, format!("\"{}\"", kind.as_str()));
            let parsed: AgentKind = serde_json::from_str(&serialized).unwrap();
            assert_eq!(parsed, kind);
        }
    }
}
