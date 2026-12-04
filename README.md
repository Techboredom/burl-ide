# Burl

**Burl** is a Rust-based web IDE and control plane for **long-running agentic coding jobs**. It runs as a single Rust binary (with its React + TypeScript UI embedded) on a laptop, dev server, or Kubernetes cluster, giving you a unified, reconnectable workspace across desktop, tablet, and mobile browsers.

---

## Highlights

- **Decoupled Long-Running Execution** — Jobs outlive closed browser tabs, sleeping laptops, and dropped mobile connections. Every event is persisted with a monotonic sequence number (`seq`), and WebSocket clients reconnect via `?after_seq=N` with zero missed events.
- **Hybrid Agent Runtime** — Run external CLI agents (**Claude Code**, **OpenCode**, **Pi**, **Antigravity**) with live coalesced token-by-token streaming, **ACP JSON-RPC 2.0** servers, the built-in **Native Rust Agent** (Anthropic / OpenAI-compatible / Ollama with jailed tools & turn checkpoints), or **Custom Shell** scripts.
- **Built-in Browser IDE** — Code-first workspace with a lazy file tree, Quick File Finder (`Cmd/Ctrl+P`), Command Palette (`Cmd/Ctrl+K`), **CodeMirror 6** editor (`Cmd/Ctrl+S`), unified & split **Git Diff / Commit / Push / Create PR (`gh`)** viewer, persistent attachable **xterm.js** PTY terminal (128 KB scrollback replay), draggable **Split View**, and saved **Job Templates**.
- **Human-in-the-Loop Controls** — Pause/unpause between turns, inject live mid-run steering instructions, and gate mutating file edits or shell commands behind interactive **Approve / Deny** prompts.
- **Hardened Security & Guardrails** — Constant-time bearer auth, same-origin `Host`/`Origin`/`Sec-Fetch-Site` guards against DNS rebinding & CSWSH, child-process control-plane secret stripping, automatic **secret redaction** across timelines/checkpoints/webhooks, `--allowed-repo-roots` workspace boundaries, **concurrency queue limits**, and per-job **turn & USD cost budgets**.
- **Single-Binary to Kubernetes Scale** — Defaults to embedded **SQLite WAL** + local **`git worktree`** isolation; scales cleanly to stateless HA replicas backed by **PostgreSQL** (`LISTEN/NOTIFY` cross-replica WebSocket fan-out without sticky sessions) and **`K8sPodRunner`** (`kube-rs` Pod lifecycle, log streaming & interactive `pods/exec` terminals) with Helm manifests, RBAC, NetworkPolicies, and Webhook / Slack alerts.

---

## Architecture

```mermaid
flowchart TB
    UI["Burl Web IDE (React 19 · Vite · Tailwind · CodeMirror 6 · xterm.js)"]

    subgraph Server["burl-server (Single Rust Binary — Axum + Tokio)"]
        API["REST + WebSocket Gateway (Auth · Host/Origin Guards · Embedded UI)"]
        MGR["JobManager (Queue · Redaction · Budgets · HITL · PTY · Webhooks/Slack)"]
        STORE["JobStore (SQLite WAL default · PostgreSQL for HA)"]
        AGENTS["burl-agent (Claude · OpenCode · Pi · Antigravity · ACP · Native Rust)"]
        RUNNERS["trait JobRunner (LocalWorktreeRunner · K8sPodRunner)"]
    end

    UI <-->|"HTTP / WS (?after_seq=N)"| API
    API <--> MGR
    MGR <--> STORE
    MGR --> AGENTS
    MGR --> RUNNERS
```

### Workspace Layout

