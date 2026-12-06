use burl_core::{BurlError, Result, CONTROL_PLANE_SECRET_ENVS};
use serde_json::{json, Value};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use tokio::process::Command;

const MAX_OUTPUT_BYTES: usize = 32_768;
const MAX_GREP_MATCHES: usize = 100;
const MAX_FIND_RESULTS: usize = 500;
const DEFAULT_FIND_RESULTS: usize = 200;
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

/// Resolves `rel_or_abs` ensuring the resulting path is strictly contained
/// within `workspace_root` (preventing path traversal outside the worktree).
pub fn resolve_jailed_path(workspace_root: &Path, input: &str) -> Result<PathBuf> {
    let canonical_root =
        std::fs::canonicalize(workspace_root).unwrap_or_else(|_| workspace_root.to_path_buf());

    let candidate = Path::new(input);
    let combined = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        canonical_root.join(candidate)
    };

    // Normalize lexical components (`..` and `.`) without requiring the file to exist yet
    let normalized = normalize_lexical(&combined);

    // If an ancestor exists, canonicalize it to catch symlinks escaping the worktree
    let resolved = canonicalize_nearest(&normalized)?;

    if !resolved.starts_with(&canonical_root) {
        return Err(BurlError::Agent(format!(
            "path '{}' escapes job workspace '{}'",
            input,
            canonical_root.display()
        )));
    }

    Ok(resolved)
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn canonicalize_nearest(path: &Path) -> Result<PathBuf> {
    if path.exists() {
        return Ok(std::fs::canonicalize(path)?);
    }
    let mut suffix = Vec::new();
    let mut current = path.to_path_buf();
    while !current.exists() {
        let Some(name) = current.file_name() else {
            return Ok(path.to_path_buf());
        };
        suffix.push(name.to_os_string());
        if !current.pop() {
            return Ok(path.to_path_buf());
        }
    }
    let mut base = std::fs::canonicalize(&current)?;
    for part in suffix.into_iter().rev() {
        base.push(part);
    }
    Ok(base)
}

/// Checks whether a directory entry stays strictly inside `canonical_root` (blocking external symlinks).
fn entry_stays_in_root(canonical_root: &Path, entry: &std::fs::DirEntry) -> Option<(bool, bool)> {
    let ft = entry.file_type().ok()?;
    if ft.is_symlink() {
        let target = std::fs::canonicalize(entry.path()).ok()?;
        if !target.starts_with(canonical_root) {
            return None;
        }
        let meta = std::fs::metadata(&target).ok()?;
        Some((meta.is_dir(), meta.is_file()))
    } else {
        Some((ft.is_dir(), ft.is_file()))
    }
}

/// Returns `true` if a tool is strictly read-only and safe to execute concurrently
/// in parallel batches within a turn (excluding policy-gated `web_fetch`).
pub fn is_parallel_read_only_tool(name: &str) -> bool {
    matches!(
        name,
        "list_dir"
            | "find_files"
            | "read_file"
            | "grep_search"
            | "git_status"
            | "git_diff"
            | "spawn_subagent"
    )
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
    ]
}

