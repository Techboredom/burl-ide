use burl_core::{BurlError, Result, Role};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, RootCertStore, SignatureScheme};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::TcpStream;
use tokio_rustls::client::TlsStream;
use tokio_rustls::TlsConnector;
use tracing::{debug, warn};

const LDAP_STARTTLS_OID: &str = "1.3.6.1.4.1.1466.20037";
const MAX_LDAP_MESSAGE_BYTES: usize = 2 * 1024 * 1024;
const LDAP_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const LDAP_OP_TIMEOUT: Duration = Duration::from_secs(15);

fn default_user_filter() -> String {
    "(&(objectClass=person)(|(uid={username})(sAMAccountName={username})(mail={username})))"
        .to_string()
}

fn default_username_attr() -> String {
    "uid".to_string()
}

fn default_display_name_attr() -> String {
    "cn".to_string()
}

fn default_email_attr() -> String {
    "mail".to_string()
}

fn default_group_attr() -> String {
    "memberOf".to_string()
}

fn default_group_filter() -> String {
    "(|(member={dn})(uniqueMember={dn})(memberUid={username}))".to_string()
}

fn default_ldap_role() -> Role {
    Role::Developer
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LdapConfig {
    #[serde(default)]
    pub enabled: bool,
    /// LDAP server URL, e.g. `ldaps://ldap.example.com:636` or `ldap://ldap.example.com:389`.
    #[serde(default)]
    pub url: String,
    /// Upgrade a plain `ldap://` connection using RFC 4511 StartTLS.
    #[serde(default)]
    pub start_tls: bool,
    /// Skip TLS certificate verification (only for lab/self-signed servers without CA PEM).
    #[serde(default)]
    pub insecure_skip_verify: bool,
    /// Optional PEM-encoded CA certificate bundle trusted for `ldaps://` / StartTLS.
    #[serde(default)]
    pub ca_cert_pem: Option<String>,
    /// Optional service bind DN for searching user entries (leave blank for anonymous search or direct bind).
    #[serde(default)]
    pub bind_dn: Option<String>,
    /// Optional service bind password (stored encrypted in Settings, stripped from child envs).
    #[serde(default)]
    pub bind_password: Option<String>,
    /// Base DN for searching users (e.g. `ou=people,dc=example,dc=com`).
    #[serde(default)]
    pub user_base_dn: String,
    /// RFC 4515 user search filter (`{username}` is safely escaped before substitution).
    #[serde(default = "default_user_filter")]
    pub user_filter: String,
    /// Optional direct-bind DN template (e.g. `uid={username},ou=people,dc=example,dc=com` or `{username}@corp.local`).
    /// When set and `user_base_dn` is empty, binds directly without an initial service-account search.
    #[serde(default)]
    pub user_dn_template: Option<String>,
    #[serde(default = "default_username_attr")]
    pub username_attr: String,
    #[serde(default = "default_display_name_attr")]
    pub display_name_attr: String,
    #[serde(default = "default_email_attr")]
    pub email_attr: String,
    #[serde(default = "default_group_attr")]
    pub group_attr: String,
    /// Optional separate group search base DN (for directories without `memberOf`, e.g. OpenLDAP / LLDAP).
    #[serde(default)]
    pub group_base_dn: Option<String>,
    /// Optional group search filter (`{dn}` and `{username}` are safely escaped).
    #[serde(default = "default_group_filter")]
    pub group_filter: String,
    #[serde(default)]
    pub admin_groups: Vec<String>,
    #[serde(default)]
    pub operator_groups: Vec<String>,
    #[serde(default)]
    pub developer_groups: Vec<String>,
    #[serde(default)]
    pub approver_groups: Vec<String>,
    #[serde(default)]
    pub viewer_groups: Vec<String>,
    #[serde(default = "default_ldap_role")]
    pub default_role: Role,
}

impl Default for LdapConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            url: String::new(),
            start_tls: false,
            insecure_skip_verify: false,
            ca_cert_pem: None,
            bind_dn: None,
            bind_password: None,
            user_base_dn: String::new(),
            user_filter: default_user_filter(),
            user_dn_template: None,
            username_attr: default_username_attr(),
            display_name_attr: default_display_name_attr(),
            email_attr: default_email_attr(),
            group_attr: default_group_attr(),
            group_base_dn: None,
            group_filter: default_group_filter(),
            admin_groups: Vec::new(),
            operator_groups: Vec::new(),
            developer_groups: Vec::new(),
            approver_groups: Vec::new(),
            viewer_groups: Vec::new(),
            default_role: Role::Developer,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LdapConfigPublic {
    pub enabled: bool,
    pub source: String,
    pub url: String,
    pub start_tls: bool,
    pub insecure_skip_verify: bool,
    pub has_ca_cert: bool,
    pub bind_dn: Option<String>,
    pub has_bind_password: bool,
    pub user_base_dn: String,
    pub user_filter: String,
    pub user_dn_template: Option<String>,
    pub username_attr: String,
    pub display_name_attr: String,
    pub email_attr: String,
    pub group_attr: String,
    pub group_base_dn: Option<String>,
    pub group_filter: String,
    pub admin_groups: Vec<String>,
    pub operator_groups: Vec<String>,
    pub developer_groups: Vec<String>,
    pub approver_groups: Vec<String>,
    pub viewer_groups: Vec<String>,
    pub default_role: Role,
}

impl LdapConfig {
    pub fn to_public(&self, source: &str) -> LdapConfigPublic {
        LdapConfigPublic {
            enabled: self.enabled,
            source: source.to_string(),
            url: self.url.clone(),
            start_tls: self.start_tls,
            insecure_skip_verify: self.insecure_skip_verify,
            has_ca_cert: self
                .ca_cert_pem
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty()),
            bind_dn: self.bind_dn.clone(),
            has_bind_password: self
                .bind_password
                .as_deref()
                .is_some_and(|s| !s.is_empty()),
            user_base_dn: self.user_base_dn.clone(),
            user_filter: self.user_filter.clone(),
            user_dn_template: self.user_dn_template.clone(),
            username_attr: self.username_attr.clone(),
            display_name_attr: self.display_name_attr.clone(),
            email_attr: self.email_attr.clone(),
            group_attr: self.group_attr.clone(),
            group_base_dn: self.group_base_dn.clone(),
            group_filter: self.group_filter.clone(),
            admin_groups: self.admin_groups.clone(),
            operator_groups: self.operator_groups.clone(),
            developer_groups: self.developer_groups.clone(),
            approver_groups: self.approver_groups.clone(),
            viewer_groups: self.viewer_groups.clone(),
            default_role: self.default_role,
        }
    }

    pub fn is_usable(&self) -> bool {
        self.enabled
            && !self.url.trim().is_empty()
            && (!self.user_base_dn.trim().is_empty()
                || self
                    .user_dn_template
                    .as_deref()
                    .is_some_and(|s| !s.trim().is_empty()))
    }

    pub fn has_group_mappings(&self) -> bool {
        !self.admin_groups.is_empty()
            || !self.operator_groups.is_empty()
            || !self.developer_groups.is_empty()
            || !self.approver_groups.is_empty()
            || !self.viewer_groups.is_empty()
    }

    /// Resolves the highest-privilege role matching the user's LDAP groups.
    /// Matches both full group DNs and short leading RDN values (e.g. `cn=burl-admins,...` matches `burl-admins`).
    pub fn resolve_role_from_groups(&self, groups: &[String]) -> Option<Role> {
        if !self.has_group_mappings() {
            return None;
        }
        let matches_any = |configured: &[String]| -> bool {
            configured.iter().any(|cfg| {
                let target = cfg.trim();
                if target.is_empty() {
                    return false;
                }
                groups.iter().any(|g| ldap_group_matches(g, target))
            })
        };
        if matches_any(&self.admin_groups) {
            Some(Role::Admin)
        } else if matches_any(&self.operator_groups) {
            Some(Role::Operator)
        } else if matches_any(&self.developer_groups) {
            Some(Role::Developer)
        } else if matches_any(&self.approver_groups) {
            Some(Role::Approver)
        } else if matches_any(&self.viewer_groups) {
            Some(Role::Viewer)
        } else {
            Some(self.default_role)
        }
    }
}

