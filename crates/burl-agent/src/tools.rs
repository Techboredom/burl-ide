use burl_core::{
    is_blocked_ssrf_hostname, is_blocked_ssrf_ip as core_is_blocked_ssrf_ip,
    is_control_plane_secret_env, path_contains_git_component, path_glob_match, BurlError, Result,
    CONTROL_PLANE_SECRET_ENVS,
};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::ffi::OsString;
use std::net::{IpAddr, SocketAddr};
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use tokio::io::AsyncReadExt;
use tokio::process::Command;

const MAX_OUTPUT_BYTES: usize = 32_768;
const MAX_COMMAND_CAPTURE_BYTES: usize = MAX_OUTPUT_BYTES * 2;
const MAX_GREP_MATCHES: usize = 100;
const MAX_FIND_RESULTS: usize = 500;
const DEFAULT_FIND_RESULTS: usize = 200;
const MAX_WALK_DEPTH: usize = 64;
const MAX_SYMLINK_DEPTH: usize = 40;
const COMMAND_TIMEOUT_SECS: u64 = 120;
const WEB_FETCH_TIMEOUT_SECS: u64 = 25;
const DEFAULT_WEB_FETCH_BYTES: usize = 24_576;
const MAX_WEB_FETCH_BYTES: usize = 65_536;
const MAX_WEB_FETCH_REDIRECTS: usize = 3;

const IGNORED_DIRS: &[&str] = &[
    ".git",
    "target",
    "node_modules",
    ".burl-data",
    "dist",
    ".venv",
    "__pycache__",
];

/// Extra worker-side secret env vars stripped from agent-spawned child commands.
const WORKER_SECRET_ENVS: &[&str] = &["BURL_WORKER_TOKEN"];

fn canonical_root(workspace_root: &Path) -> PathBuf {
    std::fs::canonicalize(workspace_root).unwrap_or_else(|_| workspace_root.to_path_buf())
}

/// Resolves `rel_or_abs` ensuring the resulting path is strictly contained
/// within `workspace_root` (preventing path traversal and dangling symlink escapes).
pub fn resolve_jailed_path(workspace_root: &Path, input: &str) -> Result<PathBuf> {
    let canonical_root = canonical_root(workspace_root);

    let candidate = Path::new(input);
    let combined = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        canonical_root.join(candidate)
    };

    // Walk component-by-component following symlinks (including dangling symlinks!)
    // so a dangling symlink targeting an outside path cannot bypass jail checks.
    let resolved = resolve_with_symlinks(&combined)?;

    if !resolved.starts_with(&canonical_root) {
        return Err(BurlError::Agent(format!(
            "path '{}' escapes job workspace '{}'",
            input,
            canonical_root.display()
        )));
    }

    Ok(resolved)
}

/// Resolves a writable workspace path, enforcing both workspace containment and
/// denying any write into `.git` metadata/hooks.
pub fn ensure_writable_jailed_path(workspace_root: &Path, input: &str) -> Result<PathBuf> {
    let canonical_root = canonical_root(workspace_root);
    let resolved = resolve_jailed_path(workspace_root, input)?;
    ensure_not_git_path(&canonical_root, &resolved)?;
    Ok(resolved)
}

/// Returns a canonicalized relative path (forward slashes) for policy evaluation.
pub fn canonical_rel_path_for_policy(workspace_root: &Path, input: &str) -> String {
    let root = canonical_root(workspace_root);
    if let Ok(resolved) = resolve_jailed_path(workspace_root, input) {
        if let Ok(rel) = resolved.strip_prefix(&root) {
            return rel.to_string_lossy().replace('\\', "/");
        }
    }
    burl_core::normalize_lexical_rel_path(input).unwrap_or_else(|_| input.replace('\\', "/"))
}

fn ensure_not_git_path(canonical_root: &Path, resolved: &Path) -> Result<()> {
    if let Ok(rel) = resolved.strip_prefix(canonical_root) {
        if path_contains_git_component(&rel.to_string_lossy()) {
            return Err(BurlError::Agent(
                "refusing to modify files inside '.git'".into(),
            ));
        }
    }
    Ok(())
}

#[derive(Debug, Clone)]
enum PendingComp {
    Root,
    Prefix(OsString),
    Parent,
    Normal(OsString),
}

fn push_components_front(queue: &mut VecDeque<PendingComp>, path: &Path) {
    let mut comps = Vec::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => comps.push(PendingComp::Prefix(p.as_os_str().to_os_string())),
            Component::RootDir => comps.push(PendingComp::Root),
            Component::CurDir => {}
            Component::ParentDir => comps.push(PendingComp::Parent),
            Component::Normal(s) => comps.push(PendingComp::Normal(s.to_os_string())),
        }
    }
    for c in comps.into_iter().rev() {
        queue.push_front(c);
    }
}

fn resolve_with_symlinks(path: &Path) -> Result<PathBuf> {
    let mut queue = VecDeque::new();
    push_components_front(&mut queue, path);

    let mut cur = PathBuf::new();
    let mut symlink_hops = 0usize;

    while let Some(comp) = queue.pop_front() {
        match comp {
            PendingComp::Prefix(p) => cur.push(p),
            PendingComp::Root => cur.push(std::path::MAIN_SEPARATOR_STR),
            PendingComp::Parent => {
                cur.pop();
            }
            PendingComp::Normal(seg) => {
                let next = cur.join(&seg);
                match std::fs::symlink_metadata(&next) {
                    Ok(meta) if meta.file_type().is_symlink() => {
                        symlink_hops += 1;
                        if symlink_hops > MAX_SYMLINK_DEPTH {
                            return Err(BurlError::Agent(format!(
                                "too many symlink levels while resolving '{}'",
                                path.display()
                            )));
                        }
                        let target = std::fs::read_link(&next)?;
                        if target.is_absolute() {
                            cur = PathBuf::new();
                        }
                        push_components_front(&mut queue, &target);
                    }
                    Ok(_) => {
                        cur = next;
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        cur = next;
                    }
                    Err(e) => {
                        return Err(BurlError::Io(e));
                    }
                }
            }
        }
    }

    Ok(cur)
}

/// Checks whether a directory entry stays strictly inside `canonical_root` (blocking external symlinks).
/// Returns `(is_dir, is_file, is_symlink)`.
fn entry_stays_in_root(
    canonical_root: &Path,
    entry: &std::fs::DirEntry,
) -> Option<(bool, bool, bool)> {
    let ft = entry.file_type().ok()?;
    if ft.is_symlink() {
        let target = std::fs::canonicalize(entry.path()).ok()?;
        if !target.starts_with(canonical_root) {
            return None;
        }
        let meta = std::fs::metadata(&target).ok()?;
        Some((meta.is_dir(), meta.is_file(), true))
    } else {
        Some((ft.is_dir(), ft.is_file(), false))
    }
}

/// Returns `true` if a tool is strictly read-only and permitted inside delegated sub-agents.
/// Excludes `web_fetch` (network/policy-gated) and `get_diagnostics` (spawns external compilers).
pub(crate) fn is_read_only_tool(name: &str) -> bool {
    matches!(
        name,
        "list_dir"
            | "find_files"
            | "read_file"
            | "grep_search"
            | "git_status"
            | "git_diff"
    )
}

/// Returns `true` if a tool is strictly read-only and safe to execute concurrently
/// in parallel batches within a turn.
pub fn is_parallel_read_only_tool(name: &str) -> bool {
    is_read_only_tool(name) || name == "spawn_subagent"
}

/// Returns `true` if a tool mutates workspace files and should be policy-checked and file-audited.
pub fn is_file_mutating_tool(name: &str) -> bool {
    matches!(
        name,
        "write_file" | "edit_file" | "apply_patch" | "delete_file"
    )
}

/// JSON Schema definitions for read-only tools exposed to delegated sub-agents.
pub fn read_only_tool_definitions() -> Vec<Value> {
    vec![
        json!({
            "name": "list_dir",
            "description": "List files and directories inside the workspace.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Relative directory path (default '.')" }
                }
            }
        }),
        json!({
            "name": "find_files",
            "description": "Find files inside the workspace matching a glob pattern (e.g. '*.rs', 'src/**/*.tsx', '*auth*').",
            "input_schema": {
                "type": "object",
                "properties": {
                    "pattern": { "type": "string", "description": "Glob or filename pattern to match (e.g. '**/*.rs' or '*.ts')" },
                    "path": { "type": "string", "description": "Optional relative root directory (default '.')" },
                    "max_results": { "type": "integer", "description": "Maximum paths to return (default 200, max 500)" }
                },
                "required": ["pattern"]
            }
        }),
        json!({
            "name": "read_file",
            "description": "Read a text file inside the workspace with optional 1-indexed line range.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Relative file path" },
                    "start_line": { "type": "integer", "description": "1-indexed start line (optional)" },
                    "end_line": { "type": "integer", "description": "1-indexed end line inclusive (optional)" }
                },
                "required": ["path"]
            }
        }),
        json!({
            "name": "grep_search",
            "description": "Search for a case-insensitive substring across text files in the workspace.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Search query" },
                    "path": { "type": "string", "description": "Subdirectory to search (default '.')" }
                },
                "required": ["query"]
            }
        }),
        json!({
            "name": "git_status",
            "description": "Inspect the current Git branch and working tree status inside the workspace.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "short": { "type": "boolean", "description": "Return compact porcelain status (default true)" }
                }
            }
        }),
        json!({
            "name": "git_diff",
            "description": "Inspect unified Git diff for unstaged or staged workspace changes.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Optional relative file or directory path to filter diff" },
                    "staged": { "type": "boolean", "description": "Show staged (--cached) diff instead of working tree diff" },
                    "stat": { "type": "boolean", "description": "Show diffstat summary instead of full patch" }
                }
            }
        }),
    ]
}