/// JSON Schema definitions for the full built-in Rust agent toolset.
pub fn tool_definitions() -> Vec<Value> {
    let mut defs = read_only_tool_definitions();
    defs.extend([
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

pub async fn execute_tool(workspace_root: &Path, tool_name: &str, input: &Value) -> (String, bool) {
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
        "web_fetch" => tool_web_fetch(input).await,
        "run_command" => tool_run_command(workspace_root, input).await,
        other => Err(BurlError::Agent(format!("unknown tool: {other}"))),
    };

    match result {
        Ok(out) => (truncate_output(out), false),
        Err(e) => (format!("Error: {e}"), true),
    }
}

fn tool_list_dir(workspace_root: &Path, input: &Value) -> Result<String> {
    let rel = input.get("path").and_then(Value::as_str).unwrap_or(".");
    let dir = resolve_jailed_path(workspace_root, rel)?;
    let canonical_root =
        std::fs::canonicalize(workspace_root).unwrap_or_else(|_| workspace_root.to_path_buf());
    let mut entries = Vec::new();
    for entry in std::fs::read_dir(&dir)? {
        let entry = entry?;
        let Some((is_dir, _)) = entry_stays_in_root(&canonical_root, &entry) else {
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
    let canonical_root =
        std::fs::canonicalize(workspace_root).unwrap_or_else(|_| workspace_root.to_path_buf());

    let match_against_path = pattern.contains('/');
    let mut found = Vec::new();
    find_walk(
        &canonical_root,
        &start_dir,
        pattern,
        match_against_path,
        max_results,
        &mut found,
    );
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

fn find_walk(
    root: &Path,
    dir: &Path,
    pattern: &str,
    match_against_path: bool,
    max_results: usize,
    found: &mut Vec<String>,
) {
    if found.len() >= max_results {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if found.len() >= max_results {
            break;
        }
        let path = entry.path();
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if IGNORED_DIRS.contains(&name_str.as_ref()) {
            continue;
        }
        let Some((is_dir, is_file)) = entry_stays_in_root(root, &entry) else {
            continue;
        };
        if is_dir {
            find_walk(root, &path, pattern, match_against_path, max_results, found);
        } else if is_file {
            let rel_path = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            let candidate = if match_against_path {
                rel_path.as_str()
            } else {
                name_str.as_ref()
            };
            if glob_match(pattern, candidate)
                || (!match_against_path && glob_match(pattern, &rel_path))
            {
                found.push(rel_path);
            }
        }
    }
}

/// Lightweight glob matcher supporting `*` (single segment), `**` (recursive segments), and `?`.
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    glob_match_inner(&p, &t, 0, 0)
}

fn glob_match_inner(p: &[char], t: &[char], mut pi: usize, mut ti: usize) -> bool {
    while pi < p.len() {
        if p[pi] == '*' {
            // Check for `**`
            if pi + 1 < p.len() && p[pi + 1] == '*' {
                let mut next_pi = pi + 2;
                if next_pi < p.len() && p[next_pi] == '/' {
                    next_pi += 1;
                }
                if next_pi == p.len() {
                    return true;
                }
                for skip in ti..=t.len() {
                    if glob_match_inner(p, t, next_pi, skip) {
                        return true;
                    }
                }
                return false;
            } else {
                // Single `*`: match any non-'/' characters
                let next_pi = pi + 1;
                for skip in ti..=t.len() {
                    if skip > ti && t[skip - 1] == '/' {
                        break;
                    }
                    if glob_match_inner(p, t, next_pi, skip) {
                        return true;
                    }
                }
                return false;
            }
        } else if p[pi] == '?' {
            if ti >= t.len() || t[ti] == '/' {
                return false;
            }
            pi += 1;
            ti += 1;
        } else {
            if ti >= t.len() || p[pi].to_ascii_lowercase() != t[ti].to_ascii_lowercase() {
                return false;
            }
            pi += 1;
            ti += 1;
        }
    }
    ti == t.len()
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

    if start > lines.len() && !lines.is_empty() {
        return Ok(format!("File has only {} lines.", lines.len()));
    }

    let mut out = String::new();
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

    let path = resolve_jailed_path(workspace_root, rel)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&path, content)?;
    Ok(format!("Wrote {} bytes to {rel}", content.len()))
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

    let path = resolve_jailed_path(workspace_root, rel)?;
    let content = std::fs::read_to_string(&path)?;
    let occurrences = content.matches(old_text).count();
    if occurrences == 0 {
        return Err(BurlError::Agent(format!("old_text not found in '{rel}'")));
    }
    if occurrences > 1 {
        return Err(BurlError::Agent(format!(
            "old_text matched {occurrences} times in '{rel}'; provide more surrounding context"
        )));
    }

    let updated = content.replacen(old_text, new_text, 1);
    std::fs::write(&path, updated)?;
    Ok(format!("Successfully updated {rel}"))
}

fn tool_apply_patch(workspace_root: &Path, input: &Value) -> Result<String> {
    let rel = input
        .get("path")
        .and_then(Value::as_str)
        .ok_or_else(|| BurlError::InvalidRequest("apply_patch requires 'path'".into()))?;
    let path = resolve_jailed_path(workspace_root, rel)?;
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
            let count = working.matches(old_text).count();
            if count == 0 {
                return Err(BurlError::Agent(format!(
                    "apply_patch failed at edits[{idx}]: old_text not found in '{rel}' (file left unchanged)"
                )));
            }
            if count > 1 {
                return Err(BurlError::Agent(format!(
                    "apply_patch failed at edits[{idx}]: old_text matched {count} times in '{rel}' (file left unchanged)"
                )));
            }
            working = working.replacen(old_text, new_text, 1);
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
    if hint + expected.len() <= lines.len() && lines[hint..hint + expected.len()] == *expected {
        return Some(hint);
    }
    // Search nearby within ±40 lines before scanning full file
    let max_start = lines.len().saturating_sub(expected.len());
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
    let path = resolve_jailed_path(workspace_root, rel)?;
    let canonical_root =
        std::fs::canonicalize(workspace_root).unwrap_or_else(|_| workspace_root.to_path_buf());
    if path == canonical_root {
        return Err(BurlError::Agent("cannot delete workspace root".into()));
    }
    if path
        .strip_prefix(&canonical_root)
        .ok()
        .is_some_and(|p| p.components().any(|c| c.as_os_str() == ".git"))
    {
        return Err(BurlError::Agent(
            "refusing to delete files inside '.git'".into(),
        ));
    }
    if !path.exists() {
        return Err(BurlError::Agent(format!("file '{rel}' does not exist")));
    }
    if path.is_dir() {
        return Err(BurlError::Agent(format!(
            "'{rel}' is a directory; delete_file only removes files"
        )));
    }
    std::fs::remove_file(&path)?;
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
    let canonical_root =
        std::fs::canonicalize(workspace_root).unwrap_or_else(|_| workspace_root.to_path_buf());

    let query_lower = query.to_lowercase();
    let mut matches = Vec::new();
    grep_walk(&canonical_root, &start_dir, &query_lower, &mut matches);

    if matches.is_empty() {
        Ok(format!("No matches found for '{query}'."))
    } else {
        Ok(matches.join("\n"))
    }
}

fn grep_walk(root: &Path, dir: &Path, query_lower: &str, matches: &mut Vec<String>) {
    if matches.len() >= MAX_GREP_MATCHES {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if matches.len() >= MAX_GREP_MATCHES {
            break;
        }
        let path = entry.path();
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if IGNORED_DIRS.contains(&name_str.as_ref()) {
            continue;
        }
        let Some((is_dir, is_file)) = entry_stays_in_root(root, &entry) else {
            continue;
        };
        if is_dir {
            grep_walk(root, &path, query_lower, matches);
        } else if is_file {
            let Ok(meta) = std::fs::metadata(&path) else {
                continue;
            };
            if meta.len() > 512 * 1024 {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            let rel = path.strip_prefix(root).unwrap_or(&path).display();
            for (idx, line) in text.lines().enumerate() {
                if line.to_lowercase().contains(query_lower) {
                    matches.push(format!("{rel}:{}: {}", idx + 1, line.trim()));
                    if matches.len() >= MAX_GREP_MATCHES {
                        break;
                    }
                }
            }
        }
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
    cmd.current_dir(workspace_root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    cmd
}

async fn tool_git_status(workspace_root: &Path, input: &Value) -> Result<String> {
    let short = input.get("short").and_then(Value::as_bool).unwrap_or(true);
    let mut cmd = sanitized_command("git", workspace_root);
    if short {
        cmd.args(["status", "--porcelain=v1", "-b"]);
    } else {
        cmd.arg("status");
    }
    let out = tokio::time::timeout(std::time::Duration::from_secs(30), cmd.output())
        .await
        .map_err(|_| BurlError::Agent("git status timed out".into()))??;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(BurlError::Agent(format!(
            "git status failed: {}",
            stderr.trim()
        )));
    }
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    if stdout.trim().is_empty() {
        Ok("Working tree clean.".to_string())
    } else {
        Ok(stdout)
    }
}

async fn tool_git_diff(workspace_root: &Path, input: &Value) -> Result<String> {
    let staged = input
        .get("staged")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let stat = input.get("stat").and_then(Value::as_bool).unwrap_or(false);
    let mut cmd = sanitized_command("git", workspace_root);
    cmd.arg("diff");
    if staged {
        cmd.arg("--cached");
    }
    if stat {
        cmd.arg("--stat");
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
        // Verify path stays jailed inside workspace
        let resolved = resolve_jailed_path(workspace_root, rel)?;
        let canonical_root =
            std::fs::canonicalize(workspace_root).unwrap_or_else(|_| workspace_root.to_path_buf());
        let safe_rel = resolved
            .strip_prefix(&canonical_root)
            .unwrap_or(&resolved)
            .to_string_lossy()
            .to_string();
        cmd.arg("--").arg(safe_rel);
    }

    let out = tokio::time::timeout(std::time::Duration::from_secs(30), cmd.output())
        .await
        .map_err(|_| BurlError::Agent("git diff timed out".into()))??;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(BurlError::Agent(format!(
            "git diff failed: {}",
            stderr.trim()
        )));
    }
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    if stdout.trim().is_empty() {
        Ok("No differences.".to_string())
    } else {
        Ok(stdout)
    }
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

    let mut current_url = validate_fetch_url(raw_url, allow_local).await?;

    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(WEB_FETCH_TIMEOUT_SECS))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent("Burl-Agent/0.1")
        .build()
        .map_err(|e| BurlError::Agent(format!("web_fetch client error: {e}")))?;

    for hop in 0..=MAX_WEB_FETCH_REDIRECTS {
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
            current_url = validate_fetch_url(next.as_str(), allow_local).await?;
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

        let mut out = format!("status: {status}\nurl: {current_url}\n---\n{cleaned}");
        if out.len() > max_bytes {
            let mut end = max_bytes;
            while end > 0 && !out.is_char_boundary(end) {
                end -= 1;
            }
            out.truncate(end);
            out.push_str("\n… [truncated]");
        }
        return Ok(out);
    }

    Err(BurlError::Agent("web_fetch failed unexpectedly".into()))
}

/// Validates a URL for `web_fetch` and blocks SSRF targets (loopback, private,
/// link-local / cloud metadata, CGNAT, multicast, unspecified) unless `allow_local` is true.
pub async fn validate_fetch_url(raw_url: &str, allow_local: bool) -> Result<reqwest::Url> {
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

    if !allow_local {
        let host_lower = host.to_lowercase();
        if host_lower == "localhost"
            || host_lower.ends_with(".localhost")
            || host_lower == "metadata.google.internal"
            || host_lower.ends_with(".internal")
        {
            return Err(BurlError::Agent(format!(
                "web_fetch blocked private/local host '{host}' (SSRF protection)"
            )));
        }

        if let Ok(ip) = host.trim_matches(['[', ']']).parse::<IpAddr>() {
            if is_blocked_ssrf_ip(ip) {
                return Err(BurlError::Agent(format!(
                    "web_fetch blocked non-public IP '{ip}' (SSRF protection)"
                )));
            }
        } else {
            let addrs = tokio::net::lookup_host((host, port)).await.map_err(|e| {
                BurlError::Agent(format!("DNS resolution failed for '{host}': {e}"))
            })?;
            let mut resolved_any = false;
            for sock in addrs {
                resolved_any = true;
                if is_blocked_ssrf_ip(sock.ip()) {
                    return Err(BurlError::Agent(format!(
                        "web_fetch blocked host '{host}' resolving to non-public IP '{}' (SSRF protection)",
                        sock.ip()
                    )));
                }
            }
            if !resolved_any {
                return Err(BurlError::Agent(format!(
                    "DNS resolution returned no addresses for '{host}'"
                )));
            }
        }
    }

    Ok(url)
}

pub fn is_blocked_ssrf_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_blocked_ssrf_v4(v4),
        IpAddr::V6(v6) => is_blocked_ssrf_v6(v6),
    }
}

fn is_blocked_ssrf_v4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local() // covers 169.254.169.254 cloud metadata
        || ip.is_broadcast()
        || ip.is_multicast()
        || ip.is_unspecified()
        || (o[0] == 100 && (64..=127).contains(&o[1])) // CGNAT 100.64.0.0/10
        || (o[0] == 192 && o[1] == 0 && o[2] == 0)
        || (o[0] == 198 && (o[1] == 18 || o[1] == 19))
}

