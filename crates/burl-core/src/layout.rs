use crate::{BurlError, Result};
use std::path::{Path, PathBuf};
use uuid::Uuid;

/// Ownership classification for a canonicalized filesystem path relative to Burl's managed roots.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ManagedPathOwner {
    /// Control-plane internal state (`system/`, SQLite DB, master encryption key, plugins).
    /// Must NEVER be exposed to any user workspace, agent sandbox, container, or LSP.
    System,
    /// Owned strictly by a specific Burl user (`<root>/users/<user-uuid>/...`).
    User(Uuid),
    /// Team-shared managed storage (`<root>/shared/...`).
    Shared,
    /// Path outside Burl's managed storage roots (e.g. an operator-configured `--allowed-repo-roots`).
    External,
}

/// Summary of per-user on-disk data removed during user offboarding purge.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct UserPurgeReport {
    pub removed_home: bool,
    pub removed_projects: bool,
    pub removed_repos: bool,
    pub removed_worktrees: bool,
    pub removed_legacy_auth: bool,
}

/// Summary of legacy on-disk items migrated to the structured v2 layout on startup.
#[derive(Debug, Clone, Default)]
pub struct LayoutMigrationReport {
    pub moved_sqlite_db: bool,
    pub moved_master_key: bool,
    pub moved_plugins_dir: bool,
    pub migrated_shared_home_files: usize,
    pub migrated_user_homes: usize,
    pub migrated_shared_repos: usize,
}

impl LayoutMigrationReport {
    pub fn any_changes(&self) -> bool {
        self.moved_sqlite_db
            || self.moved_master_key
            || self.moved_plugins_dir
            || self.migrated_shared_home_files > 0
            || self.migrated_user_homes > 0
            || self.migrated_shared_repos > 0
    }
}

/// Centralized filesystem layout for Burl's control-plane state, virtual user home drives,
/// projects, repositories, worktrees, and pipeline artifacts.
///
/// Operators can place the virtual home drives root (`--home-drives-dir` / `BURL_HOME_DRIVES_DIR`)
/// and project root (`--projects-dir` / `BURL_PROJECTS_DIR`) on independent filesystems or volumes
/// (e.g. NFS/ZFS/PVC) while preserving uniform per-user (`users/<uuid>`) and `shared/` scoping.
#[derive(Debug, Clone)]
pub struct DataLayout {
    data_dir: PathBuf,
    storage_root: PathBuf,
    system_dir: PathBuf,
    home_drives_dir: PathBuf,
    projects_dir: PathBuf,
    repos_dir: PathBuf,
    worktrees_dir: PathBuf,
    artifacts_dir: PathBuf,
}

impl DataLayout {
    /// Builds a `DataLayout` from `data_dir`, optional shared Kubernetes PVC mount path,
    /// and optional explicit overrides for `--home-drives-dir`, `--projects-dir`, `--repos-dir`,
    /// `--artifacts-dir`, and legacy `--auth-store-dir`.
    pub fn new(
        data_dir: PathBuf,
        pvc_mount_path: Option<PathBuf>,
        home_drives_dir_override: Option<PathBuf>,
        auth_store_dir_override: Option<PathBuf>,
        projects_dir_override: Option<PathBuf>,
        repos_dir_override: Option<PathBuf>,
        artifacts_dir_override: Option<PathBuf>,
    ) -> Self {
        let storage_root = pvc_mount_path
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| data_dir.clone());

        let system_dir = data_dir.join("system");

        let home_drives_dir = home_drives_dir_override
            .filter(|p| !p.as_os_str().is_empty())
            .or_else(|| auth_store_dir_override.filter(|p| !p.as_os_str().is_empty()))
            .unwrap_or_else(|| storage_root.join("homes"));

