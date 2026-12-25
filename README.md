# Burl

**Burl** is a Rust-based web IDE and control plane for **long-running agentic coding jobs**. It runs as a single Rust binary (with its installable React + TypeScript PWA UI embedded) on a laptop, standalone server, remote compute node fleet (`burl node`), Docker/Podman host, or Kubernetes cluster, giving you a unified, reconnectable workspace across desktop, tablet, and mobile browsers—plus a built-in remote CLI client (`burl run`, `ls`, `logs -f`, `cancel`, `attach`, `container-run`) and a self-contained headless worker (`burl worker`).

---

## Highlights

- **Decoupled Long-Running Execution** — Jobs outlive closed browser tabs, sleeping laptops, and dropped mobile connections. Every event is persisted with a monotonic sequence number (`seq`), and WebSocket clients reconnect via `?after_seq=N` with zero missed events.
- **First-Class Native Rust Agent, Live MCP & Pluggable Runtimes** — Run Burl's production-grade built-in **Native Rust Agent** locally, inside Docker/Podman containers, or in isolated Kubernetes Pods via headless `burl worker` with zero external Node/Python CLI dependencies: live SSE token-by-token streaming (Anthropic / OpenAI-compatible / Ollama / LM Studio / vLLM), parallel read-only tool execution, automatic context-window compaction, jailed tools (`list_dir`, `find_files`, `read_file`, `grep_search`, `git_status`, `git_diff`, `write_file`, `edit_file`, atomic `apply_patch`, `delete_file`, `run_command`, compiler/linter `get_diagnostics`, SSRF-guarded `web_fetch`, and read-only `spawn_subagent` delegation), **live MCP JSON-RPC 2.0 tool execution** (`stdio`, `sse`, `streamable_http` servers discovered and called directly by the agent), `.burl/AGENTS.md` project instructions, prompt profiles, rate-limit retries with automatic provider/model fallback, fast-model routing, and durable **turn checkpoints with time-travel rewind**. Also supports external CLI agents (**Claude Code**, **OpenCode**, **Pi**, **Antigravity**), **ACP JSON-RPC 2.0**, **Custom Shell** scripts, and user-defined **Pluggable Runtime Plugins** (`burl run --plugin <id>`) configurable in Settings with zero Rust recompilation.
- **Built-in Browser IDE, LSP Intelligence, Live App Preview & Native Forge PRs** — Code-first workspace with a lazy file tree, workspace-wide text search (`Cmd/Ctrl+Shift+F`), inline file/folder create/rename/delete, Quick File Finder (`Cmd/Ctrl+P`), Command Palette (`Cmd/Ctrl+K`), **CodeMirror 6** editor (`Cmd/Ctrl+S`) with live **LSP code intelligence** (inline diagnostics, hover docs, go-to-definition, and autocomplete over WebSocket for `rust-analyzer`, `typescript-language-server`, `pyright`/`pylsp`, `gopls`, etc.), expanded **Git Diff / Stage / Unstage / Discard / Branch Switch / Fetch / Pull / Commit / Push / Commit Log** viewer, **Interactive Diff Review Comments** that queue line-anchored feedback directly into structured agent steering, **Turn Checkpoint Time-Travel Rewind** (revert workspace + conversation state to any prior turn), an **Authenticated Live App Preview Proxy** (auto-discovers listening dev-server ports inside the workspace with responsive Desktop/Tablet/Mobile viewports), **Native Forgejo / Gitea / GitHub / GitLab API Pull Request creation & inbound `@burl` bot webhooks** (launch jobs from issues or PR comments with automatic status/PR replies), managed **Remote Git Cloning** (`<data-dir>/repos/`) with AES-256-GCM encrypted HTTPS PAT & SSH Key credentials, persistent attachable **xterm.js** PTY terminal (128 KB scrollback replay), draggable **Split View**, Markdown/JSON transcript export, windowed timeline rendering, and server-backed per-user **Job Templates**.
- **Parallel "Best-of-N" Model Arena & Cost/Usage Analytics** — Launch side-by-side **Arena** comparison runs across multiple models, agents, or plugins against the same prompt and repo, compare live status/tokens/cost/unified diffs in one split view, and promote the winning branch/workspace with one click. Track team spend, token consumption, success rates, and duration in the **Analytics** dashboard (daily charts, breakdowns by model/agent/user/repo, CSV export) and enforce configurable **Monthly USD Spend Caps** (global and per-user soft warnings or hard launch blocks).
- **Multi-Stage Job Pipelines (DAGs), Artifacts & RAG / MCP Wiring** — Compose multi-stage YAML/JSON DAG pipelines with parallel fan-out/fan-in, conditional edges, standalone Approval Gates, per-step K8s image/resource overrides, `.burl/pipelines/*.yaml` import, interactive SVG DAG graph UI, typed step outputs & artifact storage (local / K8s RWX PVC / S3 SigV4), 5-field UTC cron schedules, HMAC-SHA256 inbound webhooks, and encrypted **MCP Server** & **Knowledge Source** wiring.
- **Installable PWA & Native Web Push Notifications** — Install Burl directly onto desktop, iOS, or Android home screens with offline app-shell caching (`site.webmanifest` + service worker) and receive native OS push alerts on job completion, failures, and pending HITL approval gates even when all browser tabs are closed—powered by a zero-dependency Rust RFC 8291 / VAPID (`P-256` ECDH + `AES-128-GCM`) Web Push implementation with auto-generated encrypted VAPID keys.
- **Managed Projects, Tasks & Suggested Follow-Up Actions** — Group uploaded files or cloned Git repositories into **Projects** with built-in task boards, launch jobs straight from tasks, turn agent-suggested next steps into follow-up jobs or tasks with one click, and merge finished job branches back into the project via **Apply to Project**.
- **Ephemeral Build & Test Containers (`burl container-run` / `run_in_container`)** — Let agents run builds and test suites inside clean, ephemeral toolchain containers (`rust`, `python`, `gcc`, `node`, `go`, or any custom OCI image) mounted on `/workspace` across Kubernetes Pods, Docker/Podman hosts, standalone servers, and remote compute nodes.
- **Multi-User Identity, RBAC, Local Users, LDAP/AD & OIDC SSO** — Full multi-user collaboration with `Admin`, `Operator`, `Developer`, `Approver`, and `Viewer` roles enforced across REST & WebSockets, `HttpOnly; SameSite=Lax` session cookies, scoped Personal Access Tokens (`burl_pat_...`), **Local Database Users** (PBKDF2-HMAC-SHA256 passwords, bootstrap Admin, self-service password changes & Admin resets), zero-C-dependency **LDAPv3 / Active Directory** authentication (`ldaps://`, StartTLS, custom CA PEM, group-to-role RBAC, live Settings UI + test tool), standards-based **OIDC Authorization Code + PKCE** SSO, Private/Shared job visibility, per-user Git commit authorship, live multi-user presence indicators, and an append-only control-plane audit log (`audit_events`). Zero-config loopback single-user mode and `--trusted-auth-header` remain frictionless.
- **Remote CLI Client & Compute Node Fleet (`burl node`)** — Control a local or remote Burl server straight from your terminal via `burl run` (including `--plugin` and `--tag`), `burl ls`, `burl logs -f`, `burl cancel`, and interactive raw-TTY `burl attach`. Outside of Kubernetes, scale horizontally by connecting remote Linux/macOS/GPU/Docker machines outbound with `burl node` (`--runner nodes` pure fleet mode or hybrid local + tagged dispatch) with least-loaded scheduling, capability tags, `node:<name>` pinning, draining, live PTY/IDE proxying, and automatic `git bundle` project sync.
- **Human-in-the-Loop Controls & Audit Trail** — Pause/unpause between turns, inject live mid-run steering instructions (including inline diff review threads), gate mutating file edits, shell commands, or web fetches behind configurable policy rules and interactive **Approve / Deny** prompts (stamped with actor attribution, working seamlessly across local, Docker/Podman, and K8s `burl worker` runs), and inspect/export tamper-evident SHA-256 hash-chained command & file-change audit trails.
- **Hardened Security & Guardrails** — Constant-time bearer/PAT/session/worker-bridge auth, same-origin `Host`/`Origin`/`Sec-Fetch-Site` guards against DNS rebinding & CSWSH, AES-256-GCM encryption at rest (`BURL_ENCRYPTION_KEY`) for stored credentials/API keys/VAPID keys, child-process control-plane & worker secret stripping, SSRF IP blocking on `web_fetch`, automatic **secret redaction** across timelines/checkpoints/webhooks, `--allowed-repo-roots` workspace boundaries, **concurrency queue limits**, per-job **turn & USD cost budgets**, monthly spend caps, and configurable **per-IP HTTP rate limiting**.
- **Single-Binary to Container & Kubernetes Scale** — Defaults to embedded **SQLite WAL** + local **`git worktree`** isolation with numbered transactional schema migrations; runs sandboxed local workloads inside **Docker** or **rootless Podman** containers (`--runner docker` / `--runner podman` with `--cap-drop=ALL`, `--pids-limit`, `--userns=keep-id`, SELinux relabeling, container PTY exec, and containerized `burl worker`); and scales cleanly to stateless HA replicas backed by **PostgreSQL** (`LISTEN/NOTIFY` cross-replica event fan-out and live `cancel`/`pause`/`steer`/`approve` control routing without sticky sessions) and **`K8sPodRunner`** (`kube-rs` Pod lifecycle, self-contained Native `burl worker` Pods over authenticated WS bridge, startup Pod re-attachment, log streaming, interactive `pods/exec` terminals, and full `Code`/`Diff & Git` workspace parity via shared RWX PVC mount or `pods/exec` fallback), complete with DB-backed liveness/readiness probes, graceful `SIGTERM` draining, job retention & orphaned worktree GC, Prometheus `/metrics`, Helm manifests, RBAC, NetworkPolicies, and Webhook / Slack / Web Push alerts.

---

## Architecture

