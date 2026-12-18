use crate::manager::WorkspaceTarget;
use crate::repos;
use crate::settings::GitAuthEnv;
use crate::workspace::GitAuthor;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use burl_agent::tools::ensure_writable_jailed_path;
use burl_core::{
    path_contains_git_component, scrub_std_command_env, sha256_hex, validate_git_ref_name,
    ApplyJobToProjectRequest, ApplyJobToProjectResponse, BurlError, JobRunner, Result,
    UploadProjectFilesRequest, UploadProjectFilesResponse, UploadedProjectFile,
};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::process::Command;
use uuid::Uuid;

pub const MAX_UPLOAD_FILES_PER_BATCH: usize = 500;
pub const MAX_UPLOAD_SINGLE_FILE_BYTES: usize = 20 * 1024 * 1024; // 20 MiB
pub const MAX_UPLOAD_TOTAL_BYTES: usize = 50 * 1024 * 1024; // 50 MiB

fn sanitized_git() -> Command {
    let mut cmd = Command::new("git");
    scrub_std_command_env(cmd.as_std_mut());
    cmd.env("GIT_TERMINAL_PROMPT", "0");
    cmd
}

fn apply_git_author(cmd: &mut Command, author: &GitAuthor) {
    cmd.arg("-c")
        .arg(format!("user.name={}", author.name))
        .arg("-c")
        .arg(format!("user.email={}", author.email));
}

pub fn derive_project_slug(name: &str) -> Result<String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(BurlError::InvalidRequest(
            "project name cannot be empty".to_string(),
        ));
    }
    let lowered = trimmed.to_ascii_lowercase();
    let mut out = String::with_capacity(lowered.len());
    let mut last_dash = false;
    for ch in lowered.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
            last_dash = false;
        } else if !last_dash && !out.is_empty() {
            out.push('-');
            last_dash = true;
        }
    }
    let clean = out.trim_matches('-').to_string();
    let truncated: String = clean.chars().take(64).collect();
    let final_slug = truncated.trim_matches('-').to_string();
    if final_slug.is_empty() || final_slug == "." || final_slug == ".." {
        let fallback = &sha256_hex(trimmed.as_bytes())[..10];
        Ok(format!("project-{fallback}"))
    } else {
        Ok(final_slug)
    }
}

pub fn unique_project_slug(base_slug: &str, projects_dir: &Path, exists_in_db: bool) -> String {
    if !exists_in_db && !projects_dir.join(base_slug).exists() {
        return base_slug.to_string();
    }
    let suffix = &Uuid::new_v4().simple().to_string()[..8];
    let prefix: String = base_slug.chars().take(54).collect();
    format!("{}-{suffix}", prefix.trim_end_matches('-'))
}

pub async fn detect_git_branch(repo_dir: &Path) -> Option<String> {
    sanitized_git()
        .arg("-C")
        .arg(repo_dir)
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .await
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty() && s != "HEAD")
}

