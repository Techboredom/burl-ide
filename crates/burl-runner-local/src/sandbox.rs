use burl_core::{BurlError, LaunchSpec, Result, WorkspaceHandle};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::{Command as StdCommand, Stdio};
use tracing::{info, warn};

/// Controls optional Linux unprivileged namespace sandboxing for `LocalWorktreeRunner`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LocalSandboxMode {
    /// Automatically enable Bubblewrap (`bwrap`) when installed and supported by the kernel;
    /// otherwise fall back cleanly to plain host execution.
    Auto,
    /// Require Bubblewrap (`bwrap`) user+mount+PID+IPC namespace isolation; fail fast if unavailable.
    Bwrap,
    /// Disable namespace sandboxing (plain host child processes in isolated git worktrees).
    #[default]
    None,
}

impl LocalSandboxMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Bwrap => "bwrap",
            Self::None => "none",
        }
    }
}

/// Optional cgroup v2 resource limits applied to local `bwrap` sandboxes via `systemd-run --user --scope`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LocalSandboxLimits {
    /// Memory limit (e.g. `"4G"`, `"2048M"`), passed to systemd `MemoryMax=`.
    pub memory: Option<String>,
    /// CPU limit in logical cores (e.g. `2.0` -> `CPUQuota=200%`).
    pub cpus: Option<f64>,
    /// Maximum PIDs/tasks (e.g. `512`), passed to systemd `TasksMax=`.
    pub pids: Option<u32>,
}

impl LocalSandboxLimits {
    pub fn is_empty(&self) -> bool {
        self.memory.is_none() && self.cpus.is_none() && self.pids.is_none()
    }

    pub fn validate(&self) -> Result<()> {
        if let Some(ref mem) = self.memory {
            normalize_systemd_memory_limit(mem)?;
        }
        if let Some(cpus) = self.cpus {
            if !cpus.is_finite() || cpus <= 0.0 || cpus > 1024.0 {
                return Err(BurlError::InvalidRequest(format!(
                    "invalid --local-sandbox-cpus '{cpus}': must be > 0 and <= 1024"
                )));
            }
        }
        if let Some(pids) = self.pids {
            if pids == 0 {
                return Err(BurlError::InvalidRequest(
                    "invalid --local-sandbox-pids '0': must be > 0".to_string(),
                ));
            }
        }
        Ok(())
    }
}

pub fn normalize_systemd_memory_limit(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 24 || trimmed.starts_with('-') {
        return Err(BurlError::InvalidRequest(format!(
            "invalid --local-sandbox-memory '{raw}'"
        )));
    }
    let upper = trimmed.to_ascii_uppercase();
    let (digits, suffix) = if let Some(d) = upper.strip_suffix(['K', 'M', 'G', 'T']) {
        (d, &upper[d.len()..])
    } else {
        (upper.as_str(), "")
    };
    if digits.is_empty() || !digits.chars().all(|c| c.is_ascii_digit()) {
        return Err(BurlError::InvalidRequest(format!(
            "invalid --local-sandbox-memory '{raw}' (examples: 4G, 2048M, 512M)"
        )));
    }
    let val: u64 = digits.parse().map_err(|_| {
        BurlError::InvalidRequest(format!("invalid --local-sandbox-memory '{raw}'"))
    })?;
    if val == 0 {
        return Err(BurlError::InvalidRequest(
            "--local-sandbox-memory must be greater than 0".to_string(),
        ));
    }
    Ok(format!("{val}{suffix}"))
}

#[derive(Debug, Clone, Default)]
pub struct LocalSandboxConfig {
    pub mode: LocalSandboxMode,
    /// Additional host directories/files exposed read-only inside each sandbox (e.g. `/opt/cuda`).
    pub extra_ro_binds: Vec<PathBuf>,
    /// Expose GPU device nodes (`/dev/dri`, `/dev/kfd`, `/dev/nvidia*`) inside the sandbox.
    pub allow_gpu: bool,
    /// When `true`, use a fresh ephemeral per-job home instead of the user's persistent virtual home drive.
    pub ephemeral_home: bool,
    /// Optional cgroup v2 resource limits applied via `systemd-run --user --scope`.
    pub limits: LocalSandboxLimits,
}

