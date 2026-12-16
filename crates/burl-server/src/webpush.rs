use crate::settings::SettingsService;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use burl_core::{
    is_blocked_ssrf_hostname, is_blocked_ssrf_ip, sha256_hex, ActorContext, BurlError,
    CreatePushSubscriptionRequest, Job, JobVisibility, PushSubscriptionPublic, Result,
    TestWebPushResponse,
};
use burl_store::JobStore;
use chrono::{DateTime, Utc};
use ring::aead::{self, Aad, LessSafeKey, Nonce, UnboundKey, AES_128_GCM};
use ring::agreement::{self, EphemeralPrivateKey, UnparsedPublicKey};
use ring::hkdf::{self, KeyType};
use ring::rand::{SecureRandom, SystemRandom};
use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_FIXED_SIGNING};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::OnceCell;
use tracing::{debug, info, warn};
use uuid::Uuid;

const NS_VAPID_KEYS: &str = "webpush_vapid";
const NS_PUSH_SUBSCRIPTIONS: &str = "push_subscriptions";
const VAPID_KEY_RECORD: &str = "primary";
const AES128GCM_RECORD_SIZE: u32 = 4096;
const MAX_SUBSCRIPTIONS_PER_USER: usize = 20;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredVapidRecord {
    public_key_b64: String,
    private_pkcs8_enc: String,
    created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredPushSubscription {
    id: String,
    owner_key: String,
    user_id: Option<Uuid>,
    endpoint: String,
    endpoint_host: String,
    p256dh_enc: String,
    auth_enc: String,
    device_label: Option<String>,
    notify_completed: bool,
    notify_failed: bool,
    notify_approval: bool,
    created_at: DateTime<Utc>,
    last_sent_at: Option<DateTime<Utc>>,
}

impl StoredPushSubscription {
    fn to_public(&self) -> PushSubscriptionPublic {
        PushSubscriptionPublic {
            id: self.id.clone(),
            user_id: self.user_id,
            endpoint: self.endpoint.clone(),
            endpoint_host: self.endpoint_host.clone(),
            device_label: self.device_label.clone(),
            notify_completed: self.notify_completed,
            notify_failed: self.notify_failed,
            notify_approval: self.notify_approval,
            created_at: self.created_at,
            last_sent_at: self.last_sent_at,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct WebPushNotificationPayload {
    pub event: String,
    pub title: String,
    pub body: String,
    pub tag: String,
    pub url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub job_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    pub require_interaction: bool,
}

#[derive(Debug, Clone, Copy)]
pub enum PushEventKind {
    Completed,
    Failed,
    Approval,
}

struct LoadedVapid {
    public_key_b64: String,
    pkcs8_bytes: Vec<u8>,
}

struct HkdfLen(usize);

impl KeyType for HkdfLen {
    fn len(&self) -> usize {
        self.0
    }
}

pub struct WebPushService {
    store: JobStore,
    settings: Arc<SettingsService>,
    client: reqwest::Client,
    public_url: Option<String>,
    vapid: OnceCell<LoadedVapid>,
    rng: SystemRandom,
}

impl WebPushService {
    pub fn new(
        store: JobStore,
        settings: Arc<SettingsService>,
        public_url: Option<String>,
    ) -> Arc<Self> {
        burl_core::init_tls_provider();
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(12))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("failed to build Web Push HTTP client");

        Arc::new(Self {
            store,
            settings,
            client,
            public_url,
            vapid: OnceCell::new(),
            rng: SystemRandom::new(),
        })
    }

    async fn load_or_generate_vapid(&self) -> Result<&LoadedVapid> {
        self.vapid
            .get_or_try_init(|| async {
                if let Some(raw) = self
                    .store
                    .get_setting(NS_VAPID_KEYS, VAPID_KEY_RECORD)
                    .await?
                {
                    let rec: StoredVapidRecord = serde_json::from_str(&raw).map_err(|e| {
                        BurlError::Store(format!("corrupt VAPID key record in store: {e}"))
                    })?;
                    let pkcs8_b64 = self.settings.decrypt_secret(&rec.private_pkcs8_enc)?;
                    let pkcs8_bytes = URL_SAFE_NO_PAD.decode(&pkcs8_b64).map_err(|e| {
                        BurlError::Store(format!("corrupt VAPID PKCS#8 encoding: {e}"))
                    })?;
                    return Ok(LoadedVapid {
                        public_key_b64: rec.public_key_b64,
                        pkcs8_bytes,
                    });
                }

                let pkcs8 =
                    EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &self.rng)
                        .map_err(|_| {
                            BurlError::Store("failed to generate VAPID P-256 keypair".into())
                        })?;
                let kp = EcdsaKeyPair::from_pkcs8(
                    &ECDSA_P256_SHA256_FIXED_SIGNING,
                    pkcs8.as_ref(),
                    &self.rng,
                )
                .map_err(|_| BurlError::Store("failed to load generated VAPID keypair".into()))?;
                let public_key_b64 = URL_SAFE_NO_PAD.encode(kp.public_key().as_ref());
                let pkcs8_b64 = URL_SAFE_NO_PAD.encode(pkcs8.as_ref());
                let private_pkcs8_enc = self.settings.encrypt_secret(&pkcs8_b64)?;

                let rec = StoredVapidRecord {
                    public_key_b64: public_key_b64.clone(),
                    private_pkcs8_enc,
                    created_at: Utc::now(),
                };
                let encoded = serde_json::to_string(&rec)
                    .map_err(|e| BurlError::Store(format!("serialize VAPID record failed: {e}")))?;
                self.store
                    .upsert_setting(NS_VAPID_KEYS, VAPID_KEY_RECORD, &encoded)
                    .await?;
                info!("generated and persisted encrypted VAPID P-256 keypair for Web Push");

                Ok(LoadedVapid {
                    public_key_b64,
                    pkcs8_bytes: pkcs8.as_ref().to_vec(),
                })
            })
            .await
    }

    pub async fn vapid_public_key(&self) -> Result<String> {
        Ok(self.load_or_generate_vapid().await?.public_key_b64.clone())
    }

    fn owner_key_for_actor(actor: &ActorContext) -> String {
        actor
            .user_id
            .map(|u| u.to_string())
            .unwrap_or_else(|| "loopback".to_string())
    }

    fn vapid_subject(&self) -> String {
        if let Some(url) = self
            .public_url
            .as_deref()
            .map(str::trim)
            .filter(|u| u.starts_with("https://"))
        {
            return url.trim_end_matches('/').to_string();
        }
        "mailto:notifications@burl.local".to_string()
    }

    pub async fn list_for_actor(
        &self,
        actor: &ActorContext,
    ) -> Result<Vec<PushSubscriptionPublic>> {
        let owner = Self::owner_key_for_actor(actor);
        let mut out = Vec::new();
        for (_, raw) in self.store.list_settings(NS_PUSH_SUBSCRIPTIONS).await? {
            if let Ok(rec) = serde_json::from_str::<StoredPushSubscription>(&raw) {
                if rec.owner_key == owner {
                    out.push(rec.to_public());
                }
            }
        }
        out.sort_by_key(|b| std::cmp::Reverse(b.created_at));
        Ok(out)
    }

    pub async fn upsert_for_actor(
        &self,
        actor: &ActorContext,
        req: CreatePushSubscriptionRequest,
    ) -> Result<PushSubscriptionPublic> {
        let endpoint = req.endpoint.trim().to_string();
        let endpoint_host = validate_push_endpoint(&endpoint)?;

        let ua_pub = decode_b64url_flexible(&req.keys.p256dh).map_err(|e| {
            BurlError::InvalidRequest(format!("invalid push subscription p256dh key: {e}"))
        })?;
        if ua_pub.len() != 65 || ua_pub[0] != 0x04 {
            return Err(BurlError::InvalidRequest(
                "push subscription p256dh key must be a 65-byte uncompressed P-256 public key"
                    .to_string(),
            ));
        }

        let auth_bytes = decode_b64url_flexible(&req.keys.auth).map_err(|e| {
            BurlError::InvalidRequest(format!("invalid push subscription auth secret: {e}"))
        })?;
        if auth_bytes.len() != 16 {
            return Err(BurlError::InvalidRequest(
                "push subscription auth secret must be 16 bytes".to_string(),
            ));
        }

        // Ensure VAPID keypair is initialized on first subscription
        let _ = self.load_or_generate_vapid().await?;

        let owner_key = Self::owner_key_for_actor(actor);
        let id = sha256_hex(format!("{owner_key}:{endpoint}").as_bytes())[..24].to_string();
        let p256dh_enc = self
            .settings
            .encrypt_secret(&URL_SAFE_NO_PAD.encode(&ua_pub))?;
        let auth_enc = self
            .settings
            .encrypt_secret(&URL_SAFE_NO_PAD.encode(&auth_bytes))?;

        let existing = self
            .store
            .get_setting(NS_PUSH_SUBSCRIPTIONS, &id)
            .await?
            .and_then(|raw| serde_json::from_str::<StoredPushSubscription>(&raw).ok());

        if existing.is_none() {
            let current_count = self
                .store
                .list_settings(NS_PUSH_SUBSCRIPTIONS)
                .await?
                .into_iter()
                .filter_map(|(_, raw)| serde_json::from_str::<StoredPushSubscription>(&raw).ok())
                .filter(|r| r.owner_key == owner_key)
                .count();
            if current_count >= MAX_SUBSCRIPTIONS_PER_USER {
                return Err(BurlError::InvalidRequest(format!(
                    "maximum of {MAX_SUBSCRIPTIONS_PER_USER} push subscriptions reached for this account; remove an old device first"
                )));
            }
        }

        let record = StoredPushSubscription {
            id: id.clone(),
            owner_key,
            user_id: actor.user_id,
            endpoint,
            endpoint_host,
            p256dh_enc,
            auth_enc,
            device_label: req
                .device_label
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| s.chars().take(80).collect()),
            notify_completed: req.notify_completed,
            notify_failed: req.notify_failed,
            notify_approval: req.notify_approval,
            created_at: existing
                .as_ref()
                .map(|e| e.created_at)
                .unwrap_or_else(Utc::now),
            last_sent_at: existing.and_then(|e| e.last_sent_at),
        };

        let encoded = serde_json::to_string(&record)
            .map_err(|e| BurlError::Store(format!("serialize push subscription failed: {e}")))?;
        self.store
            .upsert_setting(NS_PUSH_SUBSCRIPTIONS, &id, &encoded)
            .await?;

        Ok(record.to_public())
    }

    pub async fn delete_for_actor(&self, actor: &ActorContext, id: &str) -> Result<bool> {
        let Some(raw) = self.store.get_setting(NS_PUSH_SUBSCRIPTIONS, id).await? else {
            return Ok(false);
        };
        let rec: StoredPushSubscription = serde_json::from_str(&raw)
            .map_err(|e| BurlError::Store(format!("corrupt push subscription record: {e}")))?;
        let owner = Self::owner_key_for_actor(actor);
        if rec.owner_key != owner && !actor.role.can_manage_system() {
            return Err(BurlError::Forbidden(
                "cannot remove another user's push subscription".to_string(),
            ));
        }
        self.store.delete_setting(NS_PUSH_SUBSCRIPTIONS, id).await
    }

    pub async fn send_test_for_actor(&self, actor: &ActorContext) -> Result<TestWebPushResponse> {
        let owner = Self::owner_key_for_actor(actor);
        let rows = self.store.list_settings(NS_PUSH_SUBSCRIPTIONS).await?;
        let subs: Vec<StoredPushSubscription> = rows
            .into_iter()
            .filter_map(|(_, raw)| serde_json::from_str::<StoredPushSubscription>(&raw).ok())
            .filter(|r| r.owner_key == owner)
            .collect();

        if subs.is_empty() {
            return Err(BurlError::InvalidRequest(
                "no active Web Push subscriptions registered for this account".to_string(),
            ));
        }

        let payload = WebPushNotificationPayload {
            event: "burl.test".to_string(),
            title: "Burl — Push Notifications Ready".to_string(),
            body: format!(
                "Mobile & background Web Push alerts are working for {}.",
                actor.display_name
            ),
            tag: "burl-test".to_string(),
            url: "/".to_string(),
            job_id: None,
            request_id: None,
            require_interaction: false,
        };

        let mut sent = 0usize;
        let mut failed = 0usize;
        let mut pruned = 0usize;
        let mut errors = Vec::new();

        for sub in subs {
            match self
                .deliver_to_subscription(&sub, &payload, "normal", 300)
                .await
            {
                DeliveryOutcome::Sent => sent += 1,
                DeliveryOutcome::Gone => {
                    pruned += 1;
                    let _ = self
                        .store
                        .delete_setting(NS_PUSH_SUBSCRIPTIONS, &sub.id)
                        .await;
                }
                DeliveryOutcome::Failed(msg) => {
                    failed += 1;
                    errors.push(format!("{}: {msg}", sub.endpoint_host));
                }
            }
        }

        Ok(TestWebPushResponse {
            sent,
            failed,
            pruned,
            errors,
        })
    }

    pub async fn dispatch_for_job(
        &self,
        job: &Job,
        kind: PushEventKind,
        payload: WebPushNotificationPayload,
    ) {
        let rows = match self.store.list_settings(NS_PUSH_SUBSCRIPTIONS).await {
            Ok(r) => r,
            Err(e) => {
                warn!(error = %e, "failed to load push subscriptions");
                return;
            }
        };
        if rows.is_empty() {
            return;
        }

        let job_owner = job.created_by.map(|u| u.to_string());
        let (urgency, ttl) = match kind {
            PushEventKind::Approval => ("high", 3600u32),
            PushEventKind::Failed => ("high", 86400u32),
            PushEventKind::Completed => ("normal", 86400u32),
        };

        for (_, raw) in rows {
            let Ok(sub) = serde_json::from_str::<StoredPushSubscription>(&raw) else {
                continue;
            };

            let wants_event = match kind {
                PushEventKind::Completed => sub.notify_completed,
                PushEventKind::Failed => sub.notify_failed,
                PushEventKind::Approval => sub.notify_approval,
            };
            if !wants_event {
                continue;
            }

            // Respect private job visibility: only notify the job owner's devices
            if job.visibility == JobVisibility::Private {
                let matches_owner = match (&job_owner, sub.user_id) {
                    (Some(owner_id), Some(sub_uid)) => owner_id == &sub_uid.to_string(),
                    (None, None) => sub.owner_key == "loopback",
                    _ => false,
                };
                if !matches_owner {
                    continue;
                }
            }

            match self
                .deliver_to_subscription(&sub, &payload, urgency, ttl)
                .await
            {
                DeliveryOutcome::Sent => {
                    debug!(sub_id = %sub.id, job_id = %job.id, "delivered Web Push notification");
                }
                DeliveryOutcome::Gone => {
                    info!(sub_id = %sub.id, host = %sub.endpoint_host, "pruning expired Web Push subscription (404/410)");
                    let _ = self
                        .store
                        .delete_setting(NS_PUSH_SUBSCRIPTIONS, &sub.id)
                        .await;
                }
                DeliveryOutcome::Failed(err) => {
                    warn!(sub_id = %sub.id, host = %sub.endpoint_host, error = %err, "Web Push delivery failed");
                }
            }
        }
    }

    async fn deliver_to_subscription(
        &self,
        sub: &StoredPushSubscription,
        payload: &WebPushNotificationPayload,
        urgency: &str,
        ttl_secs: u32,
    ) -> DeliveryOutcome {
        let vapid = match self.load_or_generate_vapid().await {
            Ok(v) => v,
            Err(e) => return DeliveryOutcome::Failed(e.to_string()),
        };

        let p256dh_b64 = match self.settings.decrypt_secret(&sub.p256dh_enc) {
            Ok(v) => v,
            Err(e) => return DeliveryOutcome::Failed(format!("decrypt p256dh failed: {e}")),
        };
        let auth_b64 = match self.settings.decrypt_secret(&sub.auth_enc) {
            Ok(v) => v,
            Err(e) => return DeliveryOutcome::Failed(format!("decrypt auth failed: {e}")),
        };
        let ua_pub = match URL_SAFE_NO_PAD.decode(&p256dh_b64) {
            Ok(b) => b,
            Err(e) => return DeliveryOutcome::Failed(format!("decode p256dh failed: {e}")),
        };
        let auth_secret = match URL_SAFE_NO_PAD.decode(&auth_b64) {
            Ok(b) => b,
            Err(e) => return DeliveryOutcome::Failed(format!("decode auth failed: {e}")),
        };

        let json_bytes = match serde_json::to_vec(payload) {
            Ok(b) => b,
            Err(e) => return DeliveryOutcome::Failed(format!("serialize payload failed: {e}")),
        };

        let body = match encrypt_aes128gcm(&json_bytes, &ua_pub, &auth_secret, &self.rng) {
            Ok(b) => b,
            Err(e) => return DeliveryOutcome::Failed(format!("aes128gcm encrypt failed: {e}")),
        };

        let auth_header = match build_vapid_authorization(
            &sub.endpoint,
            &self.vapid_subject(),
            &vapid.pkcs8_bytes,
            &vapid.public_key_b64,
            &self.rng,
        ) {
            Ok(h) => h,
            Err(e) => return DeliveryOutcome::Failed(format!("vapid sign failed: {e}")),
        };

        let pinned_client = match build_pinned_push_client(&sub.endpoint).await {
            Ok(c) => c,
            Err(e) => return DeliveryOutcome::Failed(e),
        };
        let _ = &self.client;

        let resp = match pinned_client
            .post(&sub.endpoint)
            .header("Content-Type", "application/octet-stream")
            .header("Content-Encoding", "aes128gcm")
            .header("TTL", ttl_secs.to_string())
            .header("Urgency", urgency)
            .header("Authorization", auth_header)
            .body(body)
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) => return DeliveryOutcome::Failed(format!("HTTP error: {e}")),
        };

        let status = resp.status();
        if status.is_success() {
            let mut updated = sub.clone();
            updated.last_sent_at = Some(Utc::now());
            if let Ok(encoded) = serde_json::to_string(&updated) {
                let _ = self
                    .store
                    .upsert_setting(NS_PUSH_SUBSCRIPTIONS, &updated.id, &encoded)
                    .await;
            }
            DeliveryOutcome::Sent
        } else if status.as_u16() == 404 || status.as_u16() == 410 {
            DeliveryOutcome::Gone
        } else {
            let err_body = resp.text().await.unwrap_or_default();
            let trimmed: String = err_body.trim().chars().take(160).collect();
            debug!(
                sub_id = %sub.id,
                status = status.as_u16(),
                detail = %trimmed,
                "Web Push upstream rejected notification"
            );
            DeliveryOutcome::Failed(format!("HTTP {}", status.as_u16()))
        }
    }
}

