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

const PASSWORD_MIN_LEN: usize = 8;
const PASSWORD_MAX_LEN: usize = 256;
const PBKDF2_ITERATIONS: u32 = 600_000;
const PBKDF2_SALT_LEN: usize = 16;
const PBKDF2_HASH_LEN: usize = 32;

/// Validates basic password policy bounds (length 8..=256, non-whitespace-only, no NUL bytes).
pub fn validate_password_strength(password: &str) -> Result<()> {
    if password.len() < PASSWORD_MIN_LEN {
        return Err(BurlError::InvalidRequest(format!(
            "password must be at least {PASSWORD_MIN_LEN} characters long"
        )));
    }
    if password.len() > PASSWORD_MAX_LEN {
        return Err(BurlError::InvalidRequest(format!(
            "password must be at most {PASSWORD_MAX_LEN} characters long"
        )));
    }
    if password.trim().is_empty() || password.contains('\0') {
        return Err(BurlError::InvalidRequest(
            "password contains invalid characters".to_string(),
        ));
    }
    Ok(())
}

/// Hashes a password with PBKDF2-HMAC-SHA256 (600,000 iterations, 16-byte CSPRNG salt).
/// Encoded as `$pbkdf2-sha256$i=<iters>$<salt_b64>$<hash_b64>`.
pub fn hash_password(password: &str) -> Result<String> {
    validate_password_strength(password)?;
    let rng = SystemRandom::new();
    let mut salt = [0u8; PBKDF2_SALT_LEN];
    rng.fill(&mut salt)
        .map_err(|_| BurlError::Store("RNG failure generating password salt".into()))?;
    let mut out = [0u8; PBKDF2_HASH_LEN];
    let iters = std::num::NonZeroU32::new(PBKDF2_ITERATIONS)
        .expect("PBKDF2_ITERATIONS is non-zero");
    ring::pbkdf2::derive(
        ring::pbkdf2::PBKDF2_HMAC_SHA256,
        iters,
        &salt,
        password.as_bytes(),
        &mut out,
    );
    Ok(format!(
        "$pbkdf2-sha256$i={PBKDF2_ITERATIONS}${}${}",
        URL_SAFE_NO_PAD.encode(salt),
        URL_SAFE_NO_PAD.encode(out)
    ))
}

/// Verifies a plaintext password against a stored PBKDF2-HMAC-SHA256 hash in constant time.
pub fn verify_password(password: &str, encoded: &str) -> bool {
    if password.is_empty() || password.len() > PASSWORD_MAX_LEN {
        return false;
    }
    let parts: Vec<&str> = encoded.split('$').collect();
    // Expect ["", "pbkdf2-sha256", "i=<N>", "<salt>", "<hash>"]
    if parts.len() != 5 || !parts[0].is_empty() || parts[1] != "pbkdf2-sha256" {
        return false;
    }
    let Some(iters_str) = parts[2].strip_prefix("i=") else {
        return false;
    };
    let Ok(iters_raw) = iters_str.parse::<u32>() else {
        return false;
    };
    let Some(iters) = std::num::NonZeroU32::new(iters_raw).filter(|v| v.get() >= 10_000) else {
        return false;
    };
    let Ok(salt) = URL_SAFE_NO_PAD.decode(parts[3]) else {
        return false;
    };
    let Ok(expected) = URL_SAFE_NO_PAD.decode(parts[4]) else {
        return false;
    };
    if salt.len() < 8 || expected.len() != PBKDF2_HASH_LEN {
        return false;
    }
    ring::pbkdf2::verify(
        ring::pbkdf2::PBKDF2_HMAC_SHA256,
        iters,
        &salt,
        password.as_bytes(),
        &expected,
    )
    .is_ok()
}

/// Runs a dummy PBKDF2 derivation to equalize login latency when a username does not exist.
pub fn verify_password_dummy(password: &str) {
    let salt = [0x42u8; PBKDF2_SALT_LEN];
    let mut out = [0u8; PBKDF2_HASH_LEN];
    let iters = std::num::NonZeroU32::new(PBKDF2_ITERATIONS)
        .expect("PBKDF2_ITERATIONS is non-zero");
    ring::pbkdf2::derive(
        ring::pbkdf2::PBKDF2_HMAC_SHA256,
        iters,
        &salt,
        password.as_bytes(),
        &mut out,
    );
    std::hint::black_box(out);
}

pub async fn hash_password_async(password: String) -> Result<String> {
    tokio::task::spawn_blocking(move || hash_password(&password))
        .await
        .map_err(|e| BurlError::Store(format!("password hash task failed: {e}")))?
}

pub async fn verify_password_async(password: String, encoded: String) -> bool {
    tokio::task::spawn_blocking(move || verify_password(&password, &encoded))
        .await
        .unwrap_or(false)
}

pub async fn verify_password_dummy_async(password: String) {
    let _ = tokio::task::spawn_blocking(move || verify_password_dummy(&password)).await;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes_and_verifies_passwords_with_pbkdf2() {
        assert!(hash_password("short").is_err());
        let h1 = hash_password("correct-horse-battery-staple").expect("hash 1");
        let h2 = hash_password("correct-horse-battery-staple").expect("hash 2");
        // Unique random salts produce distinct hashes
        assert_ne!(h1, h2);
        assert!(h1.starts_with("$pbkdf2-sha256$i=600000$"));
        assert!(verify_password("correct-horse-battery-staple", &h1));
        assert!(verify_password("correct-horse-battery-staple", &h2));
        assert!(!verify_password("wrong-password-123", &h1));
        assert!(!verify_password("", &h1));
        assert!(!verify_password("correct-horse-battery-staple", "not-a-valid-hash"));
    }
}
