use super::middleware::extract_client_ip;
use super::{ApiError, AppState};
use crate::auth::record_control_audit;
use crate::provider_auth::{
    extract_login_hints_from_terminal_chunk, CompleteOAuthRequest, ImportProviderAccountRequest,
    ProviderAuthKind, StartOAuthRequest, SyncProviderAccountRequest,
};
use axum::extract::connect_info::ConnectInfo;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Extension, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::Json;
use burl_core::{
    is_blocked_child_env, is_control_plane_secret_env, validate_container_image_ref,
    validate_env_key, ActorContext, AuthTerminalSpec, BurlError, RemoteTerminal,
    CONTROL_PLANE_SECRET_ENVS,
};
use futures_util::{SinkExt, StreamExt};
use portable_pty::{native_pty_system, CommandBuilder, PtySize};
use serde::Deserialize;
use std::collections::HashSet;
use std::io::{Read, Write};
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::sync::mpsc;
use tracing::{debug, warn};
use uuid::Uuid;

#[derive(Debug, Deserialize, Default)]
pub(super) struct ListAccountsQuery {
    #[serde(default)]
    personal: bool,
}

#[derive(Debug, Deserialize, Default)]
pub(super) struct DeleteAccountQuery {
    #[serde(default)]
    personal: bool,
}

#[derive(Debug, Deserialize)]
pub(super) struct CliLoginWsQuery {
    #[serde(default)]
    personal: bool,
    #[serde(default)]
    variant: Option<String>,
    #[serde(default)]
    image: Option<String>,
    #[serde(default = "default_cols")]
    cols: u16,
    #[serde(default = "default_rows")]
    rows: u16,
}

fn default_cols() -> u16 {
    100
}