enum DeliveryOutcome {
    Sent,
    Gone,
    Failed(String),
}

fn decode_b64url_flexible(raw: &str) -> std::result::Result<Vec<u8>, String> {
    let trimmed = raw.trim().trim_end_matches('=');
    URL_SAFE_NO_PAD.decode(trimmed).map_err(|e| e.to_string())
}

/// Validates a Web Push endpoint URL against SSRF targets (requires public HTTPS origin).
pub fn validate_push_endpoint(endpoint: &str) -> Result<String> {
    let url = reqwest::Url::parse(endpoint)
        .map_err(|e| BurlError::InvalidRequest(format!("invalid push endpoint URL: {e}")))?;
    if url.scheme() != "https" {
        return Err(BurlError::InvalidRequest(
            "push subscription endpoint must use https://".to_string(),
        ));
    }
    let host = url
        .host_str()
        .ok_or_else(|| BurlError::InvalidRequest("push endpoint URL missing host".to_string()))?;
    if is_blocked_ssrf_hostname(host) {
        return Err(BurlError::InvalidRequest(
            "push endpoint cannot target localhost or internal hostnames".to_string(),
        ));
    }
    if let Ok(ip) = host.trim_matches(['[', ']']).parse::<IpAddr>() {
        if is_blocked_ssrf_ip(ip) {
            return Err(BurlError::InvalidRequest(
                "push endpoint cannot target private, loopback, or link-local IP addresses"
                    .to_string(),
            ));
        }
    }
    Ok(host.to_string())
}