#[derive(Debug, Clone)]
pub enum ResolvedLocalSandbox {
    None,
    Bwrap {
        binary: String,
        extra_ro_binds: Vec<PathBuf>,
        allow_gpu: bool,
        ephemeral_home: bool,
        limits: LocalSandboxLimits,
        systemd_run_bin: Option<String>,
    },
}

impl ResolvedLocalSandbox {
    pub fn is_active(&self) -> bool {
        !matches!(self, Self::None)
    }

    pub fn ephemeral_home(&self) -> bool {
        match self {
            Self::None => false,
            Self::Bwrap { ephemeral_home, .. } => *ephemeral_home,
        }
    }

    pub fn kind_name(&self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Bwrap { .. } => "bwrap",
        }
    }

    /// Resolves and self-tests the requested sandbox mode.
    pub fn resolve(cfg: &LocalSandboxConfig) -> Result<Self> {
        cfg.limits.validate()?;
        match cfg.mode {
            LocalSandboxMode::None => Ok(Self::None),
            LocalSandboxMode::Auto | LocalSandboxMode::Bwrap => {
                #[cfg(not(target_os = "linux"))]
                {
                    if cfg.mode == LocalSandboxMode::Bwrap {
                        return Err(BurlError::Runner(
                            "bwrap local namespace sandbox is only supported on Linux".to_string(),
                        ));
                    }
                    return Ok(Self::None);
                }

                #[cfg(target_os = "linux")]
                {
                    let bin = detect_bwrap_binary();
                    let Some(binary) = bin else {
                        if cfg.mode == LocalSandboxMode::Bwrap {
                            return Err(BurlError::Runner(
                                "local sandbox 'bwrap' requested but `bwrap` (bubblewrap) was not found on PATH"
                                    .to_string(),
                            ));
                        }
                        info!("bubblewrap (`bwrap`) not found; local runner running without namespace sandbox");
                        return Ok(Self::None);
                    };

                    match probe_bwrap(&binary) {
                        Ok(()) => {
                            let systemd_run_bin = if !cfg.limits.is_empty() {
                                match detect_and_probe_systemd_run() {
                                    Ok(sr) => {
                                        info!(
                                            systemd_run = %sr,
                                            memory = ?cfg.limits.memory,
                                            cpus = ?cfg.limits.cpus,
                                            pids = ?cfg.limits.pids,
                                            "local bwrap cgroup v2 resource limits enabled via systemd-run --user --scope"
                                        );
                                        Some(sr)
                                    }
                                    Err(reason) => {
                                        warn!(
                                            reason = %reason,
                                            "local sandbox cgroup limits requested but `systemd-run --user --scope` is unavailable; running bwrap without cgroup limits"
                                        );
                                        None
                                    }
                                }
                            } else {
                                None
                            };
                            info!(
                                binary = %binary,
                                gpu = cfg.allow_gpu,
                                extra_ro_binds = cfg.extra_ro_binds.len(),
                                cgroup_limits = systemd_run_bin.is_some(),
                                "local Linux user+mount+PID namespace sandbox enabled (bwrap)"
                            );
                            Ok(Self::Bwrap {
                                binary,
                                extra_ro_binds: cfg.extra_ro_binds.clone(),
                                allow_gpu: cfg.allow_gpu,
                                ephemeral_home: cfg.ephemeral_home,
                                limits: cfg.limits.clone(),
                                systemd_run_bin,
                            })
                        }
                        Err(reason) => {
                            if cfg.mode == LocalSandboxMode::Bwrap {
                                return Err(BurlError::Runner(format!(
                                    "local sandbox 'bwrap' self-test failed (check kernel unprivileged userns / AppArmor): {reason}"
                                )));
                            }
                            warn!(
                                binary = %binary,
                                reason = %reason,
                                "bwrap self-test failed in auto mode; falling back to unsandboxed local execution"
                            );
                            Ok(Self::None)
                        }
                    }
                }
            }
        }
    }

    /// Builds a `bwrap` command wrapping `launch` inside an unprivileged user+mount+PID+IPC namespace.
    /// Returns `None` when sandboxing is inactive.
    pub fn wrap_launch(
        &self,
        handle: &WorkspaceHandle,
        launch: &LaunchSpec,
        sandbox_home: &Path,
        interactive_pty: bool,
    ) -> Option<(String, Vec<String>)> {
        let Self::Bwrap {
            binary,
            extra_ro_binds,
            allow_gpu,
            limits,
            systemd_run_bin,
            ..
        } = self
        else {
            return None;
        };

        let args = build_bwrap_args(
            handle,
            launch,
            sandbox_home,
            extra_ro_binds,
            *allow_gpu,
            interactive_pty,
        );
        Some(maybe_wrap_systemd_run(
            systemd_run_bin.as_deref(),
            limits,
            binary,
            args,
        ))
    }

    /// Wraps an arbitrary workspace-scoped command (such as an LSP server or ACP agent)
    /// inside `bwrap` with read-write access ONLY to `workspace_dir` and `sandbox_home`.
    pub fn wrap_workspace_command(
        &self,
        workspace_dir: &Path,
        sandbox_home: &Path,
        launch: &LaunchSpec,
        interactive_pty: bool,
    ) -> Option<(String, Vec<String>)> {
        let Self::Bwrap {
            binary,
            extra_ro_binds,
            allow_gpu,
            limits,
            systemd_run_bin,
            ..
        } = self
        else {
            return None;
        };
        let handle = WorkspaceHandle {
            job_id: uuid::Uuid::nil(),
            path: workspace_dir.to_path_buf(),
            repo_root: None,
            base_branch: None,
            branch: None,
            is_worktree: false,
            note: None,
        };
        let args = build_bwrap_args(
            &handle,
            launch,
            sandbox_home,
            extra_ro_binds,
            *allow_gpu,
            interactive_pty,
        );
        Some(maybe_wrap_systemd_run(
            systemd_run_bin.as_deref(),
            limits,
            binary,
            args,
        ))
    }

    /// Wraps a home-only command (such as an interactive CLI provider login PTY) inside `bwrap`
    /// with read-write access ONLY to `sandbox_home` mounted at `/home/burl` (and no workspace).
    pub fn wrap_home_only_command(
        &self,
        sandbox_home: &Path,
        program: &str,
        program_args: &[String],
        interactive_pty: bool,
    ) -> Option<(String, Vec<String>)> {
        let Self::Bwrap {
            binary,
            extra_ro_binds,
            ..
        } = self
        else {
            return None;
        };
        let args = build_bwrap_home_only_args(
            sandbox_home,
            program,
            program_args,
            extra_ro_binds,
            interactive_pty,
        );
        Some((binary.clone(), args))
    }
}