pub async fn detect_git_remote_origin(repo_dir: &Path) -> Option<String> {
    sanitized_git()
        .arg("-C")
        .arg(repo_dir)
        .args(["remote", "get-url", "origin"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .await
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
}

async fn git_head_sha(repo_dir: &Path) -> Option<String> {
    sanitized_git()
        .arg("-C")
        .arg(repo_dir)
        .args(["rev-parse", "HEAD"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .await
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
}

fn validate_upload_rel_path(raw: &str) -> Result<String> {
    if raw.contains('\0') {
        return Err(BurlError::InvalidRequest(
            "uploaded file path contains invalid NUL byte".to_string(),
        ));
    }
    let normalized = raw.trim().replace('\\', "/");
    if normalized.starts_with('/') || normalized.starts_with('~') {
        return Err(BurlError::InvalidRequest(format!(
            "uploaded file path '{raw}' must be relative"
        )));
    }
    if normalized.len() >= 2 && normalized.as_bytes()[1] == b':' {
        return Err(BurlError::InvalidRequest(format!(
            "uploaded file path '{raw}' cannot contain drive prefix"
        )));
    }
    let mut parts = Vec::new();
    for seg in normalized.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            return Err(BurlError::InvalidRequest(format!(
                "uploaded file path '{raw}' escapes project root"
            )));
        }
        parts.push(seg);
    }
    if parts.is_empty() {
        return Err(BurlError::InvalidRequest(
            "uploaded file path cannot be empty".to_string(),
        ));
    }
    let joined = parts.join("/");
    if path_contains_git_component(&joined) {
        return Err(BurlError::Forbidden(format!(
            "refusing to upload into .git metadata path '{joined}'"
        )));
    }
    Ok(joined)
}

fn write_uploaded_files_sync(
    project_dir: &Path,
    files: &[UploadedProjectFile],
) -> Result<(Vec<String>, usize)> {
    if files.len() > MAX_UPLOAD_FILES_PER_BATCH {
        return Err(BurlError::InvalidRequest(format!(
            "too many files in one upload batch (max {MAX_UPLOAD_FILES_PER_BATCH}, got {})",
            files.len()
        )));
    }

    let mut written_paths = Vec::with_capacity(files.len());
    let mut total_bytes: usize = 0;

    for item in files {
        let clean_rel = validate_upload_rel_path(&item.path)?;
        let bytes = BASE64_STANDARD
            .decode(item.content_base64.trim())
            .map_err(|e| {
                BurlError::InvalidRequest(format!(
                    "invalid base64 content for '{}': {e}",
                    clean_rel
                ))
            })?;
        if bytes.len() > MAX_UPLOAD_SINGLE_FILE_BYTES {
            return Err(BurlError::InvalidRequest(format!(
                "file '{}' exceeds per-file upload limit ({} bytes > {} bytes)",
                clean_rel,
                bytes.len(),
                MAX_UPLOAD_SINGLE_FILE_BYTES
            )));
        }
        total_bytes = total_bytes.saturating_add(bytes.len());
        if total_bytes > MAX_UPLOAD_TOTAL_BYTES {
            return Err(BurlError::InvalidRequest(format!(
                "upload batch exceeds maximum total size ({MAX_UPLOAD_TOTAL_BYTES} bytes)"
            )));
        }

        let target = ensure_writable_jailed_path(project_dir, &clean_rel)?;
        if path_contains_git_component(&target.to_string_lossy()) {
            return Err(BurlError::Forbidden(format!(
                "refusing to write inside .git directory: '{clean_rel}'"
            )));
        }
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&target, &bytes)?;
        written_paths.push(clean_rel);
    }

    Ok((written_paths, total_bytes))
}

/// Initializes a new Upload/Empty project directory as a git repository with an initial commit
/// so branches, worktrees, diffs, and merging job changes back work uniformly.
pub async fn init_upload_project_dir(
    projects_dir: &Path,
    slug: &str,
    default_branch: Option<&str>,
    author: &GitAuthor,
    initial_files: &[UploadedProjectFile],
) -> Result<(PathBuf, String)> {
    let branch = match default_branch.map(str::trim).filter(|s| !s.is_empty()) {
        Some(b) => {
            validate_git_ref_name(b)?;
            b.to_string()
        }
        None => "main".to_string(),
    };

    tokio::fs::create_dir_all(projects_dir).await?;
    let target = projects_dir.join(slug);
    if target.exists() {
        return Err(BurlError::InvalidState(format!(
            "project directory '{}' already exists",
            target.display()
        )));
    }
    tokio::fs::create_dir_all(&target).await?;

    let init_res = sanitized_git()
        .arg("init")
        .arg("-b")
        .arg(&branch)
        .arg(&target)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .await?;

    if !init_res.status.success() {
        // Fallback for older git versions without `-b`
        let fallback = sanitized_git()
            .arg("init")
            .arg(&target)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .await?;
        if !fallback.status.success() {
            let _ = tokio::fs::remove_dir_all(&target).await;
            return Err(BurlError::Runner(format!(
                "git init failed: {}",
                String::from_utf8_lossy(&fallback.stderr).trim()
            )));
        }
        let _ = sanitized_git()
            .arg("-C")
            .arg(&target)
            .args(["symbolic-ref", "HEAD", &format!("refs/heads/{branch}")])
            .output()
            .await;
    }

    // Write initial uploaded files if any
    if !initial_files.is_empty() {
        let dir_clone = target.clone();
        let files_clone = initial_files.to_vec();
        let write_res =
            tokio::task::spawn_blocking(move || write_uploaded_files_sync(&dir_clone, &files_clone))
                .await
                .map_err(|e| BurlError::Runner(format!("upload task panicked: {e}")))?;
        if let Err(e) = write_res {
            let _ = tokio::fs::remove_dir_all(&target).await;
            return Err(e);
        }
    }

    // Create initial commit (allow-empty when project starts empty so HEAD always exists)
    let _ = sanitized_git()
        .arg("-C")
        .arg(&target)
        .args(["add", "-A"])
        .output()
        .await?;

    let commit_msg = if initial_files.is_empty() {
        "Initialize project"
    } else {
        "Initial project upload"
    };
    let mut commit_cmd = sanitized_git();
    commit_cmd.arg("-C").arg(&target);
    apply_git_author(&mut commit_cmd, author);
    let commit_out = commit_cmd
        .args(["commit", "--allow-empty", "-m", commit_msg])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .await?;
    if !commit_out.status.success() {
        let _ = tokio::fs::remove_dir_all(&target).await;
        return Err(BurlError::Runner(format!(
            "initial git commit failed: {}",
            String::from_utf8_lossy(&commit_out.stderr).trim()
        )));
    }

    let canonical = std::fs::canonicalize(&target).unwrap_or(target);
    let actual_branch = detect_git_branch(&canonical).await.unwrap_or(branch);
    Ok((canonical, actual_branch))
}

/// Clones a remote git repository into `<projects_dir>/<slug>`.
pub async fn clone_project_repo(
    projects_dir: &Path,
    slug: &str,
    url: &str,
    default_branch: Option<&str>,
    auth_env: Option<&GitAuthEnv>,
) -> Result<(PathBuf, Option<String>)> {
    let summary = repos::clone_or_fetch_repo(projects_dir, url, Some(slug), auth_env).await?;
    let path = PathBuf::from(&summary.path);

    if let Some(branch) = default_branch.map(str::trim).filter(|s| !s.is_empty()) {
        validate_git_ref_name(branch)?;
        let out = sanitized_git()
            .arg("-C")
            .arg(&path)
            .args(["checkout", branch])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .await?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
            return Err(BurlError::InvalidRequest(format!(
                "cloned repository but failed to checkout branch '{branch}': {err}"
            )));
        }
    }

    let detected_branch = detect_git_branch(&path).await.or(summary.branch);
    Ok((path, detected_branch))
}

