# Burl Fixes & Roadmap Tracker

## Bugs & Immediate Fixes
- [x] **Fix Rust agent model selector** — Native Rust Agent model picker populates and selects configured models reliably. *(Done — ready for v1.6.4)*
  - New Job model field is now a proper combo box: "Server default (auto)", the configured native default model (preselected + marked `● Configured default`), every live discovered model from configured providers, and a "Custom model…" free-text option.
  - The native runtime's configured default (`Settings → Runtimes`) is fetched alongside the model list and reliably preselected when a job starts fresh.
- [x] **Stale auth cookie issue** — handle expired/invalid session cookies cleanly (auto-clear and prompt re-login without stuck auth errors). *(Done — ready for v1.6.4)*
  - `authedFetch` dispatches a `burl:session-expired` event on any 401; the app auto-clears the session (raw `/api/v1/auth/logout` call so the cookie is cleared server-side), resets auth state, and re-prompts for sign-in with a clear "Your session expired" banner. Login succeeds → notice cleared.
- [x] **Make suggested actions clearer** — give them a more distinct color/contrast so they stand out clearly. *(Done — ready for v1.6.4)*
  - Suggested Actions header bar is now a gradient amber band with a bold uppercase label and a solid-contrast count badge, plus a stronger batch action bar (amber CTA buttons with shadows and larger type) and higher-contrast priority chips — it now reads as a distinct section instead of a faint footer strip.

## Web IDE & Interactive Workflow
- [x] **First-class interactive IDE + agent chat** — embed a live agent chat window directly inside the Web IDE so users can converse with an agent to plan, ask questions, make quick edits, and spin off small tasks/jobs without having to submit a standalone job first. *(Done — ready for v1.6.4)*
  - New **Agent Chat** IDE tab (`AgentChatPane`): conversation-style view of the selected job (agent messages as chat bubbles, user steering as right-aligned bubbles, approvals as actionable approve/deny cards, live stream status pill, collapsible tool-activity log, per-message "New Job from Chat" quick action).
  - Composer doubles as the steering/resume bar: steers active Native/ACP jobs and resumes checkpointed Native jobs, with errors surfaced in-place.
  - Chat is the default IDE tab; it also works in split view alongside the timeline.
- [x] **Edit & retry failed jobs** — allow editing a failed job's prompt, model, agent, queue/tags, or guardrails and re-running it cleanly. *(Done — ready for v1.6.4)*
  - New **Edit & Retry** button (IDE actions + command palette) pre-fills the New Job form with the failed/finished job's prompt, title, agent, model, project/task, repo branch, guardrails (max turns / max cost), runner tags and queue — then re-runs it as a fresh job.
- [x] **Flesh out the Web IDE experience** — support interactive coding/editing work inside Burl while longer agent jobs run in the background. *(Done — ready for v1.6.4)*
  - Live auto-refresh while a job runs: the file tree refreshes every 5s so files created by the running agent appear without manual reload; the open file re-reads every 4s and is silently reloaded when clean.
  - Unsaved-changes protection: if the running job changes the open file while you have unsaved edits, a banner offers a reload (your edits are never silently overwritten); switching jobs away with unsaved changes now prompts first (sidebar, palette jump, and desktop-notification click all go through the guard).
  - "Running" badge in the editor toolbar while the job is active.
- [x] **Define workspace location** — allow configuring custom workspace directory locations for jobs/projects. *(Done — ready for v1.6.4)*
  - New `Workspace Location` section in Settings → General (admin-only): configure a runtime-overridable default workspace directory for new jobs.
  - Backed by a persisted `workspace_location` setting via `GET/PUT /api/v1/settings/workspace` (readable by authenticated users; admin-only & audited on write). Validation: path must exist and be a directory, must be within the configured allowed roots when those are set; persisted in canonical form.
  - Job creation (single jobs and Arena comparisons) and workspace/repo/pipeline resolution now honor the configured workspace location; falling back to the startup-time CLI default otherwise.
  - The `default_repo_path` field reported in Server Info reflects the configured location.

## Model Providers & Gateways
- [ ] **Cloud LLM provider integrations** — built-in support for AWS Bedrock, Azure AI Foundry, and Google Vertex AI.
- [ ] **LiteLLM support** — first-class LiteLLM proxy integration and model discovery.

## Auth & Multi-Tenancy
- [ ] **Multi-user logins with per-user / per-team CLI workspaces** — isolated Antigravity, Claude, and Codex auth & workspace environments per user and per team.

## Compute, Containers & HPC
- [ ] **Podman-ception** — support running rootless Podman build/test sandboxes cleanly from within containerized / Podman-hosted Burl environments.
- [ ] **SLURM connector** — dispatch and monitor Burl jobs on HPC clusters via SLURM (`sbatch`/`squeue`/`scancel`).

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