/// Wraps `(bwrap_bin, bwrap_args)` in `systemd-run --user --scope` when cgroup v2 limits are active.
pub fn build_systemd_run_args(
    limits: &LocalSandboxLimits,
    bwrap_bin: &str,
    bwrap_args: Vec<String>,
) -> Vec<String> {
    let mut args = vec![
        "--user".to_string(),
        "--scope".to_string(),
        "--quiet".to_string(),
        "--collect".to_string(),
    ];
    if let Some(ref mem) = limits.memory {
        if let Ok(norm) = normalize_systemd_memory_limit(mem) {
            args.push("-p".to_string());
            args.push(format!("MemoryMax={norm}"));
        }
    }
    if let Some(cpus) = limits.cpus {
        if cpus.is_finite() && cpus > 0.0 {
            let pct = (cpus * 100.0).round().max(1.0) as u64;
            args.push("-p".to_string());
            args.push(format!("CPUQuota={pct}%"));
        }
    }
    if let Some(pids) = limits.pids.filter(|&p| p > 0) {
        args.push("-p".to_string());
        args.push(format!("TasksMax={pids}"));
    }
    args.push("--".to_string());
    args.push(bwrap_bin.to_string());
    args.extend(bwrap_args);
    args
}

fn maybe_wrap_systemd_run(
    systemd_run_bin: Option<&str>,
    limits: &LocalSandboxLimits,
    bwrap_bin: &str,
    bwrap_args: Vec<String>,
) -> (String, Vec<String>) {
    if let Some(sr) = systemd_run_bin {
        if !limits.is_empty() {
            return (
                sr.to_string(),
                build_systemd_run_args(limits, bwrap_bin, bwrap_args),
            );
        }
    }
    (bwrap_bin.to_string(), bwrap_args)
}

