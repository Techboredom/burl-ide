# Changelog

All notable changes to BurlIDE are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [1.6.11] - 2026-12-29

### Added
- **Auto-Create Jobs (Autonomous Job Spawning):** Added a per-job **Auto-Create Jobs** toggle (`NewJobModal`, `burl run --auto-spawn` / `--no-auto-spawn`, `--auto-spawn-max-depth`, `--auto-spawn-max-children`, and Job Templates via schema migration `v19`) plus Admin default & safety-cap settings in **Settings → General → Auto-Create Jobs** (`GET/PUT /api/v1/settings/auto-spawn`). When enabled:
  - **Mid-Run Spawning:** Agents gain the `spawn_job` tool (Native Rust Agent) and `burl spawn-job` CLI (`POST /api/v1/worker/jobs/{id}/spawn-job`, authenticated via job-scoped `BURL_JOB_SPAWN_TOKEN`) to queue independent child jobs while running.
  - **Completion Auto-Launch & Auto-Commit to Branch:** When an auto-spawn job succeeds, Burl automatically stages & commits its workspace changes to its branch (syncing into a shared `burl/auto-<root-id>` branch in local/Project repos without clobbering parallel runs, and marking linked Project Tasks `Done`), then extracts actionable Suggested Actions (or launches the next highest-priority `Todo` task in the job's Project) branched directly off the accumulated autonomous branch up to configured max depth and max children caps.
- **One-Click "Add All" in Suggested Actions:** Added an **Add All (N)** button to the Suggested Actions header bar (`SuggestedActionsPanel`) to add all unsaved suggestions to the selected project's task board in a single click.
- **Persisted "Applied to Project" State:** Recorded `applied_to_project_at` and `applied_commit_sha` on jobs (migration `v19`, broadcast live over WebSockets) so **Apply Latest Job to Project** / **Apply to Project** switches to an **Applied to Project** badge once merged instead of remaining an unapplied action button.
- **LiteLLM Proxy Provider Support:** Added `ModelProviderKind::Litellm` / `LlmProvider::Litellm` (`litellm/<model>`), `LITELLM_BASE_URL` / `LITELLM_API_KEY` / `LITELLM_MASTER_KEY` env auto-detection, `/v1/models` live discovery, secret redaction, and a Settings UI preset.
- **Cloud LLM Providers (AWS Bedrock, Azure AI Foundry, Google Vertex AI):**
  - **AWS Bedrock (`aws-bedrock` / `bedrock/<model>`):** Native Bedrock Converse API (`/model/{id}/converse`) with tool calling, Claude thinking budgets, pure-Rust AWS SigV4 signing (`ACCESS_KEY:SECRET_KEY[:SESSION_TOKEN]`) and Bedrock API Key Bearer auth, plus `/foundation-models` discovery.
  - **Azure AI Foundry (`azure-foundry` / `azure/<model>`):** Supports Foundry `/openai/v1`, Foundry `/models`, and Azure OpenAI `/openai/deployments/{model}` endpoints with `api-key` or Entra `bearer:<token>` auth and model/deployment discovery.
  - **Google Vertex AI (`vertex-ai` / `vertex/<model>`):** Vertex OpenAI-compatible endpoint normalization (including `projects/<p>/locations/<l>` shorthand and `global`), OAuth Bearer or `x-goog-api-key` Express auth, and Model Garden discovery fallback.
- **Podman-ception (Nested & Remote Rootless Podman):** Added `PodmanRuntimeMode` detection (`Host`, `RemoteSocket`, `Nested`) across `burl-core`, `burl-runner-local`, and `burl-runner-container` with nested `--cgroup-manager=cgroupfs`, `--events-backend=file`, `--storage-driver` (`overlay`/`vfs`), `--cgroups=disabled` fallback, `BURL_PODMAN_HOST_*` path mapping, `deploy/Dockerfile.podman`, and `deploy/podman-compose.sandbox.yml`.
- **SLURM HPC Connector (`burl-runner-slurm` + Iterative Cluster Testing Tools):**
  - Added `burl-runner-slurm` (`--runner slurm`, `--slurm-*` flags, optional Apptainer/Singularity wrapping, shared-FS log streaming, and restart reconciliation) to run Burl jobs directly on SLURM clusters.
  - Added **SLURM Cluster Submission & Monitoring Tools** (`SlurmClusterService`, **Settings → General → SLURM HPC Cluster Connector**, `GET/PUT /api/v1/settings/slurm`, `POST /api/v1/settings/slurm/test`, local `sbatch` or remote SSH login-node transport with automatic workspace sync & encrypted SSH keys, partition allowlist, policy/audit integration, auto-cancel on parent cancel) exposing `slurm_submit` / `slurm_status` / `slurm_logs` / `slurm_cancel` to the Native Rust Agent and `burl slurm submit|status|logs|cancel|list` to CLI agents so agents can submit code tests to SLURM, monitor progress, read output logs, and iterate automatically.

### Fixed
- **Git Credential Host Matching & Push Diagnostics:** Normalized saved and matched Git credential hosts (`host:port` and full URLs normalize cleanly to plain lowercase hostnames), added `*` wildcard fallback for Forge PR REST API tokens (`resolve_git_token_for_host`), and surfaced a clear Settings → Git Auth hint when `git push` fails due to missing credentials.

## [1.6.10] - 2026-12-25

### Added
- **Bifrost AI Gateway Provider Support:** Added `ModelProviderKind::Bifrost` (`bifrost`) and `LlmProvider::Bifrost` across `burl-agent`, `burl-server`, and **Settings -> Model Providers**, with `x-bf-vk` virtual key authentication for `/v1/models` discovery and `/v1/chat/completions`, `BIFROST_BASE_URL` / `BIFROST_VIRTUAL_KEY` / `BIFROST_API_KEY` env var detection, slash-preserving model routing (`bifrost/<provider>/<model>`), OpenCode/Pi CLI header sync, and `X-Bf-Vk` secret redaction.

## [1.6.9] - 2026-12-24

### Added
- **Editable Native System Prompt (Settings Default & Per-Job Override):** Added a **Default System Prompt** editor in **Settings -> Runtimes -> Native** (profile selector, Append vs. Replace mode, built-in prompt preview, copy-to-edit, and reset) plus a collapsible per-job **System Prompt Override** in **New Job** (persisted via schema migration `v18` on `jobs` and `user_templates`, carried over on Edit & Retry, and available via `burl run --system-prompt` / `--system-prompt-replace`).
- **Anti-Spinning Loop-Recovery Engine:** Upgraded the Native Rust Agent loop guard to detect period-1/2/3 tool-call oscillations (`A->B->A->B`), consecutive failing tool turns, and read-only exploration spinning — injecting mid-run `[System guidance]` course-correction nudges before triggering tighter fail-safe stops with saved checkpoints.

### Changed
- **Stronger Native Agent Default Prompts & Tool Feedback:** Upgraded built-in `default`, `reviewer`, `researcher`, `minimal`, Orchestrator, and Worker system prompts with structured workflow, anti-spinning rules, and clear stopping criteria; exposed `update_plan` in standard Native mode; added `lines start-end of total` headers to `read_file`; and added closest-line hints to `edit_file` / `apply_patch` match failures.

## [1.6.8] - 2026-12-23

### Added
- **Stateless HMAC Preview Tickets & Sessions (HA):** Preview tickets (`v1t.*`) and `burl_preview_session` cookies (`v1s.*`) are now HMAC-SHA256 signed using `BURL_PREVIEW_SIGNING_SECRET` (or derived deterministically from `BURL_ENCRYPTION_KEY`), enabling Live App Preview across multi-replica HA deployments without sticky sessions while re-verifying user status and job visibility on each preview request.
- **Kubernetes NetworkPolicy Live App Preview Ingress:** Added `networkPolicy.allowPreviewIngress` (default `true`) to the Helm chart so `burl-server` Pods can proxy Live App Preview traffic to agent Pods while keeping all other Pod-to-Pod and external ingress blocked.
- **Per-User Storage Quotas & Usage Meter:** Added `--max-user-storage-mb` / `BURL_MAX_USER_STORAGE_MB` (and Helm `config.maxUserStorageMb`) enforced across virtual home file writes, private project creation/uploads/edits, personal repo clones/edits, and job launches, plus a quota usage meter in **My Home** (`/api/v1/me/storage`).
- **Cgroup v2 Resource Limits for Local `bwrap` Sandboxes:** Added `--local-sandbox-memory`, `--local-sandbox-cpus`, and `--local-sandbox-pids` to both `burl serve` and `burl node` (wrapped via `systemd-run --user --scope` with `MemoryMax=`, `CPUQuota=`, and `TasksMax=`).
- **User Offboarding Data Purge:** `DELETE /api/v1/users/{id}?purge_data=true` (and an admin confirmation option in Team & Audit) cancels active jobs and purges the user's private jobs, private projects, private pipelines/comparisons, personal Git & provider credentials, and on-disk `users/<uid>` directories.
- **Automated Release Notes:** Added `CHANGELOG.md` (backfilled to `1.0.0`) and `scripts/extract-release-notes.sh`, wired into both Forgejo and GitHub release workflows.

### Changed
- **Project Visibility Directory Sync:** Changing a managed project's visibility (`PATCH /api/v1/projects/{id}`) now relocates its directory between `projects/users/<owner>/<slug>` and `projects/shared/<slug>` (refusing moves while jobs are active, verifying managed paths and quotas, with rollback on failure).

## [1.6.7] - 2026-12-23

### Fixed
- **Kubernetes Helm Shared Storage Alignment:** Mounted the dedicated `persistence.authPvcName` volume at `/data/homes` (`subPath: homes`) and wired `BURL_HOME_DRIVES_DIR`, `BURL_EPHEMERAL_JOB_HOME`, `BURL_PROJECTS_DIR`, `BURL_REPOS_DIR`, `BURL_DEFAULT_VISIBILITY`, and `BURL_DISABLE_HOST_LSP` in the Helm chart.
- **Container & Kubernetes `$HOME` Precedence:** Users falling back to shared provider auth now keep `HOME=/home/burl` and private XDG config/cache/state directories instead of sharing a single writable `HOME`.

## [1.6.6] - 2026-12-23

### Added
- **Per-User Virtual Home Drives (`/home/burl`):** Centralized `DataLayout` (`--home-drives-dir`, `--projects-dir`, `--repos-dir`) with automatic idempotent migration from legacy layouts and optional `--ephemeral-job-home`.
- **Mandatory Multi-User Sandboxing:** Fail-closed Bubblewrap (`bwrap`) isolation for multi-user local deployments (override via `--allow-unsandboxed-multiuser`), standalone per-job clones without shared `.git` mounts, and `bwrap`-wrapped ACP, LSP, and provider-auth PTYs.
- **My Home UI:** Added the **My Home** virtual home drive file browser & editor (`/api/v1/me/storage`, `/api/v1/me/home/*`).

### Security
- Enforced actor-scoped `verify_allowed_repo_path_for_actor` and per-user repository scoping across jobs, projects, and cached repos.

## [1.6.5] - 2026-12-22

### Added
- **Native Orchestrator-Worker Mode:** Added `orchestrator_model` and `orchestrator_thinking_token_budget` with `run_worker_subagent` delegation, gated tool execution, and full support across jobs, templates, projects, pipelines, and CLI.
- **Per-Turn Thinking Token Budgets:** Added `thinking_token_budget` across the Native Rust Agent, CLI/plugin launch specs, templates, REST API, SQLite/PostgreSQL migrations, and Web UI (`NewJobModal`, `SettingsDrawer`, `AgentChatPane`, `ArenaPane`, `AuditTrailPane`, `JobEventStream`, and `SuggestedActionsPanel`).

### Changed
- Upgraded the native LLM client with OpenAI/Anthropic SSE streaming, inline `<think>` tag splitting, `Retry-After` handling, configurable read timeouts, fallback token estimation, and expanded model pricing.

## [1.6.4] - 2026-12-20

### Added
- **Flexible Split View:** Allowed pairing any two IDE windows (Agent Chat, Code, Timeline, Diff & Git, Audit Trail, Preview, Terminal) in a 20%–80% resizable split view with per-pane pickers, L/R badges, and a Swap action.
- **Agent Chat Pane & Edit/Retry:** Added `AgentChatPane` for live conversational interaction (`steer`/`resume`, inline approvals, tool activity, "New Job from Chat") and **Edit & Retry** for completed or failed jobs.
- **Admin Workspace Location & Fair-Use Queue:** Added audited `/api/v1/settings/workspace` default workspace configuration, per-user fair-use queueing, and compute node user/queue assignments.
- **Live IDE Refresh:** Enabled live re-reading of files and tree refresh while a job is actively running, plus unsaved-changes protection on job switch and a Native Rust Agent model picker.

### Fixed
- Resolved stale auth cookie handling with explicit `X-Burl-Auth-Required`/`X-Burl-Session` 401 markers and an in-place re-auth overlay that preserves unsaved IDE edits.
- Hardened the Native Rust Agent (turn safety ceiling, loop detection, checkpoint pruning, sub-agent caps, redaction-before-truncation) and `FairJobScheduler` (cross-queue concurrency/queued caps, atomic enqueue, cross-replica broadcasts).

## [1.6.3] - 2026-12-19

### Added
- OS, custom, and self-signed TLS support in WebSocket clients and direct loopback connectivity for local workers.

## [1.6.2] - 2026-12-19

### Added
- Abstract container runner and remote node executor mode.
- Improved suggested action extraction for code reviews and one-click **Create Job** on assistant messages.

### Fixed
- Native worker `BURL_WORKER_TOKEN` pass-through, numbered review action extraction, and Antigravity stream-json tool parsing and audit trail capture.

## [1.6.1] - 2026-12-19

### Added
- **Bubblewrap (`bwrap`) Local Sandboxing:** Added per-job unprivileged Linux user+mount+PID+IPC namespace sandboxing (`--local-sandbox auto|bwrap|none`) for local runners and remote compute nodes.
- **Broad Linux Binary Compatibility:** Built Linux release binaries on `rust:1-bullseye` (glibc 2.31+) with thin LTO and symbol stripping for Debian 11+, Ubuntu 20.04+, and RHEL/AlmaLinux/Rocky 9+.

## [1.6.0] - 2026-12-19

### Added
- **Local Database User Accounts:** Added PBKDF2-backed local username/email + password login (`POST /api/v1/auth/login`), self-service password change, and Admin user provisioning & password resets.
- **LDAP / Active Directory Authentication:** Added encrypted LDAP/AD settings (`GET/PUT /api/v1/settings/ldap`), live bind/search diagnostics, and group-to-role mapping.
- **Remote Compute Node Fleet (`burl node`):** Added outbound authenticated WebSocket compute nodes (`/api/v1/nodes`, `/api/v1/nodes/connect`) with enrollment tokens, tags, concurrency limits, and draining.

## [1.5.0] - 2026-12-18

### Added
- **Ephemeral Build/Test Containers:** Added `POST /api/v1/worker/jobs/{id}/container-exec` with HA-safe job-scoped HMAC tokens, policy gating, audit logging, and child container cleanup across K8s RWX PVC Pods, Docker/Podman, local host auto-detection, and Docker Compose sandbox overlay (`deploy/docker-compose.sandbox.yml`).
- **`run_in_container` Tool & CLI:** Added the `run_in_container` tool for the Native Rust Agent and `burl container-run` CLI subcommand with `rust`, `python`, `gcc`, `node`, and `go` presets.
- **Suggested Actions to Project Jobs:** Added automatic Suggested Actions extraction and interactive `SuggestedActionsPanel` for 1-click / batch follow-up jobs and project task creation.
- **Forgejo Binary Releases:** Added Forgejo CI release job building `amd64`/`arm64` Linux binaries, Helm chart archive, and `SHA256SUMS.txt`.

## [1.4.0] - 2026-12-18

### Added
- **Projects & Tasks:** Added `Project` and `ProjectTask` domain models, schema migration v12, project-scoped workspaces (`--projects-dir`), and linking across jobs, pipelines, and Model Arena comparisons.
- **File Uploads & Job Merge-Back:** Supported creating projects from uploaded files/folders/`.zip` archives, Git clones, or local paths, plus `POST /api/v1/projects/{id}/jobs/{job_id}/apply` to merge or squash completed job branches back into a project and optionally mark linked tasks done.
- **Projects Web UI:** Added Projects workspace view (Tasks, Jobs, Files IDE, Git, Pipelines & Arena), drag-and-drop `CreateProjectModal`, `ApplyToProjectModal`, and sidebar project filtering/grouping.

## [1.3.0] - 2026-12-17

### Added
- **Standalone Repository Explorer:** Stored managed cloned repositories on shared storage (`--repos-dir` / `BURL_REPOS_DIR`) with full `/api/v1/repos/{repo_id}/...` file CRUD, search, Git, and LSP endpoints and RBAC gating.
- **Explorer Web UI:** Generalized `CodeExplorerPane`, `GitDiffPane`, and `LspClient` via `WorkspaceScope` and added `RepoExplorerView` with inline clone/pull/delete and one-click **Launch Job**.

## [1.2.2] - 2026-12-17

### Fixed
- Passed headless auto-approve flags (`--dangerously-skip-permissions` for Antigravity and Claude Code, `--full-auto` for Codex CLI, `--yolo` for Gemini CLI) when `require_approval` is `false`.

## [1.2.1] - 2026-12-17

### Fixed
- Bundled Node.js 22 and subscription-capable CLI agents (`agy`, `claude`, `codex`, `gemini`, `opencode`, `pi`, `gh`) into `deploy/Dockerfile.agent` for `linux/amd64` and `linux/arm64`.
- Fixed Antigravity CLI login (`agy login --no-browser`), credential file syncing (including `.config/gh/hosts.yml`), infinite WebSocket reconnect loop in `CliLoginTerminalModal`, and Kubernetes `pods/exec` error reporting.

## [1.2.0] - 2026-12-16

### Added
- **Web Provider Subscription Accounts:** Added team-shared and per-user provider subscription accounts backed by AES-256-GCM encrypted storage and shared CLI auth mounts across Local, Docker/Podman, and Kubernetes jobs (`--auth-store-dir`, `--k8s-auth-pvc-name`).
- **OAuth & Interactive CLI Login Terminal:** Added built-in Web OAuth (GitHub Copilot, OpenAI Codex, Claude PKCE), credential/token JSON import, and an embedded xterm.js interactive login terminal with automatic URL/device-code detection.

### Changed
- Upgraded Rust (`kube` 5.3, `sqlx` 0.9, `reqwest` 0.13, `tokio-tungstenite` 0.30, `tower-http` 0.7) and frontend (`Vite` 8.4.4, `TypeScript` 7.0.2, `lucide-react` 1.92.0) dependencies.

## [1.1.1] - 2026-12-07

### Security
- Implemented hybrid Live Preview origin isolation (`--preview-domain` / `--preview-port` with opaque-origin sandbox fallback).
- Enforced PAT scopes, strict `Origin`/redirect validation, private pipeline run visibility, Admin/Operator restrictions for repo-local runtimes and `CustomShell`, and record-bound AES-256-GCM AAD across stored secrets.
- Removed `localStorage` auth tokens in favor of `HttpOnly` session cookies and hardened PWA Service Worker and Markdown rendering.

### Changed
- Modularized `crates/burl-server/src/api.rs` into focused submodules under `crates/burl-server/src/api/`.

## [1.1.0] - 2026-12-06

### Added
- **Forge Integration & Webhooks (Phase 12):** Native Forgejo, GitHub, and GitLab PR creation APIs and inbound bot webhooks.
- **Pluggable Agent Runtimes (Phase 13):** Extensible runtime plugin architecture for custom CLI and container agents.
- **Diff Review & Time-Travel Checkpoints (Phase 14):** Inline interactive diff review comments and per-turn workspace/conversation checkpoint rewind.
- **Live App Preview (Phase 15):** Authenticated HTTP/WebSocket reverse proxy and embedded browser preview tab.
- **Docker & Podman OCI Runner (Phase 16):** Isolated container job execution via Docker or Podman.
- **MCP & LSP Code Intelligence (Phase 17):** Live MCP JSON-RPC client and WebSocket LSP code intelligence in the Web IDE.
- **Model Arena (Phase 18):** Parallel Best-of-N model comparisons with side-by-side diffs and winner promotion.
- **Cost & Usage Analytics (Phase 19):** Token, cost, and agent analytics dashboard with configurable monthly spend caps.
- **PWA & Web Push Notifications (Phase 20):** Installable Progressive Web App and native VAPID/RFC 8291 Web Push alerts.

## [1.0.0] - 2026-12-06

### Added
- **Control Plane & Runners:** Single-binary Rust control plane (`burl`) with embedded React/Vite Web IDE, local Git worktree runner, Kubernetes Pod runner with shared RWX PVC support, and headless `burl worker` WebSocket bridge.
- **Agents & Human-in-the-Loop:** First-class Native Rust Agent alongside CLI agent adapters, real-time streaming timeline, pause/unpause, mid-run steering, and tool-call approval workflows.
- **Web IDE & Audit Trail:** Integrated code explorer, Git diff/staging/commit/push pane, interactive PTY terminal, and structured file-change and command audit trail.
- **Multi-User Identity, RBAC & SSO:** `HttpOnly` session cookies, SHA-256 Personal Access Tokens (`burl_pat_...`), 5 built-in roles (`Admin`, `Operator`, `Developer`, `Approver`, `Viewer`), private/shared job visibility, live presence, append-only control-plane audit log, and OIDC/OAuth2 + PKCE SSO with JWKS verification.
- **Pipelines & HA Operations:** Multi-step DAG Job Pipelines with artifacts and triggers, SQLite & PostgreSQL HA storage with versioned transactional migrations and `LISTEN/NOTIFY` cross-replica control routing, retention & orphaned worktree GC, Prometheus `/metrics`, per-IP rate limiting, graceful shutdown draining, Helm chart, and GitHub/Forgejo CI release workflows.