/// Checks if an LDAP group value (full DN like `cn=Admins,ou=groups,dc=example,dc=com` or short name `Admins`)
/// matches a configured group rule (either full DN or short CN/name).
pub fn ldap_group_matches(group_value: &str, configured: &str) -> bool {
    let g = group_value.trim();
    let c = configured.trim();
    if g.eq_ignore_ascii_case(c) {
        return true;
    }
    if let Some(short) = extract_first_rdn_value(g) {
        if short.eq_ignore_ascii_case(c) {
            return true;
        }
    }
    false
}

fn extract_first_rdn_value(dn: &str) -> Option<&str> {
    let first_rdn = dn.split(',').next()?.trim();
    let (_attr, val) = first_rdn.split_once('=')?;
    let trimmed = val.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}

#[derive(Debug, Clone)]
pub struct LdapAuthenticatedUser {
    pub dn: String,
    pub username: String,
    pub display_name: String,
    pub email: Option<String>,
    pub groups: Vec<String>,
    pub mapped_role: Option<Role>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LdapTestResult {
    pub ok: bool,
    pub latency_ms: u64,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_dn: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(default)]
    pub groups: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mapped_role: Option<Role>,
}

/// Escapes a value for safe interpolation into an RFC 4515 LDAP search filter.
pub fn escape_ldap_filter_value(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 8);
    for b in input.as_bytes() {
        match *b {
            b'\\' => out.push_str("\\5c"),
            b'*' => out.push_str("\\2a"),
            b'(' => out.push_str("\\28"),
            b')' => out.push_str("\\29"),
            0x00 => out.push_str("\\00"),
            _ if b.is_ascii() => out.push(*b as char),
            _ => out.push_str(&format!("\\{:02x}", b)),
        }
    }
    out
}

/// Escapes a value for safe interpolation into an RFC 4514 LDAP Distinguished Name.
pub fn escape_ldap_dn_value(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 8);
    let chars: Vec<char> = input.chars().collect();
    for (idx, &ch) in chars.iter().enumerate() {
        let is_first = idx == 0;
        let is_last = idx + 1 == chars.len();
        match ch {
            '\\' | ',' | '+' | '"' | '<' | '>' | ';' | '=' => {
                out.push('\\');
                out.push(ch);
            }
            '#' if is_first => {
                out.push('\\');
                out.push(ch);
            }
            ' ' if is_first || is_last => {
                out.push('\\');
                out.push(' ');
            }
            '\0' => out.push_str("\\00"),
            _ => out.push(ch),
        }
    }
    out
}

/// Authenticates a user against the configured LDAP directory.
pub async fn authenticate_ldap(
    cfg: &LdapConfig,
    username_input: &str,
    password: &str,
) -> Result<LdapAuthenticatedUser> {
    if !cfg.is_usable() {
        return Err(BurlError::InvalidState(
            "LDAP authentication is not configured".to_string(),
        ));
    }
    let username_clean = username_input.trim();
    if username_clean.is_empty() || password.is_empty() {
        return Err(BurlError::Unauthorized(
            "username and password are required".to_string(),
        ));
    }
    if username_clean.len() > 256 || password.len() > 256 || username_clean.contains('\0') {
        return Err(BurlError::Unauthorized(
            "invalid credentials".to_string(),
        ));
    }

    tokio::time::timeout(LDAP_OP_TIMEOUT, authenticate_ldap_inner(cfg, username_clean, password))
        .await
        .map_err(|_| BurlError::Agent("LDAP authentication timed out".to_string()))?
}

/// Tests LDAP connectivity, TLS, service bind, and optional user + group resolution.
pub async fn test_ldap_connection(
    cfg: &LdapConfig,
    test_username: Option<&str>,
) -> LdapTestResult {
    let started = Instant::now();
    let res = tokio::time::timeout(
        LDAP_OP_TIMEOUT,
        test_ldap_connection_inner(cfg, test_username),
    )
    .await;
    let latency_ms = started.elapsed().as_millis() as u64;
    match res {
        Ok(Ok(mut r)) => {
            r.latency_ms = latency_ms;
            r
        }
        Ok(Err(e)) => LdapTestResult {
            ok: false,
            latency_ms,
            message: e.to_string(),
            user_dn: None,
            username: None,
            display_name: None,
            email: None,
            groups: Vec::new(),
            mapped_role: None,
        },
        Err(_) => LdapTestResult {
            ok: false,
            latency_ms,
            message: "LDAP connection test timed out".to_string(),
            user_dn: None,
            username: None,
            display_name: None,
            email: None,
            groups: Vec::new(),
            mapped_role: None,
        },
    }
}