#[cfg(target_os = "linux")]
fn detect_and_probe_systemd_run() -> std::result::Result<String, String> {
    let bin = if path_executable_exists("systemd-run") {
        "systemd-run".to_string()
    } else {
        return Err("`systemd-run` not found on PATH".to_string());
    };
    let out = StdCommand::new(&bin)
        .args(["--user", "--scope", "--quiet", "--collect", "--", "/bin/true"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("failed spawning {bin}: {e}"))?;
    if out.status.success() {
        Ok(bin)
    } else {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        Err(if stderr.is_empty() {
            format!("exited with status {}", out.status)
        } else {
            stderr
        })
    }
}

#[cfg(target_os = "linux")]
fn detect_bwrap_binary() -> Option<String> {
    if let Ok(explicit) = std::env::var("BURL_BWRAP_BIN") {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() && path_executable_exists(trimmed) {
            return Some(trimmed.to_string());
        }
    }
    if path_executable_exists("bwrap") {
        return Some("bwrap".to_string());
    }
    None
}

#[cfg(target_os = "linux")]
fn path_executable_exists(bin: &str) -> bool {
    let p = Path::new(bin);
    if p.components().count() > 1 {
        return p.is_file();
    }
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path_var).any(|dir| dir.join(bin).is_file())
}

#[cfg(target_os = "linux")]
fn probe_bwrap(binary: &str) -> std::result::Result<(), String> {
    let out = StdCommand::new(binary)
        .args([
            "--unshare-user",
            "--unshare-pid",
            "--unshare-ipc",
            "--die-with-parent",
            "--ro-bind",
            "/",
            "/",
            "--dev",
            "/dev",
            "--proc",
            "/proc",
            "--",
            "/bin/true",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("failed spawning {binary}: {e}"))?;

    if out.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        Err(if stderr.is_empty() {
            format!("exited with status {}", out.status)
        } else {
            stderr
        })
    }
}

