use burl_core::{is_control_plane_secret_env, CONTROL_PLANE_SECRET_ENVS};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::process::Command;

const DIAGNOSTICS_TIMEOUT: Duration = Duration::from_secs(45);
const MAX_DIAGNOSTICS: usize = 60;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiagnosticItem {
    pub severity: String,
    pub file: String,
    pub line: u32,
    pub column: u32,
    pub code: Option<String>,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DiagLanguage {
    Rust,
    TypeScript,
    Python,
    Go,
}

impl DiagLanguage {
    fn as_str(&self) -> &'static str {
        match self {
            Self::Rust => "rust",
            Self::TypeScript => "typescript",
            Self::Python => "python",
            Self::Go => "go",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "rust" | "rs" | "cargo" => Some(Self::Rust),
            "ts" | "tsx" | "js" | "jsx" | "typescript" | "javascript" => Some(Self::TypeScript),
            "py" | "python" => Some(Self::Python),
            "go" | "golang" => Some(Self::Go),
            _ => None,
        }
    }
}

/// Runs compiler / type-checker diagnostics for the workspace (or a focused relative `path`)
/// and returns a compact, structured diagnostic report for the Native Rust Agent.
pub async fn run_get_diagnostics(workspace_root: &Path, input: &Value) -> (String, bool) {
    let target_path = input
        .get("path")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != ".");
    let requested_lang = input
        .get("language")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("auto"));

    // Validate path stays inside workspace when provided
    let normalized_filter = if let Some(rel) = target_path {
        let cleaned = rel.trim_start_matches("./").replace('\\', "/");
        if cleaned.starts_with('-') || rel.starts_with('-') {
            return (
                "Invalid path: diagnostic filter path cannot start with '-'".to_string(),
                true,
            );
        }
        if let Err(e) = crate::tools::resolve_jailed_path(workspace_root, rel) {
            return (format!("Invalid path: {e}"), true);
        }
        Some(cleaned)
    } else {
        None
    };

    let languages = if let Some(lang_str) = requested_lang {
        match DiagLanguage::parse(lang_str) {
            Some(l) => vec![l],
            None => {
                return (
                    format!(
                        "Unsupported language '{lang_str}'. Supported: rust, typescript, python, go, auto"
                    ),
                    true,
                );
            }
        }
    } else {
        detect_languages(workspace_root, normalized_filter.as_deref())
    };

    if languages.is_empty() {
        return (
            "No supported language project detected in workspace (checked Cargo.toml, tsconfig.json, pyproject.toml, go.mod)."
                .to_string(),
            false,
        );
    }

    let mut sections = Vec::new();
    for lang in languages {
        let (tool_label, result) = match lang {
            DiagLanguage::Rust => ("cargo check", check_rust(workspace_root).await),
            DiagLanguage::TypeScript => (
                "tsc --noEmit",
                check_typescript(workspace_root, normalized_filter.as_deref()).await,
            ),
            DiagLanguage::Python => (
                "python checker",
                check_python(workspace_root, normalized_filter.as_deref()).await,
            ),
            DiagLanguage::Go => ("go vet", check_go(workspace_root).await),
        };

        match result {
            Ok(mut items) => {
                if let Some(ref prefix) = normalized_filter {
                    items.retain(|d| {
                        let df = d.file.trim_start_matches("./").replace('\\', "/");
                        df == *prefix
                            || df.starts_with(&format!("{prefix}/"))
                            || df.ends_with(prefix)
                    });
                }
                let total = items.len();
                let errors = items
                    .iter()
                    .filter(|d| d.severity.eq_ignore_ascii_case("error"))
                    .count();
                let warnings = items
                    .iter()
                    .filter(|d| d.severity.eq_ignore_ascii_case("warning"))
                    .count();

                if items.is_empty() {
                    sections.push(format!(
                        "## {} ({tool_label})\nClean — 0 errors, 0 warnings.",
                        lang.as_str()
                    ));
                } else {
                    let mut out = format!(
                        "## {} ({tool_label}) — {errors} error(s), {warnings} warning(s)\n",
                        lang.as_str()
                    );
                    for item in items.iter().take(MAX_DIAGNOSTICS) {
                        let sev = item.severity.to_ascii_uppercase();
                        let code = item
                            .code
                            .as_deref()
                            .map(|c| format!(" [{c}]"))
                            .unwrap_or_default();
                        out.push_str(&format!(
                            "- [{sev}] {}:{}:{}{code}: {}\n",
                            item.file, item.line, item.column, item.message
                        ));
                    }
                    if total > MAX_DIAGNOSTICS {
                        out.push_str(&format!(
                            "… and {} more diagnostic(s) truncated.\n",
                            total - MAX_DIAGNOSTICS
                        ));
                    }
                    sections.push(out.trim_end().to_string());
                }
            }
            Err(note) => {
                sections.push(format!(
                    "## {} ({tool_label})\nUnavailable: {note}",
                    lang.as_str()
                ));
            }
        }
    }

    (sections.join("\n\n"), false)
}

