# Burl — Architecture & Implementation Plan

A Rust-based web IDE and control plane for long-running agentic coding jobs, designed to run on a single server or Kubernetes cluster and provide a unified view accessible from any device.

---

## Confirmed Stack & Decisions

- **Backend:** Rust (`axum`, `tokio`, `sqlx`, `rust-embed`)
- **Frontend:** TypeScript + React + Vite + Tailwind CSS (`npm`), bundled into the single Rust binary
- **Target External Agents:**
  - **Claude Code** (`claude`, stream-json / CLI)
  - **OpenCode** (`opencode`, CLI / ACP)
  - **Pi** (`pi`, CLI / JSON-stream)
  - **Antigravity** (`agy` / `antigravity`, CLI / ACP)
  - Plus generic custom shell/command presets (and a built-in Rust agent in Phase 2)
- **Execution Model:** Pluggable `JobRunner` trait — `LocalWorktreeRunner` first, `K8sPodRunner` in Phase 4

---

## 1. Core Design Principles

Building a web IDE specifically for *long-running* agentic tasks differs from a traditional cloud IDE in three ways:

1. **Decoupled Lifecycle:** Agent jobs outlive browser tabs, sleeping laptops, spotty mobile connections, and server restarts.
2. **Append-Only Event Log as Source of Truth:** Every job emits monotonically sequenced events (`seq: u64`) stored persistently. Any client on any device reconnects with `?after_seq=N` to replay missed state and transition seamlessly to live streaming with zero gaps.
3. **Single-Binary First, Cluster-Ready by Design:** Ships as a single Rust binary (with the TypeScript frontend embedded via `rust-embed` and SQLite WAL by default) for zero-friction deployment on a dev box or VPS, while abstracting execution behind a `JobRunner` trait so Kubernetes Pods drop in cleanly later.

---

## 2. System Architecture

```mermaid
flowchart TB
    subgraph Clients["Clients (Desktop / Tablet / Mobile)"]
        UI["Burl Web UI (React + TypeScript + Vite + Tailwind)"]
    end

    subgraph Server["burl-server (Single Rust Binary — Axum + Tokio)"]
        API["REST + WebSocket Gateway\n(Auth, Multiplexed Streams, Embedded Assets)"]
        MGR["Job Manager & Scheduler\n(State Machine, Cancel/Pause/Steer)"]
        BUS["Event Store & Live Fan-Out\n(SQLite WAL / Postgres + Broadcast Bus)"]

        subgraph Agents["Hybrid Agent Layer (burl-agent)"]
            CLI["External CLI / Stream Adapter\n(Claude Code, OpenCode, Pi, Antigravity, Custom)"]
            ACP["ACP JSON-RPC Adapter\n(Structured Plans & Tool Calls)"]
            NATIVE["Built-in Rust Agent\n(LLM Streaming + Worktree Tools)"]
        end

        subgraph Runners["Pluggable Execution Layer (trait JobRunner)"]
            LOCAL["LocalWorktreeRunner\n(git worktree + Process/PTY)"]
            K8S["K8sPodRunner (Phase 4)\n(kube-rs Pods/Jobs + Watch Reconciler)"]
        end
    end

    UI <-->|"HTTP / WS (?after_seq=N)"| API
    API <--> MGR
    API <--> BUS
    MGR --> Agents
    MGR --> Runners
    Agents --> BUS
    Runners --> BUS
```

---

## 3. Repository & Cargo Workspace Structure

```text
Burl/
├── Cargo.toml                  # Workspace root
├── crates/
│   ├── burl-core/              # Domain types, Job state machine, JobEvent schema, Runner/Agent/Store traits
│   ├── burl-store/             # sqlx persistence (SQLite WAL default; Postgres feature for HA K8s)
│   ├── burl-runner-local/      # LocalWorktreeRunner (git worktree isolation, portable-pty, process groups)
│   ├── burl-runner-k8s/        # (Phase 4) K8sPodRunner via kube-rs (Pod/Job specs, log/exec stream, reconciler)
│   ├── burl-agent/             # Hybrid adapters: Claude/OpenCode/Pi/Antigravity CLI, ACP client, native Rust agent
│   └── burl-server/            # Axum HTTP/WS server, auth middleware, rust-embed static serving, CLI binary
├── web/                        # React + TypeScript + Vite + Tailwind frontend (later xterm.js & CodeMirror/Monaco)
└── deploy/                     # Dockerfile, docker-compose, and (Phase 4) K8s manifests / Helm chart
```

---

## 4. Key Technical Building Blocks

### A. Job State Machine & Unified Event Model

Every job progresses through an explicit lifecycle:

`Queued` → `Provisioning` → `Running` ⇄ `WaitingForInput` / `Paused` → `Succeeded` | `Failed` | `Cancelled`

All agent and runner output is normalized into a single sequenced envelope:

```rust
pub struct JobEvent {
    pub job_id: Uuid,
    pub seq: u64,               // Monotonic per job; drives reconnectable replay
    pub ts: DateTime<Utc>,
    pub payload: EventPayload,  // StatusChanged, RawOutput, AgentMessage,
                                // ToolCallStarted, ToolCallFinished,
                                // DiffSummary, ApprovalRequested, SystemNotice
}
```

### B. Zero-Gap Reconnectable Streaming

When a browser (re)connects to `WS /api/v1/jobs/{id}/stream?after_seq=N`:

1. The server subscribes to the job's in-memory `tokio::sync::broadcast` channel **first** (preventing a race between DB read and live emission).
2. It streams persisted events with `seq > N` from `burl-store` in batches.
3. It drains the live broadcast channel, deduplicating any `seq` already sent, and continues streaming live.
4. A separate multiplexed dashboard socket (`WS /api/v1/stream`) pushes lightweight job status/heartbeat updates for the multi-job overview without streaming full logs for unopened jobs.

### C. Pluggable `JobRunner` Trait

Isolating infrastructure behind one trait keeps the control plane identical across laptops, servers, and Kubernetes:

```rust
#[async_trait]
pub trait JobRunner: Send + Sync {
    async fn provision(&self, spec: &RunSpec) -> Result<WorkspaceHandle>;
    async fn start(&self, handle: &WorkspaceHandle, cmd: LaunchSpec) -> Result<RunningProcess>;
    async fn cancel(&self, job_id: Uuid) -> Result<()>;
    async fn reconcile(&self) -> Result<Vec<RecoveredJob>>; // Re-attach after server restart
    async fn cleanup(&self, handle: &WorkspaceHandle) -> Result<()>;
}
```

- **`LocalWorktreeRunner`**: Maintains a bare/local mirror per repo and creates a dedicated `git worktree` per job so parallel agents never corrupt each other's files. Spawns jobs in isolated process groups (or PTYs) for clean cancellation.
- **`K8sPodRunner` (Phase 4)**: Translates `RunSpec` into a Kubernetes Pod/Job with resource quotas, git init-container or PVC workspace, and K8s `Secret` env injection. Uses a K8s Watch informer to recover in-flight jobs if `burl-server` restarts.