```text
Burl/
├── Cargo.toml                  # Rust workspace root
├── crates/
│   ├── burl-core/              # Domain types, Job state machine, JobEvent schema, JobRunner trait, security validators
│   ├── burl-store/             # Unified JobStore (SQLite WAL default + PostgreSQL HA backend)
│   ├── burl-runner-local/      # LocalWorktreeRunner (git worktree isolation + Unix process groups)
│   ├── burl-runner-k8s/        # K8sPodRunner via kube-rs (hardened Pod specs, init git-clone, log stream, reconcile)
│   ├── burl-agent/             # CLI stream parsers, ACP JSON-RPC client, Native Rust agent & HITL controls
│   └── burl-server/            # Axum HTTP/WS server, SecretRedactor, Workspace/Git/PTY APIs, Notifier, embedded UI
├── web/                        # React 19 + TypeScript + Vite + Tailwind CSS frontend
└── deploy/
    ├── Dockerfile              # Multi-stage production Burl server image
    ├── Dockerfile.agent        # Companion worker image for Kubernetes agent Pods
    ├── docker-compose.yml      # Turnkey Burl + PostgreSQL 16 stack
    └── helm/burl/              # Production Helm v3 chart (Deployment, RBAC, Ingress, NetworkPolicy)
```

---

## Quick Start (Local)

### Prerequisites

- **Rust** toolchain (`cargo` / `rustc`)
- **Node.js** 20+ and `npm`
- **Git** (plus optional GitHub CLI `gh` for one-click PR creation)

### Build & Run

```bash
# 1. Build the embedded Web IDE assets
npm --prefix web install
npm --prefix web run build

# 2. Run Burl (serves Web UI + API on http://127.0.0.1:3080)
cargo run -p burl-server -- serve
```

Open **http://127.0.0.1:3080** in your browser.

To expose Burl beyond `127.0.0.1`, provide a bearer token or trusted auth proxy header:

```bash
BURL_TOKEN="your-secret-token" \
  cargo run -p burl-server -- serve --host 0.0.0.0 --port 3080
```

---

## Supported Agent Runtimes

Burl auto-detects installed CLIs on the server's `PATH` (or inside your container image) and shows availability in the **New Job** launcher.