/// JSON Schema definitions for the full built-in Rust agent toolset.
pub fn tool_definitions() -> Vec<Value> {
    let mut defs = read_only_tool_definitions();
    defs.extend([
        json!({
            "name": "get_diagnostics",
            "description": "Run compiler and type-checker diagnostics (Rust cargo check, TypeScript tsc, Python pyright/ruff, Go vet) across the workspace or for a specific file/directory. Use after editing code to catch compile or type errors immediately.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Optional relative file or directory path to focus diagnostics on" },
                    "language": { "type": "string", "description": "Optional language override: rust, typescript, python, go, or auto (default)" }
                }
            }
        }),
        json!({
            "name": "web_fetch",
            "description": "Fetch public HTTP/HTTPS documentation or web pages (policy-gated, SSRF-protected against private/metadata networks).",
            "input_schema": {
                "type": "object",
                "properties": {
                    "url": { "type": "string", "description": "Public http:// or https:// URL to fetch" },
                    "max_bytes": { "type": "integer", "description": "Maximum response text length (default 24576, max 65536)" }
                },
                "required": ["url"]
            }
        }),
        json!({
            "name": "write_file",
            "description": "Create or overwrite a file inside the workspace.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Relative file path" },
                    "content": { "type": "string", "description": "Complete file contents" }
                },
                "required": ["path", "content"]
            }
        }),
        json!({
            "name": "edit_file",
            "description": "Replace an exact substring in a file inside the workspace.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Relative file path" },
                    "old_text": { "type": "string", "description": "Exact text to replace" },
                    "new_text": { "type": "string", "description": "Replacement text" }
                },
                "required": ["path", "old_text", "new_text"]
            }
        }),
        json!({
            "name": "apply_patch",
            "description": "Atomically apply multiple search/replace edits or a unified diff patch to a single file inside the workspace.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Relative file path to patch" },
                    "edits": {
                        "type": "array",
                        "description": "Ordered list of exact {old_text, new_text} hunks to apply atomically",
                        "items": {
                            "type": "object",
                            "properties": {
                                "old_text": { "type": "string" },
                                "new_text": { "type": "string" }
                            },
                            "required": ["old_text", "new_text"]
                        }
                    },
                    "patch": {
                        "type": "string",
                        "description": "Alternative unified diff string containing @@ ... @@ hunks for this file"
                    }
                },
                "required": ["path"]
            }
        }),
        json!({
            "name": "delete_file",
            "description": "Delete a file inside the workspace.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Relative file path to remove" }
                },
                "required": ["path"]
            }
        }),
        json!({
            "name": "run_command",
            "description": "Run a shell command inside the workspace directory (tests, builds, formatters, etc.).",
            "input_schema": {
                "type": "object",
                "properties": {
                    "command": { "type": "string", "description": "Shell command to execute" }
                },
                "required": ["command"]
            }
        }),
        json!({
            "name": "run_in_container",
            "description": "Spawn an ephemeral build/test container (or Kubernetes Pod) mounted on the current /workspace with a specific toolchain image. Use this whenever Rust, Python, GCC/C++, Go, or another toolchain is not installed in the agent pod. Presets: 'rust' (rust:1-bookworm), 'python' (python:3.12-bookworm), 'gcc' (gcc:14-bookworm), 'node' (node:22-bookworm), 'go' (golang:1.23-bookworm), or any valid OCI container image reference.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "image": { "type": "string", "description": "Toolchain preset ('rust', 'python', 'gcc', 'node', 'go') or full OCI image reference (e.g. 'rust:1-bookworm', 'python:3.12-slim')" },
                    "command": { "type": "string", "description": "Shell command to run inside the ephemeral build/test container" },
                    "workdir": { "type": "string", "description": "Optional workspace-relative subdirectory to run in (default: workspace root)" },
                    "timeout_secs": { "type": "integer", "description": "Optional timeout in seconds (default 600, max 1800)" }
                },
                "required": ["image", "command"]
            }
        }),
        json!({
            "name": "update_plan",
            "description": "Publish or update a concise step-by-step execution plan shown to the user as milestones progress.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "entries": {
                        "type": "array",
                        "description": "Ordered list of plan steps with current status",
                        "items": {
                            "type": "object",
                            "properties": {
                                "content": { "type": "string", "description": "Short imperative step description" },
                                "status": { "type": "string", "enum": ["pending", "in_progress", "completed"] },
                                "priority": { "type": "string", "description": "Optional priority label (e.g. high, medium, low)" }
                            },
                            "required": ["content", "status"]
                        }
                    }
                },
                "required": ["entries"]
            }
        }),
        json!({
            "name": "slurm_submit",
            "description": "Submit a test, build, benchmark, or training command to the configured SLURM HPC cluster (syncing workspace code if remote). Returns the SLURM job ID, live state, and (when wait_secs > 0 and job finishes) exit code and tailed output so you can iterate on failures.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "command": { "type": "string", "description": "Shell command or multi-line script to run on the SLURM compute node (e.g. 'pytest -q' or 'cargo test --release')" },
                    "name": { "type": "string", "description": "Optional short SLURM job name" },
                    "workdir": { "type": "string", "description": "Optional workspace-relative subdirectory" },
                    "partition": { "type": "string", "description": "Optional SLURM partition override" },
                    "time_limit": { "type": "string", "description": "Optional wall-clock time limit (e.g. '00:15:00')" },
                    "mem": { "type": "string", "description": "Optional memory allocation (e.g. '16G')" },
                    "cpus": { "type": "integer", "description": "Optional CPUs per task" },
                    "nodes": { "type": "integer", "description": "Optional number of nodes" },
                    "gpus": { "type": "string", "description": "Optional GPU allocation (e.g. '1' or 'a100:2')" },
                    "gres": { "type": "string", "description": "Optional GRES specification (e.g. 'gpu:a100:1')" },
                    "container_image": { "type": "string", "description": "Optional Apptainer/Singularity image path or docker:// ref" },
                    "wait_secs": { "type": "integer", "description": "Seconds to wait inline for completion before returning (default 30, max 300; use 0 for async submission)" }
                },
                "required": ["command"]
            }
        }),
        json!({
            "name": "slurm_status",
            "description": "Check live status of a submitted SLURM job (or omit slurm_job_id to list all SLURM jobs submitted by this run). Set wait_secs (up to 300) to wait until the job completes or the timeout elapses.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "slurm_job_id": { "type": "string", "description": "SLURM job ID returned by slurm_submit (omit to list all submitted SLURM jobs)" },
                    "wait_secs": { "type": "integer", "description": "Optional seconds to wait for completion before returning (default 0, max 300)" }
                }
            }
        }),
        json!({
            "name": "slurm_logs",
            "description": "Fetch stdout/stderr logs of a submitted SLURM job to inspect test failures, compiler errors, or benchmark results and iterate on fixes.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "slurm_job_id": { "type": "string", "description": "SLURM job ID returned by slurm_submit" },
                    "tail_lines": { "type": "integer", "description": "Number of trailing log lines to return (default 200, max 2000)" }
                },
                "required": ["slurm_job_id"]
            }
        }),
        json!({
            "name": "slurm_cancel",
            "description": "Cancel a pending or running SLURM job via scancel.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "slurm_job_id": { "type": "string", "description": "SLURM job ID to cancel" }
                },
                "required": ["slurm_job_id"]
            }
        }),
        json!({
            "name": "spawn_job",
            "description": "Spawn a follow-up or parallel child Burl job (only available when Auto-Create Jobs is enabled). Use for independent follow-up tasks, parallel feature tracks, or multi-step work that should run as its own isolated job; do not use for tiny steps you can complete right now.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "title": { "type": "string", "description": "Short, descriptive title for the child job" },
                    "prompt": { "type": "string", "description": "Clear, self-contained instructions for the child job" },
                    "agent": { "type": "string", "description": "Optional agent runtime override (defaults to parent job's agent)" },
                    "model": { "type": "string", "description": "Optional model override (defaults to parent job's model)" },
                    "base_branch": { "type": "string", "description": "Optional base git branch for the child job" },
                    "priority": { "type": "string", "enum": ["low", "medium", "high", "urgent"], "description": "Optional priority if linked to a Project task" }
                },
                "required": ["prompt"]
            }
        }),
        json!({
            "name": "spawn_subagent",
            "description": "Delegate a focused read-only research, codebase exploration, or verification task to an isolated sub-agent with its own context window. Returns a concise summary report.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "task": { "type": "string", "description": "Clear, specific read-only research or verification question/task" },
                    "context": { "type": "string", "description": "Optional background hints, file paths, or constraints" },
                    "max_turns": { "type": "integer", "description": "Maximum sub-agent turns (default 8, max 12)" }
                },
                "required": ["task"]
            }
        }),
    ]);
    defs
}

