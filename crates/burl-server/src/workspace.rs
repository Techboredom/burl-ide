use burl_agent::tools::resolve_jailed_path;
use burl_core::{
    validate_git_ref_name, BurlError, ExecOutput, JobRunner, Result, CONTROL_PLANE_SECRET_ENVS,
};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::process::Stdio;
use tokio::process::Command;
use uuid::Uuid;

const MAX_READ_BYTES: u64 = 2 * 1024 * 1024; // 2 MiB
const MAX_UNTRACKED_DIFF_FILES: usize = 25;
const MAX_INDEX_FILES: usize = 3000;
const REMOTE_WORKSPACE_ROOT: &str = "/workspace";

fn sanitized_cmd(program: &str) -> Command {
    let mut cmd = Command::new(program);
    for secret_key in CONTROL_PLANE_SECRET_ENVS {
        cmd.env_remove(secret_key);
    }
    cmd
}

/// Validates and normalizes a workspace-relative path for remote `pods/exec` operations,
/// rejecting traversal (`..`), absolute paths, NUL bytes, and Windows drive prefixes.
pub fn validate_remote_rel_path(rel: &str, allow_root: bool) -> Result<String> {
    if rel.contains('\0') {
        return Err(BurlError::InvalidRequest(
            "path contains invalid NUL byte".to_string(),
        ));
    }
    let trimmed = rel.trim().replace('\\', "/");
    if trimmed.starts_with('/') || trimmed.starts_with('~') {
        return Err(BurlError::InvalidRequest(
            "absolute or home-relative workspace paths are not allowed".to_string(),
        ));
    }
    if trimmed.len() >= 2 && trimmed.as_bytes()[1] == b':' {
        return Err(BurlError::InvalidRequest(
            "drive-prefixed paths are not allowed".to_string(),
        ));
    }

    let mut segments = Vec::new();
    for seg in trimmed.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            return Err(BurlError::InvalidRequest(
                "path traversal outside workspace is not allowed".to_string(),
            ));
        }
        segments.push(seg);
    }

    if segments.is_empty() {
        if allow_root {
            return Ok(".".to_string());
        }
        return Err(BurlError::InvalidRequest(
            "file path cannot be empty".to_string(),
        ));
    }

    Ok(segments.join("/"))
}

fn remote_full_path(clean_rel: &str) -> String {
    if clean_rel == "." {
        REMOTE_WORKSPACE_ROOT.to_string()
    } else {
        format!("{REMOTE_WORKSPACE_ROOT}/{clean_rel}")
    }
}

