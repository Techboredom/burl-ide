use burl_core::{BurlError, Result, CONTROL_PLANE_SECRET_ENVS};
use serde_json::{json, Value};
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use tokio::process::Command;

const MAX_OUTPUT_BYTES: usize = 32_768;
const MAX_GREP_MATCHES: usize = 100;
const COMMAND_TIMEOUT_SECS: u64 = 120;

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

/// JSON Schema definitions for the built-in Rust agent tools.
pub fn tool_definitions() -> Vec<Value> {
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
            "name": "run_command",
            "description": "Run a shell command inside the workspace directory (tests, builds, git status, etc.).",
            "input_schema": {
                "type": "object",
                "properties": {
                    "command": { "type": "string", "description": "Shell command to execute" }
                },
                "required": ["command"]
            }
        }),
    ]
}

pub async fn execute_tool(workspace_root: &Path, tool_name: &str, input: &Value) -> (String, bool) {
    let result = match tool_name {
        "list_dir" => tool_list_dir(workspace_root, input),
        "read_file" => tool_read_file(workspace_root, input),
        "write_file" => tool_write_file(workspace_root, input),
        "edit_file" => tool_edit_file(workspace_root, input),
        "grep_search" => tool_grep_search(workspace_root, input),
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
        if matches!(
            name_str.as_ref(),
            ".git" | "target" | "node_modules" | ".burl-data" | "dist"
        ) {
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

async fn tool_run_command(workspace_root: &Path, input: &Value) -> Result<String> {
    let command = input
        .get("command")
        .and_then(Value::as_str)
        .ok_or_else(|| BurlError::InvalidRequest("run_command requires 'command'".into()))?;

    let mut cmd = Command::new("/bin/sh");
    for secret_key in CONTROL_PLANE_SECRET_ENVS {
        cmd.env_remove(secret_key);
    }
    let fut = cmd
        .args(["-lc", command])
        .current_dir(workspace_root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output();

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
}