/// JSON Schema definitions for the Orchestrator model when Orchestrator-Worker mode is active.
/// Exposes read-only inspection, verification, planning (`update_plan`), read-only research
/// (`spawn_subagent`), and read/write coding delegation (`delegate_worker`), while withholding
/// direct file-editing tools so code changes are delegated to the Worker model and reviewed.
pub fn orchestrator_tool_definitions() -> Vec<Value> {
    let mut defs = read_only_tool_definitions();
    defs.extend(vec![
        json!({
            "name": "get_diagnostics",
            "description": "Run the project's language compiler/typechecker (Cargo check for Rust, tsc for TypeScript, go vet for Go) and return structured file:line:col diagnostics.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Optional workspace-relative subdirectory or file to scope diagnostics (default workspace root)" }
                }
            }
        }),
        json!({
            "name": "web_fetch",
            "description": "Fetch a public HTTP/HTTPS URL (docs, release notes, specs) and return cleaned plain text.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "url": { "type": "string", "description": "Public http:// or https:// URL to fetch" },
                    "max_chars": { "type": "integer", "description": "Optional max returned characters (default 20000, max 40000)" }
                },
                "required": ["url"]
            }
        }),
        json!({
            "name": "run_command",
            "description": "Run a shell command inside the workspace directory for independent verification (tests, linters, builds, git inspection).",
            "input_schema": {
                "type": "object",
                "properties": {
                    "command": { "type": "string", "description": "Shell command to execute" }
                },
                "required": ["command"]
            }
        }),
        json!({
            "name": "run_in_container",
            "description": "Spawn an ephemeral build/test container (or Kubernetes Pod) mounted on the current /workspace with a specific toolchain image for independent verification.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "image": { "type": "string", "description": "Toolchain preset ('rust', 'python', 'gcc', 'node', 'go') or full OCI image reference" },
                    "command": { "type": "string", "description": "Shell command to run inside the ephemeral build/test container" },
                    "workdir": { "type": "string", "description": "Optional workspace-relative subdirectory to run in" },
                    "timeout_secs": { "type": "integer", "description": "Optional timeout in seconds (default 600, max 1800)" }
                },
                "required": ["image", "command"]
            }
        }),
        json!({
            "name": "update_plan",
            "description": "Publish or update the live step-by-step execution plan shown to the user as milestones progress.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "entries": {
                        "type": "array",
                        "description": "Ordered list of plan steps with current status",
                        "items": {
                            "type": "object",
                            "properties": {
                                "content": { "type": "string", "description": "Short imperative step description" },
                                "status": { "type": "string", "enum": ["pending", "in_progress", "completed"] },
                                "priority": { "type": "string", "description": "Optional priority label (e.g. high, medium, low)" }
                            },
                            "required": ["content", "status"]
                        }
                    }
                },
                "required": ["entries"]
            }
        }),
        json!({
            "name": "slurm_submit",
            "description": "Submit a test, build, benchmark, or training command to the configured SLURM HPC cluster (syncing workspace code if remote). Returns the SLURM job ID, live state, and (when wait_secs > 0 and job finishes) exit code and tailed output so you can iterate on failures.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "command": { "type": "string", "description": "Shell command or multi-line script to run on the SLURM compute node (e.g. 'pytest -q' or 'cargo test --release')" },
                    "name": { "type": "string", "description": "Optional short SLURM job name" },
                    "workdir": { "type": "string", "description": "Optional workspace-relative subdirectory" },
                    "partition": { "type": "string", "description": "Optional SLURM partition override" },
                    "time_limit": { "type": "string", "description": "Optional wall-clock time limit (e.g. '00:15:00')" },
                    "mem": { "type": "string", "description": "Optional memory allocation (e.g. '16G')" },
                    "cpus": { "type": "integer", "description": "Optional CPUs per task" },
                    "nodes": { "type": "integer", "description": "Optional number of nodes" },
                    "gpus": { "type": "string", "description": "Optional GPU allocation (e.g. '1' or 'a100:2')" },
                    "gres": { "type": "string", "description": "Optional GRES specification (e.g. 'gpu:a100:1')" },
                    "container_image": { "type": "string", "description": "Optional Apptainer/Singularity image path or docker:// ref" },
                    "wait_secs": { "type": "integer", "description": "Seconds to wait inline for completion before returning (default 30, max 300; use 0 for async submission)" }
                },
                "required": ["command"]
            }
        }),
        json!({
            "name": "slurm_status",
            "description": "Check live status of a submitted SLURM job (or omit slurm_job_id to list all SLURM jobs submitted by this run). Set wait_secs (up to 300) to wait until the job completes or the timeout elapses.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "slurm_job_id": { "type": "string", "description": "SLURM job ID returned by slurm_submit (omit to list all submitted SLURM jobs)" },
                    "wait_secs": { "type": "integer", "description": "Optional seconds to wait for completion before returning (default 0, max 300)" }
                }
            }
        }),
        json!({
            "name": "slurm_logs",
            "description": "Fetch stdout/stderr logs of a submitted SLURM job to inspect test failures, compiler errors, or benchmark results and iterate on fixes.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "slurm_job_id": { "type": "string", "description": "SLURM job ID returned by slurm_submit" },
                    "tail_lines": { "type": "integer", "description": "Number of trailing log lines to return (default 200, max 2000)" }
                },
                "required": ["slurm_job_id"]
            }
        }),
        json!({
            "name": "slurm_cancel",
            "description": "Cancel a pending or running SLURM job via scancel.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "slurm_job_id": { "type": "string", "description": "SLURM job ID to cancel" }
                },
                "required": ["slurm_job_id"]
            }
        }),
        json!({
            "name": "spawn_job",
            "description": "Spawn a follow-up or parallel child Burl job (only available when Auto-Create Jobs is enabled). Use for independent follow-up tasks, parallel feature tracks, or multi-step work that should run as its own isolated job; do not use for tiny steps you can complete right now.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "title": { "type": "string", "description": "Short, descriptive title for the child job" },
                    "prompt": { "type": "string", "description": "Clear, self-contained instructions for the child job" },
                    "agent": { "type": "string", "description": "Optional agent runtime override (defaults to parent job's agent)" },
                    "model": { "type": "string", "description": "Optional model override (defaults to parent job's model)" },
                    "base_branch": { "type": "string", "description": "Optional base git branch for the child job" },
                    "priority": { "type": "string", "enum": ["low", "medium", "high", "urgent"], "description": "Optional priority if linked to a Project task" }
                },
                "required": ["prompt"]
            }
        }),
        json!({
            "name": "spawn_subagent",
            "description": "Delegate a focused read-only research or codebase exploration task to an isolated sub-agent. Safe to call in parallel.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "task": { "type": "string", "description": "Clear, specific read-only research or verification question/task" },
                    "context": { "type": "string", "description": "Optional background hints, file paths, or constraints" },
                    "max_turns": { "type": "integer", "description": "Maximum sub-agent turns (default 8, max 12)" }
                },
                "required": ["task"]
            }
        }),
        json!({
            "name": "delegate_worker",
            "description": "Delegate a scoped coding, file-editing, refactoring, or testing subtask to the Worker coding model. The worker has full read/write workspace tools, executes inside the same workspace with policy/approval guardrails, and returns a summary plus a git diff overview for you to review.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "task": { "type": "string", "description": "Detailed, self-contained specification of what to implement, edit, or fix, including exact acceptance criteria" },
                    "files": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional list of target workspace-relative file paths the worker should focus on"
                    },
                    "context": { "type": "string", "description": "Optional architectural context, code snippets, interfaces, or constraints gathered during planning" },
                    "verify_command": { "type": "string", "description": "Optional test or build command the worker should run to verify its changes before returning" },
                    "max_turns": { "type": "integer", "description": "Maximum worker turns for this subtask (default 16, max 32)" }
                },
                "required": ["task"]
            }
        }),
    ]);
    defs
}

pub async fn execute_tool(workspace_root: &Path, tool_name: &str, input: &Value) -> (String, bool) {
    static EMPTY_ENV: std::sync::OnceLock<std::collections::HashMap<String, String>> =
        std::sync::OnceLock::new();
    let empty = EMPTY_ENV.get_or_init(std::collections::HashMap::new);
    execute_tool_with_env(workspace_root, tool_name, input, empty).await
}

pub async fn execute_tool_with_env(
    workspace_root: &Path,
    tool_name: &str,
    input: &Value,
    extra_env: &std::collections::HashMap<String, String>,
) -> (String, bool) {
    let result = match tool_name {
        "list_dir" => tool_list_dir(workspace_root, input),
        "find_files" => tool_find_files(workspace_root, input),
        "read_file" => tool_read_file(workspace_root, input),
        "write_file" => tool_write_file(workspace_root, input),
        "edit_file" => tool_edit_file(workspace_root, input),
        "apply_patch" => tool_apply_patch(workspace_root, input),
        "delete_file" => tool_delete_file(workspace_root, input),
        "grep_search" => tool_grep_search(workspace_root, input),
        "git_status" => tool_git_status(workspace_root, input).await,
        "git_diff" => tool_git_diff(workspace_root, input).await,
        "get_diagnostics" => {
            let (out, is_err) = crate::diagnostics::run_get_diagnostics(workspace_root, input).await;
            return (truncate_utf8(&out, MAX_OUTPUT_BYTES, "\n… [truncated]"), is_err);
        }
        "web_fetch" => tool_web_fetch(input).await,
        "run_command" => tool_run_command(workspace_root, input, extra_env).await,
        "run_in_container" => tool_run_in_container(input, extra_env).await,
        "spawn_job" => tool_spawn_job(input, extra_env).await,
        "slurm_submit" => tool_slurm_submit(input, extra_env).await,
        "slurm_status" => tool_slurm_status(input, extra_env).await,
        "slurm_logs" => tool_slurm_logs(input, extra_env).await,
        "slurm_cancel" => tool_slurm_cancel(input, extra_env).await,
        other => Err(BurlError::Agent(format!("unknown tool: {other}"))),
    };

    match result {
        Ok(out) => (truncate_utf8(&out, MAX_OUTPUT_BYTES, "\n… [truncated]"), false),
        Err(e) => (format!("Error: {e}"), true),
    }
}

fn tool_list_dir(workspace_root: &Path, input: &Value) -> Result<String> {
    let rel = input.get("path").and_then(Value::as_str).unwrap_or(".");
    let dir = resolve_jailed_path(workspace_root, rel)?;
    let canonical_root = canonical_root(workspace_root);
    let mut entries = Vec::new();
    for entry in std::fs::read_dir(&dir)? {
        let entry = entry?;
        let Some((is_dir, _, _)) = entry_stays_in_root(&canonical_root, &entry) else {
            continue;
        };
        let name = entry.file_name().to_string_lossy().to_string();
        let suffix = if is_dir { "/" } else { "" };
        entries.push(format!("{name}{suffix}"));
    }
    entries.sort();
    Ok(entries.join("\n"))
}

fn tool_find_files(workspace_root: &Path, input: &Value) -> Result<String> {
    let pattern = input
        .get("pattern")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| BurlError::InvalidRequest("find_files requires 'pattern'".into()))?;
    let rel = input.get("path").and_then(Value::as_str).unwrap_or(".");
    let max_results = input
        .get("max_results")
        .and_then(Value::as_u64)
        .map(|n| (n as usize).clamp(1, MAX_FIND_RESULTS))
        .unwrap_or(DEFAULT_FIND_RESULTS);

    let start_dir = resolve_jailed_path(workspace_root, rel)?;
    let root = canonical_root(workspace_root);

    let pattern_lower = pattern.to_ascii_lowercase();
    let match_against_path = pattern.contains('/');
    let mut found = Vec::new();
    walk_jailed_files(&root, &start_dir, 0, &mut |_path, name, rel_path| {
        if found.len() >= max_results {
            return false;
        }
        let rel_lower = rel_path.to_ascii_lowercase();
        let candidate = if match_against_path {
            rel_lower.as_str()
        } else {
            name
        };
        let matched = if match_against_path {
            path_glob_match(&pattern_lower, candidate)
        } else {
            path_glob_match(&pattern_lower, &candidate.to_ascii_lowercase())
                || path_glob_match(&pattern_lower, &rel_lower)
        };
        if matched {
            found.push(rel_path.to_string());
        }
        found.len() < max_results
    });
    found.sort();
    if found.is_empty() {
        Ok(format!("No files matched pattern '{pattern}'."))
    } else {
        let truncated_note = if found.len() >= max_results {
            format!("\n… (showing first {max_results} matches)")
        } else {
            String::new()
        };
        Ok(format!("{}{}", found.join("\n"), truncated_note))
    }
}

/// Walks files strictly inside `root` (skipping `IGNORED_DIRS`, symlinked directories, and escaping symlinks).
/// Return `false` from `on_file` to stop traversal early.
fn walk_jailed_files(
    root: &Path,
    dir: &Path,
    depth: usize,
    on_file: &mut impl FnMut(&Path, &str, &str) -> bool,
) -> bool {
    if depth >= MAX_WALK_DEPTH {
        return true;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return true;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if IGNORED_DIRS.contains(&name_str.as_ref()) {
            continue;
        }
        let Some((is_dir, is_file, is_symlink)) = entry_stays_in_root(root, &entry) else {
            continue;
        };
        if is_dir {
            if is_symlink {
                // Never recurse into symlinked directories to prevent cycles.
                continue;
            }
            if !walk_jailed_files(root, &path, depth + 1, on_file) {
                return false;
            }
        } else if is_file {
            let rel_path = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            if !on_file(&path, name_str.as_ref(), &rel_path) {
                return false;
            }
        }
    }
    true
}