/// Uploads a batch of files into an existing project directory and optionally commits them.
pub async fn upload_files_to_project(
    project_dir: &Path,
    req: &UploadProjectFilesRequest,
    author: &GitAuthor,
) -> Result<UploadProjectFilesResponse> {
    if req.files.is_empty() {
        return Err(BurlError::InvalidRequest(
            "no files provided in upload request".to_string(),
        ));
    }
    if !project_dir.exists() {
        return Err(BurlError::InvalidState(format!(
            "project workspace directory does not exist: {}",
            project_dir.display()
        )));
    }

    let dir_clone = project_dir.to_path_buf();
    let files_clone = req.files.clone();
    let (written_paths, total_bytes) =
        tokio::task::spawn_blocking(move || write_uploaded_files_sync(&dir_clone, &files_clone))
            .await
            .map_err(|e| BurlError::Runner(format!("upload task panicked: {e}")))??;

    let mut commit_sha = None;
    if req.auto_commit && project_dir.join(".git").exists() {
        let _ = sanitized_git()
            .arg("-C")
            .arg(project_dir)
            .args(["add", "-A"])
            .output()
            .await?;

        let status = sanitized_git()
            .arg("-C")
            .arg(project_dir)
            .args(["status", "--porcelain"])
            .stdout(Stdio::piped())
            .output()
            .await?;
        let has_changes = !String::from_utf8_lossy(&status.stdout).trim().is_empty();
        if has_changes {
            let msg = req
                .commit_message
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .unwrap_or_else(|| {
                    if written_paths.len() == 1 {
                        format!("Upload {}", written_paths[0])
                    } else {
                        format!("Upload {} files", written_paths.len())
                    }
                });
            let mut commit_cmd = sanitized_git();
            commit_cmd.arg("-C").arg(project_dir);
            apply_git_author(&mut commit_cmd, author);
            let out = commit_cmd
                .args(["commit", "-m", &msg])
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .output()
                .await?;
            if out.status.success() {
                commit_sha = git_head_sha(project_dir).await;
            }
        }
    }

    Ok(UploadProjectFilesResponse {
        uploaded_count: written_paths.len(),
        total_bytes,
        commit_sha,
        files: written_paths,
    })
}

