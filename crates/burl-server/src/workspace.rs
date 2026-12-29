use crate::settings::GitAuthEnv;
use burl_agent::tools::{ensure_writable_jailed_path, resolve_jailed_path};
use burl_core::{
    path_contains_git_component, scrub_std_command_env, validate_git_ref_name, BurlError,
    ExecOutput, JobRunner, Result,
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
    scrub_std_command_env(cmd.as_std_mut());
    cmd
}

/// POSIX shell snippet verifying a target path (and its deepest existing ancestor)
/// resolves strictly within `/workspace` and never crosses any `.git` component.
const REMOTE_JAIL_CHECK_FN: &str = concat!(
    r#"check_jail() { "#,
    r#"  p="$1"; "#,
    r#"  cur="$p"; "#,
    r#"  while [ ! -e "$cur" ] && [ ! -L "$cur" ]; do "#,
    r#"    nxt="$(dirname -- "$cur")"; "#,
    r#"    [ "$nxt" = "$cur" ] && break; "#,
    r#"    cur="$nxt"; "#,
    r#"  done; "#,
    r#"  if [ -L "$cur" ]; then echo 'symlink path rejected' >&2; exit 2; fi; "#,
    r#"  real="$(readlink -f -- "$cur" 2>/dev/null || realpath -- "$cur" 2>/dev/null || (cd -- "$cur" 2>/dev/null && pwd -P))"; "#,
    r#"  case "$real" in "#,
    r#"    /workspace|/workspace/*) ;; "#,
    r#"    *) echo 'path escapes /workspace' >&2; exit 2 ;; "#,
    r#"  esac; "#,
    r#"  case "$real" in "#,
    r#"    /workspace/.git|/workspace/.git/*|*/.git|*/.git/*) echo 'refusing to access .git' >&2; exit 2 ;; "#,
    r#"  esac; "#,
    r#"}; "#
);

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
    #[serde(default)]
    pub forge_kind: Option<crate::forge::ForgeKind>,
}