/// Constructs Bubblewrap (`bwrap`) CLI arguments isolating a job into its own user, mount, PID,
/// IPC, and UTS namespaces while exposing read-only host toolchains and read-write access ONLY
/// to the job's workspace (plus its parent `.git` metadata when running in a git worktree).
pub fn build_bwrap_args(
    handle: &WorkspaceHandle,
    launch: &LaunchSpec,
    sandbox_home: &Path,
    extra_ro_binds: &[PathBuf],
    allow_gpu: bool,
    interactive_pty: bool,
) -> Vec<String> {
    let mut args: Vec<String> = vec![
        "--unshare-user".into(),
        "--unshare-pid".into(),
        "--unshare-ipc".into(),
        "--unshare-uts".into(),
        "--die-with-parent".into(),
    ];
    if !interactive_pty {
        args.push("--new-session".into());
    }

    let mut bound_ro: HashSet<PathBuf> = HashSet::new();
    let mut bound_rw: HashSet<PathBuf> = HashSet::new();

    // 1. Read-only host OS/toolchain roots (preserving merged-/usr symlinks like /bin -> usr/bin)
    for root in [
        "/usr",
        "/bin",
        "/sbin",
        "/lib",
        "/lib64",
        "/lib32",
        "/etc",
        "/opt",
        "/nix",
        "/snap",
    ] {
        let p = Path::new(root);
        if let Ok(meta) = std::fs::symlink_metadata(p) {
            if meta.file_type().is_symlink() {
                if let Ok(target) = std::fs::read_link(p) {
                    args.push("--symlink".into());
                    args.push(target.display().to_string());
                    args.push(root.into());
                }
            } else if meta.is_dir() {
                push_ro_bind(&mut args, &mut bound_ro, p);
            }
        }
    }

    // 2. Minimal /dev, private /proc, private /tmp and /run
    args.extend([
        "--dev".into(),
        "/dev".into(),
        "--proc".into(),
        "/proc".into(),
        "--tmpfs".into(),
        "/tmp".into(),
        "--tmpfs".into(),
        "/run".into(),
    ]);

    // Preserve systemd-resolved stub resolver if /etc/resolv.conf points into /run/systemd/resolve
    let resolve_dir = Path::new("/run/systemd/resolve");
    if resolve_dir.is_dir() {
        push_ro_bind(&mut args, &mut bound_ro, resolve_dir);
    }

    // Optional GPU device passthrough for ML/CUDA/ROCm workloads
    if allow_gpu {
        for dev in ["/dev/dri", "/dev/kfd"] {
            if Path::new(dev).exists() {
                args.extend(["--dev-bind".into(), dev.into(), dev.into()]);
            }
        }
        if let Ok(rd) = std::fs::read_dir("/dev") {
            let mut nvidia_devs: Vec<PathBuf> = rd
                .flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.starts_with("nvidia"))
                })
                .collect();
            nvidia_devs.sort();
            for dev in nvidia_devs {
                let s = dev.display().to_string();
                args.extend(["--dev-bind".into(), s.clone(), s]);
            }
        }
    }

    // 3. Read-only bind of the running `burl` binary if outside /usr (for `burl worker` / `burl container-run`)
    if let Ok(exe) = std::env::current_exe() {
        if !exe.starts_with("/usr") && !exe.starts_with("/bin") && exe.exists() {
            push_ro_bind(&mut args, &mut bound_ro, &exe);
        }
    }

    // 4. Read-only bind of known user toolchain directories (never ~/.ssh, burl.db, or .burl-master.key)
    if let Some(host_home) = std::env::var_os("HOME").map(PathBuf::from) {
        for sub in [
            ".cargo",
            ".rustup",
            ".local",
            ".nvm",
            ".pyenv",
            ".asdf",
            ".volta",
            ".bun",
            ".npm-global",
            ".go",
        ] {
            let dir = host_home.join(sub);
            if dir.is_dir() {
                push_ro_bind(&mut args, &mut bound_ro, &dir);
            }
        }
    }

    // 5. Operator-configured extra read-only binds
    for p in extra_ro_binds {
        if p.exists() {
            push_ro_bind(&mut args, &mut bound_ro, p);
        }
    }

    // 6. Per-user persistent virtual HOME (or ephemeral per-job HOME) at /home/burl
    //    with a compatibility symlink at /burl-home.
    args.extend([
        "--bind".into(),
        sandbox_home.display().to_string(),
        "/home/burl".into(),
        "--symlink".into(),
        "/home/burl".into(),
        "/burl-home".into(),
    ]);
    if !launch.env.contains_key("HOME") {
        args.extend(["--setenv".into(), "HOME".into(), "/home/burl".into()]);
    }
    for (k, v) in [
        ("XDG_CONFIG_HOME", "/home/burl/.config"),
        ("XDG_DATA_HOME", "/home/burl/.local/share"),
        ("XDG_STATE_HOME", "/home/burl/.local/state"),
        ("XDG_CACHE_HOME", "/home/burl/.cache"),
    ] {
        if !launch.env.contains_key(k) {
            args.extend(["--setenv".into(), k.into(), v.into()]);
        }
    }

    // 7. Job workspace (read-write) + parent .git directory ONLY when using a git worktree
    //    (standalone clones have is_worktree=false and never mount parent repo .git).
    push_rw_bind(&mut args, &mut bound_rw, &handle.path);
    if handle.is_worktree {
        if let Some(repo_root) = &handle.repo_root {
            let dot_git = repo_root.join(".git");
            if dot_git.exists() {
                push_rw_bind(&mut args, &mut bound_rw, &dot_git);
            }
        }
        // Also follow `.git` file `gitdir:` pointer in case repo_root wasn't populated
        if let Some(git_common) = detect_worktree_git_root(&handle.path) {
            push_rw_bind(&mut args, &mut bound_rw, &git_common);
        }
    }

    // 8. Explicit per-job env paths (provider auth HOME/XDG, ephemeral GIT_ASKPASS, pipeline artifacts)
    for key in [
        "HOME",
        "BURL_AUTH_DIR",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "XDG_STATE_HOME",
        "XDG_CACHE_HOME",
        "CLAUDE_CONFIG_DIR",
        "CODEX_HOME",
        "GEMINI_CLI_HOME",
        "PI_CODING_AGENT_DIR",
        "BURL_ARTIFACT_DIR",
        "BURL_INPUT_ARTIFACTS_DIR",
    ] {
        if let Some(val) = launch.env.get(key) {
            let p = Path::new(val);
            if p.is_absolute()
                && !p.starts_with("/home/burl")
                && !p.starts_with("/burl-home")
                && p.exists()
            {
                push_rw_bind(&mut args, &mut bound_rw, p);
            }
        }
    }
    for file_key in ["GIT_ASKPASS", "BURL_STEP_OUTPUT_FILE"] {
        if let Some(val) = launch.env.get(file_key) {
            let p = Path::new(val);
            if p.is_absolute() {
                if let Some(parent) = p.parent() {
                    if parent.is_dir() && parent != Path::new("/tmp") {
                        push_rw_bind(&mut args, &mut bound_rw, parent);
                    } else if p.exists() {
                        push_rw_bind(&mut args, &mut bound_rw, p);
                    }
                }
            }
        }
    }

    // 8b. Expose custom CA cert files read-only if outside /etc and /usr
    for ca_key in ["BURL_CA_CERT", "SSL_CERT_FILE"] {
        if let Some(val) = launch.env.get(ca_key) {
            let p = Path::new(val);
            if p.is_absolute() && p.exists() && !p.starts_with("/etc") && !p.starts_with("/usr") {
                push_ro_bind(&mut args, &mut bound_ro, p);
            }
        }
    }

    // 9. Working directory & wrapped command
    let chdir = if launch.cwd.as_os_str().is_empty() {
        &handle.path
    } else {
        &launch.cwd
    };
    args.extend(["--chdir".into(), chdir.display().to_string()]);
    args.push("--".into());
    args.push(launch.program.clone());
    args.extend(launch.args.iter().cloned());
    args
}