/// Seeds a Kubernetes shared-PVC job workspace (`<pvc_mount>/job-<short12>`) from a local
/// project/repository directory on the same PVC before spawning the K8s agent Pod.
pub async fn seed_k8s_pvc_workspace_from_local_repo(
    source_repo: &Path,
    pvc_job_dir: &Path,
    base_branch: Option<&str>,
    worktree_branch: &str,
    remote_origin_url: Option<&str>,
) -> Result<()> {
    if !source_repo.exists() {
        return Err(BurlError::InvalidState(format!(
            "source project directory does not exist: {}",
            source_repo.display()
        )));
    }
    if pvc_job_dir.exists() {
        tokio::fs::remove_dir_all(pvc_job_dir).await?;
    }
    if let Some(parent) = pvc_job_dir.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }

    if source_repo.join(".git").exists() {
        let mut cmd = sanitized_git();
        cmd.args(["-c", "protocol.file.allow=always", "clone", "--no-hardlinks"]);
        if let Some(base) = base_branch.map(str::trim).filter(|s| !s.is_empty()) {
            validate_git_ref_name(base)?;
            cmd.args(["--branch", base]);
        }
        cmd.arg(source_repo).arg(pvc_job_dir);
        let out = cmd.output().await?;
        if !out.status.success() {
            let _ = tokio::fs::remove_dir_all(pvc_job_dir).await;
            return Err(BurlError::Runner(format!(
                "failed to seed Kubernetes job workspace from project: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }

        validate_git_ref_name(worktree_branch)?;
        let checkout = sanitized_git()
            .arg("-C")
            .arg(pvc_job_dir)
            .args(["checkout", "-B", worktree_branch])
            .output()
            .await?;
        if !checkout.status.success() {
            let _ = tokio::fs::remove_dir_all(pvc_job_dir).await;
            return Err(BurlError::Runner(format!(
                "failed to create isolated branch '{}' in job workspace: {}",
                worktree_branch,
                String::from_utf8_lossy(&checkout.stderr).trim()
            )));
        }

        // Preserve original remote URL on `origin` if this project was cloned from a remote repo
        if let Some(origin_url) = remote_origin_url.map(str::trim).filter(|s| !s.is_empty()) {
            let _ = sanitized_git()
                .arg("-C")
                .arg(pvc_job_dir)
                .args(["remote", "set-url", "origin", origin_url])
                .output()
                .await;
        }
    } else {
        // Non-git directory fallback: copy recursively
        let src = source_repo.to_path_buf();
        let dst = pvc_job_dir.to_path_buf();
        tokio::task::spawn_blocking(move || copy_dir_recursive(&src, &dst))
            .await
            .map_err(|e| BurlError::Runner(format!("copy workspace task panicked: {e}")))??;
    }

    Ok(())
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let ty = entry.file_type()?;
        if ty.is_symlink() {
            continue;
        }
        let target = dst.join(entry.file_name());
        if ty.is_dir() {
            copy_dir_recursive(&entry.path(), &target)?;
        } else if ty.is_file() {
            std::fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

/// Deletes a managed project directory strictly inside `projects_dir`.
/// Never deletes arbitrary host paths outside `projects_dir`.
pub async fn delete_managed_project_dir(projects_dir: &Path, workspace_path: &str) -> Result<bool> {
    let Ok(canon_root) = std::fs::canonicalize(projects_dir) else {
        return Ok(false);
    };
    let candidate = PathBuf::from(workspace_path);
    if !candidate.exists() {
        return Ok(false);
    }
    let Ok(canon_target) = std::fs::canonicalize(&candidate) else {
        return Ok(false);
    };
    if !canon_target.starts_with(&canon_root) || canon_target == canon_root {
        return Ok(false);
    }
    tokio::fs::remove_dir_all(&canon_target).await?;
    Ok(true)
}

/// Applies/merges an isolated job's changes back into the canonical Project git repository.
#[allow(clippy::too_many_arguments)]
pub async fn apply_job_to_project(
    project_dir: &Path,
    project_default_branch: Option<&str>,
    job_target: &WorkspaceTarget,
    runner: &dyn JobRunner,
    job_id: Uuid,
    job_title: &str,
    job_branch: Option<&str>,
    req: &ApplyJobToProjectRequest,
    author: &GitAuthor,
) -> Result<ApplyJobToProjectResponse> {
    if !project_dir.exists() || !project_dir.join(".git").exists() {
        return Err(BurlError::InvalidState(format!(
            "project directory '{}' is not an initialized git repository",
            project_dir.display()
        )));
    }

    // Refuse merging into a dirty project working tree so user edits are never clobbered
    let proj_status = sanitized_git()
        .arg("-C")
        .arg(project_dir)
        .args(["status", "--porcelain"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .await?;
    if !proj_status.status.success() {
        return Err(BurlError::Runner(format!(
            "failed to inspect project git status: {}",
            String::from_utf8_lossy(&proj_status.stderr).trim()
        )));
    }
    if !String::from_utf8_lossy(&proj_status.stdout).trim().is_empty() {
        return Err(BurlError::InvalidState(
            "project repository has uncommitted changes; commit or discard them in Project Git before applying a job"
                .to_string(),
        ));
    }

    let current_branch = detect_git_branch(project_dir).await;
    let target_branch = match req
        .target_branch
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(b) => {
            validate_git_ref_name(b)?;
            b.to_string()
        }
        None => current_branch
            .clone()
            .or_else(|| project_default_branch.map(ToString::to_string))
            .unwrap_or_else(|| "main".to_string()),
    };

    if current_branch.as_deref() != Some(target_branch.as_str()) {
        let co = sanitized_git()
            .arg("-C")
            .arg(project_dir)
            .args(["checkout", &target_branch])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .await?;
        if !co.status.success() {
            return Err(BurlError::InvalidState(format!(
                "failed to checkout project branch '{target_branch}': {}",
                String::from_utf8_lossy(&co.stderr).trim()
            )));
        }
    }

    let short = &job_id.simple().to_string()[..8];
    let default_msg = format!("Apply job '{job_title}' ({short})");
    let commit_msg = req
        .commit_message
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&default_msg);

    match job_target {
        WorkspaceTarget::Local(job_ws) => {
            if !job_ws.exists() || !job_ws.join(".git").exists() {
                return Err(BurlError::InvalidState(
                    "job workspace is unavailable or is not a git repository".to_string(),
                ));
            }

            // Capture any uncommitted agent changes in the job workspace first
            if req.commit_uncommitted {
                let job_status = sanitized_git()
                    .arg("-C")
                    .arg(job_ws)
                    .args(["status", "--porcelain"])
                    .stdout(Stdio::piped())
                    .output()
                    .await?;
                if !String::from_utf8_lossy(&job_status.stdout).trim().is_empty() {
                    let _ = sanitized_git()
                        .arg("-C")
                        .arg(job_ws)
                        .args(["add", "-A"])
                        .output()
                        .await?;
                    let mut c = sanitized_git();
                    c.arg("-C").arg(job_ws);
                    apply_git_author(&mut c, author);
                    let out = c
                        .args(["commit", "-m", &format!("Job {short}: capture workspace changes")])
                        .stdout(Stdio::piped())
                        .stderr(Stdio::piped())
                        .output()
                        .await?;
                    if !out.status.success() {
                        return Err(BurlError::Runner(format!(
                            "failed to commit uncommitted job changes before applying: {}",
                            String::from_utf8_lossy(&out.stderr).trim()
                        )));
                    }
                }
            }

            let temp_ref = format!("refs/burl-apply/job-{short}");
            let fetch_out = sanitized_git()
                .arg("-C")
                .arg(project_dir)
                .args(["-c", "protocol.file.allow=always", "fetch", "--force"])
                .arg(job_ws)
                .arg(format!("HEAD:{temp_ref}"))
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .output()
                .await?;
            if !fetch_out.status.success() {
                return Err(BurlError::Runner(format!(
                    "failed to fetch commits from job workspace: {}",
                    String::from_utf8_lossy(&fetch_out.stderr).trim()
                )));
            }

            let ahead_out = sanitized_git()
                .arg("-C")
                .arg(project_dir)
                .args(["rev-list", "--count", &format!("HEAD..{temp_ref}")])
                .stdout(Stdio::piped())
                .output()
                .await?;
            let ahead_count: usize = String::from_utf8_lossy(&ahead_out.stdout)
                .trim()
                .parse()
                .unwrap_or(0);

            if ahead_count == 0 {
                let _ = sanitized_git()
                    .arg("-C")
                    .arg(project_dir)
                    .args(["update-ref", "-d", &temp_ref])
                    .output()
                    .await;
                return Ok(ApplyJobToProjectResponse {
                    ok: true,
                    target_branch,
                    source_branch: job_branch.map(ToString::to_string),
                    commit_sha: git_head_sha(project_dir).await,
                    summary: "Project is already up to date with this job's changes".to_string(),
                    task_marked_done: false,
                });
            }

            let before_sha = git_head_sha(project_dir).await;

            let merge_result = if req.squash {
                let sq = sanitized_git()
                    .arg("-C")
                    .arg(project_dir)
                    .args(["merge", "--squash", &temp_ref])
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .output()
                    .await?;
                if !sq.status.success() {
                    let conflict_msg = collect_conflict_message(project_dir, &sq.stderr).await;
                    let _ = sanitized_git()
                        .arg("-C")
                        .arg(project_dir)
                        .args(["reset", "--hard", "HEAD"])
                        .output()
                        .await;
                    let _ = sanitized_git()
                        .arg("-C")
                        .arg(project_dir)
                        .args(["update-ref", "-d", &temp_ref])
                        .output()
                        .await;
                    return Err(BurlError::InvalidState(conflict_msg));
                }
                let mut c = sanitized_git();
                c.arg("-C").arg(project_dir);
                apply_git_author(&mut c, author);
                c.args(["commit", "-m", commit_msg])
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .output()
                    .await?
            } else {
                let mut m = sanitized_git();
                m.arg("-C").arg(project_dir);
                apply_git_author(&mut m, author);
                m.args(["merge", "--no-ff", "-m", commit_msg, &temp_ref])
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .output()
                    .await?
            };

            let _ = sanitized_git()
                .arg("-C")
                .arg(project_dir)
                .args(["update-ref", "-d", &temp_ref])
                .output()
                .await;

            if !merge_result.status.success() {
                let conflict_msg =
                    collect_conflict_message(project_dir, &merge_result.stderr).await;
                let _ = sanitized_git()
                    .arg("-C")
                    .arg(project_dir)
                    .args(["merge", "--abort"])
                    .output()
                    .await;
                return Err(BurlError::InvalidState(conflict_msg));
            }

            let after_sha = git_head_sha(project_dir).await;
            let shortstat = match (&before_sha, &after_sha) {
                (Some(b), Some(a)) if b != a => sanitized_git()
                    .arg("-C")
                    .arg(project_dir)
                    .args(["diff", "--shortstat", b, a])
                    .stdout(Stdio::piped())
                    .output()
                    .await
                    .ok()
                    .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                    .filter(|s| !s.is_empty()),
                _ => None,
            };

            let summary = match shortstat {
                Some(stat) => format!("Merged {ahead_count} commit(s) into {target_branch} ({stat})"),
                None => format!("Merged {ahead_count} commit(s) into {target_branch}"),
            };

            Ok(ApplyJobToProjectResponse {
                ok: true,
                target_branch,
                source_branch: job_branch.map(ToString::to_string),
                commit_sha: after_sha,
                summary,
                task_marked_done: false,
            })
        }
        WorkspaceTarget::RemoteExec(remote_job_id) => {
            let patch_out = runner
                .exec_command(
                    *remote_job_id,
                    vec![
                        "sh".to_string(),
                        "-c".to_string(),
                        "cd /workspace && git add -N . && git diff HEAD".to_string(),
                    ],
                    None,
                )
                .await?
                .ok_or_else(|| {
                    BurlError::InvalidState(
                        "remote job workspace is no longer reachable to extract patch".to_string(),
                    )
                })?;

            if patch_out.exit_code != 0 {
                return Err(BurlError::Runner(format!(
                    "failed to extract diff from remote job pod: {}",
                    String::from_utf8_lossy(&patch_out.stderr).trim()
                )));
            }
            if patch_out.stdout.is_empty() {
                return Ok(ApplyJobToProjectResponse {
                    ok: true,
                    target_branch,
                    source_branch: job_branch.map(ToString::to_string),
                    commit_sha: git_head_sha(project_dir).await,
                    summary: "No uncommitted changes found in remote job pod".to_string(),
                    task_marked_done: false,
                });
            }

            let mut apply = sanitized_git();
            apply
                .arg("-C")
                .arg(project_dir)
                .args(["apply", "--index", "--3way", "-"])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            let mut child = apply.spawn()?;
            if let Some(mut stdin) = child.stdin.take() {
                use tokio::io::AsyncWriteExt;
                stdin.write_all(&patch_out.stdout).await?;
            }
            let out = child.wait_with_output().await?;
            if !out.status.success() {
                let _ = sanitized_git()
                    .arg("-C")
                    .arg(project_dir)
                    .args(["reset", "--hard", "HEAD"])
                    .output()
                    .await;
                return Err(BurlError::InvalidState(format!(
                    "failed to apply patch cleanly onto '{target_branch}': {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                )));
            }

            let mut c = sanitized_git();
            c.arg("-C").arg(project_dir);
            apply_git_author(&mut c, author);
            let commit_out = c
                .args(["commit", "-m", commit_msg])
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .output()
                .await?;
            if !commit_out.status.success() {
                return Err(BurlError::Runner(format!(
                    "failed to commit applied patch: {}",
                    String::from_utf8_lossy(&commit_out.stderr).trim()
                )));
            }

            Ok(ApplyJobToProjectResponse {
                ok: true,
                target_branch,
                source_branch: job_branch.map(ToString::to_string),
                commit_sha: git_head_sha(project_dir).await,
                summary: "Applied remote job patch into project repository".to_string(),
                task_marked_done: false,
            })
        }
    }
}

async fn collect_conflict_message(project_dir: &Path, stderr: &[u8]) -> String {
    let conflicted = sanitized_git()
        .arg("-C")
        .arg(project_dir)
        .args(["diff", "--name-only", "--diff-filter=U"])
        .stdout(Stdio::piped())
        .output()
        .await
        .ok()
        .map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default();

    if !conflicted.is_empty() {
        format!("merge conflict in: {conflicted} (merge aborted; project left clean)")
    } else {
        let err = String::from_utf8_lossy(stderr).trim().to_string();
        format!("failed to merge job changes into project: {err}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derives_safe_project_slugs() {
        assert_eq!(derive_project_slug("My Cool App!").unwrap(), "my-cool-app");
        assert_eq!(derive_project_slug("  API v2.0  ").unwrap(), "api-v2-0");
        assert!(derive_project_slug("   ").is_err());
    }

    #[test]
    fn rejects_unsafe_upload_paths() {
        assert!(validate_upload_rel_path("../secret").is_err());
        assert!(validate_upload_rel_path("/etc/passwd").is_err());
        assert!(validate_upload_rel_path(".git/config").is_err());
        assert!(validate_upload_rel_path("sub/.git/HEAD").is_err());
        assert_eq!(
            validate_upload_rel_path("src/main.rs").unwrap(),
            "src/main.rs"
        );
    }

    #[tokio::test]
    async fn init_upload_seed_and_apply_job_roundtrip() {
        let tmp = std::env::temp_dir().join(format!("burl-proj-ops-{}", Uuid::new_v4()));
        let projects_dir = tmp.join("projects");
        let author = GitAuthor {
            name: "Tester".to_string(),
            email: "tester@burl.local".to_string(),
        };

        let initial = vec![UploadedProjectFile {
            path: "README.md".to_string(),
            content_base64: BASE64_STANDARD.encode("# Demo\n"),
        }];
        let (proj_dir, branch) =
            init_upload_project_dir(&projects_dir, "demo", Some("main"), &author, &initial)
                .await
                .unwrap();
        assert_eq!(branch, "main");
        assert!(proj_dir.join("README.md").exists());

        // Upload another file
        let up = upload_files_to_project(
            &proj_dir,
            &UploadProjectFilesRequest {
                files: vec![UploadedProjectFile {
                    path: "src/app.txt".to_string(),
                    content_base64: BASE64_STANDARD.encode("v1\n"),
                }],
                auto_commit: true,
                commit_message: Some("Add src/app.txt".to_string()),
            },
            &author,
        )
        .await
        .unwrap();
        assert_eq!(up.uploaded_count, 1);
        assert!(up.commit_sha.is_some());

        // Seed an isolated job workspace (same mechanism used for K8s shared PVC)
        let job_id = Uuid::new_v4();
        let job_ws = tmp.join("job-ws");
        seed_k8s_pvc_workspace_from_local_repo(&proj_dir, &job_ws, Some("main"), "burl/test1234", None)
            .await
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(job_ws.join("src/app.txt")).unwrap(),
            "v1\n"
        );

        // Simulate agent editing a file without committing
        std::fs::write(job_ws.join("src/app.txt"), "v2 from agent\n").unwrap();

        let dummy_runner = burl_runner_local::LocalWorktreeRunner::new(tmp.join("wt")).unwrap();
        let res = apply_job_to_project(
            &proj_dir,
            Some("main"),
            &WorkspaceTarget::Local(job_ws.clone()),
            &dummy_runner,
            job_id,
            "Update app",
            Some("burl/test1234"),
            &ApplyJobToProjectRequest {
                target_branch: Some("main".to_string()),
                commit_message: Some("Apply agent update".to_string()),
                squash: false,
                commit_uncommitted: true,
                mark_task_done: false,
            },
            &author,
        )
        .await
        .unwrap();
        assert!(res.ok);
        assert!(res.commit_sha.is_some());
        assert_eq!(
            std::fs::read_to_string(proj_dir.join("src/app.txt")).unwrap(),
            "v2 from agent\n"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