```mermaid
flowchart TB
    UI["Burl Web IDE & PWA (React 19 · Vite · Tailwind · CodeMirror 6 + LSP · xterm.js · Projects · Preview · Arena · Analytics)"]
    CLI["Burl CLI Client (run · ls · logs -f · cancel · attach · container-run)"]
    NODE["Remote Compute Nodes (burl node — outbound WS · local / Docker / Podman · tags)"]
    WORKER["Container / K8s / Node Native Worker (burl worker — zero Node/Python deps)"]

    subgraph Server["burl-server (Single Rust Binary — Axum + Tokio)"]
        API["REST + WebSocket Gateway (OIDC · LDAP · Local Users · Sessions · PATs · RBAC · Node Fleet · Worker Bridge · Live Preview · LSP Proxy · Forge Webhooks · Web Push · Metrics · Embedded PWA)"]
        MGR["Job, Project, Arena & Pipeline Manager (DAGs · Checkpoints/Rewind · Queue · Spend Caps · Analytics · Control Bus · Settings/Secrets · Artifacts · Repo Cache · Redaction · HITL · PTY)"]
        STORE["JobStore (Versioned Migrations v1–v14 · SQLite WAL default · PostgreSQL LISTEN/NOTIFY HA)"]
        AGENTS["burl-agent (Native Rust Agent + Live MCP + Diagnostics + Container Exec + Subagents · Claude · OpenCode · Pi · Antigravity · ACP · Runtime Plugins)"]
        RUNNERS["trait JobRunner (LocalWorktreeRunner · ContainerRunner [Docker/Podman] · HybridFleetRunner [burl node] · K8sPodRunner)"]
    end

    UI <-->|"HTTP / WS (?after_seq=N)"| API
    CLI <-->|"HTTP / WS (BURL_URL)"| API
    NODE <-->|"Auth Outbound WS (/nodes/connect) + Git Bundles"| API
    WORKER <-->|"Auth WS Bridge (/worker/jobs/{id}/bridge)"| API
    API <--> MGR
    MGR <--> STORE
    MGR --> AGENTS
    MGR --> RUNNERS
```

### Workspace Layout

```text
Burl/
├── Cargo.toml                      # Rust workspace root
├── crates/
│   ├── burl-core/                  # Domain types, Job/Project/Node/Pipeline/Arena/Analytics/WebPush models, RBAC/Identity, RuntimePluginDef, JobEvent schema, JobRunner trait, security validators
│   ├── burl-store/                 # Unified JobStore with versioned migrations v1–v14 (SQLite WAL default + PostgreSQL HA: jobs, projects/tasks, runner nodes, local passwords/LDAP/OIDC identity, checkpoints, plugins, comparisons, analytics, push subscriptions, audit/pipelines)
│   ├── burl-runner-local/          # LocalWorktreeRunner (git worktree isolation, orphaned worktree GC, Unix process groups, auto-detected Docker/Podman ephemeral container-exec)
│   ├── burl-runner-container/      # ContainerRunner for Docker & rootless Podman OCI containers (hardened caps/limits, SELinux relabel, PTY exec, ephemeral toolchain containers, containerized burl worker)
│   ├── burl-runner-k8s/            # K8sPodRunner via kube-rs (hardened Pod specs, init git-clone, Native worker Pods, ephemeral toolchain Pods, log stream, pods/exec, reconcile/attach)
│   ├── burl-agent/                 # Native Rust agent (SSE streaming, retry/fallback, compaction, parallel tools, live MCP JSON-RPC 2.0 client, get_diagnostics, run_in_container, subagents, worker_protocol), CLI parsers, ACP & Runtime Plugin adapters
│   └── burl-server/                # Axum HTTP/WS server, `burl node` daemon, `burl worker` subcommand, OIDC/LDAP/Local PBKDF2/RBAC/Presence auth, NodeFleet & HybridFleetRunner, Projects & Tasks, CLI client, Forge API/webhooks, Live Preview proxy, WebSocket LSP proxy, Arena comparisons, Analytics & Spend Caps, VAPID/RFC 8291 Web Push, Pipelines/Artifacts, Settings/Secrets, Repo Cache, Metrics, Rate Limiter, SecretRedactor, Workspace/Git/PTY APIs, Notifier, embedded PWA UI
├── web/                            # React 19 + TypeScript + Vite + Tailwind CSS PWA frontend (CodeMirror 6 + LSP, Projects & Tasks, Compute Nodes, Suggested Actions, Diff Review Steering, Time-Travel Checkpoints, Live Preview, Model Arena, Analytics, Team/LDAP/Forge/Plugins/Web Push settings, Service Worker)
└── deploy/
    ├── Dockerfile                  # Multi-stage production Burl server image
    ├── Dockerfile.agent            # Self-contained Rust `burl worker` image for Docker/Podman & Kubernetes Native agent Pods
    ├── docker-compose.yml          # Turnkey Burl + PostgreSQL 16 stack
    ├── docker-compose.sandbox.yml  # Opt-in host Docker socket overlay for ephemeral toolchain containers
    └── helm/burl/                  # Production Helm v3 chart (Deployment, RWX PVC mount, Probes, RBAC, Ingress, NetworkPolicy)
```

---

## Quick Start (Local)

### Prerequisites

