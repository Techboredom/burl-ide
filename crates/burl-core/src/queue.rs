use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use uuid::Uuid;

fn default_fair_scheduling() -> bool {
    true
}

/// Global and per-user job concurrency & fair-use queue limits.
///
/// Persisted in `settings` (`job_limits`) and layered on top of server CLI/env defaults
/// (`BURL_MAX_CONCURRENT_JOBS`, `BURL_MAX_CONCURRENT_JOBS_PER_USER`, `BURL_MAX_QUEUED_JOBS_PER_USER`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct JobQueueLimitsConfig {
    /// Optional runtime override of the global max concurrent jobs (`None` = use server CLI default;
    /// `Some(0)` = unlimited).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub global_max_concurrent: Option<usize>,
    /// Optional runtime override of the default per-user max concurrent jobs (`None` = use server CLI
    /// default; `Some(0)` = unlimited).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_user_max_concurrent: Option<usize>,
    /// Per-user concurrent job overrides keyed by user UUID or username.
    #[serde(default)]
    pub per_user_max_concurrent: BTreeMap<String, usize>,
    /// Optional runtime override of the default per-user max queued jobs (`None` = use server CLI
    /// default; `Some(0)` = unlimited).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_user_max_queued: Option<usize>,
    /// Per-user queued job depth overrides keyed by user UUID or username.
    #[serde(default)]
    pub per_user_max_queued: BTreeMap<String, usize>,
    /// Optional per-queue maximum concurrent running jobs keyed by queue name (e.g. `gpu: 8`).
    #[serde(default)]
    pub per_queue_max_concurrent: BTreeMap<String, usize>,
    /// Optional per-queue default maximum concurrent running jobs per user keyed by queue name.
    #[serde(default)]
    pub per_queue_user_max_concurrent: BTreeMap<String, usize>,
    /// When `true` (default), queued jobs are dispatched using least-active + round-robin fair-share
    /// scheduling across users so one user submitting thousands of jobs cannot starve others.
    #[serde(default = "default_fair_scheduling")]
    pub fair_scheduling: bool,
}

impl Default for JobQueueLimitsConfig {
    fn default() -> Self {
        Self {
            global_max_concurrent: None,
            default_user_max_concurrent: None,
            per_user_max_concurrent: BTreeMap::new(),
            default_user_max_queued: None,
            per_user_max_queued: BTreeMap::new(),
            per_queue_max_concurrent: BTreeMap::new(),
            per_queue_user_max_concurrent: BTreeMap::new(),
            fair_scheduling: default_fair_scheduling(),
        }
    }
}

impl JobQueueLimitsConfig {
    /// Resolves the effective global running-job cap (`None` = unlimited).
    pub fn effective_global_max_concurrent(&self, server_default: usize) -> Option<usize> {
        let raw = self.global_max_concurrent.unwrap_or(server_default);
        (raw > 0).then_some(raw)
    }

    /// Resolves the effective default per-user running-job cap (`None` = unlimited).
    pub fn effective_default_user_max_concurrent(
        &self,
        server_default: Option<usize>,
    ) -> Option<usize> {
        let raw = match self.default_user_max_concurrent {
            Some(v) => v,
            None => server_default.unwrap_or(0),
        };
        (raw > 0).then_some(raw)
    }

    /// Resolves the effective default per-user queued-job cap (`None` = unlimited).
    pub fn effective_default_user_max_queued(
        &self,
        server_default: Option<usize>,
    ) -> Option<usize> {
        let raw = match self.default_user_max_queued {
            Some(v) => v,
            None => server_default.unwrap_or(0),
        };
        (raw > 0).then_some(raw)
    }

    /// Resolves the effective concurrent running-job cap for a specific user (`None` = unlimited).
    /// Explicit per-user overrides (by UUID, then username) take precedence over the default cap.
    pub fn effective_user_max_concurrent(
        &self,
        user_id: Option<Uuid>,
        username: Option<&str>,
        server_default: Option<usize>,
    ) -> Option<usize> {
        if let Some(uid) = user_id {
            if let Some(&cap) = self.per_user_max_concurrent.get(&uid.to_string()) {
                return (cap > 0).then_some(cap);
            }
        }
        if let Some(uname) = username {
            if let Some(&cap) = self.per_user_max_concurrent.get(uname) {
                return (cap > 0).then_some(cap);
            }
        }
        self.effective_default_user_max_concurrent(server_default)
    }

