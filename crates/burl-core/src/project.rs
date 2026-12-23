use crate::job::{AgentKind, JobVisibility};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectSourceKind {
    #[default]
    Upload,
    GitClone,
    LocalPath,
}

impl ProjectSourceKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Upload => "upload",
            Self::GitClone => "git_clone",
            Self::LocalPath => "local_path",
        }
    }
}

impl fmt::Display for ProjectSourceKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ProjectSourceKind {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "upload" | "empty" | "" => Ok(Self::Upload),
            "git_clone" | "git" | "clone" => Ok(Self::GitClone),
            "local_path" | "local" => Ok(Self::LocalPath),
            other => Err(format!("unknown project source kind '{other}'")),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Project {
    pub id: Uuid,
    pub slug: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub source_kind: ProjectSourceKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_branch: Option<String>,
    pub workspace_path: String,
    #[serde(default)]
    pub visibility: JobVisibility,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_by: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_by_name: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProjectTaskCounts {
    pub todo: usize,
    pub in_progress: usize,
    pub blocked: usize,
    pub done: usize,
    pub total: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProjectJobCounts {
    pub active: usize,
    pub succeeded: usize,
    pub failed: usize,
    pub total: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProjectStats {
    pub tasks: ProjectTaskCounts,
    pub jobs: ProjectJobCounts,
    pub pipeline_count: usize,
    pub comparison_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectSummary {
    #[serde(flatten)]
    pub project: Project,
    pub stats: ProjectStats,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectTaskStatus {
    #[default]
    Todo,
    InProgress,
    Blocked,
    Done,
}

impl ProjectTaskStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Todo => "todo",
            Self::InProgress => "in_progress",
            Self::Blocked => "blocked",
            Self::Done => "done",
        }
    }
}

impl fmt::Display for ProjectTaskStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ProjectTaskStatus {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "todo" | "open" | "" => Ok(Self::Todo),
            "in_progress" | "in-progress" | "active" => Ok(Self::InProgress),
            "blocked" => Ok(Self::Blocked),
            "done" | "completed" | "closed" => Ok(Self::Done),
            other => Err(format!("unknown task status '{other}'")),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectTaskPriority {
    Low,
    #[default]
    Medium,
    High,
    Urgent,
}

impl ProjectTaskPriority {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Urgent => "urgent",
        }
    }
}

impl fmt::Display for ProjectTaskPriority {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ProjectTaskPriority {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "low" => Ok(Self::Low),
            "medium" | "normal" | "" => Ok(Self::Medium),
            "high" => Ok(Self::High),
            "urgent" | "critical" => Ok(Self::Urgent),
            other => Err(format!("unknown task priority '{other}'")),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectTask {
    pub id: Uuid,
    pub project_id: Uuid,
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub status: ProjectTaskStatus,
    #[serde(default)]
    pub priority: ProjectTaskPriority,
    #[serde(default)]
    pub labels: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_agent: Option<AgentKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_job_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_by: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_by_name: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UploadedProjectFile {
    pub path: String,
    pub content_base64: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateProjectRequest {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub source_kind: ProjectSourceKind,
    #[serde(default)]
    pub repo_url: Option<String>,
    #[serde(default)]
    pub credential_id: Option<String>,
    #[serde(default)]
    pub local_path: Option<String>,
    #[serde(default)]
    pub default_branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visibility: Option<JobVisibility>,
    #[serde(default)]
    pub files: Vec<UploadedProjectFile>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateProjectRequest {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub default_branch: Option<String>,
    #[serde(default)]
    pub visibility: Option<JobVisibility>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UploadProjectFilesRequest {
    pub files: Vec<UploadedProjectFile>,
    #[serde(default = "default_true")]
    pub auto_commit: bool,
    #[serde(default)]
    pub commit_message: Option<String>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UploadProjectFilesResponse {
    pub uploaded_count: usize,
    pub total_bytes: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit_sha: Option<String>,
    pub files: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateProjectTaskRequest {
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub status: ProjectTaskStatus,
    #[serde(default)]
    pub priority: ProjectTaskPriority,
    #[serde(default)]
    pub labels: Vec<String>,
    #[serde(default)]
    pub default_agent: Option<AgentKind>,
    #[serde(default)]
    pub default_model: Option<String>,
    #[serde(default)]
    pub base_branch: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateProjectTaskRequest {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub status: Option<ProjectTaskStatus>,
    #[serde(default)]
    pub priority: Option<ProjectTaskPriority>,
    #[serde(default)]
    pub labels: Option<Vec<String>>,
    #[serde(default)]
    pub default_agent: Option<Option<AgentKind>>,
    #[serde(default)]
    pub default_model: Option<Option<String>>,
    #[serde(default)]
    pub base_branch: Option<Option<String>>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LaunchTaskJobRequest {
    #[serde(default)]
    pub agent: Option<AgentKind>,
    #[serde(default)]
    pub runtime_plugin_id: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub prompt: Option<String>,
    #[serde(default)]
    pub base_branch: Option<String>,
    #[serde(default)]
    pub command_override: Option<String>,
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
    #[serde(default)]
    pub visibility: Option<JobVisibility>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ApplyJobToProjectRequest {
    #[serde(default)]
    pub target_branch: Option<String>,
    #[serde(default)]
    pub commit_message: Option<String>,
    #[serde(default)]
    pub squash: bool,
    #[serde(default = "default_true")]
    pub commit_uncommitted: bool,
    #[serde(default)]
    pub mark_task_done: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApplyJobToProjectResponse {
    pub ok: bool,
    pub target_branch: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit_sha: Option<String>,
    pub summary: String,
    pub task_marked_done: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_enum_roundtrips() {
        for k in [
            ProjectSourceKind::Upload,
            ProjectSourceKind::GitClone,
            ProjectSourceKind::LocalPath,
        ] {
            assert_eq!(ProjectSourceKind::from_str(k.as_str()).unwrap(), k);
        }
        for s in [
            ProjectTaskStatus::Todo,
            ProjectTaskStatus::InProgress,
            ProjectTaskStatus::Blocked,
            ProjectTaskStatus::Done,
        ] {
            assert_eq!(ProjectTaskStatus::from_str(s.as_str()).unwrap(), s);
        }
        for p in [
            ProjectTaskPriority::Low,
            ProjectTaskPriority::Medium,
            ProjectTaskPriority::High,
            ProjectTaskPriority::Urgent,
        ] {
            assert_eq!(ProjectTaskPriority::from_str(p.as_str()).unwrap(), p);
        }
    }
}
