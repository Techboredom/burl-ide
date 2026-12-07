use crate::native::{NativeRoutingConfig, NativeRuntimeUpdate};
use burl_core::{Job, McpServerRuntimeConfig, PolicyRule};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;

/// Messages sent from the Burl control plane (`burl serve`) to a headless `burl worker`
/// over the authenticated WebSocket bridge `/api/v1/worker/jobs/{id}/bridge`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ServerToWorker {
    /// Initial job bootstrap payload sent immediately after the worker connects and sends `Ready`.
    Init {
        job: Box<Job>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        existing_checkpoint: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        followup_prompt: Option<String>,
        routing: Box<NativeRoutingConfig>,
        #[serde(default)]
        policy_rules: Vec<PolicyRule>,
        #[serde(default)]
        require_approval: bool,
        /// Non-secret workspace/pipeline/MCP runtime env vars to expose inside the worker process.
        #[serde(default)]
        extra_env: HashMap<String, String>,
        /// Enabled MCP servers for live JSON-RPC tool discovery & execution inside the worker.
        #[serde(default)]
        mcp_servers: Vec<McpServerRuntimeConfig>,
    },
    /// Pause execution between turns / before next tool call.
    Pause,
    /// Resume a paused worker.
    Unpause,
    /// Inject a live mid-run steering instruction from an operator.
    Steer { message: String },
    /// Resolve a pending HITL approval request initiated by the worker.
    ApprovalDecision {
        request_id: String,
        approved: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
    /// Gracefully cancel the running job (saving the latest checkpoint).
    Cancel,
    /// Keepalive ping.
    Ping,
}

/// Messages sent from a headless `burl worker` to the Burl control plane.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WorkerToServer {
    /// Sent immediately upon WebSocket connection to request `ServerToWorker::Init`.
    Ready {
        hostname: String,
        workspace_dir: String,
    },
    /// Streams structured job events, token deltas, turn checkpoints, and audit captures.
    Update { update: NativeRuntimeUpdate },
    /// Requests interactive HITL approval from the control plane for a flagged tool call.
    ApprovalRequest {
        request_id: String,
        tool: String,
        title: String,
        input: Value,
    },
    /// Terminal completion notification from the worker agent loop.
    Finished {
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    /// Keepalive pong.
    Pong,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::{AuditCommandCapture, AuditFileChangeCapture};
    use burl_core::{ApprovalOutcome, EventPayload, FileChangeKind, NoticeLevel};
    use chrono::Utc;

    #[test]
    fn round_trips_all_worker_update_variants() {
        let now = Utc::now();
        let samples = vec![
            WorkerToServer::Update {
                update: NativeRuntimeUpdate::Checkpoint("{\"turn\":1}".to_string()),
            },
            WorkerToServer::Update {
                update: NativeRuntimeUpdate::Event(EventPayload::SystemNotice {
                    level: NoticeLevel::Info,
                    message: "ok".to_string(),
                }),
            },
            WorkerToServer::Update {
                update: NativeRuntimeUpdate::AuditCommand(AuditCommandCapture {
                    turn: 1,
                    tool_call_id: "c1".into(),
                    tool_name: "run_command".into(),
                    command: "ls".into(),
                    working_dir: "/workspace".into(),
                    started_at: now,
                    finished_at: now,
                    duration_ms: 5,
                    exit_code: Some(0),
                    output_excerpt: Some("ok".into()),
                    approval_outcome: ApprovalOutcome::Auto,
                    policy_action: None,
                    policy_rule: None,
                }),
            },
            WorkerToServer::Update {
                update: NativeRuntimeUpdate::AuditFileChange(AuditFileChangeCapture {
                    turn: 1,
                    tool_call_id: "c2".into(),
                    source: "tool:apply_patch".into(),
                    change_kind: FileChangeKind::Modified,
                    path: "a.txt".into(),
                    before_sha256: Some("aa".into()),
                    after_sha256: Some("bb".into()),
                    added_lines: 1,
                    removed_lines: 1,
                    diff_patch: Some("-a\n+b".into()),
                    approval_outcome: ApprovalOutcome::Approved,
                    policy_action: None,
                    policy_rule: None,
                    created_at: now,
                }),
            },
        ];

        for msg in samples {
            let encoded = serde_json::to_string(&msg).expect("serialize WorkerToServer");
            let _decoded: WorkerToServer =
                serde_json::from_str(&encoded).expect("deserialize WorkerToServer");
        }
    }
}
