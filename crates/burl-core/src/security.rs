use crate::{BurlError, Result};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// Control-plane environment variables that must NEVER be inherited by spawned
/// coding agent processes, tool shell invocations, git hooks, or interactive PTYs.
pub const CONTROL_PLANE_SECRET_ENVS: &[&str] = &[
    "BURL_TOKEN",
    "BURL_DATABASE_URL",
    "BURL_WEBHOOK_SECRET",
    "BURL_SLACK_WEBHOOK_URL",
    "BURL_WEBHOOK_URL",
    "POSTGRES_PASSWORD",
    "BURL_ENCRYPTION_KEY",
    "BURL_AUDIT_WEBHOOK_URL",
    "BURL_AUDIT_WEBHOOK_SECRET",
    "BURL_OIDC_CLIENT_SECRET",
    "BURL_OIDC_CLIENT_ID",
    "BURL_OIDC_ISSUER_URL",
    "BURL_S3_ACCESS_KEY",
    "BURL_S3_SECRET_KEY",
    "BURL_WORKER_TOKEN",
    "BURL_PREVIEW_SIGNING_SECRET",
    "BURL_BOOTSTRAP_ADMIN_PASSWORD",
    "BURL_LDAP_BIND_PASSWORD",
    "BURL_NODE_TOKEN",
];

/// Dynamic loader / shell / git execution-hijack environment variables that
/// untrusted pipeline definitions or runtime plugins must never inject.
pub const DANGEROUS_CHILD_ENV_VARS: &[&str] = &[
    "LD_PRELOAD",
    "LD_LIBRARY_PATH",
    "LD_AUDIT",
    "DYLD_INSERT_LIBRARIES",
    "DYLD_LIBRARY_PATH",
    "DYLD_FRAMEWORK_PATH",
    "BASH_ENV",
    "ENV",
    "ZDOTDIR",
    "GIT_SSH_COMMAND",
    "GIT_ASKPASS",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
    "GIT_EXEC_PATH",
    "GIT_TEMPLATE_DIR",
    "SSH_ASKPASS",
    "NODE_OPTIONS",
    "PYTHONSTARTUP",
    "PYTHONPATH",
    "RUBYOPT",
    "PERL5OPT",
    "PROMPT_COMMAND",
    "IFS",
];

/// Case-insensitive check for control-plane secret environment variable names.
pub fn is_control_plane_secret_env(key: &str) -> bool {
    let k = key.trim();
    CONTROL_PLANE_SECRET_ENVS
        .iter()
        .any(|secret| secret.eq_ignore_ascii_case(k))
}

/// Case-insensitive check for env vars that must be blocked from untrusted
/// user/plugin/pipeline env injection (control-plane secrets + loader/shell hijack vars).
pub fn is_blocked_child_env(key: &str) -> bool {
    let k = key.trim();
    is_control_plane_secret_env(k)
        || DANGEROUS_CHILD_ENV_VARS
            .iter()
            .any(|blocked| blocked.eq_ignore_ascii_case(k))
}

/// Returns `true` when `program`/`args` represent a control-plane-spawned
/// Native Rust Agent `burl worker` process that legitimately requires its
/// single-use `BURL_WORKER_TOKEN` environment variable.
pub fn is_burl_worker_launch(program: &str, args: &[String]) -> bool {
    let prog_name = std::path::Path::new(program)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(program);
    (prog_name == "burl" || prog_name == "burl.exe")
        && args.first().map(String::as_str) == Some("worker")
}

/// Returns `true` when `key` is safe to forward from a runner's `LaunchSpec.env`
/// to the spawned agent process. Allows `BURL_WORKER_TOKEN` strictly for
/// `burl worker` invocations while continuing to block all other control-plane
/// secrets and dangerous loader/shell hijack variables.
pub fn is_allowed_launch_env(program: &str, args: &[String], key: &str) -> bool {
    if validate_env_key(key).is_err() {
        return false;
    }
    if key.eq_ignore_ascii_case("BURL_WORKER_TOKEN") && is_burl_worker_launch(program, args) {
        return true;
    }
    !is_blocked_child_env(key)
}

