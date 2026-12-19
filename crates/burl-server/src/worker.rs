use anyhow::{bail, Context, Result};
use burl_agent::control::{AgentControl, ApprovalDecision};
use burl_agent::native::{run_native_job_with_mcp_and_env, NativeRuntimeUpdate};
use burl_agent::worker_protocol::{ServerToWorker, WorkerToServer};
use burl_core::PolicyEngine;
use clap::Parser;
use futures_util::{SinkExt, StreamExt};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::{mpsc, oneshot, watch};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_util::sync::CancellationToken;
use tracing::{debug, error, info, warn};
use uuid::Uuid;

#[derive(Parser, Debug, Clone)]
pub struct WorkerArgs {
    /// Burl control-plane base URL (e.g. http://burl:3080 or https://burl.internal)
    #[arg(long, env = "BURL_CONTROL_PLANE_URL")]
    pub control_plane_url: String,

    /// Job UUID assigned to this headless worker
    #[arg(long, env = "BURL_JOB_ID")]
    pub job_id: Uuid,

    /// Ephemeral per-job worker authentication token
    #[arg(long, env = "BURL_WORKER_TOKEN")]
    pub worker_token: String,

    /// Workspace root directory inside this container/host
    #[arg(long, env = "BURL_WORKSPACE_DIR", default_value = "/workspace")]
    pub workspace: PathBuf,

    /// Optional PEM CA certificate file for verifying the control-plane TLS certificate
    #[arg(long, env = "BURL_CA_CERT")]
    pub ca_cert: Option<PathBuf>,

    /// Skip TLS certificate verification when connecting to a self-signed control plane
    #[arg(long = "insecure", env = "BURL_TLS_INSECURE", default_value_t = false)]
    pub insecure: bool,
}