fn default_rows() -> u16 {
    28
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum AuthTerminalClientFrame {
    Input { data: String },
    Resize { cols: u16, rows: u16 },
}

fn parse_provider(raw: &str) -> Result<ProviderAuthKind, ApiError> {
    raw.parse::<ProviderAuthKind>()
        .map_err(|e| ApiError(BurlError::InvalidRequest(e)))
}

pub(super) async fn list_provider_accounts(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Query(query): Query<ListAccountsQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let resp = state
        .provider_auth
        .list_accounts_for_actor(&actor, query.personal)
        .await?;
    Ok(Json(serde_json::to_value(resp).map_err(|e| {
        ApiError(BurlError::Store(format!(
            "failed to serialize provider accounts: {e}"
        )))
    })?))
}

pub(super) async fn start_provider_oauth(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(provider_str): Path<String>,
    Json(req): Json<StartOAuthRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let provider = parse_provider(&provider_str)?;
    let flow = state
        .provider_auth
        .start_web_oauth(provider, req.personal, &actor)
        .await?;
    Ok(Json(serde_json::json!({ "flow": flow })))
}

pub(super) async fn poll_provider_oauth(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(flow_id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let res = state
        .provider_auth
        .poll_web_oauth(&flow_id, &actor)
        .await?;
    if let Some(ref account) = res.account {
        let ip = extract_client_ip(&state, &headers, Some(peer));
        record_control_audit(
            state.manager.store(),
            Some(&actor),
            "provider_account.oauth_connected",
            Some("provider_account"),
            Some(&account.id),
            format!(
                "Connected {} {} subscription account via OAuth",
                account.scope, account.display_name
            ),
            serde_json::json!({
                "provider": account.provider,
                "scope": account.scope,
                "method": account.auth_method,
            }),
            ip,
        )
        .await;
    }
    Ok(Json(serde_json::to_value(res).map_err(|e| {
        ApiError(BurlError::Store(format!("serialize poll result failed: {e}")))
    })?))
}

pub(super) async fn complete_provider_oauth(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(flow_id): Path<String>,
    Json(req): Json<CompleteOAuthRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let account = state
        .provider_auth
        .complete_web_oauth(&flow_id, &req.code, &actor)
        .await?;
    let ip = extract_client_ip(&state, &headers, Some(peer));
    record_control_audit(
        state.manager.store(),
        Some(&actor),
        "provider_account.oauth_connected",
        Some("provider_account"),
        Some(&account.id),
        format!(
            "Connected {} {} subscription account via OAuth PKCE",
            account.scope, account.display_name
        ),
        serde_json::json!({
            "provider": account.provider,
            "scope": account.scope,
            "method": account.auth_method,
        }),
        ip,
    )
    .await;
    Ok(Json(serde_json::json!({ "account": account })))
}

pub(super) async fn import_provider_account(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(provider_str): Path<String>,
    Json(req): Json<ImportProviderAccountRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let provider = parse_provider(&provider_str)?;
    let account = state
        .provider_auth
        .import_account(provider, req, &actor)
        .await?;
    let ip = extract_client_ip(&state, &headers, Some(peer));
    record_control_audit(
        state.manager.store(),
        Some(&actor),
        "provider_account.imported",
        Some("provider_account"),
        Some(&account.id),
        format!(
            "Saved {} {} subscription credentials into shared storage",
            account.scope, account.display_name
        ),
        serde_json::json!({
            "provider": account.provider,
            "scope": account.scope,
            "method": account.auth_method,
        }),
        ip,
    )
    .await;
    Ok(Json(serde_json::json!({ "account": account })))
}

pub(super) async fn sync_provider_account(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(provider_str): Path<String>,
    Json(req): Json<SyncProviderAccountRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let provider = parse_provider(&provider_str)?;
    let account = state
        .provider_auth
        .sync_account_from_disk(provider, req.personal, &actor)
        .await?;
    Ok(Json(serde_json::json!({ "account": account })))
}

pub(super) async fn delete_provider_account(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(provider_str): Path<String>,
    Query(query): Query<DeleteAccountQuery>,
) -> Result<StatusCode, ApiError> {
    let provider = parse_provider(&provider_str)?;
    let deleted = state
        .provider_auth
        .delete_account(provider, query.personal, &actor)
        .await?;
    if deleted {
        let ip = extract_client_ip(&state, &headers, Some(peer));
        let scope = if query.personal { "personal" } else { "shared" };
        record_control_audit(
            state.manager.store(),
            Some(&actor),
            "provider_account.disconnected",
            Some("provider_account"),
            Some(provider.as_str()),
            format!("Disconnected {} {} subscription account", scope, provider.display_name()),
            serde_json::json!({ "provider": provider, "scope": scope }),
            ip,
        )
        .await;
    }
    Ok(StatusCode::NO_CONTENT)
}

// ---------------------------------------------------------------------------
// Interactive CLI Login Terminal WebSocket (Local PTY / Docker / Podman / K8s)
// ---------------------------------------------------------------------------

pub(super) async fn cli_login_ws(
    ws: WebSocketUpgrade,
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(provider_str): Path<String>,
    Query(query): Query<CliLoginWsQuery>,
) -> Result<Response, ApiError> {
    let provider = parse_provider(&provider_str)?;

    let image_override = match query
        .image
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(img) => {
            if !actor.role.can_manage_system() {
                return Err(ApiError(BurlError::Forbidden(
                    "custom container image override requires Admin or Operator role".to_string(),
                )));
            }
            validate_container_image_ref(img)?;
            Some(img.to_string())
        }
        None => None,
    };

    let plan = state
        .provider_auth
        .build_cli_login_plan(provider, query.personal, query.variant.as_deref(), &actor)
        .await?;

    let ip = extract_client_ip(&state, &headers, Some(peer));
    record_control_audit(
        state.manager.store(),
        Some(&actor),
        "provider_account.cli_login_started",
        Some("provider_account"),
        Some(provider.as_str()),
        format!(
            "Started interactive CLI login ({}) for {} {}",
            plan.program,
            if plan.personal { "personal" } else { "shared" },
            provider.display_name()
        ),
        serde_json::json!({
            "provider": provider,
            "scope": if plan.personal { "personal" } else { "shared" },
            "program": plan.program,
        }),
        ip,
    )
    .await;

    let session_id = Uuid::new_v4();
    let remote_spec = AuthTerminalSpec {
        session_id,
        program: plan.program.clone(),
        args: plan.args.clone(),
        env: plan.env.clone(),
        auth_subpath: plan.auth_subpath.clone(),
        image_override,
        cols: query.cols,
        rows: query.rows,
    };

    let terminal = match state.manager.runner().open_auth_terminal(remote_spec).await? {
        Some(remote) => remote,
        None => {
            let sandbox_exec = state.manager.wrap_home_only_command(
                &plan.scope_dir,
                &plan.program,
                &plan.args,
                true,
            )?;
            spawn_local_auth_pty(&plan, query.cols, query.rows, sandbox_exec)?
        }
    };

    let provider_auth = Arc::clone(&state.provider_auth);
    let shutdown = state.shutdown_token.clone();

    Ok(ws.on_upgrade(move |socket| {
        handle_auth_terminal_socket(socket, terminal, plan, provider_auth, shutdown)
    }))
}

fn spawn_local_auth_pty(
    plan: &crate::provider_auth::CliLoginPlan,
    cols: u16,
    rows: u16,
    sandbox_exec: Option<(String, Vec<String>)>,
) -> Result<RemoteTerminal, BurlError> {
    let pty_system = native_pty_system();
    let pair = pty_system
        .openpty(PtySize {
            rows: rows.max(4),
            cols: cols.max(20),
            pixel_width: 0,
            pixel_height: 0,
        })
        .map_err(|e| BurlError::Runner(format!("failed to open local auth PTY: {e}")))?;

    let is_sandboxed = sandbox_exec.is_some();
    let mut cmd = if let Some((wrap_bin, wrap_args)) = sandbox_exec {
        let mut c = CommandBuilder::new(&wrap_bin);
        for arg in &wrap_args {
            c.arg(arg);
        }
        c
    } else {
        let mut c = CommandBuilder::new(&plan.program);
        for arg in &plan.args {
            c.arg(arg);
        }
        c
    };
    for secret in CONTROL_PLANE_SECRET_ENVS {
        cmd.env_remove(secret);
    }
    for (k, _) in std::env::vars_os() {
        if let Some(ks) = k.to_str() {
            if is_control_plane_secret_env(ks) {
                cmd.env_remove(ks);
            }
        }
    }
    if !is_sandboxed {
        cmd.cwd(&plan.scope_dir);
    }
    let scope_prefix = plan.scope_dir.display().to_string();
    for (k, v) in &plan.env {
        if validate_env_key(k).is_ok()
            && !is_control_plane_secret_env(k)
            && !is_blocked_child_env(k)
            && !v.contains('\0')
        {
            let effective_val = if is_sandboxed && v.starts_with(&scope_prefix) {
                v.replacen(&scope_prefix, "/home/burl", 1)
            } else {
                v.clone()
            };
            cmd.env(k, effective_val);
        }
    }
    cmd.env("TERM", "xterm-256color");
    cmd.env("COLORTERM", "truecolor");

    let child = pair.slave.spawn_command(cmd).map_err(|e| {
        BurlError::Runner(format!(
            "failed to spawn '{}' in interactive login PTY: {e}",
            plan.program
        ))
    })?;
    drop(pair.slave);
    let child_handle = Arc::new(std::sync::Mutex::new(Some(child)));

    let mut reader = pair
        .master
        .try_clone_reader()
        .map_err(|e| BurlError::Runner(format!("failed to clone auth PTY reader: {e}")))?;
    let mut writer = pair
        .master
        .take_writer()
        .map_err(|e| BurlError::Runner(format!("failed to take auth PTY writer: {e}")))?;
    let master = pair.master;

    let (output_tx, output_rx) = mpsc::channel::<Vec<u8>>(256);
    let (input_tx, mut input_rx) = mpsc::channel::<Vec<u8>>(256);
    let (resize_tx, mut resize_rx) = mpsc::channel::<(u16, u16)>(32);

    let reader_child = Arc::clone(&child_handle);
    std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        loop {
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if output_tx.blocking_send(buf[..n].to_vec()).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
        if let Ok(mut guard) = reader_child.lock() {
            if let Some(mut c) = guard.take() {
                let _ = c.wait();
            }
        }
    });

    let writer_child = Arc::clone(&child_handle);
    tokio::spawn(async move {
        let master = master;
        loop {
            tokio::select! {
                data = input_rx.recv() => {
                    match data {
                        Some(bytes) => {
                            if writer.write_all(&bytes).is_err() || writer.flush().is_err() {
                                break;
                            }
                        }
                        None => break,
                    }
                }
                sz = resize_rx.recv() => {
                    match sz {
                        Some((c, r)) => {
                            let _ = master.resize(PtySize {
                                rows: r.max(4),
                                cols: c.max(20),
                                pixel_width: 0,
                                pixel_height: 0,
                            });
                        }
                        None => break,
                    }
                }
            }
        }
        drop(writer);
        drop(master);
        let _ = tokio::task::spawn_blocking(move || {
            if let Ok(mut guard) = writer_child.lock() {
                if let Some(mut c) = guard.take() {
                    let _ = c.kill();
                    let _ = c.wait();
                }
            }
        })
        .await;
    });

    Ok(RemoteTerminal {
        output_rx,
        input_tx,
        resize_tx,
    })
}

