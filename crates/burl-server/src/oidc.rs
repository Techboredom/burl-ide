use crate::auth::generate_random_token;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use burl_core::{constant_time_eq, BurlError, Result, Role};
use chrono::Utc;
use ring::digest::{digest, SHA256};
use ring::signature::{
    RsaPublicKeyComponents, UnparsedPublicKey, ECDSA_P256_SHA256_FIXED, ECDSA_P384_SHA384_FIXED,
    RSA_PKCS1_2048_8192_SHA256, RSA_PKCS1_2048_8192_SHA384, RSA_PKCS1_2048_8192_SHA512,
};
use serde::Deserialize;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::RwLock;
use tracing::warn;

const DISCOVERY_CACHE_TTL: Duration = Duration::from_secs(900);
const JWKS_CACHE_TTL: Duration = Duration::from_secs(900);
const JWKS_FORCE_REFRESH_COOLDOWN: Duration = Duration::from_secs(30);
const PENDING_STATE_TTL: Duration = Duration::from_secs(600);
const MAX_PENDING_STATES: usize = 10_000;
const CLOCK_SKEW_SECS: i64 = 60;

#[derive(Debug, Clone)]
pub struct OidcConfig {
    pub issuer_url: String,
    pub client_id: String,
    pub client_secret: Option<String>,
    pub redirect_url: Option<String>,
    pub provider_name: String,
    pub scopes: String,
    pub group_claim: String,
    pub admin_groups: Vec<String>,
    pub operator_groups: Vec<String>,
    pub developer_groups: Vec<String>,
    pub approver_groups: Vec<String>,
    pub viewer_groups: Vec<String>,
    pub default_role: Role,
}

impl OidcConfig {
    pub fn has_group_mappings(&self) -> bool {
        !self.admin_groups.is_empty()
            || !self.operator_groups.is_empty()
            || !self.developer_groups.is_empty()
            || !self.approver_groups.is_empty()
            || !self.viewer_groups.is_empty()
    }