### D. Hybrid Agent Layer

- **External CLI Adapters (Configurable Presets):**
  - **Claude Code (`claude`)**: Headless prompt invocation with `--output-format stream-json` parsed into structured `AgentMessage` / `ToolCall*` events, with raw output fallback.
  - **OpenCode (`opencode`)**: Non-interactive CLI run mode / JSON event stream (and ACP support in Phase 2).
  - **Pi (`pi`)**: Non-interactive / JSON mode stream parsing into unified `JobEvent`s.
  - **Antigravity (`agy` / `antigravity`)**: CLI / ACP integration with auto-detected binary path.
  - **Custom Shell**: Arbitrary command/script runner for easy testing and custom workflows.
  - Each preset supports configurable binary paths, argument templates, model overrides, and environment profiles (so agents can run locally or inside K8s Pod images).
- **ACP Adapter (Phase 2)**: Connects to Agent Client Protocol–compatible agents (e.g., OpenCode, Antigravity, ACP bridges) over JSON-RPC for structured plans, diffs, and tool-approval prompts.
- **Built-in Rust Agent (`burl-agent::native`, Phase 2 → Phase 11)**: A production-grade coding loop in Rust (SSE streaming across Anthropic/OpenAI-compatible/Ollama APIs, retry & provider/model fallback, fast-model routing, automatic context compaction, parallel read-only tools + jailed `find_files`/`apply_patch`/`delete_file`/`git_status`/`git_diff`/`web_fetch`/`spawn_subagent`, `.burl/AGENTS.md` project instructions, and durable checkpoints) runnable both locally and inside hardened Kubernetes Pods via headless `burl worker`.

### E. Security Baseline

- Mandatory authentication (constant-time bearer token / Personal Access Tokens / `HttpOnly` session cookies / OIDC SSO, plus trusted-proxy header mode restricted by `--trusted-proxy-ips` for Tailscale / Cloudflare Access / OAuth2 Proxy) whenever binding beyond `127.0.0.1`.
- Same-origin `Host` + `Origin` + `Sec-Fetch-Site` guards protecting local dev mode and WebSocket handshakes against DNS rebinding and Cross-Site WebSocket Hijacking (CSWSH), paired with strict `Content-Security-Policy` and `X-Frame-Options: DENY` headers.
- Control-plane runtime secrets (`BURL_TOKEN`, `BURL_DATABASE_URL`, `BURL_OIDC_CLIENT_SECRET`, webhook secrets) and single-use worker tokens (`BURL_WORKER_TOKEN`) stripped from child agent/tool/PTY environments and redacted before persisting events, checkpoints, or firing outbound notifications.

---

## 5. Phased Roadmap

### Phase 1 — MVP: Core Engine & Multi-Job Streaming Dashboard

*Goal: Run multiple concurrent long-running jobs on a server and monitor them seamlessly across devices.*

- Scaffold the Cargo workspace (`burl-core`, `burl-store`, `burl-runner-local`, `burl-agent`, `burl-server`) and `web/` (React + TypeScript + Vite + Tailwind) bundled into a single binary via `rust-embed`.
- Implement SQLite WAL event store, job state machine, and zero-gap `after_seq` WebSocket streaming.
- Implement `LocalWorktreeRunner` (git worktree provisioning, process-group lifecycle, log capture, cleanup).
- Implement configurable External CLI adapters with built-in presets for **Claude Code**, **OpenCode**, **Pi**, **Antigravity**, and **Custom Shell** (with structured JSON-line parsing + raw stdout/stderr fallback and availability detection).
- Build the responsive **Multi-Job Dashboard**:
  - Live job list with status badges, agent badge, repo/branch, elapsed time, and quick filters.
  - "New Job" launcher (select repo, base branch, agent preset, prompt/task).
  - Virtualized live event/log viewer with auto-scroll, search, reconnect banner, and cancel/retry actions.
- Basic token auth + single-binary `burl serve` CLI.

### Phase 2 — Hybrid Agent Runtime (ACP + Native Rust Agent)

*Goal: Move beyond raw logs into structured, inspectable, steerable agent runs.*

- Add the **ACP JSON-RPC adapter** for structured tool calls, plans, and status updates (OpenCode, Antigravity, ACP-compatible agents).
- Build the **native Rust agent runner** (`burl-agent::native`) with provider-agnostic LLM streaming, worktree-jailed tools, token/cost tracking, and durable turn checkpoints.
- Upgrade the web timeline UI with collapsible tool-call cards, formatted markdown responses, and live progress/token telemetry.

### Phase 3 — Web IDE Experience & Human-in-the-Loop Controls

*Goal: Turn the dashboard into a true browser-based IDE for reviewing and guiding agent work.*

- Worktree file browser & Git API (`status`, `diff`, `commit`, `push`, branch cleanup).
- Desktop multi-pane IDE layout (gracefully collapsing to tabs on mobile/tablet):
  - Code viewer/editor (**CodeMirror 6** or **Monaco**) + side-by-side/unified Git diff viewer.
  - Attachable **xterm.js** web terminal backed by `portable-pty` (multi-client attach/detach + resize sync).
- Human-in-the-loop controls: pause/resume, inject mid-run steering instructions, and approve/deny flagged tool calls or plans.

### Phase 4 — Kubernetes Native & Multi-Machine Scale

*Goal: Production cluster deployment with strong isolation and high availability.*

- Implement `K8sPodRunner` via `kube-rs` (Pod/Job lifecycle, resource limits, secret mounts, log/exec streaming, and startup reconciliation).
- Add Postgres backend support in `burl-store` for stateless/HA `burl-server` replicas.
- Ship production `Dockerfile`, Helm chart / K8s manifests (RBAC, NetworkPolicies), and outbound notifications (webhooks / Slack / Web Push when a long-running job finishes or awaits approval).

### Phase 5 — Hardening, IDE Ergonomics & HA Polish

*Goal: Turn Burl into a battle-tested daily driver and production-grade multi-replica control plane.*

- **5A — Security & Guardrails (Completed + Hardened):**
  - Automatic secret redaction before persisting events, checkpoints, or firing notifications (regex patterns for Anthropic/OpenAI/GitHub/GitLab/Slack/AWS keys, Bearer/Basic headers, URL credentials, private keys, plus exact-match redaction of server runtime secrets).
  - Control-plane secret stripping (`BURL_TOKEN`, `BURL_DATABASE_URL`, webhook secrets), `Host`/`Origin` CSRF + DNS-rebinding + CSWSH protection, `--allowed-repo-roots` boundary enforcement, git/CLI flag-injection validation, and hardened K8s Pod `securityContext`.
  - Concurrency queue limit (`--max-concurrent-jobs` / `BURL_MAX_CONCURRENT_JOBS`) with cancellation-aware queueing, plus per-job turn and USD cost budgets (`max_turns`, `max_cost_usd`).