async fn build_pinned_push_client(endpoint: &str) -> std::result::Result<reqwest::Client, String> {
    validate_push_endpoint(endpoint).map_err(|e| e.to_string())?;
    let url = reqwest::Url::parse(endpoint).map_err(|e| format!("invalid endpoint URL: {e}"))?;
    let host = url.host_str().ok_or("push endpoint missing host")?;
    let port = url.port_or_known_default().unwrap_or(443);

    let addrs: Vec<std::net::SocketAddr> = tokio::net::lookup_host((host, port))
        .await
        .map_err(|e| format!("DNS resolution failed for '{host}': {e}"))?
        .collect();
    if addrs.is_empty() {
        return Err(format!("push endpoint host '{host}' resolved to no addresses"));
    }
    for addr in &addrs {
        if is_blocked_ssrf_ip(addr.ip()) {
            return Err(format!(
                "push endpoint host '{host}' resolved to blocked private/internal IP {}",
                addr.ip()
            ));
        }
    }

    reqwest::Client::builder()
        .timeout(Duration::from_secs(12))
        .redirect(reqwest::redirect::Policy::none())
        .resolve_to_addrs(host, &addrs)
        .build()
        .map_err(|e| format!("failed to build pinned push HTTP client: {e}"))
}

/// Builds an RFC 8292 `Authorization: vapid t=<jwt>, k=<pub>` header signed with ES256 (P-256).
pub fn build_vapid_authorization(
    endpoint: &str,
    subject: &str,
    pkcs8_bytes: &[u8],
    public_key_b64: &str,
    rng: &SystemRandom,
) -> std::result::Result<String, String> {
    let url = reqwest::Url::parse(endpoint).map_err(|e| format!("invalid endpoint URL: {e}"))?;
    let scheme = url.scheme();
    let host = url.host_str().ok_or("endpoint missing host")?;
    let aud = match url.port() {
        Some(port) => format!("{scheme}://{host}:{port}"),
        None => format!("{scheme}://{host}"),
    };

    let exp = (Utc::now().timestamp() + 12 * 3600).max(0);
    let header_json =
        serde_json::to_vec(&json!({ "typ": "JWT", "alg": "ES256" })).map_err(|e| e.to_string())?;
    let claims_json = serde_json::to_vec(&json!({
        "aud": aud,
        "exp": exp,
        "sub": subject,
    }))
    .map_err(|e| e.to_string())?;

    let signing_input = format!(
        "{}.{}",
        URL_SAFE_NO_PAD.encode(header_json),
        URL_SAFE_NO_PAD.encode(claims_json)
    );

    let kp = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8_bytes, rng)
        .map_err(|_| "invalid VAPID PKCS#8 private key".to_string())?;
    let sig = kp
        .sign(rng, signing_input.as_bytes())
        .map_err(|_| "VAPID ES256 signing failed".to_string())?;

    let jwt = format!("{signing_input}.{}", URL_SAFE_NO_PAD.encode(sig.as_ref()));
    Ok(format!("vapid t={jwt}, k={public_key_b64}"))
}