/// Validates an environment variable key (`^[A-Za-z_][A-Za-z0-9_]*$`, max 128 bytes).
pub fn validate_env_key(key: &str) -> Result<()> {
    let k = key.trim();
    if k.is_empty() || k.len() > 128 {
        return Err(BurlError::InvalidRequest(
            "environment variable key must be 1..=128 characters".to_string(),
        ));
    }
    let mut chars = k.chars();
    let first = chars.next().unwrap_or('0');
    if !(first.is_ascii_alphabetic() || first == '_') {
        return Err(BurlError::InvalidRequest(format!(
            "invalid environment variable key '{k}': must start with an ASCII letter or '_'"
        )));
    }
    if !chars.all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return Err(BurlError::InvalidRequest(format!(
            "invalid environment variable key '{k}': must contain only ASCII letters, digits, or '_'"
        )));
    }
    Ok(())
}

/// Removes all control-plane secret environment variables (case-insensitively across
/// the current process environment as well as canonical names) from a `std::process::Command`.
pub fn scrub_std_command_env(cmd: &mut std::process::Command) {
    for &key in CONTROL_PLANE_SECRET_ENVS {
        cmd.env_remove(key);
    }
    for (k, _) in std::env::vars_os() {
        if let Some(ks) = k.to_str() {
            if is_control_plane_secret_env(ks) {
                cmd.env_remove(&k);
            }
        }
    }
}

/// Validates a Git branch/ref/commit-ish identifier to prevent CLI option injection
/// (e.g. `--detach` or `--upload-pack=...`) and malformed ref traversal.
pub fn validate_git_ref_name(input: &str) -> Result<()> {
    let s = input.trim();
    if s.is_empty() {
        return Err(BurlError::InvalidRequest(
            "git reference cannot be empty".to_string(),
        ));
    }
    if s.starts_with('-') {
        return Err(BurlError::InvalidRequest(format!(
            "invalid git reference '{s}': cannot start with '-'"
        )));
    }
    if s.contains("..")
        || s.contains("@{")
        || s.contains('\\')
        || s.ends_with('/')
        || s.ends_with(".lock")
        || s.starts_with('/')
    {
        return Err(BurlError::InvalidRequest(format!(
            "invalid git reference '{s}'"
        )));
    }
    if s.chars().any(|c| {
        c.is_control()
            || c.is_whitespace()
            || matches!(
                c,
                '~' | '^' | ':' | '?' | '*' | '[' | '\'' | '"' | ';' | '`'
            )
    }) {
        return Err(BurlError::InvalidRequest(format!(
            "invalid characters in git reference '{s}'"
        )));
    }
    Ok(())
}

/// Validates a model identifier to prevent CLI flag injection when passed via `--model`.
pub fn validate_model_name(input: &str) -> Result<()> {
    let s = input.trim();
    if s.is_empty() {
        return Err(BurlError::InvalidRequest(
            "model name cannot be empty".to_string(),
        ));
    }
    if s.starts_with('-') {
        return Err(BurlError::InvalidRequest(format!(
            "invalid model name '{s}': cannot start with '-'"
        )));
    }
    if s.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(BurlError::InvalidRequest(format!(
            "invalid characters in model name '{s}'"
        )));
    }
    Ok(())
}

/// Validates a provider-auth storage subpath (`"shared"` or `"users/<uuid>"`).
/// Prevents directory traversal or arbitrary volume subPath mounting.
pub fn validate_auth_subpath(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed == "shared" {
        return Ok("shared".to_string());
    }
    if let Some(uid_str) = trimmed.strip_prefix("users/") {
        if let Ok(uid) = uuid::Uuid::parse_str(uid_str) {
            return Ok(format!("users/{uid}"));
        }
    }
    Err(BurlError::InvalidRequest(format!(
        "invalid provider auth storage subpath '{raw}'"
    )))
}