async fn test_ldap_connection_inner(
    cfg: &LdapConfig,
    test_username: Option<&str>,
) -> Result<LdapTestResult> {
    let mut client = LdapClient::connect(cfg).await?;

    if let Some(bind_dn) = cfg.bind_dn.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        client
            .simple_bind(bind_dn, cfg.bind_password.as_deref().unwrap_or(""))
            .await
            .map_err(|e| BurlError::Unauthorized(format!("service bind failed: {e}")))?;
    }

    let lookup_user = test_username.map(str::trim).filter(|s| !s.is_empty());
    if let Some(uname) = lookup_user {
        if cfg.user_base_dn.trim().is_empty() {
            let tmpl = cfg
                .user_dn_template
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    BurlError::InvalidRequest(
                        "configure user_base_dn or user_dn_template to test user lookup"
                            .to_string(),
                    )
                })?;
            let dn = render_dn_template(tmpl, uname);
            let _ = client.unbind().await;
            return Ok(LdapTestResult {
                ok: true,
                latency_ms: 0,
                message: format!("Connected to LDAP server; direct bind DN would be '{dn}'"),
                user_dn: Some(dn),
                username: Some(uname.to_string()),
                display_name: None,
                email: None,
                groups: Vec::new(),
                mapped_role: Some(cfg.default_role),
            });
        }

        let entry = search_user_entry(&mut client, cfg, uname).await?;
        let groups = collect_user_groups(&mut client, cfg, &entry, uname).await;
        let mapped_role = cfg.resolve_role_from_groups(&groups).or(Some(cfg.default_role));
        let resolved_username = entry
            .first_attr(&cfg.username_attr)
            .unwrap_or(uname)
            .to_string();
        let display_name = entry
            .first_attr(&cfg.display_name_attr)
            .unwrap_or(&resolved_username)
            .to_string();
        let email = entry.first_attr(&cfg.email_attr).map(ToString::to_string);
        let _ = client.unbind().await;
        return Ok(LdapTestResult {
            ok: true,
            latency_ms: 0,
            message: format!("Connected and resolved user '{}'", entry.dn),
            user_dn: Some(entry.dn),
            username: Some(resolved_username),
            display_name: Some(display_name),
            email,
            groups,
            mapped_role,
        });
    }

    let _ = client.unbind().await;
    Ok(LdapTestResult {
        ok: true,
        latency_ms: 0,
        message: "Connected and bound to LDAP directory successfully".to_string(),
        user_dn: None,
        username: None,
        display_name: None,
        email: None,
        groups: Vec::new(),
        mapped_role: None,
    })
}

async fn authenticate_ldap_inner(
    cfg: &LdapConfig,
    username_input: &str,
    password: &str,
) -> Result<LdapAuthenticatedUser> {
    let mut client = LdapClient::connect(cfg).await?;

    let has_search_base = !cfg.user_base_dn.trim().is_empty();
    let dn_template = cfg
        .user_dn_template
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let (user_dn, entry_opt) = if has_search_base {
        // 1. Optional service-account bind (or anonymous if bind_dn unset)
        if let Some(bind_dn) = cfg.bind_dn.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            client
                .simple_bind(bind_dn, cfg.bind_password.as_deref().unwrap_or(""))
                .await
                .map_err(|e| {
                    warn!(error = %e, "LDAP service bind failed");
                    BurlError::Unauthorized("LDAP authentication failed".to_string())
                })?;
        }
        // 2. Search for user entry
        let entry = search_user_entry(&mut client, cfg, username_input).await?;
        let dn = entry.dn.clone();
        // 3. Re-bind as the user to verify password
        client.simple_bind(&dn, password).await.map_err(|e| {
            debug!(dn = %dn, error = %e, "LDAP user bind rejected");
            BurlError::Unauthorized("invalid username or password".to_string())
        })?;
        (dn, Some(entry))
    } else if let Some(tmpl) = dn_template {
        let dn = render_dn_template(tmpl, username_input);
        client.simple_bind(&dn, password).await.map_err(|e| {
            debug!(dn = %dn, error = %e, "LDAP direct bind rejected");
            BurlError::Unauthorized("invalid username or password".to_string())
        })?;
        (dn, None)
    } else {
        return Err(BurlError::InvalidState(
            "LDAP requires user_base_dn or user_dn_template".to_string(),
        ));
    };

    // 4. Collect groups (from user's memberOf attribute + optional secondary group search)
    let mut groups = Vec::new();
    let (username, display_name, email) = if let Some(ref entry) = entry_opt {
        let uname = entry
            .first_attr(&cfg.username_attr)
            .unwrap_or(username_input)
            .to_string();
        let dname = entry
            .first_attr(&cfg.display_name_attr)
            .unwrap_or(&uname)
            .to_string();
        let mail = entry.first_attr(&cfg.email_attr).map(ToString::to_string);

        // If a separate group search is configured and a service bind account is available,
        // re-bind as the service account if needed so group reads succeed even when users
        // cannot browse ou=groups themselves.
        if cfg
            .group_base_dn
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
        {
            if let Some(bind_dn) = cfg.bind_dn.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                let _ = client
                    .simple_bind(bind_dn, cfg.bind_password.as_deref().unwrap_or(""))
                    .await;
            }
        }
        groups = collect_user_groups(&mut client, cfg, entry, &uname).await;
        (uname, dname, mail)
    } else {
        (username_input.to_string(), username_input.to_string(), None)
    };

    let mapped_role = cfg.resolve_role_from_groups(&groups);
    let _ = client.unbind().await;

    Ok(LdapAuthenticatedUser {
        dn: user_dn,
        username,
        display_name,
        email,
        groups,
        mapped_role,
    })
}

fn render_dn_template(template: &str, username: &str) -> String {
    if template.contains('=') {
        template.replace("{username}", &escape_ldap_dn_value(username))
    } else {
        // UPN-style template like `{username}@corp.example.com`
        template.replace("{username}", username)
    }
}

async fn search_user_entry(
    client: &mut LdapClient,
    cfg: &LdapConfig,
    username_input: &str,
) -> Result<LdapEntry> {
    let escaped = escape_ldap_filter_value(username_input);
    let filter_str = cfg.user_filter.replace("{username}", &escaped);
    let attrs = vec![
        cfg.username_attr.clone(),
        cfg.display_name_attr.clone(),
        cfg.email_attr.clone(),
        cfg.group_attr.clone(),
        "cn".to_string(),
        "displayName".to_string(),
        "sAMAccountName".to_string(),
    ];
    let entries = client.search(&cfg.user_base_dn, &filter_str, &attrs, 5).await?;
    if entries.is_empty() {
        return Err(BurlError::Unauthorized(
            "invalid username or password".to_string(),
        ));
    }
    if entries.len() > 1 {
        return Err(BurlError::Unauthorized(
            "multiple LDAP entries matched username; refine user filter".to_string(),
        ));
    }
    Ok(entries.into_iter().next().unwrap())
}