/// Encrypts a Web Push payload according to RFC 8291 + RFC 8188 (`Content-Encoding: aes128gcm`).
pub fn encrypt_aes128gcm(
    plaintext: &[u8],
    ua_public: &[u8],
    auth_secret: &[u8],
    rng: &SystemRandom,
) -> std::result::Result<Vec<u8>, String> {
    if ua_public.len() != 65 || ua_public[0] != 0x04 {
        return Err("ua_public must be a 65-byte uncompressed P-256 point".into());
    }
    if auth_secret.len() != 16 {
        return Err("auth_secret must be 16 bytes".into());
    }
    // Single-record payload limit (rs - 16 byte tag - 1 byte delimiter)
    let max_plain = (AES128GCM_RECORD_SIZE as usize) - 17;
    if plaintext.len() > max_plain {
        return Err(format!(
            "push payload exceeds single aes128gcm record limit ({} > {})",
            plaintext.len(),
            max_plain
        ));
    }

    let mut salt = [0u8; 16];
    rng.fill(&mut salt)
        .map_err(|_| "RNG failure generating Web Push salt".to_string())?;

    let as_private = EphemeralPrivateKey::generate(&agreement::ECDH_P256, rng)
        .map_err(|_| "failed to generate ephemeral P-256 ECDH key".to_string())?;
    let as_public_bytes = as_private
        .compute_public_key()
        .map_err(|_| "failed to compute ephemeral P-256 public key".to_string())?;
    let as_public = as_public_bytes.as_ref();
    if as_public.len() != 65 {
        return Err("unexpected ephemeral P-256 public key length".into());
    }

    let peer_pub = UnparsedPublicKey::new(&agreement::ECDH_P256, ua_public);
    let shared_secret: Vec<u8> =
        agreement::agree_ephemeral(as_private, &peer_pub, |shared| shared.to_vec()).map_err(
            |_| "P-256 ECDH key agreement failed (invalid subscriber p256dh key)".to_string(),
        )?;

    // RFC 8291 Section 3.3: IKM = HKDF-Expand(HKDF-Extract(auth_secret, ecdh_secret), "WebPush: info\0" || ua_public || as_public, 32)
    let prk_key = hkdf::Salt::new(hkdf::HKDF_SHA256, auth_secret).extract(&shared_secret);
    let mut key_info = Vec::with_capacity(14 + 65 + 65);
    key_info.extend_from_slice(b"WebPush: info\0");
    key_info.extend_from_slice(ua_public);
    key_info.extend_from_slice(as_public);

    let mut ikm = [0u8; 32];
    prk_key
        .expand(&[&key_info], HkdfLen(32))
        .map_err(|_| "HKDF expand IKM failed".to_string())?
        .fill(&mut ikm)
        .map_err(|_| "HKDF fill IKM failed".to_string())?;

    // RFC 8188 Section 2.2-2.3: CEK (16 bytes) and NONCE (12 bytes)
    let prk = hkdf::Salt::new(hkdf::HKDF_SHA256, &salt).extract(&ikm);
    let mut cek = [0u8; 16];
    prk.expand(&[b"Content-Encoding: aes128gcm\0"], HkdfLen(16))
        .map_err(|_| "HKDF expand CEK failed".to_string())?
        .fill(&mut cek)
        .map_err(|_| "HKDF fill CEK failed".to_string())?;

    let mut nonce_bytes = [0u8; 12];
    prk.expand(&[b"Content-Encoding: nonce\0"], HkdfLen(12))
        .map_err(|_| "HKDF expand nonce failed".to_string())?
        .fill(&mut nonce_bytes)
        .map_err(|_| "HKDF fill nonce failed".to_string())?;

    let unbound = UnboundKey::new(&AES_128_GCM, &cek)
        .map_err(|_| "failed to construct AES-128-GCM key".to_string())?;
    let aead_key = LessSafeKey::new(unbound);

    let mut in_out = Vec::with_capacity(plaintext.len() + 1 + aead::AES_128_GCM.tag_len());
    in_out.extend_from_slice(plaintext);
    in_out.push(0x02); // Final record delimiter (RFC 8188 Section 2)

    aead_key
        .seal_in_place_append_tag(
            Nonce::assume_unique_for_key(nonce_bytes),
            Aad::empty(),
            &mut in_out,
        )
        .map_err(|_| "AES-128-GCM encryption failed".to_string())?;

    // RFC 8188 coding header: salt(16) || rs(4) || idlen(1) || keyid(65) || ciphertext+tag
    let mut out = Vec::with_capacity(16 + 4 + 1 + 65 + in_out.len());
    out.extend_from_slice(&salt);
    out.extend_from_slice(&AES128GCM_RECORD_SIZE.to_be_bytes());
    out.push(as_public.len() as u8);
    out.extend_from_slice(as_public);
    out.extend_from_slice(&in_out);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::signature::ECDSA_P256_SHA256_FIXED;

    #[test]
    fn vapid_jwt_signs_and_verifies_with_p256_public_key() {
        let rng = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
        let kp = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng)
            .unwrap();
        let pub_bytes = kp.public_key().as_ref();
        assert_eq!(pub_bytes.len(), 65);
        assert_eq!(pub_bytes[0], 0x04);
        let pub_b64 = URL_SAFE_NO_PAD.encode(pub_bytes);

        let header = build_vapid_authorization(
            "https://fcm.googleapis.com/fcm/send/abc123",
            "mailto:ops@example.com",
            pkcs8.as_ref(),
            &pub_b64,
            &rng,
        )
        .unwrap();

        let rest = header.strip_prefix("vapid t=").unwrap();
        let (jwt, key_part) = rest.split_once(", k=").unwrap();
        assert_eq!(key_part, pub_b64);

        let parts: Vec<&str> = jwt.split('.').collect();
        assert_eq!(parts.len(), 3);
        let claims: serde_json::Value =
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[1]).unwrap()).unwrap();
        assert_eq!(claims["aud"], "https://fcm.googleapis.com");
        assert_eq!(claims["sub"], "mailto:ops@example.com");

        let sig = URL_SAFE_NO_PAD.decode(parts[2]).unwrap();
        assert_eq!(sig.len(), 64);
        let signing_input = format!("{}.{}", parts[0], parts[1]);
        let verifier = ring::signature::UnparsedPublicKey::new(&ECDSA_P256_SHA256_FIXED, pub_bytes);
        verifier.verify(signing_input.as_bytes(), &sig).unwrap();
    }

    #[test]
    fn aes128gcm_round_trip_decrypts_at_subscriber() {
        let rng = SystemRandom::new();
        // Simulate browser subscriber keypair + 16-byte auth secret
        let ua_priv = EphemeralPrivateKey::generate(&agreement::ECDH_P256, &rng).unwrap();
        let ua_pub_bytes = ua_priv.compute_public_key().unwrap();
        let ua_pub = ua_pub_bytes.as_ref();
        let mut auth_secret = [0u8; 16];
        rng.fill(&mut auth_secret).unwrap();

        let plaintext =
            br#"{"event":"job.approval_requested","title":"Approval Required","url":"/?job=123"}"#;
        let body = encrypt_aes128gcm(plaintext, ua_pub, &auth_secret, &rng).unwrap();

        // Parse RFC 8188 header at subscriber side
        let salt = &body[0..16];
        let rs = u32::from_be_bytes(body[16..20].try_into().unwrap());
        assert_eq!(rs, 4096);
        let idlen = body[20] as usize;
        assert_eq!(idlen, 65);
        let as_pub = &body[21..21 + idlen];
        let mut ciphertext = body[21 + idlen..].to_vec();

        // Subscriber derives the exact same shared secret, IKM, CEK, and NONCE
        let shared: Vec<u8> = agreement::agree_ephemeral(
            ua_priv,
            &UnparsedPublicKey::new(&agreement::ECDH_P256, as_pub),
            |s| s.to_vec(),
        )
        .unwrap();

        let prk_key = hkdf::Salt::new(hkdf::HKDF_SHA256, &auth_secret).extract(&shared);
        let mut key_info = Vec::new();
        key_info.extend_from_slice(b"WebPush: info\0");
        key_info.extend_from_slice(ua_pub);
        key_info.extend_from_slice(as_pub);
        let mut ikm = [0u8; 32];
        prk_key
            .expand(&[&key_info], HkdfLen(32))
            .unwrap()
            .fill(&mut ikm)
            .unwrap();

        let prk = hkdf::Salt::new(hkdf::HKDF_SHA256, salt).extract(&ikm);
        let mut cek = [0u8; 16];
        prk.expand(&[b"Content-Encoding: aes128gcm\0"], HkdfLen(16))
            .unwrap()
            .fill(&mut cek)
            .unwrap();
        let mut nonce = [0u8; 12];
        prk.expand(&[b"Content-Encoding: nonce\0"], HkdfLen(12))
            .unwrap()
            .fill(&mut nonce)
            .unwrap();

        let key = LessSafeKey::new(UnboundKey::new(&AES_128_GCM, &cek).unwrap());
        let decrypted = key
            .open_in_place(
                Nonce::assume_unique_for_key(nonce),
                Aad::empty(),
                &mut ciphertext,
            )
            .unwrap();
        assert_eq!(*decrypted.last().unwrap(), 0x02);
        assert_eq!(&decrypted[..decrypted.len() - 1], plaintext);
    }

    #[test]
    fn validates_push_endpoints_and_blocks_ssrf() {
        assert_eq!(
            validate_push_endpoint("https://fcm.googleapis.com/fcm/send/abc").unwrap(),
            "fcm.googleapis.com"
        );
        assert_eq!(
            validate_push_endpoint("https://web.push.apple.com/QABCD").unwrap(),
            "web.push.apple.com"
        );
        assert!(validate_push_endpoint("http://fcm.googleapis.com/send").is_err());
        assert!(validate_push_endpoint("https://127.0.0.1/push").is_err());
        assert!(validate_push_endpoint("https://169.254.169.254/latest/meta-data").is_err());
        assert!(validate_push_endpoint("https://localhost/push").is_err());
    }
}