fn tool_read_file(workspace_root: &Path, input: &Value) -> Result<String> {
    let rel = input
        .get("path")
        .and_then(Value::as_str)
        .ok_or_else(|| BurlError::InvalidRequest("read_file requires 'path'".into()))?;
    let path = resolve_jailed_path(workspace_root, rel)?;
    let content = std::fs::read_to_string(&path)?;
    let lines: Vec<&str> = content.lines().collect();

    let start = input
        .get("start_line")
        .and_then(Value::as_u64)
        .unwrap_or(1)
        .max(1) as usize;
    let end = input
        .get("end_line")
        .and_then(Value::as_u64)
        .map(|v| v as usize)
        .unwrap_or(lines.len())
        .min(lines.len());

    if lines.is_empty() {
        return Ok(format!("# {rel} (empty file)\n"));
    }

    if start > lines.len() {
        return Ok(format!("File '{rel}' has only {} lines.", lines.len()));
    }

    let mut out = format!("# {rel} (lines {start}-{end} of {})\n", lines.len());
    for idx in start..=end {
        if let Some(line) = lines.get(idx - 1) {
            out.push_str(&format!("{idx:>4}: {line}\n"));
        }
    }
    Ok(out)
}

fn tool_write_file(workspace_root: &Path, input: &Value) -> Result<String> {
    let rel = input
        .get("path")
        .and_then(Value::as_str)
        .ok_or_else(|| BurlError::InvalidRequest("write_file requires 'path'".into()))?;
    let content = input
        .get("content")
        .and_then(Value::as_str)
        .ok_or_else(|| BurlError::InvalidRequest("write_file requires 'content'".into()))?;

    let path = ensure_writable_jailed_path(workspace_root, rel)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&path, content)?;
    Ok(format!("Wrote {} bytes to {rel}", content.len()))
}

fn apply_exact_edit(
    content: &str,
    old_text: &str,
    new_text: &str,
    rel: &str,
    context: Option<&str>,
) -> Result<String> {
    let count = content.matches(old_text).count();
    let prefix = context.map(|c| format!("{c}: ")).unwrap_or_default();
    let suffix = if context.is_some() {
        " (file left unchanged)"
    } else {
        "; provide more surrounding context"
    };
    if count == 0 {
        let hint = find_closest_line_hint(content, old_text);
        return Err(BurlError::Agent(format!(
            "{prefix}old_text not found in '{rel}'{}{hint}",
            if context.is_some() {
                " (file left unchanged)"
            } else {
                ""
            }
        )));
    }
    if count > 1 {
        return Err(BurlError::Agent(format!(
            "{prefix}old_text matched {count} times in '{rel}'{suffix}"
        )));
    }
    Ok(content.replacen(old_text, new_text, 1))
}

fn find_closest_line_hint(content: &str, old_text: &str) -> String {
    let first_non_empty = old_text
        .lines()
        .map(str::trim)
        .find(|l| l.len() >= 4);
    let Some(needle) = first_non_empty else {
        return " — re-read the exact target lines with read_file before retrying".to_string();
    };
    let matches: Vec<usize> = content
        .lines()
        .enumerate()
        .filter(|(_, line)| line.trim().contains(needle))
        .map(|(i, _)| i + 1)
        .take(3)
        .collect();
    if matches.is_empty() {
        " — re-read the target section with read_file to verify exact text/indentation".to_string()
    } else {
        let locs = matches
            .iter()
            .map(|n| format!("L{n}"))
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            " (similar line(s) near {locs} — re-read that narrow line range with read_file before editing)"
        )
    }
}

fn tool_edit_file(workspace_root: &Path, input: &Value) -> Result<String> {
    let rel = input
        .get("path")
        .and_then(Value::as_str)
        .ok_or_else(|| BurlError::InvalidRequest("edit_file requires 'path'".into()))?;
    let old_text = input
        .get("old_text")
        .and_then(Value::as_str)
        .ok_or_else(|| BurlError::InvalidRequest("edit_file requires 'old_text'".into()))?;
    let new_text = input
        .get("new_text")
        .and_then(Value::as_str)
        .ok_or_else(|| BurlError::InvalidRequest("edit_file requires 'new_text'".into()))?;

    let path = ensure_writable_jailed_path(workspace_root, rel)?;
    let content = std::fs::read_to_string(&path)?;
    let updated = apply_exact_edit(&content, old_text, new_text, rel, None)?;
    std::fs::write(&path, updated)?;
    Ok(format!("Successfully updated {rel}"))
}

fn tool_apply_patch(workspace_root: &Path, input: &Value) -> Result<String> {
    let rel = input
        .get("path")
        .and_then(Value::as_str)
        .ok_or_else(|| BurlError::InvalidRequest("apply_patch requires 'path'".into()))?;
    let path = ensure_writable_jailed_path(workspace_root, rel)?;
    let original = std::fs::read_to_string(&path)?;

    if let Some(edits) = input.get("edits").and_then(Value::as_array) {
        if edits.is_empty() {
            return Err(BurlError::InvalidRequest(
                "apply_patch 'edits' array cannot be empty".into(),
            ));
        }
        let mut working = original;
        for (idx, edit) in edits.iter().enumerate() {
            let old_text = edit
                .get("old_text")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    BurlError::InvalidRequest(format!("edits[{idx}] missing 'old_text'"))
                })?;
            let new_text = edit
                .get("new_text")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    BurlError::InvalidRequest(format!("edits[{idx}] missing 'new_text'"))
                })?;
            let ctx = format!("apply_patch failed at edits[{idx}]");
            working = apply_exact_edit(&working, old_text, new_text, rel, Some(&ctx))?;
        }
        std::fs::write(&path, working)?;
        return Ok(format!("Applied {} edit hunk(s) to {rel}", edits.len()));
    }

    if let Some(patch_str) = input.get("patch").and_then(Value::as_str) {
        let (updated, hunks_applied) = apply_unified_diff(&original, patch_str, rel)?;
        std::fs::write(&path, updated)?;
        return Ok(format!(
            "Applied unified diff ({hunks_applied} hunk(s)) to {rel}"
        ));
    }

    Err(BurlError::InvalidRequest(
        "apply_patch requires either 'edits' array or 'patch' unified diff string".into(),
    ))
}

fn apply_unified_diff(original: &str, patch: &str, rel: &str) -> Result<(String, usize)> {
    let had_trailing_newline = original.ends_with('\n');
    let mut lines: Vec<String> = original.lines().map(ToString::to_string).collect();
    let patch_lines: Vec<&str> = patch.lines().collect();

    let mut i = 0;
    let mut hunks_applied = 0usize;
    let mut line_offset: isize = 0;

    while i < patch_lines.len() {
        let line = patch_lines[i];
        if !line.starts_with("@@") {
            i += 1;
            continue;
        }
        // Parse `@@ -old_start[,old_count] +new_start[,new_count] @@`
        let old_start = parse_hunk_old_start(line).ok_or_else(|| {
            BurlError::InvalidRequest(format!("invalid unified diff hunk header: {line}"))
        })?;
        i += 1;

        let mut expected_old: Vec<String> = Vec::new();
        let mut replacement_new: Vec<String> = Vec::new();
        while i < patch_lines.len() && !patch_lines[i].starts_with("@@") {
            let hl = patch_lines[i];
            if hl.starts_with("\\ No newline") {
                i += 1;
                continue;
            }
            if let Some(rest) = hl.strip_prefix(' ') {
                expected_old.push(rest.to_string());
                replacement_new.push(rest.to_string());
            } else if let Some(rest) = hl.strip_prefix('-') {
                expected_old.push(rest.to_string());
            } else if let Some(rest) = hl.strip_prefix('+') {
                replacement_new.push(rest.to_string());
            } else if hl.is_empty() {
                expected_old.push(String::new());
                replacement_new.push(String::new());
            } else {
                break;
            }
            i += 1;
        }

        let target_idx = ((old_start.saturating_sub(1) as isize) + line_offset).max(0) as usize;
        let match_pos = find_hunk_position(&lines, &expected_old, target_idx).ok_or_else(|| {
            BurlError::Agent(format!(
                "unified diff hunk #{} did not match '{rel}' near line {old_start} (file left unchanged)",
                hunks_applied + 1
            ))
        })?;

        let end_pos = match_pos + expected_old.len();
        lines.splice(match_pos..end_pos, replacement_new.iter().cloned());
        line_offset += replacement_new.len() as isize - expected_old.len() as isize;
        hunks_applied += 1;
    }

    if hunks_applied == 0 {
        return Err(BurlError::InvalidRequest(
            "patch contained no valid '@@ ... @@' unified diff hunks".into(),
        ));
    }

    let mut out = lines.join("\n");
    if had_trailing_newline && !out.is_empty() {
        out.push('\n');
    }
    Ok((out, hunks_applied))
}

fn parse_hunk_old_start(header: &str) -> Option<usize> {
    let minus_pos = header.find('-')?;
    let rest = &header[minus_pos + 1..];
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse::<usize>().ok()
}

fn find_hunk_position(lines: &[String], expected: &[String], hint: usize) -> Option<usize> {
    if expected.is_empty() {
        return Some(hint.min(lines.len()));
    }
    if expected.len() > lines.len() {
        return None;
    }
    if let Some(end) = hint.checked_add(expected.len()) {
        if end <= lines.len() && lines[hint..end] == *expected {
            return Some(hint);
        }
    }
    let max_start = lines.len() - expected.len();
    let mut best: Option<(usize, usize)> = None;
    for pos in 0..=max_start {
        if lines[pos..pos + expected.len()] == *expected {
            let dist = pos.abs_diff(hint);
            if best.is_none_or(|(_, d)| dist < d) {
                best = Some((pos, dist));
            }
        }
    }
    best.map(|(pos, _)| pos)
}

fn tool_delete_file(workspace_root: &Path, input: &Value) -> Result<String> {
    let rel = input
        .get("path")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| BurlError::InvalidRequest("delete_file requires 'path'".into()))?;
    let root = canonical_root(workspace_root);

    // Resolve the parent directory (catching symlink escapes), then inspect the leaf
    // using `symlink_metadata` so deleting a symlink removes the link itself, not its target.
    let candidate = Path::new(rel);
    let combined = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        root.join(candidate)
    };
    let leaf_name = combined
        .file_name()
        .ok_or_else(|| BurlError::Agent("cannot delete workspace root".into()))?
        .to_os_string();
    let parent_raw = combined.parent().unwrap_or(&root);
    let resolved_parent = resolve_with_symlinks(parent_raw)?;
    if !resolved_parent.starts_with(&root) {
        return Err(BurlError::Agent(format!(
            "path '{rel}' escapes job workspace '{}'",
            root.display()
        )));
    }
    let leaf_path = resolved_parent.join(&leaf_name);
    if leaf_path == root {
        return Err(BurlError::Agent("cannot delete workspace root".into()));
    }
    ensure_not_git_path(&root, &leaf_path)?;

    let meta = std::fs::symlink_metadata(&leaf_path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            BurlError::Agent(format!("file '{rel}' does not exist"))
        } else {
            BurlError::Io(e)
        }
    })?;
    if meta.file_type().is_dir() {
        return Err(BurlError::Agent(format!(
            "'{rel}' is a directory; delete_file only removes files"
        )));
    }
    // If it's a non-symlink file, also verify canonical resolution stays inside root & outside .git
    if !meta.file_type().is_symlink() {
        let resolved = ensure_writable_jailed_path(workspace_root, rel)?;
        if resolved == root {
            return Err(BurlError::Agent("cannot delete workspace root".into()));
        }
    }
    std::fs::remove_file(&leaf_path)?;
    Ok(format!("Deleted {rel}"))
}

