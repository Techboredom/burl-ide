use crate::{BurlError, Result};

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
];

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
}
