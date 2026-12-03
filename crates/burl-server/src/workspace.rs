use burl_agent::tools::resolve_jailed_path;
use burl_core::{validate_git_ref_name, BurlError, Result, CONTROL_PLANE_SECRET_ENVS};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::process::Stdio;
use tokio::process::Command;

const MAX_READ_BYTES: u64 = 2 * 1024 * 1024; // 2 MiB
const MAX_UNTRACKED_DIFF_FILES: usize = 25;
const MAX_INDEX_FILES: usize = 3000;

fn sanitized_cmd(program: &str) -> Command {
    let mut cmd = Command::new(program);
    for secret_key in CONTROL_PLANE_SECRET_ENVS {
        cmd.env_remove(secret_key);
    }
    cmd
}

/// Checks whether a directory entry stays strictly inside `canonical_root` (blocking external symlinks).
fn entry_stays_in_root(
    canonical_root: &Path,
    entry: &std::fs::DirEntry,
) -> Option<(bool, bool, u64)> {
    let ft = entry.file_type().ok()?;
    if ft.is_symlink() {
        let target = std::fs::canonicalize(entry.path()).ok()?;
        if !target.starts_with(canonical_root) {
            return None;
        }
        let meta = std::fs::metadata(&target).ok()?;
        Some((
            meta.is_dir(),
            meta.is_file(),
            if meta.is_file() { meta.len() } else { 0 },
        ))
    } else {
        let meta = entry.metadata().ok()?;
        Some((
            ft.is_dir(),
            ft.is_file(),
            if ft.is_file() { meta.len() } else { 0 },
        ))
    }
}

#[derive(Debug, Serialize)]
pub struct FileEntry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub size: u64,
}

#[derive(Debug, Serialize)]
pub struct FileContentResponse {
    pub path: String,
    pub content: String,
    pub size: usize,
    pub is_binary: bool,
}

#[derive(Debug, Deserialize)]
pub struct WriteFileRequest {
    pub path: String,
    pub content: String,
}

#[derive(Debug, Serialize)]
pub struct GitChangedFile {
    pub path: String,
    pub status: String,
    pub staged: bool,
    pub unstaged: bool,
}

#[derive(Debug, Serialize)]
pub struct GitStatusResponse {
    pub is_git_repo: bool,
    pub branch: Option<String>,
    pub clean: bool,
    pub files: Vec<GitChangedFile>,
}

#[derive(Debug, Serialize)]
pub struct GitDiffResponse {
    pub is_git_repo: bool,
    pub path: Option<String>,
    pub diff: String,
}

#[derive(Debug, Deserialize)]
pub struct GitCommitRequest {
    pub message: String,
    #[serde(default = "default_true")]
    pub stage_all: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Serialize)]
pub struct GitActionResponse {
    pub ok: bool,
    pub output: String,
}

#[derive(Debug, Deserialize)]
pub struct GitCreatePrRequest {
    pub title: String,
    #[serde(default)]
    pub body: String,
    pub base: Option<String>,
    #[serde(default)]
    pub draft: bool,
}

#[derive(Debug, Serialize)]
pub struct GitCreatePrResponse {
    pub ok: bool,
    pub url: Option<String>,
    pub output: String,
}

pub fn list_directory(workspace: &Path, rel_path: &str) -> Result<Vec<FileEntry>> {
    let rel = if rel_path.trim().is_empty() {
        "."
    } else {
        rel_path.trim()
    };
    let dir = resolve_jailed_path(workspace, rel)?;
    if !dir.is_dir() {
        return Err(BurlError::InvalidRequest(format!(
            "'{rel}' is not a directory"
        )));
    }

    let canonical_root =
        std::fs::canonicalize(workspace).unwrap_or_else(|_| workspace.to_path_buf());

    let mut entries = Vec::new();
    for item in std::fs::read_dir(&dir)? {
        let item = item?;
        let name = item.file_name().to_string_lossy().to_string();
        if name == ".git" {
            continue;
        }
        let Some((is_dir, _, size)) = entry_stays_in_root(&canonical_root, &item) else {
            continue;
        };
        let path = item.path();
        let rel_display = path
            .strip_prefix(&canonical_root)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");

        entries.push(FileEntry {
            name,
            path: rel_display,
            is_dir,
            size,
        });
    }

    entries.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });

    Ok(entries)
}