async fn collect_user_groups(
    client: &mut LdapClient,
    cfg: &LdapConfig,
    entry: &LdapEntry,
    username: &str,
) -> Vec<String> {
    let mut groups: Vec<String> = entry.attr_values(&cfg.group_attr);
    if let Some(group_base) = cfg
        .group_base_dn
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let filter_tmpl = if cfg.group_filter.trim().is_empty() {
            default_group_filter()
        } else {
            cfg.group_filter.clone()
        };
        let filter = filter_tmpl
            .replace("{dn}", &escape_ldap_filter_value(&entry.dn))
            .replace("{username}", &escape_ldap_filter_value(username));
        match client
            .search(group_base, &filter, &["cn".to_string()], 200)
            .await
        {
            Ok(found) => {
                for g_entry in found {
                    if !g_entry.dn.is_empty() && !groups.contains(&g_entry.dn) {
                        groups.push(g_entry.dn.clone());
                    }
                    if let Some(cn) = g_entry.first_attr("cn") {
                        if !groups.iter().any(|x| x.eq_ignore_ascii_case(cn)) {
                            groups.push(cn.to_string());
                        }
                    }
                }
            }
            Err(e) => {
                warn!(error = %e, group_base = %group_base, "LDAP group search failed");
            }
        }
    }
    groups
}

// ---------------------------------------------------------------------------
// Transport (TCP / LDAPS / StartTLS)
// ---------------------------------------------------------------------------

enum LdapStream {
    Plain(TcpStream),
    Tls(Box<TlsStream<TcpStream>>),
}

impl AsyncRead for LdapStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_read(cx, buf),
            Self::Tls(s) => Pin::new(s.as_mut()).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for LdapStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_write(cx, buf),
            Self::Tls(s) => Pin::new(s.as_mut()).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_flush(cx),
            Self::Tls(s) => Pin::new(s.as_mut()).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_shutdown(cx),
            Self::Tls(s) => Pin::new(s.as_mut()).poll_shutdown(cx),
        }
    }
}

#[derive(Debug)]
struct ParsedLdapUrl {
    host: String,
    port: u16,
    use_ldaps: bool,
}

fn parse_ldap_url(raw: &str) -> Result<ParsedLdapUrl> {
    let trimmed = raw.trim();
    let (use_ldaps, rest) = if let Some(r) = trimmed.strip_prefix("ldaps://") {
        (true, r)
    } else if let Some(r) = trimmed.strip_prefix("ldap://") {
        (false, r)
    } else {
        return Err(BurlError::InvalidRequest(
            "LDAP URL must start with ldap:// or ldaps://".to_string(),
        ));
    };
    let authority = rest.split('/').next().unwrap_or("").trim();
    if authority.is_empty() {
        return Err(BurlError::InvalidRequest(
            "LDAP URL is missing hostname".to_string(),
        ));
    }
    let default_port = if use_ldaps { 636 } else { 389 };
    let (host, port) = if let Some(bracketed) = authority.strip_prefix('[') {
        let (h, after) = bracketed
            .split_once(']')
            .ok_or_else(|| BurlError::InvalidRequest("invalid IPv6 host in LDAP URL".into()))?;
        let port = if let Some(p_str) = after.strip_prefix(':') {
            p_str
                .parse::<u16>()
                .map_err(|_| BurlError::InvalidRequest("invalid port in LDAP URL".into()))?
        } else {
            default_port
        };
        (h.to_string(), port)
    } else if let Some((h, p_str)) = authority.rsplit_once(':') {
        let port = p_str
            .parse::<u16>()
            .map_err(|_| BurlError::InvalidRequest("invalid port in LDAP URL".into()))?;
        (h.to_string(), port)
    } else {
        (authority.to_string(), default_port)
    };
    if host.is_empty() {
        return Err(BurlError::InvalidRequest(
            "LDAP URL hostname cannot be empty".to_string(),
        ));
    }
    Ok(ParsedLdapUrl {
        host,
        port,
        use_ldaps,
    })
}

#[derive(Debug)]
struct InsecureSkipCertVerifier;

impl ServerCertVerifier for InsecureSkipCertVerifier {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![
            SignatureScheme::RSA_PKCS1_SHA256,
            SignatureScheme::RSA_PKCS1_SHA384,
            SignatureScheme::RSA_PKCS1_SHA512,
            SignatureScheme::ECDSA_NISTP256_SHA256,
            SignatureScheme::ECDSA_NISTP384_SHA384,
            SignatureScheme::ECDSA_NISTP521_SHA512,
            SignatureScheme::RSA_PSS_SHA256,
            SignatureScheme::RSA_PSS_SHA384,
            SignatureScheme::RSA_PSS_SHA512,
            SignatureScheme::ED25519,
        ]
    }
}

fn build_tls_connector(cfg: &LdapConfig) -> Result<TlsConnector> {
    burl_core::init_tls_provider();
    let provider = rustls::crypto::CryptoProvider::get_default()
        .cloned()
        .ok_or_else(|| BurlError::Agent("TLS crypto provider not initialized".into()))?;
    if cfg.insecure_skip_verify {
        warn!("LDAP TLS certificate verification disabled via insecure_skip_verify");
        let tls_cfg = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|e| BurlError::Agent(format!("TLS init failed: {e}")))?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(InsecureSkipCertVerifier))
            .with_no_client_auth();
        return Ok(TlsConnector::from(Arc::new(tls_cfg)));
    }

    let mut roots = RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let native = rustls_native_certs::load_native_certs();
    for cert in native.certs {
        let _ = roots.add(cert);
    }
    if let Some(pem_text) = cfg.ca_cert_pem.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let parsed = pem::parse_many(pem_text)
            .map_err(|e| BurlError::InvalidRequest(format!("invalid LDAP CA certificate PEM: {e}")))?;
        let mut added = 0usize;
        for block in parsed {
            if block.tag().eq_ignore_ascii_case("CERTIFICATE") {
                roots
                    .add(CertificateDer::from(block.into_contents()))
                    .map_err(|e| BurlError::InvalidRequest(format!("invalid LDAP CA cert: {e}")))?;
                added += 1;
            }
        }
        if added == 0 {
            return Err(BurlError::InvalidRequest(
                "LDAP CA PEM contained no CERTIFICATE blocks".to_string(),
            ));
        }
    }

    let tls_cfg = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| BurlError::Agent(format!("TLS init failed: {e}")))?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(TlsConnector::from(Arc::new(tls_cfg)))
}

struct LdapClient {
    stream: Option<LdapStream>,
    next_msg_id: i32,
}

#[derive(Debug, Clone)]
struct LdapEntry {
    dn: String,
    attrs: HashMap<String, Vec<String>>,
}

impl LdapEntry {
    fn first_attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .get(&name.to_ascii_lowercase())
            .and_then(|v| v.first())
            .map(String::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    fn attr_values(&self, name: &str) -> Vec<String> {
        self.attrs
            .get(&name.to_ascii_lowercase())
            .cloned()
            .unwrap_or_default()
    }
}

impl LdapClient {
    fn stream_mut(&mut self) -> Result<&mut LdapStream> {
        self.stream
            .as_mut()
            .ok_or_else(|| BurlError::Agent("LDAP connection is closed".into()))
    }