| Runtime | Kind | Discovery / Configuration | Notes |
| --- | --- | --- | --- |
| **Claude Code** | `claude-code` | `claude` on `PATH` or `BURL_CLAUDE_BIN` | Runs `-p ... --output-format stream-json --verbose --include-partial-messages` with live coalesced `text_delta` streaming |
| **OpenCode** | `opencode` | `opencode` on `PATH` or `BURL_OPENCODE_BIN` | Runs `run --format json` |
| **Pi** | `pi` | `pi` on `PATH` or `BURL_PI_BIN` | Runs `-p --mode json` |
| **Antigravity** | `antigravity` | `agy` / `antigravity` on `PATH` or `BURL_ANTIGRAVITY_BIN` | Runs `-p ... --output-format stream-json` with live `text_delta` streaming, structured Markdown & usage parsing |
| **ACP Agent** | `acp` | `BURL_ACP_CMD` or auto-detected `agy acp` / `opencode acp` | Bidirectional JSON-RPC 2.0 stdio with plans, thoughts, file ops & HITL approvals |
| **Native Rust Agent** | `native` | `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `BURL_LLM_BASE_URL` (+ `BURL_LLM_API_KEY`, `BURL_LLM_MODEL`), or `ollama/<model>` | Built-in tool loop (`list_dir`, `read_file`, `write_file`, `edit_file`, `grep_search`, `run_command`), token/cost telemetry, turn & USD budgets, pause/steer/approvals & durable turn checkpoints |
| **Custom Shell** | `custom-shell` | `/bin/sh` | Runs any shell script or command in an isolated workspace |

---

## Configuration Reference

All options can be passed as CLI flags to `burl serve` or via environment variables:

| CLI Flag | Env Var | Default | Description |
| --- | --- | --- | --- |
| `--host` | `BURL_HOST` | `127.0.0.1` | Bind IP address |
| `--port` | `BURL_PORT` | `3080` | Listen port |
| `--data-dir` | `BURL_DATA_DIR` | `.burl-data` | SQLite DB & local git worktrees directory |
| `--database-url` | `BURL_DATABASE_URL` | *(SQLite)* | PostgreSQL DSN for stateless/HA mode |
| `--runner` | `BURL_RUNNER` | `local` | Execution runner: `local` or `k8s` |
| `--default-repo` | `BURL_DEFAULT_REPO` | *(cwd)* | Default repository path or git URL in UI |
| `--allowed-repo-roots` | `BURL_ALLOWED_REPO_ROOTS` | *(unrestricted)* | Comma-separated parent directories permitted as local `repo_path` targets |
| `--token` | `BURL_TOKEN` | *(none)* | Constant-time bearer token (`Authorization: Bearer`, or `?token=` on WS upgrades) |
| `--trusted-auth-header` | `BURL_TRUSTED_AUTH_HEADER` | *(none)* | Trusted identity header from Tailscale / Cloudflare Access / OAuth2 Proxy |
| `--trusted-proxy-ips` | `BURL_TRUSTED_PROXY_IPS` | `127.0.0.1,::1` | Comma-separated proxy IPs permitted to assert `--trusted-auth-header` |
| `--cors-allowed-origins` | `BURL_CORS_ALLOWED_ORIGINS` | *(same-origin)* | Optional comma-separated allowed browser `Origin`s |
| `--allow-insecure-no-auth` | `BURL_ALLOW_INSECURE_NO_AUTH` | `false` | Permit non-loopback bind without auth |
| `--max-concurrent-jobs` | `BURL_MAX_CONCURRENT_JOBS` | `4` | Max concurrently executing jobs (excess jobs wait in queue; `0` = unlimited) |
| `--default-max-turns` | `BURL_DEFAULT_MAX_TURNS` | *(none)* | Default turn budget applied to new jobs when unset |
| `--default-max-cost-usd` | `BURL_DEFAULT_MAX_COST_USD` | *(none)* | Default estimated cost budget (USD) applied to new jobs when unset |
| `--k8s-namespace` | `BURL_K8S_NAMESPACE` | `default` | Namespace for spawned Kubernetes agent Pods |
| `--k8s-image` | `BURL_K8S_IMAGE` | `ghcr.io/burl-dev/burl-agent:latest` | Agent Pod container image |
| `--k8s-service-account` | `BURL_K8S_SERVICE_ACCOUNT` | *(none)* | ServiceAccount attached to agent Pods (`automountServiceAccountToken` disabled when unset) |
| `--k8s-secret-name` | `BURL_K8S_SECRET_NAME` | *(none)* | K8s Secret injected via `envFrom` into agent Pods |
| `--k8s-pvc-name` | `BURL_K8S_PVC_NAME` | *(emptyDir)* | RWX PVC mounted at `/workspace` (per-job `subPath`) |
| `--k8s-cpu-request` / `--k8s-cpu-limit` | `BURL_K8S_CPU_REQUEST` / `BURL_K8S_CPU_LIMIT` | `250m` / `2` | CPU resources per agent Pod |
| `--k8s-memory-request` / `--k8s-memory-limit` | `BURL_K8S_MEMORY_REQUEST` / `BURL_K8S_MEMORY_LIMIT` | `512Mi` / `4Gi` | Memory resources per agent Pod |
| `--webhook-url` | `BURL_WEBHOOK_URL` | *(none)* | JSON webhook URL for job completion & approvals |
| `--webhook-secret` | `BURL_WEBHOOK_SECRET` | *(none)* | Shared secret sent in `X-Burl-Webhook-Secret` |
| `--slack-webhook-url` | `BURL_SLACK_WEBHOOK_URL` | *(none)* | Slack Incoming Webhook URL |
| `--public-url` | `BURL_PUBLIC_URL` | *(none)* | Public URL used for `?job=<id>` notification links |

---

## Security Model

- **Network & Browser Defenses** — Refuses non-loopback binds without auth; enforces `Host`, `Origin`, and `Sec-Fetch-Site` validation on API/WebSocket routes (blocking localhost drive-by CSRF, Cross-Site WebSocket Hijacking, and DNS rebinding); serves strict `Content-Security-Policy` (`frame-ancestors 'none'`) and `X-Frame-Options: DENY` headers; omits query strings from HTTP trace logs; restricts `--trusted-auth-header` to `--trusted-proxy-ips`.
- **Secret Isolation & Redaction** — Control-plane secrets (`BURL_TOKEN`, `BURL_DATABASE_URL`, `BURL_WEBHOOK_SECRET`, `BURL_SLACK_WEBHOOK_URL`, `POSTGRES_PASSWORD`) are stripped from spawned agent, Git, tool, and PTY child environments. `SecretRedactor` scrubs API keys, cloud/git/Slack tokens, PEM private keys, `Authorization` headers, URL passwords, and exact runtime secrets across events, native checkpoints, and outbound webhooks.
- **Filesystem & Argument Jailing** — Workspace file/search/diff endpoints enforce canonicalized worktree jails, ignore symlinks pointing outside the worktree, block protected system directories, optionally enforce `--allowed-repo-roots`, and validate git refs/models/prompts against CLI flag injection.
- **Kubernetes Pod Hardening** — Agent Pods run non-root (`uid/gid 10001`), drop `ALL` Linux capabilities, set `allowPrivilegeEscalation: false` and `RuntimeDefault` seccomp, disable ServiceAccount token auto-mounting unless explicitly requested, block cloud metadata egress (`169.254.169.254/32`), and disable control-plane host execution when `--runner k8s` is active.

---

## Deployment

### Docker & Docker Compose (with PostgreSQL)

```bash
export POSTGRES_PASSWORD="replace-with-strong-db-password"
export BURL_TOKEN="replace-with-strong-token"
export ANTHROPIC_API_KEY="sk-ant-..."