pub async fn cmd_worker(args: WorkerArgs) -> Result<()> {
    let tls_opts = crate::tls::ClientTlsOptions::new(args.ca_cert.clone(), args.insecure);

    let ws_url = crate::cli::build_ws_url(
        &args.control_plane_url,
        &format!("/api/v1/worker/jobs/{}/bridge", args.job_id),
        &[],
    )?;
    let mut req = ws_url
        .into_client_request()
        .context("failed to build worker WebSocket request")?;
    let auth_val = HeaderValue::from_str(&format!("Bearer {}", args.worker_token))
        .context("invalid worker token header")?;
    req.headers_mut().insert("Authorization", auth_val);

    info!(
        job_id = %args.job_id,
        workspace = %args.workspace.display(),
        "connecting headless burl worker to control-plane bridge"
    );

    let (ws_stream, _) = crate::tls::connect_ws_async(req, &tls_opts)
        .await
        .context("failed to connect to Burl worker bridge WebSocket")?;
    let (mut ws_tx, mut ws_rx) = ws_stream.split();

    let hostname = std::env::var("HOSTNAME").unwrap_or_else(|_| "burl-worker".to_string());
    let ready_frame = serde_json::to_string(&WorkerToServer::Ready {
        hostname,
        workspace_dir: args.workspace.display().to_string(),
    })?;
    ws_tx
        .send(WsMessage::Text(ready_frame.into()))
        .await
        .context("failed to send worker Ready frame")?;

    // Wait for Init frame from control plane
    let init_payload = loop {
        match ws_rx.next().await {
            Some(Ok(WsMessage::Text(txt))) => match serde_json::from_str::<ServerToWorker>(&txt) {
                Ok(ServerToWorker::Init {
                    job,
                    existing_checkpoint,
                    followup_prompt,
                    routing,
                    policy_rules,
                    require_approval,
                    extra_env,
                    mcp_servers,
                }) => {
                    break (
                        *job,
                        existing_checkpoint,
                        followup_prompt,
                        *routing,
                        policy_rules,
                        require_approval,
                        extra_env,
                        mcp_servers,
                    );
                }
                Ok(ServerToWorker::Ping) => {
                    let pong = serde_json::to_string(&WorkerToServer::Pong)?;
                    let _ = ws_tx.send(WsMessage::Text(pong.into())).await;
                }
                Ok(ServerToWorker::Cancel) => {
                    info!(job_id = %args.job_id, "worker cancelled before init");
                    return Ok(());
                }
                Ok(other) => {
                    debug!(?other, "ignoring pre-init server frame");
                }
                Err(e) => {
                    warn!(error = %e, "failed to parse pre-init server frame");
                }
            },
            Some(Ok(WsMessage::Ping(p))) => {
                let _ = ws_tx.send(WsMessage::Pong(p)).await;
            }
            Some(Ok(WsMessage::Close(_))) | None => {
                bail!("control-plane bridge closed before sending Init frame");
            }
            Some(Err(e)) => {
                bail!("control-plane bridge error before Init: {e}");
            }
            _ => {}
        }
    };

    let (
        job,
        existing_checkpoint,
        followup_prompt,
        routing,
        policy_rules,
        require_approval,
        extra_env,
        mcp_servers,
    ) = init_payload;

    // Filter non-secret pipeline/MCP/knowledge env vars and pass them directly to child tool commands
    // (avoiding unsafe process-wide `std::env::set_var` in a multi-threaded Tokio runtime).
    let safe_extra_env: HashMap<String, String> = extra_env
        .into_iter()
        .filter_map(|(k, v)| {
            let key = k.trim().to_string();
            if !key.is_empty() && !burl_core::is_blocked_child_env(&key) {
                Some((key, v))
            } else {
                None
            }
        })
        .collect();

    let cancel = CancellationToken::new();
    let (pause_tx, pause_rx) = watch::channel(false);
    let (steer_tx, steer_rx) = mpsc::channel::<String>(32);
    let (approval_tx, mut approval_rx) = mpsc::channel(32);
    let control = AgentControl {
        cancel: cancel.clone(),
        pause_rx,
        steer_rx,
        approval_tx,
        require_approval,
        policy: Arc::new(PolicyEngine::new(policy_rules)),
    };

    let (update_tx, mut update_rx) = mpsc::channel::<NativeRuntimeUpdate>(256);
    let workspace_dir = args.workspace.clone();
    let job_clone = job.clone();

    let mut native_task = tokio::spawn(async move {
        run_native_job_with_mcp_and_env(
            &job_clone,
            workspace_dir,
            existing_checkpoint,
            followup_prompt,
            Some(routing),
            mcp_servers,
            safe_extra_env,
            update_tx,
            control,
        )
        .await
    });

    let mut pending_approvals: HashMap<String, oneshot::Sender<ApprovalDecision>> = HashMap::new();
    let mut updates_open = true;
    let mut approvals_open = true;
    let mut bridge_closed = false;

    let run_result: Result<(), String> = loop {
        tokio::select! {
            res = &mut native_task => {
                match res {
                    Ok(Ok(())) => break Ok(()),
                    Ok(Err(e)) => break Err(e.to_string()),
                    Err(e) => break Err(format!("native worker task panicked: {e}")),
                }
            }
            upd = update_rx.recv(), if updates_open => {
                match upd {
                    Some(update) => {
                        if let Ok(raw) = serde_json::to_string(&WorkerToServer::Update { update }) {
                            if ws_tx.send(WsMessage::Text(raw.into())).await.is_err() {
                                bridge_closed = true;
                                cancel.cancel();
                            }
                        }
                    }
                    None => updates_open = false,
                }
            }
            req = approval_rx.recv(), if approvals_open => {
                match req {
                    Some(app) => {
                        let req_id = app.request_id.clone();
                        pending_approvals.insert(req_id.clone(), app.reply_tx);
                        let frame = WorkerToServer::ApprovalRequest {
                            request_id: req_id,
                            tool: app.tool,
                            title: app.title,
                            input: app.input,
                        };
                        if let Ok(raw) = serde_json::to_string(&frame) {
                            if ws_tx.send(WsMessage::Text(raw.into())).await.is_err() {
                                bridge_closed = true;
                                cancel.cancel();
                            }
                        }
                    }
                    None => approvals_open = false,
                }
            }
            ws_in = ws_rx.next(), if !bridge_closed => {
                match ws_in {
                    Some(Ok(WsMessage::Text(txt))) => {
                        match serde_json::from_str::<ServerToWorker>(&txt) {
                            Ok(ServerToWorker::Pause) => {
                                let _ = pause_tx.send(true);
                            }
                            Ok(ServerToWorker::Unpause) => {
                                let _ = pause_tx.send(false);
                            }
                            Ok(ServerToWorker::Steer { message }) => {
                                if let Err(err) = steer_tx.try_send(message) {
                                    warn!(job_id = %args.job_id, error = %err, "worker steer queue full or closed; dropping message");
                                }
                            }
                            Ok(ServerToWorker::ApprovalDecision { request_id, approved, note }) => {
                                if let Some(reply_tx) = pending_approvals.remove(&request_id) {
                                    let _ = reply_tx.send(ApprovalDecision { approved, note });
                                }
                            }
                            Ok(ServerToWorker::Cancel) => {
                                info!(job_id = %args.job_id, "received Cancel from control plane");
                                cancel.cancel();
                            }
                            Ok(ServerToWorker::Ping) => {
                                if let Ok(raw) = serde_json::to_string(&WorkerToServer::Pong) {
                                    let _ = ws_tx.send(WsMessage::Text(raw.into())).await;
                                }
                            }
                            Ok(ServerToWorker::Init { .. }) => {}
                            Err(e) => {
                                warn!(error = %e, "failed to decode ServerToWorker message");
                            }
                        }
                    }
                    Some(Ok(WsMessage::Ping(p))) => {
                        let _ = ws_tx.send(WsMessage::Pong(p)).await;
                    }
                    Some(Ok(WsMessage::Close(_))) | None => {
                        warn!(job_id = %args.job_id, "control-plane bridge closed unexpectedly; cancelling worker");
                        bridge_closed = true;
                        cancel.cancel();
                    }
                    Some(Err(e)) => {
                        error!(job_id = %args.job_id, error = %e, "control-plane bridge error");
                        bridge_closed = true;
                        cancel.cancel();
                    }
                    _ => {}
                }
            }
        }
    };

    // Drain any buffered updates (final events / checkpoint) before sending Finished
    if !bridge_closed {
        while let Ok(update) = update_rx.try_recv() {
            if let Ok(raw) = serde_json::to_string(&WorkerToServer::Update { update }) {
                if ws_tx.send(WsMessage::Text(raw.into())).await.is_err() {
                    bridge_closed = true;
                    break;
                }
            }
        }
    }

    if !bridge_closed {
        let finished = match &run_result {
            Ok(()) => WorkerToServer::Finished {
                ok: true,
                error: None,
            },
            Err(err) => WorkerToServer::Finished {
                ok: false,
                error: Some(err.clone()),
            },
        };
        if let Ok(raw) = serde_json::to_string(&finished) {
            let _ = ws_tx.send(WsMessage::Text(raw.into())).await;
        }
        let _ = ws_tx.send(WsMessage::Close(None)).await;
    }

    match run_result {
        Ok(()) => Ok(()),
        Err(e) => bail!("{e}"),
    }
}