    async fn connect(cfg: &LdapConfig) -> Result<Self> {
        let parsed = parse_ldap_url(&cfg.url)?;
        let addr = format!("{}:{}", parsed.host, parsed.port);
        let tcp = tokio::time::timeout(LDAP_CONNECT_TIMEOUT, TcpStream::connect(&addr))
            .await
            .map_err(|_| BurlError::Agent(format!("timed out connecting to LDAP server '{addr}'")))?
            .map_err(|e| BurlError::Agent(format!("failed to connect to LDAP server '{addr}': {e}")))?;

        if parsed.use_ldaps {
            let connector = build_tls_connector(cfg)?;
            let server_name = ServerName::try_from(parsed.host.clone())
                .map_err(|_| BurlError::InvalidRequest(format!("invalid LDAP TLS host '{}'", parsed.host)))?;
            let tls = connector
                .connect(server_name, tcp)
                .await
                .map_err(|e| BurlError::Agent(format!("LDAPS TLS handshake failed: {e}")))?;
            return Ok(Self {
                stream: Some(LdapStream::Tls(Box::new(tls))),
                next_msg_id: 1,
            });
        }

        let mut client = Self {
            stream: Some(LdapStream::Plain(tcp)),
            next_msg_id: 1,
        };
        if cfg.start_tls {
            client.start_tls(&parsed.host, cfg).await?;
        }
        Ok(client)
    }

    fn alloc_id(&mut self) -> i32 {
        let id = self.next_msg_id;
        self.next_msg_id = self.next_msg_id.saturating_add(1);
        id
    }

    async fn start_tls(&mut self, host: &str, cfg: &LdapConfig) -> Result<()> {
        let msg_id = self.alloc_id();
        // ExtendedRequest ::= [APPLICATION 23] SEQUENCE { requestName [0] LDAPOID }
        let ext_body = ber_encode_tlv(0x80, LDAP_STARTTLS_OID.as_bytes());
        let op = ber_encode_tlv(0x77, &ext_body);
        self.send_message(msg_id, &op).await?;

        let (resp_id, op_tag, op_val) = self.read_message().await?;
        if resp_id != msg_id || op_tag != 0x78 {
            return Err(BurlError::Agent("unexpected LDAP StartTLS response".into()));
        }
        let (code, diag) = parse_ldap_result(&op_val)?;
        if code != 0 {
            return Err(BurlError::Agent(format!(
                "LDAP StartTLS rejected (code {code}): {diag}"
            )));
        }

        let connector = build_tls_connector(cfg)?;
        let server_name = ServerName::try_from(host.to_string())
            .map_err(|_| BurlError::InvalidRequest(format!("invalid LDAP TLS host '{host}'")))?;
        let plain = match self.stream.take() {
            Some(LdapStream::Plain(tcp)) => tcp,
            Some(tls @ LdapStream::Tls(_)) => {
                self.stream = Some(tls);
                return Ok(());
            }
            None => return Err(BurlError::Agent("LDAP connection closed before StartTLS".into())),
        };
        let tls = connector
            .connect(server_name, plain)
            .await
            .map_err(|e| BurlError::Agent(format!("LDAP StartTLS handshake failed: {e}")))?;
        self.stream = Some(LdapStream::Tls(Box::new(tls)));
        Ok(())
    }

    async fn simple_bind(&mut self, dn: &str, password: &str) -> Result<()> {
        let msg_id = self.alloc_id();
        let mut body = Vec::new();
        body.extend_from_slice(&ber_encode_int(3)); // LDAP v3
        body.extend_from_slice(&ber_encode_octet(dn.as_bytes()));
        body.extend_from_slice(&ber_encode_tlv(0x80, password.as_bytes())); // simple auth [0]
        let op = ber_encode_tlv(0x60, &body); // BindRequest APPLICATION 0
        self.send_message(msg_id, &op).await?;

        let (resp_id, op_tag, op_val) = self.read_message().await?;
        if resp_id != msg_id || op_tag != 0x61 {
            return Err(BurlError::Agent("unexpected LDAP BindResponse".into()));
        }
        let (code, diag) = parse_ldap_result(&op_val)?;
        if code != 0 {
            return Err(BurlError::Unauthorized(format!(
                "LDAP bind failed (code {code}){}",
                if diag.is_empty() {
                    String::new()
                } else {
                    format!(": {diag}")
                }
            )));
        }
        Ok(())
    }

    async fn search(
        &mut self,
        base_dn: &str,
        filter_str: &str,
        attributes: &[String],
        size_limit: i64,
    ) -> Result<Vec<LdapEntry>> {
        let msg_id = self.alloc_id();
        let filter_bytes = encode_ldap_filter(filter_str)?;

        let mut attr_seq_body = Vec::new();
        for attr in attributes {
            let trimmed = attr.trim();
            if !trimmed.is_empty() {
                attr_seq_body.extend_from_slice(&ber_encode_octet(trimmed.as_bytes()));
            }
        }

        let mut body = Vec::new();
        body.extend_from_slice(&ber_encode_octet(base_dn.as_bytes())); // baseObject
        body.extend_from_slice(&ber_encode_enum(2)); // scope = wholeSubtree
        body.extend_from_slice(&ber_encode_enum(0)); // derefAliases = neverDerefAliases
        body.extend_from_slice(&ber_encode_int(size_limit)); // sizeLimit
        body.extend_from_slice(&ber_encode_int(10)); // timeLimit (secs)
        body.extend_from_slice(&ber_encode_bool(false)); // typesOnly
        body.extend_from_slice(&filter_bytes); // filter
        body.extend_from_slice(&ber_encode_seq(&attr_seq_body)); // attributes

        let op = ber_encode_tlv(0x63, &body); // SearchRequest APPLICATION 3
        self.send_message(msg_id, &op).await?;

        let mut entries = Vec::new();
        loop {
            let (resp_id, op_tag, op_val) = self.read_message().await?;
            if resp_id != msg_id {
                continue;
            }
            match op_tag {
                0x64 => {
                    // SearchResultEntry APPLICATION 4
                    if let Ok(entry) = parse_search_result_entry(&op_val) {
                        entries.push(entry);
                    }
                }
                0x73 => {
                    // SearchResultReference APPLICATION 19 — ignore referrals
                }
                0x65 => {
                    // SearchResultDone APPLICATION 5
                    let (code, diag) = parse_ldap_result(&op_val)?;
                    // Result code 4 = sizeLimitExceeded (partial entries still usable)
                    if code != 0 && code != 4 {
                        return Err(BurlError::Agent(format!(
                            "LDAP search failed (code {code}){}",
                            if diag.is_empty() {
                                String::new()
                            } else {
                                format!(": {diag}")
                            }
                        )));
                    }
                    break;
                }
                other => {
                    return Err(BurlError::Agent(format!(
                        "unexpected LDAP search response tag 0x{other:02x}"
                    )));
                }
            }
        }
        Ok(entries)
    }