    /// Resolves the effective queued-job depth cap for a specific user (`None` = unlimited).
    pub fn effective_user_max_queued(
        &self,
        user_id: Option<Uuid>,
        username: Option<&str>,
        server_default: Option<usize>,
    ) -> Option<usize> {
        if let Some(uid) = user_id {
            if let Some(&cap) = self.per_user_max_queued.get(&uid.to_string()) {
                return (cap > 0).then_some(cap);
            }
        }
        if let Some(uname) = username {
            if let Some(&cap) = self.per_user_max_queued.get(uname) {
                return (cap > 0).then_some(cap);
            }
        }
        self.effective_default_user_max_queued(server_default)
    }

    /// Resolves the effective concurrent running-job cap for a specific queue (`None` = no queue-specific cap).
    pub fn effective_queue_max_concurrent(&self, queue: &str) -> Option<usize> {
        let q = queue.trim().to_ascii_lowercase();
        self.per_queue_max_concurrent
            .get(&q)
            .copied()
            .filter(|&v| v > 0)
    }

    /// Resolves the effective per-user concurrent running-job cap within `queue`.
    /// Precedence: explicit per-user override > per-queue user cap > global default per-user cap.
    pub fn effective_user_max_concurrent_in_queue(
        &self,
        queue: &str,
        user_id: Option<Uuid>,
        username: Option<&str>,
        server_default: Option<usize>,
    ) -> Option<usize> {
        if let Some(uid) = user_id {
            if let Some(&cap) = self.per_user_max_concurrent.get(&uid.to_string()) {
                return (cap > 0).then_some(cap);
            }
        }
        if let Some(uname) = username {
            if let Some(&cap) = self.per_user_max_concurrent.get(uname) {
                return (cap > 0).then_some(cap);
            }
        }
        let q = queue.trim().to_ascii_lowercase();
        if let Some(&q_cap) = self.per_queue_user_max_concurrent.get(&q) {
            if q_cap > 0 {
                return Some(q_cap);
            }
        }
        self.effective_default_user_max_concurrent(server_default)
    }
}

/// Per-queue active and queued job summary.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct QueueUsageSummary {
    pub queue: String,
    pub active_jobs: usize,
    pub queued_jobs: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_concurrent_limit: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub per_user_max_concurrent_limit: Option<usize>,
}

/// Per-user active and queued job snapshot returned by the job-limits API.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UserQueueUsage {
    pub owner_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue: Option<String>,
    pub active_jobs: usize,
    pub queued_jobs: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_concurrent_limit: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_queued_limit: Option<usize>,
}

/// Live snapshot of global, per-queue, and per-user job execution & fair-use queue utilization.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct JobQueueStatus {
    pub active_total: usize,
    pub queued_total: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_global_max_concurrent: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_default_user_max_concurrent: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_default_user_max_queued: Option<usize>,
    pub fair_scheduling: bool,
    #[serde(default)]
    pub queues: Vec<QueueUsageSummary>,
    #[serde(default)]
    pub users: Vec<UserQueueUsage>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_global_and_per_user_limits_with_override_precedence() {
        let uid = Uuid::new_v4();
        let mut cfg = JobQueueLimitsConfig {
            global_max_concurrent: Some(200),
            default_user_max_concurrent: Some(50),
            per_user_max_concurrent: BTreeMap::new(),
            default_user_max_queued: None,
            per_user_max_queued: BTreeMap::new(),
            per_queue_max_concurrent: BTreeMap::new(),
            per_queue_user_max_concurrent: BTreeMap::new(),
            fair_scheduling: true,
        };
        cfg.per_user_max_concurrent.insert(uid.to_string(), 10);
        cfg.per_user_max_concurrent.insert("alice".to_string(), 25);

        assert_eq!(cfg.effective_global_max_concurrent(4), Some(200));
        assert_eq!(
            cfg.effective_user_max_concurrent(Some(uid), Some("alice"), Some(5)),
            Some(10)
        );
        assert_eq!(
            cfg.effective_user_max_concurrent(None, Some("alice"), Some(5)),
            Some(25)
        );
        assert_eq!(
            cfg.effective_user_max_concurrent(None, Some("bob"), Some(5)),
            Some(50)
        );

        // Explicit 0 disables the limit (unlimited)
        cfg.global_max_concurrent = Some(0);
        cfg.default_user_max_concurrent = Some(0);
        assert_eq!(cfg.effective_global_max_concurrent(4), None);
        assert_eq!(
            cfg.effective_user_max_concurrent(None, Some("bob"), Some(5)),
            None
        );
    }
}