docker compose -f deploy/docker-compose.yml up --build -d
```

To build standalone images:

```bash
# Burl control-plane server image
docker build -f deploy/Dockerfile -t ghcr.io/burl-dev/burl:latest .

# Companion Kubernetes agent Pod worker image
docker build -f deploy/Dockerfile.agent -t ghcr.io/burl-dev/burl-agent:latest .
```

### Kubernetes (Helm)

```bash
# 1. Create a secret with your runtime config (Postgres DSN, Burl token, optional webhooks)
kubectl create namespace burl
kubectl -n burl create secret generic burl-runtime-secrets \
  --from-literal=BURL_TOKEN="replace-with-strong-token" \
  --from-literal=BURL_DATABASE_URL="postgres://burl:password@postgres:5432/burl"

# 2. Optional: create a secret for LLM API keys injected into spawned agent Pods
kubectl -n burl create secret generic burl-agent-llm-secrets \
  --from-literal=ANTHROPIC_API_KEY="sk-ant-..."

# 3. Install or upgrade via Helm
helm upgrade --install burl deploy/helm/burl \
  --namespace burl \
  --set existingSecret=burl-runtime-secrets \
  --set config.k8s.secretName=burl-agent-llm-secrets \
  --set config.publicUrl=https://burl.example.com