    async fn unbind(&mut self) -> Result<()> {
        let msg_id = self.alloc_id();
        let op = ber_encode_tlv(0x42, &[]); // UnbindRequest APPLICATION 2 (primitive)
        self.send_message(msg_id, &op).await?;
        if let Some(ref mut s) = self.stream {
            let _ = s.shutdown().await;
        }
        Ok(())
    }

    async fn send_message(&mut self, msg_id: i32, protocol_op: &[u8]) -> Result<()> {
        let mut msg_body = Vec::with_capacity(8 + protocol_op.len());
        msg_body.extend_from_slice(&ber_encode_int(msg_id as i64));
        msg_body.extend_from_slice(protocol_op);
        let packet = ber_encode_seq(&msg_body);
        let stream = self.stream_mut()?;
        stream
            .write_all(&packet)
            .await
            .map_err(|e| BurlError::Agent(format!("LDAP write failed: {e}")))?;
        stream
            .flush()
            .await
            .map_err(|e| BurlError::Agent(format!("LDAP flush failed: {e}")))?;
        Ok(())
    }

    async fn read_message(&mut self) -> Result<(i32, u8, Vec<u8>)> {
        let stream = self.stream_mut()?;
        let (tag, body) = read_ber_tlv_async(stream).await?;
        if tag != 0x30 {
            return Err(BurlError::Agent(format!(
                "expected LDAPMessage SEQUENCE (0x30), got 0x{tag:02x}"
            )));
        }
        let (msg_id_tlv, rest) = parse_ber_tlv(&body)?;
        if msg_id_tlv.0 != 0x02 {
            return Err(BurlError::Agent("expected LDAP messageID INTEGER".into()));
        }
        let msg_id = decode_ber_int(msg_id_tlv.1)? as i32;
        let (op_tlv, _controls) = parse_ber_tlv(rest)?;
        Ok((msg_id, op_tlv.0, op_tlv.1.to_vec()))
    }
}

// ---------------------------------------------------------------------------
// BER/ASN.1 Encoding & Decoding (RFC 4511)
// ---------------------------------------------------------------------------

fn ber_encode_length(len: usize, out: &mut Vec<u8>) {
    if len < 0x80 {
        out.push(len as u8);
    } else {
        let bytes = len.to_be_bytes();
        let first_non_zero = bytes.iter().position(|&b| b != 0).unwrap_or(bytes.len() - 1);
        let sig = &bytes[first_non_zero..];
        out.push(0x80 | (sig.len() as u8));
        out.extend_from_slice(sig);
    }
}

fn ber_encode_tlv(tag: u8, value: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(1 + 5 + value.len());
    out.push(tag);
    ber_encode_length(value.len(), &mut out);
    out.extend_from_slice(value);
    out
}

fn ber_encode_seq(body: &[u8]) -> Vec<u8> {
    ber_encode_tlv(0x30, body)
}

fn ber_encode_octet(data: &[u8]) -> Vec<u8> {
    ber_encode_tlv(0x04, data)
}

fn ber_encode_bool(v: bool) -> Vec<u8> {
    ber_encode_tlv(0x01, &[if v { 0xFF } else { 0x00 }])
}

fn ber_encode_enum(v: i64) -> Vec<u8> {
    ber_encode_int_with_tag(0x0A, v)
}

fn ber_encode_int(v: i64) -> Vec<u8> {
    ber_encode_int_with_tag(0x02, v)
}

fn ber_encode_int_with_tag(tag: u8, v: i64) -> Vec<u8> {
    let raw = v.to_be_bytes();
    let mut start = 0;
    while start + 1 < raw.len() {
        let cur = raw[start];
        let next = raw[start + 1];
        if (cur == 0x00 && (next & 0x80) == 0) || (cur == 0xFF && (next & 0x80) != 0) {
            start += 1;
        } else {
            break;
        }
    }
    ber_encode_tlv(tag, &raw[start..])
}

async fn read_ber_tlv_async<R: AsyncRead + Unpin>(reader: &mut R) -> Result<(u8, Vec<u8>)> {
    let tag = reader
        .read_u8()
        .await
        .map_err(|e| BurlError::Agent(format!("LDAP read failed: {e}")))?;
    let first_len = reader
        .read_u8()
        .await
        .map_err(|e| BurlError::Agent(format!("LDAP length read failed: {e}")))?;
    let len = if (first_len & 0x80) == 0 {
        first_len as usize
    } else {
        let num_bytes = (first_len & 0x7F) as usize;
        if num_bytes == 0 || num_bytes > 4 {
            return Err(BurlError::Agent("invalid BER length encoding in LDAP response".into()));
        }
        let mut len_buf = [0u8; 4];
        reader
            .read_exact(&mut len_buf[4 - num_bytes..])
            .await
            .map_err(|e| BurlError::Agent(format!("LDAP length read failed: {e}")))?;
        u32::from_be_bytes(len_buf) as usize
    };
    if len > MAX_LDAP_MESSAGE_BYTES {
        return Err(BurlError::Agent(format!(
            "LDAP response exceeds maximum size ({len} bytes)"
        )));
    }
    let mut buf = vec![0u8; len];
    reader
        .read_exact(&mut buf)
        .await
        .map_err(|e| BurlError::Agent(format!("LDAP payload read failed: {e}")))?;
    Ok((tag, buf))
}

type BerTlv<'a> = (u8, &'a [u8]);

fn parse_ber_tlv(input: &[u8]) -> Result<(BerTlv<'_>, &[u8])> {
    if input.len() < 2 {
        return Err(BurlError::Agent("truncated BER TLV in LDAP response".into()));
    }
    let tag = input[0];
    let first_len = input[1];
    let (len, header_len) = if (first_len & 0x80) == 0 {
        (first_len as usize, 2)
    } else {
        let num_bytes = (first_len & 0x7F) as usize;
        if num_bytes == 0 || num_bytes > 4 || input.len() < 2 + num_bytes {
            return Err(BurlError::Agent("invalid BER length in LDAP response".into()));
        }
        let mut len_buf = [0u8; 4];
        len_buf[4 - num_bytes..].copy_from_slice(&input[2..2 + num_bytes]);
        (u32::from_be_bytes(len_buf) as usize, 2 + num_bytes)
    };
    if input.len() < header_len + len {
        return Err(BurlError::Agent("truncated BER value in LDAP response".into()));
    }
    Ok((
        (tag, &input[header_len..header_len + len]),
        &input[header_len + len..],
    ))
}