        let projects_dir = projects_dir_override
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| storage_root.join("projects"));

        let repos_dir = repos_dir_override
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| storage_root.join("repos"));

        let worktrees_dir = data_dir.join("worktrees");

        let artifacts_dir = artifacts_dir_override
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| storage_root.join("artifacts"));

        Self {
            data_dir,
            storage_root,
            system_dir,
            home_drives_dir,
            projects_dir,
            repos_dir,
            worktrees_dir,
            artifacts_dir,
        }
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    pub fn storage_root(&self) -> &Path {
        &self.storage_root
    }

    pub fn system_dir(&self) -> &Path {
        &self.system_dir
    }

    pub fn sqlite_db_path(&self) -> PathBuf {
        self.system_dir.join("burl.db")
    }

    pub fn master_key_path(&self) -> PathBuf {
        self.system_dir.join(".burl-master.key")
    }

    pub fn plugins_dir(&self) -> PathBuf {
        self.system_dir.join("plugins").join("runtimes")
    }

    /// Root directory for virtual home drives (`--home-drives-dir`).
    /// Contains `shared/` and `users/<user-uuid>/`.
    pub fn home_drives_dir(&self) -> &Path {
        &self.home_drives_dir
    }

    pub fn shared_home_dir(&self) -> PathBuf {
        self.home_drives_dir.join("shared")
    }

    pub fn user_home_dir(&self, user_id: Uuid) -> PathBuf {
        self.home_drives_dir.join("users").join(user_id.to_string())
    }

    pub fn home_subpath_for_user(user_id: Option<Uuid>) -> String {
        match user_id {
            Some(uid) => format!("users/{uid}"),
            None => "shared".to_string(),
        }
    }

    pub fn home_dir_for_user(&self, user_id: Option<Uuid>) -> PathBuf {
        match user_id {
            Some(uid) => self.user_home_dir(uid),
            None => self.shared_home_dir(),
        }
    }

    /// Root directory for managed projects (`--projects-dir`).
    /// Contains `shared/<slug>` and `users/<user-uuid>/<slug>`.
    pub fn projects_dir(&self) -> &Path {
        &self.projects_dir
    }

    pub fn shared_projects_dir(&self) -> PathBuf {
        self.projects_dir.join("shared")
    }

    pub fn user_projects_dir(&self, user_id: Uuid) -> PathBuf {
        self.projects_dir.join("users").join(user_id.to_string())
    }

    pub fn projects_dir_for_visibility(&self, owner: Option<Uuid>, is_private: bool) -> PathBuf {
        match (is_private, owner) {
            (true, Some(uid)) => self.user_projects_dir(uid),
            _ => self.shared_projects_dir(),
        }
    }

    /// Root directory for managed repositories (`--repos-dir`).
    /// Contains `shared/<slug>` and `users/<user-uuid>/<slug>`.
    pub fn repos_dir(&self) -> &Path {
        &self.repos_dir
    }

    pub fn shared_repos_dir(&self) -> PathBuf {
        self.repos_dir.join("shared")
    }

    pub fn user_repos_dir(&self, user_id: Uuid) -> PathBuf {
        self.repos_dir.join("users").join(user_id.to_string())
    }

    /// Root directory for local/container job workspaces (`<data-dir>/worktrees`).
    /// Contains `shared/<job-uuid>` and `users/<user-uuid>/<job-uuid>`.
    pub fn worktrees_dir(&self) -> &Path {
        &self.worktrees_dir
    }

    pub fn shared_worktrees_dir(&self) -> PathBuf {
        self.worktrees_dir.join("shared")
    }

    pub fn user_worktrees_dir(&self, user_id: Uuid) -> PathBuf {
        self.worktrees_dir.join("users").join(user_id.to_string())
    }

    pub fn worktree_path_for_job(&self, owner: Option<Uuid>, job_id: Uuid) -> PathBuf {
        match owner {
            Some(uid) => self.user_worktrees_dir(uid).join(job_id.to_string()),
            None => self.shared_worktrees_dir().join(job_id.to_string()),
        }
    }

    pub fn artifacts_dir(&self) -> &Path {
        &self.artifacts_dir
    }

    /// Creates all base directories with strict permissions (`0700` on sensitive roots).
    pub fn ensure_base_dirs(&self) -> Result<()> {
        std::fs::create_dir_all(&self.data_dir)?;
        ensure_private_dir(&self.system_dir)?;
        ensure_private_dir(&self.home_drives_dir)?;
        ensure_private_dir(&self.shared_home_dir())?;
        ensure_private_dir(&self.home_drives_dir.join("users"))?;
        prepare_home_subdirs(&self.shared_home_dir())?;

        std::fs::create_dir_all(self.shared_projects_dir())?;
        ensure_private_dir(&self.projects_dir.join("users"))?;

        std::fs::create_dir_all(self.shared_repos_dir())?;
        ensure_private_dir(&self.repos_dir.join("users"))?;

        std::fs::create_dir_all(self.shared_worktrees_dir())?;
        ensure_private_dir(&self.worktrees_dir.join("users"))?;

        std::fs::create_dir_all(&self.artifacts_dir)?;
        Ok(())
    }

    /// Ensures a specific user's virtual home drive and per-user roots exist with `0700` permissions.
    pub fn ensure_user_home(&self, user_id: Uuid) -> Result<PathBuf> {
        let home = self.user_home_dir(user_id);
        ensure_private_dir(&home)?;
        prepare_home_subdirs(&home)?;
        ensure_private_dir(&self.user_projects_dir(user_id))?;
        ensure_private_dir(&self.user_repos_dir(user_id))?;
        ensure_private_dir(&self.user_worktrees_dir(user_id))?;
        Ok(home)
    }

    /// Classifies `candidate` against all managed Burl roots (`system/`, `home_drives_dir`,
    /// `projects_dir`, `repos_dir`, `worktrees_dir`, and legacy `provider-auth/`).
    pub fn owner_of_path(&self, candidate: &Path) -> ManagedPathOwner {
        let canon = canonicalize_best_effort(candidate);

        // 1. Control-plane system directory & legacy root secrets/DB
        let sys_canon = canonicalize_best_effort(&self.system_dir);
        if canon.starts_with(&sys_canon) {
            return ManagedPathOwner::System;
        }
        let data_canon = canonicalize_best_effort(&self.data_dir);
        if canon == data_canon
            || canon == data_canon.join("burl.db")
            || canon == data_canon.join("burl.db-wal")
            || canon == data_canon.join("burl.db-shm")
            || canon == data_canon.join(".burl-master.key")
            || canon.starts_with(data_canon.join("plugins"))
        {
            return ManagedPathOwner::System;
        }

        // 2. Scoped roots: home drives, projects, repos, worktrees, and legacy provider-auth
        let legacy_provider_auth = self.storage_root.join("provider-auth");
        let roots: [&Path; 5] = [
            &self.home_drives_dir,
            &self.projects_dir,
            &self.repos_dir,
            &self.worktrees_dir,
            &legacy_provider_auth,
        ];

        for root in roots {
            let root_canon = canonicalize_best_effort(root);
            if !canon.starts_with(&root_canon) {
                continue;
            }
            let Ok(rel) = canon.strip_prefix(&root_canon) else {
                continue;
            };
            let mut comps = rel.components();
            let first = comps
                .next()
                .and_then(|c| c.as_os_str().to_str())
                .unwrap_or("");
            if first == "users" {
                if let Some(uid_str) = comps.next().and_then(|c| c.as_os_str().to_str()) {
                    if let Ok(uid) = Uuid::parse_str(uid_str) {
                        return ManagedPathOwner::User(uid);
                    }
                }
                // Accessing the `users/` parent listing directory itself is treated as System-restricted.
                return ManagedPathOwner::System;
            }
            if first == "shared" {
                return ManagedPathOwner::Shared;
            }
            if first == ".sandbox-homes" || first.is_empty() {
                return ManagedPathOwner::System;
            }
            // Legacy flat entries directly under projects/ or repos/ (before DB-aware migration)
            if root == self.repos_dir || root == self.projects_dir {
                return ManagedPathOwner::Shared;
            }
            return ManagedPathOwner::System;
        }

        // 3. Artifacts root is control-plane managed (not directly mountable as a repo_path)
        let art_canon = canonicalize_best_effort(&self.artifacts_dir);
        if canon.starts_with(&art_canon) {
            return ManagedPathOwner::System;
        }

        ManagedPathOwner::External
    }

    /// Migrates legacy v1 flat files (`burl.db`, `.burl-master.key`, `plugins/runtimes`,
    /// `provider-auth/`, and flat `repos/<slug>`) into the v2 structured layout.
    ///
    /// Safe and idempotent: never overwrites files that already exist at the new destination.
    /// Legacy `projects/<slug>` directories are migrated after opening `JobStore` so database
    /// `projects.workspace_path` records can be updated atomically in lockstep.
    pub fn migrate_legacy_layout(&self) -> Result<LayoutMigrationReport> {
        let mut report = LayoutMigrationReport::default();
        self.ensure_base_dirs()?;

        // 1. Move SQLite database (+ WAL/SHM sidecars) into system/burl.db
        let legacy_db = self.data_dir.join("burl.db");
        let new_db = self.sqlite_db_path();
        if legacy_db.is_file() && !new_db.exists() {
            move_file_safe(&legacy_db, &new_db)?;
            for suffix in ["-wal", "-shm"] {
                let legacy_sidecar = self.data_dir.join(format!("burl.db{suffix}"));
                let new_sidecar = self.system_dir.join(format!("burl.db{suffix}"));
                if legacy_sidecar.is_file() && !new_sidecar.exists() {
                    let _ = move_file_safe(&legacy_sidecar, &new_sidecar);
                }
            }
            report.moved_sqlite_db = true;
        }

        // 2. Move auto-generated master key into system/.burl-master.key (0600)
        let legacy_key = self.data_dir.join(".burl-master.key");
        let new_key = self.master_key_path();
        if legacy_key.is_file() && !new_key.exists() {
            move_file_safe(&legacy_key, &new_key)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&new_key, std::fs::Permissions::from_mode(0o600));
            }
            report.moved_master_key = true;
        }

        // 3. Move legacy plugins/runtimes -> system/plugins/runtimes
        let legacy_plugins = self.data_dir.join("plugins").join("runtimes");
        let new_plugins = self.plugins_dir();
        if legacy_plugins.is_dir() && !new_plugins.exists() {
            if let Some(parent) = new_plugins.parent() {
                std::fs::create_dir_all(parent)?;
            }
            if move_dir_safe(&legacy_plugins, &new_plugins).is_ok() {
                report.moved_plugins_dir = true;
                // Remove now-empty legacy plugins/ wrapper dir if empty
                let _ = std::fs::remove_dir(self.data_dir.join("plugins"));
            }
        }

        // 4. Merge legacy provider-auth/{shared,users/<uuid>} -> home_drives_dir/{shared,users/<uuid>}
        let legacy_auth_root = self.storage_root.join("provider-auth");
        if legacy_auth_root.is_dir()
            && canonicalize_best_effort(&legacy_auth_root)
                != canonicalize_best_effort(&self.home_drives_dir)
        {
            let legacy_shared = legacy_auth_root.join("shared");
            if legacy_shared.is_dir() {
                let count = merge_private_tree(&legacy_shared, &self.shared_home_dir())?;
                report.migrated_shared_home_files += count;
            }
            let legacy_users = legacy_auth_root.join("users");
            if legacy_users.is_dir() {
                if let Ok(rd) = std::fs::read_dir(&legacy_users) {
                    for entry in rd.flatten() {
                        let name = entry.file_name();
                        let Some(name_s) = name.to_str() else {
                            continue;
                        };
                        let Ok(uid) = Uuid::parse_str(name_s) else {
                            continue;
                        };
                        if entry.path().is_dir() {
                            let target_home = self.ensure_user_home(uid)?;
                            let copied = merge_private_tree(&entry.path(), &target_home)?;
                            if copied > 0 {
                                report.migrated_user_homes += 1;
                            }
                        }
                    }
                }
            }
        }

        // 5. Move legacy flat cached repos (<repos-dir>/<slug> with .git) into <repos-dir>/shared/<slug>
        let shared_repos = self.shared_repos_dir();
        if let Ok(rd) = std::fs::read_dir(&self.repos_dir) {
            for entry in rd.flatten() {
                let name = entry.file_name();
                let Some(name_s) = name.to_str() else {
                    continue;
                };
                if matches!(name_s, "shared" | "users") || name_s.starts_with('.') {
                    continue;
                }
                let src = entry.path();
                if src.is_dir() && src.join(".git").exists() {
                    let dst = shared_repos.join(name_s);
                    if !dst.exists() && move_dir_safe(&src, &dst).is_ok() {
                        report.migrated_shared_repos += 1;
                    }
                }
            }
        }

        Ok(report)
    }

    /// Computes total `(bytes, file_count)` for a user's virtual home drive (bounded walk, skipping symlinks).
    pub fn measure_user_home_usage(&self, user_id: Uuid) -> (u64, usize) {
        let home = self.user_home_dir(user_id);
        if !home.is_dir() {
            return (0, 0);
        }
        measure_dir_usage(&home, 0, 20_000)
    }

    /// Computes total `(bytes, file_count)` across ALL per-user directories
    /// (`home`, `projects`, `repos`, and `worktrees`) for storage quota enforcement.
    pub fn measure_user_total_usage(&self, user_id: Uuid) -> (u64, usize) {
        let mut total_bytes = 0u64;
        let mut total_files = 0usize;
        for dir in [
            self.user_home_dir(user_id),
            self.user_projects_dir(user_id),
            self.user_repos_dir(user_id),
            self.user_worktrees_dir(user_id),
        ] {
            if dir.is_dir() {
                let (b, f) = measure_dir_usage(&dir, 0, 50_000);
                total_bytes = total_bytes.saturating_add(b);
                total_files = total_files.saturating_add(f);
            }
        }
        (total_bytes, total_files)
    }

    /// Checks whether adding `additional_bytes` would exceed `quota_bytes` for `user_id`.
    /// Returns `Ok(())` when `quota_bytes` is `None` or `Some(0)` (unlimited).
    pub fn check_user_quota(
        &self,
        user_id: Uuid,
        additional_bytes: u64,
        quota_bytes: Option<u64>,
    ) -> Result<()> {
        let Some(limit) = quota_bytes.filter(|&q| q > 0) else {
            return Ok(());
        };
        let (used, _) = self.measure_user_total_usage(user_id);
        let projected = used.saturating_add(additional_bytes);
        if projected > limit {
            let used_mb = used as f64 / (1024.0 * 1024.0);
            let limit_mb = limit as f64 / (1024.0 * 1024.0);
            return Err(BurlError::InvalidRequest(format!(
                "user storage quota exceeded ({used_mb:.1} MiB used of {limit_mb:.1} MiB limit); delete unused files, projects, or repos and retry"
            )));
        }
        Ok(())
    }

    /// Removes all on-disk directories belonging strictly to `user_id` (`users/<uid>`) across
    /// virtual home drives, projects, repos, worktrees, and legacy `provider-auth`.
    pub fn purge_user_data(&self, user_id: Uuid) -> Result<UserPurgeReport> {
        let mut report = UserPurgeReport::default();
        let remove_if_exists = |dir: PathBuf| -> Result<bool> {
            if dir.exists() {
                std::fs::remove_dir_all(&dir)?;
                Ok(true)
            } else {
                Ok(false)
            }
        };
        report.removed_home = remove_if_exists(self.user_home_dir(user_id))?;
        report.removed_projects = remove_if_exists(self.user_projects_dir(user_id))?;
        report.removed_repos = remove_if_exists(self.user_repos_dir(user_id))?;
        report.removed_worktrees = remove_if_exists(self.user_worktrees_dir(user_id))?;
        let legacy_auth = self
            .storage_root
            .join("provider-auth")
            .join("users")
            .join(user_id.to_string());
        report.removed_legacy_auth = remove_if_exists(legacy_auth)?;
        Ok(report)
    }
}