/// Constructs Bubblewrap (`bwrap`) CLI arguments isolating an interactive CLI login process
/// so it can ONLY access its scoped virtual home drive (`sandbox_home`, mounted at `/home/burl`)
/// and read-only OS/toolchain binaries — with no access to workspaces, projects, or control-plane state.
pub fn build_bwrap_home_only_args(
    sandbox_home: &Path,
    program: &str,
    program_args: &[String],
    extra_ro_binds: &[PathBuf],
    interactive_pty: bool,
) -> Vec<String> {
    let mut args: Vec<String> = vec![
        "--unshare-user".into(),
        "--unshare-pid".into(),
        "--unshare-ipc".into(),
        "--unshare-uts".into(),
        "--die-with-parent".into(),
    ];
    if !interactive_pty {
        args.push("--new-session".into());
    }

    let mut bound_ro: HashSet<PathBuf> = HashSet::new();

    for root in [
        "/usr", "/bin", "/sbin", "/lib", "/lib64", "/lib32", "/etc", "/opt", "/nix", "/snap",
    ] {
        let p = Path::new(root);
        if let Ok(meta) = std::fs::symlink_metadata(p) {
            if meta.file_type().is_symlink() {
                if let Ok(target) = std::fs::read_link(p) {
                    args.push("--symlink".into());
                    args.push(target.display().to_string());
                    args.push(root.into());
                }
            } else if meta.is_dir() {
                push_ro_bind(&mut args, &mut bound_ro, p);
            }
        }
    }

    args.extend([
        "--dev".into(),
        "/dev".into(),
        "--proc".into(),
        "/proc".into(),
        "--tmpfs".into(),
        "/tmp".into(),
        "--tmpfs".into(),
        "/run".into(),
    ]);

    let resolve_dir = Path::new("/run/systemd/resolve");
    if resolve_dir.is_dir() {
        push_ro_bind(&mut args, &mut bound_ro, resolve_dir);
    }

    if let Some(host_home) = std::env::var_os("HOME").map(PathBuf::from) {
        for sub in [
            ".cargo",
            ".rustup",
            ".local",
            ".nvm",
            ".pyenv",
            ".asdf",
            ".volta",
            ".bun",
            ".npm-global",
            ".go",
        ] {
            let dir = host_home.join(sub);
            if dir.is_dir() {
                push_ro_bind(&mut args, &mut bound_ro, &dir);
            }
        }
    }

    for p in extra_ro_binds {
        if p.exists() {
            push_ro_bind(&mut args, &mut bound_ro, p);
        }
    }

    args.extend([
        "--bind".into(),
        sandbox_home.display().to_string(),
        "/home/burl".into(),
        "--symlink".into(),
        "/home/burl".into(),
        "/burl-home".into(),
        "--setenv".into(),
        "HOME".into(),
        "/home/burl".into(),
        "--chdir".into(),
        "/home/burl".into(),
        "--".into(),
        program.to_string(),
    ]);
    args.extend(program_args.iter().cloned());
    args
}