    /// Resolves the highest-privilege role matching the user's OIDC group claims.
    /// Returns `None` when no group rules are configured or none matched.
    pub fn resolve_role_from_groups(&self, groups: &[String]) -> Option<Role> {
        if !self.has_group_mappings() {
            return None;
        }
        let has_any = |configured: &[String]| -> bool {
            configured.iter().any(|cfg| {
                let c = cfg.trim();
                !c.is_empty() && groups.iter().any(|g| g.trim().eq_ignore_ascii_case(c))
            })
        };
        if has_any(&self.admin_groups) {
            Some(Role::Admin)
        } else if has_any(&self.operator_groups) {
            Some(Role::Operator)
        } else if has_any(&self.developer_groups) {
            Some(Role::Developer)
        } else if has_any(&self.approver_groups) {
            Some(Role::Approver)
        } else if has_any(&self.viewer_groups) {
            Some(Role::Viewer)
        } else {
            // When group mappings are configured and the user no longer belongs to any mapped
            // privileged group, explicitly downgrade back to default_role rather than leaving
            // stale privileges intact.
            Some(self.default_role)
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
struct DiscoveryDocument {
    issuer: String,
    authorization_endpoint: String,
    token_endpoint: String,
    jwks_uri: String,
    #[serde(default)]
    userinfo_endpoint: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct JwksDocument {
    keys: Vec<JwkKey>,
}

#[derive(Debug, Clone, Deserialize)]
struct JwkKey {
    kty: String,
    #[serde(default)]
    kid: Option<String>,
    #[serde(default)]
    alg: Option<String>,
    #[serde(default, rename = "use")]
    key_use: Option<String>,
    // RSA fields
    #[serde(default)]
    n: Option<String>,
    #[serde(default)]
    e: Option<String>,
    // EC fields
    #[serde(default)]
    crv: Option<String>,
    #[serde(default)]
    x: Option<String>,
    #[serde(default)]
    y: Option<String>,
}

#[derive(Debug, Deserialize)]
struct TokenResponse {
    id_token: Option<String>,
    access_token: Option<String>,
}

#[derive(Debug, Deserialize)]
struct JwtHeader {
    alg: String,
    #[serde(default)]
    kid: Option<String>,
}

struct PendingAuthState {
    code_verifier: String,
    nonce: String,
    redirect_uri: String,
    return_to: Option<String>,
    created_at: Instant,
}

#[derive(Debug, Clone)]
pub struct OidcUserClaims {
    pub issuer: String,
    pub subject: String,
    pub username: String,
    pub display_name: String,
    pub email: Option<String>,
    pub avatar_url: Option<String>,
    pub groups: Vec<String>,
    pub mapped_role: Option<Role>,
}

#[derive(Clone)]
pub struct OidcService {
    config: Arc<OidcConfig>,
    client: reqwest::Client,
    discovery_cache: Arc<RwLock<Option<(DiscoveryDocument, Instant)>>>,
    jwks_cache: Arc<RwLock<Option<(JwksDocument, Instant)>>>,
    last_jwks_force_refresh: Arc<RwLock<Option<Instant>>>,
    pending: Arc<RwLock<HashMap<String, PendingAuthState>>>,
}

fn is_loopback_http_issuer(issuer: &str) -> bool {
    reqwest::Url::parse(issuer)
        .ok()
        .is_some_and(|u| {
            u.scheme() == "http"
                && matches!(
                    u.host_str(),
                    Some("127.0.0.1") | Some("localhost") | Some("[::1]") | Some("::1")
                )
        })
}

fn validate_oidc_endpoint_url(label: &str, raw: &str, allow_http_loopback: bool) -> Result<()> {
    let url = reqwest::Url::parse(raw)
        .map_err(|e| BurlError::Unauthorized(format!("invalid OIDC {label} URL: {e}")))?;
    match url.scheme() {
        "https" => Ok(()),
        "http" if allow_http_loopback => Ok(()),
        _ => Err(BurlError::Unauthorized(format!(
            "OIDC {label} endpoint must use https://"
        ))),
    }
}

impl OidcService {
    pub fn new(config: OidcConfig) -> Self {
        burl_core::init_tls_provider();
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("failed to build OIDC HTTP client");
        Self {
            config: Arc::new(config),
            client,
            discovery_cache: Arc::new(RwLock::new(None)),
            jwks_cache: Arc::new(RwLock::new(None)),
            last_jwks_force_refresh: Arc::new(RwLock::new(None)),
            pending: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    pub fn config(&self) -> &OidcConfig {
        &self.config
    }

    async fn discovery(&self) -> Result<DiscoveryDocument> {
        {
            let cache = self.discovery_cache.read().await;
            if let Some((doc, ts)) = cache.as_ref() {
                if ts.elapsed() < DISCOVERY_CACHE_TTL {
                    return Ok(doc.clone());
                }
            }
        }
        let base = self.config.issuer_url.trim().trim_end_matches('/');
        let url = format!("{base}/.well-known/openid-configuration");
        let resp = self
            .client
            .get(&url)
            .send()
            .await
            .map_err(|e| BurlError::Unauthorized(format!("OIDC discovery failed: {e}")))?;
        if !resp.status().is_success() {
            return Err(BurlError::Unauthorized(format!(
                "OIDC discovery endpoint returned HTTP {}",
                resp.status()
            )));
        }
        let doc: DiscoveryDocument = resp
            .json()
            .await
            .map_err(|e| BurlError::Unauthorized(format!("invalid OIDC discovery JSON: {e}")))?;
        if doc.issuer.trim().trim_end_matches('/') != base {
            return Err(BurlError::Unauthorized(format!(
                "OIDC discovery issuer '{}' does not match configured issuer '{base}'",
                doc.issuer
            )));
        }
        let allow_http = is_loopback_http_issuer(base);
        validate_oidc_endpoint_url("authorization_endpoint", &doc.authorization_endpoint, allow_http)?;
        validate_oidc_endpoint_url("token_endpoint", &doc.token_endpoint, allow_http)?;
        validate_oidc_endpoint_url("jwks_uri", &doc.jwks_uri, allow_http)?;
        if let Some(ref ui) = doc.userinfo_endpoint {
            validate_oidc_endpoint_url("userinfo_endpoint", ui, allow_http)?;
        }
        *self.discovery_cache.write().await = Some((doc.clone(), Instant::now()));
        Ok(doc)
    }

    async fn fetch_jwks(&self, jwks_uri: &str, force_refresh: bool) -> Result<JwksDocument> {
        if force_refresh {
            let mut last = self.last_jwks_force_refresh.write().await;
            if let Some(prev) = *last {
                if prev.elapsed() < JWKS_FORCE_REFRESH_COOLDOWN {
                    let cache = self.jwks_cache.read().await;
                    if let Some((doc, _)) = cache.as_ref() {
                        return Ok(doc.clone());
                    }
                }
            }
            *last = Some(Instant::now());
        } else {
            let cache = self.jwks_cache.read().await;
            if let Some((doc, ts)) = cache.as_ref() {
                if ts.elapsed() < JWKS_CACHE_TTL {
                    return Ok(doc.clone());
                }
            }
        }
        let resp = self
            .client
            .get(jwks_uri)
            .send()
            .await
            .map_err(|e| BurlError::Unauthorized(format!("OIDC JWKS fetch failed: {e}")))?;
        if !resp.status().is_success() {
            return Err(BurlError::Unauthorized(format!(
                "OIDC JWKS endpoint returned HTTP {}",
                resp.status()
            )));
        }
        let doc: JwksDocument = resp
            .json()
            .await
            .map_err(|e| BurlError::Unauthorized(format!("invalid OIDC JWKS JSON: {e}")))?;
        *self.jwks_cache.write().await = Some((doc.clone(), Instant::now()));
        Ok(doc)
    }

    /// Starts an Authorization Code Flow with PKCE (`S256`) and returns `(authorize_url, state)`.
    pub async fn start_login(
        &self,
        redirect_uri: String,
        return_to: Option<String>,
    ) -> Result<(String, String)> {
        let doc = self.discovery().await?;
        let state = generate_random_token(24)?;
        let nonce = generate_random_token(24)?;
        let code_verifier = generate_random_token(48)?;
        let challenge_digest = digest(&SHA256, code_verifier.as_bytes());
        let code_challenge = URL_SAFE_NO_PAD.encode(challenge_digest.as_ref());

        {
            let mut pending = self.pending.write().await;
            pending.retain(|_, v| v.created_at.elapsed() < PENDING_STATE_TTL);
            if pending.len() >= MAX_PENDING_STATES {
                if let Some(oldest_key) = pending
                    .iter()
                    .min_by_key(|(_, v)| v.created_at)
                    .map(|(k, _)| k.clone())
                {
                    pending.remove(&oldest_key);
                }
            }
            pending.insert(
                state.clone(),
                PendingAuthState {
                    code_verifier,
                    nonce: nonce.clone(),
                    redirect_uri: redirect_uri.clone(),
                    return_to,
                    created_at: Instant::now(),
                },
            );
        }

        let mut url = reqwest::Url::parse(&doc.authorization_endpoint).map_err(|e| {
            BurlError::Unauthorized(format!("invalid OIDC authorization_endpoint: {e}"))
        })?;
        url.query_pairs_mut()
            .append_pair("response_type", "code")
            .append_pair("client_id", &self.config.client_id)
            .append_pair("redirect_uri", &redirect_uri)
            .append_pair("scope", &self.config.scopes)
            .append_pair("state", &state)
            .append_pair("nonce", &nonce)
            .append_pair("code_challenge", &code_challenge)
            .append_pair("code_challenge_method", "S256");

        Ok((url.to_string(), state))
    }

    /// Exchanges the callback authorization code, verifies the ID token signature & claims,
    /// and returns verified user claims plus the safe `return_to` path.
    pub async fn complete_callback(
        &self,
        code: &str,
        state: &str,
        state_cookie: Option<&str>,
    ) -> Result<(OidcUserClaims, Option<String>)> {
        let Some(cookie_val) = state_cookie else {
            return Err(BurlError::Unauthorized(
                "Missing OIDC state cookie; please retry sign-in".into(),
            ));
        };
        if !constant_time_eq(cookie_val.as_bytes(), state.as_bytes()) {
            return Err(BurlError::Unauthorized(
                "OIDC state mismatch; please retry sign-in".into(),
            ));
        }

        let pending_entry = {
            let mut map = self.pending.write().await;
            map.remove(state)
        };
        let Some(pending_entry) = pending_entry else {
            return Err(BurlError::Unauthorized(
                "OIDC login session expired or unknown; please retry sign-in".into(),
            ));
        };
        if pending_entry.created_at.elapsed() > PENDING_STATE_TTL {
            return Err(BurlError::Unauthorized(
                "OIDC login session expired; please retry sign-in".into(),
            ));
        }

        let doc = self.discovery().await?;

        let mut form: Vec<(&str, String)> = vec![
            ("grant_type", "authorization_code".to_string()),
            ("code", code.to_string()),
            ("redirect_uri", pending_entry.redirect_uri.clone()),
            ("client_id", self.config.client_id.clone()),
            ("code_verifier", pending_entry.code_verifier.clone()),
        ];
        if let Some(secret) = self
            .config
            .client_secret
            .as_deref()
            .filter(|s| !s.is_empty())
        {
            form.push(("client_secret", secret.to_string()));
        }

        let resp = self
            .client
            .post(&doc.token_endpoint)
            .form(&form)
            .send()
            .await
            .map_err(|e| BurlError::Unauthorized(format!("OIDC token exchange failed: {e}")))?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            warn!(%status, body = %body.chars().take(256).collect::<String>(), "OIDC token exchange rejected");
            return Err(BurlError::Unauthorized(format!(
                "OIDC token exchange failed with HTTP {status}"
            )));
        }

        let tok: TokenResponse = resp
            .json()
            .await
            .map_err(|e| BurlError::Unauthorized(format!("invalid OIDC token JSON: {e}")))?;

        let id_token = tok.id_token.ok_or_else(|| {
            BurlError::Unauthorized("OIDC provider did not return an id_token".into())
        })?;

        let mut claims = self
            .verify_id_token(&id_token, &doc, &pending_entry.nonce)
            .await?;

        // Optional UserInfo fallback when profile/groups claims are omitted from the ID token
        let needs_userinfo = claims.email.is_none()
            || (self.config.has_group_mappings() && claims.groups.is_empty());
        if needs_userinfo {
            if let (Some(userinfo_url), Some(access_token)) = (
                doc.userinfo_endpoint.as_deref(),
                tok.access_token.as_deref(),
            ) {
                if let Ok(ui_resp) = self
                    .client
                    .get(userinfo_url)
                    .bearer_auth(access_token)
                    .send()
                    .await
                {
                    if ui_resp.status().is_success() {
                        if let Ok(ui_json) = ui_resp.json::<Value>().await {
                            merge_userinfo_claims(&mut claims, &ui_json, &self.config.group_claim);
                        }
                    }
                }
            }
        }

        claims.mapped_role = self.config.resolve_role_from_groups(&claims.groups);
        Ok((claims, pending_entry.return_to))
    }

    async fn verify_id_token(
        &self,
        id_token: &str,
        doc: &DiscoveryDocument,
        expected_nonce: &str,
    ) -> Result<OidcUserClaims> {
        let parts: Vec<&str> = id_token.split('.').collect();
        if parts.len() != 3 {
            return Err(BurlError::Unauthorized(
                "malformed OIDC id_token JWT".into(),
            ));
        }
        let header_bytes = URL_SAFE_NO_PAD
            .decode(parts[0])
            .map_err(|e| BurlError::Unauthorized(format!("invalid JWT header base64: {e}")))?;
        let header: JwtHeader = serde_json::from_slice(&header_bytes)
            .map_err(|e| BurlError::Unauthorized(format!("invalid JWT header JSON: {e}")))?;

        let payload_bytes = URL_SAFE_NO_PAD
            .decode(parts[1])
            .map_err(|e| BurlError::Unauthorized(format!("invalid JWT payload base64: {e}")))?;
        let payload: Value = serde_json::from_slice(&payload_bytes)
            .map_err(|e| BurlError::Unauthorized(format!("invalid JWT payload JSON: {e}")))?;

        let signature_bytes = URL_SAFE_NO_PAD
            .decode(parts[2])
            .map_err(|e| BurlError::Unauthorized(format!("invalid JWT signature base64: {e}")))?;
        let signing_input = format!("{}.{}", parts[0], parts[1]);

        // Fetch JWKS (force-refresh once if `kid` is not yet cached)
        let mut jwks = self.fetch_jwks(&doc.jwks_uri, false).await?;
        if let Some(kid) = header.kid.as_deref() {
            if !jwks.keys.iter().any(|k| k.kid.as_deref() == Some(kid)) {
                jwks = self.fetch_jwks(&doc.jwks_uri, true).await?;
            }
        }

        verify_jwt_signature(
            &header,
            &jwks.keys,
            signing_input.as_bytes(),
            &signature_bytes,
        )?;

        // Standard OIDC claim validation
        let iss = payload
            .get("iss")
            .and_then(Value::as_str)
            .ok_or_else(|| BurlError::Unauthorized("id_token missing 'iss' claim".into()))?;
        let expected_iss = doc.issuer.trim_end_matches('/');
        if iss.trim_end_matches('/') != expected_iss {
            return Err(BurlError::Unauthorized(format!(
                "id_token issuer '{iss}' does not match '{expected_iss}'"
            )));
        }

        let (aud_ok, multi_aud) = match payload.get("aud") {
            Some(Value::String(s)) => (s == &self.config.client_id, false),
            Some(Value::Array(arr)) => (
                arr.iter()
                    .any(|v| v.as_str() == Some(self.config.client_id.as_str())),
                arr.len() > 1,
            ),
            _ => (false, false),
        };
        if !aud_ok {
            return Err(BurlError::Unauthorized(
                "id_token 'aud' claim does not match client_id".into(),
            ));
        }
        // OIDC Core 3.1.3.7: if multiple audiences exist, `azp` MUST be present and match client_id.
        if multi_aud {
            let azp = payload.get("azp").and_then(Value::as_str);
            if azp != Some(self.config.client_id.as_str()) {
                return Err(BurlError::Unauthorized(
                    "multi-audience id_token 'azp' claim missing or does not match client_id"
                        .into(),
                ));
            }
        } else if let Some(azp) = payload.get("azp").and_then(Value::as_str) {
            if azp != self.config.client_id.as_str() {
                return Err(BurlError::Unauthorized(
                    "id_token 'azp' claim does not match client_id".into(),
                ));
            }
        }

        let now = Utc::now().timestamp();
        let exp = payload
            .get("exp")
            .and_then(Value::as_i64)
            .ok_or_else(|| BurlError::Unauthorized("id_token missing 'exp' claim".into()))?;
        if now > exp + CLOCK_SKEW_SECS {
            return Err(BurlError::Unauthorized("id_token has expired".into()));
        }
        if let Some(nbf) = payload.get("nbf").and_then(Value::as_i64) {
            if now + CLOCK_SKEW_SECS < nbf {
                return Err(BurlError::Unauthorized("id_token is not yet valid".into()));
            }
        }

        let nonce = payload
            .get("nonce")
            .and_then(Value::as_str)
            .ok_or_else(|| BurlError::Unauthorized("id_token missing 'nonce' claim".into()))?;
        if !constant_time_eq(nonce.as_bytes(), expected_nonce.as_bytes()) {
            return Err(BurlError::Unauthorized("id_token 'nonce' mismatch".into()));
        }

        let subject = payload
            .get("sub")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| BurlError::Unauthorized("id_token missing 'sub' claim".into()))?
            .to_string();

        let email = payload
            .get("email")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);

        let preferred_username = payload
            .get("preferred_username")
            .or_else(|| payload.get("nickname"))
            .or_else(|| payload.get("email"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&subject)
            .to_string();

        let display_name = payload
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| preferred_username.clone());

        let avatar_url = payload
            .get("picture")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| s.starts_with("https://") || s.starts_with("http://"))
            .map(ToString::to_string);

        let groups = extract_string_list_claim(&payload, &self.config.group_claim);

        Ok(OidcUserClaims {
            issuer: expected_iss.to_string(),
            subject,
            username: preferred_username,
            display_name,
            email,
            avatar_url,
            groups,
            mapped_role: None,
        })
    }
}

fn extract_string_list_claim(payload: &Value, claim_name: &str) -> Vec<String> {
    let mut out = Vec::new();
    let trimmed = claim_name.trim();
    let keys: Vec<&str> = if trimmed.is_empty() || trimmed == "groups" {
        vec!["groups", "roles"]
    } else {
        vec![trimmed]
    };
    for key in keys {
        if let Some(val) = payload.get(key) {
            match val {
                Value::Array(arr) => {
                    for item in arr {
                        if let Some(s) = item.as_str() {
                            if !out.iter().any(|x| x == s) {
                                out.push(s.to_string());
                            }
                        }
                    }
                }
                Value::String(s) => {
                    for part in s.split([',', ' ']) {
                        let p = part.trim();
                        if !p.is_empty() && !out.iter().any(|x| x == p) {
                            out.push(p.to_string());
                        }
                    }
                }
                _ => {}
            }
        }
    }
    out
}

fn merge_userinfo_claims(claims: &mut OidcUserClaims, ui: &Value, group_claim: &str) {
    // OIDC Core 5.3.4: UserInfo sub MUST exactly match the ID token sub.
    let ui_sub = ui.get("sub").and_then(Value::as_str);
    if ui_sub != Some(claims.subject.as_str()) {
        warn!("ignoring OIDC UserInfo response whose 'sub' claim does not match id_token 'sub'");
        return;
    }
    if claims.email.is_none() {
        claims.email = ui
            .get("email")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
    }
    if claims.avatar_url.is_none() {
        claims.avatar_url = ui
            .get("picture")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| s.starts_with("https://") || s.starts_with("http://"))
            .map(ToString::to_string);
    }
    for g in extract_string_list_claim(ui, group_claim) {
        if !claims.groups.iter().any(|x| x == &g) {
            claims.groups.push(g);
        }
    }
}

fn verify_jwt_signature(
    header: &JwtHeader,
    keys: &[JwkKey],
    signing_input: &[u8],
    signature: &[u8],
) -> Result<()> {
    let candidates: Vec<&JwkKey> = keys
        .iter()
        .filter(|k| {
            if let Some(u) = k.key_use.as_deref() {
                if u != "sig" {
                    return false;
                }
            }
            if let Some(kid) = header.kid.as_deref() {
                if k.kid.as_deref() != Some(kid) {
                    return false;
                }
            }
            if let Some(alg) = k.alg.as_deref() {
                if alg != header.alg {
                    return false;
                }
            }
            true
        })
        .collect();

    if candidates.is_empty() {
        return Err(BurlError::Unauthorized(format!(
            "no matching JWK found for alg='{}' kid={:?}",
            header.alg, header.kid
        )));
    }

    for jwk in candidates {
        let ok = match header.alg.as_str() {
            "RS256" => verify_rsa(jwk, &RSA_PKCS1_2048_8192_SHA256, signing_input, signature),
            "RS384" => verify_rsa(jwk, &RSA_PKCS1_2048_8192_SHA384, signing_input, signature),
            "RS512" => verify_rsa(jwk, &RSA_PKCS1_2048_8192_SHA512, signing_input, signature),
            "ES256" => verify_ec(
                jwk,
                "P-256",
                32,
                &ECDSA_P256_SHA256_FIXED,
                signing_input,
                signature,
            ),
            "ES384" => verify_ec(
                jwk,
                "P-384",
                48,
                &ECDSA_P384_SHA384_FIXED,
                signing_input,
                signature,
            ),
            other => {
                return Err(BurlError::Unauthorized(format!(
                    "unsupported OIDC JWT alg '{other}'"
                )));
            }
        };
        if ok {
            return Ok(());
        }
    }

    Err(BurlError::Unauthorized(
        "OIDC id_token signature verification failed".into(),
    ))
}

fn verify_rsa(
    jwk: &JwkKey,
    alg: &'static ring::signature::RsaParameters,
    message: &[u8],
    signature: &[u8],
) -> bool {
    if jwk.kty != "RSA" {
        return false;
    }
    let (Some(n_b64), Some(e_b64)) = (jwk.n.as_deref(), jwk.e.as_deref()) else {
        return false;
    };
    let (Ok(n), Ok(e)) = (URL_SAFE_NO_PAD.decode(n_b64), URL_SAFE_NO_PAD.decode(e_b64)) else {
        return false;
    };
    RsaPublicKeyComponents { n, e }
        .verify(alg, message, signature)
        .is_ok()
}

fn verify_ec(
    jwk: &JwkKey,
    expected_crv: &str,
    coord_len: usize,
    alg: &'static ring::signature::EcdsaVerificationAlgorithm,
    message: &[u8],
    signature: &[u8],
) -> bool {
    if jwk.kty != "EC" || jwk.crv.as_deref() != Some(expected_crv) {
        return false;
    }
    let (Some(x_b64), Some(y_b64)) = (jwk.x.as_deref(), jwk.y.as_deref()) else {
        return false;
    };
    let (Ok(x), Ok(y)) = (URL_SAFE_NO_PAD.decode(x_b64), URL_SAFE_NO_PAD.decode(y_b64)) else {
        return false;
    };
    if x.len() != coord_len || y.len() != coord_len {
        return false;
    }
    let mut uncompressed = Vec::with_capacity(1 + coord_len * 2);
    uncompressed.push(0x04);
    uncompressed.extend_from_slice(&x);
    uncompressed.extend_from_slice(&y);
    UnparsedPublicKey::new(alg, uncompressed)
        .verify(message, signature)
        .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::extract::State;
    use axum::routing::{get, post};
    use axum::{Form, Json, Router};
    use ring::rand::SystemRandom;
    use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_FIXED_SIGNING};
    use serde_json::json;