fn tool_grep_search(workspace_root: &Path, input: &Value) -> Result<String> {
    let query = input
        .get("query")
        .and_then(Value::as_str)
        .ok_or_else(|| BurlError::InvalidRequest("grep_search requires 'query'".into()))?;
    if query.is_empty() {
        return Err(BurlError::InvalidRequest("query cannot be empty".into()));
    }
    let rel = input.get("path").and_then(Value::as_str).unwrap_or(".");
    let start_dir = resolve_jailed_path(workspace_root, rel)?;
    let root = canonical_root(workspace_root);

    let query_lower = query.to_lowercase();
    let mut matches = Vec::new();
    walk_jailed_files(&root, &start_dir, 0, &mut |path, _name, rel_path| {
        if matches.len() >= MAX_GREP_MATCHES {
            return false;
        }
        let Ok(meta) = std::fs::metadata(path) else {
            return true;
        };
        if meta.len() > 512 * 1024 {
            return true;
        }
        let Ok(text) = std::fs::read_to_string(path) else {
            return true;
        };
        for (idx, line) in text.lines().enumerate() {
            if line.to_lowercase().contains(&query_lower) {
                matches.push(format!("{rel_path}:{}: {}", idx + 1, line.trim()));
                if matches.len() >= MAX_GREP_MATCHES {
                    return false;
                }
            }
        }
        true
    });

    if matches.is_empty() {
        Ok(format!("No matches found for '{query}'."))
    } else {
        Ok(matches.join("\n"))
    }
}

fn sanitized_command(program: &str, workspace_root: &Path) -> Command {
    let mut cmd = Command::new(program);
    for secret_key in CONTROL_PLANE_SECRET_ENVS {
        cmd.env_remove(secret_key);
    }
    for secret_key in WORKER_SECRET_ENVS {
        cmd.env_remove(secret_key);
    }
    for (k, _) in std::env::vars_os() {
        if is_control_plane_secret_env(&k.to_string_lossy()) {
            cmd.env_remove(&k);
        }
    }
    cmd.current_dir(workspace_root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    cmd
}

async fn run_git_readonly(
    workspace_root: &Path,
    args: &[String],
    label: &str,
    empty_msg: &str,
) -> Result<String> {
    let mut cmd = sanitized_command("git", workspace_root);
    cmd.args(args);
    let out = tokio::time::timeout(std::time::Duration::from_secs(30), cmd.output())
        .await
        .map_err(|_| BurlError::Agent(format!("{label} timed out")))??;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(BurlError::Agent(format!(
            "{label} failed: {}",
            stderr.trim()
        )));
    }
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    if stdout.trim().is_empty() {
        Ok(empty_msg.to_string())
    } else {
        Ok(stdout)
    }
}

async fn tool_git_status(workspace_root: &Path, input: &Value) -> Result<String> {
    let short = input.get("short").and_then(Value::as_bool).unwrap_or(true);
    let args: Vec<String> = if short {
        vec!["status".into(), "--porcelain=v1".into(), "-b".into()]
    } else {
        vec!["status".into()]
    };
    run_git_readonly(workspace_root, &args, "git status", "Working tree clean.").await
}

async fn tool_git_diff(workspace_root: &Path, input: &Value) -> Result<String> {
    let staged = input.get("staged").and_then(Value::as_bool).unwrap_or(false);
    let stat = input.get("stat").and_then(Value::as_bool).unwrap_or(false);
    let mut args = vec!["diff".to_string()];
    if staged {
        args.push("--cached".to_string());
    }
    if stat {
        args.push("--stat".to_string());
    }
    if let Some(rel) = input
        .get("path")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if rel.starts_with('-') {
            return Err(BurlError::InvalidRequest(
                "git_diff 'path' cannot start with '-'".into(),
            ));
        }
        let resolved = resolve_jailed_path(workspace_root, rel)?;
        let root = canonical_root(workspace_root);
        let safe_rel = resolved
            .strip_prefix(&root)
            .unwrap_or(&resolved)
            .to_string_lossy()
            .to_string();
        args.push("--".to_string());
        args.push(safe_rel);
    }
    run_git_readonly(workspace_root, &args, "git diff", "No differences.").await
}

async fn tool_web_fetch(input: &Value) -> Result<String> {
    let raw_url = input
        .get("url")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| BurlError::InvalidRequest("web_fetch requires 'url'".into()))?;
    let max_bytes = input
        .get("max_bytes")
        .and_then(Value::as_u64)
        .map(|n| (n as usize).clamp(512, MAX_WEB_FETCH_BYTES))
        .unwrap_or(DEFAULT_WEB_FETCH_BYTES);

    let allow_local = std::env::var("BURL_ALLOW_LOCAL_FETCH")
        .ok()
        .is_some_and(|v| matches!(v.trim(), "1" | "true" | "yes"));

    let (mut current_url, mut current_addrs) =
        validate_fetch_url_resolved(raw_url, allow_local).await?;

    burl_core::init_tls_provider();
    for hop in 0..=MAX_WEB_FETCH_REDIRECTS {
        // Pin DNS resolution to the validated socket addresses to prevent DNS rebinding (TOCTOU).
        let mut builder = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(WEB_FETCH_TIMEOUT_SECS))
            .redirect(reqwest::redirect::Policy::none())
            .user_agent("Burl-Agent/0.1");
        if let Some(host) = current_url.host_str() {
            if !current_addrs.is_empty() && host.trim_matches(['[', ']']).parse::<IpAddr>().is_err() {
                builder = builder.resolve_to_addrs(host, &current_addrs);
            }
        }
        let client = builder
            .build()
            .map_err(|e| BurlError::Agent(format!("web_fetch client error: {e}")))?;

        let resp = client
            .get(current_url.clone())
            .send()
            .await
            .map_err(|e| BurlError::Agent(format!("web_fetch request failed: {e}")))?;

        let status = resp.status();
        if status.is_redirection() {
            if hop == MAX_WEB_FETCH_REDIRECTS {
                return Err(BurlError::Agent("web_fetch exceeded max redirects".into()));
            }
            let location = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| {
                    BurlError::Agent("web_fetch redirect missing Location header".into())
                })?;
            let next = current_url
                .join(location)
                .map_err(|e| BurlError::Agent(format!("invalid redirect URL: {e}")))?;
            (current_url, current_addrs) =
                validate_fetch_url_resolved(next.as_str(), allow_local).await?;
            continue;
        }

        let content_type = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_lowercase();

        let mut buf: Vec<u8> = Vec::new();
        let mut resp = resp;
        let read_cap = max_bytes.saturating_mul(2).min(256 * 1024);
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| BurlError::Agent(format!("web_fetch body read failed: {e}")))?
        {
            let remaining = read_cap.saturating_sub(buf.len());
            if remaining == 0 {
                break;
            }
            let take = chunk.len().min(remaining);
            buf.extend_from_slice(&chunk[..take]);
        }

        let raw_text = String::from_utf8_lossy(&buf).to_string();
        let cleaned = if content_type.contains("html") {
            strip_html_to_text(&raw_text)
        } else {
            raw_text
        };

        let out = format!("status: {status}\nurl: {current_url}\n---\n{cleaned}");
        return Ok(truncate_utf8(&out, max_bytes, "\n… [truncated]"));
    }

    Err(BurlError::Agent("web_fetch failed unexpectedly".into()))
}

/// Validates a URL for `web_fetch` and returns both the parsed URL and validated
/// socket addresses for DNS pinning (preventing DNS rebinding).
pub async fn validate_fetch_url_resolved(
    raw_url: &str,
    allow_local: bool,
) -> Result<(reqwest::Url, Vec<SocketAddr>)> {
    let url = reqwest::Url::parse(raw_url)
        .map_err(|e| BurlError::InvalidRequest(format!("invalid URL '{raw_url}': {e}")))?;

    if !matches!(url.scheme(), "http" | "https") {
        return Err(BurlError::InvalidRequest(format!(
            "web_fetch only supports http:// and https:// URLs (got '{}')",
            url.scheme()
        )));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(BurlError::InvalidRequest(
            "web_fetch rejects URLs with embedded credentials".into(),
        ));
    }
    let host = url
        .host_str()
        .ok_or_else(|| BurlError::InvalidRequest("web_fetch URL missing host".into()))?;
    let port = url.port_or_known_default().unwrap_or(80);

    let mut pinned = Vec::new();
    if !allow_local {
        if is_blocked_ssrf_hostname(host) {
            return Err(BurlError::Agent(format!(
                "web_fetch blocked private/local host '{host}' (SSRF protection)"
            )));
        }

        if let Ok(ip) = host.trim_matches(['[', ']']).parse::<IpAddr>() {
            if core_is_blocked_ssrf_ip(ip) {
                return Err(BurlError::Agent(format!(
                    "web_fetch blocked non-public IP '{ip}' (SSRF protection)"
                )));
            }
            pinned.push(SocketAddr::new(ip, port));
        } else {
            let addrs = tokio::net::lookup_host((host, port)).await.map_err(|e| {
                BurlError::Agent(format!("DNS resolution failed for '{host}': {e}"))
            })?;
            for sock in addrs {
                if core_is_blocked_ssrf_ip(sock.ip()) {
                    return Err(BurlError::Agent(format!(
                        "web_fetch blocked host '{host}' resolving to non-public IP '{}' (SSRF protection)",
                        sock.ip()
                    )));
                }
                pinned.push(sock);
            }
            if pinned.is_empty() {
                return Err(BurlError::Agent(format!(
                    "DNS resolution returned no addresses for '{host}'"
                )));
            }
        }
    }

    Ok((url, pinned))
}

/// Validates a URL for `web_fetch` and blocks SSRF targets (loopback, private,
/// link-local / cloud metadata, CGNAT, multicast, unspecified) unless `allow_local` is true.
pub async fn validate_fetch_url(raw_url: &str, allow_local: bool) -> Result<reqwest::Url> {
    let (url, _) = validate_fetch_url_resolved(raw_url, allow_local).await?;
    Ok(url)
}

pub fn is_blocked_ssrf_ip(ip: IpAddr) -> bool {
    core_is_blocked_ssrf_ip(ip)
}