fn detect_languages(workspace_root: &Path, filter_path: Option<&str>) -> Vec<DiagLanguage> {
    if let Some(rel) = filter_path {
        let lower = rel.to_ascii_lowercase();
        if lower.ends_with(".rs") {
            return vec![DiagLanguage::Rust];
        }
        if lower.ends_with(".ts")
            || lower.ends_with(".tsx")
            || lower.ends_with(".js")
            || lower.ends_with(".jsx")
        {
            return vec![DiagLanguage::TypeScript];
        }
        if lower.ends_with(".py") {
            return vec![DiagLanguage::Python];
        }
        if lower.ends_with(".go") {
            return vec![DiagLanguage::Go];
        }
    }

    let mut out = Vec::new();
    if workspace_root.join("Cargo.toml").is_file() {
        out.push(DiagLanguage::Rust);
    }
    if find_tsconfig_dir(workspace_root, filter_path).is_some() {
        out.push(DiagLanguage::TypeScript);
    }
    if workspace_root.join("pyproject.toml").is_file()
        || workspace_root.join("pyrightconfig.json").is_file()
        || workspace_root.join("requirements.txt").is_file()
    {
        out.push(DiagLanguage::Python);
    }
    if workspace_root.join("go.mod").is_file() {
        out.push(DiagLanguage::Go);
    }
    out
}

fn scrubbed_command(program: &str, cwd: &Path) -> Command {
    let mut cmd = Command::new(program);
    cmd.current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    for secret in CONTROL_PLANE_SECRET_ENVS {
        cmd.env_remove(secret);
    }
    cmd.env_remove("BURL_WORKER_TOKEN");
    for (k, _) in std::env::vars_os() {
        if is_control_plane_secret_env(&k.to_string_lossy()) {
            cmd.env_remove(&k);
        }
    }
    cmd
}

async fn run_with_timeout(mut cmd: Command) -> std::result::Result<std::process::Output, String> {
    let child = cmd
        .spawn()
        .map_err(|e| format!("failed to launch analyzer: {e}"))?;
    match tokio::time::timeout(DIAGNOSTICS_TIMEOUT, child.wait_with_output()).await {
        Ok(Ok(out)) => Ok(out),
        Ok(Err(e)) => Err(format!("analyzer failed: {e}")),
        Err(_) => Err(format!(
            "analyzer timed out after {}s",
            DIAGNOSTICS_TIMEOUT.as_secs()
        )),
    }
}

async fn check_rust(workspace_root: &Path) -> std::result::Result<Vec<DiagnosticItem>, String> {
    let mut cmd = scrubbed_command("cargo", workspace_root);
    cmd.args(["check", "--message-format=json", "--all-targets"]);
    let output = run_with_timeout(cmd).await?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    Ok(parse_cargo_json_diagnostics(&stdout))
}

