use crate::job::{Job, JobStatus};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputStream {
    Stdout,
    Stderr,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoticeLevel {
    Info,
    Warn,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanEntryStatus {
    Pending,
    InProgress,
    Completed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlanEntry {
    pub content: String,
    pub status: PlanEntryStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub priority: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EventPayload {
    StatusChanged {
        from: Option<JobStatus>,
        to: JobStatus,
        #[serde(skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
    RawOutput {
        stream: OutputStream,
        text: String,
    },
    AgentMessage {
        role: String,
        text: String,
    },
    AgentMessageDelta {
        #[serde(skip_serializing_if = "Option::is_none")]
        message_id: Option<String>,
        role: String,
        delta: String,
    },
    Thinking {
        text: String,
    },
    PlanUpdated {
        entries: Vec<PlanEntry>,
    },
    ToolCallStarted {
        #[serde(skip_serializing_if = "Option::is_none")]
        call_id: Option<String>,
        tool: String,
        input: serde_json::Value,
        /// Present when the tool call originates from a read-only sub-agent delegated
        /// by `spawn_subagent`; carries the sub-agent's task label.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subagent: Option<String>,
    },
    ToolCallFinished {
        #[serde(skip_serializing_if = "Option::is_none")]
        call_id: Option<String>,
        tool: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        output: Option<String>,
        is_error: bool,
        /// Present when the tool call originates from a read-only sub-agent delegated
        /// by `spawn_subagent`; carries the sub-agent's task label.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subagent: Option<String>,
    },
    ApprovalRequested {
        request_id: String,
        tool: String,
        title: String,
        input: serde_json::Value,
    },
    ApprovalResolved {
        request_id: String,
        approved: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        note: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        actor_id: Option<Uuid>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        actor_name: Option<String>,
    },
    SteeringInjected {
        message: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        actor_id: Option<Uuid>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        actor_name: Option<String>,
    },
    UsageUpdated {
        turn: u32,
        input_tokens: u64,
        output_tokens: u64,
        total_tokens: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        estimated_cost_usd: Option<f64>,
    },
    SystemNotice {
        level: NoticeLevel,
        message: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobEvent {
    pub job_id: Uuid,
    pub seq: u64,
    pub ts: DateTime<Utc>,
    pub payload: EventPayload,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DashboardEvent {
    JobCreated { job: Job },
    JobUpdated { job: Job },
    JobDeleted { job_id: Uuid },
}
