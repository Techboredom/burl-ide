# Burl Fixes & Roadmap Tracker

> All tracked bugs and roadmap items below are **complete**.

## Bugs & Immediate Fixes
- [x] **Fix Rust agent model selector** — Native Rust Agent model picker populates and selects configured models reliably. *(v1.6.4)*
  - New Job model field is now a proper combo box: "Server default (auto)", the configured native default model (preselected + marked `● Configured default`), every live discovered model from configured providers, and a "Custom model…" free-text option.
  - The native runtime's configured default (`Settings → Runtimes`) is fetched alongside the model list and reliably preselected when a job starts fresh.
- [x] **Stale auth cookie issue** — handle expired/invalid session cookies cleanly (auto-clear and prompt re-login without stuck auth errors). *(v1.6.4)*
  - `authedFetch` dispatches a `burl:session-expired` event on any 401; the app auto-clears the session (raw `/api/v1/auth/logout` call so the cookie is cleared server-side), resets auth state, and re-prompts for sign-in with a clear "Your session expired" banner. Login succeeds → notice cleared.
- [x] **Make suggested actions clearer** — give them a more distinct color/contrast so they stand out clearly. *(v1.6.4)*
  - Suggested Actions header bar is now a gradient amber band with a bold uppercase label and a solid-contrast count badge, plus a stronger batch action bar (amber CTA buttons with shadows and larger type) and higher-contrast priority chips — it now reads as a distinct section instead of a faint footer strip.

## Web IDE & Interactive Workflow
- [x] **First-class interactive IDE + agent chat** — embed a live agent chat window directly inside the Web IDE so users can converse with an agent to plan, ask questions, make quick edits, and spin off small tasks/jobs without having to submit a standalone job first. *(v1.6.4)*
  - New **Agent Chat** IDE tab (`AgentChatPane`): conversation-style view of the selected job (agent messages as chat bubbles, user steering as right-aligned bubbles, approvals as actionable approve/deny cards, live stream status pill, collapsible tool-activity log, per-message "New Job from Chat" quick action).
  - Composer doubles as the steering/resume bar: steers active Native/ACP jobs and resumes checkpointed Native jobs, with errors surfaced in-place.
  - Chat is the default IDE tab; it also works in split view alongside the timeline.
- [x] **Edit & retry failed jobs** — allow editing a failed job's prompt, model, agent, queue/tags, or guardrails and re-running it cleanly. *(v1.6.4)*
  - New **Edit & Retry** button (IDE actions + command palette) pre-fills the New Job form with the failed/finished job's prompt, title, agent, model, project/task, repo branch, guardrails (max turns / max cost), runner tags and queue — then re-runs it as a fresh job.
- [x] **Flesh out the Web IDE experience** — support interactive coding/editing work inside Burl while longer agent jobs run in the background. *(v1.6.4)*
  - Live auto-refresh while a job runs: the file tree refreshes every 5s so files created by the running agent appear without manual reload; the open file re-reads every 4s and is silently reloaded when clean.
  - Unsaved-changes protection: if the running job changes the open file while you have unsaved edits, a banner offers a reload (your edits are never silently overwritten); switching jobs away with unsaved changes now prompts first (sidebar, palette jump, and desktop-notification click all go through the guard).
  - "Running" badge in the editor toolbar while the job is active.
- [x] **Define workspace location** — allow configuring custom workspace directory locations for jobs/projects. *(v1.6.4)*
  - New `Workspace Location` section in Settings → General (admin-only): configure a runtime-overridable default workspace directory for new jobs.
  - Backed by a persisted `workspace_location` setting via `GET/PUT /api/v1/settings/workspace` (readable by authenticated users; admin-only & audited on write). Validation: path must exist and be a directory, must be within the configured allowed roots when those are set; persisted in canonical form.
  - Job creation (single jobs and Arena comparisons) and workspace/repo/pipeline resolution now honor the configured workspace location; falling back to the startup-time CLI default otherwise.
  - The `default_repo_path` field reported in Server Info reflects the configured location.
- [x] **Add "Add All Suggestions" button to Suggested Actions pane** — provide a direct one-click button in the Suggested Actions header bar (`SuggestedActionsPanel.tsx`) to add all unsaved suggestions to the selected project's task board without having to click `Select all` first. *(v1.6.11)*
  - Added an **Add All (N)** button directly in the Suggested Actions header bar that saves every unsaved/unspawned suggestion to the selected project's task board in one click (stopping cleanly on error and showing an **All added** badge once saved).