- **5B — Web IDE Ergonomics (Completed):**
  - Draggable split-pane divider + `localStorage` layout persistence (split ratio, sidebar state, active tabs).
  - Quick File Finder (`Cmd+P` / `Ctrl+P`) & Command Palette (`Cmd+K` / `Ctrl+K`).
  - One-click **Create PR** in `GitDiffPane` (`gh pr create`) + in-browser Settings / Notification test drawer and saved **Job Templates**.
- **5C — True HA & Kubernetes Parity (Completed):**
  - Kubernetes Pod `exec` terminal (`kube-rs` `pods.exec`) for interactive shells inside remote agent Pods.
  - PostgreSQL `LISTEN/NOTIFY` cross-replica live WebSocket fan-out without sticky sessions.
- **5D — Streaming UX for External CLIs (Completed):**
  - Coalesced live-updating assistant message bubble for `agy` / Claude / Pi token-by-token `text_delta` streams.

### Phase 6 — Production Reliability, Migrations & Full HA Parity

*Goal: Harden Burl's storage, multi-replica control plane, Kubernetes workspace parity, and operational lifecycle so multi-user scale builds on a rock-solid foundation.*

- **6A — Versioned Migrations & Cross-Replica Control Plane (Completed):**
  - Replaced ad-hoc `init_schema` DDL in `burl-store` with numbered, transactional schema migrations (SQLite & PostgreSQL, guarded by `pg_advisory_xact_lock`) tracked in `schema_migrations`, plus explicit `BEGIN IMMEDIATE` serialization in SQLite `append_event`.
  - Routed live control actions (`cancel`, `pause`, `unpause`, `steer`, `resolve_approval`) over a PostgreSQL `burl_control_commands` `LISTEN/NOTIFY` channel so HITL actions succeed regardless of which `burl-server` replica receives the HTTP request.
- **6B — Kubernetes IDE Parity & Operational Lifecycle (Completed):**
  - Closed the Kubernetes workspace parity gap for `Code` and `Diff & Git` panes on `k8s-pod` runners (via shared RWX PVC mounts in the Helm chart + `BURL_K8S_PVC_MOUNT_PATH` and non-TTY `pods/exec` workspace/git proxying fallback), plus startup Pod reconciliation & live log re-attachment.
  - Added real database connectivity checks to `/api/v1/health` (plus dedicated `/api/v1/health/live` and `/api/v1/health/ready` probes) and graceful `SIGTERM`/`SIGINT` shutdown draining HTTP/WS connections, closing PTYs, and cleanly marking interrupted local runs.
- **6C — Retention, Disk Hygiene & Observability (Completed):**
  - Added configurable job/event retention policies (`--max-job-age`, `--max-jobs`, `--gc-interval-secs`) and automatic garbage collection for orphaned git worktrees under `<data-dir>/worktrees/`.
  - Exposed Prometheus `/metrics` & `/api/v1/metrics` endpoints (active/queued/terminal jobs, cumulative tokens/USD cost, HTTP/rate-limit counters, connected WebSocket streams, runner errors, schema version) and configurable per-IP token-bucket HTTP rate limiting (`--rate-limit-rps`, `--rate-limit-burst`).

### Phase 7 — Daily-Driver IDE Ergonomics & CLI Client (Completed)

*Goal: Round out the end-to-end developer workflow in both the browser IDE and the terminal.*

- **7A — Burl CLI Client (`burl` Subcommands) (Completed):**
  - Extend the `burl` binary beyond `burl serve` with remote client commands (`burl run`, `burl ls`, `burl logs -f`, `burl cancel`, `burl attach`) speaking to the REST/WebSocket API via `BURL_URL` and `BURL_TOKEN` (ready for Phase 9 Personal Access Tokens).
