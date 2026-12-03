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
- **Built-in Rust Agent (`burl-agent::native`, Phase 2)**: A minimal, dependency-light coding loop in Rust (streaming Anthropic/OpenAI-compatible HTTP APIs + worktree-scoped tools: `read`, `edit`, `search`, `exec`) with persisted message history so jobs can pause, resume, or recover across restarts.

### E. Security Baseline

- Mandatory authentication (constant-time bearer token / session cookie, plus trusted-proxy header mode restricted by `--trusted-proxy-ips` for Tailscale / Cloudflare Access / OAuth2 Proxy) whenever binding beyond `127.0.0.1`.
- Same-origin `Host` + `Origin` + `Sec-Fetch-Site` guards protecting local dev mode and WebSocket handshakes against DNS rebinding and Cross-Site WebSocket Hijacking (CSWSH), paired with strict `Content-Security-Policy` and `X-Frame-Options: DENY` headers.
- Control-plane runtime secrets (`BURL_TOKEN`, `BURL_DATABASE_URL`, webhook secrets) stripped from child agent/PTY environments and redacted before persisting events, checkpoints, or firing outbound notifications.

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
- **5C — True HA & Kubernetes Parity:**
  - Kubernetes Pod `exec` terminal (`kube-rs` `pods.exec`) for interactive shells inside remote agent Pods.
  - PostgreSQL `LISTEN/NOTIFY` cross-replica live WebSocket fan-out without sticky sessions.
- **5D — Streaming UX for External CLIs:**
  - Coalesced live-updating assistant message bubble for `agy` / Claude token-by-token `text_delta` streams.

### Phase 6 — Multi-User Identity, RBAC & Enterprise OIDC

*Goal: Evolve Burl from a single-tenant control plane into a collaborative, auditable multi-user engineering platform while keeping single-user local dev frictionless.*

- **6A — Multi-User Identity, Sessions & Ownership Attribution:**
  - Add `users`, `sessions`, and `api_tokens` tables in `burl-store` (SQLite & PostgreSQL migrations) plus `GET /api/v1/me` and `HttpOnly; SameSite=Lax; Secure` session cookies (replacing URL `?token=` query params for browser WebSockets while retaining personal API bearer tokens for CLI/automation).
  - Stamp actor identity across the lifecycle: `created_by` and `visibility` (`private` | `shared`) on `jobs`, actor attribution (`actor_id` / `actor_name`) on HITL actions (`ApprovalResolved`, `SteeringInjected`, `Paused`, Git commits/PRs), and server-backed per-user saved **Job Templates**.
  - Add user attribution badges, "My Jobs / Team Jobs" sidebar filters, live multi-user presence indicators on open job streams/terminals, and per-user Git author (`GIT_AUTHOR_NAME` / `GIT_AUTHOR_EMAIL`) injection on worktree commits.
- **6B — Role-Based Access Control (RBAC) & Scoped Permissions:**
  - Introduce built-in roles (`Admin`, `Operator`, `Developer`, `Approver`, `Viewer`) enforced centrally in Axum middleware and WebSocket upgrade handlers:
    - **`Viewer`:** Read-only access to shared job timelines, code explorer, and diffs (no job creation, file edits, steering, approvals, or PTY shell access).
    - **`Approver`:** `Viewer` + permission to resolve `ApprovalRequested` gates and pause/cancel runaway jobs without full host/PTY write access.
    - **`Developer`:** Launch/manage own jobs, edit worktree files, commit/push/create PRs, steer/approve own runs, and attach to own job terminals within permitted repository roots.
    - **`Operator` / `Admin`:** Manage all team jobs, global concurrency/cost budgets, allowed repository roots, notification webhooks, user role assignments, and audit logs.
  - Add an append-only `audit_events` log recording sensitive control-plane actions (logins, token creation/revocation, role changes, tool approvals, terminal attaches, and `git push`/`pr create`).
- **6C — OIDC / OAuth2 Single Sign-On (SSO):**
  - Implement standards-based OpenID Connect Authorization Code Flow with PKCE (`openidconnect` crate) supporting Okta, Google Workspace, GitHub/GitLab Enterprise, Keycloak, and Microsoft Entra ID (`--oidc-issuer-url`, `--oidc-client-id`, `--oidc-client-secret`, `--oidc-redirect-url`).
  - Automatic OIDC Discovery (`/.well-known/openid-configuration`) + JWKS signature verification, Just-In-Time (JIT) user provisioning on first login, and configurable OIDC `groups` / `roles` claim mapping onto Burl RBAC roles (e.g. `--oidc-admin-group`, `--oidc-developer-group`, `--oidc-viewer-group`).
  - Seamless Web UI login flow ("Sign in with SSO" screen, user profile menu, session expiry/logout handling, and self-service Personal Access Token generation) while preserving zero-config loopback mode and `--trusted-auth-header` compatibility.