- [x] **Auto-Create Jobs (autonomous job spawning + auto-commit to branch)** — optional per-job and Settings-default autonomous mode allowing jobs to spawn follow-up/child jobs and commit each task to a branch so multi-step work keeps moving automatically. *(v1.6.11)*
  - Added migration `v19` (`auto_spawn_jobs`, `auto_spawn_max_depth`, `auto_spawn_max_children`, `parent_job_id`, `spawn_depth`, `applied_to_project_at`, `applied_commit_sha`), Admin default/hard-cap settings (`GET/PUT /api/v1/settings/auto-spawn` + **Settings → General → Auto-Create Jobs**), mid-run `spawn_job` tool (Native Rust Agent) & `burl spawn-job` CLI (`POST /api/v1/worker/jobs/{id}/spawn-job` via job-scoped `BURL_JOB_SPAWN_TOKEN`), automatic staging/committing of each completed autonomous task onto `burl/auto-<root-id>` (with linked Project Tasks marked `Done` and subsequent tasks branching off the accumulated branch), completion auto-spawning of extracted Suggested Actions or the next `Todo` Project task, `burl run --auto-spawn` flags, and parent/child lineage badges in the Web UI.
- [x] **Persisted "Applied to Project" state** — replace active **Apply Latest Job to Project** / **Apply to Project** buttons with a clear **Applied to Project** badge (with commit SHA) once a job has been merged into its Project. *(v1.6.11)*

## Model Providers & Gateways
- [x] **Cloud LLM provider integrations** — built-in support for AWS Bedrock, Azure AI Foundry, and Google Vertex AI. *(v1.6.11)*
  - **AWS Bedrock (`aws-bedrock` / `bedrock/<model>`):** Native Converse API (`/model/{id}/converse`) with tool calling, Claude reasoning budgets, pure-Rust AWS Signature Version 4 (`ACCESS_KEY:SECRET_KEY[:SESSION_TOKEN]`) and Bedrock API Key Bearer auth, plus `/foundation-models` discovery and curated fallback catalog.
  - **Azure AI Foundry (`azure-foundry` / `azure/<model>`):** Supports Foundry OpenAI v1 (`/openai/v1`), Foundry Model Inference (`/models`), and Azure OpenAI deployments (`/openai/deployments/{model}`), with `api-key` and Entra `bearer:<token>` auth and model/deployment discovery.
  - **Google Vertex AI (`vertex-ai` / `vertex/<model>`):** OpenAI-compatible Vertex endpoint normalization (including `projects/<p>/locations/<l>` shorthand and `global`), OAuth Bearer / `x-goog-api-key` Express auth, Model Garden discovery fallback, and Settings UI presets.
- [x] **LiteLLM support** — first-class LiteLLM proxy integration and model discovery. *(v1.6.11)*
  - Added `ModelProviderKind::Litellm` / `LlmProvider::Litellm` (`litellm/<model>`), Bearer auth (`LITELLM_BASE_URL` / `LITELLM_API_KEY` / `LITELLM_MASTER_KEY`), `/v1/models` live discovery, secret redaction, and Settings UI preset.
- [x] **Bifrost support** — first-class Bifrost proxy integration and model discovery. *(Done in v1.6.10)*
  - Added `ModelProviderKind::Bifrost` / `LlmProvider::Bifrost` with `x-bf-vk` virtual key auth, `/v1/models` live discovery, slash-preserving model routing (`bifrost/<provider>/<model>`), env var detection (`BIFROST_BASE_URL` / `BIFROST_VIRTUAL_KEY` / `BIFROST_API_KEY`), OpenCode/Pi CLI header sync, `X-Bf-Vk` secret redaction, and Settings UI preset.

## Auth & Multi-Tenancy
- [x] **Multi-user logins with per-user / per-team CLI workspaces** — isolated Antigravity, Claude, and Codex auth & workspace environments per user and per team. *(Done in v1.6.6–v1.6.8)*
  - Local DB accounts, OIDC SSO, and LDAP/AD logins paired with `DataLayout` per-user virtual home drives (`homes/users/<uid>` mounted at `/home/burl`), shared team defaults (`homes/shared`), per-user & shared team `ProviderAuthService` credentials for Antigravity, Claude Code, Codex, Gemini, OpenCode, Pi, and GitHub Copilot, per-user storage quotas, offboarding purge, and mandatory `bwrap`/container/K8s isolation.

## Compute, Containers & HPC
- [x] **Podman-ception** — support running rootless Podman build/test sandboxes cleanly from within containerized / Podman-hosted Burl environments. *(v1.6.11)*
  - Added `PodmanRuntimeMode` auto-detection (`Host`, `RemoteSocket` via mounted `podman.sock`/`CONTAINER_HOST`, and `Nested` Podman-in-Podman) across `burl-core`, `burl-runner-local`, and `burl-runner-container` with `--cgroup-manager=cgroupfs`, `--events-backend=file`, `--storage-driver` (`overlay`/`vfs`), `--cgroups=disabled` when cgroup controllers are unavailable, `BURL_PODMAN_HOST_*` path mapping, SELinux `:z`/`:Z` relabeling, `deploy/Dockerfile.podman`, and `deploy/podman-compose.sandbox.yml`.