/// Recursively indexes up to `MAX_INDEX_FILES` relative file paths inside `workspace`
/// for instant `Cmd+P` quick file search, skipping noisy build/dependency directories.
pub fn list_file_index(workspace: &Path) -> Result<Vec<String>> {
    let canonical_root =
        std::fs::canonicalize(workspace).unwrap_or_else(|_| workspace.to_path_buf());
    let mut files = Vec::new();
    let mut stack = vec![canonical_root.clone()];

    while let Some(dir) = stack.pop() {
        if files.len() >= MAX_INDEX_FILES {
            break;
        }
        let entries = match std::fs::read_dir(&dir) {
            Ok(rd) => rd,
            Err(_) => continue,
        };
        for item in entries.flatten() {
            if files.len() >= MAX_INDEX_FILES {
                break;
            }
            let name = item.file_name().to_string_lossy().to_string();
            if name == ".git" {
                continue;
            }
            let Some((is_dir, is_file, _)) = entry_stays_in_root(&canonical_root, &item) else {
                continue;
            };
            let path = item.path();
            if is_dir {
                if matches!(
                    name.as_str(),
                    "node_modules"
                        | "target"
                        | ".burl-data"
                        | "dist"
                        | "build"
                        | ".next"
                        | "__pycache__"
                        | ".venv"
                        | "venv"
                ) {
                    continue;
                }
                stack.push(path);
            } else if is_file {
                if let Ok(rel) = path.strip_prefix(&canonical_root) {
                    files.push(rel.to_string_lossy().replace('\\', "/"));
                }
            }
        }
    }

    files.sort_by_key(|a| a.to_lowercase());
    Ok(files)
}

pub fn read_workspace_file(workspace: &Path, rel_path: &str) -> Result<FileContentResponse> {
    let target = resolve_jailed_path(workspace, rel_path)?;
    let meta = std::fs::metadata(&target)?;
    if !meta.is_file() {
        return Err(BurlError::InvalidRequest(format!(
            "'{rel_path}' is not a file"
        )));
    }
    if meta.len() > MAX_READ_BYTES {
        return Err(BurlError::InvalidRequest(format!(
            "file exceeds 2 MiB editor limit ({} bytes)",
            meta.len()
        )));
    }

    let bytes = std::fs::read(&target)?;
    let is_binary = bytes.iter().take(8192).any(|&b| b == 0);
    if is_binary {
        return Ok(FileContentResponse {
            path: rel_path.to_string(),
            content: String::new(),
            size: bytes.len(),
            is_binary: true,
        });
    }

    let content = String::from_utf8_lossy(&bytes).into_owned();
    Ok(FileContentResponse {
        path: rel_path.to_string(),
        size: bytes.len(),
        content,
        is_binary: false,
    })
}

pub fn write_workspace_file(workspace: &Path, req: &WriteFileRequest) -> Result<()> {
    if req.content.len() as u64 > MAX_READ_BYTES {
        return Err(BurlError::InvalidRequest(format!(
            "content exceeds 2 MiB editor limit ({} bytes)",
            req.content.len()
        )));
    }
    let target = resolve_jailed_path(workspace, &req.path)?;
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&target, &req.content)?;
    Ok(())
}