/// Validates an OCI container image reference against flag injection and invalid characters.
pub fn validate_container_image_ref(image: &str) -> Result<()> {
    let s = image.trim();
    if s.is_empty() || s.len() > 256 {
        return Err(BurlError::InvalidRequest(
            "container image reference must be 1..=256 characters".to_string(),
        ));
    }
    if s.starts_with('-') {
        return Err(BurlError::InvalidRequest(format!(
            "invalid container image '{s}': cannot start with '-'"
        )));
    }
    if s.chars().any(|c| {
        c.is_control()
            || c.is_whitespace()
            || matches!(c, '\'' | '"' | ';' | '`' | '$' | '|' | '&' | '\\')
    }) {
        return Err(BurlError::InvalidRequest(format!(
            "invalid characters in container image '{s}'"
        )));
    }
    Ok(())
}

/// Constant-time byte slice equality check to prevent timing side-channels on bearer tokens.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let max_len = a.len().max(b.len());
    let mut diff: usize = std::hint::black_box(a.len() ^ b.len());

    for i in 0..max_len {
        let byte_a = if i < a.len() { a[i] } else { 0 };
        let byte_b = if i < b.len() { b[i] } else { 0 };
        diff |= std::hint::black_box((byte_a ^ byte_b) as usize);
    }

    std::hint::black_box(diff) == 0
}

/// Returns `true` if `ip` belongs to a non-public, loopback, link-local, metadata,
/// CGNAT, private, multicast, reserved, or embedded-private IPv6 range (NAT64, 6to4,
/// Teredo, IPv4-mapped, IPv4-compatible) that must be blocked for SSRF protection.
pub fn is_blocked_ssrf_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_blocked_ssrf_v4(v4),
        IpAddr::V6(v6) => is_blocked_ssrf_v6(v6),
    }
}

pub fn is_blocked_ssrf_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _d] = ip.octets();
    // 0.0.0.0/8 ("this network" — routes to loopback on Linux)
    a == 0
        // 10.0.0.0/8 (RFC 1918)
        || a == 10
        // 100.64.0.0/10 (CGNAT / Tailscale / Alibaba metadata)
        || (a == 100 && (64..=127).contains(&b))
        // 127.0.0.0/8 (loopback)
        || a == 127
        // 169.254.0.0/16 (link-local & AWS/GCP/Azure IMDS 169.254.169.254)
        || (a == 169 && b == 254)
        // 172.16.0.0/12 (RFC 1918)
        || (a == 172 && (16..=31).contains(&b))
        // 192.0.0.0/24 (IETF protocol assignments)
        || (a == 192 && b == 0 && c == 0)
        // 192.0.2.0/24 (TEST-NET-1)
        || (a == 192 && b == 0 && c == 2)
        // 192.168.0.0/16 (RFC 1918)
        || (a == 192 && b == 168)
        // 198.18.0.0/15 (benchmarking)
        || (a == 198 && (18..=19).contains(&b))
        // 198.51.100.0/24 (TEST-NET-2)
        || (a == 198 && b == 51 && c == 100)
        // 203.0.113.0/24 (TEST-NET-3)
        || (a == 203 && b == 0 && c == 113)
        // 224.0.0.0/4 (multicast) & 240.0.0.0/4 (reserved + 255.255.255.255 broadcast)
        || a >= 224
}

