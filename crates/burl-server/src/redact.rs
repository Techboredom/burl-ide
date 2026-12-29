use burl_core::EventPayload;
use regex::Regex;
use serde_json::Value;
use std::sync::{OnceLock, RwLock};

struct RedactRule {
    regex: Regex,
    replacement: &'static str,
}

static REDACT_RULES: OnceLock<Vec<RedactRule>> = OnceLock::new();

fn redact_rules() -> &'static [RedactRule] {
    REDACT_RULES.get_or_init(|| {
        vec![
            RedactRule {
                regex: Regex::new(
                    r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----[\s\S]*?-----END [A-Z0-9 ]*PRIVATE KEY-----",
                )
                .unwrap(),
                replacement: "[REDACTED:PRIVATE_KEY]",
            },
            // Fallback for truncated PEM private-key blocks where the END footer was cut off.
            RedactRule {
                regex: Regex::new(r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----[\s\S]*").unwrap(),
                replacement: "[REDACTED:PRIVATE_KEY]",
            },
            RedactRule {
                regex: Regex::new(r"sk-ant-[A-Za-z0-9_-]{16,}").unwrap(),
                replacement: "[REDACTED:ANTHROPIC_KEY]",
            },
            RedactRule {
                regex: Regex::new(r"ya29\.[A-Za-z0-9._-]{20,}").unwrap(),
                replacement: "[REDACTED:GOOGLE_OAUTH_TOKEN]",
            },
            RedactRule {
                regex: Regex::new(r"sk-(?:proj-|svcacct-)?[A-Za-z0-9_-]{20,}").unwrap(),
                replacement: "[REDACTED:OPENAI_KEY]",
            },
            RedactRule {
                regex: Regex::new(r"burl_pat_[A-Za-z0-9_-]{16,}").unwrap(),
                replacement: "[REDACTED:BURL_PAT]",
            },
            RedactRule {
                regex: Regex::new(r"burl_(?:exec|spawn|bndl|slurm)_[A-Za-z0-9_-]{16,}").unwrap(),
                replacement: "[REDACTED:BURL_JOB_TOKEN]",
            },
            RedactRule {
                regex: Regex::new(r"burl_fwh_[A-Za-z0-9_-]{16,}").unwrap(),
                replacement: "[REDACTED:BURL_WEBHOOK_SECRET]",
            },
            RedactRule {
                regex: Regex::new(r"(?:ghp|gho|ghu|ghs|ghr)_[A-Za-z0-9]{20,}").unwrap(),
                replacement: "[REDACTED:GITHUB_TOKEN]",
            },
            RedactRule {
                regex: Regex::new(r"github_pat_[A-Za-z0-9_]{20,}").unwrap(),
                replacement: "[REDACTED:GITHUB_TOKEN]",
            },
            RedactRule {
                regex: Regex::new(r"glpat-[A-Za-z0-9_-]{16,}").unwrap(),
                replacement: "[REDACTED:GITLAB_TOKEN]",
            },
            RedactRule {
                regex: Regex::new(r"xox[baprs]-[A-Za-z0-9-]{10,}").unwrap(),
                replacement: "[REDACTED:SLACK_TOKEN]",
            },
            RedactRule {
                regex: Regex::new(r"https://hooks\.slack\.com/services/[A-Za-z0-9/_-]+").unwrap(),
                replacement: "[REDACTED:SLACK_WEBHOOK]",
            },
            RedactRule {
                regex: Regex::new(r"\bAKIA[0-9A-Z]{16}\b").unwrap(),
                replacement: "[REDACTED:AWS_KEY]",
            },
            RedactRule {
                regex: Regex::new(
                    r"(?i)(Authorization:\s*(?:Bearer|Basic|Token|Vapid)\s+)[^\s\x22']+",
                )
                .unwrap(),
                replacement: "${1}[REDACTED]",
            },
            RedactRule {
                regex: Regex::new(
                    r"(?i)((?:PRIVATE-TOKEN|Api-Key|X-Api-Key|X-Bf-Vk|X-Goog-Api-Key|X-Litellm-Api-Key|X-Burl-Webhook-Secret|X-Gitlab-Token):\s*)[^\s\x22']+",
                )
                .unwrap(),
                replacement: "${1}[REDACTED]",
            },
            RedactRule {
                regex: Regex::new(r"(?i)(Cookie:\s*)[^\r\n]+").unwrap(),
                replacement: "${1}[REDACTED]",
            },
            RedactRule {
                regex: Regex::new(
                    r"(postgres(?:ql)?|https?|ssh|rediss?|mongodb(?:\+srv)?|mysql|amqps?)://([^:/@\s]+):([^@\s]+)@",
                )
                .unwrap(),
                replacement: "${1}://${2}:[REDACTED]@",
            },
            RedactRule {
                regex: Regex::new(
                    r"(?i)\b([A-Z0-9_]*(?:API_KEY|SECRET_KEY|ACCESS_TOKEN|AUTH_TOKEN|WEBHOOK_SECRET|PASSWORD)\s*=\s*)([^\s\x22';]{8,})",
                )
                .unwrap(),
                replacement: "${1}[REDACTED]",
            },
        ]
    })
}