fn push_ro_bind(args: &mut Vec<String>, seen: &mut HashSet<PathBuf>, path: &Path) {
    if seen.insert(path.to_path_buf()) {
        let s = path.display().to_string();
        args.extend(["--ro-bind".into(), s.clone(), s]);
    }
}

fn push_rw_bind(args: &mut Vec<String>, seen: &mut HashSet<PathBuf>, path: &Path) {
    if seen.insert(path.to_path_buf()) {
        let s = path.display().to_string();
        args.extend(["--bind".into(), s.clone(), s]);
    }
}

fn detect_worktree_git_root(worktree_path: &Path) -> Option<PathBuf> {
    let dot_git = worktree_path.join(".git");
    if !dot_git.is_file() {
        return None;
    }
    let content = std::fs::read_to_string(&dot_git).ok()?;
    let gitdir_raw = content.trim().strip_prefix("gitdir:")?.trim();
    let gitdir = if Path::new(gitdir_raw).is_absolute() {
        PathBuf::from(gitdir_raw)
    } else {
        worktree_path.join(gitdir_raw)
    };
    // `<repo>/.git/worktrees/<name>` -> `<repo>/.git`
    let parent = gitdir.parent()?;
    if parent.file_name().and_then(|n| n.to_str()) == Some("worktrees") {
        let git_root = parent.parent()?;
        if git_root.is_dir() {
            return Some(git_root.to_path_buf());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use uuid::Uuid;

    #[test]
    fn builds_bwrap_args_isolating_workspace_and_private_home() {
        let tmp = std::env::temp_dir().join(format!("burl-bwrap-test-{}", Uuid::new_v4()));
        let repo = tmp.join("repo");
        let repo_git = repo.join(".git");
        let ws = tmp.join("worktrees").join("job-1");
        let home = tmp.join("sandbox-home");
        std::fs::create_dir_all(&repo_git).unwrap();
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&home).unwrap();

        let handle = WorkspaceHandle {
            job_id: Uuid::new_v4(),
            path: ws.clone(),
            repo_root: Some(repo.clone()),
            base_branch: Some("main".into()),
            branch: Some("burl/test".into()),
            is_worktree: true,
            note: None,
        };
        let launch = LaunchSpec {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), "echo hello".into()],
            env: HashMap::new(),
            cwd: ws.clone(),
        };

        let args = build_bwrap_args(&handle, &launch, &home, &[], false, false);
        assert!(args.contains(&"--unshare-user".to_string()));
        assert!(args.contains(&"--unshare-pid".to_string()));
        assert!(args.contains(&"--unshare-ipc".to_string()));
        assert!(args.contains(&"--new-session".to_string()));
        assert!(args.contains(&"--tmpfs".to_string()));
        assert!(args.contains(&"/home/burl".to_string()));
        assert!(args.contains(&"/burl-home".to_string()));
        assert!(args.contains(&ws.display().to_string()));
        assert!(args.contains(&repo_git.display().to_string()));
        // Never bind-mount the parent temp dir containing sibling jobs!
        assert!(!args.contains(&tmp.display().to_string()));
        assert_eq!(args.last().map(String::as_str), Some("echo hello"));

        // Standalone clone (is_worktree=false) must NEVER bind-mount parent repo .git!
        let mut standalone = handle.clone();
        standalone.is_worktree = false;
        let standalone_args = build_bwrap_args(&standalone, &launch, &home, &[], false, false);
        assert!(!standalone_args.contains(&repo_git.display().to_string()));
        assert!(standalone_args.contains(&ws.display().to_string()));

        // Interactive PTY mode omits --new-session so shell job control works
        let pty_args = build_bwrap_args(&handle, &launch, &home, &[], false, true);
        assert!(!pty_args.contains(&"--new-session".to_string()));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn validates_and_builds_systemd_run_cgroup_limit_args() {
        assert_eq!(normalize_systemd_memory_limit("4g").unwrap(), "4G");
        assert_eq!(normalize_systemd_memory_limit(" 2048M ").unwrap(), "2048M");
        assert_eq!(normalize_systemd_memory_limit("1048576").unwrap(), "1048576");
        assert!(normalize_systemd_memory_limit("0G").is_err());
        assert!(normalize_systemd_memory_limit("-1G").is_err());
        assert!(normalize_systemd_memory_limit("4GB").is_err());

        let limits = LocalSandboxLimits {
            memory: Some("4g".to_string()),
            cpus: Some(2.5),
            pids: Some(512),
        };
        limits.validate().unwrap();

        let bad_cpus = LocalSandboxLimits {
            cpus: Some(0.0),
            ..Default::default()
        };
        assert!(bad_cpus.validate().is_err());

        let bad_pids = LocalSandboxLimits {
            pids: Some(0),
            ..Default::default()
        };
        assert!(bad_pids.validate().is_err());

        let args = build_systemd_run_args(
            &limits,
            "/usr/bin/bwrap",
            vec!["--unshare-user".into(), "--".into(), "/bin/sh".into()],
        );
        assert_eq!(
            args,
            vec![
                "--user",
                "--scope",
                "--quiet",
                "--collect",
                "-p",
                "MemoryMax=4G",
                "-p",
                "CPUQuota=250%",
                "-p",
                "TasksMax=512",
                "--",
                "/usr/bin/bwrap",
                "--unshare-user",
                "--",
                "/bin/sh",
            ]
        );
    }
}
