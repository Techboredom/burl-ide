use axum::http::{header, HeaderMap};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use burl_core::{
    sha256_hex, ActorContext, BurlError, NewControlPlaneAuditEvent, PresenceParticipant, Result,
};
use burl_store::JobStore;
use chrono::Utc;
use ring::rand::{SecureRandom, SystemRandom};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use tokio::sync::broadcast;
use tracing::warn;
use uuid::Uuid;

pub const SESSION_COOKIE_NAME: &str = "burl_session";
pub const OIDC_STATE_COOKIE_NAME: &str = "burl_oidc_state";
pub const PAT_PREFIX: &str = "burl_pat_";

pub fn generate_random_token(num_bytes: usize) -> Result<String> {
    let rng = SystemRandom::new();
    let mut buf = vec![0u8; num_bytes];
    rng.fill(&mut buf)
        .map_err(|_| BurlError::Store("RNG failure generating token".into()))?;
    Ok(URL_SAFE_NO_PAD.encode(&buf))
}

/// Generates a Personal Access Token returning `(plaintext, prefix, sha256_hash)`.
pub fn generate_pat() -> Result<(String, String, String)> {
    let secret = generate_random_token(32)?;
    let plaintext = format!("{PAT_PREFIX}{secret}");
    let prefix: String = plaintext.chars().take(16).collect();
    let hash = hash_token(&plaintext);
    Ok((plaintext, prefix, hash))
}

pub fn hash_token(raw: &str) -> String {
    sha256_hex(raw.as_bytes())
}

pub fn extract_cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    for val in headers.get_all(header::COOKIE) {
        let Ok(raw) = val.to_str() else { continue };
        for part in raw.split(';') {
            let trimmed = part.trim();
            if let Some((k, v)) = trimmed.split_once('=') {
                if k.trim() == name {
                    let v = v.trim();
                    if !v.is_empty() {
                        return Some(v.to_string());
                    }
                }
            }
        }
    }
    None
}

/// Determines whether the incoming request arrived over HTTPS.
/// Only trusts `X-Forwarded-Proto` when the immediate socket peer is a configured trusted proxy.
pub fn is_https_request(
    headers: &HeaderMap,
    public_url: Option<&str>,
    peer_is_trusted_proxy: bool,
) -> bool {
    if peer_is_trusted_proxy {
        if let Some(proto) = headers
            .get("x-forwarded-proto")
            .and_then(|v| v.to_str().ok())
        {
            let first = proto.split(',').next().unwrap_or(proto).trim();
            if first.eq_ignore_ascii_case("https") {
                return true;
            }
        }
    }
    if let Some(url) = public_url {
        if url.trim().starts_with("https://") {
            return true;
        }
    }
    false
}

fn build_cookie(name: &str, value: &str, path: &str, max_age_secs: i64, secure: bool) -> String {
    let mut c = format!("{name}={value}; HttpOnly; SameSite=Lax; Path={path}; Max-Age={max_age_secs}");
    if secure {
        c.push_str("; Secure");
    }
    c
}

pub fn build_session_cookie(token: &str, max_age_secs: i64, secure: bool) -> String {
    build_cookie(SESSION_COOKIE_NAME, token, "/", max_age_secs, secure)
}

pub fn build_clear_session_cookie(secure: bool) -> String {
    build_cookie(SESSION_COOKIE_NAME, "", "/", 0, secure)
}

pub fn build_oidc_state_cookie(state: &str, secure: bool) -> String {
    build_cookie(OIDC_STATE_COOKIE_NAME, state, "/api/v1/auth/oidc", 600, secure)
}

pub fn build_clear_oidc_state_cookie(secure: bool) -> String {
    build_cookie(OIDC_STATE_COOKIE_NAME, "", "/api/v1/auth/oidc", 0, secure)
}