pub fn is_blocked_ssrf_v6(ip: Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_blocked_ssrf_v4(v4);
    }
    let segs = ip.segments();
    // Unspecified (::) and loopback (::1)
    if ip.is_unspecified() || ip.is_loopback() || ip.is_multicast() {
        return true;
    }
    // Deprecated IPv4-compatible IPv6 (::/96, e.g. ::127.0.0.1)
    if segs[0] == 0 && segs[1] == 0 && segs[2] == 0 && segs[3] == 0 && segs[4] == 0 && segs[5] == 0
    {
        let embedded = Ipv4Addr::new(
            (segs[6] >> 8) as u8,
            (segs[6] & 0xff) as u8,
            (segs[7] >> 8) as u8,
            (segs[7] & 0xff) as u8,
        );
        return is_blocked_ssrf_v4(embedded);
    }
    // NAT64 well-known prefix (64:ff9b::/96) and local-use (64:ff9b:1::/48)
    if segs[0] == 0x0064 && segs[1] == 0xff9b {
        if segs[2] == 0 && segs[3] == 0 && segs[4] == 0 && segs[5] == 0 {
            let embedded = Ipv4Addr::new(
                (segs[6] >> 8) as u8,
                (segs[6] & 0xff) as u8,
                (segs[7] >> 8) as u8,
                (segs[7] & 0xff) as u8,
            );
            return is_blocked_ssrf_v4(embedded);
        }
        if segs[2] == 1 {
            return true;
        }
    }
    // 6to4 (2002::/16) — embeds an IPv4 address in segs[1..=2]
    if segs[0] == 0x2002 {
        let embedded = Ipv4Addr::new(
            (segs[1] >> 8) as u8,
            (segs[1] & 0xff) as u8,
            (segs[2] >> 8) as u8,
            (segs[2] & 0xff) as u8,
        );
        return is_blocked_ssrf_v4(embedded);
    }
    // Teredo (2001:0000::/32) — block unconditionally (tunnels arbitrary IPv4)
    if segs[0] == 0x2001 && segs[1] == 0x0000 {
        return true;
    }
    // Documentation (2001:db8::/32)
    if segs[0] == 0x2001 && segs[1] == 0x0db8 {
        return true;
    }
    // Unique local (fc00::/7 — includes AWS IPv6 IMDS fd00:ec2::254)
    if (segs[0] & 0xfe00) == 0xfc00 {
        return true;
    }
    // Link-local (fe80::/10)
    if (segs[0] & 0xffc0) == 0xfe80 {
        return true;
    }
    // Deprecated site-local (fec0::/10)
    if (segs[0] & 0xffc0) == 0xfec0 {
        return true;
    }
    false
}

/// Returns `true` if `host` is a cloud metadata, loopback, or cluster-internal
/// hostname (handles trailing DNS root dots like `metadata.google.internal.`).
pub fn is_blocked_ssrf_hostname(host: &str) -> bool {
    let normalized = host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if normalized.is_empty() {
        return true;
    }
    if let Ok(ip) = normalized.parse::<IpAddr>() {
        return is_blocked_ssrf_ip(ip);
    }
    normalized == "localhost"
        || normalized.ends_with(".localhost")
        || normalized.ends_with(".local")
        || normalized.ends_with(".internal")
        || normalized.ends_with(".svc")
        || normalized.ends_with(".cluster.local")
        || normalized == "metadata"
        || normalized == "metadata.google.internal"
        || normalized == "instance-data"
}

/// Returns `true` only if `ip` is a cloud metadata / link-local address (169.254.0.0/16,
/// fe80::/10, fd00:ec2::254) that should ALWAYS be blocked even when private/LAN hosts
/// are explicitly permitted (e.g., self-hosted Ollama/Forgejo/webhooks).
pub fn is_cloud_metadata_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, _, _] = v4.octets();
            a == 169 && b == 254
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                let [a, b, _, _] = v4.octets();
                return a == 169 && b == 254;
            }
            let segs = v6.segments();
            // fe80::/10 link-local or AWS IMDSv2 IPv6 fd00:ec2::254
            (segs[0] & 0xffc0) == 0xfe80
                || v6 == Ipv6Addr::new(0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254)
        }
    }
}

/// Lexically normalizes a workspace-relative path: converts `\` to `/`, collapses
/// repeated slashes and `.` segments, resolves internal `..` segments, and rejects
/// any path that escapes above the workspace root or contains NUL bytes.
pub fn normalize_lexical_rel_path(path: &str) -> Result<String> {
    if path.contains('\0') {
        return Err(BurlError::InvalidRequest(
            "path cannot contain NUL bytes".to_string(),
        ));
    }
    let replaced = path.trim().replace('\\', "/");
    let mut stack: Vec<&str> = Vec::new();
    for seg in replaced.split('/') {
        match seg {
            "" | "." => continue,
            ".." => {
                if stack.pop().is_none() {
                    return Err(BurlError::InvalidRequest(format!(
                        "path '{path}' escapes workspace root"
                    )));
                }
            }
            other => stack.push(other),
        }
    }
    Ok(stack.join("/"))
}