fn is_blocked_ssrf_v6(ip: Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_blocked_ssrf_v4(v4);
    }
    let seg0 = ip.segments()[0];
    ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        || (seg0 & 0xfe00) == 0xfc00 // unique local fc00::/7
        || (seg0 & 0xffc0) == 0xfe80 // link-local fe80::/10
}

fn strip_html_to_text(html: &str) -> String {
    // Drop <script>...</script> and <style>...</style> blocks, then strip remaining tags
    let lower = html.to_lowercase();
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

async fn tool_run_command(workspace_root: &Path, input: &Value) -> Result<String> {
    let command = input
        .get("command")
        .and_then(Value::as_str)
        .ok_or_else(|| BurlError::InvalidRequest("run_command requires 'command'".into()))?;

    let mut cmd = sanitized_command("/bin/sh", workspace_root);
    let fut = cmd.args(["-lc", command]).output();

    let out = tokio::time::timeout(std::time::Duration::from_secs(COMMAND_TIMEOUT_SECS), fut)
        .await
        .map_err(|_| {
            BurlError::Agent(format!("command timed out after {COMMAND_TIMEOUT_SECS}s"))
        })??;

    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let code = out.status.code().unwrap_or(-1);

    let mut combined = format!("exit_code: {code}\n");
    if !stdout.is_empty() {
        combined.push_str("--- stdout ---\n");
        combined.push_str(&stdout);
        if !combined.ends_with('\n') {
            combined.push('\n');
        }
    }
    if !stderr.is_empty() {
        combined.push_str("--- stderr ---\n");
        combined.push_str(&stderr);
    }
    Ok(combined)
}

fn truncate_output(mut s: String) -> String {
    if s.len() <= MAX_OUTPUT_BYTES {
        return s;
    }
    let mut end = MAX_OUTPUT_BYTES;
    while !s.is_char_boundary(end) && end > 0 {
        end -= 1;
    }
    s.truncate(end);
    s.push_str("\n… [truncated]");
    s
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
}