/// Best-effort append to the control-plane security/RBAC `audit_events` log.
#[allow(clippy::too_many_arguments)]
pub async fn record_control_audit(
    store: &JobStore,
    actor: Option<&ActorContext>,
    action: &str,
    target_type: Option<&str>,
    target_id: Option<&str>,
    summary: impl Into<String>,
    metadata: Value,
    ip_address: Option<String>,
) {
    let entry = NewControlPlaneAuditEvent {
        actor_id: actor.and_then(|a| a.user_id),
        actor_name: actor.map(|a| a.display_name.clone()),
        actor_role: actor.map(|a| a.role),
        action: action.to_string(),
        target_type: target_type.map(|s| s.to_string()),
        target_id: target_id.map(|s| s.to_string()),
        summary: summary.into(),
        metadata,
        ip_address,
    };
    if let Err(e) = store.append_audit_event(entry).await {
        warn!(action, error = %e, "failed to record control-plane audit event");
    }
}

/// Tracks active WebSocket observers & terminal participants per job (Phase 9A live presence).
#[derive(Clone, Default)]
pub struct PresenceTracker {
    inner: Arc<RwLock<HashMap<Uuid, JobPresenceRoom>>>,
}

struct JobPresenceRoom {
    participants: HashMap<String, PresenceParticipant>,
    tx: broadcast::Sender<Vec<PresenceParticipant>>,
}

pub struct PresenceGuard {
    tracker: PresenceTracker,
    job_id: Uuid,
    connection_id: String,
}

impl Drop for PresenceGuard {
    fn drop(&mut self) {
        self.tracker.leave(self.job_id, &self.connection_id);
    }
}

impl PresenceTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn join(
        &self,
        job_id: Uuid,
        actor: &ActorContext,
        surface: &str,
    ) -> (
        PresenceGuard,
        broadcast::Receiver<Vec<PresenceParticipant>>,
        Vec<PresenceParticipant>,
    ) {
        let connection_id = Uuid::new_v4().to_string();
        let participant = PresenceParticipant {
            connection_id: connection_id.clone(),
            user_id: actor
                .user_id
                .map(|u| u.to_string())
                .unwrap_or_else(|| actor.username.clone()),
            display_name: actor.display_name.clone(),
            role: actor.role,
            surface: surface.to_string(),
            connected_at: Utc::now(),
        };

        let mut guard = self.inner.write().unwrap_or_else(|e| e.into_inner());
        let room = guard.entry(job_id).or_insert_with(|| {
            let (tx, _) = broadcast::channel(32);
            JobPresenceRoom {
                participants: HashMap::new(),
                tx,
            }
        });
        room.participants.insert(connection_id.clone(), participant);
        let snapshot = snapshot_room(room);
        let rx = room.tx.subscribe();
        let _ = room.tx.send(snapshot.clone());

        (
            PresenceGuard {
                tracker: self.clone(),
                job_id,
                connection_id,
            },
            rx,
            snapshot,
        )
    }

    fn leave(&self, job_id: Uuid, connection_id: &str) {
        let mut guard = self.inner.write().unwrap_or_else(|e| e.into_inner());
        let remove_room = if let Some(room) = guard.get_mut(&job_id) {
            room.participants.remove(connection_id);
            let snapshot = snapshot_room(room);
            let _ = room.tx.send(snapshot);
            room.participants.is_empty()
        } else {
            false
        };
        if remove_room {
            guard.remove(&job_id);
        }
    }

    pub fn list(&self, job_id: Uuid) -> Vec<PresenceParticipant> {
        let guard = self.inner.read().unwrap_or_else(|e| e.into_inner());
        guard.get(&job_id).map(snapshot_room).unwrap_or_default()
    }
}

fn snapshot_room(room: &JobPresenceRoom) -> Vec<PresenceParticipant> {
    let mut list: Vec<PresenceParticipant> = room.participants.values().cloned().collect();
    list.sort_by_key(|p| p.connected_at);
    list
}