/// Returns `true` if a path (after lexical normalization) contains a `.git` path
/// component (case-insensitive, protecting macOS/Windows filesystems as well).
pub fn path_contains_git_component(path: &str) -> bool {
    let replaced = path.trim().replace('\\', "/");
    let mut stack: Vec<&str> = Vec::new();
    for seg in replaced.split('/') {
        match seg {
            "" | "." => continue,
            ".." => {
                stack.pop();
            }
            other => stack.push(other),
        }
    }
    stack.iter().any(|seg| seg.eq_ignore_ascii_case(".git"))
}

/// RFC 3986 percent-encoding for a single URL path segment or query value.
pub fn percent_encode_component(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for b in input.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            use std::fmt::Write;
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

/// Lowercase hexadecimal encoding for byte slices.
pub fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// Neutralizes CSV spreadsheet formula injection (OWASP recommendation) and
/// applies RFC 4180 CSV escaping.
pub fn csv_escape_safe(input: &str) -> String {
    let trimmed_start = input.trim_start_matches(' ');
    let neutralized = if trimmed_start.starts_with(['=', '+', '-', '@', '\t', '\r'])
        || input.starts_with(['=', '+', '-', '@', '\t', '\r'])
    {
        format!("'{input}")
    } else {
        input.to_string()
    };
    if neutralized.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", neutralized.replace('"', "\"\""))
    } else {
        neutralized
    }
}