async fn is_git_workspace(workspace: &Path) -> bool {
    sanitized_cmd("git")
        .arg("-C")
        .arg(workspace)
        .args(["rev-parse", "--is-inside-work-tree"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await
        .map(|s| s.success())
        .unwrap_or(false)
}

pub async fn git_status(workspace: &Path) -> Result<GitStatusResponse> {
    if !is_git_workspace(workspace).await {
        return Ok(GitStatusResponse {
            is_git_repo: false,
            branch: None,
            clean: true,
            files: Vec::new(),
        });
    }

    let branch_out = sanitized_cmd("git")
        .arg("-C")
        .arg(workspace)
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .await?;

    let branch = branch_out
        .status
        .success()
        .then(|| {
            String::from_utf8_lossy(&branch_out.stdout)
                .trim()
                .to_string()
        })
        .filter(|s| !s.is_empty());

    let out = sanitized_cmd("git")
        .arg("-C")
        .arg(workspace)
        .args(["status", "--porcelain=v1", "-uall"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .await?;

    let stdout = String::from_utf8_lossy(&out.stdout);
    let mut files = Vec::new();
    for line in stdout.lines() {
        if line.len() < 4 {
            continue;
        }
        let x = line.as_bytes()[0] as char;
        let y = line.as_bytes()[1] as char;
        let raw_path = line[3..].trim();
        let path = raw_path
            .rsplit(" -> ")
            .next()
            .unwrap_or(raw_path)
            .trim_matches('"')
            .to_string();

        let status = if x == '?' && y == '?' {
            "??".to_string()
        } else {
            format!("{x}{y}").trim().to_string()
        };

        files.push(GitChangedFile {
            path,
            status,
            staged: x != ' ' && x != '?',
            unstaged: y != ' ',
        });
    }

    let clean = files.is_empty();
    Ok(GitStatusResponse {
        is_git_repo: true,
        branch,
        clean,
        files,
    })
}

async fn synthesize_untracked_diff(workspace: &Path, rel_path: &str) -> Result<String> {
    let full = resolve_jailed_path(workspace, rel_path)?;
    if !full.is_file() {
        return Ok(String::new());
    }
    let synth = sanitized_cmd("git")
        .arg("-C")
        .arg(workspace)
        .args(["diff", "--no-index", "--", "/dev/null", rel_path])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .await?;
    Ok(String::from_utf8_lossy(&synth.stdout).into_owned())
}

pub async fn git_diff(workspace: &Path, path_filter: Option<&str>) -> Result<GitDiffResponse> {
    if !is_git_workspace(workspace).await {
        return Ok(GitDiffResponse {
            is_git_repo: false,
            path: path_filter.map(ToString::to_string),
            diff: String::new(),
        });
    }

    let clean_path = path_filter.map(str::trim).filter(|s| !s.is_empty());

    // Diff against HEAD if HEAD exists, otherwise working tree diff
    let has_head = sanitized_cmd("git")
        .arg("-C")
        .arg(workspace)
        .args(["rev-parse", "--verify", "HEAD"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await
        .map(|s| s.success())
        .unwrap_or(false);

    let mut cmd = sanitized_cmd("git");
    cmd.arg("-C").arg(workspace).arg("diff");
    if has_head {
        cmd.arg("HEAD");
    }
    if let Some(p) = clean_path {
        let _ = resolve_jailed_path(workspace, p)?;
        cmd.arg("--").arg(p);
    }

    let out = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .await?;

    let mut diff = String::from_utf8_lossy(&out.stdout).into_owned();

    if let Some(p) = clean_path {
        // If diff is empty for a specific untracked file, synthesize a unified diff against /dev/null
        if diff.trim().is_empty() {
            diff = synthesize_untracked_diff(workspace, p).await?;
        }
    } else {
        // Append synthesized diffs for untracked new files when viewing all changes
        let untracked_out = sanitized_cmd("git")
            .arg("-C")
            .arg(workspace)
            .args(["ls-files", "--others", "--exclude-standard"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output()
            .await?;

        if untracked_out.status.success() {
            let list = String::from_utf8_lossy(&untracked_out.stdout);
            for rel in list.lines().take(MAX_UNTRACKED_DIFF_FILES) {
                let rel = rel.trim();
                if rel.is_empty() {
                    continue;
                }
                if let Ok(piece) = synthesize_untracked_diff(workspace, rel).await {
                    if !piece.is_empty() {
                        if !diff.is_empty() && !diff.ends_with('\n') {
                            diff.push('\n');
                        }
                        diff.push_str(&piece);
                    }
                }
            }
        }
    }

    Ok(GitDiffResponse {
        is_git_repo: true,
        path: clean_path.map(ToString::to_string),
        diff,
    })
}

pub async fn git_commit(workspace: &Path, req: &GitCommitRequest) -> Result<GitActionResponse> {
    if !is_git_workspace(workspace).await {
        return Err(BurlError::InvalidState(
            "workspace is not a git repository".to_string(),
        ));
    }
    if req.message.trim().is_empty() {
        return Err(BurlError::InvalidRequest(
            "commit message cannot be empty".to_string(),
        ));
    }

    if req.stage_all {
        let add_out = sanitized_cmd("git")
            .arg("-C")
            .arg(workspace)
            .args(["add", "-A"])
            .output()
            .await?;
        if !add_out.status.success() {
            return Err(BurlError::Runner(
                String::from_utf8_lossy(&add_out.stderr).trim().to_string(),
            ));
        }
    }

    let out = sanitized_cmd("git")
        .arg("-C")
        .arg(workspace)
        .args(["commit", "-m", req.message.trim()])
        .output()
        .await?;

    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
    .trim()
    .to_string();

    if !out.status.success() {
        return Err(BurlError::Runner(if combined.is_empty() {
            "git commit failed".to_string()
        } else {
            combined
        }));
    }

    Ok(GitActionResponse {
        ok: true,
        output: combined,
    })
}

pub async fn git_push(workspace: &Path) -> Result<GitActionResponse> {
    if !is_git_workspace(workspace).await {
        return Err(BurlError::InvalidState(
            "workspace is not a git repository".to_string(),
        ));
    }

    let branch_out = sanitized_cmd("git")
        .arg("-C")
        .arg(workspace)
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .output()
        .await?;

    let branch = String::from_utf8_lossy(&branch_out.stdout)
        .trim()
        .to_string();
    if branch.is_empty() || branch == "HEAD" {
        return Err(BurlError::InvalidState(
            "cannot push detached HEAD".to_string(),
        ));
    }
    validate_git_ref_name(&branch)?;

    let out = sanitized_cmd("git")
        .arg("-C")
        .arg(workspace)
        .args(["push", "-u", "origin", "--", &branch])
        .output()
        .await?;

    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
    .trim()
    .to_string();

    if !out.status.success() {
        return Err(BurlError::Runner(if combined.is_empty() {
            "git push failed".to_string()
        } else {
            combined
        }));
    }

    Ok(GitActionResponse {
        ok: true,
        output: combined,
    })
}

pub async fn git_create_pr(
    workspace: &Path,
    req: &GitCreatePrRequest,
) -> Result<GitCreatePrResponse> {
    if !is_git_workspace(workspace).await {
        return Err(BurlError::InvalidState(
            "workspace is not a git repository".to_string(),
        ));
    }
    let title = req.title.trim();
    if title.is_empty() {
        return Err(BurlError::InvalidRequest(
            "PR title cannot be empty".to_string(),
        ));
    }

    let mut cmd = sanitized_cmd("gh");
    cmd.current_dir(workspace)
        .args(["pr", "create", "--title", title, "--body", req.body.trim()]);

    if let Some(base) = req.base.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        validate_git_ref_name(base)?;
        cmd.args(["--base", base]);
    }
    if req.draft {
        cmd.arg("--draft");
    }

    let out = cmd.output().await.map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            BurlError::InvalidRequest(
                "GitHub CLI (`gh`) not found on PATH. Install `gh` and run `gh auth login` to create PRs directly from Burl."
                    .to_string(),
            )
        } else {
            BurlError::Io(e)
        }
    })?;

    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    let combined = [stdout.as_str(), stderr.as_str()]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n");

    if !out.status.success() {
        return Err(BurlError::Runner(if combined.is_empty() {
            "gh pr create failed".to_string()
        } else {
            combined
        }));
    }

    let url = combined
        .split_whitespace()
        .find(|tok| tok.starts_with("https://") || tok.starts_with("http://"))
        .map(ToString::to_string);

    Ok(GitCreatePrResponse {
        ok: true,
        url,
        output: combined,
    })
}