fn decode_ber_int(bytes: &[u8]) -> Result<i64> {
    if bytes.is_empty() || bytes.len() > 8 {
        return Err(BurlError::Agent("invalid BER integer".into()));
    }
    let mut val: i64 = if (bytes[0] & 0x80) != 0 { -1 } else { 0 };
    for &b in bytes {
        val = (val << 8) | (b as i64);
    }
    Ok(val)
}

fn parse_ldap_result(body: &[u8]) -> Result<(i64, String)> {
    let (code_tlv, rest) = parse_ber_tlv(body)?;
    let code = decode_ber_int(code_tlv.1)?;
    let (_matched_dn, rest) = parse_ber_tlv(rest)?;
    let (diag_tlv, _rest) = parse_ber_tlv(rest)?;
    let diag = String::from_utf8_lossy(diag_tlv.1).trim().to_string();
    Ok((code, diag))
}

fn parse_search_result_entry(body: &[u8]) -> Result<LdapEntry> {
    let (dn_tlv, rest) = parse_ber_tlv(body)?;
    let dn = String::from_utf8_lossy(dn_tlv.1).to_string();
    let (attrs_seq, _) = parse_ber_tlv(rest)?;
    let mut attrs: HashMap<String, Vec<String>> = HashMap::new();

    let mut cur = attrs_seq.1;
    while !cur.is_empty() {
        let (partial_attr, next) = parse_ber_tlv(cur)?;
        cur = next;
        let (type_tlv, vals_rest) = parse_ber_tlv(partial_attr.1)?;
        let attr_name = String::from_utf8_lossy(type_tlv.1).to_ascii_lowercase();
        let (vals_set, _) = parse_ber_tlv(vals_rest)?;
        let mut val_cur = vals_set.1;
        let entry_vals = attrs.entry(attr_name).or_default();
        while !val_cur.is_empty() {
            let (v_tlv, v_next) = parse_ber_tlv(val_cur)?;
            val_cur = v_next;
            entry_vals.push(String::from_utf8_lossy(v_tlv.1).to_string());
        }
    }
    Ok(LdapEntry { dn, attrs })
}

// ---------------------------------------------------------------------------
// RFC 4515 LDAP Search Filter Parser -> BER Encoder
// ---------------------------------------------------------------------------

pub fn encode_ldap_filter(raw: &str) -> Result<Vec<u8>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(BurlError::InvalidRequest("LDAP search filter cannot be empty".into()));
    }
    let wrapped = if trimmed.starts_with('(') {
        trimmed.to_string()
    } else {
        format!("({trimmed})")
    };
    let (encoded, rem) = parse_filter_node(&wrapped)?;
    if !rem.trim().is_empty() {
        return Err(BurlError::InvalidRequest(format!(
            "unexpected trailing characters in LDAP filter: '{rem}'"
        )));
    }
    Ok(encoded)
}

fn parse_filter_node(s: &str) -> Result<(Vec<u8>, &str)> {
    let s = s.trim_start();
    let rest = s
        .strip_prefix('(')
        .ok_or_else(|| BurlError::InvalidRequest(format!("expected '(' in LDAP filter near '{s}'")))?;

    if let Some(after) = rest.strip_prefix('&') {
        let (children, rem) = parse_filter_list(after)?;
        return Ok((ber_encode_tlv(0xA0, &children), rem));
    }
    if let Some(after) = rest.strip_prefix('|') {
        let (children, rem) = parse_filter_list(after)?;
        return Ok((ber_encode_tlv(0xA1, &children), rem));
    }
    if let Some(after) = rest.strip_prefix('!') {
        let (child, rem) = parse_filter_node(after)?;
        let rem = rem
            .trim_start()
            .strip_prefix(')')
            .ok_or_else(|| BurlError::InvalidRequest("missing ')' in LDAP NOT filter".into()))?;
        return Ok((ber_encode_tlv(0xA2, &child), rem));
    }

    // Simple item up to matching ')'
    let close_idx = rest
        .find(')')
        .ok_or_else(|| BurlError::InvalidRequest("missing ')' in LDAP filter item".into()))?;
    let item = &rest[..close_idx];
    let after_close = &rest[close_idx + 1..];

    let eq_idx = item
        .find('=')
        .ok_or_else(|| BurlError::InvalidRequest(format!("invalid LDAP filter item '({item})'")))?;
    let attr = item[..eq_idx].trim();
    let val = &item[eq_idx + 1..];
    if attr.is_empty() {
        return Err(BurlError::InvalidRequest(
            "LDAP filter attribute name cannot be empty".into(),
        ));
    }

    // Presence: `(attr=*)` -> [7] IMPLICIT AttributeDescription (0x87)
    if val == "*" {
        return Ok((ber_encode_tlv(0x87, attr.as_bytes()), after_close));
    }

    // Substrings: `(attr=a*b*c)` -> [4] SEQUENCE { type, substrings SEQUENCE OF CHOICE }
    if val.contains('*') {
        let parts: Vec<&str> = val.split('*').collect();
        let mut subs = Vec::new();
        for (idx, part) in parts.iter().enumerate() {
            if part.is_empty() {
                continue;
            }
            let decoded = unescape_ldap_filter_value(part);
            let sub_tag = if idx == 0 {
                0x80 // initial
            } else if idx + 1 == parts.len() {
                0x82 // final
            } else {
                0x81 // any
            };
            subs.extend_from_slice(&ber_encode_tlv(sub_tag, &decoded));
        }
        let mut body = Vec::new();
        body.extend_from_slice(&ber_encode_octet(attr.as_bytes()));
        body.extend_from_slice(&ber_encode_seq(&subs));
        return Ok((ber_encode_tlv(0xA4, &body), after_close));
    }

    // Equality match: [3] AttributeValueAssertion (0xA3)
    let mut body = Vec::new();
    body.extend_from_slice(&ber_encode_octet(attr.as_bytes()));
    body.extend_from_slice(&ber_encode_octet(&unescape_ldap_filter_value(val)));
    Ok((ber_encode_tlv(0xA3, &body), after_close))
}

fn parse_filter_list(mut s: &str) -> Result<(Vec<u8>, &str)> {
    let mut combined = Vec::new();
    let mut count = 0usize;
    loop {
        s = s.trim_start();
        if let Some(after) = s.strip_prefix(')') {
            if count == 0 {
                return Err(BurlError::InvalidRequest(
                    "empty LDAP compound filter".into(),
                ));
            }
            return Ok((combined, after));
        }
        let (node, rem) = parse_filter_node(s)?;
        combined.extend_from_slice(&node);
        count += 1;
        s = rem;
    }
}

