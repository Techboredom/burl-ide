use crate::settings::GitAuthEnv;
use burl_core::{
    is_blocked_ssrf_hostname, is_blocked_ssrf_ip, scrub_std_command_env, sha256_hex, BurlError,
    Result,
};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::process::Command;

fn default_repo_scope() -> String {
    "shared".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepoSummary {
    pub id: String,
    pub name: String,
    pub path: String,
    pub remote_url: Option<String>,
    pub branch: Option<String>,
    pub source: String,
    #[serde(default = "default_repo_scope")]
    pub scope: String,
}

#[derive(Debug, Deserialize)]
pub struct CloneRepoRequest {
    pub url: String,
    pub name: Option<String>,
    pub credential_id: Option<String>,
    #[serde(default)]
    pub shared: bool,
}

pub fn is_remote_git_url(repo: &str) -> bool {
    let trimmed = repo.trim();
    !trimmed.starts_with('-')
        && (trimmed.starts_with("https://")
            || trimmed.starts_with("http://")
            || trimmed.starts_with("ssh://")
            || trimmed.starts_with("git@"))
}

pub fn derive_repo_slug(url: &str, custom_name: Option<&str>) -> Result<String> {
    let raw = if let Some(custom) = custom_name.map(str::trim).filter(|s| !s.is_empty()) {
        custom.to_string()
    } else {
        let trimmed = url.trim().trim_end_matches('/');
        let without_git = trimmed.strip_suffix(".git").unwrap_or(trimmed);
        // Extract `<owner>/<repo>` or final path segment from https:// or git@host:owner/repo
        let path_part = if let Some(rest) = without_git
            .strip_prefix("https://")
            .or_else(|| without_git.strip_prefix("http://"))
            .or_else(|| without_git.strip_prefix("ssh://"))
        {
            rest.split_once('/').map(|(_, p)| p).unwrap_or(rest)
        } else if let Some((_, p)) = without_git.split_once(':') {
            p
        } else {
            without_git
        };
        let parts: Vec<&str> = path_part
            .split('/')
            .filter(|s| !s.trim().is_empty())
            .collect();
        if parts.len() >= 2 {
            format!("{}-{}", parts[parts.len() - 2], parts[parts.len() - 1])
        } else {
            parts.last().copied().unwrap_or("repo").to_string()
        }
    };

    let sanitized: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let clean = sanitized.trim_matches(|c| c == '.' || c == '-').to_string();
    if clean.is_empty() || clean == "." || clean == ".." {
        return Err(BurlError::InvalidRequest(format!(
            "unable to derive safe directory name from '{raw}'"
        )));
    }
    Ok(clean)
}

fn sanitized_git() -> Command {
    let mut cmd = Command::new("git");
    scrub_std_command_env(cmd.as_std_mut());
    cmd.env("GIT_ALLOW_PROTOCOL", "http:https:ssh");
    cmd
}

fn normalize_git_url_for_compare(raw: &str) -> String {
    raw.trim()
        .trim_end_matches('/')
        .trim_end_matches(".git")
        .to_ascii_lowercase()
}

fn allow_local_git_clone() -> bool {
    std::env::var("BURL_ALLOW_LOCAL_FETCH")
        .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
        .unwrap_or(false)
}

async fn validate_remote_git_url_ssrf(url: &str) -> Result<()> {
    if allow_local_git_clone() {
        return Ok(());
    }
    let host_port: Option<(String, u16)> =
        if url.starts_with("http://") || url.starts_with("https://") || url.starts_with("ssh://") {
            let parsed = reqwest::Url::parse(url).map_err(|e| {
                BurlError::InvalidRequest(format!("invalid remote repository URL '{url}': {e}"))
            })?;
            let host = parsed.host_str().ok_or_else(|| {
                BurlError::InvalidRequest("remote repository URL is missing a host".to_string())
            })?;
            let port = parsed.port_or_known_default().unwrap_or(443);
            Some((host.to_string(), port))
        } else if let Some(rest) = url.strip_prefix("git@") {
            let host = rest.split(':').next().unwrap_or("").trim();
            if host.is_empty() {
                return Err(BurlError::InvalidRequest(
                    "invalid SCP-style git URL: missing host".to_string(),
                ));
            }
            Some((host.to_string(), 22))
        } else {
            None
        };

    if let Some((host, port)) = host_port {
        if is_blocked_ssrf_hostname(&host) {
            return Err(BurlError::Forbidden(format!(
                "cloning from private/internal host '{host}' is blocked"
            )));
        }
        if let Ok(ip) = host.trim_matches(['[', ']']).parse::<std::net::IpAddr>() {
            if is_blocked_ssrf_ip(ip) {
                return Err(BurlError::Forbidden(format!(
                    "cloning from private/internal IP '{ip}' is blocked"
                )));
            }
            return Ok(());
        }
        if let Ok(addrs) = tokio::net::lookup_host((host.as_str(), port)).await {
            for addr in addrs {
                if is_blocked_ssrf_ip(addr.ip()) {
                    return Err(BurlError::Forbidden(format!(
                        "remote repository host '{host}' resolved to blocked private/internal IP {}",
                        addr.ip()
                    )));
                }
            }
        }
    }
    Ok(())
}

fn safe_repo_id(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches(|c| c == '.' || c == '-');
    if trimmed.is_empty() {
        "repo".to_string()
    } else {
        trimmed.to_string()
    }
}

pub fn validate_repo_id(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed == "."
        || trimmed == ".."
        || trimmed.len() > 160
        || !trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
    {
        return Err(BurlError::InvalidRequest(format!(
            "invalid repository identifier '{raw}'"
        )));
    }
    Ok(trimmed.to_string())
}

async fn inspect_local_repo_with_scope(
    path: &Path,
    source: &str,
    scope: &str,
) -> Option<RepoSummary> {
    if !path.join(".git").exists() {
        return None;
    }
    let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let name = canonical
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("repo")
        .to_string();
    let id = safe_repo_id(&name);

    let branch = sanitized_git()
        .arg("-C")
        .arg(&canonical)
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .await
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty());

    let remote_url = sanitized_git()
        .arg("-C")
        .arg(&canonical)
        .args(["remote", "get-url", "origin"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .await
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty());

    Some(RepoSummary {
        id,
        name,
        path: canonical.display().to_string(),
        remote_url,
        branch,
        source: source.to_string(),
        scope: scope.to_string(),
    })
}

async fn inspect_local_repo(path: &Path, source: &str) -> Option<RepoSummary> {
    let scope = if source == "local" { "local" } else { "shared" };
    inspect_local_repo_with_scope(path, source, scope).await
}

fn collect_git_dirs(root: &Path, max_depth: usize, out: &mut Vec<PathBuf>) {
    if out.len() >= 120 || !root.exists() {
        return;
    }
    if root.join(".git").exists() {
        out.push(root.to_path_buf());
        return;
    }
    if max_depth == 0 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name_s = name.to_string_lossy();
        if name_s.starts_with('.')
            || matches!(
                name_s.as_ref(),
                "node_modules" | "target" | "dist" | "build" | ".burl-data"
            )
        {
            continue;
        }
        let p = entry.path();
        if p.is_dir() {
            collect_git_dirs(&p, max_depth - 1, out);
        }
    }
}