/// Redacts well-known secret formats (API keys, cloud/git/Slack/Burl tokens, Bearer/Cookie headers,
/// URL passwords, PEM private keys) as well as exact server runtime secrets before
/// events are stored in SQLite/Postgres or broadcast over WebSockets.
pub struct SecretRedactor {
    exact_secrets: RwLock<Vec<String>>,
}

impl SecretRedactor {
    pub fn new(extra_secrets: impl IntoIterator<Item = String>) -> Self {
        let mut exact_secrets: Vec<String> = extra_secrets
            .into_iter()
            .map(|s| s.trim().to_string())
            .filter(|s| s.len() >= 8)
            .collect();

        // Automatically capture sensitive process environment variables
        for env_key in burl_core::CONTROL_PLANE_SECRET_ENVS.iter().copied().chain([
            "ANTHROPIC_API_KEY",
            "OPENAI_API_KEY",
            "BIFROST_API_KEY",
            "BIFROST_VIRTUAL_KEY",
            "LITELLM_API_KEY",
            "LITELLM_MASTER_KEY",
            "AWS_BEARER_TOKEN_BEDROCK",
            "AWS_SECRET_ACCESS_KEY",
            "AWS_SESSION_TOKEN",
            "AZURE_AI_FOUNDRY_API_KEY",
            "AZURE_OPENAI_API_KEY",
            "VERTEX_AI_API_KEY",
            "GOOGLE_OAUTH_ACCESS_TOKEN",
            "BURL_LLM_API_KEY",
            "GITHUB_TOKEN",
            "GH_TOKEN",
            "GITLAB_TOKEN",
        ]) {
            if let Ok(val) = std::env::var(env_key) {
                let trimmed = val.trim();
                if trimmed.len() >= 8 {
                    exact_secrets.push(trimmed.to_string());
                }
            }
        }

        // Longest secrets first so substrings don't partially redact longer tokens
        exact_secrets.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
        exact_secrets.dedup();

        // Ensure regex rules are compiled once
        let _ = redact_rules();

        Self {
            exact_secrets: RwLock::new(exact_secrets),
        }
    }

    /// Dynamically registers an additional exact secret (e.g., from Settings UI) for redaction.
    pub fn register_secret(&self, secret: &str) {
        let trimmed = secret.trim();
        if trimmed.len() < 8 {
            return;
        }
        if let Ok(mut guard) = self.exact_secrets.write() {
            if !guard.iter().any(|s| s == trimmed) {
                guard.push(trimmed.to_string());
                guard.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
            }
        }
    }

    /// Removes an ephemeral secret (such as a completed job's worker bridge token)
    /// so the exact-secret list does not grow unboundedly across runs.
    pub fn unregister_secret(&self, secret: &str) {
        let trimmed = secret.trim();
        if trimmed.is_empty() {
            return;
        }
        if let Ok(mut guard) = self.exact_secrets.write() {
            guard.retain(|s| s != trimmed);
        }
    }

    pub fn redact_str(&self, input: &str) -> String {
        if input.is_empty() {
            return String::new();
        }

        let mut out = input.to_string();
        if let Ok(secrets) = self.exact_secrets.read() {
            for secret in secrets.iter() {
                if out.contains(secret.as_str()) {
                    out = out.replace(secret.as_str(), "[REDACTED:SECRET]");
                }
            }
        }

        for rule in redact_rules() {
            if rule.regex.is_match(&out) {
                out = rule.regex.replace_all(&out, rule.replacement).into_owned();
            }
        }
        out
    }

