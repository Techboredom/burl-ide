use crate::event::OutputStream;
use crate::runner::ContainerExecResult;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunnerNodeStatus {
    Online,
    Draining,
    Offline,
}

impl RunnerNodeStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Online => "online",
            Self::Draining => "draining",
            Self::Offline => "offline",
        }
    }
}

/// Public representation of an enrolled remote compute node (`burl node`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunnerNode {
    pub id: Uuid,
    pub name: String,
    pub token_prefix: String,
    #[serde(default)]
    pub tags: Vec<String>,
    /// Reported executor mode (`"local"`, `"container"`, `"docker"`, `"podman"`).
    pub executor: String,
    pub max_concurrency: u32,
    pub draining: bool,
    pub status: RunnerNodeStatus,
    pub active_jobs: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hostname: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub container_cli: Option<String>,
    #[serde(default)]
    pub available_agents: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_heartbeat_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

/// Runtime capabilities and heartbeat telemetry reported by a connected `burl node`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RunnerNodeRuntimeUpdate {
    pub executor: String,
    pub os: Option<String>,
    pub arch: Option<String>,
    pub hostname: Option<String>,
    pub version: Option<String>,
    pub container_cli: Option<String>,
    pub available_agents: Vec<String>,
    pub tags: Option<Vec<String>>,
    pub max_concurrency: Option<u32>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CreateRunnerNodeRequest {
    pub name: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default = "default_node_concurrency")]
    pub max_concurrency: u32,
}

fn default_node_concurrency() -> u32 {
    4
}

#[derive(Debug, Clone, Deserialize)]
pub struct UpdateRunnerNodeRequest {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub tags: Option<Vec<String>>,
    #[serde(default)]
    pub max_concurrency: Option<u32>,
    #[serde(default)]
    pub draining: Option<bool>,
}

/// Normalizes runner tags: trims whitespace, lowercases, strips invalid characters, deduplicates.
pub fn normalize_runner_tags(raw: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for item in raw {
        for part in item.split(',') {
            let cleaned = part.trim().to_ascii_lowercase();
            if cleaned.is_empty() || cleaned.len() > 64 {
                continue;
            }
            if !cleaned
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':' | '/'))
            {
                continue;
            }
            if !out.contains(&cleaned) {
                out.push(cleaned);
            }
        }
    }
    out
}

/// Checks whether a node with `node_name` and `node_tags` satisfies every tag in `required_tags`.
/// Automatically supports pinning to a specific node via `node:<node_name>` (case-insensitive).
pub fn node_matches_required_tags(
    node_name: &str,
    node_tags: &[String],
    required_tags: &[String],
) -> bool {
    if required_tags.is_empty() {
        return true;
    }
    let name_tag = format!("node:{}", node_name.trim().to_ascii_lowercase());
    required_tags.iter().all(|req| {
        let target = req.trim().to_ascii_lowercase();
        if target.is_empty() {
            return true;
        }
        if target == name_tag {
            return true;
        }
        node_tags
            .iter()
            .any(|nt| nt.trim().eq_ignore_ascii_case(&target))
    })
}

/// Messages sent from a remote `burl node` daemon to the Burl control plane over WebSocket.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum NodeToServer {
    Hello {
        hostname: String,
        os: String,
        arch: String,
        version: String,
        executor: String,
        #[serde(default)]
        container_cli: Option<String>,
        #[serde(default)]
        available_agents: Vec<String>,
        #[serde(default)]
        tags: Vec<String>,
        #[serde(default)]
        max_concurrency: Option<u32>,
        #[serde(default)]
        active_job_ids: Vec<Uuid>,
    },
    Heartbeat {
        #[serde(default)]
        active_job_ids: Vec<Uuid>,
    },
    Pong,
    ProvisionResult {
        req_id: Uuid,
        ok: bool,
        #[serde(default)]
        workspace_path: Option<String>,
        #[serde(default)]
        branch: Option<String>,
        #[serde(default)]
        is_worktree: bool,
        #[serde(default)]
        note: Option<String>,
        #[serde(default)]
        error: Option<String>,
    },
    JobOutput {
        job_id: Uuid,
        stream: OutputStream,
        line: String,
    },
    JobExited {
        job_id: Uuid,
        #[serde(default)]
        exit_code: Option<i32>,
        #[serde(default)]
        error: Option<String>,
    },
    ExecResult {
        req_id: Uuid,
        ok: bool,
        #[serde(default)]
        stdout_b64: String,
        #[serde(default)]
        stderr_b64: String,
        #[serde(default)]
        exit_code: i32,
        #[serde(default)]
        error: Option<String>,
    },
    ContainerExecResult {
        req_id: Uuid,
        ok: bool,
        #[serde(default)]
        result: Option<ContainerExecResult>,
        #[serde(default)]
        error: Option<String>,
    },
    SyncBundleResult {
        req_id: Uuid,
        ok: bool,
        #[serde(default)]
        error: Option<String>,
    },
    PtyData {
        session_id: Uuid,
        data_b64: String,
    },
    PtyClosed {
        session_id: Uuid,
        #[serde(default)]
        error: Option<String>,
    },
}

