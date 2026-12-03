# Burl

**Burl** is a Rust-based web IDE and control plane for **long-running agentic coding jobs**. It runs as a single Rust binary (with its React + TypeScript UI embedded) on a laptop, dev server, or Kubernetes cluster, giving you a unified, reconnectable workspace across desktop, tablet, and mobile browsers.

---

## Highlights

- **Decoupled Long-Running Execution** — Jobs outlive closed browser tabs, sleeping laptops, and dropped mobile connections. Every event is persisted with a monotonic sequence number (`seq`), and WebSocket clients reconnect via `?after_seq=N` with zero missed events.
- **Hybrid Agent Runtime** — Run external CLI agents (**Claude Code**, **OpenCode**, **Pi**, **Antigravity**), **ACP JSON-RPC 2.0** servers, the built-in **Native Rust Agent** (Anthropic / OpenAI-compatible / Ollama with jailed tools & turn checkpoints), or **Custom Shell** scripts.
- **Built-in Browser IDE** — Code-first workspace with a lazy file tree, **CodeMirror 6** editor (`Cmd/Ctrl+S`), unified & split **Git Diff / Commit / Push** viewer, persistent attachable **xterm.js** PTY terminal (128 KB scrollback replay), and side-by-side **Split View**.
- **Human-in-the-Loop Controls** — Pause/unpause between turns, inject live mid-run steering instructions, and gate mutating file edits or shell commands behind interactive **Approve / Deny** prompts.
- **Security & Guardrails** — Automatic **secret redaction** (API keys, GitHub/GitLab/Slack/AWS tokens, PEM keys, `Authorization` headers, DB URL passwords, and runtime server tokens) before persistence or WebSocket broadcast, **concurrency queue limits** with cancellation-aware queueing, and per-job **turn & USD cost budgets**.
- **Single-Binary to Kubernetes Scale** — Defaults to embedded **SQLite WAL** + local **`git worktree`** isolation; scales cleanly to stateless HA replicas backed by **PostgreSQL** and **`K8sPodRunner`** (`kube-rs`) with Helm manifests, RBAC, NetworkPolicies, and Webhook / Slack alerts.

---

## Architecture

```mermaid
flowchart TB
    UI["Burl Web IDE (React 19 · Vite · Tailwind · CodeMirror 6 · xterm.js)"]

    subgraph Server["burl-server (Single Rust Binary — Axum + Tokio)"]
        API["REST + WebSocket Gateway (Auth · Multiplexed Streams · Embedded UI)"]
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
│   ├── burl-core/              # Domain types, Job state machine, JobEvent schema, JobRunner trait
│   ├── burl-store/             # Unified JobStore (SQLite WAL default + PostgreSQL HA backend)
│   ├── burl-runner-local/      # LocalWorktreeRunner (git worktree isolation + Unix process groups)
│   ├── burl-runner-k8s/        # K8sPodRunner via kube-rs (Pod specs, init git-clone, log stream, reconcile)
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
- **Git**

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
| **Claude Code** | `claude-code` | `claude` on `PATH` or `BURL_CLAUDE_BIN` | Runs `-p ... --output-format stream-json --verbose` |
| **OpenCode** | `opencode` | `opencode` on `PATH` or `BURL_OPENCODE_BIN` | Runs `run --format json` |
| **Pi** | `pi` | `pi` on `PATH` or `BURL_PI_BIN` | Runs `-p --mode json` |
| **Antigravity** | `antigravity` | `agy` / `antigravity` on `PATH` or `BURL_ANTIGRAVITY_BIN` | Runs `-p ... --output-format stream-json` with structured Markdown + usage parsing |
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
| `--token` | `BURL_TOKEN` | *(none)* | Bearer token (`Authorization: Bearer` / `?token=`) |
| `--trusted-auth-header` | `BURL_TRUSTED_AUTH_HEADER` | *(none)* | Trusted identity header from Tailscale / Cloudflare Access / OAuth2 Proxy |
| `--allow-insecure-no-auth` | `BURL_ALLOW_INSECURE_NO_AUTH` | `false` | Permit non-loopback bind without auth |
| `--max-concurrent-jobs` | `BURL_MAX_CONCURRENT_JOBS` | `4` | Max concurrently executing jobs (excess jobs wait in queue; `0` = unlimited) |
| `--default-max-turns` | `BURL_DEFAULT_MAX_TURNS` | *(none)* | Default turn budget applied to new jobs when unset |
| `--default-max-cost-usd` | `BURL_DEFAULT_MAX_COST_USD` | *(none)* | Default estimated cost budget (USD) applied to new jobs when unset |
| `--k8s-namespace` | `BURL_K8S_NAMESPACE` | `default` | Namespace for spawned Kubernetes agent Pods |
| `--k8s-image` | `BURL_K8S_IMAGE` | `ghcr.io/burl-dev/burl-agent:latest` | Agent Pod container image |
| `--k8s-service-account` | `BURL_K8S_SERVICE_ACCOUNT` | *(none)* | ServiceAccount attached to agent Pods |
| `--k8s-secret-name` | `BURL_K8S_SECRET_NAME` | *(none)* | K8s Secret injected via `envFrom` into agent Pods |
| `--k8s-pvc-name` | `BURL_K8S_PVC_NAME` | *(emptyDir)* | RWX PVC mounted at `/workspace` (per-job `subPath`) |
| `--k8s-cpu-request` / `--k8s-cpu-limit` | `BURL_K8S_CPU_REQUEST` / `BURL_K8S_CPU_LIMIT` | `250m` / `2` | CPU resources per agent Pod |
| `--k8s-memory-request` / `--k8s-memory-limit` | `BURL_K8S_MEMORY_REQUEST` / `BURL_K8S_MEMORY_LIMIT` | `512Mi` / `4Gi` | Memory resources per agent Pod |
| `--webhook-url` | `BURL_WEBHOOK_URL` | *(none)* | JSON webhook URL for job completion & approvals |
| `--webhook-secret` | `BURL_WEBHOOK_SECRET` | *(none)* | Shared secret sent in `X-Burl-Webhook-Secret` |
| `--slack-webhook-url` | `BURL_SLACK_WEBHOOK_URL` | *(none)* | Slack Incoming Webhook URL |
| `--public-url` | `BURL_PUBLIC_URL` | *(none)* | Public URL used for `?job=<id>` notification links |

---

## Deployment

### Docker & Docker Compose (with PostgreSQL)

```bash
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
| `GET /api/v1/jobs/{id}/files`, `GET/PUT /file` | Jailed workspace file tree & editor read/write |
| `GET /api/v1/jobs/{id}/git/status`, `/diff`, `POST /commit`, `/push` | Worktree Git status, unified/untracked diffs, commit & push |
| `WS /api/v1/jobs/{id}/terminal` | Attachable persistent PTY shell (`input`, `output`, `resize`) |
| `POST /api/v1/notifications/test` | Send a test ping to configured Webhook / Slack channels |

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
