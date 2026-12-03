use burl_core::{Job, JobStatus};
use chrono::Utc;
use serde::Serialize;
use serde_json::json;
use std::time::Duration;
use tracing::{info, warn};

#[derive(Debug, Clone, Default)]
pub struct NotificationConfig {
    pub webhook_url: Option<String>,
    pub webhook_secret: Option<String>,
    pub slack_webhook_url: Option<String>,
    pub public_url: Option<String>,
}

impl NotificationConfig {
    pub fn is_enabled(&self) -> bool {
        self.webhook_url.is_some() || self.slack_webhook_url.is_some()
    }
}

#[derive(Clone)]
pub struct Notifier {
    config: NotificationConfig,
    client: reqwest::Client,
}

#[derive(Serialize)]
struct WebhookEnvelope<'a> {
    event: &'a str,
    timestamp: String,
    job: &'a Job,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    url: Option<String>,
}

impl Notifier {
    pub fn new(config: NotificationConfig) -> Self {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self { config, client }
    }

    pub fn is_enabled(&self) -> bool {
        self.config.is_enabled()
    }

    fn job_link(&self, job: &Job) -> Option<String> {
        self.config.public_url.as_deref().map(|base| {
            let trimmed = base.trim_end_matches('/');
            format!("{trimmed}/?job={}", job.id)
        })
    }

    pub fn notify_terminal(&self, job: &Job) {
        if !self.is_enabled() {
            return;
        }
        let event_name = match job.status {
            JobStatus::Succeeded => "job.succeeded",
            JobStatus::Failed => "job.failed",
            JobStatus::Cancelled => "job.cancelled",
            _ => return,
        };
        let emoji = match job.status {
            JobStatus::Succeeded => ":white_check_mark:",
            JobStatus::Failed => ":x:",
            JobStatus::Cancelled => ":stop_sign:",
            _ => ":information_source:",
        };

        let mut summary = format!(
            "{emoji} *Burl job {status}*: *{title}* (`{agent}`)",
            status = job.status.as_str(),
            title = job.title,
            agent = job.agent.as_str(),
        );
        if let Some(branch) = &job.worktree_branch {
            summary.push_str(&format!("\n• Branch: `{branch}`"));
        }
        let total_tokens = job.input_tokens + job.output_tokens;
        if total_tokens > 0 {
            summary.push_str(&format!("\n• Tokens: `{total_tokens}`"));
            if let Some(cost) = job.estimated_cost_usd {
                summary.push_str(&format!(" (`${cost:.4}`)"));
            }
        }
        if let Some(err) = &job.error_message {
            summary.push_str(&format!("\n• Error: `{err}`"));
        }
        if let Some(link) = self.job_link(job) {
            summary.push_str(&format!("\n• <{link}|Open in Burl>"));
        }

        let job_clone = job.clone();
        let this = self.clone();
        tokio::spawn(async move {
            this.dispatch(event_name, &job_clone, None, summary).await;
        });
    }

    pub fn notify_approval_requested(&self, job: &Job, request_id: &str, tool: &str, title: &str) {
        if !self.is_enabled() {
            return;
        }
        let mut summary = format!(
            ":shield: *Burl approval required* for *{job_title}*\n• Action: {title} (`{tool}`)",
            job_title = job.title,
        );
        if let Some(link) = self.job_link(job) {
            summary.push_str(&format!("\n• <{link}|Review & Approve in Burl>"));
        }

        let detail = Some(json!({
            "request_id": request_id,
            "tool": tool,
            "title": title,
        }));
        let job_clone = job.clone();
        let this = self.clone();
        tokio::spawn(async move {
            this.dispatch("job.approval_requested", &job_clone, detail, summary)
                .await;
        });
    }

    pub async fn send_test_ping(&self) -> Result<Vec<String>, String> {
        if !self.is_enabled() {
            return Err(
                "No notification channels configured (set BURL_WEBHOOK_URL or BURL_SLACK_WEBHOOK_URL)"
                    .to_string(),
            );
        }

        let mut delivered = Vec::new();
        if let Some(url) = &self.config.webhook_url {
            let mut req = self.client.post(url).json(&json!({
                "event": "burl.test",
                "timestamp": Utc::now().to_rfc3339(),
                "message": "Burl webhook connectivity check succeeded",
            }));
            if let Some(secret) = &self.config.webhook_secret {
                req = req.header("X-Burl-Webhook-Secret", secret);
            }
            let resp = req
                .send()
                .await
                .map_err(|e| format!("webhook request failed: {e}"))?;
            if !resp.status().is_success() {
                return Err(format!("webhook returned HTTP {}", resp.status()));
            }
            delivered.push("webhook".to_string());
        }

        if let Some(slack_url) = &self.config.slack_webhook_url {
            let resp = self
                .client
                .post(slack_url)
                .json(&json!({
                    "text": ":bell: *Burl* notification test succeeded."
                }))
                .send()
                .await
                .map_err(|e| format!("slack webhook request failed: {e}"))?;
            if !resp.status().is_success() {
                return Err(format!("slack webhook returned HTTP {}", resp.status()));
            }
            delivered.push("slack".to_string());
        }

        Ok(delivered)
    }

    async fn dispatch(
        &self,
        event: &str,
        job: &Job,
        detail: Option<serde_json::Value>,
        slack_text: String,
    ) {
        if let Some(url) = &self.config.webhook_url {
            let payload = WebhookEnvelope {
                event,
                timestamp: Utc::now().to_rfc3339(),
                job,
                detail: detail.clone(),
                url: self.job_link(job),
            };
            let mut req = self.client.post(url).json(&payload);
            if let Some(secret) = &self.config.webhook_secret {
                req = req.header("X-Burl-Webhook-Secret", secret);
            }
            match req.send().await {
                Ok(resp) if resp.status().is_success() => {
                    info!(event, job_id = %job.id, "delivered webhook notification");
                }
                Ok(resp) => {
                    warn!(event, job_id = %job.id, status = %resp.status(), "webhook returned non-2xx");
                }
                Err(e) => {
                    warn!(event, job_id = %job.id, error = %e, "webhook delivery failed");
                }
            }
        }

        if let Some(slack_url) = &self.config.slack_webhook_url {
            let body = json!({ "text": slack_text });
            match self.client.post(slack_url).json(&body).send().await {
                Ok(resp) if resp.status().is_success() => {
                    info!(event, job_id = %job.id, "delivered Slack notification");
                }
                Ok(resp) => {
                    warn!(event, job_id = %job.id, status = %resp.status(), "Slack webhook returned non-2xx");
                }
                Err(e) => {
                    warn!(event, job_id = %job.id, error = %e, "Slack webhook delivery failed");
                }
            }
        }
    }
}