fn strip_html_to_text(html: &str) -> String {
    // Drop <script>...</script> and <style>...</style> blocks, then strip remaining tags.
    // ASCII-only lowercasing preserves 1:1 byte offsets with `html` for all Unicode characters.
    let lower = html.to_ascii_lowercase();
    let mut cleaned = String::with_capacity(html.len().min(32_768));
    let mut idx = 0usize;
    let bytes = html.as_bytes();
    while idx < bytes.len() {
        if lower[idx..].starts_with("<script") {
            if let Some(end) = lower[idx..].find("</script>") {
                idx += end + "</script>".len();
                continue;
            }
            break;
        }
        if lower[idx..].starts_with("<style") {
            if let Some(end) = lower[idx..].find("</style>") {
                idx += end + "</style>".len();
                continue;
            }
            break;
        }
        let ch = html[idx..].chars().next().unwrap();
        if ch == '<' {
            if let Some(close) = html[idx..].find('>') {
                cleaned.push(' ');
                idx += close + 1;
                continue;
            }
        }
        cleaned.push(ch);
        idx += ch.len_utf8();
    }
    // Collapse excess whitespace while preserving paragraph breaks
    let mut lines = Vec::new();
    for line in cleaned.lines() {
        let trimmed: String = line.split_whitespace().collect::<Vec<_>>().join(" ");
        if !trimmed.is_empty() {
            lines.push(trimmed);
        }
    }
    lines.join("\n")
}

async fn read_bounded_stream<R: tokio::io::AsyncRead + Unpin>(
    mut reader: R,
    cap: usize,
) -> (Vec<u8>, bool) {
    let mut out = Vec::new();
    let mut truncated = false;
    let mut chunk = [0u8; 4096];
    loop {
        match reader.read(&mut chunk).await {
            Ok(0) => break,
            Ok(n) => {
                let remaining = cap.saturating_sub(out.len());
                if remaining > 0 {
                    let take = n.min(remaining);
                    out.extend_from_slice(&chunk[..take]);
                    if take < n {
                        truncated = true;
                    }
                } else {
                    truncated = true;
                }
            }
            Err(_) => break,
        }
    }
    (out, truncated)
}

async fn tool_run_command(
    workspace_root: &Path,
    input: &Value,
    extra_env: &std::collections::HashMap<String, String>,
) -> Result<String> {
    let command = input
        .get("command")
        .and_then(Value::as_str)
        .ok_or_else(|| BurlError::InvalidRequest("run_command requires 'command'".into()))?;

    let mut cmd = sanitized_command("/bin/sh", workspace_root);
    for (k, v) in extra_env {
        let key = k.trim();
        if !key.is_empty() && !burl_core::is_blocked_child_env(key) {
            cmd.env(key, v);
        }
    }
    cmd.args(["-c", command]);
    #[cfg(unix)]
    {
        cmd.process_group(0);
    }

    let mut child = cmd.spawn()?;
    let pid = child.id();
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();

    let stdout_task = tokio::spawn(async move {
        match stdout_pipe {
            Some(s) => read_bounded_stream(s, MAX_COMMAND_CAPTURE_BYTES).await,
            None => (Vec::new(), false),
        }
    });
    let stderr_task = tokio::spawn(async move {
        match stderr_pipe {
            Some(s) => read_bounded_stream(s, MAX_COMMAND_CAPTURE_BYTES).await,
            None => (Vec::new(), false),
        }
    });

    let status = match tokio::time::timeout(
        std::time::Duration::from_secs(COMMAND_TIMEOUT_SECS),
        child.wait(),
    )
    .await
    {
        Ok(res) => res?,
        Err(_) => {
            #[cfg(unix)]
            if let Some(pgid) = pid {
                let _ = tokio::process::Command::new("kill")
                    .args(["-KILL", &format!("-{pgid}")])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .await;
            }
            let _ = child.kill().await;
            stdout_task.abort();
            stderr_task.abort();
            return Err(BurlError::Agent(format!(
                "command timed out after {COMMAND_TIMEOUT_SECS}s"
            )));
        }
    };

    let (stdout_bytes, stdout_trunc) = stdout_task.await.unwrap_or_default();
    let (stderr_bytes, stderr_trunc) = stderr_task.await.unwrap_or_default();

    let stdout = String::from_utf8_lossy(&stdout_bytes);
    let stderr = String::from_utf8_lossy(&stderr_bytes);
    let code = status.code().unwrap_or(-1);

    let mut combined = format!("exit_code: {code}\n");
    if !stdout.is_empty() {
        combined.push_str("--- stdout ---\n");
        combined.push_str(&stdout);
        if stdout_trunc {
            combined.push_str("\n… [stdout capped]");
        }
        if !combined.ends_with('\n') {
            combined.push('\n');
        }
    }
    if !stderr.is_empty() {
        combined.push_str("--- stderr ---\n");
        combined.push_str(&stderr);
        if stderr_trunc {
            combined.push_str("\n… [stderr capped]");
        }
    }
    Ok(combined)
}

async fn tool_run_in_container(
    input: &Value,
    extra_env: &std::collections::HashMap<String, String>,
) -> Result<String> {
    let image = input
        .get("image")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            BurlError::InvalidRequest(
                "run_in_container requires 'image' (preset: rust, python, gcc, node, go, or OCI image)"
                    .into(),
            )
        })?;
    let command = input
        .get("command")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| BurlError::InvalidRequest("run_in_container requires 'command'".into()))?;
    let workdir = input
        .get("workdir")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let timeout_secs = input.get("timeout_secs").and_then(Value::as_u64);

    let lookup_env = |key: &str| -> Option<String> {
        extra_env
            .get(key)
            .cloned()
            .or_else(|| std::env::var(key).ok())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    };

    let control_url = lookup_env("BURL_CONTROL_PLANE_URL").ok_or_else(|| {
        BurlError::InvalidState(
            "run_in_container is not configured in this environment (missing BURL_CONTROL_PLANE_URL); use run_command directly instead"
                .into(),
        )
    })?;
    let job_id = lookup_env("BURL_JOB_ID").ok_or_else(|| {
        BurlError::InvalidState("run_in_container requires BURL_JOB_ID in environment".into())
    })?;
    let exec_token = lookup_env("BURL_JOB_EXEC_TOKEN").ok_or_else(|| {
        BurlError::InvalidState(
            "run_in_container is disabled on this runner (requires Kubernetes shared RWX PVC or Docker/Podman)"
                .into(),
        )
    })?;

    let url = format!(
        "{}/api/v1/worker/jobs/{}/container-exec",
        control_url.trim_end_matches('/'),
        job_id
    );

    burl_core::init_tls_provider();
    let mut client_builder = reqwest::Client::builder().timeout(std::time::Duration::from_secs(
        timeout_secs.unwrap_or(600).clamp(10, 1800) + 60,
    ));
    let tls_insecure = lookup_env("BURL_TLS_INSECURE").is_some_and(|v| {
        matches!(
            v.to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    });
    if tls_insecure {
        client_builder = client_builder.danger_accept_invalid_certs(true);
    } else if let Some(ca_path) = lookup_env("BURL_CA_CERT") {
        let pem_bytes = std::fs::read(&ca_path).map_err(|e| {
            BurlError::Agent(format!("failed to read BURL_CA_CERT '{ca_path}': {e}"))
        })?;
        let certs = reqwest::Certificate::from_pem_bundle(&pem_bytes).map_err(|e| {
            BurlError::Agent(format!("invalid PEM in BURL_CA_CERT '{ca_path}': {e}"))
        })?;
        for cert in certs {
            client_builder = client_builder.add_root_certificate(cert);
        }
    }
    let client = client_builder
        .build()
        .map_err(|e| BurlError::Agent(format!("failed to construct HTTP client: {e}")))?;

    let resp = client
        .post(&url)
        .bearer_auth(&exec_token)
        .json(&json!({
            "image": image,
            "command": command,
            "workdir": workdir,
            "timeout_secs": timeout_secs,
        }))
        .send()
        .await
        .map_err(|e| BurlError::Agent(format!("container-exec request failed: {e}")))?;

    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        return Err(BurlError::Agent(format!(
            "container-exec rejected ({status}): {body}"
        )));
    }

    let res: burl_core::ContainerExecResult = resp
        .json()
        .await
        .map_err(|e| BurlError::Agent(format!("invalid container-exec response: {e}")))?;

    Ok(format!(
        "image: {}\nexit_code: {}\nduration_secs: {:.1}\n--- output ---\n{}",
        res.image,
        res.exit_code,
        res.duration_ms as f64 / 1000.0,
        res.output
    ))
}

async fn tool_spawn_job(
    input: &Value,
    extra_env: &std::collections::HashMap<String, String>,
) -> Result<String> {
    let prompt = input
        .get("prompt")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| BurlError::InvalidRequest("spawn_job requires 'prompt'".into()))?;
    let title = input
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let agent = input
        .get("agent")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let model = input
        .get("model")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let base_branch = input
        .get("base_branch")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let priority = input
        .get("priority")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let lookup_env = |key: &str| -> Option<String> {
        extra_env
            .get(key)
            .cloned()
            .or_else(|| std::env::var(key).ok())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    };

    let control_url = lookup_env("BURL_CONTROL_PLANE_URL").ok_or_else(|| {
        BurlError::InvalidState(
            "spawn_job is not configured in this environment (missing BURL_CONTROL_PLANE_URL)"
                .into(),
        )
    })?;
    let job_id = lookup_env("BURL_JOB_ID").ok_or_else(|| {
        BurlError::InvalidState("spawn_job requires BURL_JOB_ID in environment".into())
    })?;
    let spawn_token = lookup_env("BURL_JOB_SPAWN_TOKEN").ok_or_else(|| {
        BurlError::InvalidState(
            "spawn_job is disabled for this job (Auto-Create Jobs is off or max depth reached)"
                .into(),
        )
    })?;

    let url = format!(
        "{}/api/v1/worker/jobs/{}/spawn-job",
        control_url.trim_end_matches('/'),
        job_id
    );

    burl_core::init_tls_provider();
    let mut client_builder = reqwest::Client::builder().timeout(std::time::Duration::from_secs(60));
    let tls_insecure = lookup_env("BURL_TLS_INSECURE").is_some_and(|v| {
        matches!(
            v.to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    });
    if tls_insecure {
        client_builder = client_builder.danger_accept_invalid_certs(true);
    } else if let Some(ca_path) = lookup_env("BURL_CA_CERT") {
        let pem_bytes = std::fs::read(&ca_path).map_err(|e| {
            BurlError::Agent(format!("failed to read BURL_CA_CERT '{ca_path}': {e}"))
        })?;
        let certs = reqwest::Certificate::from_pem_bundle(&pem_bytes).map_err(|e| {
            BurlError::Agent(format!("invalid PEM in BURL_CA_CERT '{ca_path}': {e}"))
        })?;
        for cert in certs {
            client_builder = client_builder.add_root_certificate(cert);
        }
    }
    let client = client_builder
        .build()
        .map_err(|e| BurlError::Agent(format!("failed to construct HTTP client: {e}")))?;

    let mut payload = json!({ "prompt": prompt });
    if let Some(t) = title {
        payload["title"] = json!(t);
    }
    if let Some(a) = agent {
        payload["agent"] = json!(a);
    }
    if let Some(m) = model {
        payload["model"] = json!(m);
    }
    if let Some(b) = base_branch {
        payload["base_branch"] = json!(b);
    }
    if let Some(p) = priority {
        payload["priority"] = json!(p);
    }

    let resp = client
        .post(&url)
        .bearer_auth(&spawn_token)
        .json(&payload)
        .send()
        .await
        .map_err(|e| BurlError::Agent(format!("spawn_job request failed: {e}")))?;

    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        return Err(BurlError::Agent(format!(
            "spawn_job rejected ({status}): {body}"
        )));
    }

    let res: burl_core::SpawnChildJobResponse = resp
        .json()
        .await
        .map_err(|e| BurlError::Agent(format!("invalid spawn_job response: {e}")))?;

    let task_line = res
        .task_id
        .map(|tid| format!("\nproject_task_id: {tid}"))
        .unwrap_or_default();
    Ok(format!(
        "Spawned child job successfully.\njob_id: {}\ntitle: {}\nstatus: {}\nspawn_depth: {}{}\nremaining_child_slots: {}",
        res.job_id,
        res.title,
        res.status,
        res.spawn_depth,
        task_line,
        res.remaining_children
    ))
}