async fn run_remote_exec(
    runner: &dyn JobRunner,
    job_id: Uuid,
    cmd: Vec<String>,
    stdin: Option<Vec<u8>>,
) -> Result<ExecOutput> {
    runner
        .exec_command(job_id, cmd, stdin)
        .await?
        .ok_or_else(|| {
            BurlError::InvalidState(
                "active runner does not support remote workspace command execution".to_string(),
            )
        })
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

#[derive(Debug, Serialize, PartialEq, Eq)]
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

pub fn parse_git_status_porcelain(stdout: &str) -> Vec<GitChangedFile> {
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
    files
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

pub async fn list_directory_remote(
    runner: &dyn JobRunner,
    job_id: Uuid,
    rel_path: &str,
) -> Result<Vec<FileEntry>> {
    let clean_rel = validate_remote_rel_path(rel_path, true)?;
    let full = remote_full_path(&clean_rel);

    let script = concat!(
        "dir=\"$1\"; ",
        "if [ ! -d \"$dir\" ]; then echo \"not a directory\" >&2; exit 2; fi; ",
        "for item in \"$dir\"/* \"$dir\"/.[!.]* \"$dir\"/..?*; do ",
        "  [ -e \"$item\" ] || continue; ",
        "  [ -L \"$item\" ] && continue; ",
        "  name=\"$(basename -- \"$item\")\"; ",
        "  [ \"$name\" = \".git\" ] && continue; ",
        "  if [ -d \"$item\" ]; then ",
        "    printf 'D\\t0\\t%s\\n' \"$name\"; ",
        "  elif [ -f \"$item\" ]; then ",
        "    sz=$(wc -c < \"$item\" 2>/dev/null || echo 0); ",
        "    printf 'F\\t%s\\t%s\\n' \"$(echo $sz)\" \"$name\"; ",
        "  fi; ",
        "done"
    );

    let out = run_remote_exec(
        runner,
        job_id,
        vec![
            "/bin/sh".to_string(),
            "-c".to_string(),
            script.to_string(),
            "_".to_string(),
            full,
        ],
        None,
    )
    .await?;

    if out.exit_code != 0 {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(BurlError::InvalidRequest(if stderr.is_empty() {
            format!("'{rel_path}' is not a directory")
        } else {
            stderr
        }));
    }

    let stdout = String::from_utf8_lossy(&out.stdout);
    let mut entries = Vec::new();
    for line in stdout.lines() {
        let mut parts = line.splitn(3, '\t');
        let Some(kind) = parts.next() else { continue };
        let Some(size_str) = parts.next() else {
            continue;
        };
        let Some(name) = parts.next() else { continue };
        if name.is_empty() || name == ".git" {
            continue;
        }
        let is_dir = kind == "D";
        let size = size_str.trim().parse::<u64>().unwrap_or(0);
        let rel_display = if clean_rel == "." {
            name.to_string()
        } else {
            format!("{clean_rel}/{name}")
        };
        entries.push(FileEntry {
            name: name.to_string(),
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

pub async fn list_file_index_remote(runner: &dyn JobRunner, job_id: Uuid) -> Result<Vec<String>> {
    let script = format!(
        "cd {REMOTE_WORKSPACE_ROOT} && find . \\( -name .git -o -name node_modules -o -name target -o -name .burl-data -o -name dist -o -name build -o -name .next -o -name __pycache__ -o -name .venv -o -name venv \\) -prune -o -type f -print | head -n {MAX_INDEX_FILES}"
    );
    let out = run_remote_exec(
        runner,
        job_id,
        vec!["/bin/sh".to_string(), "-c".to_string(), script],
        None,
    )
    .await?;

    let stdout = String::from_utf8_lossy(&out.stdout);
    let mut files: Vec<String> = stdout
        .lines()
        .filter_map(|line| {
            let trimmed = line.trim().strip_prefix("./").unwrap_or(line.trim());
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        })
        .take(MAX_INDEX_FILES)
        .collect();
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

pub async fn read_workspace_file_remote(
    runner: &dyn JobRunner,
    job_id: Uuid,
    rel_path: &str,
) -> Result<FileContentResponse> {
    let clean_rel = validate_remote_rel_path(rel_path, false)?;
    let full = remote_full_path(&clean_rel);
    let script = format!(
        "f=\"$1\"; if [ -L \"$f\" ] || [ ! -f \"$f\" ]; then echo 'not a file' >&2; exit 2; fi; sz=$(wc -c < \"$f\"); if [ \"$sz\" -gt {MAX_READ_BYTES} ]; then echo \"file exceeds 2 MiB editor limit ($sz bytes)\" >&2; exit 3; fi; exec cat -- \"$f\""
    );

    let out = run_remote_exec(
        runner,
        job_id,
        vec![
            "/bin/sh".to_string(),
            "-c".to_string(),
            script,
            "_".to_string(),
            full,
        ],
        None,
    )
    .await?;

    if out.exit_code != 0 {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(BurlError::InvalidRequest(if stderr.is_empty() {
            format!("failed to read '{clean_rel}'")
        } else {
            stderr
        }));
    }

    let bytes = out.stdout;
    let is_binary = bytes.iter().take(8192).any(|&b| b == 0);
    if is_binary {
        return Ok(FileContentResponse {
            path: clean_rel,
            content: String::new(),
            size: bytes.len(),
            is_binary: true,
        });
    }

    let size = bytes.len();
    let content = String::from_utf8_lossy(&bytes).into_owned();
    Ok(FileContentResponse {
        path: clean_rel,
        size,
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

pub async fn write_workspace_file_remote(
    runner: &dyn JobRunner,
    job_id: Uuid,
    req: &WriteFileRequest,
) -> Result<()> {
    if req.content.len() as u64 > MAX_READ_BYTES {
        return Err(BurlError::InvalidRequest(format!(
            "content exceeds 2 MiB editor limit ({} bytes)",
            req.content.len()
        )));
    }
    let clean_rel = validate_remote_rel_path(&req.path, false)?;
    let full = remote_full_path(&clean_rel);
    let script =
        "f=\"$1\"; if [ -L \"$f\" ]; then echo 'refusing to write symlink' >&2; exit 2; fi; mkdir -p -- \"$(dirname -- \"$f\")\" && cat > \"$f\"";

    let out = run_remote_exec(
        runner,
        job_id,
        vec![
            "/bin/sh".to_string(),
            "-c".to_string(),
            script.to_string(),
            "_".to_string(),
            full,
        ],
        Some(req.content.as_bytes().to_vec()),
    )
    .await?;

    if out.exit_code != 0 {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(BurlError::Runner(if stderr.is_empty() {
            format!("failed to write remote file '{clean_rel}'")
        } else {
            stderr
        }));
    }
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

async fn is_git_workspace_remote(runner: &dyn JobRunner, job_id: Uuid) -> Result<bool> {
    let out = run_remote_exec(
        runner,
        job_id,
        vec![
            "git".to_string(),
            "-C".to_string(),
            REMOTE_WORKSPACE_ROOT.to_string(),
            "rev-parse".to_string(),
            "--is-inside-work-tree".to_string(),
        ],
        None,
    )
    .await?;
    Ok(out.exit_code == 0)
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

    let files = parse_git_status_porcelain(&String::from_utf8_lossy(&out.stdout));
    let clean = files.is_empty();
    Ok(GitStatusResponse {
        is_git_repo: true,
        branch,
        clean,
        files,
    })
}

pub async fn git_status_remote(runner: &dyn JobRunner, job_id: Uuid) -> Result<GitStatusResponse> {
    if !is_git_workspace_remote(runner, job_id).await? {
        return Ok(GitStatusResponse {
            is_git_repo: false,
            branch: None,
            clean: true,
            files: Vec::new(),
        });
    }

    let branch_out = run_remote_exec(
        runner,
        job_id,
        vec![
            "git".to_string(),
            "-C".to_string(),
            REMOTE_WORKSPACE_ROOT.to_string(),
            "rev-parse".to_string(),
            "--abbrev-ref".to_string(),
            "HEAD".to_string(),
        ],
        None,
    )
    .await?;
    let branch = (branch_out.exit_code == 0)
        .then(|| {
            String::from_utf8_lossy(&branch_out.stdout)
                .trim()
                .to_string()
        })
        .filter(|s| !s.is_empty());

    let status_out = run_remote_exec(
        runner,
        job_id,
        vec![
            "git".to_string(),
            "-C".to_string(),
            REMOTE_WORKSPACE_ROOT.to_string(),
            "status".to_string(),
            "--porcelain=v1".to_string(),
            "-uall".to_string(),
        ],
        None,
    )
    .await?;

    let files = parse_git_status_porcelain(&String::from_utf8_lossy(&status_out.stdout));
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

async fn synthesize_untracked_diff_remote(
    runner: &dyn JobRunner,
    job_id: Uuid,
    clean_rel: &str,
) -> Result<String> {
    let out = run_remote_exec(
        runner,
        job_id,
        vec![
            "git".to_string(),
            "-C".to_string(),
            REMOTE_WORKSPACE_ROOT.to_string(),
            "diff".to_string(),
            "--no-index".to_string(),
            "--".to_string(),
            "/dev/null".to_string(),
            clean_rel.to_string(),
        ],
        None,
    )
    .await?;
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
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

pub async fn git_diff_remote(
    runner: &dyn JobRunner,
    job_id: Uuid,
    path_filter: Option<&str>,
) -> Result<GitDiffResponse> {
    if !is_git_workspace_remote(runner, job_id).await? {
        return Ok(GitDiffResponse {
            is_git_repo: false,
            path: path_filter.map(ToString::to_string),
            diff: String::new(),
        });
    }

    let clean_path = match path_filter.map(str::trim).filter(|s| !s.is_empty()) {
        Some(p) => Some(validate_remote_rel_path(p, false)?),
        None => None,
    };

    let head_check = run_remote_exec(
        runner,
        job_id,
        vec![
            "git".to_string(),
            "-C".to_string(),
            REMOTE_WORKSPACE_ROOT.to_string(),
            "rev-parse".to_string(),
            "--verify".to_string(),
            "HEAD".to_string(),
        ],
        None,
    )
    .await?;

    let mut args = vec![
        "git".to_string(),
        "-C".to_string(),
        REMOTE_WORKSPACE_ROOT.to_string(),
        "diff".to_string(),
    ];
    if head_check.exit_code == 0 {
        args.push("HEAD".to_string());
    }
    if let Some(ref p) = clean_path {
        args.push("--".to_string());
        args.push(p.clone());
    }

    let out = run_remote_exec(runner, job_id, args, None).await?;
    let mut diff = String::from_utf8_lossy(&out.stdout).into_owned();

    if let Some(ref p) = clean_path {
        if diff.trim().is_empty() {
            diff = synthesize_untracked_diff_remote(runner, job_id, p).await?;
        }
    } else {
        let untracked = run_remote_exec(
            runner,
            job_id,
            vec![
                "git".to_string(),
                "-C".to_string(),
                REMOTE_WORKSPACE_ROOT.to_string(),
                "ls-files".to_string(),
                "--others".to_string(),
                "--exclude-standard".to_string(),
            ],
            None,
        )
        .await?;
        if untracked.exit_code == 0 {
            let list = String::from_utf8_lossy(&untracked.stdout);
            for rel in list.lines().take(MAX_UNTRACKED_DIFF_FILES) {
                let rel = rel.trim();
                if rel.is_empty() {
                    continue;
                }
                if let Ok(valid) = validate_remote_rel_path(rel, false) {
                    if let Ok(piece) = synthesize_untracked_diff_remote(runner, job_id, &valid).await
                    {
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
    }

    Ok(GitDiffResponse {
        is_git_repo: true,
        path: clean_path,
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

pub async fn git_commit_remote(
    runner: &dyn JobRunner,
    job_id: Uuid,
    req: &GitCommitRequest,
) -> Result<GitActionResponse> {
    if !is_git_workspace_remote(runner, job_id).await? {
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
        let add_out = run_remote_exec(
            runner,
            job_id,
            vec![
                "git".to_string(),
                "-C".to_string(),
                REMOTE_WORKSPACE_ROOT.to_string(),
                "add".to_string(),
                "-A".to_string(),
            ],
            None,
        )
        .await?;
        if add_out.exit_code != 0 {
            return Err(BurlError::Runner(
                String::from_utf8_lossy(&add_out.stderr).trim().to_string(),
            ));
        }
    }

    let out = run_remote_exec(
        runner,
        job_id,
        vec![
            "git".to_string(),
            "-C".to_string(),
            REMOTE_WORKSPACE_ROOT.to_string(),
            "commit".to_string(),
            "-m".to_string(),
            req.message.trim().to_string(),
        ],
        None,
    )
    .await?;

    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
    .trim()
    .to_string();

    if out.exit_code != 0 {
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

pub async fn git_push_remote(runner: &dyn JobRunner, job_id: Uuid) -> Result<GitActionResponse> {
    if !is_git_workspace_remote(runner, job_id).await? {
        return Err(BurlError::InvalidState(
            "workspace is not a git repository".to_string(),
        ));
    }

    let branch_out = run_remote_exec(
        runner,
        job_id,
        vec![
            "git".to_string(),
            "-C".to_string(),
            REMOTE_WORKSPACE_ROOT.to_string(),
            "rev-parse".to_string(),
            "--abbrev-ref".to_string(),
            "HEAD".to_string(),
        ],
        None,
    )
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

    let out = run_remote_exec(
        runner,
        job_id,
        vec![
            "git".to_string(),
            "-C".to_string(),
            REMOTE_WORKSPACE_ROOT.to_string(),
            "push".to_string(),
            "-u".to_string(),
            "origin".to_string(),
            "--".to_string(),
            branch,
        ],
        None,
    )
    .await?;

    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
    .trim()
    .to_string();

    if out.exit_code != 0 {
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

pub async fn git_create_pr_remote(
    runner: &dyn JobRunner,
    job_id: Uuid,
    req: &GitCreatePrRequest,
) -> Result<GitCreatePrResponse> {
    if !is_git_workspace_remote(runner, job_id).await? {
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

    // Pass all arguments as positional parameters to `sh -c` so no shell escaping issues occur.
    let mut cmd = vec![
        "/bin/sh".to_string(),
        "-c".to_string(),
        format!("cd {REMOTE_WORKSPACE_ROOT} && exec gh \"$@\""),
        "_".to_string(),
        "pr".to_string(),
        "create".to_string(),
        "--title".to_string(),
        title.to_string(),
        "--body".to_string(),
        req.body.trim().to_string(),
    ];

    if let Some(base) = req.base.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        validate_git_ref_name(base)?;
        cmd.push("--base".to_string());
        cmd.push(base.to_string());
    }
    if req.draft {
        cmd.push("--draft".to_string());
    }

    let out = run_remote_exec(runner, job_id, cmd, None).await?;
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    let combined = [stdout.as_str(), stderr.as_str()]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n");

    if out.exit_code != 0 {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_remote_relative_paths_safely() {
        assert_eq!(validate_remote_rel_path("", true).unwrap(), ".");
        assert_eq!(validate_remote_rel_path(".", true).unwrap(), ".");
        assert!(validate_remote_rel_path("", false).is_err());
        assert_eq!(
            validate_remote_rel_path("./src/main.rs", false).unwrap(),
            "src/main.rs"
        );
        assert!(validate_remote_rel_path("../etc/passwd", false).is_err());
        assert!(validate_remote_rel_path("src/../../etc/passwd", false).is_err());
        assert!(validate_remote_rel_path("/etc/passwd", false).is_err());
        assert!(validate_remote_rel_path("a\0b", false).is_err());
    }

    #[test]
    fn parses_git_porcelain_output() {
        let sample = "M  src/lib.rs\n M Cargo.toml\n?? new_file.txt\nR  old.rs -> new.rs\n";
        let files = parse_git_status_porcelain(sample);
        assert_eq!(files.len(), 4);
        assert_eq!(files[0].path, "src/lib.rs");
        assert!(files[0].staged && !files[0].unstaged);
        assert_eq!(files[1].path, "Cargo.toml");
        assert!(!files[1].staged && files[1].unstaged);
        assert_eq!(files[2].path, "new_file.txt");
        assert_eq!(files[2].status, "??");
        assert_eq!(files[3].path, "new.rs");
    }
}