fn find_tsconfig_dir(workspace_root: &Path, filter_path: Option<&str>) -> Option<PathBuf> {
    if let Some(rel) = filter_path {
        let mut cur = workspace_root.join(rel);
        if cur.is_file() {
            cur.pop();
        }
        while cur.starts_with(workspace_root) {
            if cur.join("tsconfig.json").is_file() {
                return Some(cur);
            }
            if !cur.pop() {
                break;
            }
        }
    }
    if workspace_root.join("tsconfig.json").is_file() {
        return Some(workspace_root.to_path_buf());
    }
    for sub in ["web", "frontend", "client", "app", "packages/web"] {
        let candidate = workspace_root.join(sub);
        if candidate.join("tsconfig.json").is_file() {
            return Some(candidate);
        }
    }
    None
}

async fn check_typescript(
    workspace_root: &Path,
    filter_path: Option<&str>,
) -> std::result::Result<Vec<DiagnosticItem>, String> {
    let Some(ts_dir) = find_tsconfig_dir(workspace_root, filter_path) else {
        return Err("no tsconfig.json found".to_string());
    };
    let rel_prefix = ts_dir
        .strip_prefix(workspace_root)
        .ok()
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .filter(|s| !s.is_empty());

    // Never execute untrusted workspace-local binaries (node_modules/.bin/tsc);
    // always invoke trusted `tsc` from the host/container PATH.
    let mut cmd = scrubbed_command("tsc", &ts_dir);
    cmd.args(["--noEmit", "--pretty", "false"]);
    let output = run_with_timeout(cmd).await?;
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(parse_tsc_diagnostics(&combined, rel_prefix.as_deref()))
}

async fn check_python(
    workspace_root: &Path,
    filter_path: Option<&str>,
) -> std::result::Result<Vec<DiagnosticItem>, String> {
    // 1. Try pyright --outputjson
    let mut pyright = scrubbed_command("pyright", workspace_root);
    pyright.arg("--outputjson");
    if let Some(rel) = filter_path {
        pyright.arg("--").arg(rel);
    }
    if let Ok(output) = run_with_timeout(pyright).await {
        let stdout = String::from_utf8_lossy(&output.stdout);
        if let Some(items) = parse_pyright_json_diagnostics(&stdout, workspace_root) {
            return Ok(items);
        }
    }

    // 2. Fallback to ruff check --output-format=json
    let mut ruff = scrubbed_command("ruff", workspace_root);
    ruff.args(["check", "--output-format=json"]);
    if let Some(rel) = filter_path {
        ruff.arg("--").arg(rel);
    }
    if let Ok(output) = run_with_timeout(ruff).await {
        let stdout = String::from_utf8_lossy(&output.stdout);
        if let Some(items) = parse_ruff_json_diagnostics(&stdout, workspace_root) {
            return Ok(items);
        }
    }

    // 3. Fallback to python3 -m py_compile on a specific .py file
    if let Some(rel) = filter_path.filter(|p| p.ends_with(".py")) {
        let mut py = scrubbed_command("python3", workspace_root);
        py.args(["-m", "py_compile", "--", rel]);
        let output = run_with_timeout(py).await?;
        if output.status.success() {
            return Ok(Vec::new());
        }
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Ok(vec![DiagnosticItem {
            severity: "error".to_string(),
            file: rel.to_string(),
            line: 1,
            column: 1,
            code: Some("SyntaxError".to_string()),
            message: stderr,
        }]);
    }

    Err("neither pyright nor ruff is installed on PATH".to_string())
}

async fn check_go(workspace_root: &Path) -> std::result::Result<Vec<DiagnosticItem>, String> {
    let mut cmd = scrubbed_command("go", workspace_root);
    cmd.args(["vet", "./..."]);
    let output = run_with_timeout(cmd).await?;
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(parse_go_vet_diagnostics(&combined))
}