/// Ensures standard XDG and CLI subdirectories exist inside a virtual home drive (`0700`).
pub fn prepare_home_subdirs(home_dir: &Path) -> Result<()> {
    for sub in [
        ".claude",
        ".codex",
        ".gemini",
        ".gemini/antigravity-cli",
        ".pi/agent",
        ".config",
        ".config/opencode",
        ".config/github-copilot",
        ".config/antigravity",
        ".local/share",
        ".local/share/opencode",
        ".local/state",
        ".cache",
    ] {
        ensure_private_dir(&home_dir.join(sub))?;
    }
    Ok(())
}

pub fn ensure_private_dir(path: &Path) -> Result<()> {
    std::fs::create_dir_all(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

fn canonicalize_best_effort(path: &Path) -> PathBuf {
    if let Ok(c) = std::fs::canonicalize(path) {
        return c;
    }
    // Walk up until an existing ancestor can be canonicalized, then re-append remaining segments.
    let mut missing = Vec::new();
    let mut cur = path.to_path_buf();
    while !cur.exists() {
        let Some(name) = cur.file_name() else {
            break;
        };
        missing.push(name.to_os_string());
        if !cur.pop() {
            break;
        }
    }
    let mut base = std::fs::canonicalize(&cur).unwrap_or(cur);
    for seg in missing.into_iter().rev() {
        base.push(seg);
    }
    base
}

fn move_file_safe(src: &Path, dst: &Path) -> Result<()> {
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent)?;
    }
    if std::fs::rename(src, dst).is_ok() {
        return Ok(());
    }
    // Cross-device fallback (EXDEV): copy then remove source
    std::fs::copy(src, dst)?;
    let _ = std::fs::remove_file(src);
    Ok(())
}