/// Discovers cached repos under `shared_repos_dir` and optional `user_repos_dir`, as well as
/// local repositories under `allowed_roots` (or `default_repo`).
pub async fn discover_repos_for_user(
    shared_repos_dir: &Path,
    user_repos_dir: Option<&Path>,
    allowed_roots: &[PathBuf],
    default_repo: &Path,
) -> Vec<RepoSummary> {
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut results = Vec::new();

    // 1. Personal cloned repos under `<repos-dir>/users/<uid>/`
    if let Some(u_dir) = user_repos_dir {
        let mut personal_paths = Vec::new();
        collect_git_dirs(u_dir, 1, &mut personal_paths);
        for p in personal_paths {
            let canon = std::fs::canonicalize(&p).unwrap_or(p);
            if seen.insert(canon.clone()) {
                if let Some(summary) =
                    inspect_local_repo_with_scope(&canon, "cached", "personal").await
                {
                    results.push(summary);
                }
            }
        }
    }

    // 2. Shared managed cloned repos under `<repos-dir>/shared/`
    let mut cached_paths = Vec::new();
    collect_git_dirs(shared_repos_dir, 1, &mut cached_paths);
    for p in cached_paths {
        let canon = std::fs::canonicalize(&p).unwrap_or(p);
        if seen.insert(canon.clone()) {
            if let Some(summary) = inspect_local_repo_with_scope(&canon, "cached", "shared").await {
                results.push(summary);
            }
        }
    }

    // 3. Default repository itself
    if default_repo.exists() {
        let canon =
            std::fs::canonicalize(default_repo).unwrap_or_else(|_| default_repo.to_path_buf());
        if seen.insert(canon.clone()) {
            if let Some(summary) = inspect_local_repo_with_scope(&canon, "local", "local").await {
                results.push(summary);
            }
        }
    }

    // 4. Repositories under `--allowed-repo-roots` (or default_repo children/parent if unrestricted)
    let mut local_paths = Vec::new();
    if !allowed_roots.is_empty() {
        for root in allowed_roots {
            collect_git_dirs(root, 2, &mut local_paths);
        }
    } else if default_repo.join(".git").exists() {
        if let Some(parent) = default_repo.parent() {
            collect_git_dirs(parent, 1, &mut local_paths);
        }
    } else {
        collect_git_dirs(default_repo, 1, &mut local_paths);
    }

    for p in local_paths {
        let canon = std::fs::canonicalize(&p).unwrap_or(p);
        if seen.insert(canon.clone()) {
            if let Some(summary) = inspect_local_repo_with_scope(&canon, "local", "local").await {
                results.push(summary);
            }
        }
    }

    results.sort_by(|a, b| {
        a.scope
            .cmp(&b.scope)
            .then_with(|| a.source.cmp(&b.source))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });

    // Guarantee unique IDs even if two roots contain identically named repositories.
    let mut used_ids: HashSet<String> = HashSet::new();
    for repo in &mut results {
        if !used_ids.insert(repo.id.clone()) {
            let suffix = &sha256_hex(repo.path.as_bytes())[..8];
            repo.id = format!("{}-{suffix}", repo.id);
            used_ids.insert(repo.id.clone());
        }
    }

    results
}