```

The Helm chart ships with least-privilege RBAC (`pods`, `pods/log`, `pods/exec`), WebSocket-ready Ingress annotations, and a default `NetworkPolicy` that denies all inbound traffic to agent Pods and blocks egress to cloud instance metadata (`169.254.169.254/32`).

---

## API Overview

| Method & Path | Purpose |
| --- | --- |
| `GET /api/v1/health` | Unauthenticated liveness/readiness check |
| `GET /api/v1/info` | Server version, active runner (`local-worktree` / `k8s-pod`), store (`sqlite` / `postgres`), concurrency & budget defaults, notification status |
| `GET /api/v1/agents` | Available agent runtimes & detected binaries/providers |
| `GET /api/v1/jobs`, `POST /api/v1/jobs` | List jobs or launch a new job (with optional `max_turns` & `max_cost_usd` guardrails) |
| `GET /api/v1/jobs/{id}`, `DELETE /api/v1/jobs/{id}` | Inspect job or delete job & clean up worktree/Pod |
| `POST /api/v1/jobs/{id}/cancel`, `/retry`, `/resume` | Cancel (including queued jobs), retry, or resume Native Rust job from checkpoint |
| `POST /api/v1/jobs/{id}/pause`, `/unpause`, `/steer` | Live human-in-the-loop pause/unpause & mid-run steering |
| `POST /api/v1/jobs/{id}/approvals/{request_id}` | Approve or deny a pending tool call |
| `GET /api/v1/jobs/{id}/events` | Fetch persisted (secret-redacted) job events (`?after_seq=N&limit=M`) |
| `WS /api/v1/jobs/{id}/stream?after_seq=N` | Zero-gap replay + live job event stream |
| `WS /api/v1/stream` | Multiplexed live dashboard snapshot & job updates |
| `GET /api/v1/jobs/{id}/files`, `/files/index`, `GET/PUT /file` | Jailed workspace file tree, `Cmd+P` recursive file index & editor read/write |
| `GET /api/v1/jobs/{id}/git/status`, `/diff`, `POST /commit`, `/push`, `/pr` | Worktree Git status, unified/untracked diffs, commit, push & `gh pr create` |
| `WS /api/v1/jobs/{id}/terminal` | Attachable persistent local PTY shell or Kubernetes `pods/exec` TTY (`input`, `output`, `resize`) |
| `POST /api/v1/notifications/test` | Send a test ping to configured Webhook / Slack channels |

---

## Roadmap

### Phase 6 — Production Reliability, Migrations & Full HA Parity
- **6A — Versioned Migrations & Cross-Replica Control Plane:** Numbered transactional schema migrations for SQLite & PostgreSQL, plus PostgreSQL `LISTEN/NOTIFY` routing for live `cancel` / `pause` / `steer` / `approve` actions across stateless replicas.
- **6B — Kubernetes IDE Parity & Operational Lifecycle:** Full `Code` and `Diff & Git` workspace parity on `k8s-pod` runners (RWX PVC mounts and/or `pods/exec` workspace proxying), DB-backed health/readiness probes, and graceful `SIGTERM` shutdown draining.
- **6C — Retention, Disk Hygiene & Observability:** Configurable job/event retention policies, automatic orphaned git worktree GC, Prometheus `/metrics`, and HTTP rate limiting.

### Phase 7 — Daily-Driver IDE Ergonomics & CLI Client
- **7A — Burl CLI Client:** Remote `burl run`, `burl ls`, `burl logs -f`, `burl cancel`, and `burl attach` subcommands talking to the REST/WebSocket API.
- **7B — Web IDE Power Tools & Full Git Repo Management:** Remote Git URL cloning & managed repo cache (`<data-dir>/repos/`) in local mode + discovered repo picker under `--allowed-repo-roots`, encrypted **Git HTTPS Token & SSH Key** credential management (injected ephemerally via `GIT_ASKPASS`/`GIT_SSH_COMMAND` & auto-redacted), **Model Providers & Agent Runtime Configuration** (Ollama / LM Studio / vLLM / OpenAI / Anthropic endpoints with live model discovery picker in `NewJobModal`, plus in-browser OpenCode / Pi / CLI runtime config, env vars, provider sync & health checks), expanded `GitDiffPane` controls (per-file stage/unstage, discard, branch switch, fetch/pull, commit log), workspace-wide search (`Cmd/Ctrl+Shift+F`), file create/rename/delete in `CodeExplorerPane`, and Markdown/JSON transcript export.
- **7C — Long-Run Performance & Browser Alerts:** Virtualized/windowed `JobEventStream` rendering for multi-hour jobs plus opt-in browser Desktop Notifications and tab badges on job completion or pending approvals.

### Phase 8 — Multi-User Identity, RBAC & Enterprise OIDC
- **8A — Multi-User Identity, Sessions & Ownership Attribution:**
  - `users`, `sessions`, and `api_tokens` tables in `burl-store` (SQLite & PostgreSQL) with `GET /api/v1/me` and `HttpOnly; SameSite=Lax; Secure` session cookies (eliminating URL `?token=` params for browser WebSockets while supporting scoped Personal Access Tokens for CLI/CI).
  - Job ownership (`created_by`) and `visibility` (`private` | `shared`), actor attribution (`actor_id` / `actor_name`) on HITL actions (`ApprovalResolved`, `SteeringInjected`, `Paused`, Git commits/PRs), per-user Git author (`GIT_AUTHOR_NAME` / `GIT_AUTHOR_EMAIL`) injection, server-persisted per-user **Job Templates**, "My Jobs / Team Jobs" filters, and live multi-user presence indicators.
- **8B — Role-Based Access Control (RBAC) & Audit Logging:**
  - Built-in roles enforced across REST & WebSocket handlers:
    - **`Viewer`:** Read-only access to shared job timelines, code explorer, and diffs.
    - **`Approver`:** `Viewer` + permission to approve/deny `ApprovalRequested` gates and pause/cancel runaway jobs without host/PTY write access.
    - **`Developer`:** Launch/manage own jobs, edit worktree files, commit/push/create PRs, steer/approve own runs, and attach to own job terminals within permitted repository roots.
    - **`Operator` / `Admin`:** Manage all team jobs, global concurrency/cost budgets, allowed repository roots, notification webhooks, user role assignments, and audit logs.
  - Append-only `audit_events` table recording logins, token lifecycle events, role changes, tool approvals, terminal attaches, and `git push` / `pr create` actions.
- **8C — OIDC / OAuth2 Single Sign-On (SSO):**
  - Standards-based OpenID Connect Authorization Code Flow with PKCE (`openidconnect`) supporting Okta, Google Workspace, GitHub/GitLab Enterprise, Keycloak, and Microsoft Entra ID (`--oidc-issuer-url`, `--oidc-client-id`, `--oidc-client-secret`, `--oidc-redirect-url`).
  - Automatic `/.well-known/openid-configuration` discovery + JWKS verification, Just-In-Time (JIT) user provisioning, and configurable `groups` / `roles` claim mapping onto Burl RBAC roles (`--oidc-admin-group`, `--oidc-developer-group`, `--oidc-viewer-group`).
  - Built-in SSO login UI, profile/logout menu, and self-service Personal Access Token management while keeping zero-config single-user loopback mode frictionless.


### Phase 9 — Job Pipelines (DAGs), Artifacts & RAG / Knowledge Workflows
- **9A — Multi-Stage Job Pipelines (DAG Engine):** Compose jobs into DAGs (`depends_on`, parallel fan-out/fan-in, conditional edges, per-stage retries, custom container images per step, and standalone HITL approval stages) defined via API/UI or `.burl/pipelines/*.yaml`, with a live **DAG Graph View** in the Web UI.
- **9B — Artifacts, Shared Volumes & Triggers:** Typed step outputs & file artifacts (`<data-dir>/artifacts`, RWX PVC, or S3) passed between stages, plus **cron schedules** and signed **inbound webhook triggers**.
- **9C — RAG / Knowledge Integration & MCP Wiring:** First-class **MCP server & Knowledge Source** wiring (`pgvector`, Qdrant, docs MCP servers) for agent retrieval tools, plus starter templates for **Document Ingestion → Embed → Eval** and **Issue-to-PR** workflows.

### Phase 10 — First-Class Native Burl Agent & Containerized K8s Worker
- **10A — Containerized Native Worker (`burl worker`) for Kubernetes:** Package Burl's Native Rust Agent into `deploy/Dockerfile.agent` so `--runner k8s` runs self-contained native agent Pods with zero external CLI dependencies—complete with live HITL pause/steer/approvals and durable turn checkpoints.
- **10B — Production-Grade Native Agent Capabilities:** SSE token-by-token streaming (`AgentMessageDelta` for Anthropic, OpenAI-compatible & Ollama), parallel tool execution, automatic context-window compaction, expanded jailed tools (`find_files`, `apply_patch`, `delete_file`, structured git helpers, policy-gated `web_fetch`), and `.burl/AGENTS.md` project instructions.
- **10C — Resilient Model Routing & Native Sub-Agents:** Rate-limit retries with provider/model fallback, role-based local/cloud model routing, and native `spawn_subagent` delegation with rolled-up token/cost telemetry.
---

## Development & Testing

```bash
# Type-check and bundle the React Web IDE
npm --prefix web run build

# Run all Rust unit tests across the workspace
cargo test --workspace

# Lint Kubernetes Helm chart
helm lint deploy/helm/burl
```

## License

MIT