    #[derive(Clone)]
    struct MockIdpState {
        issuer: String,
        jwk: Value,
        pkcs8: Vec<u8>,
        expected_nonce: Arc<RwLock<String>>,
    }

    #[tokio::test]
    async fn oidc_pkce_discovery_token_exchange_and_es256_jwks_verification_works() {
        let rng = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng)
            .unwrap()
            .as_ref()
            .to_vec();
        let key_pair =
            EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &pkcs8, &rng).unwrap();
        let pub_bytes = key_pair.public_key().as_ref();
        assert_eq!(pub_bytes.len(), 65);
        assert_eq!(pub_bytes[0], 0x04);
        let x = URL_SAFE_NO_PAD.encode(&pub_bytes[1..33]);
        let y = URL_SAFE_NO_PAD.encode(&pub_bytes[33..65]);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let issuer = format!("http://{addr}");

        let idp_state = MockIdpState {
            issuer: issuer.clone(),
            jwk: json!({
                "kty": "EC",
                "crv": "P-256",
                "kid": "test-es256-1",
                "use": "sig",
                "alg": "ES256",
                "x": x,
                "y": y,
            }),
            pkcs8,
            expected_nonce: Arc::new(RwLock::new(String::new())),
        };

        let app =
            Router::new()
                .route(
                    "/.well-known/openid-configuration",
                    get(|State(st): State<MockIdpState>| async move {
                        Json(json!({
                            "issuer": st.issuer,
                            "authorization_endpoint": format!("{}/authorize", st.issuer),
                            "token_endpoint": format!("{}/token", st.issuer),
                            "jwks_uri": format!("{}/jwks", st.issuer),
                        }))
                    }),
                )
                .route(
                    "/jwks",
                    get(|State(st): State<MockIdpState>| async move {
                        Json(json!({ "keys": [st.jwk] }))
                    }),
                )
                .route(
                    "/token",
                    post(
                        |State(st): State<MockIdpState>,
                         Form(form): Form<HashMap<String, String>>| async move {
                            assert_eq!(form.get("code").map(String::as_str), Some("auth-code-123"));
                            assert!(form.contains_key("code_verifier"));
                            let nonce = st.expected_nonce.read().await.clone();
                            let header_b64 = URL_SAFE_NO_PAD.encode(
                                serde_json::to_vec(&json!({
                                    "alg": "ES256",
                                    "typ": "JWT",
                                    "kid": "test-es256-1"
                                }))
                                .unwrap(),
                            );
                            let now = Utc::now().timestamp();
                            let payload_b64 = URL_SAFE_NO_PAD.encode(
                                serde_json::to_vec(&json!({
                                    "iss": st.issuer,
                                    "sub": "oidc-user-42",
                                    "aud": "burl-test-client",
                                    "exp": now + 300,
                                    "iat": now,
                                    "nonce": nonce,
                                    "preferred_username": "alice",
                                    "name": "Alice Engineer",
                                    "email": "alice@corp.example",
                                    "groups": ["eng-developers", "burl-admins"]
                                }))
                                .unwrap(),
                            );
                            let signing_input = format!("{header_b64}.{payload_b64}");
                            let rng = SystemRandom::new();
                            let kp = EcdsaKeyPair::from_pkcs8(
                                &ECDSA_P256_SHA256_FIXED_SIGNING,
                                &st.pkcs8,
                                &rng,
                            )
                            .unwrap();
                            let sig = kp.sign(&rng, signing_input.as_bytes()).unwrap();
                            let jwt =
                                format!("{signing_input}.{}", URL_SAFE_NO_PAD.encode(sig.as_ref()));
                            Json(json!({
                                "access_token": "mock-access-token",
                                "token_type": "Bearer",
                                "id_token": jwt,
                            }))
                        },
                    ),
                )
                .with_state(idp_state.clone());

        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let svc = OidcService::new(OidcConfig {
            issuer_url: issuer.clone(),
            client_id: "burl-test-client".into(),
            client_secret: Some("super-secret".into()),
            redirect_url: None,
            provider_name: "Corp SSO".into(),
            scopes: "openid profile email groups".into(),
            group_claim: "groups".into(),
            admin_groups: vec!["burl-admins".into()],
            operator_groups: vec![],
            developer_groups: vec!["eng-developers".into()],
            approver_groups: vec![],
            viewer_groups: vec![],
            default_role: Role::Viewer,
        });

        let (auth_url, state) = svc
            .start_login(
                "http://localhost:3080/api/v1/auth/oidc/callback".into(),
                Some("/".into()),
            )
            .await
            .unwrap();

        let parsed = reqwest::Url::parse(&auth_url).unwrap();
        let mut nonce = String::new();
        for (k, v) in parsed.query_pairs() {
            if k == "nonce" {
                nonce = v.to_string();
            }
        }
        assert!(!nonce.is_empty());
        *idp_state.expected_nonce.write().await = nonce;

        // Wrong state cookie must fail
        assert!(svc
            .complete_callback("auth-code-123", &state, Some("wrong-cookie"))
            .await
            .is_err());

        // Valid callback succeeds and maps admin group -> Role::Admin
        let (claims, return_to) = svc
            .complete_callback("auth-code-123", &state, Some(&state))
            .await
            .unwrap();
        assert_eq!(claims.subject, "oidc-user-42");
        assert_eq!(claims.username, "alice");
        assert_eq!(claims.display_name, "Alice Engineer");
        assert_eq!(claims.email.as_deref(), Some("alice@corp.example"));
        assert_eq!(claims.mapped_role, Some(Role::Admin));
        assert_eq!(return_to.as_deref(), Some("/"));

        server.abort();
    }
}