/// Strictly resolves a repository by its discovered `id` for a specific user scope.
pub async fn resolve_repo_by_id_for_user(
    shared_repos_dir: &Path,
    user_repos_dir: Option<&Path>,
    allowed_roots: &[PathBuf],
    default_repo: &Path,
    repo_id: &str,
) -> Result<RepoSummary> {
    let clean_id = validate_repo_id(repo_id)?;
    let repos =
        discover_repos_for_user(shared_repos_dir, user_repos_dir, allowed_roots, default_repo)
            .await;
    repos
        .into_iter()
        .find(|r| r.id == clean_id)
        .ok_or_else(|| BurlError::InvalidRequest(format!("repository '{clean_id}' not found")))
}

#[cfg(test)]
pub async fn resolve_repo_by_id(
    repos_dir: &Path,
    allowed_roots: &[PathBuf],
    default_repo: &Path,
    repo_id: &str,
) -> Result<RepoSummary> {
    resolve_repo_by_id_for_user(repos_dir, None, allowed_roots, default_repo, repo_id).await
}

/// Deletes a managed cached repository strictly inside `repos_dir` (refuses local host repos).
pub async fn delete_cached_repo(repos_dir: &Path, repo_id: &str) -> Result<bool> {
    let clean_id = validate_repo_id(repo_id)?;
    let Ok(canon_root) = std::fs::canonicalize(repos_dir) else {
        return Ok(false);
    };
    let candidate = canon_root.join(&clean_id);
    if !candidate.exists() {
        return Ok(false);
    }
    let canon_target = std::fs::canonicalize(&candidate).map_err(|e| {
        BurlError::InvalidRequest(format!("failed to resolve repository '{clean_id}': {e}"))
    })?;
    if !canon_target.starts_with(&canon_root) || canon_target == canon_root {
        return Err(BurlError::Forbidden(
            "cannot delete repository outside managed shared repos directory".to_string(),
        ));
    }
    if !canon_target.join(".git").exists() {
        return Err(BurlError::InvalidState(format!(
            "directory '{clean_id}' is not a managed git repository"
        )));
    }
    tokio::fs::remove_dir_all(&canon_target).await?;
    Ok(true)
}