- [x] **SLURM connector (Runner + Iterative Cluster Testing)** — dispatch and monitor Burl jobs on HPC clusters via SLURM (`sbatch`/`squeue`/`scancel`) and let agents on any runner submit test jobs to SLURM, monitor progress, read output logs, and iterate. *(v1.6.11)*
  - Added `crates/burl-runner-slurm` (`SlurmJobRunner` implementing `JobRunner`) wired into `burl-server` via `--runner slurm` / `BURL_RUNNER=slurm` and `--slurm-*` flags (`partition`, `account`, `qos`, `time-limit`, `mem`, `cpus`, `gpus`, `gres`, optional Apptainer/Singularity container image, shared FS log streaming, restart reconciliation & `attach_running`, and `burl worker` bridge dispatch for Native Rust Agent jobs).
  - Added `SlurmClusterService` (**Settings → General → SLURM HPC Cluster Connector**, local `sbatch` or remote SSH login node with encrypted SSH keys & workspace sync, partition allowlist, policy/audit logging, auto-cancel on parent cancel) exposing `slurm_submit`/`slurm_status`/`slurm_logs`/`slurm_cancel` to the Native Rust Agent and `burl slurm submit|status|logs|cancel|list` to CLI agents.

---

## Completed
- [x] **Single server with self-signed cert causes issues with Rust agent** *(v1.6.3)*
  - Local same-host workers dial the server loopback bind address directly instead of hairpinning through HTTPS reverse proxies.
  - WebSocket & HTTP clients (`burl worker`, `burl node`, `burl` CLI, `burl container-run`, `run_in_container`) now trust OS root CAs + `BURL_CA_CERT`/`--ca-cert` (including pinned self-signed certs) + opt-in `BURL_TLS_INSECURE`/`--insecure`.
  - `burl-ansible` internal TLS mode generates a proper local CA + `CA:FALSE` SAN leaf cert and registers the CA in the host trust store.
- [x] **Default no turn limit** *(v1.6.4)*
  - Removed the hardcoded 30-turn cap in the Native Rust Agent; jobs run unbounded unless `max_turns` or `BURL_DEFAULT_MAX_TURNS` is explicitly set.
  - Removed hardcoded `max_turns` from starter templates and updated the New Job placeholder to `"Unlimited (optional)"`.
- [x] **Per-user job limits, fair-use queue & compute node user/queue assignments** *(v1.6.4)*
  - Added queue-aware `FairJobScheduler` with global, per-queue, and per-user concurrency caps (e.g., 50 running out of 2,000 submitted), optional per-user queue depth caps, and least-active + round-robin fair-use dispatch across users and queues.
  - Added `BURL_MAX_CONCURRENT_JOBS_PER_USER` / `BURL_MAX_QUEUED_JOBS_PER_USER`, live `GET/PUT /api/v1/settings/job-limits` API, and Settings UI controls.
  - Added dedicated queue and exclusive per-user compute node assignments (DB migration v15, `burl run --queue`, strict node access & visibility enforcement, and Compute Nodes / New Job UI).
- [x] **Move Timeline steer & checkpoint resume composers to the top of the Timeline** *(v1.6.4)*
  - Pinned the live Steering bar and Checkpoint Resume follow-up bar to the top of `renderTimelinePane` above the scrolling event stream so they're always immediately accessible.
- [x] **Sub-agent tool activity surfaced in Timeline & Audit Trail** *(v1.6.4)*
  - Native Rust Agent read-only sub-agents now emit per-tool-call `ToolCallStarted`/`ToolCallFinished` events tagged with the sub-agent's task (rendered indented with a "sub-agent" badge in the timeline) and record `subagent:<tool>` command rows (action summary, timings, exit code, redacted excerpt, jump-to-event link) in the tamper-evident audit ledger.
- [x] **WebIDE-first: Agent Chat, Edit & Retry, clearer Suggested Actions, robust model picker, clean stale-cookie handling** *(v1.6.4)*
  - Agent Chat IDE tab (`AgentChatPane`) with live transcript, approvals, steer/resume composer and "New Job from Chat" quick action.
  - Edit & Retry for finished/failed jobs (prefilled New Job form with prompt, agent, model, queue/tags, max turns/cost, guardrails).
  - Suggested Actions given a stronger amber visual treatment.
  - New Job model picker: "Server default" / configured default / live discovered models / custom free-text.
  - Stale session cookies auto-cleared with a re-login prompt.
