use crate::redact::SecretRedactor;
use crate::webpush::{PushEventKind, WebPushNotificationPayload, WebPushService};
use burl_core::{Job, JobStatus};
use chrono::Utc;
use serde::Serialize;
use serde_json::json;
use std::sync::Arc;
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
    redactor: Arc<SecretRedactor>,
    client: reqwest::Client,
    webpush: Option<Arc<WebPushService>>,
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
    pub fn new(config: NotificationConfig, redactor: Arc<SecretRedactor>) -> Self {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            config,
            redactor,
            client,
            webpush: None,
        }
    }

    pub fn with_webpush(mut self, webpush: Arc<WebPushService>) -> Self {
        self.webpush = Some(webpush);
        self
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

    fn redact_job(&self, job: &Job) -> Job {
        let mut clean = job.clone();
        clean.title = self.redactor.redact_str(&clean.title);
        clean.prompt = self.redactor.redact_str(&clean.prompt);
        clean.repo_path = self.redactor.redact_str(&clean.repo_path);
        clean.command_override = clean.command_override.map(|c| self.redactor.redact_str(&c));
        clean.error_message = clean.error_message.map(|e| self.redactor.redact_str(&e));
        clean
    }

    pub fn notify_terminal(&self, job: &Job) {
        let has_webhooks = self.is_enabled();
        let has_push = self.webpush.is_some();
        if !has_webhooks && !has_push {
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

        let safe_job = self.redact_job(job);

        let mut summary = format!(
            "{emoji} *Burl job {status}*: *{title}* (`{agent}`)",
            status = safe_job.status.as_str(),
            title = safe_job.title,
            agent = safe_job.agent.as_str(),
        );
        if let Some(branch) = &safe_job.worktree_branch {
            summary.push_str(&format!("\n• Branch: `{branch}`"));
        }
        let total_tokens = safe_job.input_tokens + safe_job.output_tokens;
        if total_tokens > 0 {
            summary.push_str(&format!("\n• Tokens: `{total_tokens}`"));
            if let Some(cost) = safe_job.estimated_cost_usd {
                summary.push_str(&format!(" (`${cost:.4}`)"));
            }
        }
        if let Some(err) = &safe_job.error_message {
            summary.push_str(&format!("\n• Error: `{err}`"));
        }
        if let Some(link) = self.job_link(&safe_job) {
            summary.push_str(&format!("\n• <{link}|Open in Burl>"));
        }

        let this = self.clone();
        tokio::spawn(async move {
            if has_webhooks {
                this.dispatch(event_name, &safe_job, None, summary).await;
            }
            if let Some(wp) = &this.webpush {
                let (push_kind, title_prefix) = match safe_job.status {
                    JobStatus::Succeeded => (PushEventKind::Completed, "Job Succeeded"),
                    JobStatus::Failed => (PushEventKind::Failed, "Job Failed"),
                    _ => (PushEventKind::Completed, "Job Cancelled"),
                };
                let mut body = format!("{} ({})", safe_job.title, safe_job.agent.as_str());
                if let Some(err) = &safe_job.error_message {
                    body.push_str(&format!(" — {}", err.chars().take(120).collect::<String>()));
                } else if let Some(cost) = safe_job.estimated_cost_usd {
                    body.push_str(&format!(" · ${cost:.4}"));
                }
                let payload = WebPushNotificationPayload {
                    event: event_name.to_string(),
                    title: format!("Burl · {title_prefix}"),
                    body,
                    tag: format!("burl-job-{}", safe_job.id),
                    url: format!("/?job={}", safe_job.id),
                    job_id: Some(safe_job.id),
                    request_id: None,
                    require_interaction: matches!(safe_job.status, JobStatus::Failed),
                };
                wp.dispatch_for_job(&safe_job, push_kind, payload).await;
            }
        });
    }

    pub fn notify_approval_requested(&self, job: &Job, request_id: &str, tool: &str, title: &str) {
        let has_webhooks = self.is_enabled();
        let has_push = self.webpush.is_some();
        if !has_webhooks && !has_push {
            return;
        }
        let safe_job = self.redact_job(job);
        let safe_title = self.redactor.redact_str(title);
        let req_id_owned = request_id.to_string();
        let tool_owned = tool.to_string();

        let mut summary = format!(
            ":shield: *Burl approval required* for *{job_title}*\n• Action: {safe_title} (`{tool}`)",
            job_title = safe_job.title,
        );
        if let Some(link) = self.job_link(&safe_job) {
            summary.push_str(&format!("\n• <{link}|Review & Approve in Burl>"));
        }

        let detail = Some(self.redactor.redact_json(json!({
            "request_id": request_id,
            "tool": tool,
            "title": safe_title,
        })));
        let this = self.clone();
        tokio::spawn(async move {
            if has_webhooks {
                this.dispatch("job.approval_requested", &safe_job, detail, summary)
                    .await;
            }
            if let Some(wp) = &this.webpush {
                let payload = WebPushNotificationPayload {
                    event: "job.approval_requested".to_string(),
                    title: format!("Approval Needed · {}", safe_job.title),
                    body: format!("{safe_title} ({tool_owned}) — tap to approve or deny"),
                    tag: format!("burl-approval-{}-{}", safe_job.id, req_id_owned),
                    url: format!("/?job={}&approval={}", safe_job.id, req_id_owned),
                    job_id: Some(safe_job.id),
                    request_id: Some(req_id_owned),
                    require_interaction: true,
                };
                wp.dispatch_for_job(&safe_job, PushEventKind::Approval, payload)
                    .await;
            }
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
            let safe_slack = self.redactor.redact_str(&slack_text);
            let body = json!({ "text": safe_slack });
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