/// Clones a remote Git URL into `<repos_dir>/<slug>`, or fetches updates if already cloned.
pub async fn clone_or_fetch_repo(
    repos_dir: &Path,
    url: &str,
    custom_name: Option<&str>,
    auth_env: Option<&GitAuthEnv>,
) -> Result<RepoSummary> {
    let trimmed = url.trim();
    if !is_remote_git_url(trimmed) {
        return Err(BurlError::InvalidRequest(format!(
            "remote repository URL must start with https://, http://, ssh://, or git@ (got '{trimmed}')"
        )));
    }
    if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(BurlError::InvalidRequest(
            "repository URL contains invalid whitespace or control characters".to_string(),
        ));
    }

    validate_remote_git_url_ssrf(trimmed).await?;

    tokio::fs::create_dir_all(repos_dir).await?;
    let mut slug = derive_repo_slug(trimmed, custom_name)?;
    let mut target = repos_dir.join(&slug);

    // Prevent slug collision across different remote origins (e.g., github.com/org/repo vs gitlab.com/org/repo)
    if target.join(".git").exists() {
        let existing_origin = sanitized_git()
            .arg("-C")
            .arg(&target)
            .args(["remote", "get-url", "origin"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output()
            .await
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_default();

        if normalize_git_url_for_compare(&existing_origin) != normalize_git_url_for_compare(trimmed)
        {
            if custom_name.map(str::trim).filter(|s| !s.is_empty()).is_some() {
                return Err(BurlError::InvalidState(format!(
                    "cached repository directory '{slug}' already points to a different origin URL"
                )));
            }
            let url_hash = sha256_hex(normalize_git_url_for_compare(trimmed).as_bytes());
            slug = format!("{slug}-{}", &url_hash[..8]);
            target = repos_dir.join(&slug);
        }
    }

    if target.join(".git").exists() {
        let mut cmd = sanitized_git();
        cmd.args([
            "-c",
            "http.followRedirects=false",
            "-c",
            "protocol.file.allow=never",
        ])
        .arg("-C")
        .arg(&target)
        .args(["fetch", "--all", "--prune"]);
        if let Some(auth) = auth_env {
            auth.apply_to(&mut cmd);
        } else {
            cmd.env("GIT_TERMINAL_PROMPT", "0");
        }
        let out = cmd.output().await?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
            return Err(BurlError::Runner(format!(
                "git fetch failed for '{slug}': {err}"
            )));
        }
    } else {
        if target.exists() {
            return Err(BurlError::InvalidState(format!(
                "target directory '{}' already exists and is not a git repository",
                target.display()
            )));
        }
        let mut cmd = sanitized_git();
        cmd.args([
            "-c",
            "http.followRedirects=false",
            "-c",
            "protocol.file.allow=never",
            "clone",
            "--",
            trimmed,
        ])
        .arg(&target);
        if let Some(auth) = auth_env {
            auth.apply_to(&mut cmd);
        } else {
            cmd.env("GIT_TERMINAL_PROMPT", "0");
        }
        let out = cmd.output().await?;
        if !out.status.success() {
            let _ = tokio::fs::remove_dir_all(&target).await;
            let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
            return Err(BurlError::Runner(format!(
                "git clone failed for '{trimmed}': {err}"
            )));
        }
    }

    inspect_local_repo(&target, "cached").await.ok_or_else(|| {
        BurlError::Runner(format!(
            "cloned repository at '{}' is missing .git metadata",
            target.display()
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derives_safe_repo_slugs_from_remote_urls() {
        assert_eq!(
            derive_repo_slug("https://github.com/acme/burl-demo.git", None).unwrap(),
            "acme-burl-demo"
        );
        assert_eq!(
            derive_repo_slug("git@github.com:org/platform.git", None).unwrap(),
            "org-platform"
        );
        assert_eq!(
            derive_repo_slug("https://github.com/acme/burl.git", Some("my custom/name")).unwrap(),
            "my-custom-name"
        );
        assert!(derive_repo_slug("https://github.com/a/b", Some("..")).is_err());
    }

    #[tokio::test]
    async fn resolves_and_deletes_only_managed_cached_repos() {
        let tmp = std::env::temp_dir().join(format!("burl-repos-test-{}", uuid::Uuid::new_v4()));
        let repos_dir = tmp.join("repos");
        let repo_a = repos_dir.join("acme-demo");
        std::fs::create_dir_all(repo_a.join(".git")).unwrap();

        let found = resolve_repo_by_id(&repos_dir, &[], &tmp.join("nonexistent"), "acme-demo")
            .await
            .unwrap();
        assert_eq!(found.id, "acme-demo");
        assert_eq!(found.source, "cached");

        // Reject path traversal
        assert!(resolve_repo_by_id(&repos_dir, &[], &tmp, "../repos").await.is_err());
        assert!(delete_cached_repo(&repos_dir, "../repos").await.is_err());

        // Delete cached repo cleanly
        assert!(delete_cached_repo(&repos_dir, "acme-demo").await.unwrap());
        assert!(!repo_a.exists());
        assert!(!delete_cached_repo(&repos_dir, "acme-demo").await.unwrap());

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