- **7B — Web IDE Power Tools & Full Git Repo Management (Completed):**
  - Add workspace-wide text search (`Cmd/Ctrl+Shift+F`) and file management (**Create / Rename / Delete** files & folders) in `CodeExplorerPane`.
  - Add **Remote Git Cloning & Managed Repo Cache** (`<data-dir>/repos/`) in local mode so users can clone URLs from a dedicated **Clone Repository** UI or paste `https://`/`git@` URLs directly into `NewJobModal` (auto-clone/fetch + isolated `git worktree`), alongside a **Repository Picker** discovering repos under `--allowed-repo-roots`.
  - Add **Git Credential Management (HTTPS Tokens & SSH Keys)** in Settings for private repo clone/fetch/push/PR flows: encrypted-at-rest credentials (`BURL_ENCRYPTION_KEY`, or K8s Secret refs in cluster mode) injected ephemerally via `GIT_ASKPASS` / `GIT_SSH_COMMAND` (never persisted into `.git/config` or CLI args, and automatically registered with `SecretRedactor`).
  - Add **Model Providers & Agent Runtime Configuration** in the Settings drawer:
    - Configure/test **Ollama**, **LM Studio**, **vLLM**, **OpenAI-compatible**, and **Anthropic** endpoints (encrypted-at-rest API keys + `SecretRedactor` registration), plus live model discovery (`/api/tags` & `/v1/models`) powering a searchable **Model Picker** in `NewJobModal`.
    - In-browser configuration for external CLI runtimes (**OpenCode**, **Pi**, **Claude Code**, **Antigravity**, **ACP**): binary path overrides, default models, per-runtime environment variables (base URLs & encrypted provider keys), extra CLI flags, one-click runtime health checks, and a guided **OpenCode / Pi config editor** (read/validate/write `opencode.json` & Pi provider settings or sync them directly from Burl's configured local/cloud endpoints).
  - Expand `GitDiffPane` with per-file **stage/unstage**, **discard changes**, **branch switching**, **`git fetch`/`pull`**, and commit history (`git log`), plus one-click **Export Job Transcript** (Markdown / JSON download).
- **7C — Long-Run Performance & Browser Alerts (Completed):**
  - Virtualize `JobEventStream` (or add windowed event paging) so multi-hour runs with thousands of events stay smooth in desktop and mobile browsers.
  - Add opt-in browser **Desktop Notifications** and unread tab-title badges when background jobs complete or pause on an `ApprovalRequested` gate.

### Phase 8 — Agent Change & Command Audit Trail (Completed)

*Goal: Provide a durable, searchable, tamper-evident ledger of every file modified and every command executed by agents across local worktrees and Kubernetes Pods.*

- **8A — Structured File-Change & Command Audit Store (`burl-store` & Capture Pipeline) (Completed):**
  - Add versioned `job_file_changes` and `job_command_runs` tables in `burl-store` (SQLite & PostgreSQL migrations) linked to `job_id`, triggering `event_seq`, turn number, and timestamps—with all command strings, outputs, and diff patches scrubbed by `SecretRedactor` before persistence.
  - Record every command executed by agents (Native Rust `run_command`, ACP tool invocations, and parsed CLI tool-use streams from Claude Code, OpenCode, Pi, and Antigravity): command/arguments, working directory, start/end timestamps, duration, exit code, stdout/stderr excerpt, and HITL approval outcome (`auto` / `approved` / `denied`).
  - Record every file mutation (`created`, `modified`, `deleted`, `renamed`) with unified diff hunks, before/after SHA-256 content hashes, added/removed line counts, and attribution to the originating tool call or shell command (combining direct tool hooks with post-command/final `git status`/`git diff` reconciliation so indirect edits made by shell scripts are never missed).
- **8B — Audit Trail Explorer UI, Query APIs & Compliance Export (Completed):**
  - Add a dedicated **Audit Trail** tab (`AuditTrailPane`) in the Web IDE displaying filterable **Commands Executed** and **Files Changed** timelines per job, complete with expandable inline diffs, exit-code/duration badges, and jump-to-sequence links back into `JobEventStream`.
  - Expose per-job and cross-job audit endpoints (`GET /api/v1/jobs/{id}/audit`, `GET /api/v1/audit/commands`, `GET /api/v1/audit/changes`) supporting filters by repository, job, agent kind, file path glob, command substring, exit status, and time window.
  - Add tamper-evident SHA-256 hash chaining per job audit log, independent retention controls (so audit records survive worktree/Pod GC), one-click **JSON / JSONL / CSV** export, and optional webhook/SIEM streaming.
- **8C — Command & Path Policy Guardrails (Completed):**
  - Add configurable pre-execution policy rules (`allow`, `require_approval`, `deny`) matching shell command patterns and sensitive file paths (e.g. `.env*`, `.github/workflows/**`, destructive commands), automatically gating flagged actions via HITL approvals and recording every policy evaluation and decision in the audit trail.

### Phase 9 — Multi-User Identity, RBAC & Enterprise OIDC (Completed)

*Goal: Evolve Burl from a single-tenant control plane into a collaborative, auditable multi-user engineering platform while keeping single-user local dev frictionless.*

- **9A — Multi-User Identity, Sessions & Ownership Attribution (Completed):**
  - Added migration v6 (`users`, `sessions`, `api_tokens`, `audit_events`, `user_templates`, plus `created_by`, `created_by_name`, `visibility` on `jobs` and `actor_id`/`actor_name` on `job_command_runs`/`job_file_changes`) in `burl-store` (SQLite & PostgreSQL), `GET /api/v1/me`, `POST /api/v1/auth/token-login`, `POST /api/v1/auth/logout`, and `HttpOnly; SameSite=Lax` (`Secure` on HTTPS) `burl_session` cookies alongside scoped Personal Access Tokens (`burl_pat_...`) for CLI/CI.
  - Stamped actor identity across the lifecycle: `created_by` / `created_by_name` and `visibility` (`private` | `shared`) on `jobs`, actor attribution (`actor_id` / `actor_name`) on HITL actions (`ApprovalResolved`, `SteeringInjected`, `Paused`, Git commits/PRs) and Phase 8 audit records, and server-backed per-user saved **Job Templates** (`/api/v1/me/templates`).
  - Added user attribution badges, **All / Mine / Team** sidebar filters, live multi-user presence indicators (`PresenceTracker` WS frames + `/api/v1/jobs/{id}/presence`) on open job streams/terminals, per-user Git author (`GIT_AUTHOR_NAME` / `GIT_AUTHOR_EMAIL`) injection on worktree commits, and per-user scoped Git HTTPS/SSH credentials (`personal: true` vs Team Global).
- **9B — Role-Based Access Control (RBAC) & Scoped Permissions (Completed):**
  - Introduced built-in roles (`Admin`, `Operator`, `Developer`, `Approver`, `Viewer`) enforced centrally across Axum middleware, REST handlers, and WebSocket upgrade handlers:
    - **`Viewer`:** Read-only access to shared job timelines, code explorer, diffs, and audit trails (no job creation, file edits, steering, approvals, or PTY shell access).
    - **`Approver`:** `Viewer` + permission to resolve `ApprovalRequested` gates and pause/cancel runaway jobs without full host/PTY write access.
    - **`Developer`:** Launch/manage own jobs, edit worktree files, commit/push/create PRs, steer/approve own runs, and attach to own job terminals within permitted repository roots.
    - **`Operator` / `Admin`:** Manage all team jobs, global concurrency/cost budgets, allowed repository roots, notification webhooks, user role assignments, and audit logs.
  - Added append-only `audit_events` control-plane log (`GET /api/v1/audit/events`) recording logins, logouts, token creation/revocation, user creation & role changes, job launches/deletions, HITL approvals/steering/pauses, terminal attaches, and `git push`/`pr create` actions.
- **9C — OIDC / OAuth2 Single Sign-On (SSO) (Completed):**
  - Implemented standards-based OpenID Connect Authorization Code Flow with PKCE (`S256`) supporting Okta, Google Workspace, GitHub/GitLab Enterprise, Keycloak, and Microsoft Entra ID (`--oidc-issuer-url`, `--oidc-client-id`, `--oidc-client-secret`, `--oidc-redirect-url`, `--oidc-provider-name`, `--oidc-scopes`, `--session-ttl`).
  - Automatic OIDC Discovery (`/.well-known/openid-configuration`) + JWKS RS256/RS384/RS512/ES256/ES384 signature verification via `ring`, Just-In-Time (JIT) user provisioning on first login, and configurable OIDC `groups` / `roles` claim mapping onto Burl RBAC roles (`--oidc-group-claim`, `--oidc-admin-group`, `--oidc-operator-group`, `--oidc-developer-group`, `--oidc-approver-group`, `--oidc-viewer-group`, `--oidc-default-role`).
  - Built-in Web UI login gate ("Sign in with SSO" + cookie-backed token login), top-bar User Profile menu with Sign Out, self-service **API Tokens** PAT management tab, and Admin **Team & Audit** drawer tab while preserving zero-config loopback mode and `--trusted-auth-header` compatibility.

### Phase 10 — Job Pipelines (DAGs), Artifacts & RAG / Knowledge Workflows (Completed)

*Goal: Compose individual agent and container jobs into repeatable, triggerable multi-stage pipelines (coding workflows, document ingestion, RAG indexing & evals) while keeping Burl focused as a clean orchestrator.*

- **10A — Multi-Stage Job Pipelines (DAG Engine) (Completed):**
  - Added migration v7 (`pipelines`, `pipeline_runs`, `pipeline_steps`, `pipeline_artifacts`) in `burl-store` (SQLite & PostgreSQL), core YAML/JSON DAG domain & cycle-checked Kahn's topological layering (`burl-core::pipeline`), `PipelineManager` parallel fan-out/fan-in coordinator with conditional edges (`on_success` / `on_failure` / `always`), per-stage retries, per-step Kubernetes container image & CPU/memory resource overrides (`burl-runner-k8s`), and standalone **Approval Gate** stages (`POST /api/v1/pipeline-runs/{run_id}/steps/{step_key}/approve`).
  - Added declarative repo-checked YAML import (`.burl/pipelines/*.yaml` via `POST /api/v1/pipelines/import`), prompt template interpolation (`{{inputs.*}}`, `{{steps.*.outputs.*}}`, `{{run_id}}`, `{{trigger.payload}}`), and a top-level **Jobs | Pipelines** Web UI workspace (`PipelinesPane`) featuring a live interactive **DAG Graph View** with SVG Bezier dependency edges, inline Approval Gate controls, Step Inspector, and one-click jump to any stage's Job Timeline / Diff / Code / Terminal.
- **10B — Artifacts, Shared Volumes & Triggers (Completed):**
  - Implemented `ArtifactStore` (`crates/burl-server/src/artifacts.rs`) supporting local disk (`<data-dir>/artifacts`), Kubernetes RWX PVC subPath mounting (`/burl-artifacts` -> `artifacts/<run_id>`), and S3-compatible object storage with native AWS SigV4 signing (`--artifacts-dir`, `--s3-bucket`, `--s3-endpoint`, `--s3-region`, `--s3-prefix`, `--s3-access-key`, `--s3-secret-key`), automatically staging upstream artifacts (`$BURL_INPUT_ARTIFACTS_DIR`) and harvesting secret-redacted structured JSON outputs (`$BURL_STEP_OUTPUT_FILE`) and file artifacts (`$BURL_ARTIFACT_DIR`, `output_artifacts`) with authenticated download (`GET /api/v1/artifacts/{id}/download`).
  - Added zero-dependency 5-field UTC **cron scheduler** (`CronSchedule` + background 30s tick loop) and constant-time HMAC-SHA256 signed **inbound webhook triggers** (`POST /api/v1/webhooks/pipelines/{id}` verifying `X-Hub-Signature-256` / `X-Burl-Signature-256` + one-time secret reveal & rotation).
- **10C — RAG / Knowledge Integration & MCP Wiring (Completed):**
  - Added encrypted-at-rest **MCP Server** (`stdio`, `sse`, `streamable_http`) and **Knowledge Source** (`pgvector`, `qdrant`, `weaviate`, `docs_mcp`, `http_search`, `local_docs`) management, live connection health tests, automatic runtime env wiring (`BURL_MCP_SERVERS_JSON`, `BURL_KNOWLEDGE_SOURCES_JSON`, per-source env vars), and a dedicated **Settings → MCP & RAG** UI tab (`KnowledgeAndMcpTab`).
  - Shipped 3 built-in starter pipeline templates (`GET /api/v1/pipelines/templates`): **RAG: Document Ingestion → Chunk & Embed → Retrieval Eval**, **Issue-to-PR (Plan → Code → Test → Approve → PR)**, and **Scheduled Repo Maintenance**.

### Phase 11 — First-Class Native Burl Agent & Containerized K8s Worker (Completed)

*Goal: Elevate Burl's built-in Native Rust Agent into a self-sufficient, production-grade coding agent that runs natively inside Kubernetes Pods as well as locally—removing any hard dependency on external CLI utilities.*

- **11A — Containerized Native Agent Worker (`burl worker`) for Kubernetes (Completed):**
  - Added headless `burl worker` subcommand (`crates/burl-server/src/worker.rs`) and `burl-agent::worker_protocol` (`ServerToWorker` / `WorkerToServer` frames), packaged into a self-contained multi-stage Rust image in `deploy/Dockerfile.agent` (`ENTRYPOINT ["/usr/local/bin/burl", "worker"]`, non-root UID 10001, zero Node/Python CLI dependencies).
  - Mounted an authenticated single-use WebSocket bridge (`WS /api/v1/worker/jobs/{id}/bridge`, verified with constant-time SHA-256 bearer auth prior to upgrade, registered with `SecretRedactor`, and stripped from worker & child command environments) enabling `AgentKind::Native` inside `K8sPodRunner` Pods (plus optional local `BURL_NATIVE_WORKER_MODE=subprocess`) with full **HITL pause/unpause, live mid-run steering, interactive tool approval gates, audit capture forwarding, and durable turn checkpoints**—paired with `--control-plane-url` / `BURL_CONTROL_PLANE_URL` and Helm `NetworkPolicy` control-plane egress rules.
- **11B — Production-Grade Native Agent Capabilities (Completed):**
  - Upgraded `burl-agent::native` with live **SSE token-by-token streaming** (`EventPayload::AgentMessageDelta` across Anthropic, OpenAI-compatible, and Ollama endpoints with automatic non-streaming JSON fallback), **parallel read-only tool execution** via `tokio::task::JoinSet` (keeping mutating/policy-gated tools sequentially audited), and **automatic context-window compaction** (`BURL_NATIVE_COMPACT_TOKENS`, safe non-tool cut boundaries, fast-provider summarization with deterministic fallback).
  - Expanded the jailed built-in toolset (`find_files` globbing, atomic multi-hunk & unified-diff `apply_patch`, `delete_file`, `git_status`, `git_diff`, policy-gated SSRF-protected `web_fetch`), and added automatic project instruction loading (`.burl/AGENTS.md` / `AGENTS.md` / `CLAUDE.md`) plus system prompt profiles (`default`, `reviewer`, `researcher`, `minimal` via `BURL_AGENT_PROFILE` / `BURL_NATIVE_SYSTEM_PROMPT`).
- **11C — Resilient Model Routing & Native Sub-Agents (Completed):**
  - Added exponential-backoff retries honoring `Retry-After` on `408`/`429`/`5xx`/transient network errors, automatic **provider/model fallback** (`BURL_LLM_FALLBACK_MODELS` + secondary Settings UI Model Providers), and role-based **fast-model routing** (`BURL_LLM_FAST_MODEL` for compaction & sub-agents), exposed in **Settings → CLI Runtimes → Native Rust**.
  - Added native **sub-agent delegation** (`spawn_subagent` tool) running isolated depth-1 read-only research/verification loops routed to the fast model with parent cancellation propagation and automatic token/cost telemetry rollup into the parent job.

### Phase 12 — Native Forgejo / Gitea / GitHub / GitLab Integrations (Completed)

*Goal: Deliver first-class Git-forge PR creation, issue/PR bot triggers, and CI auto-remediation directly over REST APIs—removing any hard dependency on the `gh` CLI and making self-hosted Forgejo/Gitea a peer of GitHub and GitLab.*

- **12A — Direct REST API PR / MR Creation & Forge Detection (Completed):**
  - Added `crates/burl-server/src/forge.rs` with `ForgeKind` (`forgejo`, `github`, `gitlab`) and `parse_git_remote` supporting HTTPS, HTTP, `ssh://` (including non-standard SSH ports such as `:2022`), SCP `git@host:owner/repo.git`, and nested GitLab group paths.
  - Added host-scoped HTTPS Personal Access Token resolution in `SettingsService::resolve_git_token_for_host` (preferring personal user credentials over global team credentials) and upgraded `POST /api/v1/jobs/{id}/git/pr` to create PRs/MRs directly via Forgejo/Gitea (`/api/v1/repos/{owner}/{repo}/pulls`), GitHub (`/repos/{owner}/{repo}/pulls`), and GitLab (`/api/v4/projects/{id}/merge_requests`), keeping `gh` CLI as a GitHub fallback when no token is stored.
  - Added `GET /api/v1/jobs/{id}/git/forge` and updated `GitDiffPane.tsx` with a live Forge badge, API token readiness indicator, auto-populated default base branch, and manual Forge provider override selector.
- **12B — Inbound Forge Webhooks, Bot Triggers & Automated Comment-Back (Completed):**
  - Added AES-256-GCM encrypted Forge webhook integration storage & CRUD APIs (`/api/v1/forge/integrations`, secret rotation `/api/v1/forge/integrations/{id}/rotate`) and public inbound webhook endpoint `POST /api/v1/webhooks/forge/{id}` with constant-time verification of Forgejo/Gitea (`X-Forgejo-Signature` / `X-Gitea-Signature`), GitHub (`X-Hub-Signature-256`), and GitLab (`X-Gitlab-Token`) signatures.
  - Implemented `@burl` issue/PR comment mention triggers (with `<!-- burl-bot -->` marker loop prevention), issue label triggers, and failed CI workflow/pipeline auto-remediation triggers (`workflow_run` / `Pipeline Hook`), plus automatic start and completion summary comment-back via `post_issue_comment`.
  - Added **Settings → Forge Bots** (`ForgeIntegrationsTab.tsx`) for managing Forgejo/GitHub/GitLab webhook integrations, one-time secret reveal, and secret rotation.

### Phase 13 — Pluggable Agent Runtime Architecture (Completed)

*Goal: Keep Burl's core built-in runtimes (`native`, `claude-code`, `opencode`, `pi`, `antigravity`, `acp`, `custom-shell`) first-class while allowing users and teams to drop in any external CLI or ACP coding agent declaratively—without modifying or recompiling Burl.*

- **13A — Declarative Runtime Plugin Schema & Unified Runtime Abstraction (Completed):**
  - Added `crates/burl-core/src/plugin.rs` defining `RuntimePluginDef`, `RuntimePluginPublic`, `RuntimePluginProtocol` (`stream-json` | `acp` | `plain-text`), `StreamJsonMapping`, validation helpers, and 5 starter manifests (**OpenAI Codex CLI**, **Gemini CLI**, **Aider**, **Goose**, **Custom ACP Agent**).
  - Added `AgentKind::Plugin` and `runtime_plugin_id` across `Job`, `CreateJobRequest`, `PipelineStepDef`, and SQLite/PostgreSQL schema migration **v8** (`0008_runtime_plugins`).
  - Added `crates/burl-agent/src/plugin.rs` with discrete argv template rendering (`{{prompt}}`, `{{model}}`, `{{workspace}}`, `{{max_turns}}`, `{{branch}}` with flag-injection guards and `CONTROL_PLANE_SECRET_ENVS` stripping), ACP plugin argument rendering, and dot-path `StreamJsonMapping` + built-in JSON fallback output parsing.
  - Wired plugin execution into `JobManager` (supporting CLI `stream-json`/`plain-text` jobs, ACP plugin jobs with HITL approvals & steering, per-plugin `k8s_image` overrides via `BURL_K8S_STEP_IMAGE`, job retries, and K8s re-attachment) and added `burl run --plugin <id>` to the CLI.
- **13B — Plugin Discovery, Community Starter Catalog & Management UI (Completed):**
  - Added `SettingsService` plugin management (`NS_RUNTIME_PLUGINS` with AES-256-GCM encrypted secret env vars registered in `SecretRedactor`), drop-in YAML/JSON discovery from `<data-dir>/plugins/runtimes/` and repo-local `.burl/runtimes/`, plus `/api/v1/settings/runtime-plugins` CRUD, `/test` binary probe, and live `/api/v1/agents` inclusion.
  - Added **Settings → Plugins** (`RuntimePluginsTab.tsx`) with one-click starter catalog installs, form & raw YAML/JSON manifest editor, encrypted secret env var management, live binary test probe, and seamless integration into `NewJobModal.tsx` and job badges.

### Phase 14 — Interactive Diff Review & Turn Checkpoint Time-Travel (Completed)

*Goal: Make human-in-the-loop code review and iterative steering feel as fluid as reviewing a Pull Request with instant rollback.*

- **14A — Inline Diff Review Comments → Structured Agent Steering (Completed):**
  - Enhanced `GitDiffPane.tsx` with per-file diff tracking and line-level inline comment composers in both **Unified** and **Split** diff views (`file`, `line`, `side`, `codeLine`, `note`), inline edit/delete cards, per-file comment count badges in the changed-files sidebar, and a **Review Queue** bar with optional summary, **Copy MD**, and one-click **Steer Agent** / **Resume With Review** actions wired to `api.steerJob` (active Native/ACP/ACP-plugin jobs) and `api.resumeJob` (checkpointed Native jobs).
- **14B — Turn Git Snapshots & Checkpoint Rewind (Completed):**
  - Added schema migration **v9** (`0009_turn_checkpoints` creating `job_turn_checkpoints` across SQLite & PostgreSQL), `TurnCheckpointInfo` / `RewindJobRequest` in `burl-core`, and store CRUD (`save_turn_checkpoint`, `list_turn_checkpoints`, `get_turn_checkpoint`, `truncate_turn_checkpoints_after`).
  - Added non-invasive temporary-index git tree snapshotting & restoration (`capture_git_snapshot_local` / `_remote`, `restore_git_snapshot_local` / `_remote` in `crates/burl-server/src/workspace.rs`, pinned under `refs/burl/snapshots/<job_id>/turn-<turn>` so `git gc` never prunes them without touching user index/HEAD/branches), wired automatically into `JobManager` on every Native turn checkpoint across local worktrees, shared K8s RWX PVCs, and remote Pod exec.
  - Added `GET /api/v1/jobs/{id}/checkpoints` and `POST /api/v1/jobs/{id}/rewind` (with `job.rewound` control-plane audit logging, telemetry rewind, optional workspace file restoration, and optional immediate branch-with-prompt resume) plus the **Checkpoints** time-travel bar and per-turn **Rewind to TN** controls in `JobEventStream.tsx` with automatic `GitDiffPane` refresh.

### Phase 15 — Live App Preview Proxy (Per-Job Port Forwarding) (Completed)

*Goal: Let developers inspect web apps, APIs, and dev servers spun up by agents inside worktrees or Kubernetes Pods directly from any desktop or mobile browser.*

- **15A — Authenticated Per-Job HTTP & WebSocket Reverse Proxy (Completed):**
  - Extended `JobRunner` (`burl-core`) with `DetectedPort`, `PreviewEndpoint`, `preview_endpoint(job_id)` (loopback for local worktrees; authoritative Kubernetes Running Pod IP lookup in `K8sPodRunner`), and `active_pid(job_id)` in `LocalWorktreeRunner`, plus `PtyManager::session_pid(job_id)` for embedded terminal PID tree tracking.
  - Added `crates/burl-server/src/preview.rs` with `PreviewPolicy` (`--preview-allow-ports`, `--disable-preview`, control-plane self-loop protection, privileged & infrastructure port blocks, and cloud-metadata/loopback Pod IP SSRF rejection), listening TCP port detection (`lsof` + `/proc/net/tcp{,6}` + `ps` descendant PID tagging for `job_process` / `terminal_pty` / `pod` / `localhost`), HTTP reverse proxying (stripping `burl_session` / auth headers, rewriting HTML root paths, `Location` redirects, and `Set-Cookie` scopes), and bidirectional WebSocket HMR proxying preserving `Sec-WebSocket-Protocol`.
  - Mounted `GET /api/v1/jobs/{id}/ports` and `ANY /api/v1/jobs/{id}/preview/{port}[/{*path}]` behind RBAC (`load_job_for_view`), updated `security_headers_middleware` with `SAMEORIGIN` / `frame-ancestors 'self'` for preview routes, and added a `Referer`-based preview iframe isolation guard in `origin_and_host_guard` blocking previewed apps from reaching Burl's control-plane APIs.
- **15B — Embedded Browser IDE Preview Tab (Completed):**
  - Added `PreviewPane.tsx` and wired the **Preview** tab into `App.tsx` (full view, split view alongside Timeline, and Command Palette) with automatic & on-demand port scanning, detected port chips (`job`/`pty`/`pod`/`local`), manual port entry, URL path bar, reload, open-in-new-tab, and Desktop / Tablet (`768×1024`) / Mobile (`390×844`) responsive viewport toggles.

### Phase 16 — Docker & Podman Container Runner (`burl-runner-container`) (Completed)

*Goal: Provide lightweight, hardened OCI container isolation (including rootless, daemonless Podman) for single-server, workstation, and homelab deployments without requiring a full Kubernetes cluster.*

- **16A — `burl-runner-container` Crate (Docker & Podman Engines) & Hardened Lifecycle (Completed):**
  - Added workspace crate `crates/burl-runner-container` implementing `ContainerRunner` (`ContainerEngine::Docker` & `ContainerEngine::Podman`, `ContainerRunnerConfig`) behind `JobRunner`, wired into `burl serve` via `--runner docker` and `--runner podman` plus `--container-image`, `--container-cli` (e.g. `nerdctl`), `--container-network`, `--container-memory`, `--container-cpus`, `--container-pids-limit`, `--container-selinux-relabel` (`Z`/`z`), and `--podman-no-userns-keep-id`.
  - **Hardened OCI defaults:** `--init`, `--cap-drop=ALL`, `--security-opt=no-new-privileges`, configurable `--memory`/`--cpus`/`--pids-limit`/`--network`, `CONTROL_PLANE_SECRET_ENVS` stripping, secret-safe `-e KEY` env passing (keeping secret values out of host `ps` argv), host git worktree provisioning via embedded `LocalWorktreeRunner` mounted at `/workspace` (with matching parent `.git` mount for worktree git operations and optional `/artifacts` mount), `burl.managed-by`/`burl.job_id`/`burl.engine` container labels, startup CLI verification (`verify_cli`), container reconciliation/re-attachment (`reconcile` + `attach_running`), and periodic orphan container GC (`gc_orphaned_containers`).
  - **First-class rootless Podman support:** daemonless execution without a root daemon socket, automatic `--userns=keep-id` host UID/GID preservation, optional SELinux `:Z`/`:z` bind-mount relabeling, and automatic loopback control-plane URL rewriting to `host.containers.internal` (Podman) / `host.docker.internal` (Docker with `--add-host=host.docker.internal:host-gateway`).
- **16B — Interactive Container PTY (`exec`), Preview Routing & Containerized `burl worker` Support (Completed):**
  - Implemented interactive `open_terminal` (`portable-pty` wrapping `<cli> exec -it` with automatic host worktree PTY fallback when containers have exited), non-TTY `exec_command` (`<cli> exec -i`), and `preview_endpoint` (container bridge IP inspection with loopback fallback) so `Code`, `Diff & Git`, `Terminal`, `Preview`, and Turn Git Snapshots work seamlessly across Docker and Podman.
  - Updated `JobManager` (`is_containerized_runner()`) so Native Rust Agent jobs run headless `burl worker` inside Docker/Podman containers over the authenticated WS bridge with full HITL pause/steer/approval/checkpoint parity, updated `TerminalPane.tsx` and `PreviewPane.tsx` runner labels, and added unit tests covering hardened Docker args, rootless Podman flags, loopback bridge rewriting, and container reconciliation/IP parsing.

### Phase 17 — Live MCP Tool Execution & LSP Code Intelligence (Completed)

*Goal: Turn configured MCP servers into live callable tools for the Native Rust Agent and bring compiler-grade code intelligence to both CodeMirror 6 and the agent.*

- **17A — Native Rust MCP Client in `burl-agent` (Completed):**
  - Added `McpServerRuntimeConfig` to `burl-core` and implemented a full MCP JSON-RPC 2.0 client in `crates/burl-agent/src/mcp.rs` (`McpClientManager`, `StdioTransport`, `StreamableHttpTransport`, `LegacySseTransport`) supporting `initialize`, `notifications/initialized`, cursor-paginated `tools/list`, and `tools/call` with `Mcp-Session-Id` tracking, SSE/JSON response parsing, secret env stripping, and sanitized unique tool names (`mcp__<server>__<tool>`).
  - Wired `SettingsService::resolve_enabled_mcp_servers` into `JobManager` and `ServerToWorker::Init` (`burl worker`) so enabled MCP servers connect automatically at the start of every Native Rust Agent run (local, Docker/Podman, or K8s), upgraded `test_mcp_server` to run a real live MCP handshake + tool discovery probe, and routed all MCP tool calls through the Phase 8 policy guardrail (`mcp:<server>:<tool>`), HITL approval gates, and `AuditCommandCapture` audit trail.
- **17B — WebSocket LSP Bridge & Agent Diagnostics Tool (Completed):**
  - Added `crates/burl-agent/src/diagnostics.rs` and exposed read-only `get_diagnostics` to the Native Rust Agent (and sub-agents), auto-detecting and running `cargo check --message-format=json`, `tsc --noEmit`, `pyright` / `ruff` / `py_compile`, and `go vet` with structured error/warning reporting.
  - Added per-workspace WebSocket LSP proxy in `crates/burl-server/src/lsp.rs` (`GET /api/v1/jobs/{id}/lsp/status` and `GET /api/v1/jobs/{id}/lsp/{language}`) bridging `rust-analyzer`, `typescript-language-server`, `pyright-langserver`/`basedpyright`/`pylsp`, and `gopls` with exact `Content-Length` framing, control-plane secret scrubbing, and bidirectional `file:///workspace` virtual URI rewriting (with traversal guards).
  - Added `web/src/lsp.ts` and wired CodeMirror 6 (`CodeExplorerPane.tsx`) with live `@codemirror/lint` inline diagnostics & gutter markers, a clickable bottom Problems drawer, hover tooltips (`textDocument/hover`), and `F12` / `⌘-Click` Go to Definition (`textDocument/definition`).

### Phase 18 — Parallel "Best-of-N" / Model Arena Runs (Completed)

*Goal: Evaluate multiple models or runtimes head-to-head on the same task in isolated worktrees and merge the best result with one click.*

- **18A — Multi-Variant Comparison Orchestrator (Completed):**
  - Added `comparison_id` on `Job` plus `ComparisonVariantSpec`, `CreateComparisonRequest`, `JobComparison`, `ComparisonVariantSummary`, `ComparisonDetail`, and `PromoteWinnerRequest` in `burl-core`.
  - Added schema migration **v10** (`0010_job_comparisons` creating `job_comparisons`, `jobs.comparison_id`, and indexes across SQLite & PostgreSQL) and full CRUD in `crates/burl-store/src/comparisons.rs` + `list_jobs_for_comparison`.
  - Implemented `JobManager::create_comparison`, `list_comparisons`, `get_comparison`, `promote_comparison_winner`, and `delete_comparison` in `crates/burl-server/src/manager.rs` (pre-validating 2–4 variants across built-in agents & runtime plugins, launching concurrent isolated worktrees/containers/Pods, aggregating live local `git status`/`git diff --numstat` & audit command exit stats, cancelling active losers and optionally deleting losing worktrees/jobs on promotion) and mounted `GET/POST /api/v1/comparisons`, `GET/DELETE /api/v1/comparisons/{id}`, and `POST /api/v1/comparisons/{id}/promote` in `crates/burl-server/src/api.rs` with RBAC enforcement and control-plane audit logging.
- **18B — Side-by-Side Comparison View & Winner Promotion (Completed):**
  - Added `web/src/components/ArenaPane.tsx` and wired the top-level **Arena** workspace mode (`?view=arena`, header nav pill, and Command Palette entry) into `web/src/App.tsx`, featuring a 2–4 variant composer with quick presets & discovered model autocomplete, live side-by-side variant cards (status, diff `+N/-M` & changed files, command pass/fail & exit code, turns, duration, tokens & USD cost, expandable inline unified diff preview, jump to IDE/Diff), auto-polling while active, and one-click **Keep Winner** with optional losing worktree cleanup.

### Phase 19 — Cost, Usage & Agent Analytics Dashboard (Completed)

*Goal: Give individuals and engineering leads clear visibility and guardrails over agent spend, token consumption, and run reliability.*

- **19A — Aggregated Analytics Queries & Spend Caps (Completed):**
  - Added `SpendLimitsConfig`, `MonthlySpendStatus`, `UsageTotals`, `DailyUsagePoint`, `UsageBreakdownRow`, `UsageAnalyticsBuckets`, `UsageAnalyticsResponse`, and `utc_month_start` in `crates/burl-core/src/analytics.rs`.
  - Added SQLite & PostgreSQL usage aggregation (`query_usage_analytics`) and direct SQL monthly spend summation (`monthly_spend_totals`) in `crates/burl-store/src/analytics.rs` respecting private job RBAC visibility and slicing spend, tokens, job counts, average duration, and success rate across continuous daily buckets, users, repositories, agents/plugins, and models.
  - Added persistent spend limit configuration in `SettingsService` (`NS_SPEND_LIMITS`), pre-launch enforcement in `JobManager::enforce_monthly_spend_limits` (gating both `create_and_start_job_internal` and `create_comparison` when global or per-user monthly USD caps are reached), and REST endpoints `GET /api/v1/analytics/usage`, `GET /api/v1/analytics/usage/export` (CSV), and `GET/PUT /api/v1/settings/spend-limits` (with admin RBAC & `settings.spend_limits_updated` audit events).
- **19B — Analytics Dashboard UI (Completed):**
  - Added `web/src/components/AnalyticsPane.tsx` and wired the top-level **Analytics** workspace mode (`?view=analytics`, header nav pill, and Command Palette entry) into `web/src/App.tsx`, featuring `7d`/`30d`/`90d`/`180d` time-range selectors, KPI summary cards, interactive daily Spend/Jobs/Tokens trend bar chart with hover inspection, clickable drill-down breakdown tables (Model, Agent/Plugin, Repository, User), live monthly USD budget progress bars with admin Spend Caps configuration, and one-click CSV export.

### Phase 20 — PWA & Mobile Web Push Notifications (Completed)

*Goal: Make monitoring long-running jobs and resolving HITL Approval Gates effortless from a locked phone or tablet.*

- **20A — Installable Progressive Web App (PWA) (Completed):**
  - Upgraded `web/public/site.webmanifest` (standalone + window-controls-overlay display, `any` & `maskable` icons, and Jobs/Arena/Pipelines/Analytics shortcuts) and `web/index.html` (mobile `viewport-fit=cover` and iOS/Android standalone web-app meta tags).
  - Added `web/public/sw.js` (network-first app-shell caching with offline fallback, cache-first hashed `/assets/*`, strict `/api/*` bypass, `push` notification renderer, and `notificationclick` window-focus/deep-link routing), updated `crates/burl-server/src/assets.rs` with `Service-Worker-Allowed: /`, `application/manifest+json`, and `no-cache` headers for `sw.js`/`site.webmanifest`, and added `web/src/pwa.ts` (SW registration, `beforeinstallprompt` capture, and PushManager helpers).
- **20B — VAPID Web Push Subscriptions & Approval Deep-Links (Completed):**
  - Added Web Push DTOs in `crates/burl-core/src/webpush.rs` and implemented a pure-`ring` RFC 8292 (VAPID ES256 JWT) & RFC 8291 / RFC 8188 (`aes128gcm` P-256 ECDH + HKDF-SHA256 + AES-128-GCM) push engine in `crates/burl-server/src/webpush.rs` with auto-generated AES-256-GCM-encrypted VAPID P-256 keys and encrypted per-user push subscriptions in `settings_records` (shared across SQLite & PostgreSQL HA clusters), SSRF endpoint validation, automatic `404`/`410` stale subscription pruning, and unit tests proving ES256 JWT verification & `aes128gcm` round-trip decryption.
  - Wired `WebPushService` into `Notifier` (`crates/burl-server/src/notify.rs`) to dispatch native Web Push notifications on job completion, failure, and high-urgency **Approval Gates** (`/?job=<id>&approval=<request_id>`), mounted `GET/POST /api/v1/me/push-subscriptions`, `DELETE /api/v1/me/push-subscriptions/{id}`, and `POST /api/v1/me/push-subscriptions/test` in `crates/burl-server/src/api.rs`, added `WebPushAndPwaSection.tsx` inside `SettingsDrawer.tsx`, and wired Service Worker `burl:navigate` deep-link handling in `App.tsx`.