fn unescape_ldap_filter_value(raw: &str) -> Vec<u8> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    out
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    #[test]
    fn escapes_ldap_filter_and_dn_values_against_injection() {
        assert_eq!(
            escape_ldap_filter_value("alice)(|(uid=*"),
            "alice\\29\\28|\\28uid=\\2a"
        );
        assert_eq!(
            escape_ldap_dn_value("alice,cn=admin+ou=root"),
            "alice\\,cn\\=admin\\+ou\\=root"
        );
        // Compound filter encodes cleanly
        let encoded = encode_ldap_filter(
            "(&(objectClass=person)(|(uid=alice)(mail=alice@example.com)))",
        )
        .expect("filter encodes");
        assert_eq!(encoded[0], 0xA0); // AND
    }

    #[test]
    fn resolves_rbac_roles_from_full_dn_and_short_cn_groups() {
        let cfg = LdapConfig {
            admin_groups: vec!["burl-admins".to_string()],
            developer_groups: vec!["cn=devs,ou=groups,dc=example,dc=com".to_string()],
            default_role: Role::Viewer,
            ..Default::default()
        };
        assert_eq!(
            cfg.resolve_role_from_groups(&[
                "cn=burl-admins,ou=groups,dc=example,dc=com".to_string()
            ]),
            Some(Role::Admin)
        );
        assert_eq!(
            cfg.resolve_role_from_groups(&["cn=devs,ou=groups,dc=example,dc=com".to_string()]),
            Some(Role::Developer)
        );
        assert_eq!(
            cfg.resolve_role_from_groups(&["cn=other,ou=groups,dc=example,dc=com".to_string()]),
            Some(Role::Viewer)
        );
    }

    fn encode_ldap_result_msg(msg_id: i32, resp_tag: u8, code: i64, diag: &str) -> Vec<u8> {
        let mut res = Vec::new();
        res.extend_from_slice(&ber_encode_enum(code));
        res.extend_from_slice(&ber_encode_octet(b""));
        res.extend_from_slice(&ber_encode_octet(diag.as_bytes()));
        let mut msg = Vec::new();
        msg.extend_from_slice(&ber_encode_int(msg_id as i64));
        msg.extend_from_slice(&ber_encode_tlv(resp_tag, &res));
        ber_encode_seq(&msg)
    }

    fn encode_search_entry_msg(msg_id: i32, dn: &str, attrs: &[(&str, &[&str])]) -> Vec<u8> {
        let mut attr_seq = Vec::new();
        for (name, values) in attrs {
            let mut val_set = Vec::new();
            for v in *values {
                val_set.extend_from_slice(&ber_encode_octet(v.as_bytes()));
            }
            let mut pa = Vec::new();
            pa.extend_from_slice(&ber_encode_octet(name.as_bytes()));
            pa.extend_from_slice(&ber_encode_tlv(0x31, &val_set));
            attr_seq.extend_from_slice(&ber_encode_seq(&pa));
        }
        let mut entry = Vec::new();
        entry.extend_from_slice(&ber_encode_octet(dn.as_bytes()));
        entry.extend_from_slice(&ber_encode_seq(&attr_seq));
        let mut msg = Vec::new();
        msg.extend_from_slice(&ber_encode_int(msg_id as i64));
        msg.extend_from_slice(&ber_encode_tlv(0x64, &entry));
        ber_encode_seq(&msg)
    }

    #[tokio::test]
    async fn authenticates_and_maps_groups_against_mock_ldap_v3_server() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            // Serve 3 sequential connections (success auth, wrong password, test_connection)
            for _ in 0..3 {
                let (mut sock, _) = listener.accept().await.unwrap();
                loop {
                    let Ok((tag, body)) = read_ber_tlv_async(&mut sock).await else {
                        break;
                    };
                    if tag != 0x30 {
                        break;
                    }
                    let (id_tlv, rest) = parse_ber_tlv(&body).unwrap();
                    let msg_id = decode_ber_int(id_tlv.1).unwrap() as i32;
                    let (op_tlv, _) = parse_ber_tlv(rest).unwrap();
                    match op_tlv.0 {
                        0x60 => {
                            // BindRequest
                            let (_ver, r1) = parse_ber_tlv(op_tlv.1).unwrap();
                            let (dn_tlv, r2) = parse_ber_tlv(r1).unwrap();
                            let (pw_tlv, _) = parse_ber_tlv(r2).unwrap();
                            let dn = String::from_utf8_lossy(dn_tlv.1);
                            let pw = String::from_utf8_lossy(pw_tlv.1);
                            let ok = (dn == "cn=svc,dc=example,dc=com" && pw == "svc-secret")
                                || (dn == "uid=alice,ou=people,dc=example,dc=com"
                                    && pw == "alice-pass-123");
                            let resp = if ok {
                                encode_ldap_result_msg(msg_id, 0x61, 0, "")
                            } else {
                                encode_ldap_result_msg(msg_id, 0x61, 49, "invalid credentials")
                            };
                            sock.write_all(&resp).await.unwrap();
                        }
                        0x63 => {
                            // SearchRequest
                            let entry = encode_search_entry_msg(
                                msg_id,
                                "uid=alice,ou=people,dc=example,dc=com",
                                &[
                                    ("uid", &["alice"]),
                                    ("cn", &["Alice Example"]),
                                    ("mail", &["alice@example.com"]),
                                    (
                                        "memberOf",
                                        &["cn=burl-admins,ou=groups,dc=example,dc=com"],
                                    ),
                                ],
                            );
                            let done = encode_ldap_result_msg(msg_id, 0x65, 0, "");
                            sock.write_all(&entry).await.unwrap();
                            sock.write_all(&done).await.unwrap();
                        }
                        0x42 => break, // Unbind
                        _ => break,
                    }
                }
            }
        });

        let cfg = LdapConfig {
            enabled: true,
            url: format!("ldap://{addr}"),
            bind_dn: Some("cn=svc,dc=example,dc=com".to_string()),
            bind_password: Some("svc-secret".to_string()),
            user_base_dn: "ou=people,dc=example,dc=com".to_string(),
            admin_groups: vec!["burl-admins".to_string()],
            default_role: Role::Developer,
            ..Default::default()
        };

        // 1. Valid credentials
        let authed = authenticate_ldap(&cfg, "alice", "alice-pass-123")
            .await
            .expect("valid ldap login");
        assert_eq!(authed.dn, "uid=alice,ou=people,dc=example,dc=com");
        assert_eq!(authed.username, "alice");
        assert_eq!(authed.display_name, "Alice Example");
        assert_eq!(authed.email.as_deref(), Some("alice@example.com"));
        assert_eq!(authed.mapped_role, Some(Role::Admin));

        // 2. Wrong password rejected
        assert!(authenticate_ldap(&cfg, "alice", "wrong-pass").await.is_err());

        // 3. Test connection + user lookup
        let test_res = test_ldap_connection(&cfg, Some("alice")).await;
        assert!(test_res.ok, "expected ok: {}", test_res.message);
        assert_eq!(test_res.mapped_role, Some(Role::Admin));

        server.await.unwrap();
    }
}