async fn handle_auth_terminal_socket(
    socket: WebSocket,
    mut terminal: RemoteTerminal,
    plan: crate::provider_auth::CliLoginPlan,
    provider_auth: Arc<crate::provider_auth::ProviderAuthService>,
    shutdown: tokio_util::sync::CancellationToken,
) {
    let (mut ws_tx, mut ws_rx) = socket.split();
    let mut seen_urls: HashSet<String> = HashSet::new();
    let mut line_accum = String::new();

    let scope = if plan.personal { "personal" } else { "shared" };
    let banner = serde_json::json!({
        "type": "status",
        "message": format!(
            "Running `{}` ({scope} storage: {})",
            if plan.args.is_empty() {
                plan.program.clone()
            } else {
                format!("{} {}", plan.program, plan.args.join(" "))
            },
            plan.auth_subpath
        )
    });
    let _ = ws_tx.send(Message::Text(banner.to_string().into())).await;

    loop {
        tokio::select! {
            _ = shutdown.cancelled() => {
                let _ = ws_tx.send(Message::Close(None)).await;
                break;
            }
            chunk = terminal.output_rx.recv() => {
                let Some(bytes) = chunk else {
                    // Process finished naturally — sync credentials from shared storage
                    match provider_auth
                        .sync_provider_scope_from_disk(
                            plan.provider,
                            scope,
                            &plan.auth_subpath,
                            plan.owner.clone(),
                        )
                        .await
                    {
                        Ok(account) => {
                            let frame = serde_json::json!({
                                "type": "exited",
                                "account": account,
                            });
                            let _ = ws_tx.send(Message::Text(frame.to_string().into())).await;
                        }
                        Err(e) => {
                            warn!(provider = %plan.provider, error = %e, "post-CLI-login credential sync failed");
                            let frame = serde_json::json!({ "type": "exited" });
                            let _ = ws_tx.send(Message::Text(frame.to_string().into())).await;
                        }
                    }
                    break;
                };

                let text = String::from_utf8_lossy(&bytes).to_string();
                let frame = serde_json::json!({ "type": "output", "data": text });
                if ws_tx.send(Message::Text(frame.to_string().into())).await.is_err() {
                    break;
                }

                // Accumulate recent output to detect multi-chunk URLs / device codes cleanly
                line_accum.push_str(&text);
                if line_accum.len() > 8192 {
                    let keep_from = line_accum.len() - 4096;
                    let safe_idx = line_accum.ceil_char_boundary(keep_from);
                    line_accum.drain(..safe_idx);
                }
                let (urls, user_code) = extract_login_hints_from_terminal_chunk(&line_accum);
                for url in urls {
                    if seen_urls.insert(url.clone()) {
                        let hint_frame = serde_json::json!({
                            "type": "detected_url",
                            "url": url,
                            "user_code": user_code,
                        });
                        if ws_tx.send(Message::Text(hint_frame.to_string().into())).await.is_err() {
                            break;
                        }
                    }
                }
            }
            incoming = ws_rx.next() => {
                match incoming {
                    Some(Ok(Message::Text(raw))) => {
                        if let Ok(frame) = serde_json::from_str::<AuthTerminalClientFrame>(&raw) {
                            match frame {
                                AuthTerminalClientFrame::Input { data } => {
                                    if terminal.input_tx.send(data.into_bytes()).await.is_err() {
                                        break;
                                    }
                                }
                                AuthTerminalClientFrame::Resize { cols, rows } => {
                                    let _ = terminal.resize_tx.send((cols, rows)).await;
                                }
                            }
                        }
                    }
                    Some(Ok(Message::Binary(bytes))) => {
                        if terminal.input_tx.send(bytes.to_vec()).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        if ws_tx.send(Message::Pong(payload)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                    _ => {}
                }
            }
        }
    }

    // Drop terminal channels to clean up any running PTY/container/Pod, then sync disk state
    drop(terminal);
    debug!(provider = %plan.provider, scope = scope, "interactive CLI login terminal closed; syncing shared auth storage");
    let _ = provider_auth
        .sync_provider_scope_from_disk(plan.provider, scope, &plan.auth_subpath, plan.owner)
        .await;
}
