use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

fn default_true() -> bool {
    true
}

/// Client-supplied Web Push ECDH & auth secret keys (base64url-encoded).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PushSubscriptionKeys {
    pub p256dh: String,
    pub auth: String,
}

/// Request payload for `POST /api/v1/me/push-subscriptions`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreatePushSubscriptionRequest {
    pub endpoint: String,
    pub keys: PushSubscriptionKeys,
    #[serde(default)]
    pub device_label: Option<String>,
    #[serde(default = "default_true")]
    pub notify_completed: bool,
    #[serde(default = "default_true")]
    pub notify_failed: bool,
    #[serde(default = "default_true")]
    pub notify_approval: bool,
}

/// Public view of a persisted Web Push subscription (never exposes `p256dh` / `auth` secrets).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PushSubscriptionPublic {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_id: Option<Uuid>,
    pub endpoint: String,
    pub endpoint_host: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_label: Option<String>,
    pub notify_completed: bool,
    pub notify_failed: bool,
    pub notify_approval: bool,
    pub created_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_sent_at: Option<DateTime<Utc>>,
}

/// Response for `GET /api/v1/me/push-subscriptions`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PushSubscriptionsResponse {
    pub vapid_public_key: String,
    pub subscriptions: Vec<PushSubscriptionPublic>,
}

/// Result of `POST /api/v1/me/push-subscriptions/test`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TestWebPushResponse {
    pub sent: usize,
    pub failed: usize,
    pub pruned: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<String>,
}