fn move_dir_safe(src: &Path, dst: &Path) -> Result<()> {
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent)?;
    }
    if std::fs::rename(src, dst).is_ok() {
        return Ok(());
    }
    // Cross-device fallback
    copy_dir_recursive_no_symlinks(src, dst)?;
    std::fs::remove_dir_all(src)?;
    Ok(())
}

fn copy_dir_recursive_no_symlinks(src: &Path, dst: &Path) -> Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let ty = entry.file_type()?;
        if ty.is_symlink() {
            continue;
        }
        let target = dst.join(entry.file_name());
        if ty.is_dir() {
            copy_dir_recursive_no_symlinks(&entry.path(), &target)?;
        } else if ty.is_file() {
            std::fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

fn merge_private_tree(src: &Path, dst: &Path) -> Result<usize> {
    ensure_private_dir(dst)?;
    let mut count = 0usize;
    let Ok(rd) = std::fs::read_dir(src) else {
        return Ok(0);
    };
    for entry in rd.flatten() {
        let Ok(ty) = entry.file_type() else {
            continue;
        };
        if ty.is_symlink() {
            continue;
        }
        let target = dst.join(entry.file_name());
        if ty.is_dir() {
            count += merge_private_tree(&entry.path(), &target)?;
        } else if ty.is_file() && !target.exists() {
            std::fs::copy(entry.path(), &target)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o600));
            }
            count += 1;
        }
    }
    Ok(count)
}