/// Messages sent from the Burl control plane to a remote `burl node` daemon over WebSocket.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerToNode {
    Welcome {
        node_id: Uuid,
        node_name: String,
        effective_tags: Vec<String>,
        max_concurrency: u32,
    },
    Ping,
    ProvisionJob {
        req_id: Uuid,
        job_id: Uuid,
        /// Remote Git URL (when cloning from a remote forge) or empty if using `bundle_download_url`.
        #[serde(default)]
        repo_url: Option<String>,
        /// Original repo path display hint (or local path on node if no URL/bundle).
        repo_path: String,
        #[serde(default)]
        base_branch: Option<String>,
        /// Optional authenticated bundle download URL on the control plane for managed/local projects.
        #[serde(default)]
        bundle_download_url: Option<String>,
        /// Ephemeral job-scoped bearer token for downloading/uploading git bundles.
        #[serde(default)]
        bundle_token: Option<String>,
    },
    StartJob {
        job_id: Uuid,
        workspace_path: String,
        program: String,
        args: Vec<String>,
        env: HashMap<String, String>,
        cwd: String,
    },
    CancelJob {
        job_id: Uuid,
    },
    CleanupJob {
        job_id: Uuid,
        workspace_path: String,
        #[serde(default)]
        branch: Option<String>,
        #[serde(default)]
        is_worktree: bool,
    },
    SyncBundle {
        req_id: Uuid,
        job_id: Uuid,
        workspace_path: String,
        #[serde(default)]
        branch: Option<String>,
        upload_bundle_url: String,
        bundle_token: String,
    },
    ExecCommand {
        req_id: Uuid,
        job_id: Uuid,
        cmd: Vec<String>,
        #[serde(default)]
        stdin_b64: Option<String>,
    },
    RunEphemeralContainer {
        req_id: Uuid,
        job_id: Uuid,
        exec_id: Uuid,
        image: String,
        command: String,
        #[serde(default)]
        workdir: Option<String>,
        #[serde(default)]
        env: HashMap<String, String>,
        timeout_secs: u64,
        #[serde(default)]
        cpu_limit: Option<String>,
        #[serde(default)]
        memory_limit: Option<String>,
    },
    PtyOpen {
        session_id: Uuid,
        job_id: Uuid,
        cols: u16,
        rows: u16,
    },
    PtyInput {
        session_id: Uuid,
        data_b64: String,
    },
    PtyResize {
        session_id: Uuid,
        cols: u16,
        rows: u16,
    },
    PtyClose {
        session_id: Uuid,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_and_matches_runner_tags_including_node_pin() {
        let tags = normalize_runner_tags(&[
            "Linux, AMD64".into(),
            "gpu".into(),
            "GPU".into(),
            "bad tag!".into(),
            "node:gpu-01".into(),
        ]);
        assert_eq!(tags, vec!["linux", "amd64", "gpu", "node:gpu-01"]);

        let node_tags = vec!["linux".into(), "amd64".into(), "gpu".into()];
        assert!(node_matches_required_tags("gpu-box-01", &node_tags, &[]));
        assert!(node_matches_required_tags(
            "gpu-box-01",
            &node_tags,
            &["linux".into(), "gpu".into()]
        ));
        assert!(node_matches_required_tags(
            "gpu-box-01",
            &node_tags,
            &["node:GPU-BOX-01".into()]
        ));
        assert!(!node_matches_required_tags(
            "gpu-box-01",
            &node_tags,
            &["linux".into(), "arm64".into()]
        ));
        assert!(!node_matches_required_tags(
            "gpu-box-01",
            &node_tags,
            &["node:other-box".into()]
        ));
    }
}