    pub fn redact_json(&self, val: Value) -> Value {
        match val {
            Value::String(s) => Value::String(self.redact_str(&s)),
            Value::Array(items) => {
                Value::Array(items.into_iter().map(|v| self.redact_json(v)).collect())
            }
            Value::Object(map) => Value::Object(
                map.into_iter()
                    .map(|(k, v)| (k, self.redact_json(v)))
                    .collect(),
            ),
            other => other,
        }
    }

    pub fn redact_payload(&self, payload: EventPayload) -> EventPayload {
        match payload {
            EventPayload::StatusChanged { from, to, message } => EventPayload::StatusChanged {
                from,
                to,
                message: message.map(|m| self.redact_str(&m)),
            },
            EventPayload::RawOutput { stream, text } => EventPayload::RawOutput {
                stream,
                text: self.redact_str(&text),
            },
            EventPayload::AgentMessage { role, text } => EventPayload::AgentMessage {
                role,
                text: self.redact_str(&text),
            },
            EventPayload::AgentMessageDelta {
                message_id,
                role,
                delta,
            } => EventPayload::AgentMessageDelta {
                message_id,
                role,
                delta: self.redact_str(&delta),
            },
            EventPayload::Thinking { text } => EventPayload::Thinking {
                text: self.redact_str(&text),
            },
            EventPayload::PlanUpdated { entries } => EventPayload::PlanUpdated {
                entries: entries
                    .into_iter()
                    .map(|mut e| {
                        e.content = self.redact_str(&e.content);
                        e
                    })
                    .collect(),
            },
            EventPayload::ToolCallStarted {
                call_id,
                tool,
                input,
                subagent,
            } => EventPayload::ToolCallStarted {
                call_id,
                tool,
                input: self.redact_json(input),
                subagent: subagent.map(|s| self.redact_str(&s)),
            },
            EventPayload::ToolCallFinished {
                call_id,
                tool,
                output,
                is_error,
                subagent,
            } => EventPayload::ToolCallFinished {
                call_id,
                tool,
                output: output.map(|o| self.redact_str(&o)),
                is_error,
                subagent: subagent.map(|s| self.redact_str(&s)),
            },
            EventPayload::ApprovalRequested {
                request_id,
                tool,
                title,
                input,
            } => EventPayload::ApprovalRequested {
                request_id,
                tool,
                title: self.redact_str(&title),
                input: self.redact_json(input),
            },
            EventPayload::ApprovalResolved {
                request_id,
                approved,
                note,
                actor_id,
                actor_name,
            } => EventPayload::ApprovalResolved {
                request_id,
                approved,
                note: note.map(|n| self.redact_str(&n)),
                actor_id,
                actor_name,
            },
            EventPayload::SteeringInjected {
                message,
                actor_id,
                actor_name,
            } => EventPayload::SteeringInjected {
                message: self.redact_str(&message),
                actor_id,
                actor_name,
            },
            EventPayload::UsageUpdated { .. } => payload,
            EventPayload::SystemNotice { level, message } => EventPayload::SystemNotice {
                level,
                message: self.redact_str(&message),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use burl_core::OutputStream;
    use serde_json::json;

    #[test]
    fn redacts_provider_keys_tokens_and_urls() {
        let r = SecretRedactor::new(["my-custom-runtime-token-999".to_string()]);

        let sample = concat!(
            "ANTHROPIC=sk-ant-api03-abcdefghijklmnopqrstuvwx ",
            "OPENAI=sk-proj-1234567890abcdefghijklmno ",
            "GH=ghp_1234567890abcdefghijklmnop ",
            "PAT=burl_pat_1234567890abcdefghij ",
            "FWH=burl_fwh_1234567890abcdefghij ",
            "AWS=AKIAIOSFODNN7EXAMPLE ",
            "PG=postgres://burl:superpass@db.internal:5432/burl ",
            "REDIS=rediss://default:redispw@cache.internal:6379 ",
            "HDR=Authorization: Bearer eyJhbGciOiJIUzI1NiJ9.abc ",
            "API=x-api-key: topsecretapikey123 ",
            "EXACT=my-custom-runtime-token-999"
        );
        let redacted = r.redact_str(sample);

        assert!(redacted.contains("[REDACTED:ANTHROPIC_KEY]"), "{redacted}");
        assert!(redacted.contains("[REDACTED:OPENAI_KEY]"), "{redacted}");
        assert!(redacted.contains("[REDACTED:GITHUB_TOKEN]"), "{redacted}");
        assert!(redacted.contains("[REDACTED:BURL_PAT]"), "{redacted}");
        assert!(
            redacted.contains("[REDACTED:BURL_WEBHOOK_SECRET]"),
            "{redacted}"
        );
        assert!(redacted.contains("[REDACTED:AWS_KEY]"), "{redacted}");
        assert!(
            redacted.contains("postgres://burl:[REDACTED]@db.internal:5432/burl"),
            "{redacted}"
        );
        assert!(
            redacted.contains("rediss://default:[REDACTED]@cache.internal:6379"),
            "{redacted}"
        );
        assert!(
            redacted.contains("Authorization: Bearer [REDACTED]"),
            "{redacted}"
        );
        assert!(redacted.contains("x-api-key: [REDACTED]"), "{redacted}");
        assert!(redacted.contains("[REDACTED:SECRET]"), "{redacted}");
        assert!(!redacted.contains("superpass"));
        assert!(!redacted.contains("redispw"));
        assert!(!redacted.contains("topsecretapikey123"));
        assert!(!redacted.contains("my-custom-runtime-token-999"));

        // Unregistering an ephemeral secret stops redacting it
        r.unregister_secret("my-custom-runtime-token-999");
        assert_eq!(
            r.redact_str("EXACT=my-custom-runtime-token-999"),
            "EXACT=my-custom-runtime-token-999"
        );
    }

    #[test]
    fn redacts_nested_json_tool_inputs_without_mangling_normal_text() {
        let r = SecretRedactor::new(Vec::<String>::new());
        let ev = EventPayload::ToolCallStarted {
            call_id: Some("c1".to_string()),
            tool: "run_command".to_string(),
            input: json!({
                "command": "curl -H 'Authorization: Bearer topsecret12345' https://api.example.com",
                "note": "normal text stays intact"
            }),
            subagent: None,
        };

        let out = r.redact_payload(ev);
        match out {
            EventPayload::ToolCallStarted { input, .. } => {
                let cmd = input["command"].as_str().unwrap();
                assert!(!cmd.contains("topsecret12345"));
                assert!(cmd.contains("Authorization: Bearer [REDACTED]"));
                assert_eq!(input["note"].as_str().unwrap(), "normal text stays intact");
            }
            _ => panic!("unexpected variant"),
        }

        let plain = r.redact_payload(EventPayload::RawOutput {
            stream: OutputStream::Stdout,
            text: "cargo test --workspace passed 10 tests".to_string(),
        });
        match plain {
            EventPayload::RawOutput { text, .. } => {
                assert_eq!(text, "cargo test --workspace passed 10 tests");
            }
            _ => panic!("unexpected variant"),
        }
    }

    #[test]
    fn redacts_truncated_pem_private_key_without_end_footer() {
        let r = SecretRedactor::new(Vec::<String>::new());
        let truncated = "header\n-----BEGIN RSA PRIVATE KEY-----\nMIIEpAIBAAKCAQEAtokenpartwithoutend";
        let redacted = r.redact_str(truncated);
        assert!(!redacted.contains("MIIEpAIBAAKCAQEAtokenpartwithoutend"));
        assert!(redacted.contains("[REDACTED:PRIVATE_KEY]"));
    }

    #[test]
    fn redacts_bifrost_virtual_key_header() {
        let r = SecretRedactor::new(Vec::<String>::new());
        let line = "curl -H 'x-bf-vk: sk-bf-secret-virtual-key-123' http://bifrost:8080/v1/models";
        let redacted = r.redact_str(line);
        assert!(!redacted.contains("sk-bf-secret-virtual-key-123"), "{redacted}");
        assert!(redacted.contains("x-bf-vk: [REDACTED]"), "{redacted}");
    }
}