fn measure_dir_usage(dir: &Path, depth: usize, max_entries: usize) -> (u64, usize) {
    if depth > 16 {
        return (0, 0);
    }
    let mut bytes = 0u64;
    let mut files = 0usize;
    let Ok(rd) = std::fs::read_dir(dir) else {
        return (0, 0);
    };
    for entry in rd.flatten() {
        if files >= max_entries {
            break;
        }
        let Ok(meta) = std::fs::symlink_metadata(entry.path()) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            let (b, f) = measure_dir_usage(&entry.path(), depth + 1, max_entries - files);
            bytes = bytes.saturating_add(b);
            files = files.saturating_add(f);
        } else if meta.is_file() {
            bytes = bytes.saturating_add(meta.len());
            files = files.saturating_add(1);
        }
    }
    (bytes, files)
}

/// Validates that a relative path inside a user's virtual home drive does not touch
/// protected credential files managed by ProviderAuthService unless explicitly allowed.
pub fn is_sensitive_home_credential_path(rel_path: &str) -> bool {
    let norm = crate::normalize_lexical_rel_path(rel_path).unwrap_or_default();
    let lower = norm.to_ascii_lowercase();
    lower == ".claude/.credentials.json"
        || lower == ".codex/auth.json"
        || lower == ".gemini/oauth_creds.json"
        || lower.starts_with(".gemini/antigravity-cli/")
        || lower == ".local/share/opencode/auth.json"
        || lower == ".pi/agent/auth.json"
        || lower.starts_with(".config/github-copilot/")
        || lower == ".config/gh/hosts.yml"
}