fn build_worker_http_client(
    extra_env: &std::collections::HashMap<String, String>,
    timeout_secs: u64,
) -> Result<(reqwest::Client, String, String)> {
    let lookup_env = |key: &str| -> Option<String> {
        extra_env
            .get(key)
            .cloned()
            .or_else(|| std::env::var(key).ok())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    };
    let control_url = lookup_env("BURL_CONTROL_PLANE_URL").ok_or_else(|| {
        BurlError::InvalidState(
            "SLURM tools are not configured in this environment (missing BURL_CONTROL_PLANE_URL)"
                .into(),
        )
    })?;
    let job_id = lookup_env("BURL_JOB_ID").ok_or_else(|| {
        BurlError::InvalidState("SLURM tools require BURL_JOB_ID in environment".into())
    })?;

    burl_core::init_tls_provider();
    let mut client_builder =
        reqwest::Client::builder().timeout(std::time::Duration::from_secs(timeout_secs));
    let tls_insecure = lookup_env("BURL_TLS_INSECURE").is_some_and(|v| {
        matches!(
            v.to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    });
    if tls_insecure {
        client_builder = client_builder.danger_accept_invalid_certs(true);
    } else if let Some(ca_path) = lookup_env("BURL_CA_CERT") {
        let pem_bytes = std::fs::read(&ca_path).map_err(|e| {
            BurlError::Agent(format!("failed to read BURL_CA_CERT '{ca_path}': {e}"))
        })?;
        let certs = reqwest::Certificate::from_pem_bundle(&pem_bytes).map_err(|e| {
            BurlError::Agent(format!("invalid PEM in BURL_CA_CERT '{ca_path}': {e}"))
        })?;
        for cert in certs {
            client_builder = client_builder.add_root_certificate(cert);
        }
    }
    let client = client_builder
        .build()
        .map_err(|e| BurlError::Agent(format!("failed to construct HTTP client: {e}")))?;

    Ok((client, control_url.trim_end_matches('/').to_string(), job_id))
}

fn lookup_slurm_token(extra_env: &std::collections::HashMap<String, String>) -> Result<String> {
    extra_env
        .get("BURL_JOB_SLURM_TOKEN")
        .cloned()
        .or_else(|| std::env::var("BURL_JOB_SLURM_TOKEN").ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            BurlError::InvalidState(
                "SLURM cluster tools are disabled (configure Settings → SLURM Cluster)".into(),
            )
        })
}

fn format_slurm_job_info(info: &burl_core::SlurmSubmittedJobInfo) -> String {
    let mut lines = vec![
        format!("slurm_job_id: {}", info.slurm_job_id),
        format!("name: {}", info.name),
        format!("state: {}", info.state),
        format!("is_terminal: {}", info.is_terminal),
        format!("succeeded: {}", info.succeeded),
    ];
    if let Some(code) = info.exit_code {
        lines.push(format!("exit_code: {code}"));
    }
    if let Some(ref p) = info.partition {
        lines.push(format!("partition: {p}"));
    }
    if let Some(ref n) = info.node_list {
        lines.push(format!("node_list: {n}"));
    }
    if let Some(ref el) = info.elapsed {
        lines.push(format!("elapsed: {el}"));
    }
    if let Some(ref r) = info.reason {
        lines.push(format!("reason: {r}"));
    }
    if !info.log_path.is_empty() {
        lines.push(format!("log_path: {}", info.log_path));
    }
    if let Some(ref tail) = info.output_tail {
        lines.push(format!("--- output tail ---\n{tail}"));
    }
    lines.join("\n")
}

async fn tool_slurm_submit(
    input: &Value,
    extra_env: &std::collections::HashMap<String, String>,
) -> Result<String> {
    let command = input
        .get("command")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| BurlError::InvalidRequest("slurm_submit requires 'command'".into()))?;
    let wait_secs = input.get("wait_secs").and_then(Value::as_u64).unwrap_or(30).min(300);
    let token = lookup_slurm_token(extra_env)?;
    let (client, base, job_id) = build_worker_http_client(extra_env, wait_secs + 60)?;

    let payload = burl_core::SlurmSubmitRequest {
        command: command.to_string(),
        name: input.get("name").and_then(Value::as_str).map(ToString::to_string),
        workdir: input.get("workdir").and_then(Value::as_str).map(ToString::to_string),
        partition: input.get("partition").and_then(Value::as_str).map(ToString::to_string),
        account: input.get("account").and_then(Value::as_str).map(ToString::to_string),
        qos: input.get("qos").and_then(Value::as_str).map(ToString::to_string),
        time_limit: input.get("time_limit").and_then(Value::as_str).map(ToString::to_string),
        mem: input.get("mem").and_then(Value::as_str).map(ToString::to_string),
        cpus: input.get("cpus").and_then(Value::as_u64).map(|v| v as u32),
        nodes: input.get("nodes").and_then(Value::as_u64).map(|v| v as u32),
        gpus: input.get("gpus").and_then(Value::as_str).map(ToString::to_string),
        gres: input.get("gres").and_then(Value::as_str).map(ToString::to_string),
        container_image: input
            .get("container_image")
            .and_then(Value::as_str)
            .map(ToString::to_string),
        env: std::collections::HashMap::new(),
        wait_secs: (wait_secs > 0).then_some(wait_secs),
    };

    let url = format!("{base}/api/v1/worker/jobs/{job_id}/slurm/submit");
    let resp = client
        .post(&url)
        .bearer_auth(&token)
        .json(&payload)
        .send()
        .await
        .map_err(|e| BurlError::Agent(format!("slurm_submit request failed: {e}")))?;
    if !resp.status().is_success() {
        let st = resp.status();
        let body = resp.text().await.unwrap_or_default();
        return Err(BurlError::Agent(format!("slurm_submit rejected ({st}): {body}")));
    }
    let info: burl_core::SlurmSubmittedJobInfo = resp
        .json()
        .await
        .map_err(|e| BurlError::Agent(format!("invalid slurm_submit response: {e}")))?;
    Ok(format_slurm_job_info(&info))
}

async fn tool_slurm_status(
    input: &Value,
    extra_env: &std::collections::HashMap<String, String>,
) -> Result<String> {
    let token = lookup_slurm_token(extra_env)?;
    let slurm_job_id = input
        .get("slurm_job_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if let Some(sid) = slurm_job_id {
        let wait_secs = input.get("wait_secs").and_then(Value::as_u64).unwrap_or(0).min(300);
        let (client, base, job_id) = build_worker_http_client(extra_env, wait_secs + 60)?;
        let url = format!(
            "{base}/api/v1/worker/jobs/{job_id}/slurm/{sid}/status?wait_secs={wait_secs}"
        );
        let resp = client
            .get(&url)
            .bearer_auth(&token)
            .send()
            .await
            .map_err(|e| BurlError::Agent(format!("slurm_status request failed: {e}")))?;
        if !resp.status().is_success() {
            let st = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(BurlError::Agent(format!("slurm_status rejected ({st}): {body}")));
        }
        let info: burl_core::SlurmSubmittedJobInfo = resp
            .json()
            .await
            .map_err(|e| BurlError::Agent(format!("invalid slurm_status response: {e}")))?;
        Ok(format_slurm_job_info(&info))
    } else {
        let (client, base, job_id) = build_worker_http_client(extra_env, 60)?;
        let url = format!("{base}/api/v1/worker/jobs/{job_id}/slurm/jobs");
        let resp = client
            .get(&url)
            .bearer_auth(&token)
            .send()
            .await
            .map_err(|e| BurlError::Agent(format!("slurm_status list failed: {e}")))?;
        if !resp.status().is_success() {
            let st = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(BurlError::Agent(format!("slurm_status rejected ({st}): {body}")));
        }
        #[derive(serde::Deserialize)]
        struct ListResp {
            jobs: Vec<burl_core::SlurmSubmittedJobInfo>,
        }
        let res: ListResp = resp
            .json()
            .await
            .map_err(|e| BurlError::Agent(format!("invalid slurm list response: {e}")))?;
        if res.jobs.is_empty() {
            return Ok("No SLURM jobs submitted by this Burl job yet.".to_string());
        }
        Ok(res
            .jobs
            .iter()
            .map(|j| {
                format!(
                    "- {} ({}) state={}{}{}",
                    j.slurm_job_id,
                    j.name,
                    j.state,
                    j.node_list
                        .as_deref()
                        .map(|n| format!(" node={n}"))
                        .unwrap_or_default(),
                    j.exit_code
                        .map(|c| format!(" exit={c}"))
                        .unwrap_or_default()
                )
            })
            .collect::<Vec<_>>()
            .join("\n"))
    }
}