pub(crate) fn parse_cargo_json_diagnostics(stdout: &str) -> Vec<DiagnosticItem> {
    let mut out = Vec::new();
    for line in stdout.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with('{') {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        if val.get("reason").and_then(Value::as_str) != Some("compiler-message") {
            continue;
        }
        let Some(msg) = val.get("message") else {
            continue;
        };
        let level = msg.get("level").and_then(Value::as_str).unwrap_or("info");
        if level != "error" && level != "warning" {
            continue;
        }
        let text = msg
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if text.is_empty() {
            continue;
        }
        let code = msg
            .get("code")
            .and_then(|c| c.get("code"))
            .and_then(Value::as_str)
            .map(ToString::to_string);
        let primary_span = msg
            .get("spans")
            .and_then(Value::as_array)
            .and_then(|spans| {
                spans
                    .iter()
                    .find(|s| s.get("is_primary").and_then(Value::as_bool) == Some(true))
                    .or_else(|| spans.first())
            });
        let Some(span) = primary_span else {
            continue;
        };
        let file = span
            .get("file_name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let line_num = span.get("line_start").and_then(Value::as_u64).unwrap_or(1) as u32;
        let col_num = span
            .get("column_start")
            .and_then(Value::as_u64)
            .unwrap_or(1) as u32;
        out.push(DiagnosticItem {
            severity: level.to_string(),
            file,
            line: line_num,
            column: col_num,
            code,
            message: text,
        });
    }
    out
}

pub(crate) fn parse_tsc_diagnostics(output: &str, dir_prefix: Option<&str>) -> Vec<DiagnosticItem> {
    let mut out = Vec::new();
    for raw_line in output.lines() {
        let line = raw_line.trim();
        // Format: `src/App.tsx(42,15): error TS2322: Type 'string' is not assignable...`
        let Some((left, right)) = line.split_once("): ") else {
            continue;
        };
        let Some((file_part, coords)) = left.rsplit_once('(') else {
            continue;
        };
        let Some((ln_s, col_s)) = coords.split_once(',') else {
            continue;
        };
        let (Ok(ln), Ok(col)) = (ln_s.trim().parse::<u32>(), col_s.trim().parse::<u32>()) else {
            continue;
        };
        let (severity, rest) = if let Some(r) = right.strip_prefix("error ") {
            ("error", r)
        } else if let Some(r) = right.strip_prefix("warning ") {
            ("warning", r)
        } else {
            continue;
        };
        let (code, msg) = match rest.split_once(": ") {
            Some((c, m)) => (Some(c.trim().to_string()), m.trim().to_string()),
            None => (None, rest.trim().to_string()),
        };
        let clean_file = file_part.trim().replace('\\', "/");
        let file = match dir_prefix {
            Some(pfx) if !clean_file.starts_with(pfx) => format!("{pfx}/{clean_file}"),
            _ => clean_file,
        };
        out.push(DiagnosticItem {
            severity: severity.to_string(),
            file,
            line: ln,
            column: col,
            code,
            message: msg,
        });
    }
    out
}

fn parse_pyright_json_diagnostics(
    stdout: &str,
    workspace_root: &Path,
) -> Option<Vec<DiagnosticItem>> {
    let val: Value = serde_json::from_str(stdout.trim()).ok()?;
    let arr = val.get("generalDiagnostics")?.as_array()?;
    let mut out = Vec::new();
    for item in arr {
        let severity = item
            .get("severity")
            .and_then(Value::as_str)
            .unwrap_or("error")
            .to_string();
        let raw_file = item.get("file").and_then(Value::as_str).unwrap_or("");
        let file = Path::new(raw_file)
            .strip_prefix(workspace_root)
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_else(|_| raw_file.to_string());
        let start = item.get("range").and_then(|r| r.get("start"));
        let line = start
            .and_then(|s| s.get("line"))
            .and_then(Value::as_u64)
            .map(|n| (n + 1) as u32)
            .unwrap_or(1);
        let column = start
            .and_then(|s| s.get("character"))
            .and_then(Value::as_u64)
            .map(|n| (n + 1) as u32)
            .unwrap_or(1);
        let code = item
            .get("rule")
            .and_then(Value::as_str)
            .map(ToString::to_string);
        let message = item
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if !message.is_empty() {
            out.push(DiagnosticItem {
                severity,
                file,
                line,
                column,
                code,
                message,
            });
        }
    }
    Some(out)
}

fn parse_ruff_json_diagnostics(stdout: &str, workspace_root: &Path) -> Option<Vec<DiagnosticItem>> {
    let arr: Vec<Value> = serde_json::from_str(stdout.trim()).ok()?;
    let mut out = Vec::new();
    for item in arr {
        let raw_file = item.get("filename").and_then(Value::as_str).unwrap_or("");
        let file = Path::new(raw_file)
            .strip_prefix(workspace_root)
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_else(|_| raw_file.to_string());
        let loc = item.get("location");
        let line = loc
            .and_then(|l| l.get("row"))
            .and_then(Value::as_u64)
            .unwrap_or(1) as u32;
        let column = loc
            .and_then(|l| l.get("column"))
            .and_then(Value::as_u64)
            .unwrap_or(1) as u32;
        let code = item
            .get("code")
            .and_then(Value::as_str)
            .map(ToString::to_string);
        let message = item
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if !message.is_empty() {
            out.push(DiagnosticItem {
                severity: "warning".to_string(),
                file,
                line,
                column,
                code,
                message,
            });
        }
    }
    Some(out)
}

pub(crate) fn parse_go_vet_diagnostics(output: &str) -> Vec<DiagnosticItem> {
    let mut out = Vec::new();
    for raw_line in output.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        // Format: `./main.go:12:5: fmt.Printf format %d has arg s of wrong type string`
        let parts: Vec<&str> = line.splitn(4, ':').collect();
        if parts.len() == 4 {
            if let (Ok(ln), Ok(col)) = (
                parts[1].trim().parse::<u32>(),
                parts[2].trim().parse::<u32>(),
            ) {
                out.push(DiagnosticItem {
                    severity: "error".to_string(),
                    file: parts[0].trim_start_matches("./").to_string(),
                    line: ln,
                    column: col,
                    code: None,
                    message: parts[3].trim().to_string(),
                });
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_cargo_json_tsc_and_go_vet_diagnostics() {
        let cargo_sample = r#"{"reason":"compiler-message","message":{"message":"mismatched types","code":{"code":"E0308"},"level":"error","spans":[{"file_name":"src/lib.rs","line_start":14,"column_start":9,"is_primary":true}]}}
{"reason":"build-finished","success":false}"#;
        let rust_diags = parse_cargo_json_diagnostics(cargo_sample);
        assert_eq!(rust_diags.len(), 1);
        assert_eq!(rust_diags[0].file, "src/lib.rs");
        assert_eq!(rust_diags[0].line, 14);
        assert_eq!(rust_diags[0].code.as_deref(), Some("E0308"));

        let tsc_sample =
            "src/App.tsx(88,12): error TS2322: Type 'number' is not assignable to type 'string'.\n";
        let ts_diags = parse_tsc_diagnostics(tsc_sample, Some("web"));
        assert_eq!(ts_diags.len(), 1);
        assert_eq!(ts_diags[0].file, "web/src/App.tsx");
        assert_eq!(ts_diags[0].line, 88);
        assert_eq!(ts_diags[0].column, 12);
        assert_eq!(ts_diags[0].code.as_deref(), Some("TS2322"));

        let go_sample = "# example.com/app\n./cmd/main.go:22:3: unreachable code\n";
        let go_diags = parse_go_vet_diagnostics(go_sample);
        assert_eq!(go_diags.len(), 1);
        assert_eq!(go_diags[0].file, "cmd/main.go");
        assert_eq!(go_diags[0].line, 22);
        assert_eq!(go_diags[0].message, "unreachable code");
    }
}