/// POSIX single-quote shell escaping (`'foo'\''bar'`).
pub fn shell_single_quote(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 2);
    out.push('\'');
    for ch in input.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_git_refs_and_blocks_flag_injection() {
        assert!(validate_git_ref_name("main").is_ok());
        assert!(validate_git_ref_name("origin/release-1.2").is_ok());
        assert!(validate_git_ref_name("HEAD").is_ok());
        assert!(validate_git_ref_name("v0.1.0").is_ok());

        assert!(validate_git_ref_name("--detach").is_err());
        assert!(validate_git_ref_name("-f").is_err());
        assert!(validate_git_ref_name("refs/heads/../secret").is_err());
        assert!(validate_git_ref_name("branch with spaces").is_err());
        assert!(validate_git_ref_name("branch.lock").is_err());
    }

    #[test]
    fn validates_model_names_and_blocks_flags() {
        assert!(validate_model_name("claude-sonnet-4-20250514").is_ok());
        assert!(validate_model_name("anthropic/claude-3-7-sonnet").is_ok());
        assert!(validate_model_name("ollama/qwen2.5-coder:32b").is_ok());

        assert!(validate_model_name("--dangerously-skip-permissions").is_err());
        assert!(validate_model_name("-p").is_err());
        assert!(validate_model_name("gpt-4o --extra").is_err());
    }

    #[test]
    fn constant_time_eq_compares_accurately() {
        assert!(constant_time_eq(
            b"super-secret-token",
            b"super-secret-token"
        ));
        assert!(!constant_time_eq(
            b"super-secret-token",
            b"super-secret-tokeN"
        ));
        assert!(!constant_time_eq(b"short", b"longer-secret"));
        assert!(!constant_time_eq(b"", b"nonempty"));
        assert!(constant_time_eq(b"", b""));
    }

    #[test]
    fn ssrf_ip_blocks_all_private_mapped_and_tunnel_ranges() {
        // Blocked IPv4
        for s in [
            "0.0.0.0",
            "0.0.0.1",
            "10.0.0.1",
            "100.64.0.1",
            "127.0.0.1",
            "169.254.169.254",
            "172.16.0.1",
            "192.168.1.1",
            "240.0.0.1",
            "255.255.255.255",
        ] {
            let ip: IpAddr = s.parse().unwrap();
            assert!(is_blocked_ssrf_ip(ip), "expected {s} to be blocked");
        }
        // Blocked IPv6
        for s in [
            "::",
            "::1",
            "::ffff:127.0.0.1",
            "::ffff:169.254.169.254",
            "::127.0.0.1",
            "64:ff9b::169.254.169.254",
            "2002:7f00:0001::1",
            "2001::1",
            "fd00:ec2::254",
            "fe80::1",
            "fec0::1",
        ] {
            let ip: IpAddr = s.parse().unwrap();
            assert!(is_blocked_ssrf_ip(ip), "expected {s} to be blocked");
        }
        // Public IPs allowed
        for s in ["1.1.1.1", "8.8.8.8", "93.184.216.34", "2606:4700:4700::1111"] {
            let ip: IpAddr = s.parse().unwrap();
            assert!(!is_blocked_ssrf_ip(ip), "expected {s} to be allowed");
        }
    }

    #[test]
    fn ssrf_hostnames_and_git_path_helpers_work() {
        assert!(is_blocked_ssrf_hostname("localhost."));
        assert!(is_blocked_ssrf_hostname("metadata.google.internal."));
        assert!(is_blocked_ssrf_hostname("kubernetes.default.svc"));
        assert!(is_blocked_ssrf_hostname("api.svc.cluster.local"));
        assert!(!is_blocked_ssrf_hostname("api.github.com"));

        assert_eq!(
            normalize_lexical_rel_path("././src/../.github//workflows/ci.yml").unwrap(),
            ".github/workflows/ci.yml"
        );
        assert!(normalize_lexical_rel_path("../etc/passwd").is_err());
        assert!(path_contains_git_component("sub/../.git/config"));
        assert!(path_contains_git_component(".GIT/hooks/pre-commit"));
        assert!(!path_contains_git_component(".github/workflows/ci.yml"));

        assert!(is_control_plane_secret_env("burl_s3_secret_key"));
        assert!(is_control_plane_secret_env("BURL_WORKER_TOKEN"));
        assert!(is_blocked_child_env("ld_preload"));
        assert!(is_blocked_child_env("GIT_SSH_COMMAND"));
        assert!(!is_blocked_child_env("RUST_LOG"));

        let worker_args = vec!["worker".to_string()];
        assert!(is_allowed_launch_env("burl", &worker_args, "BURL_WORKER_TOKEN"));
        assert!(is_allowed_launch_env(
            "/usr/local/bin/burl",
            &worker_args,
            "BURL_WORKER_TOKEN"
        ));
        assert!(!is_allowed_launch_env("burl", &worker_args, "BURL_TOKEN"));
        assert!(!is_allowed_launch_env("burl", &worker_args, "BURL_DATABASE_URL"));
        assert!(!is_allowed_launch_env("burl", &worker_args, "LD_PRELOAD"));
        assert!(!is_allowed_launch_env("agy", &["-p".into()], "BURL_WORKER_TOKEN"));
        assert!(!is_allowed_launch_env("claude", &["-p".into()], "BURL_WORKER_TOKEN"));
        assert!(!is_allowed_launch_env("sh", &["-c".into()], "BURL_WORKER_TOKEN"));

        assert_eq!(csv_escape_safe("=CMD()"), "'=CMD()");
        assert_eq!(csv_escape_safe("+1,2"), "\"'+1,2\"");
        assert_eq!(shell_single_quote("a'b$(id)"), "'a'\\''b$(id)'");

        assert_eq!(validate_auth_subpath("shared").unwrap(), "shared");
        let uid = uuid::Uuid::new_v4();
        assert_eq!(
            validate_auth_subpath(&format!("users/{uid}")).unwrap(),
            format!("users/{uid}")
        );
        assert!(validate_auth_subpath("../etc").is_err());
        assert!(validate_auth_subpath("users/not-a-uuid").is_err());
        assert!(validate_auth_subpath("users/../shared").is_err());
        assert!(validate_auth_subpath("").is_err());
    }
}