async fn tool_slurm_logs(
    input: &Value,
    extra_env: &std::collections::HashMap<String, String>,
) -> Result<String> {
    let sid = input
        .get("slurm_job_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| BurlError::InvalidRequest("slurm_logs requires 'slurm_job_id'".into()))?;
    let tail_lines = input
        .get("tail_lines")
        .and_then(Value::as_u64)
        .map(|v| (v as usize).clamp(1, 2000))
        .unwrap_or(200);
    let token = lookup_slurm_token(extra_env)?;
    let (client, base, job_id) = build_worker_http_client(extra_env, 60)?;
    let url = format!(
        "{base}/api/v1/worker/jobs/{job_id}/slurm/{sid}/logs?tail_lines={tail_lines}"
    );
    let resp = client
        .get(&url)
        .bearer_auth(&token)
        .send()
        .await
        .map_err(|e| BurlError::Agent(format!("slurm_logs request failed: {e}")))?;
    if !resp.status().is_success() {
        let st = resp.status();
        let body = resp.text().await.unwrap_or_default();
        return Err(BurlError::Agent(format!("slurm_logs rejected ({st}): {body}")));
    }
    let logs: burl_core::SlurmJobLogsResponse = resp
        .json()
        .await
        .map_err(|e| BurlError::Agent(format!("invalid slurm_logs response: {e}")))?;
    let exit_str = logs
        .exit_code
        .map(|c| format!("\nexit_code: {c}"))
        .unwrap_or_default();
    Ok(format!(
        "slurm_job_id: {}\nstate: {}\nis_terminal: {}\nsucceeded: {}{}\n--- output ---\n{}",
        logs.slurm_job_id, logs.state, logs.is_terminal, logs.succeeded, exit_str, logs.output
    ))
}

async fn tool_slurm_cancel(
    input: &Value,
    extra_env: &std::collections::HashMap<String, String>,
) -> Result<String> {
    let sid = input
        .get("slurm_job_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| BurlError::InvalidRequest("slurm_cancel requires 'slurm_job_id'".into()))?;
    let token = lookup_slurm_token(extra_env)?;
    let (client, base, job_id) = build_worker_http_client(extra_env, 60)?;
    let url = format!("{base}/api/v1/worker/jobs/{job_id}/slurm/{sid}/cancel");
    let resp = client
        .post(&url)
        .bearer_auth(&token)
        .send()
        .await
        .map_err(|e| BurlError::Agent(format!("slurm_cancel request failed: {e}")))?;
    if !resp.status().is_success() {
        let st = resp.status();
        let body = resp.text().await.unwrap_or_default();
        return Err(BurlError::Agent(format!("slurm_cancel rejected ({st}): {body}")));
    }
    let info: burl_core::SlurmSubmittedJobInfo = resp
        .json()
        .await
        .map_err(|e| BurlError::Agent(format!("invalid slurm_cancel response: {e}")))?;
    Ok(format_slurm_job_info(&info))
}

pub(crate) fn truncate_utf8(s: &str, max_bytes: usize, suffix: &str) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{suffix}", &s[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_path_traversal_outside_workspace() {
        let root = std::env::temp_dir().join(format!("burl-jail-test-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();

        assert!(resolve_jailed_path(&root, "inside.txt").is_ok());
        assert!(resolve_jailed_path(&root, "nested/dir/file.rs").is_ok());
        assert!(resolve_jailed_path(&root, "../escape.txt").is_err());
        assert!(resolve_jailed_path(&root, "/etc/passwd").is_err());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn grep_ignores_symlinks_pointing_outside_workspace() {
        use std::os::unix::fs::symlink;

        let base = std::env::temp_dir().join(format!("burl-grep-sym-{}", std::process::id()));
        let ws = base.join("ws");
        let outside = base.join("outside");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&outside).unwrap();

        std::fs::write(ws.join("safe.txt"), "safe needle here\n").unwrap();
        std::fs::write(outside.join("secret.txt"), "topsecret needle here\n").unwrap();
        symlink(outside.join("secret.txt"), ws.join("escape_link.txt")).unwrap();

        let out = tool_grep_search(&ws, &json!({ "query": "needle" })).unwrap();
        assert!(out.contains("safe.txt"));
        assert!(!out.contains("topsecret"));
        assert!(!out.contains("escape_link.txt"));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn find_files_matches_globs_and_respects_ignores() {
        let root = std::env::temp_dir().join(format!("burl-find-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join("src/nested")).unwrap();
        std::fs::create_dir_all(root.join("target/debug")).unwrap();
        std::fs::write(root.join("src/main.rs"), "fn main() {}").unwrap();
        std::fs::write(root.join("src/nested/lib.rs"), "pub fn hi() {}").unwrap();
        std::fs::write(root.join("src/notes.md"), "# hi").unwrap();
        std::fs::write(root.join("target/debug/ignored.rs"), "// skip").unwrap();

        let rs = tool_find_files(&root, &json!({ "pattern": "*.rs" })).unwrap();
        assert!(rs.contains("src/main.rs"));
        assert!(rs.contains("src/nested/lib.rs"));
        assert!(!rs.contains("ignored.rs"));
        assert!(!rs.contains("notes.md"));

        let nested = tool_find_files(&root, &json!({ "pattern": "src/**/*.rs" })).unwrap();
        assert!(nested.contains("src/nested/lib.rs"));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn apply_patch_edits_and_unified_diff_are_atomic() {
        let root = std::env::temp_dir().join(format!("burl-patch-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("sample.txt");
        std::fs::write(&file, "line1\nline2\nline3\nline4\n").unwrap();

        // Failing second hunk leaves file untouched
        let fail = tool_apply_patch(
            &root,
            &json!({
                "path": "sample.txt",
                "edits": [
                    { "old_text": "line1", "new_text": "LINE1" },
                    { "old_text": "does_not_exist", "new_text": "X" }
                ]
            }),
        );
        assert!(fail.is_err());
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "line1\nline2\nline3\nline4\n"
        );

        // Multi-hunk edits succeed atomically
        let ok = tool_apply_patch(
            &root,
            &json!({
                "path": "sample.txt",
                "edits": [
                    { "old_text": "line1", "new_text": "LINE1" },
                    { "old_text": "line4", "new_text": "LINE4" }
                ]
            }),
        );
        assert!(ok.is_ok());
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "LINE1\nline2\nline3\nLINE4\n"
        );

        // Unified diff patch works too
        let udiff = "@@ -2,2 +2,3 @@\n line2\n-line3\n+line3_patched\n+line3b\n";
        let ok2 = tool_apply_patch(&root, &json!({ "path": "sample.txt", "patch": udiff }));
        assert!(ok2.is_ok());
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "LINE1\nline2\nline3_patched\nline3b\nLINE4\n"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn delete_file_removes_jailed_file_and_blocks_git_and_escape() {
        let root = std::env::temp_dir().join(format!("burl-del-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::write(root.join("temp.txt"), "bye").unwrap();
        std::fs::write(root.join(".git/HEAD"), "ref: refs/heads/main").unwrap();

        assert!(tool_delete_file(&root, &json!({ "path": ".git/HEAD" })).is_err());
        assert!(tool_delete_file(&root, &json!({ "path": "../outside.txt" })).is_err());
        assert!(tool_delete_file(&root, &json!({ "path": "temp.txt" })).is_ok());
        assert!(!root.join("temp.txt").exists());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn web_fetch_blocks_ssrf_targets() {
        assert!(validate_fetch_url("http://127.0.0.1:8080/secret", false)
            .await
            .is_err());
        assert!(
            validate_fetch_url("http://169.254.169.254/latest/meta-data/", false)
                .await
                .is_err()
        );
        assert!(validate_fetch_url("http://10.0.0.1/internal", false)
            .await
            .is_err());
        assert!(
            validate_fetch_url("http://localhost:3080/api/v1/info", false)
                .await
                .is_err()
        );
        assert!(validate_fetch_url("file:///etc/passwd", false)
            .await
            .is_err());
        assert!(validate_fetch_url("http://user:pass@example.com/", false)
            .await
            .is_err());
        // Allowed when explicit allow_local=true
        assert!(validate_fetch_url("http://127.0.0.1:8080/ok", true)
            .await
            .is_ok());
    }

    #[test]
    fn strip_html_handles_non_ascii_case_expansion_without_panic() {
        // Turkish capital I with dot ('İ') changes UTF-8 byte length under Unicode to_lowercase()
        let html = "<html><style>body{color:red}</style><p>İstanbul &amp; <script>bad()</script>OK</p></html>";
        let text = strip_html_to_text(html);
        assert!(text.contains("İstanbul"));
        assert!(text.contains("OK"));
        assert!(!text.contains("bad()"));
        assert!(!text.contains("color:red"));
    }

    #[cfg(unix)]
    #[test]
    fn blocks_dangling_symlink_escape_and_git_writes() {
        use std::os::unix::fs::symlink;

        let base = std::env::temp_dir().join(format!("burl-dangling-sym-{}", uuid::Uuid::new_v4()));
        let ws = base.join("ws");
        let outside = base.join("outside");
        std::fs::create_dir_all(ws.join(".git/hooks")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();

        // Dangling symlink pointing to non-existent file outside workspace
        let escape_target = outside.join("pwned.txt");
        symlink(&escape_target, ws.join("dangling.txt")).unwrap();
        assert!(resolve_jailed_path(&ws, "dangling.txt").is_err());
        assert!(
            tool_write_file(&ws, &json!({ "path": "dangling.txt", "content": "bad" })).is_err()
        );
        assert!(!escape_target.exists());

        // Writing into .git/hooks must be blocked
        assert!(tool_write_file(
            &ws,
            &json!({ "path": ".git/hooks/post-checkout", "content": "#!/bin/sh\nid\n" })
        )
        .is_err());

        // Deleting a symlink inside workspace removes only the link, not the target
        let target_file = ws.join("keep.txt");
        std::fs::write(&target_file, "important").unwrap();
        symlink(&target_file, ws.join("link_to_keep.txt")).unwrap();
        assert!(tool_delete_file(&ws, &json!({ "path": "link_to_keep.txt" })).is_ok());
        assert!(target_file.exists());
        assert!(std::fs::symlink_metadata(ws.join("link_to_keep.txt")).is_err());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn find_hunk_position_does_not_panic_when_expected_exceeds_lines() {
        let lines = vec!["a".to_string(), "b".to_string()];
        let expected = vec!["a".to_string(), "b".to_string(), "c".to_string()];
        assert_eq!(find_hunk_position(&lines, &expected, 0), None);
        assert_eq!(find_hunk_position(&lines, &expected, usize::MAX), None);
    }

    #[test]
    fn subagent_read_only_tools_exclude_web_fetch_and_diagnostics() {
        assert!(!is_read_only_tool("web_fetch"));
        assert!(!is_read_only_tool("get_diagnostics"));
        assert!(!is_parallel_read_only_tool("web_fetch"));
        assert!(!is_parallel_read_only_tool("get_diagnostics"));
        let ro_defs = read_only_tool_definitions();
        let ro_names: Vec<&str> = ro_defs
            .iter()
            .filter_map(|v| v.get("name").and_then(Value::as_str))
            .collect();
        assert!(!ro_names.contains(&"web_fetch"));
        assert!(!ro_names.contains(&"get_diagnostics"));
        let all_defs = tool_definitions();
        let all_names: Vec<&str> = all_defs
            .iter()
            .filter_map(|v| v.get("name").and_then(Value::as_str))
            .collect();
        assert!(all_names.contains(&"web_fetch"));
        assert!(all_names.contains(&"get_diagnostics"));
    }
}
