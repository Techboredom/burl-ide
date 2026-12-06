use burl_core::{BurlError, PolicyEngine, Result};
use serde_json::Value;
use std::sync::Arc;
use tokio::sync::{mpsc, oneshot, watch};
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone)]
pub struct ApprovalDecision {
    pub approved: bool,
    pub note: Option<String>,
}

pub struct ApprovalRequest {
    pub request_id: String,
    pub tool: String,
    pub title: String,
    pub input: Value,
    pub reply_tx: oneshot::Sender<ApprovalDecision>,
}

pub struct AgentControl {
    pub cancel: CancellationToken,
    pub pause_rx: watch::Receiver<bool>,
    pub steer_rx: mpsc::Receiver<String>,
    pub approval_tx: mpsc::Sender<ApprovalRequest>,
    pub require_approval: bool,
    pub policy: Arc<PolicyEngine>,
}

impl AgentControl {
    /// Blocks while the job is paused, waking immediately on unpause or cancel.
    pub async fn wait_if_paused(&mut self) -> Result<()> {
        while *self.pause_rx.borrow() {
            tokio::select! {
                _ = self.cancel.cancelled() => {
                    return Err(BurlError::Agent("Job cancelled while paused".to_string()));
                }
                changed = self.pause_rx.changed() => {
                    if changed.is_err() {
                        break;
                    }
                }
            }
        }
        Ok(())
    }

    /// Drains any pending steering instructions injected by the user mid-run.
    pub fn drain_steering(&mut self) -> Vec<String> {
        let mut out = Vec::new();
        while let Ok(msg) = self.steer_rx.try_recv() {
            if !msg.trim().is_empty() {
                out.push(msg);
            }
        }
        out
    }

    /// Suspends execution until the user approves or denies a flagged tool action,
    /// or until the job is cancelled.
    pub async fn request_approval(
        &self,
        request_id: String,
        tool: String,
        title: String,
        input: Value,
    ) -> Result<ApprovalDecision> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.approval_tx
            .send(ApprovalRequest {
                request_id,
                tool,
                title,
                input,
                reply_tx,
            })
            .await
            .map_err(|_| BurlError::Agent("approval channel closed".to_string()))?;

        tokio::select! {
            _ = self.cancel.cancelled() => {
                Err(BurlError::Agent("Job cancelled while awaiting approval".to_string()))
            }
            res = reply_rx => {
                res.map_err(|_| BurlError::Agent("approval request cancelled".to_string()))
            }
        }
    }
}