#[derive(Debug, Serialize)]
pub struct GitCreatePrResponse {
    pub ok: bool,
    pub url: Option<String>,
    pub output: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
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
        "{REMOTE_JAIL_CHECK_FN}f=\"$1\"; check_jail \"$f\"; if [ -L \"$f\" ] || [ ! -f \"$f\" ]; then echo 'not a file' >&2; exit 2; fi; sz=$(wc -c < \"$f\"); if [ \"$sz\" -gt {MAX_READ_BYTES} ]; then echo \"file exceeds 2 MiB editor limit ($sz bytes)\" >&2; exit 3; fi; exec cat -- \"$f\""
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
    if is_protected_git_path(&req.path) {
        return Err(BurlError::InvalidRequest(
            "refusing to write workspace root or .git metadata".to_string(),
        ));
    }
    let target = ensure_writable_jailed_path(workspace, &req.path)?;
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
    if is_protected_git_path(&clean_rel) {
        return Err(BurlError::InvalidRequest(
            "refusing to write workspace root or .git metadata".to_string(),
        ));
    }
    let full = remote_full_path(&clean_rel);
    let script = format!(
        "{REMOTE_JAIL_CHECK_FN}f=\"$1\"; check_jail \"$f\"; if [ -L \"$f\" ]; then echo 'refusing to write symlink' >&2; exit 2; fi; mkdir -p -- \"$(dirname -- \"$f\")\" && check_jail \"$(dirname -- \"$f\")\" && cat > \"$f\""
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

/// Execution target for workspace git commands: either a local/PVC directory or a remote K8s Pod.
#[derive(Clone, Copy)]
pub enum WorkspaceExec<'a> {
    Local(&'a Path),
    Remote {
        runner: &'a dyn JobRunner,
        job_id: Uuid,
    },
}

struct CmdOutput {
    ok: bool,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

impl CmdOutput {
    fn stdout_str(&self) -> std::borrow::Cow<'_, str> {
        String::from_utf8_lossy(&self.stdout)
    }

    fn stderr_trimmed(&self) -> String {
        String::from_utf8_lossy(&self.stderr).trim().to_string()
    }

    fn combined(&self) -> String {
        format!(
            "{}{}",
            String::from_utf8_lossy(&self.stdout),
            String::from_utf8_lossy(&self.stderr)
        )
        .trim()
        .to_string()
    }
}

impl WorkspaceExec<'_> {
    async fn run_git(
        &self,
        args: &[&str],
        auth: Option<&GitAuthEnv>,
        extra_env: &[(&str, &str)],
    ) -> Result<CmdOutput> {
        match *self {
            WorkspaceExec::Local(workspace) => {
                let mut cmd = sanitized_cmd("git");
                cmd.arg("-C").arg(workspace).args(args);
                if let Some(a) = auth {
                    a.apply_to(&mut cmd);
                } else {
                    cmd.env("GIT_TERMINAL_PROMPT", "0");
                }
                for (k, v) in extra_env {
                    cmd.env(k, v);
                }
                let out = cmd.output().await?;
                Ok(CmdOutput {
                    ok: out.status.success(),
                    stdout: out.stdout,
                    stderr: out.stderr,
                })
            }
            WorkspaceExec::Remote { runner, job_id } => {
                let mut cmd = Vec::with_capacity(args.len() + 3);
                cmd.push("git".to_string());
                cmd.push("-C".to_string());
                cmd.push(REMOTE_WORKSPACE_ROOT.to_string());
                cmd.extend(args.iter().map(|s| (*s).to_string()));
                let out = run_remote_exec(runner, job_id, cmd, None).await?;
                Ok(CmdOutput {
                    ok: out.exit_code == 0,
                    stdout: out.stdout,
                    stderr: out.stderr,
                })
            }
        }
    }

    async fn is_git_repo(&self) -> Result<bool> {
        Ok(self
            .run_git(&["rev-parse", "--is-inside-work-tree"], None, &[])
            .await?
            .ok)
    }

    async fn ensure_git_repo(&self) -> Result<()> {
        if !self.is_git_repo().await? {
            return Err(BurlError::InvalidState(
                "workspace is not a git repository".to_string(),
            ));
        }
        Ok(())
    }

    async fn current_branch(&self) -> Result<Option<String>> {
        let out = self
            .run_git(&["rev-parse", "--abbrev-ref", "HEAD"], None, &[])
            .await?;
        Ok(out
            .ok
            .then(|| out.stdout_str().trim().to_string())
            .filter(|s| !s.is_empty()))
    }

    pub async fn is_git_repository(&self) -> Result<bool> {
        self.is_git_repo().await
    }

    pub async fn current_branch_name(&self) -> Result<Option<String>> {
        self.current_branch().await
    }

    pub async fn remote_origin_url(&self) -> Option<String> {
        let out = self
            .run_git(&["remote", "get-url", "origin"], None, &[])
            .await
            .ok()?;
        out.ok
            .then(|| out.stdout_str().trim().to_string())
            .filter(|s| !s.is_empty())
    }

    pub async fn default_base_branch(&self) -> Option<String> {
        let out = self
            .run_git(&["symbolic-ref", "--short", "refs/remotes/origin/HEAD"], None, &[])
            .await
            .ok()?;
        if out.ok {
            let trimmed = out.stdout_str().trim().to_string();
            if let Some(branch) = trimmed.strip_prefix("origin/") {
                if !branch.is_empty() {
                    return Some(branch.to_string());
                }
            }
        }
        for candidate in ["main", "master"] {
            if let Ok(check) = self
                .run_git(
                    &["rev-parse", "--verify", &format!("refs/remotes/origin/{candidate}")],
                    None,
                    &[],
                )
                .await
            {
                if check.ok {
                    return Some(candidate.to_string());
                }
            }
        }
        None
    }

    fn validate_rel_path(&self, rel: &str) -> Result<String> {
        match *self {
            WorkspaceExec::Local(ws) => {
                let _ = resolve_jailed_path(ws, rel)?;
                Ok(rel.to_string())
            }
            WorkspaceExec::Remote { .. } => validate_remote_rel_path(rel, false),
        }
    }
}

fn git_action_result(out: &CmdOutput, default_err: &str, default_ok: Option<String>) -> Result<GitActionResponse> {
    let combined = out.combined();
    if !out.ok {
        return Err(BurlError::Runner(if combined.is_empty() {
            default_err.to_string()
        } else {
            combined
        }));
    }
    Ok(GitActionResponse {
        ok: true,
        output: if combined.is_empty() {
            default_ok.unwrap_or_default()
        } else {
            combined
        },
    })
}

pub async fn git_status(exec: WorkspaceExec<'_>) -> Result<GitStatusResponse> {
    if !exec.is_git_repo().await? {
        return Ok(GitStatusResponse {
            is_git_repo: false,
            branch: None,
            clean: true,
            files: Vec::new(),
        });
    }

    let branch = exec.current_branch().await?;
    let out = exec
        .run_git(&["status", "--porcelain=v1", "-uall"], None, &[])
        .await?;
    let files = parse_git_status_porcelain(&out.stdout_str());
    let clean = files.is_empty();
    Ok(GitStatusResponse {
        is_git_repo: true,
        branch,
        clean,
        files,
    })
}

async fn synthesize_untracked_diff(exec: WorkspaceExec<'_>, rel_path: &str) -> Result<String> {
    if let WorkspaceExec::Local(ws) = exec {
        let full = resolve_jailed_path(ws, rel_path)?;
        if !full.is_file() {
            return Ok(String::new());
        }
    }
    let out = exec
        .run_git(&["diff", "--no-index", "--", "/dev/null", rel_path], None, &[])
        .await?;
    Ok(out.stdout_str().into_owned())
}

pub async fn git_diff(
    exec: WorkspaceExec<'_>,
    path_filter: Option<&str>,
) -> Result<GitDiffResponse> {
    if !exec.is_git_repo().await? {
        return Ok(GitDiffResponse {
            is_git_repo: false,
            path: path_filter.map(ToString::to_string),
            diff: String::new(),
        });
    }

    let clean_path = match path_filter.map(str::trim).filter(|s| !s.is_empty()) {
        Some(p) => Some(exec.validate_rel_path(p)?),
        None => None,
    };

    let has_head = exec
        .run_git(&["rev-parse", "--verify", "HEAD"], None, &[])
        .await?
        .ok;

    let mut args = vec!["diff"];
    if has_head {
        args.push("HEAD");
    }
    if let Some(ref p) = clean_path {
        args.push("--");
        args.push(p.as_str());
    }

    let out = exec.run_git(&args, None, &[]).await?;
    let mut diff = out.stdout_str().into_owned();

    if let Some(ref p) = clean_path {
        if diff.trim().is_empty() {
            diff = synthesize_untracked_diff(exec, p).await?;
        }
    } else {
        let untracked = exec
            .run_git(&["ls-files", "--others", "--exclude-standard"], None, &[])
            .await?;
        if untracked.ok {
            for rel in untracked.stdout_str().lines().take(MAX_UNTRACKED_DIFF_FILES) {
                let rel = rel.trim();
                if rel.is_empty() {
                    continue;
                }
                let Ok(valid) = exec.validate_rel_path(rel) else {
                    continue;
                };
                if let Ok(piece) = synthesize_untracked_diff(exec, &valid).await {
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
        path: clean_path,
        diff,
    })
}

#[derive(Debug, Clone)]
pub struct GitAuthor {
    pub name: String,
    pub email: String,
}

pub async fn git_commit(
    exec: WorkspaceExec<'_>,
    req: &GitCommitRequest,
    author: Option<&GitAuthor>,
) -> Result<GitActionResponse> {
    exec.ensure_git_repo().await?;
    let msg = req.message.trim();
    if msg.is_empty() {
        return Err(BurlError::InvalidRequest(
            "commit message cannot be empty".to_string(),
        ));
    }

    if req.stage_all {
        let add_out = exec.run_git(&["add", "-A"], None, &[]).await?;
        if !add_out.ok {
            return Err(BurlError::Runner(add_out.stderr_trimmed()));
        }
    }

    let mut owned_args: Vec<String> = Vec::new();
    let mut extra_env: Vec<(&str, &str)> = Vec::new();
    if let Some(a) = author {
        owned_args.push("-c".to_string());
        owned_args.push(format!("user.name={}", a.name));
        owned_args.push("-c".to_string());
        owned_args.push(format!("user.email={}", a.email));
        extra_env.push(("GIT_AUTHOR_NAME", a.name.as_str()));
        extra_env.push(("GIT_AUTHOR_EMAIL", a.email.as_str()));
        extra_env.push(("GIT_COMMITTER_NAME", a.name.as_str()));
        extra_env.push(("GIT_COMMITTER_EMAIL", a.email.as_str()));
    }
    owned_args.push("commit".to_string());
    owned_args.push("-m".to_string());
    owned_args.push(msg.to_string());

    let arg_refs: Vec<&str> = owned_args.iter().map(String::as_str).collect();
    let out = exec.run_git(&arg_refs, None, &extra_env).await?;
    git_action_result(&out, "git commit failed", None)
}

pub async fn git_push(
    exec: WorkspaceExec<'_>,
    auth: Option<&GitAuthEnv>,
) -> Result<GitActionResponse> {
    exec.ensure_git_repo().await?;
    let branch = exec.current_branch().await?.unwrap_or_default();
    if branch.is_empty() || branch == "HEAD" {
        return Err(BurlError::InvalidState(
            "cannot push detached HEAD".to_string(),
        ));
    }
    validate_git_ref_name(&branch)?;

    let out = exec
        .run_git(&["push", "-u", "origin", "--", &branch], auth, &[])
        .await?;
    if !out.ok && auth.is_none() {
        let combined = out.combined();
        let lower = combined.to_ascii_lowercase();
        if lower.contains("could not read username")
            || lower.contains("terminal prompts disabled")
            || lower.contains("authentication failed")
        {
            let origin_hint = exec
                .remote_origin_url()
                .await
                .and_then(|u| crate::settings::extract_git_host(&u))
                .map(|h| format!(" for host '{h}'"))
                .unwrap_or_default();
            return Err(BurlError::Runner(format!(
                "{combined}\nHint: No matching Git credential was found{origin_hint}. Open Settings → Git Auth and add an HTTPS PAT credential matching that host (or switch the repo remote to SSH with an SSH Key)."
            )));
        }
    }
    git_action_result(&out, "git push failed", None)
}

pub async fn git_create_pr(
    exec: WorkspaceExec<'_>,
    req: &GitCreatePrRequest,
) -> Result<GitCreatePrResponse> {
    exec.ensure_git_repo().await?;
    let title = req.title.trim();
    if title.is_empty() {
        return Err(BurlError::InvalidRequest(
            "PR title cannot be empty".to_string(),
        ));
    }

    let mut gh_args = vec![
        "pr".to_string(),
        "create".to_string(),
        "--title".to_string(),
        title.to_string(),
        "--body".to_string(),
        req.body.trim().to_string(),
    ];
    if let Some(base) = req.base.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        validate_git_ref_name(base)?;
        gh_args.push("--base".to_string());
        gh_args.push(base.to_string());
    }
    if req.draft {
        gh_args.push("--draft".to_string());
    }

    let out = match exec {
        WorkspaceExec::Local(workspace) => {
            let raw = sanitized_cmd("gh")
                .current_dir(workspace)
                .args(&gh_args)
                .output()
                .await
                .map_err(|e| {
                    if e.kind() == std::io::ErrorKind::NotFound {
                        BurlError::InvalidRequest(
                            "GitHub CLI (`gh`) not found on PATH. Install `gh` and run `gh auth login` to create PRs directly from Burl."
                                .to_string(),
                        )
                    } else {
                        BurlError::Io(e)
                    }
                })?;
            CmdOutput {
                ok: raw.status.success(),
                stdout: raw.stdout,
                stderr: raw.stderr,
            }
        }
        WorkspaceExec::Remote { runner, job_id } => {
            // Pass all arguments as positional parameters to `sh -c` so no shell escaping issues occur.
            let mut cmd = vec![
                "/bin/sh".to_string(),
                "-c".to_string(),
                format!("cd {REMOTE_WORKSPACE_ROOT} && exec gh \"$@\""),
                "_".to_string(),
            ];
            cmd.extend(gh_args);
            let raw = run_remote_exec(runner, job_id, cmd, None).await?;
            CmdOutput {
                ok: raw.exit_code == 0,
                stdout: raw.stdout,
                stderr: raw.stderr,
            }
        }
    };

    let stdout = out.stdout_str().trim().to_string();
    let stderr = out.stderr_trimmed();
    let combined = [stdout.as_str(), stderr.as_str()]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n");

    if !out.ok {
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
        provider: Some("gh-cli".to_string()),
    })
}

// ---------------------------------------------------------------------------
// Phase 7B — Workspace-Wide Text Search, File Management & Expanded Git
// ---------------------------------------------------------------------------

const MAX_SEARCH_MATCHES_DEFAULT: usize = 200;
const MAX_SEARCH_FILE_BYTES: u64 = 1024 * 1024; // 1 MiB per file during search

#[derive(Debug, Clone, Serialize)]
pub struct WorkspaceSearchMatch {
    pub path: String,
    pub line: usize,
    pub text: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct WorkspaceSearchResponse {
    pub query: String,
    pub matches: Vec<WorkspaceSearchMatch>,
    pub truncated: bool,
}

#[derive(Debug, Deserialize)]
pub struct MkdirRequest {
    pub path: String,
}

#[derive(Debug, Deserialize)]
pub struct RenamePathRequest {
    pub from: String,
    pub to: String,
}

#[derive(Debug, Deserialize)]
pub struct GitPathRequest {
    pub path: Option<String>,
    #[serde(default)]
    pub all: bool,
}

#[derive(Debug, Deserialize)]
pub struct GitDiscardRequest {
    pub path: String,
}

#[derive(Debug, Deserialize)]
pub struct GitCheckoutRequest {
    pub branch: String,
    #[serde(default)]
    pub create: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct GitBranchesResponse {
    pub is_git_repo: bool,
    pub current: Option<String>,
    pub branches: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct GitLogEntry {
    pub hash: String,
    pub short_hash: String,
    pub author: String,
    pub date: String,
    pub subject: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct GitLogResponse {
    pub is_git_repo: bool,
    pub commits: Vec<GitLogEntry>,
}

fn is_protected_git_path(rel: &str) -> bool {
    let norm = rel.trim().replace('\\', "/");
    let clean = norm.trim_start_matches("./").trim_end_matches('/');
    clean.is_empty() || clean == "." || path_contains_git_component(clean)
}

pub fn search_workspace(
    workspace: &Path,
    query: &str,
    limit: usize,
) -> Result<WorkspaceSearchResponse> {
    let q = query.trim();
    if q.is_empty() {
        return Ok(WorkspaceSearchResponse {
            query: String::new(),
            matches: Vec::new(),
            truncated: false,
        });
    }
    let max_matches = limit.clamp(1, 500);
    let needle = q.to_lowercase();

    let canonical_root =
        std::fs::canonicalize(workspace).unwrap_or_else(|_| workspace.to_path_buf());
    let mut stack = vec![canonical_root.clone()];
    let mut matches = Vec::new();
    let mut truncated = false;

    while let Some(dir) = stack.pop() {
        if matches.len() >= max_matches {
            truncated = true;
            break;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut dir_entries: Vec<_> = entries.flatten().collect();
        dir_entries.sort_by_key(|e| e.file_name());

        for item in dir_entries {
            if matches.len() >= max_matches {
                truncated = true;
                break;
            }
            let name = item.file_name().to_string_lossy().to_string();
            if name == ".git" {
                continue;
            }
            let Some((is_dir, is_file, size)) = entry_stays_in_root(&canonical_root, &item) else {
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
            } else if is_file && size <= MAX_SEARCH_FILE_BYTES {
                let Ok(bytes) = std::fs::read(&path) else {
                    continue;
                };
                if bytes.iter().take(4096).any(|&b| b == 0) {
                    continue;
                }
                let text = String::from_utf8_lossy(&bytes);
                let Ok(rel) = path.strip_prefix(&canonical_root) else {
                    continue;
                };
                let rel_str = rel.to_string_lossy().replace('\\', "/");
                for (idx, line) in text.lines().enumerate() {
                    if line.to_lowercase().contains(&needle) {
                        let snippet: String = line.trim().chars().take(240).collect();
                        matches.push(WorkspaceSearchMatch {
                            path: rel_str.clone(),
                            line: idx + 1,
                            text: snippet,
                        });
                        if matches.len() >= max_matches {
                            truncated = true;
                            break;
                        }
                    }
                }
            }
        }
    }

    Ok(WorkspaceSearchResponse {
        query: q.to_string(),
        matches,
        truncated,
    })
}

pub async fn search_workspace_remote(
    runner: &dyn JobRunner,
    job_id: Uuid,
    query: &str,
    limit: usize,
) -> Result<WorkspaceSearchResponse> {
    let q = query.trim();
    if q.is_empty() {
        return Ok(WorkspaceSearchResponse {
            query: String::new(),
            matches: Vec::new(),
            truncated: false,
        });
    }
    let max_matches = limit.clamp(1, 500);
    let script = format!(
        "cd {REMOTE_WORKSPACE_ROOT} && grep -rnIF --exclude-dir=.git --exclude-dir=node_modules --exclude-dir=target --exclude-dir=dist --exclude-dir=build --exclude-dir=.burl-data -- \"$1\" . 2>/dev/null | head -n {}",
        max_matches + 1
    );
    let out = run_remote_exec(
        runner,
        job_id,
        vec![
            "/bin/sh".to_string(),
            "-c".to_string(),
            script,
            "_".to_string(),
            q.to_string(),
        ],
        None,
    )
    .await?;

    let stdout = String::from_utf8_lossy(&out.stdout);
    let mut matches = Vec::new();
    let mut truncated = false;
    for line in stdout.lines() {
        if matches.len() >= max_matches {
            truncated = true;
            break;
        }
        let mut parts = line.splitn(3, ':');
        let Some(raw_path) = parts.next() else {
            continue;
        };
        let Some(line_num_str) = parts.next() else {
            continue;
        };
        let Some(text) = parts.next() else {
            continue;
        };
        let Ok(line_num) = line_num_str.parse::<usize>() else {
            continue;
        };
        let clean_path = raw_path.strip_prefix("./").unwrap_or(raw_path).to_string();
        matches.push(WorkspaceSearchMatch {
            path: clean_path,
            line: line_num,
            text: text.trim().chars().take(240).collect(),
        });
    }

    Ok(WorkspaceSearchResponse {
        query: q.to_string(),
        matches,
        truncated,
    })
}

pub fn create_directory(workspace: &Path, rel_path: &str) -> Result<String> {
    if is_protected_git_path(rel_path) {
        return Err(BurlError::InvalidRequest(
            "refusing to create workspace root or .git directory".to_string(),
        ));
    }
    let target = ensure_writable_jailed_path(workspace, rel_path)?;
    std::fs::create_dir_all(&target)?;
    Ok(rel_path.trim().to_string())
}

pub async fn create_directory_remote(
    runner: &dyn JobRunner,
    job_id: Uuid,
    rel_path: &str,
) -> Result<String> {
    let clean = validate_remote_rel_path(rel_path, false)?;
    if is_protected_git_path(&clean) {
        return Err(BurlError::InvalidRequest(
            "refusing to create workspace root or .git directory".to_string(),
        ));
    }
    let full = remote_full_path(&clean);
    let script = format!("{REMOTE_JAIL_CHECK_FN}d=\"$1\"; check_jail \"$d\"; mkdir -p -- \"$d\"");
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
        return Err(BurlError::Runner(
            String::from_utf8_lossy(&out.stderr).trim().to_string(),
        ));
    }
    Ok(clean)
}

pub fn rename_path(workspace: &Path, req: &RenamePathRequest) -> Result<()> {
    if is_protected_git_path(&req.from) || is_protected_git_path(&req.to) {
        return Err(BurlError::InvalidRequest(
            "refusing to rename workspace root or .git metadata".to_string(),
        ));
    }
    let from = ensure_writable_jailed_path(workspace, &req.from)?;
    let to = ensure_writable_jailed_path(workspace, &req.to)?;
    if !from.exists() {
        return Err(BurlError::InvalidRequest(format!(
            "source path '{}' does not exist",
            req.from
        )));
    }
    if to.exists() {
        return Err(BurlError::InvalidState(format!(
            "destination path '{}' already exists",
            req.to
        )));
    }
    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::rename(&from, &to)?;
    Ok(())
}

pub async fn rename_path_remote(
    runner: &dyn JobRunner,
    job_id: Uuid,
    req: &RenamePathRequest,
) -> Result<()> {
    let from_clean = validate_remote_rel_path(&req.from, false)?;
    let to_clean = validate_remote_rel_path(&req.to, false)?;
    if is_protected_git_path(&from_clean) || is_protected_git_path(&to_clean) {
        return Err(BurlError::InvalidRequest(
            "refusing to rename workspace root or .git metadata".to_string(),
        ));
    }
    let from_full = remote_full_path(&from_clean);
    let to_full = remote_full_path(&to_clean);
    let script = format!(
        "{REMOTE_JAIL_CHECK_FN}src=\"$1\"; dst=\"$2\"; check_jail \"$src\"; check_jail \"$dst\"; if [ ! -e \"$src\" ]; then echo 'source does not exist' >&2; exit 2; fi; if [ -e \"$dst\" ]; then echo 'destination already exists' >&2; exit 3; fi; mkdir -p -- \"$(dirname -- \"$dst\")\" && mv -- \"$src\" \"$dst\""
    );
    let out = run_remote_exec(
        runner,
        job_id,
        vec![
            "/bin/sh".to_string(),
            "-c".to_string(),
            script,
            "_".to_string(),
            from_full,
            to_full,
        ],
        None,
    )
    .await?;
    if out.exit_code != 0 {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(BurlError::InvalidRequest(if stderr.is_empty() {
            "rename failed".to_string()
        } else {
            stderr
        }));
    }
    Ok(())
}

pub fn delete_path(workspace: &Path, rel_path: &str) -> Result<()> {
    if is_protected_git_path(rel_path) {
        return Err(BurlError::InvalidRequest(
            "refusing to delete workspace root or .git metadata".to_string(),
        ));
    }
    let canonical_root =
        std::fs::canonicalize(workspace).unwrap_or_else(|_| workspace.to_path_buf());
    let clean_rel = validate_remote_rel_path(rel_path, false)?;
    let parent_rel = Path::new(&clean_rel)
        .parent()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default();
    let file_name = Path::new(&clean_rel)
        .file_name()
        .ok_or_else(|| BurlError::InvalidRequest("invalid file path".to_string()))?;
    let jailed_parent = if parent_rel.is_empty() {
        canonical_root.clone()
    } else {
        ensure_writable_jailed_path(workspace, &parent_rel)?
    };
    let direct_target = jailed_parent.join(file_name);
    if direct_target == canonical_root {
        return Err(BurlError::InvalidRequest(
            "refusing to delete workspace root".to_string(),
        ));
    }
    let meta = std::fs::symlink_metadata(&direct_target).map_err(|_| {
        BurlError::InvalidRequest(format!("path '{rel_path}' does not exist"))
    })?;
    if meta.file_type().is_symlink() {
        // Unlink the symlink itself without following it to its target
        std::fs::remove_file(&direct_target)?;
        return Ok(());
    }
    let target = ensure_writable_jailed_path(workspace, &clean_rel)?;
    if target == canonical_root {
        return Err(BurlError::InvalidRequest(
            "refusing to delete workspace root".to_string(),
        ));
    }
    if meta.is_dir() {
        std::fs::remove_dir_all(&target)?;
    } else {
        std::fs::remove_file(&target)?;
    }
    Ok(())
}

pub async fn delete_path_remote(
    runner: &dyn JobRunner,
    job_id: Uuid,
    rel_path: &str,
) -> Result<()> {
    let clean = validate_remote_rel_path(rel_path, false)?;
    if is_protected_git_path(&clean) {
        return Err(BurlError::InvalidRequest(
            "refusing to delete workspace root or .git metadata".to_string(),
        ));
    }
    let full = remote_full_path(&clean);
    let script = format!(
        "{REMOTE_JAIL_CHECK_FN}t=\"$1\"; parent=\"$(dirname -- \"$t\")\"; check_jail \"$parent\"; if [ -L \"$t\" ]; then rm -f -- \"$t\"; else check_jail \"$t\"; rm -rf -- \"$t\"; fi"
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
        return Err(BurlError::Runner(
            String::from_utf8_lossy(&out.stderr).trim().to_string(),
        ));
    }
    Ok(())
}

pub async fn git_remote_origin_url(workspace: &Path) -> Option<String> {
    let out = sanitized_cmd("git")
        .arg("-C")
        .arg(workspace)
        .args(["remote", "get-url", "origin"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .await
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!s.is_empty()).then_some(s)
}

pub async fn git_stage(exec: WorkspaceExec<'_>, req: &GitPathRequest) -> Result<GitActionResponse> {
    exec.ensure_git_repo().await?;
    let path_owned;
    let args: Vec<&str> = if req.all {
        vec!["add", "-A"]
    } else if let Some(path) = req.path.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        path_owned = exec.validate_rel_path(path)?;
        vec!["add", "--", &path_owned]
    } else {
        return Err(BurlError::InvalidRequest(
            "specify either 'path' or 'all: true'".to_string(),
        ));
    };

    let out = exec.run_git(&args, None, &[]).await?;
    if !out.ok {
        return Err(BurlError::Runner(out.stderr_trimmed()));
    }
    Ok(GitActionResponse {
        ok: true,
        output: "staged".to_string(),
    })
}

pub async fn git_unstage(
    exec: WorkspaceExec<'_>,
    req: &GitPathRequest,
) -> Result<GitActionResponse> {
    exec.ensure_git_repo().await?;
    let path_owned = if req.all {
        None
    } else if let Some(path) = req.path.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(exec.validate_rel_path(path)?)
    } else {
        return Err(BurlError::InvalidRequest(
            "specify either 'path' or 'all: true'".to_string(),
        ));
    };

    let mut args = vec!["reset", "HEAD"];
    if let Some(ref p) = path_owned {
        args.push("--");
        args.push(p.as_str());
    }
    let out = exec.run_git(&args, None, &[]).await?;
    if !out.ok {
        // Fallback for unborn HEAD (initial commit): `git rm --cached`
        let mut fb_args = vec!["rm", "--cached", "-q", "-r"];
        if let Some(ref p) = path_owned {
            fb_args.push("--");
            fb_args.push(p.as_str());
        } else {
            fb_args.push(".");
        }
        let fb = exec.run_git(&fb_args, None, &[]).await?;
        if !fb.ok {
            return Err(BurlError::Runner(out.stderr_trimmed()));
        }
    }
    Ok(GitActionResponse {
        ok: true,
        output: "unstaged".to_string(),
    })
}

pub async fn git_discard(
    exec: WorkspaceExec<'_>,
    req: &GitDiscardRequest,
) -> Result<GitActionResponse> {
    exec.ensure_git_repo().await?;
    let clean = exec.validate_rel_path(req.path.trim())?;
    if is_protected_git_path(&clean) {
        return Err(BurlError::InvalidRequest(
            "invalid path to discard".to_string(),
        ));
    }

    let tracked = exec
        .run_git(&["ls-files", "--error-unmatch", "--", &clean], None, &[])
        .await?
        .ok;

    if tracked {
        let out = exec
            .run_git(&["checkout", "HEAD", "--", &clean], None, &[])
            .await?;
        if !out.ok {
            return Err(BurlError::Runner(out.stderr_trimmed()));
        }
    } else {
        match exec {
            WorkspaceExec::Local(ws) => {
                let _ = delete_path(ws, &clean);
            }
            WorkspaceExec::Remote { runner, job_id } => {
                delete_path_remote(runner, job_id, &clean).await?;
            }
        }
    }

    Ok(GitActionResponse {
        ok: true,
        output: format!("discarded changes in {clean}"),
    })
}

pub async fn git_branches(exec: WorkspaceExec<'_>) -> Result<GitBranchesResponse> {
    if !exec.is_git_repo().await? {
        return Ok(GitBranchesResponse {
            is_git_repo: false,
            current: None,
            branches: Vec::new(),
        });
    }
    let current = exec.current_branch().await?;
    let list_out = exec
        .run_git(&["branch", "--format=%(refname:short)"], None, &[])
        .await?;
    let mut branches: Vec<String> = list_out
        .stdout_str()
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .collect();
    branches.sort();
    branches.dedup();

    Ok(GitBranchesResponse {
        is_git_repo: true,
        current,
        branches,
    })
}

pub async fn git_checkout(
    exec: WorkspaceExec<'_>,
    req: &GitCheckoutRequest,
) -> Result<GitActionResponse> {
    exec.ensure_git_repo().await?;
    let branch = req.branch.trim();
    validate_git_ref_name(branch)?;

    let args: Vec<&str> = if req.create {
        vec!["checkout", "-b", branch]
    } else {
        vec!["checkout", branch]
    };
    let out = exec.run_git(&args, None, &[]).await?;
    git_action_result(
        &out,
        &format!("git checkout '{branch}' failed"),
        Some(format!("Switched to branch '{branch}'")),
    )
}

pub async fn git_fetch(
    exec: WorkspaceExec<'_>,
    auth: Option<&GitAuthEnv>,
) -> Result<GitActionResponse> {
    exec.ensure_git_repo().await?;
    let out = exec.run_git(&["fetch", "--all", "--prune"], auth, &[]).await?;
    git_action_result(&out, "git fetch failed", Some("Fetched remote updates".to_string()))
}

pub async fn git_pull(
    exec: WorkspaceExec<'_>,
    auth: Option<&GitAuthEnv>,
) -> Result<GitActionResponse> {
    exec.ensure_git_repo().await?;
    let out = exec.run_git(&["pull", "--ff-only"], auth, &[]).await?;
    git_action_result(&out, "git pull failed", Some("Already up to date".to_string()))
}

fn parse_git_log_lines(stdout: &str) -> Vec<GitLogEntry> {
    stdout
        .lines()
        .filter_map(|line| {
            let mut parts = line.splitn(5, '\x1f');
            let hash = parts.next()?.trim().to_string();
            let short_hash = parts.next()?.trim().to_string();
            let author = parts.next()?.trim().to_string();
            let date = parts.next()?.trim().to_string();
            let subject = parts.next()?.trim().to_string();
            if hash.is_empty() {
                return None;
            }
            Some(GitLogEntry {
                hash,
                short_hash,
                author,
                date,
                subject,
            })
        })
        .collect()
}

pub async fn git_log(exec: WorkspaceExec<'_>, limit: usize) -> Result<GitLogResponse> {
    if !exec.is_git_repo().await? {
        return Ok(GitLogResponse {
            is_git_repo: false,
            commits: Vec::new(),
        });
    }
    let count_arg = format!("-n{}", limit.clamp(1, 100));
    let out = exec
        .run_git(
            &["log", &count_arg, "--format=%H%x1f%h%x1f%an%x1f%aI%x1f%s"],
            None,
            &[],
        )
        .await?;
    let commits = if out.ok {
        parse_git_log_lines(&out.stdout_str())
    } else {
        Vec::new()
    };

    Ok(GitLogResponse {
        is_git_repo: true,
        commits,
    })
}

pub fn default_search_limit() -> usize {
    MAX_SEARCH_MATCHES_DEFAULT
}


// ---------------------------------------------------------------------------
// Phase 14B: Lightweight Turn Git Snapshots & Workspace Rewind
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct WorkspaceGitSnapshot {
    pub head_sha: Option<String>,
    pub tree_sha: String,
}

fn validate_git_sha(sha: &str, label: &str) -> Result<String> {
    let trimmed = sha.trim();
    if trimmed.len() < 7
        || trimmed.len() > 64
        || !trimmed.chars().all(|c| c.is_ascii_hexdigit())
    {
        return Err(BurlError::InvalidRequest(format!(
            "invalid {label} git SHA '{trimmed}'"
        )));
    }
    Ok(trimmed.to_ascii_lowercase())
}

struct TempFileGuard(std::path::PathBuf);
impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Captures a lightweight, non-invasive git tree snapshot of the current workspace
/// (including tracked modifications and non-ignored untracked files) without touching
/// the user's real git index, HEAD, or branch history.
pub async fn capture_git_snapshot_local(
    root: &Path,
    job_id: Uuid,
    turn: u32,
) -> Option<WorkspaceGitSnapshot> {
    if !root.join(".git").exists() {
        return None;
    }

    let head_sha = sanitized_cmd("git")
        .args(["rev-parse", "--verify", "HEAD"])
        .current_dir(root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .await
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty());

    let idx_path = std::env::temp_dir().join(format!(
        "burl-snap-{job_id}-t{turn}-{}.idx",
        Uuid::new_v4()
    ));
    let _guard = TempFileGuard(idx_path.clone());

    if head_sha.is_some() {
        let _ = sanitized_cmd("git")
            .args(["read-tree", "HEAD"])
            .env("GIT_INDEX_FILE", &idx_path)
            .current_dir(root)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await;
    }

    let add_ok = sanitized_cmd("git")
        .args(["add", "-A"])
        .env("GIT_INDEX_FILE", &idx_path)
        .current_dir(root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await
        .ok()
        .is_some_and(|st| st.success());
    if !add_ok {
        return None;
    }

    let tree_out = sanitized_cmd("git")
        .args(["write-tree"])
        .env("GIT_INDEX_FILE", &idx_path)
        .current_dir(root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .await
        .ok()?;
    if !tree_out.status.success() {
        return None;
    }
    let tree_sha = String::from_utf8_lossy(&tree_out.stdout).trim().to_string();
    if validate_git_sha(&tree_sha, "tree").is_err() {
        return None;
    }

    // Pin the tree object via an internal snapshot ref so git gc cannot prune it.
    if let Ok(commit_out) = sanitized_cmd("git")
        .args(["commit-tree", &tree_sha, "-m", &format!("burl turn {turn} snapshot")])
        .env("GIT_AUTHOR_NAME", "Burl Snapshot")
        .env("GIT_AUTHOR_EMAIL", "snapshot@burl.local")
        .env("GIT_COMMITTER_NAME", "Burl Snapshot")
        .env("GIT_COMMITTER_EMAIL", "snapshot@burl.local")
        .current_dir(root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .await
    {
        if commit_out.status.success() {
            let snap_commit = String::from_utf8_lossy(&commit_out.stdout).trim().to_string();
            if validate_git_sha(&snap_commit, "snapshot commit").is_ok() {
                let ref_name = format!("refs/burl/snapshots/{job_id}/turn-{turn}");
                let _ = sanitized_cmd("git")
                    .args(["update-ref", &ref_name, &snap_commit])
                    .current_dir(root)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .await;
            }
        }
    }

    Some(WorkspaceGitSnapshot { head_sha, tree_sha })
}

/// Captures a lightweight git tree snapshot inside a remote runner workspace (e.g. Kubernetes Pod).
pub async fn capture_git_snapshot_remote(
    runner: &dyn JobRunner,
    job_id: Uuid,
    turn: u32,
) -> Option<WorkspaceGitSnapshot> {
    let script = format!(
        r#"set -e
cd /workspace
[ -e .git ] || exit 0
head_sha=$(git rev-parse --verify HEAD 2>/dev/null || true)
tmp_idx="/tmp/burl-snap-{job_id}-t{turn}-$$.idx"
trap 'rm -f "$tmp_idx"' EXIT
if [ -n "$head_sha" ]; then
  GIT_INDEX_FILE="$tmp_idx" git read-tree HEAD 2>/dev/null || true
fi
GIT_INDEX_FILE="$tmp_idx" git add -A
tree_sha=$(GIT_INDEX_FILE="$tmp_idx" git write-tree)
snap_commit=$(GIT_AUTHOR_NAME="Burl Snapshot" GIT_AUTHOR_EMAIL="snapshot@burl.local" GIT_COMMITTER_NAME="Burl Snapshot" GIT_COMMITTER_EMAIL="snapshot@burl.local" git commit-tree "$tree_sha" -m "burl turn {turn} snapshot" 2>/dev/null || true)
if [ -n "$snap_commit" ]; then
  git update-ref "refs/burl/snapshots/{job_id}/turn-{turn}" "$snap_commit" 2>/dev/null || true
fi
printf 'HEAD=%s
TREE=%s
' "$head_sha" "$tree_sha"
"#
    );
    let out = runner
        .exec_command(job_id, vec!["sh".to_string(), "-lc".to_string(), script], None)
        .await
        .ok()??;
    if out.exit_code != 0 {
        return None;
    }
    let mut head_sha = None;
    let mut tree_sha = None;
    let stdout_str = String::from_utf8_lossy(&out.stdout);
    for line in stdout_str.lines() {
        if let Some(v) = line.strip_prefix("HEAD=") {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                head_sha = Some(trimmed.to_string());
            }
        } else if let Some(v) = line.strip_prefix("TREE=") {
            let trimmed = v.trim();
            if validate_git_sha(trimmed, "tree").is_ok() {
                tree_sha = Some(trimmed.to_string());
            }
        }
    }
    Some(WorkspaceGitSnapshot {
        head_sha,
        tree_sha: tree_sha?,
    })
}

/// Restores a local workspace back to a previously captured turn git snapshot.
pub async fn restore_git_snapshot_local(
    root: &Path,
    head_sha: Option<&str>,
    tree_sha: &str,
) -> Result<String> {
    if !root.join(".git").exists() {
        return Err(BurlError::InvalidState(
            "workspace is not a git repository; cannot restore snapshot".to_string(),
        ));
    }
    let clean_tree = validate_git_sha(tree_sha, "tree")?;
    let clean_head = head_sha
        .map(|h| validate_git_sha(h, "head"))
        .transpose()?;

    let verify = sanitized_cmd("git")
        .args(["cat-file", "-t", &clean_tree])
        .current_dir(root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .await
        .map_err(|e| BurlError::Runner(format!("git cat-file failed: {e}")))?;
    if !verify.status.success() || String::from_utf8_lossy(&verify.stdout).trim() != "tree" {
        return Err(BurlError::InvalidState(format!(
            "git snapshot tree '{clean_tree}' is no longer available in this workspace"
        )));
    }

    if let Some(ref h) = clean_head {
        let reset = sanitized_cmd("git")
            .args(["reset", "--hard", h])
            .current_dir(root)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .await
            .map_err(|e| BurlError::Runner(format!("git reset --hard failed: {e}")))?;
        if !reset.status.success() {
            return Err(BurlError::Runner(format!(
                "git reset --hard failed: {}",
                String::from_utf8_lossy(&reset.stderr).trim()
            )));
        }
    }

    let _ = sanitized_cmd("git")
        .args(["clean", "-fd"])
        .current_dir(root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await;

    let read_tree = sanitized_cmd("git")
        .args(["read-tree", "--reset", "-u", &clean_tree])
        .current_dir(root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .await
        .map_err(|e| BurlError::Runner(format!("git read-tree failed: {e}")))?;
    if !read_tree.status.success() {
        return Err(BurlError::Runner(format!(
            "git read-tree --reset -u failed: {}",
            String::from_utf8_lossy(&read_tree.stderr).trim()
        )));
    }

    if clean_head.is_some() {
        let _ = sanitized_cmd("git")
            .args(["reset", "--mixed", "HEAD"])
            .current_dir(root)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await;
    }

    let short = &clean_tree[..clean_tree.len().min(8)];
    Ok(format!("Restored workspace files to snapshot {short}"))
}

/// Restores a remote runner workspace (e.g. Kubernetes Pod) back to a previously captured snapshot.
pub async fn restore_git_snapshot_remote(
    runner: &dyn JobRunner,
    job_id: Uuid,
    head_sha: Option<&str>,
    tree_sha: &str,
) -> Result<String> {
    let clean_tree = validate_git_sha(tree_sha, "tree")?;
    let clean_head = head_sha
        .map(|h| validate_git_sha(h, "head"))
        .transpose()?;
    let head_cmd = match clean_head {
        Some(ref h) => format!("git reset --hard {h}
"),
        None => String::new(),
    };
    let post_reset = if clean_head.is_some() {
        "git reset --mixed HEAD >/dev/null 2>&1 || true
"
    } else {
        ""
    };
    let script = format!(
        r#"set -e
cd /workspace
[ "$(git cat-file -t {clean_tree})" = "tree" ]
{head_cmd}git clean -fd >/dev/null 2>&1 || true
git read-tree --reset -u {clean_tree}
{post_reset}"#
    );
    let out = run_remote_exec(
        runner,
        job_id,
        vec!["sh".to_string(), "-lc".to_string(), script],
        None,
    )
    .await?;
    if out.exit_code != 0 {
        return Err(BurlError::Runner(format!(
            "remote git snapshot restore failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    let short = &clean_tree[..clean_tree.len().min(8)];
    Ok(format!("Restored remote workspace files to snapshot {short}"))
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

    #[test]
    fn workspace_search_and_file_crud_work_safely() {
        let dir = std::env::temp_dir().join(format!("burl-ws-7b-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();

        create_directory(&dir, "src/nested").unwrap();
        write_workspace_file(
            &dir,
            &WriteFileRequest {
                path: "src/nested/hello.rs".to_string(),
                content: "fn main() {\n    println!(\"Hello Burl 7B\");\n}\n".to_string(),
            },
        )
        .unwrap();

        let res = search_workspace(&dir, "burl 7b", 50).unwrap();
        assert_eq!(res.matches.len(), 1);
        assert_eq!(res.matches[0].path, "src/nested/hello.rs");
        assert_eq!(res.matches[0].line, 2);

        rename_path(
            &dir,
            &RenamePathRequest {
                from: "src/nested/hello.rs".to_string(),
                to: "src/nested/renamed.rs".to_string(),
            },
        )
        .unwrap();
        assert!(!dir.join("src/nested/hello.rs").exists());
        assert!(dir.join("src/nested/renamed.rs").exists());

        // Refuses deleting .git or root
        assert!(delete_path(&dir, ".git").is_err());
        assert!(delete_path(&dir, ".").is_err());

        delete_path(&dir, "src/nested/renamed.rs").unwrap();
        assert!(!dir.join("src/nested/renamed.rs").exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn git_snapshot_and_rewind_restores_modified_created_and_deleted_files() {
        let dir = std::env::temp_dir().join(format!("burl-snap-test-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();

        let run_git = |args: &[&str]| {
            let st = std::process::Command::new("git")
                .args(args)
                .env("GIT_AUTHOR_NAME", "Tester")
                .env("GIT_AUTHOR_EMAIL", "test@burl.local")
                .env("GIT_COMMITTER_NAME", "Tester")
                .env("GIT_COMMITTER_EMAIL", "test@burl.local")
                .current_dir(&dir)
                .status()
                .unwrap();
            assert!(st.success(), "git {args:?} failed");
        };

        run_git(&["init"]);
        std::fs::write(dir.join("a.txt"), "v0
").unwrap();
        std::fs::write(dir.join("keep.txt"), "base
").unwrap();
        run_git(&["add", "."]);
        run_git(&["commit", "-m", "initial"]);

        // Turn 1 changes: modify a.txt, add turn1.txt
        std::fs::write(dir.join("a.txt"), "v1
").unwrap();
        std::fs::write(dir.join("turn1.txt"), "created in turn 1
").unwrap();
        let job_id = Uuid::new_v4();
        let snap1 = capture_git_snapshot_local(&dir, job_id, 1)
            .await
            .expect("turn 1 snapshot should succeed");

        // Turn 2 changes: overwrite a.txt, delete turn1.txt, create bad.txt, even make a commit
        std::fs::write(dir.join("a.txt"), "v2-bad
").unwrap();
        std::fs::remove_file(dir.join("turn1.txt")).unwrap();
        std::fs::write(dir.join("bad.txt"), "should vanish
").unwrap();
        run_git(&["add", "a.txt"]);
        run_git(&["commit", "-m", "turn 2 commit"]);

        // Rewind to Turn 1
        restore_git_snapshot_local(&dir, snap1.head_sha.as_deref(), &snap1.tree_sha)
            .await
            .expect("rewind should succeed");

        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "v1
");
        assert_eq!(
            std::fs::read_to_string(dir.join("turn1.txt")).unwrap(),
            "created in turn 1
"
        );
        assert!(!dir.join("bad.txt").exists());
        assert_eq!(std::fs::read_to_string(dir.join("keep.txt")).unwrap(), "base
");

        // Verify HEAD was restored back to initial commit too
        let cur_head = std::process::Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(&dir)
            .output()
            .unwrap();
        assert_eq!(
            Some(String::from_utf8_lossy(&cur_head.stdout).trim().to_string()),
            snap1.head_sha
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}