- **Rust** toolchain (`cargo` / `rustc`)
- **Node.js** 20+ and `npm`
- **Git** (plus optional `docker`/`podman` for container sandboxing, or `gh` CLI as a fallback to Burl's built-in Forge API PR integration)

### Build & Run

```bash
# 1. Build the embedded Web IDE / PWA assets
npm --prefix web install
npm --prefix web run build

# 2. Run Burl (serves Web UI + API on http://127.0.0.1:3080)
cargo run -p burl-server -- serve
```

Open **http://127.0.0.1:3080** in your browser.

To run jobs inside isolated local **Docker** or **rootless Podman** containers instead of host processes:

```bash
# Docker sandbox
cargo run -p burl-server -- serve --runner docker --container-image ghcr.io/burl-dev/burl-agent:1.1.0

# Rootless Podman sandbox (automatically enables --userns=keep-id)
cargo run -p burl-server -- serve --runner podman --container-image ghcr.io/burl-dev/burl-agent:1.1.0
```

To expose Burl beyond `127.0.0.1`, provide a bearer token, OIDC SSO configuration, or trusted auth proxy header:

```bash
BURL_TOKEN="your-secret-token" \
  cargo run -p burl-server -- serve --host 0.0.0.0 --port 3080
```

Or enable **Enterprise OIDC SSO** (Okta, Google Workspace, Keycloak, Microsoft Entra ID, GitLab, etc.):

```bash
BURL_OIDC_ISSUER_URL="https://idp.example.com" \
BURL_OIDC_CLIENT_ID="burl-web" \
BURL_OIDC_CLIENT_SECRET="replace-with-client-secret" \
BURL_OIDC_REDIRECT_URL="https://burl.example.com/api/v1/auth/oidc/callback" \
BURL_OIDC_ADMIN_GROUPS="burl-admins" \
BURL_OIDC_DEVELOPER_GROUPS="burl-devs" \
  cargo run -p burl-server -- serve --host 0.0.0.0 --port 3080
```

### Remote CLI Usage

Talk to a running local or remote Burl server from any terminal (supports static `--token` or user-minted Personal Access Tokens `burl_pat_...`):

```bash
export BURL_URL="http://127.0.0.1:3080"
export BURL_TOKEN="burl_pat_..." # or static server token; optional on loopback

# Launch a job with the Native Rust Agent and stream logs until completion
burl run --agent native --repo /path/to/repo --follow "Add unit tests for parser"

# Launch a job with a user-defined Runtime Plugin (configured in Settings -> Runtime Plugins)
burl run --plugin codex-cli --repo /path/to/repo --follow "Refactor auth middleware"

# List recent jobs (supports short UUID prefixes)
burl ls

# Stream live or historical events for a job
burl logs -f <job-id-prefix>

# Attach an interactive raw-TTY shell to a job's workspace (Ctrl+] to detach)
burl attach <job-id-prefix>

# Cancel an active or queued job
burl cancel <job-id-prefix>
```

---

## Multi-User RBAC Roles

| Role | Shared Jobs View & Audit | Private Jobs | Launch / Edit / Commit / Push / PTY / Preview | Resolve Approvals & Pause/Cancel | Global Settings, Team Users, Spend Caps & Control Audit |
| --- | --- | --- | --- | --- | --- |
| **`Viewer`** | Read-only | Hidden | No | No | No |
| **`Approver`** | Read-only | Hidden | No | Yes (shared jobs) | No |
| **`Developer`** | Read-only | Own jobs only | Own jobs + personal Git creds, templates & push devices | Own jobs | No |
| **`Operator`** | Full team access | All jobs | All jobs | All jobs | View users, analytics & audit logs; manage team jobs |
| **`Admin`** | Full team access | All jobs | All jobs | All jobs | Full access (users, roles, global settings, plugins, forge integrations, policies, spend caps, webhooks) |

---

## Supported Agent Runtimes

Burl auto-detects installed CLIs on the server's `PATH` (or inside your container image) and shows availability in the **New Job** launcher and **Model Arena**. Every runtime can be customized from **Settings → CLI Runtimes** (binary path, default model, extra args, plain/encrypted env vars, Native routing overrides, plus direct JSON editing & provider sync for OpenCode and Pi), and you can register unlimited custom agents in **Settings → Runtime Plugins**.

| Runtime | Kind | Discovery / Configuration | Notes |
| --- | --- | --- | --- |
| **Native Rust Agent** | `native` | Settings Model Providers (Ollama / LM Studio / vLLM / OpenAI / Anthropic) + **Settings → CLI Runtimes → Native Rust** or env vars | Runs locally, in Docker/Podman containers, or in K8s Pods via `burl worker`; live SSE streaming, parallel read-only tools, automatic compaction, jailed tools (`list_dir`, `find_files`, `read_file`, `grep_search`, `git_status`, `git_diff`, `write_file`, `edit_file`, `apply_patch`, `delete_file`, `run_command`, `get_diagnostics`, SSRF-guarded `web_fetch`, `spawn_subagent`), **live MCP JSON-RPC 2.0 tool execution**, `.burl/AGENTS.md`, retry/fallback, fast-model routing, HITL pause/steer/approvals & durable turn checkpoints with time-travel rewind |
| **Runtime Plugins** | `plugin` | **Settings → Runtime Plugins** (e.g. Codex CLI, Gemini CLI, Aider, Goose, or custom ACP/CLI wrappers) | Zero-recompile pluggable adapters with command/arg templates (`{prompt}`, `{model}`, `{repo}`), NDJSON/JSON/plain output parsers, encrypted env vars, health checks, and `burl run --plugin <id>` support |
| **Claude Code** | `claude-code` | `claude` on `PATH`, `BURL_CLAUDE_BIN`, or Settings | Runs `-p ... --output-format stream-json --verbose --include-partial-messages` with `--max-turns` forwarding & live coalesced `text_delta` streaming |
| **OpenCode** | `opencode` | `opencode` on `PATH`, `BURL_OPENCODE_BIN`, or Settings | Runs `run --format json`; guided `~/.config/opencode/opencode.json` editor & provider sync in Settings |
| **Pi** | `pi` | `pi` on `PATH`, `BURL_PI_BIN`, or Settings | Runs `-p --mode json`; guided `~/.pi/agent/models.json` editor & provider sync in Settings |
| **Antigravity** | `antigravity` | `agy` / `antigravity` on `PATH`, `BURL_ANTIGRAVITY_BIN`, or Settings | Runs `-p ... --output-format stream-json` with live `text_delta` streaming, structured Markdown & usage parsing |
| **ACP Agent** | `acp` | `BURL_ACP_CMD`, Settings, or auto-detected `agy acp` / `opencode acp` | Bidirectional JSON-RPC 2.0 stdio with plans, thoughts, file ops & HITL approvals |
| **Custom Shell** | `custom-shell` | `/bin/sh` | Runs any shell script or command in an isolated workspace |

### Native Rust Agent Routing & Worker Tuning

Configure these in **Settings → CLI Runtimes → Native Rust** (or via server environment variables):

- **`BURL_LLM_FALLBACK_MODELS`** — Comma-separated fallback models (e.g. `claude-3-5-haiku-latest,ollama/qwen2.5-coder:14b`) tried automatically after exponential-backoff retries on `408`/`429`/`5xx`/network errors; secondary Model Providers configured in Settings are also appended automatically.
- **`BURL_LLM_FAST_MODEL`** — Fast/cheap or local model (e.g. `ollama/qwen2.5-coder:7b`) used for conversation context compaction and read-only `spawn_subagent` research tasks.
- **`BURL_AGENT_PROFILE`** / **`BURL_NATIVE_SYSTEM_PROMPT`** — Select a built-in system prompt profile (`default`, `reviewer`, `researcher`, `minimal`) and/or append custom instructions. Repository-local `.burl/AGENTS.md`, `AGENTS.md`, or `CLAUDE.md` files are loaded automatically.
- **`BURL_NATIVE_COMPACT_TOKENS`** — Approximate token threshold triggering automatic history compaction (defaults to `80000`).
- **`BURL_NATIVE_WORKER_MODE=subprocess`** — Optional local execution mode that spawns a separate headless `burl worker` child process over the authenticated WebSocket bridge (identical to Docker/Podman and Kubernetes Pod execution).

---

## Configuration Reference

All options can be passed as CLI flags to `burl serve` or via environment variables:

| CLI Flag | Env Var | Default | Description |
| --- | --- | --- | --- |
| `--host` | `BURL_HOST` | `127.0.0.1` | Bind IP address |
| `--port` | `BURL_PORT` | `3080` | Listen port |
| `--control-plane-url` | `BURL_CONTROL_PLANE_URL` | *(inferred)* | Internal HTTP(S) base URL used by `burl worker` containers/Pods/subprocesses to dial the authenticated worker bridge |
| `--data-dir` | `BURL_DATA_DIR` | `.burl-data` | SQLite DB, managed repo cache (`repos/`), & local git worktrees directory |
| `--database-url` | `BURL_DATABASE_URL` | *(SQLite)* | PostgreSQL DSN for stateless/HA mode |
| `--encryption-key` | `BURL_ENCRYPTION_KEY` | *(`<data-dir>/.burl-master.key`)* | Master key (hex/base64/passphrase) for AES-256-GCM encryption of stored Git credentials, provider API keys, VAPID keys, & runtime secret env vars |
| `--runner` | `BURL_RUNNER` | `local` | Execution runner: `local` (git worktrees), `container` (OCI containers via auto-detected Docker/Podman; `docker`/`podman` aliases also accepted), `nodes` (remote compute node fleet), or `k8s` (Kubernetes Pods) |
| `--local-sandbox` | `BURL_LOCAL_SANDBOX` | `auto` | Per-job Linux user+mount+PID+IPC namespace sandbox for `--runner local` and `burl node --executor local`: `auto` (use `bwrap` when supported), `bwrap` (require Bubblewrap), or `none` |
| `--local-sandbox-ro-bind` | `BURL_LOCAL_SANDBOX_RO_BINDS` | *(none)* | Comma-separated extra host directories mounted read-only inside local `bwrap` sandboxes (e.g. `/opt/cuda,/srv/datasets`) |
| `--local-sandbox-gpu` | `BURL_LOCAL_SANDBOX_GPU` | `false` | Expose host GPU devices (`/dev/dri`, `/dev/kfd`, `/dev/nvidia*`) inside local `bwrap` sandboxes |
| `--default-repo` | `BURL_DEFAULT_REPO` | *(cwd)* | Default repository path or git URL in UI |
| `--allowed-repo-roots` | `BURL_ALLOWED_REPO_ROOTS` | *(unrestricted)* | Comma-separated parent directories permitted as local `repo_path` targets (managed `<data-dir>/repos/` is auto-allowed) |
| `--token` | `BURL_TOKEN` | *(none)* | Constant-time static Admin bearer token (`Authorization: Bearer`, cookie exchange via `/auth/token-login`, or `?token=` on WS upgrades) |
| `--trusted-auth-header` | `BURL_TRUSTED_AUTH_HEADER` | *(none)* | Trusted identity header from Tailscale / Cloudflare Access / OAuth2 Proxy |
| `--trusted-proxy-ips` | `BURL_TRUSTED_PROXY_IPS` | `127.0.0.1,::1` | Comma-separated proxy IPs permitted to assert `--trusted-auth-header` and `X-Forwarded-For` |
| `--oidc-issuer-url` | `BURL_OIDC_ISSUER_URL` | *(none)* | OIDC issuer URL (enables Discovery + PKCE SSO when paired with `--oidc-client-id`) |
| `--oidc-client-id` | `BURL_OIDC_CLIENT_ID` | *(none)* | OIDC OAuth2 client ID |
| `--oidc-client-secret` | `BURL_OIDC_CLIENT_SECRET` | *(none)* | Optional OIDC client secret (auto-redacted & stripped from child processes) |
| `--oidc-redirect-url` | `BURL_OIDC_REDIRECT_URL` | *(inferred)* | Explicit OIDC callback URL (`.../api/v1/auth/oidc/callback`) |
| `--oidc-provider-name` | `BURL_OIDC_PROVIDER_NAME` | `SSO` | Display label on the Web UI SSO sign-in button |
| `--oidc-scopes` | `BURL_OIDC_SCOPES` | `openid profile email groups` | Space-separated OIDC scopes requested during authorization |
| `--oidc-group-claim` | `BURL_OIDC_GROUP_CLAIM` | `groups` | ID-token / UserInfo claim containing group or role memberships |
| `--oidc-admin-group` / `--oidc-operator-group` / `--oidc-developer-group` / `--oidc-approver-group` / `--oidc-viewer-group` | `BURL_OIDC_*_GROUPS` | *(none)* | Comma-separated IdP group names mapped to Burl RBAC roles (highest matched role wins) |
| `--oidc-default-role` | `BURL_OIDC_DEFAULT_ROLE` | `developer` | Fallback RBAC role assigned to JIT-provisioned OIDC users when no group rule matches |
| `--session-ttl` | `BURL_SESSION_TTL` | `7d` | Lifetime of `HttpOnly` browser session cookies (e.g. `12h`, `7d`, `30d`) |
| `--local-auth` | `BURL_LOCAL_AUTH` | `false` | Enable local database username/password login on the sign-in screen (auto-enabled once any local password user exists) |
| `--bootstrap-admin-username` / `--bootstrap-admin-password` | `BURL_BOOTSTRAP_ADMIN_USERNAME` / `BURL_BOOTSTRAP_ADMIN_PASSWORD` | `admin` / *(none)* | Idempotently bootstrap an initial local Admin account with PBKDF2-HMAC-SHA256 password hash on startup |
| `--ldap-url` / `--ldap-start-tls` | `BURL_LDAP_URL` / `BURL_LDAP_START_TLS` | *(none)* / `false` | Pure-Rust LDAPv3 / Active Directory authentication (`ldaps://` or `ldap://` with optional StartTLS, custom CA PEM, service bind DN, and group-to-RBAC role mapping; also configurable live in **Settings → Team & Audit**) |
| `--cors-allowed-origins` | `BURL_CORS_ALLOWED_ORIGINS` | *(same-origin)* | Optional comma-separated allowed browser `Origin`s |
| `--allow-insecure-no-auth` | `BURL_ALLOW_INSECURE_NO_AUTH` | `false` | Permit non-loopback bind without auth |
| `--max-concurrent-jobs` | `BURL_MAX_CONCURRENT_JOBS` | `4` | Max concurrently executing jobs (excess jobs wait in queue; `0` = unlimited) |
| `--default-max-turns` | `BURL_DEFAULT_MAX_TURNS` | *(none)* | Default turn budget applied to new jobs when unset |
| `--default-max-cost-usd` | `BURL_DEFAULT_MAX_COST_USD` | *(none)* | Default estimated cost budget (USD) applied to new jobs when unset |
| `--max-job-age` | `BURL_MAX_JOB_AGE` | *(none)* | Optional retention window for terminal jobs (e.g. `30d`, `7d`, `24h`, `90m`) |
| `--max-audit-age` | `BURL_MAX_AUDIT_AGE` | *(none)* | Optional independent retention window for audit ledger records (survives job/worktree/Pod GC) |
| `--max-jobs` | `BURL_MAX_JOBS` | *(none)* | Optional maximum number of retained terminal jobs (oldest pruned first) |
| `--gc-interval-secs` | `BURL_GC_INTERVAL_SECS` | `300` | Interval in seconds between retention & orphaned worktree GC sweeps |
| `--rate-limit-rps` | `BURL_RATE_LIMIT_RPS` | `0` | Per-IP API rate limit in requests/sec (`0` = disabled) |
| `--rate-limit-burst` | `BURL_RATE_LIMIT_BURST` | `60` | Burst capacity for the per-IP API rate limiter |
| `--metrics-public` | `BURL_METRICS_PUBLIC` | `false` | Expose Prometheus `/metrics` without auth (useful for in-cluster scrapers) |
| `--shutdown-grace-secs` | `BURL_SHUTDOWN_GRACE_SECS` | `15` | Graceful shutdown drain timeout in seconds on `SIGTERM`/`SIGINT` |
| `--disable-preview` | `BURL_DISABLE_PREVIEW` | `false` | Disable the authenticated per-job live app preview reverse proxy |
| `--preview-allow-ports` | `BURL_PREVIEW_ALLOW_PORTS` | *(dev ports 1024–65535 minus DB/infra ports)* | Comma-separated TCP ports or ranges allowed for live app preview (e.g. `3000-3999,5173,8000-8999`) |
| `--container-image` | `BURL_CONTAINER_IMAGE` | `ghcr.io/burl-dev/burl-agent:latest` | Default OCI container image for `--runner container` (`docker`/`podman`) jobs |
| `--container-cli` | `BURL_CONTAINER_CLI` | *(auto: `docker` or `podman`)* | Optional explicit OCI CLI binary override (e.g. `nerdctl`, `/opt/podman/bin/podman`) |
| `--container-network` | `BURL_CONTAINER_NETWORK` | *(engine default)* | Container network mode (e.g. `none`, `bridge`, `slirp4netns`, or a custom network) |
| `--container-memory` | `BURL_CONTAINER_MEMORY` | *(unlimited)* | Optional container memory limit passed to `--memory` (e.g. `4g`) |
| `--container-cpus` | `BURL_CONTAINER_CPUS` | *(unlimited)* | Optional container CPU limit passed to `--cpus` (e.g. `2`) |
| `--container-pids-limit` | `BURL_CONTAINER_PIDS_LIMIT` | `512` | Maximum PIDs inside each agent container (`--pids-limit`) |
| `--container-selinux-relabel` | `BURL_CONTAINER_SELINUX_RELABEL` | *(none)* | Optional SELinux bind-mount relabel suffix (`Z` private or `z` shared) |
| `--podman-no-userns-keep-id` | `BURL_PODMAN_NO_USERNS_KEEP_ID` | `false` | Disable automatic `--userns=keep-id` when using Podman as the container engine |
| `--k8s-namespace` | `BURL_K8S_NAMESPACE` | `default` | Namespace for spawned Kubernetes agent Pods |
| `--k8s-image` | `BURL_K8S_IMAGE` | `ghcr.io/burl-dev/burl-agent:latest` | Agent Pod container image (ships `/usr/local/bin/burl` for headless `burl worker`) |
| `--k8s-service-account` | `BURL_K8S_SERVICE_ACCOUNT` | *(none)* | ServiceAccount attached to agent Pods (`automountServiceAccountToken` disabled when unset) |
| `--k8s-secret-name` | `BURL_K8S_SECRET_NAME` | *(none)* | K8s Secret injected via `envFrom` into agent Pods |
| `--k8s-pvc-name` | `BURL_K8S_PVC_NAME` | *(emptyDir)* | RWX PVC mounted at `/workspace` (per-job `subPath`) and `/burl-auth` (`provider-auth/<scope>`) |
| `--k8s-auth-pvc-name` | `BURL_K8S_AUTH_PVC_NAME` | *(`--k8s-pvc-name`)* | Optional dedicated RWX PVC mounted at `/burl-auth` for shared provider subscription tokens |
| `--k8s-pvc-mount-path` | `BURL_K8S_PVC_MOUNT_PATH` | *(none)* | Mount path inside `burl-server` Pod for the shared RWX workspaces PVC (enables IDE file/git access after Pods exit and shared provider auth storage) |
| `--auth-store-dir` | `BURL_AUTH_STORE_DIR` | *(`<pvc>/provider-auth` or `<data-dir>/provider-auth`)* | Shared storage directory for logged-in provider CLI subscription credentials (`shared/` and `users/<uid>/`) |
| `--k8s-cpu-request` / `--k8s-cpu-limit` | `BURL_K8S_CPU_REQUEST` / `BURL_K8S_CPU_LIMIT` | `250m` / `2` | CPU resources per agent Pod |
| `--k8s-memory-request` / `--k8s-memory-limit` | `BURL_K8S_MEMORY_REQUEST` / `BURL_K8S_MEMORY_LIMIT` | `512Mi` / `4Gi` | Memory resources per agent Pod |
| `--artifacts-dir` | `BURL_ARTIFACTS_DIR` | *(`<pvc>/artifacts` or `<data-dir>/artifacts`)* | Local or RWX PVC directory for pipeline step artifacts |
| `--s3-bucket` / `--s3-endpoint` | `BURL_S3_BUCKET` / `BURL_S3_ENDPOINT` | *(none)* | Optional S3-compatible bucket & custom endpoint (MinIO, R2, LocalStack) for durable pipeline artifacts |
| `--s3-region` / `--s3-prefix` | `BURL_S3_REGION` / `BURL_S3_PREFIX` | `us-east-1` / `burl-artifacts` | AWS/S3 region and object key prefix for pipeline artifacts |
| `--s3-access-key` / `--s3-secret-key` | `BURL_S3_ACCESS_KEY` / `BURL_S3_SECRET_KEY` | *(none)* | S3 credentials for AWS SigV4 artifact uploads/downloads (auto-redacted & stripped from child processes) |
| `--webhook-url` | `BURL_WEBHOOK_URL` | *(none)* | JSON webhook URL for job completion & approvals |
| `--webhook-secret` | `BURL_WEBHOOK_SECRET` | *(none)* | Shared secret sent in `X-Burl-Webhook-Secret` |
| `--slack-webhook-url` | `BURL_SLACK_WEBHOOK_URL` | *(none)* | Slack Incoming Webhook URL |
| `--public-url` | `BURL_PUBLIC_URL` | *(none)* | Public URL used for `?job=<id>` notification links & Web Push clicks |
| `--audit-webhook-url` | `BURL_AUDIT_WEBHOOK_URL` | *(none)* | Optional SIEM webhook URL receiving real-time secret-redacted JSON audit records |
| `--audit-webhook-secret` | `BURL_AUDIT_WEBHOOK_SECRET` | *(none)* | Optional shared secret sent in `X-Burl-Audit-Secret` header for SIEM webhooks |

---

## Security Model

- **Identity, Sessions & RBAC** — Supports local database accounts (PBKDF2-HMAC-SHA256 at 600,000 iterations), pure-Rust LDAPv3 / Active Directory authentication (`ldaps://` & StartTLS with RFC 4515 filter escaping and encrypted service bind passwords), OIDC Authorization Code + PKCE (`S256`) with JWKS RS/ES cryptographic verification, `HttpOnly; SameSite=Lax` (`Secure` on HTTPS) session cookies (stored as SHA-256 hashes in DB), scoped Personal Access Tokens (`burl_pat_...`, stored as SHA-256 hashes and shown once on creation), constant-time static token auth, and `--trusted-auth-header`. Remote compute nodes authenticate with revocable SHA-256-hashed `burl_node_...` tokens and job-scoped HMAC bundle tokens (`burl_bndl_...`). Centralized Axum RBAC guards enforce role permissions and Private/Shared job isolation on every REST endpoint and WebSocket upgrade, while an append-only `audit_events` ledger records all control-plane security actions.
- **Network, Preview & Browser Defenses** — Refuses non-loopback binds without auth; enforces `Host`, `Origin`, and `Sec-Fetch-Site` validation on API/WebSocket routes (blocking localhost drive-by CSRF, Cross-Site WebSocket Hijacking, and DNS rebinding); serves strict `Content-Security-Policy` (`frame-ancestors 'none'`) and `X-Frame-Options: DENY` headers; isolates the **Live App Preview** proxy behind authenticated job access, strict TCP port allowlisting (`--preview-allow-ports`), response header sanitization, and iframe sandboxing; verifies inbound Forge & Pipeline webhooks in constant time (`X-Hub-Signature-256`, `X-Gitea-Signature`, `X-Gitlab-Token`); omits query strings from HTTP trace logs; restricts `--trusted-auth-header` and `X-Forwarded-For` to `--trusted-proxy-ips`; enforces strict SSRF IP filtering (rejecting loopback, RFC1918 private, link-local/`169.254.169.254`, CGNAT, and multicast addresses across redirects) in Native `web_fetch`; supports per-IP token-bucket HTTP rate limiting.
- **Encryption at Rest & Secret Isolation** — Git credentials (HTTPS PATs & SSH private keys, global or personal per-user scope), Model Provider API keys, MCP/Knowledge tokens, Forge webhook secrets, Runtime Plugin secret env vars, and auto-generated Web Push VAPID private keys are encrypted at rest with **AES-256-GCM** (`BURL_ENCRYPTION_KEY`, or auto-generated `0600` `<data-dir>/.burl-master.key`), never returned in plaintext from Settings `GET` routes, and injected ephemerally via `GIT_ASKPASS` / `GIT_SSH_COMMAND` (cleaned up via RAII on drop). Control-plane secrets (`BURL_TOKEN`, `BURL_DATABASE_URL`, `BURL_ENCRYPTION_KEY`, `BURL_OIDC_CLIENT_SECRET`, `BURL_S3_SECRET_KEY`, `BURL_WEBHOOK_URL`, `BURL_WEBHOOK_SECRET`, `BURL_SLACK_WEBHOOK_URL`, `POSTGRES_PASSWORD`) and single-use worker tokens (`BURL_WORKER_TOKEN`, verified via constant-time SHA-256 and removed from `burl worker` env immediately on startup) are stripped from spawned agent, Git, tool, and PTY child environments. `SecretRedactor` scrubs API keys, cloud/git/Slack tokens, PEM private keys, `Authorization` headers, URL passwords, and dynamically registered runtime/DB/worker secrets across events, native checkpoints, and outbound webhooks.
- **Filesystem & Argument Jailing** — Workspace file/search/CRUD/diff/LSP endpoints and Native agent tools enforce canonicalized worktree jails, ignore symlinks pointing outside the worktree, block `.git` and protected system directories, optionally enforce `--allowed-repo-roots`, and validate git refs/models/prompts against CLI flag injection. On Linux hosts, `--local-sandbox auto|bwrap` (on both `burl serve --runner local` and `burl node --executor local`) wraps every job process, Native `burl worker`, and interactive PTY shell inside an unprivileged Bubblewrap (`CLONE_NEWUSER | CLONE_NEWNS | CLONE_NEWPID | CLONE_NEWIPC`) namespace with read-only host toolchains, private `/tmp` and `/burl-home`, and read-write access restricted strictly to that job's worktree.
- **Container & Kubernetes Hardening** — Docker/Podman agent containers enforce `--cap-drop=ALL`, `--security-opt=no-new-privileges:true`, configurable `--memory`/`--cpus`/`--pids-limit`, optional `--network none`, optional SELinux `:Z`/`:z` volume relabeling, and automatic `--userns=keep-id` for rootless Podman. Kubernetes Agent Pods run non-root (`uid/gid 10001`), drop `ALL` Linux capabilities, set `allowPrivilegeEscalation: false` and `RuntimeDefault` seccomp, disable ServiceAccount token auto-mounting unless explicitly requested, block cloud metadata egress (`169.254.169.254/32`), permit only narrow worker-bridge egress to Burl control-plane Pods, and disable control-plane host execution when `--runner k8s` is active.

---

## Deployment

### Standalone Linux Server (Production Binary + systemd)

Run Burl as a single self-contained Rust binary on any Linux VM or bare-metal server—with embedded SQLite WAL (or optional PostgreSQL), local `git worktree` isolation, and automatic Docker/Podman detection for ephemeral `rust`/`python`/`gcc` build & test containers.

#### 1. Choose & Install the Prebuilt Binary

Every Burl release includes the same single `burl` binary (which serves the control plane + embedded Web UI via `burl serve`, joins a fleet as a remote compute node via `burl node`, runs headless workers via `burl worker`, and acts as the remote CLI via `burl run` / `ls` / `logs` / `attach`). Pick the artifact matching your OS and architecture:

| Release Artifact | Target Platform | Compatibility & Intended Use |
| --- | --- | --- |
| `burl-vX.Y.Z-x86_64-unknown-linux-gnu.tar.gz` | Linux `amd64` / `x86_64` | Built against **glibc 2.31** — works on Debian 11+, Ubuntu 20.04/22.04/24.04+, RHEL/AlmaLinux/Rocky 9+, and newer Linux servers & compute nodes |
| `burl-vX.Y.Z-aarch64-unknown-linux-gnu.tar.gz` | Linux `arm64` / `aarch64` | Built against **glibc 2.31** — works on ARM64 servers, Raspberry Pi 4/5 (64-bit), AWS Graviton, and Oracle/Ampere Linux hosts |
| `burl-vX.Y.Z-aarch64-apple-darwin.tar.gz` | macOS Apple Silicon (`M1`–`M4`) | Native macOS CLI client, local single-node server, or macOS remote compute node (`burl node`) |
| `burl-vX.Y.Z-x86_64-apple-darwin.tar.gz` | macOS Intel (`x86_64`) | Native Intel macOS CLI client, local server, or remote compute node |
| `burl-X.Y.Z.tgz` | Kubernetes (Helm v3) | Packaged Helm chart for deploying HA `burl` + `burl-agent` Pods on Kubernetes |
| `SHA256SUMS.txt` | All platforms | SHA-256 checksums for verifying downloaded release archives |

Download the archive matching your Linux architecture from **GitHub Releases** and verify its checksum:

```bash
REPO="burl-dev/BurlIDE" # replace with your GitHub org/repo if forked
VERSION="v1.6.10"
ARCH="x86_64-unknown-linux-gnu" # or aarch64-unknown-linux-gnu
ARCHIVE="burl-${VERSION}-${ARCH}.tar.gz"

curl -fsSLO "https://github.com/${REPO}/releases/download/${VERSION}/${ARCHIVE}"
curl -fsSLO "https://github.com/${REPO}/releases/download/${VERSION}/SHA256SUMS.txt"
sha256sum -c --ignore-missing SHA256SUMS.txt

tar -xzf "${ARCHIVE}"
sudo install -m 0755 "burl-${VERSION}-${ARCH}/burl" /usr/local/bin/burl
burl --version
```

#### 2. Create Service User, Directories & Environment File

```bash
sudo useradd --system --create-home --home-dir /var/lib/burl --shell /bin/bash burl
sudo mkdir -p /var/lib/burl /srv/repos /etc/burl
sudo chown -R burl:burl /var/lib/burl /srv/repos

# Optional: allow `burl` to spawn ephemeral build/test containers (or run `--runner container`)
sudo usermod -aG docker burl
```

Create `/etc/burl/burl.env` (`0600`, owned by `burl:burl`):

```bash
sudo install -o burl -g burl -m 0600 /dev/null /etc/burl/burl.env
sudo tee /etc/burl/burl.env >/dev/null <<EOF
# Network & Reverse Proxy
BURL_HOST=127.0.0.1
BURL_PORT=3080
BURL_PUBLIC_URL=https://burl.example.com
BURL_TRUSTED_PROXY_IPS=127.0.0.1,::1

# Storage & Workspace Boundaries
BURL_DATA_DIR=/var/lib/burl
BURL_DEFAULT_REPO=/srv/repos
BURL_ALLOWED_REPO_ROOTS=/srv/repos
# Optional: switch from embedded SQLite WAL to PostgreSQL
# BURL_DATABASE_URL=postgres://burl:password@127.0.0.1:5432/burl

# Auth & Encryption at Rest (generate unique secrets with: openssl rand -hex 32)
BURL_TOKEN=$(openssl rand -hex 32)
BURL_ENCRYPTION_KEY=$(openssl rand -hex 32)

# Execution Runner
# - `local` runs jobs in isolated git worktrees and auto-detects Docker/Podman
#   for ephemeral rust/python/gcc/node/go build & test containers (or uses host toolchains).
# - `docker` / `podman` runs the agent itself inside hardened containers (set BURL_HOST=0.0.0.0
#   or BURL_CONTROL_PLANE_URL so containers can reach the control plane).
BURL_RUNNER=local

# Guardrails & Retention
BURL_MAX_CONCURRENT_JOBS=4
BURL_MAX_JOB_AGE=30d
BURL_RATE_LIMIT_RPS=20
BURL_RATE_LIMIT_BURST=60

# Optional LLM Provider Key (or configure providers in Web UI -> Settings)
# ANTHROPIC_API_KEY=sk-ant-...
EOF
```

#### 3. Configure & Start `systemd`

Create `/etc/systemd/system/burl.service`:

```ini
[Unit]
Description=Burl Agentic IDE & Control Plane
After=network-online.target docker.service
Wants=network-online.target

[Service]
Type=simple
User=burl
Group=burl
WorkingDirectory=/var/lib/burl
EnvironmentFile=/etc/burl/burl.env
ExecStart=/usr/local/bin/burl serve
Restart=on-failure
RestartSec=5
TimeoutStopSec=25
LimitNOFILE=65536

# Service hardening
NoNewPrivileges=true
PrivateTmp=true
ProtectSystem=strict
ProtectHome=read-only
ReadWritePaths=/var/lib/burl /srv/repos

[Install]
WantedBy=multi-user.target
```

Enable, start, and verify the service:

```bash
sudo systemctl daemon-reload
sudo systemctl enable --now burl
sudo systemctl status burl
curl -fsS http://127.0.0.1:3080/api/v1/health
```

#### 4. Terminate TLS with a Reverse Proxy (WebSocket-Enabled)

**Caddy** (automatic HTTPS + WebSockets out of the box):

```caddyfile
burl.example.com {
    reverse_proxy 127.0.0.1:3080
}
```

**Nginx** (ensure WebSocket upgrade headers and long read timeouts are enabled for live streams & PTYs):

```nginx
server {
    listen 443 ssl http2;
    server_name burl.example.com;

    ssl_certificate     /etc/letsencrypt/live/burl.example.com/fullchain.pem;
    ssl_certificate_key /etc/letsencrypt/live/burl.example.com/privkey.pem;

    client_max_body_size 100m;

    location / {
        proxy_pass http://127.0.0.1:3080;
        proxy_http_version 1.1;
        proxy_set_header Host $host;
        proxy_set_header X-Real-IP $remote_addr;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto $scheme;
        proxy_set_header Upgrade $http_upgrade;
        proxy_set_header Connection "upgrade";
        proxy_read_timeout 3600s;
    }
}
```

> **Note:** Because `BURL_PUBLIC_URL` starts with `https://`, Burl automatically marks browser session cookies `Secure`, so always sign in over the HTTPS reverse-proxy URL (or use `BURL_TOKEN` via the CLI).

### Docker & Docker Compose (with PostgreSQL)

```bash
export POSTGRES_PASSWORD="replace-with-strong-db-password"
export BURL_TOKEN="replace-with-strong-token"
export ANTHROPIC_API_KEY="sk-ant-..."

docker compose -f deploy/docker-compose.yml up --build -d
```

To enable ephemeral `rust`/`python`/`gcc`/`node`/`go` build & test containers from Docker Compose via the host Docker daemon, add the opt-in sandbox overlay:

```bash
mkdir -p .burl-data && chmod 777 .burl-data
DOCKER_GID=$(stat -c '%g' /var/run/docker.sock) \
BURL_HOST_DATA_DIR="$PWD/.burl-data" \
BURL_HOST_REPO="$PWD" \
  docker compose -f deploy/docker-compose.yml -f deploy/docker-compose.sandbox.yml up --build -d
```

To build standalone images:

```bash
# Burl control-plane server image
docker build -f deploy/Dockerfile -t ghcr.io/burl-dev/burl:latest .

# Self-contained Rust `burl worker` image for Docker/Podman & Kubernetes Native agent Pods (zero Node/Python deps)
docker build -f deploy/Dockerfile.agent -t ghcr.io/burl-dev/burl-agent:latest .
```

### Remote Compute Nodes (`burl node` Fleet — Non-K8s Scale-Out)

Outside of Kubernetes, you can run a central Burl control server and attach any number of remote compute machines (Linux servers, GPU boxes, Apple Silicon Macs, or Docker/Podman hosts) using the same `burl` binary. Nodes connect **outbound** over WebSocket to the control plane—no inbound firewall ports are required on worker hosts.

1. **Start the control server** in either:
   - **Pure fleet mode (`--runner nodes`)** — every job dispatches to a matching connected compute node.
   - **Hybrid mode (`--runner local` / `container` / `docker` / `podman`)** — untagged jobs execute locally on the server while any job with runner tags dispatches to a matching remote compute node.
   Set `--public-url` or `--control-plane-url` to the URL reachable by your remote nodes (e.g. `https://burl.example.com`).
2. **Enroll a compute node** in **Settings → Compute Nodes** (Admin) to generate a one-time `burl_node_...` token, initial tags (e.g. `gpu, rust`), and concurrency limit.
3. **Start the node daemon** on the remote machine:

```bash
# Host executor (local git worktrees; uses host tools + auto-detects Docker/Podman for `burl container-run`)
burl node \
  --url https://burl.example.com \
  --token burl_node_... \
  --tags linux,amd64,gpu,rust \
  --max-jobs 4

# Or run jobs isolated inside Docker/Podman containers on the compute node
burl node \
  --url https://burl.example.com \
  --token burl_node_... \
  --executor container \
  --tags linux,docker,gpu \
  --max-jobs 4
```

4. **Target nodes when launching jobs**:
   - Leave **Compute Node Tags** blank in fleet mode to schedule onto the least-loaded online node.
   - Specify capability tags (e.g. `gpu, rust` in the UI or `burl run --tag gpu --tag rust "..."`) to match nodes advertising all required tags.
   - Pin a specific machine using the implicit `node:<name>` tag (e.g. `node:gpu-box-01`).
   - Managed **Projects** automatically transfer via authenticated `git bundle` download/upload so diffs, IDE file browsing, interactive terminals, and **Apply to Project** work seamlessly across remote hosts.

To run a compute node as a persistent Linux service, install the `burl` binary and create `/etc/systemd/system/burl-node.service`:

```ini
[Unit]
Description=Burl Remote Compute Node
After=network-online.target docker.service
Wants=network-online.target

[Service]
Type=simple
User=burl
WorkingDirectory=/var/lib/burl-node
EnvironmentFile=/etc/burl/node.env
ExecStart=/usr/local/bin/burl node
Restart=on-failure
RestartSec=5s

[Install]
WantedBy=multi-user.target
```

With `/etc/burl/node.env` (`chmod 600`):

```dotenv
BURL_URL=https://burl.example.com
BURL_NODE_TOKEN=burl_node_replace-with-enrolled-token
BURL_NODE_EXECUTOR=local
BURL_NODE_TAGS=linux,amd64,rust
BURL_NODE_MAX_JOBS=4
BURL_NODE_DATA_DIR=/var/lib/burl-node
```

### Kubernetes (Helm)

```bash
# 1. Create a secret with your runtime config (Postgres DSN, Burl token, optional webhooks)
kubectl create namespace burl
kubectl -n burl create secret generic burl-runtime-secrets \
  --from-literal=BURL_TOKEN="replace-with-strong-token" \
  --from-literal=BURL_DATABASE_URL="postgres://burl:password@postgres:5432/burl" \
  --from-literal=BURL_ENCRYPTION_KEY="replace-with-strong-encryption-key"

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

The Helm chart ships with least-privilege RBAC (`pods`, `pods/log`, `pods/exec`), automatic `BURL_CONTROL_PLANE_URL` wiring for headless `burl worker` Pods, dedicated `/api/v1/health/live` & `/api/v1/health/ready` probes, optional shared RWX PVC mounting onto the `burl` Deployment (`/var/lib/burl/workspaces`), optional Prometheus scrape annotations, WebSocket-ready Ingress annotations, and a default `NetworkPolicy` that denies all inbound traffic to agent Pods, allows narrow worker-bridge egress to Burl control-plane Pods, and blocks egress to cloud instance metadata (`169.254.169.254/32`).

### CI/CD & Release Pipelines (GitHub Actions & Forgejo)

- **GitHub CI (`.github/workflows/ci.yml`):**
  - Runs web typecheck/build, `cargo test --workspace --locked`, `cargo clippy --workspace --all-targets --locked -- -D warnings`, Helm lint/template, and Docker smoke builds on pushes and pull requests to `main`.
- **GitHub Releases (`.github/workflows/release.yml`) & Forgejo Releases (`.forgejo/workflows/test-and-push.yml`):**
  - Triggered by pushing a semver tag (e.g. `git tag -a v1.6.8 -m "Release v1.6.8" && git push origin main v1.6.8`) or via `workflow_dispatch`.
  - **Release Notes:** Both pipelines run `scripts/extract-release-notes.sh <tag>` to populate the release body automatically from the matching `## [<version>]` section in `CHANGELOG.md` (falling back to the annotated git tag message and commit log if no changelog entry exists).
  - **Release Procedure:**
    1. Move completed items from `## [Unreleased]` in `CHANGELOG.md` under a new `## [X.Y.Z] - YYYY-MM-DD` heading.
    2. Bump the version in `Cargo.toml`, `web/package.json`, `web/package-lock.json`, `deploy/helm/burl/Chart.yaml`, and `deploy/helm/burl/values.yaml`, then refresh `Cargo.lock` and `web/dist`.
    3. Verify builds and tests (`cd web && npm run build`, `cargo test --workspace`, `cargo clippy --workspace --all-targets -- -D warnings`).
    4. Commit, create an annotated tag (`git tag -a vX.Y.Z -m "Release vX.Y.Z: <summary>"`), and push (`git push origin main vX.Y.Z`).
  - Publishes:
    - **Prebuilt binaries** (`linux/x86_64` and `linux/aarch64` built against **glibc 2.31+** for Debian 11+/Ubuntu 20.04+/RHEL/AlmaLinux/Rocky 9+, plus `macos/aarch64` and `macos/x86_64` on GitHub) + `SHA256SUMS.txt` attached to the release.
    - **Multi-arch container images** (`linux/amd64`, `linux/arm64`) to `ghcr.io/<owner>/burl` + `burl-agent` (GitHub) and the configured internal registry (Forgejo).
    - **Packaged Helm chart** (`burl-<version>.tgz` attached to the release and pushed as an OCI chart to `oci://ghcr.io/<owner>/charts/burl` on GitHub).

---

## API Overview

| Method & Path | Purpose |
| --- | --- |
| `GET /api/v1/health` | Unauthenticated health check (`503` if DB ping fails or server is draining; reports `auth_required` & `oidc_enabled`) |
| `GET /api/v1/health/live` | Unauthenticated lightweight process liveness probe (`200 OK`) |
| `GET /api/v1/health/ready` | Unauthenticated DB-backed readiness probe (`503` when DB unreachable or draining) |
| `GET /api/v1/auth/oidc/login`, `/callback` | OIDC Authorization Code + PKCE login redirect & callback (issues `HttpOnly` `burl_session` cookie) |
| `POST /api/v1/auth/login` | Unified username/email + password login against local PBKDF2 database accounts and/or LDAP/AD directory |
| `POST /api/v1/auth/token-login`, `POST /api/v1/auth/logout` | Exchange static token or PAT for a `burl_session` cookie; revoke current session cookie |
| `GET /api/v1/me`, `POST /api/v1/me/password` | Current authenticated actor identity, RBAC permission flags, and self-service local password change |
| `GET/POST /api/v1/me/tokens`, `DELETE /{id}` | Self-service Personal Access Token (`burl_pat_...`) listing, creation, and revocation |
| `GET/POST /api/v1/me/templates`, `DELETE /{id}` | Server-persisted per-user Job Templates |
| `GET/POST /api/v1/me/push-subscriptions`, `DELETE /{id}`, `POST /test` | Retrieve server VAPID public key, register/list/remove per-device Web Push subscriptions, and send a test push |
| `GET/POST /api/v1/users`, `DELETE /{id}`, `PATCH /{id}/role`, `PUT /{id}/password` | Team user roster, Admin local user creation/deletion, role & status management, and password resets |
| `GET/PUT /api/v1/settings/ldap`, `POST /api/v1/settings/ldap/test` | Configure encrypted LDAP/Active Directory authentication and run live bind/search diagnostics (Admin) |
| `GET/POST /api/v1/nodes`, `PATCH/DELETE /{id}` | List live remote compute nodes, enroll new `burl node` tokens, edit tags/concurrency/draining, and revoke nodes |
| `GET /api/v1/nodes/connect` | Outbound authenticated WebSocket transport (`Bearer burl_node_...`) for remote `burl node` daemons |
| `GET /api/v1/audit/events` | Append-only control-plane security audit log (Operator/Admin; filterable by `action`, `actor_id`, `resource_id`) |
| `GET /metrics`, `GET /api/v1/metrics` | Prometheus text exposition metrics (auth-gated unless `--metrics-public`) |
| `GET /api/v1/info` | Server version, active runner, store, schema version, encryption key source, OIDC/auth/preview/retention/rate-limit/concurrency/budget config, PVC & notification status |
| `GET /api/v1/agents` | Available agent runtimes, detected binaries/providers, and user-defined Runtime Plugins |
| `GET /api/v1/models` | Aggregated live-discovered models across all configured Model Providers (`/api/tags`, `/v1/models`) |
| `GET /api/v1/repos`, `POST /api/v1/repos/clone` | Discover local/cached Git repositories or clone/fetch a remote HTTPS/SSH repo into `<data-dir>/repos/` |
| `GET /api/v1/jobs`, `POST /api/v1/jobs` | List visible jobs or launch a new job (local path or remote Git URL, `shared` / `private` visibility, optional `plugin_id`, `max_turns` & `max_cost_usd` guardrails; enforces monthly spend caps) |
| `GET /api/v1/jobs/{id}`, `DELETE /api/v1/jobs/{id}`, `GET /jobs/{id}/presence` | Inspect job, delete job & clean up worktree/container/Pod/PVC subPath, or query live presence participants |
| `POST /api/v1/jobs/{id}/cancel`, `/retry`, `/resume` | Cancel (including queued or cross-replica jobs), retry, or resume Native Rust job from checkpoint |
| `GET /api/v1/jobs/{id}/checkpoints`, `POST /api/v1/jobs/{id}/rewind` | List per-turn workspace & conversation checkpoints and time-travel rewind a job back to a selected turn |
| `POST /api/v1/jobs/{id}/pause`, `/unpause`, `/steer` | Live human-in-the-loop pause/unpause & mid-run steering (including structured inline diff review comments) |
| `POST /api/v1/jobs/{id}/approvals/{request_id}` | Approve or deny a pending tool call (works across HA replicas & container/K8s `burl worker` runs, stamped with actor identity) |
| `GET/POST /api/v1/projects`, `GET/PATCH/DELETE /api/v1/projects/{id}` | Create/manage Projects (from uploaded files, cloned Git URL, or local repo), list tasks/jobs, and browse project files |
| `POST /api/v1/projects/{id}/files/upload`, `POST /api/v1/projects/{id}/jobs/{job_id}/apply` | Upload files into a managed Project or merge/squash a completed job's branch back into the Project |
| `GET/POST /api/v1/projects/{id}/tasks`, `PATCH/DELETE /{task_id}`, `POST /{task_id}/launch` | Manage Project task boards and launch linked agent jobs straight from tasks |
| `WS /api/v1/worker/jobs/{id}/bridge`, `POST /api/v1/worker/jobs/{id}/container-exec` | Authenticated WebSocket bridge for headless `burl worker` and job-scoped HMAC endpoint for ephemeral build/test containers |
| `GET /api/v1/jobs/{id}/events` | Fetch persisted (secret-redacted) job events (`?after_seq=N&limit=M`) |
| `WS /api/v1/jobs/{id}/stream?after_seq=N` | Zero-gap replay + live job event stream + live multi-user presence updates |
| `WS /api/v1/stream` | Multiplexed live dashboard snapshot & visibility-filtered job updates |
| `GET /api/v1/jobs/{id}/files`, `/files/index`, `/files/search`, `POST /files/mkdir`, `/files/rename`, `GET/PUT/DELETE /file` | Jailed workspace file tree, `Cmd+P` index, `Cmd+Shift+F` text search & file/folder CRUD (local, Docker/Podman, K8s RWX PVC, or K8s `pods/exec`) |
| `GET /api/v1/jobs/{id}/lsp/status`, `WS /api/v1/jobs/{id}/lsp/{language}` | Detect available workspace language servers and proxy JSON-RPC LSP sessions into CodeMirror 6 |
| `GET /api/v1/jobs/{id}/ports`, `ANY /api/v1/jobs/{id}/preview/{port}[/{*path}]` | Discover active dev-server ports in a job workspace and reverse-proxy authenticated live app previews (HTTP + WebSocket) |
| `GET /api/v1/jobs/{id}/git/status`, `/diff`, `/branches`, `/log`, `/forge`, `POST /stage`, `/unstage`, `/discard`, `/checkout`, `/fetch`, `/pull`, `/commit`, `/push`, `/pr` | Full worktree Git workflow with per-user Git authorship, ephemeral encrypted credential injection, and native Forgejo/Gitea/GitHub/GitLab API PR creation |
| `WS /api/v1/jobs/{id}/terminal` | Attachable persistent local PTY shell, Docker/Podman container exec TTY, or Kubernetes `pods/exec` TTY (`input`, `output`, `resize`) |
| `GET/POST /api/v1/comparisons`, `GET/DELETE /api/v1/comparisons/{id}`, `POST /api/v1/comparisons/{id}/promote` | Launch and manage parallel "Best-of-N" Model Arena runs and promote the winning workspace/branch |
| `GET /api/v1/analytics/usage`, `GET /api/v1/analytics/usage/export` | Aggregated cost, token, job, and duration analytics (by day, model, agent, user, repo) + CSV export |
| `GET/PUT /api/v1/settings/spend-limits` | Configure global and per-user monthly USD spend caps (soft warning vs. hard block enforcement) |
| `GET/POST /api/v1/settings/git-credentials`, `DELETE /{id}` | Manage AES-256-GCM encrypted Git HTTPS PATs & SSH private keys (Team Global or Personal per-user scope) |
| `GET/POST /api/v1/settings/providers`, `DELETE /{id}`, `POST /{id}/test` | Manage & test Model Providers (Ollama, LM Studio, vLLM, OpenAI-compatible, Anthropic) |
| `GET/POST /api/v1/settings/runtimes`, `PUT /{kind}`, `POST /{kind}/test` | Manage & health-check Native Rust & external CLI runtime overrides (binary, model, args, env & secret env vars) |
| `GET/POST /api/v1/settings/runtime-plugins`, `DELETE /{id}`, `POST /{id}/test` | Manage & health-check user-defined pluggable CLI/ACP agent runtime plugins |
| `GET/PUT /api/v1/settings/cli-config/{tool}`, `POST /{tool}/sync` | Read, validate/write, or sync Burl Model Providers into `opencode.json` & Pi `models.json` |
| `GET/POST /api/v1/forge/integrations`, `DELETE /{id}`, `POST /{id}/rotate`, `POST /api/v1/webhooks/forge/{id}` | Manage Forgejo/Gitea/GitHub/GitLab bot integrations & receive signed inbound issue/PR `@burl` webhook triggers |
| `GET /api/v1/jobs/{id}/audit`, `/audit/export?format=json\|jsonl\|csv` | Per-job tamper-evident SHA-256 hash-chained command & file-change audit trail + compliance export |
| `GET /api/v1/audit/commands`, `/audit/changes`, `/audit/export` | Cross-job filterable audit ledger (`job_id`, `repo`, `agent`, `command`, `path_glob`, `exit_status`, `since`, `until`) + export |
| `GET/POST /api/v1/settings/policies`, `DELETE /{id}`, `POST /reset` | Manage pre-execution command & file-path guardrail policies (`allow` / `require_approval` / `deny`) |
| `POST /api/v1/notifications/test` | Send a test ping to configured Webhook / Slack channels |
| `GET /api/v1/pipelines/templates`, `POST /api/v1/pipelines/import` | Fetch built-in starter pipeline templates (RAG, Issue-to-PR, Maintenance) or import `.burl/pipelines/*.yaml` from a Git repo |
| `GET/POST /api/v1/pipelines`, `GET/PUT/DELETE /api/v1/pipelines/{id}` | List, create, inspect (with DAG layers), update, or delete multi-stage Job Pipelines (RBAC & visibility enforced) |
| `POST /api/v1/pipelines/{id}/runs`, `POST /api/v1/pipelines/{id}/webhook/rotate` | Trigger a pipeline run with optional `inputs` map, or rotate its HMAC-SHA256 inbound webhook secret |
| `POST /api/v1/webhooks/pipelines/{id}` | Public inbound webhook trigger verified in constant time via `X-Hub-Signature-256: sha256=<hmac>` |
| `GET /api/v1/pipeline-runs`, `GET /{run_id}`, `POST /{run_id}/cancel`, `POST /{run_id}/steps/{key}/approve` | Inspect live pipeline run status/steps/outputs, cancel an active run, or resolve a standalone Approval Gate |
| `GET /api/v1/pipeline-runs/{run_id}/artifacts`, `GET /api/v1/artifacts/{id}/download` | List harvested step artifacts (SHA-256, size, storage kind) and download artifact contents |
| `GET/POST /api/v1/settings/mcp-servers`, `DELETE /{id}`, `POST /{id}/test` | Manage & health-check encrypted MCP Servers (`stdio`, `sse`, `streamable_http`) |
| `GET/POST /api/v1/settings/knowledge-sources`, `DELETE /{id}`, `POST /{id}/test` | Manage & health-check encrypted Knowledge Sources (`pgvector`, `qdrant`, `weaviate`, `docs_mcp`, `http_search`, `local_docs`) |

---

## Roadmap

### Phase 6 — Production Reliability, Migrations & Full HA Parity (Completed)
- **6A — Versioned Migrations & Cross-Replica Control Plane (Completed):** Numbered transactional schema migrations (`schema_migrations`) for SQLite & PostgreSQL with advisory locks, plus PostgreSQL `burl_control_commands` `LISTEN/NOTIFY` routing for live `cancel` / `pause` / `unpause` / `steer` / `approve` actions across stateless replicas.
- **6B — Kubernetes IDE Parity & Operational Lifecycle (Completed):** Full `Code` and `Diff & Git` workspace parity on `k8s-pod` runners (shared RWX PVC mounts + `pods/exec` fallback), startup K8s Pod reconciliation & log re-attachment, DB-backed `/api/v1/health`, `/api/v1/health/live`, and `/api/v1/health/ready` probes, and graceful `SIGTERM`/`SIGINT` shutdown draining.
- **6C — Retention, Disk Hygiene & Observability (Completed):** Configurable job/event retention policies (`--max-job-age`, `--max-jobs`), automatic orphaned git worktree GC, Prometheus `/metrics`, and per-IP token-bucket HTTP rate limiting.

### Phase 7 — Daily-Driver IDE Ergonomics & CLI Client (Completed)
- **7A — Burl CLI Client (Completed):** Remote `burl run`, `burl ls`, `burl logs -f`, `burl cancel`, and `burl attach` subcommands talking to the REST/WebSocket API.
- **7B — Web IDE Power Tools & Full Git Repo Management (Completed):** Remote Git URL cloning & managed repo cache (`<data-dir>/repos/`) in local mode + discovered repo picker under `--allowed-repo-roots`, encrypted **Git HTTPS Token & SSH Key** credential management (injected ephemerally via `GIT_ASKPASS`/`GIT_SSH_COMMAND` & auto-redacted), **Model Providers & Agent Runtime Configuration** (Ollama / LM Studio / vLLM / OpenAI / Anthropic endpoints with live model discovery picker in `NewJobModal`, plus in-browser OpenCode / Pi / CLI runtime config, env vars, provider sync & health checks), expanded `GitDiffPane` controls (per-file stage/unstage, discard, branch switch, fetch/pull, commit log), workspace-wide search (`Cmd/Ctrl+Shift+F`), file create/rename/delete in `CodeExplorerPane`, and Markdown/JSON transcript export.
- **7C — Long-Run Performance & Browser Alerts (Completed):** Windowed `JobEventStream` rendering for multi-hour jobs plus opt-in browser Desktop Notifications and unread `(N) Burl` tab badges on job completion or pending approvals.

### Phase 8 — Agent Change & Command Audit Trail (Completed)
- **8A — Structured File-Change & Command Audit Store (Completed):** Versioned `job_file_changes` and `job_command_runs` tables in `burl-store` (SQLite & PostgreSQL) capturing every shell command executed by agents (args, cwd, duration, exit code, redacted output excerpt, HITL approval outcome) and every file mutation (`created`/`modified`/`deleted`/`renamed`, unified diff patch, before/after SHA-256 hashes, line stats, plus post-command `git diff` reconciliation for indirect shell edits).
- **8B — Audit Trail Explorer UI, Search & Compliance Export (Completed):** Dedicated **Audit Trail** tab (`AuditTrailPane`) in the Web IDE with filterable Commands Executed & Files Changed timelines and jump-to-event links, global cross-job audit query APIs (`GET /api/v1/jobs/{id}/audit`, `/api/v1/audit/commands`, `/api/v1/audit/changes`), tamper-evident SHA-256 hash chaining, independent retention past worktree GC, and one-click JSON / JSONL / CSV / SIEM export.
- **8C — Command & Path Policy Guardrails (Completed):** Configurable pre-execution `allow` / `require_approval` / `deny` rules for shell command patterns and sensitive file paths, automatically gating flagged actions via HITL approvals and logging every policy decision.

### Phase 9 — Multi-User Identity, RBAC & Enterprise OIDC (Completed)
- **9A — Multi-User Identity, Sessions & Ownership Attribution (Completed):** `users`, `sessions`, `api_tokens`, `audit_events`, and `user_templates` tables in `burl-store` (SQLite & PostgreSQL migration v6) with `GET /api/v1/me`, `HttpOnly; SameSite=Lax` (`Secure` on HTTPS) `burl_session` cookies, scoped Personal Access Tokens (`burl_pat_...`), job ownership (`created_by`/`created_by_name`) & `visibility` (`private` | `shared`), actor attribution (`actor_id`/`actor_name`) on HITL events and Phase 8 audit records, per-user Git author (`GIT_AUTHOR_NAME`/`GIT_AUTHOR_EMAIL`) injection, per-user scoped Git credentials, server-persisted per-user **Job Templates**, **All / Mine / Team** sidebar filters, and live multi-user presence indicators.
- **9B — Role-Based Access Control (RBAC) & Audit Logging (Completed):** Built-in `Admin`, `Operator`, `Developer`, `Approver`, and `Viewer` roles enforced centrally across Axum middleware, REST handlers, and WebSocket upgrades, plus an append-only `audit_events` control-plane log (`GET /api/v1/audit/events`) recording logins, logouts, token lifecycle events, user/role changes, tool approvals, steering, terminal attaches, and `git push` / `pr create` actions.
- **9C — OIDC / OAuth2 Single Sign-On (SSO) (Completed):** Standards-based OpenID Connect Authorization Code Flow with PKCE (`S256`), automatic `/.well-known/openid-configuration` discovery + JWKS RS256/RS384/RS512/ES256/ES384 verification via `ring`, JIT user provisioning, configurable `groups`/`roles` claim mapping onto Burl RBAC roles, Web UI SSO + cookie-backed token login gate, User Profile menu, self-service PAT management, and Admin Team & Audit drawer tab.

### Phase 10 — Job Pipelines (DAGs), Artifacts & RAG / Knowledge Workflows (Completed)
- **10A — Multi-Stage Job Pipelines (DAG Engine) (Completed):** Versioned migration v7 (`pipelines`, `pipeline_runs`, `pipeline_steps`, `pipeline_artifacts` for SQLite & PostgreSQL), YAML/JSON DAG composition with parallel fan-out/fan-in, conditional edges (`on_success` / `on_failure` / `always`), per-stage retries, per-step K8s container image & CPU/memory resource overrides, standalone **Approval Gate** stages, `.burl/pipelines/*.yaml` repo import, and a top-level **Jobs | Pipelines** Web UI workspace with an interactive **DAG Graph View** (clicking any stage opens its Job Timeline / Diff / Code / Terminal).
- **10B — Artifacts, Shared Volumes & Triggers (Completed):** Typed structured step outputs (`$BURL_STEP_OUTPUT_FILE`) and file artifacts (`$BURL_ARTIFACT_DIR`, `output_artifacts`) persisted to `<data-dir>/artifacts`, K8s RWX PVC subPaths (`/burl-artifacts`), or S3-compatible object storage (`--s3-bucket`, `--s3-endpoint`, `--s3-region`, `--s3-access-key`, `--s3-secret-key`) with automatic downstream staging (`$BURL_INPUT_ARTIFACTS_DIR`) and secret redaction, plus 5-field UTC **cron schedules** and constant-time HMAC-SHA256 signed **inbound webhook triggers**.
- **10C — RAG / Knowledge Integration & MCP Wiring (Completed):** Encrypted-at-rest **MCP Server** (`stdio`, `sse`, `streamable_http`) & **Knowledge Source** (`pgvector`, `qdrant`, `weaviate`, `docs_mcp`, `http_search`, `local_docs`) configuration, live connection health checks, automatic stage runtime env injection (`BURL_MCP_SERVERS_JSON`, `BURL_KNOWLEDGE_SOURCES_JSON`), **Settings → MCP & RAG** UI tab, and 3 built-in starter pipeline templates (**RAG: Document Ingestion → Chunk & Embed → Retrieval Eval**, **Issue-to-PR**, and **Scheduled Repo Maintenance**).

### Phase 11 — First-Class Native Burl Agent & Containerized K8s Worker (Completed)
- **11A — Containerized Native Worker (`burl worker`) for Kubernetes (Completed):** Headless `burl worker` subcommand packaged into `deploy/Dockerfile.agent` (multi-stage Rust build, non-root UID 10001, zero Node/Python CLI dependencies) connected via an authenticated single-use WebSocket bridge (`WS /api/v1/worker/jobs/{id}/bridge`) with Helm `BURL_CONTROL_PLANE_URL` & `NetworkPolicy` egress wiring so `--runner k8s` runs Native Rust Agent Pods with full HITL pause/unpause, live steering, interactive tool approvals, audit capture forwarding, and durable turn checkpoints.
- **11B — Production-Grade Native Agent Capabilities (Completed):** Live SSE token-by-token streaming (`AgentMessageDelta` across Anthropic, OpenAI-compatible & Ollama with non-streaming JSON fallback), parallel read-only tool execution (`JoinSet`), automatic context-window compaction (`BURL_NATIVE_COMPACT_TOKENS`), expanded jailed tools (`find_files`, atomic multi-hunk & unified-diff `apply_patch`, `delete_file`, `git_status`, `git_diff`, policy-gated SSRF-protected `web_fetch`), and automatic `.burl/AGENTS.md` / `AGENTS.md` / `CLAUDE.md` project instructions + prompt profiles (`default`, `reviewer`, `researcher`, `minimal`).
- **11C — Resilient Model Routing & Native Sub-Agents (Completed):** Exponential-backoff retries honoring `Retry-After` on `408`/`429`/`5xx`/network errors, automatic provider/model fallback (`BURL_LLM_FALLBACK_MODELS` + secondary Settings Model Providers), role-based fast-model routing (`BURL_LLM_FAST_MODEL`) configurable in **Settings → CLI Runtimes → Native Rust**, and native `spawn_subagent` depth-1 read-only delegation with parent cancellation propagation and rolled-up token/cost telemetry.

### Phase 12 — Native Forge PRs & Inbound Bot Webhooks (Completed)
- Direct REST API Pull Request / Merge Request creation for **Forgejo / Gitea**, **GitHub**, and **GitLab** (no `gh` CLI required, auto-detected from remote URL & encrypted Git credentials) plus **Settings → Forge Integrations** and verified inbound webhook triggers (`POST /api/v1/webhooks/forge/{id}`) so `@burl` comments on issues or PRs launch jobs and automatically post back progress/PR replies.

### Phase 13 — Pluggable Agent Runtime Architecture (Completed)
- Zero-recompile **Runtime Plugins** (`RuntimePluginDef`, `AgentKind::Plugin`, migration v8) configurable via **Settings → Runtime Plugins** (`GET/POST /api/v1/settings/runtime-plugins`, `DELETE /{id}`, `POST /{id}/test`) with CLI/ACP templates, NDJSON/plain parsers, encrypted env vars, and `burl run --plugin <id>` CLI + Web UI launcher support.

### Phase 14 — Inline Diff Review Steering & Turn Checkpoint Time-Travel (Completed)
- Add line-anchored review comments directly inside `GitDiffPane` and dispatch them as structured steering feedback to running or paused agents, paired with per-turn workspace + conversation checkpoints (`job_turn_checkpoints`, migration v9, `GET /api/v1/jobs/{id}/checkpoints`) and one-click **Time-Travel Rewind** (`POST /api/v1/jobs/{id}/rewind`).

### Phase 15 — Authenticated Live App Preview Proxy (Completed)
- Dedicated **Preview** workspace pane (`PreviewPane`) backed by an authenticated per-job reverse proxy (`GET /api/v1/jobs/{id}/ports`, `ANY /api/v1/jobs/{id}/preview/{port}[/{*path}]`) with automatic listening dev-server port discovery, HTTP + WebSocket HMR proxying, responsive Desktop/Tablet/Mobile viewport toggles, and configurable port allowlisting (`--preview-allow-ports`, `--disable-preview`).

### Phase 16 — Docker & Rootless Podman OCI Container Runner (Completed)
- New `crates/burl-runner-container` crate implementing `--runner docker` and `--runner podman` with hardened container isolation (`--cap-drop=ALL`, `--security-opt=no-new-privileges:true`, `--memory`, `--cpus`, `--pids-limit`, `--network`, SELinux `:Z`/`:z` relabeling, automatic `--userns=keep-id` for rootless Podman), container `exec` interactive PTY terminals, and containerized `burl worker` execution.

### Phase 17 — Live MCP Tool Execution & LSP Code Intelligence (Completed)
- Live **MCP JSON-RPC 2.0 Client** (`crates/burl-agent/src/mcp.rs`) discovering and invoking tools from configured `stdio`, `sse`, and `streamable_http` MCP servers directly inside the Native Rust Agent; built-in `get_diagnostics` compiler/linter tool (`cargo check`, `tsc`, `eslint`, `ruff`, `go vet`); and a WebSocket **LSP Proxy** (`WS /api/v1/jobs/{id}/lsp/{language}`) powering inline diagnostics, hover tooltips, go-to-definition, and completions in CodeMirror 6.

### Phase 18 — Parallel "Best-of-N" Model Arena (Completed)
- Top-level **Arena** workspace (`ArenaPane`, migration v10 `job_comparisons` / `job_comparison_entries`, `GET/POST /api/v1/comparisons`, `POST /api/v1/comparisons/{id}/promote`) for launching parallel runs across multiple models/agents/plugins from one prompt, inspecting live metrics and diffs side-by-side, and promoting the winning workspace/branch.

### Phase 19 — Cost, Usage & Agent Analytics Dashboard with Spend Caps (Completed)
- Dedicated **Analytics** workspace (`AnalyticsPane`, `GET /api/v1/analytics/usage`, `GET /api/v1/analytics/usage/export`) with daily spend/token/job charts, breakdowns by model, agent, user, and repository, CSV export, and configurable **Monthly USD Spend Caps** (`GET/PUT /api/v1/settings/spend-limits`) enforcing global and per-user soft warnings or hard job-launch blocks.

### Phase 20 — Installable PWA & Native Web Push Notifications (Completed)
- Installable Progressive Web App (`site.webmanifest`, offline app-shell caching service worker, install banners & deep-link routing) paired with a zero-dependency Rust **RFC 8291 / VAPID** (`P-256` ECDH + `AES-128-GCM`) Web Push service (`GET/POST /api/v1/me/push-subscriptions`, `DELETE /{id}`, `POST /test`, auto-generated encrypted VAPID keys, and **Settings → Alerts → Mobile App & Web Push**) delivering native OS notifications on job completion and HITL approval requests even when all browser tabs are closed.

### Phase 21 — Managed Projects, Task Boards & Suggested Follow-Up Actions (Completed)
- First-class **Projects** & **Tasks** (`projects`, `project_tasks`, migrations v11–v12) supporting file uploads, Git URL clones, shared/private visibility, task-linked job launches, **Apply to Project** branch merging/squashing, and interactive **Suggested Actions** extraction turning agent recommendations into follow-up jobs or project tasks in one click.

### Phase 22 — Ephemeral Build & Test Containers Across All Runners (Completed)
- `burl container-run` / Native `run_in_container` tool (`POST /api/v1/worker/jobs/{id}/container-exec`) spawning policy-checked, audited ephemeral toolchain containers (`rust`, `python`, `gcc`, `node`, `go`, or custom OCI images) mounted on `/workspace` across Kubernetes Pods, Docker/Podman runners, standalone hosts (with automatic Docker/Podman detection), and Docker Compose (`deploy/docker-compose.sandbox.yml`).

### Phase 23 — Local Database Users, LDAP/AD & Remote Compute Node Fleet (Completed)
- **Local Database Users & LDAP/AD** (migration v13): PBKDF2-HMAC-SHA256 local passwords, bootstrap Admin CLI/env flags, self-service password changes, Admin user password resets/deletions, and a pure-Rust RFC 4511 LDAPv3 client (`ldaps://`, StartTLS, custom CA PEM, RFC 4515 filter escaping, group-to-RBAC role mapping, live Settings UI + connection tester).
- **Remote Compute Node Fleet (`burl node`)** (migration v14): Outbound-connecting remote compute nodes (`local`, `docker`, or `podman` executors) with pure fleet mode (`--runner nodes`) and hybrid local + tagged dispatch, least-loaded scheduling, capability tags & `node:<name>` pinning, draining, live IDE/PTY/ephemeral-container proxying, authenticated `git bundle` project sync, and **Settings → Compute Nodes** UI.

---

## Development & Testing

```bash
# Type-check and bundle the React Web IDE / PWA
npm --prefix web run build

# Run all Rust unit tests across the workspace
cargo test --workspace

# Run Clippy with warnings denied
cargo clippy --workspace --all-targets -- -D warnings

# Lint Kubernetes Helm chart
helm lint deploy/helm/burl
```

## License

MIT