/// Moves a managed directory safely across filesystems if needed (public wrapper for project migration).
pub fn move_managed_dir(src: &Path, dst: &Path) -> Result<()> {
    if !src.exists() {
        return Err(BurlError::NotFound(format!(
            "source directory '{}' does not exist",
            src.display()
        )));
    }
    if dst.exists() {
        return Err(BurlError::InvalidState(format!(
            "destination directory '{}' already exists",
            dst.display()
        )));
    }
    move_dir_safe(src, dst)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_system_user_shared_and_external_paths() {
        let tmp = std::env::temp_dir().join(format!("burl-layout-test-{}", Uuid::new_v4()));
        let homes = tmp.join("custom-homes");
        let projects = tmp.join("custom-projects");
        let layout = DataLayout::new(
            tmp.join("data"),
            None,
            Some(homes.clone()),
            None,
            Some(projects.clone()),
            None,
            None,
        );
        layout.ensure_base_dirs().unwrap();

        let alice = Uuid::new_v4();
        let bob = Uuid::new_v4();
        let alice_home = layout.ensure_user_home(alice).unwrap();
        let bob_proj = layout.user_projects_dir(bob).join("secret-app");
        std::fs::create_dir_all(&bob_proj).unwrap();

        assert_eq!(
            layout.owner_of_path(&layout.sqlite_db_path()),
            ManagedPathOwner::System
        );
        assert_eq!(
            layout.owner_of_path(&layout.master_key_path()),
            ManagedPathOwner::System
        );
        assert_eq!(
            layout.owner_of_path(&alice_home.join(".gitconfig")),
            ManagedPathOwner::User(alice)
        );
        assert_eq!(
            layout.owner_of_path(&bob_proj),
            ManagedPathOwner::User(bob)
        );
        assert_eq!(
            layout.owner_of_path(&layout.shared_projects_dir().join("team-app")),
            ManagedPathOwner::Shared
        );
        assert_eq!(
            layout.owner_of_path(&layout.shared_repos_dir().join("repo-a")),
            ManagedPathOwner::Shared
        );
        assert_eq!(
            layout.owner_of_path(&tmp.join("external-repo")),
            ManagedPathOwner::External
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn migrates_legacy_db_key_auth_and_repos_cleanly() {
        let tmp = std::env::temp_dir().join(format!("burl-migrate-test-{}", Uuid::new_v4()));
        let data = tmp.join("data");
        std::fs::create_dir_all(data.join("provider-auth/shared/.claude")).unwrap();
        let uid = Uuid::new_v4();
        std::fs::create_dir_all(data.join(format!("provider-auth/users/{uid}/.codex"))).unwrap();
        std::fs::create_dir_all(data.join("repos/acme-demo/.git")).unwrap();
        std::fs::write(data.join("burl.db"), b"sqlite-stub").unwrap();
        std::fs::write(data.join(".burl-master.key"), b"secret-key").unwrap();
        std::fs::write(
            data.join("provider-auth/shared/.claude/.credentials.json"),
            b"{}",
        )
        .unwrap();
        std::fs::write(
            data.join(format!("provider-auth/users/{uid}/.codex/auth.json")),
            b"{}",
        )
        .unwrap();

        let layout = DataLayout::new(data.clone(), None, None, None, None, None, None);
        let report = layout.migrate_legacy_layout().unwrap();
        assert!(report.moved_sqlite_db);
        assert!(report.moved_master_key);
        assert_eq!(report.migrated_shared_home_files, 1);
        assert_eq!(report.migrated_user_homes, 1);
        assert_eq!(report.migrated_shared_repos, 1);

        assert!(layout.sqlite_db_path().is_file());
        assert!(layout.master_key_path().is_file());
        assert!(layout
            .shared_home_dir()
            .join(".claude/.credentials.json")
            .is_file());
        assert!(layout.user_home_dir(uid).join(".codex/auth.json").is_file());
        assert!(layout.shared_repos_dir().join("acme-demo/.git").is_dir());

        // Second run is a clean idempotent no-op
        let report2 = layout.migrate_legacy_layout().unwrap();
        assert!(!report2.any_changes());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn enforces_per_user_storage_quota_and_purges_only_target_user() {
        let tmp = std::env::temp_dir().join(format!("burl-quota-purge-test-{}", Uuid::new_v4()));
        let layout = DataLayout::new(tmp.join("data"), None, None, None, None, None, None);
        layout.ensure_base_dirs().unwrap();

        let alice = Uuid::new_v4();
        let bob = Uuid::new_v4();
        let alice_home = layout.ensure_user_home(alice).unwrap();
        let bob_home = layout.ensure_user_home(bob).unwrap();
        let alice_proj = layout.user_projects_dir(alice).join("app");
        let shared_proj = layout.shared_projects_dir().join("team-app");
        std::fs::create_dir_all(&alice_proj).unwrap();
        std::fs::create_dir_all(&shared_proj).unwrap();

        std::fs::write(alice_home.join("notes.txt"), vec![b'a'; 1000]).unwrap();
        std::fs::write(alice_proj.join("main.rs"), vec![b'b'; 2000]).unwrap();
        std::fs::write(bob_home.join("keep.txt"), vec![b'c'; 500]).unwrap();
        std::fs::write(shared_proj.join("README.md"), b"shared").unwrap();

        let (used, files) = layout.measure_user_total_usage(alice);
        assert_eq!(used, 3000);
        assert_eq!(files, 2);

        // Within quota and unlimited both pass
        assert!(layout.check_user_quota(alice, 500, None).is_ok());
        assert!(layout.check_user_quota(alice, 500, Some(0)).is_ok());
        assert!(layout.check_user_quota(alice, 500, Some(4000)).is_ok());
        // Exceeding quota fails cleanly
        assert!(layout.check_user_quota(alice, 1500, Some(4000)).is_err());

        // Purge Alice: removes Alice's directories only, leaves Bob and shared untouched
        let report = layout.purge_user_data(alice).unwrap();
        assert!(report.removed_home);
        assert!(report.removed_projects);
        assert!(!layout.user_home_dir(alice).exists());
        assert!(!layout.user_projects_dir(alice).exists());
        assert!(bob_home.join("keep.txt").is_file());
        assert!(shared_proj.join("README.md").is_file());

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
