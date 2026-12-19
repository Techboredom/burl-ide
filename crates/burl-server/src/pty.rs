use burl_core::{BurlError, Result, CONTROL_PLANE_SECRET_ENVS};
use portable_pty::{native_pty_system, CommandBuilder, MasterPty, PtySize};
use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tokio::sync::{broadcast, RwLock};
use tracing::{debug, warn};
use uuid::Uuid;

const SCROLLBACK_LIMIT: usize = 128 * 1024;
const PTY_BROADCAST_CAPACITY: usize = 256;

pub struct PtySession {
    master: Mutex<Box<dyn MasterPty + Send>>,
    writer: Mutex<Box<dyn Write + Send>>,
    scrollback: Arc<Mutex<VecDeque<u8>>>,
    output_tx: broadcast::Sender<Vec<u8>>,
    child: Mutex<Box<dyn portable_pty::Child + Send + Sync>>,
}

impl PtySession {
    fn spawn(cwd: PathBuf, cols: u16, rows: u16) -> Result<Arc<Self>> {
        let shell = std::env::var("SHELL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "/bin/sh".to_string());
        Self::spawn_command(&shell, &[], Some(cwd), cols, rows)
    }

    fn spawn_command(
        program: &str,
        args: &[String],
        cwd: Option<PathBuf>,
        cols: u16,
        rows: u16,
    ) -> Result<Arc<Self>> {
        let pty_system = native_pty_system();
        let pair = pty_system
            .openpty(PtySize {
                rows: rows.max(4),
                cols: cols.max(20),
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|e| BurlError::Runner(format!("failed to open pty: {e}")))?;

        let mut cmd = CommandBuilder::new(program);
        for arg in args {
            cmd.arg(arg);
        }
        for secret_key in CONTROL_PLANE_SECRET_ENVS {
            cmd.env_remove(secret_key);
        }
        for (k, _) in std::env::vars_os() {
            if let Some(ks) = k.to_str() {
                if burl_core::is_control_plane_secret_env(ks) {
                    cmd.env_remove(&k);
                }
            }
        }
        if let Some(dir) = cwd {
            cmd.cwd(&dir);
        }
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");

        let child = pair.slave.spawn_command(cmd).map_err(|e| {
            BurlError::Runner(format!("failed to spawn '{program}' in pty: {e}"))
        })?;

        drop(pair.slave);

        let mut reader = pair
            .master
            .try_clone_reader()
            .map_err(|e| BurlError::Runner(format!("failed to clone pty reader: {e}")))?;
        let writer = pair
            .master
            .take_writer()
            .map_err(|e| BurlError::Runner(format!("failed to acquire pty writer: {e}")))?;

        let scrollback = Arc::new(Mutex::new(VecDeque::with_capacity(16 * 1024)));
        let (output_tx, _) = broadcast::channel::<Vec<u8>>(PTY_BROADCAST_CAPACITY);

        let sb_ref = Arc::clone(&scrollback);
        let tx_ref = output_tx.clone();
        std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        let chunk = buf[..n].to_vec();
                        if let Ok(mut sb) = sb_ref.lock() {
                            sb.extend(&chunk);
                            while sb.len() > SCROLLBACK_LIMIT {
                                sb.pop_front();
                            }
                        }
                        let _ = tx_ref.send(chunk);
                    }
                    Err(_) => break,
                }
            }
        });

        Ok(Arc::new(Self {
            master: Mutex::new(pair.master),
            writer: Mutex::new(writer),
            scrollback,
            output_tx,
            child: Mutex::new(child),
        }))
    }

    pub fn is_alive(&self) -> bool {
        let Ok(mut child) = self.child.lock() else {
            return false;
        };
        matches!(child.try_wait(), Ok(None))
    }

    pub fn pid(&self) -> Option<u32> {
        let child = self.child.lock().ok()?;
        child.process_id()
    }

    /// Subscribes BEFORE snapshotting scrollback so no output is missed on attach.
    pub fn attach(&self) -> (Vec<u8>, broadcast::Receiver<Vec<u8>>) {
        let rx = self.output_tx.subscribe();
        let snapshot = self
            .scrollback
            .lock()
            .map(|sb| sb.iter().copied().collect())
            .unwrap_or_default();
        (snapshot, rx)
    }

    pub fn write_input(&self, data: &[u8]) -> Result<()> {
        let mut w = self
            .writer
            .lock()
            .map_err(|_| BurlError::Runner("pty writer lock poisoned".into()))?;
        w.write_all(data)?;
        w.flush()?;
        Ok(())
    }

    pub fn resize(&self, cols: u16, rows: u16) {
        if let Ok(master) = self.master.lock() {
            if let Err(e) = master.resize(PtySize {
                rows: rows.max(4),
                cols: cols.max(20),
                pixel_width: 0,
                pixel_height: 0,
            }) {
                warn!(error = %e, "pty resize failed");
            }
        }
    }

    pub fn kill(&self) {
        if let Ok(mut child) = self.child.lock() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

pub struct PtyManager {
    sessions: RwLock<HashMap<Uuid, Arc<PtySession>>>,
}

impl PtyManager {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            sessions: RwLock::new(HashMap::new()),
        })
    }

    pub async fn get_or_spawn(
        &self,
        job_id: Uuid,
        cwd: PathBuf,
        cols: u16,
        rows: u16,
    ) -> Result<Arc<PtySession>> {
        {
            let map = self.sessions.read().await;
            if let Some(existing) = map.get(&job_id) {
                if existing.is_alive() {
                    return Ok(Arc::clone(existing));
                }
            }
        }

        // Acquire write lock and re-check to prevent TOCTOU duplicate shell spawns.
        let mut map = self.sessions.write().await;
        if let Some(existing) = map.get(&job_id) {
            if existing.is_alive() {
                return Ok(Arc::clone(existing));
            }
        }

        let session = PtySession::spawn(cwd.clone(), cols, rows)?;
        debug!(job_id = %job_id, cwd = %cwd.display(), "spawned persistent PTY terminal session");
        map.insert(job_id, Arc::clone(&session));
        Ok(session)
    }

    pub async fn get_or_spawn_command(
        &self,
        job_id: Uuid,
        program: &str,
        args: &[String],
        cwd: Option<PathBuf>,
        cols: u16,
        rows: u16,
    ) -> Result<Arc<PtySession>> {
        {
            let map = self.sessions.read().await;
            if let Some(existing) = map.get(&job_id) {
                if existing.is_alive() {
                    return Ok(Arc::clone(existing));
                }
            }
        }

        let mut map = self.sessions.write().await;
        if let Some(existing) = map.get(&job_id) {
            if existing.is_alive() {
                return Ok(Arc::clone(existing));
            }
        }

        let session = PtySession::spawn_command(program, args, cwd, cols, rows)?;
        debug!(job_id = %job_id, program = %program, "spawned sandboxed persistent PTY terminal session");
        map.insert(job_id, Arc::clone(&session));
        Ok(session)
    }

    pub async fn session_pid(&self, job_id: Uuid) -> Option<u32> {
        let map = self.sessions.read().await;
        let session = map.get(&job_id)?;
        if !session.is_alive() {
            return None;
        }
        session.pid()
    }

    pub async fn close(&self, job_id: Uuid) {
        let removed = self.sessions.write().await.remove(&job_id);
        if let Some(session) = removed {
            let _ = tokio::task::spawn_blocking(move || session.kill()).await;
        }
    }

    pub async fn close_all(&self) {
        let drained: Vec<Arc<PtySession>> = {
            let mut map = self.sessions.write().await;
            map.drain().map(|(_, s)| s).collect()
        };
        if !drained.is_empty() {
            let _ = tokio::task::spawn_blocking(move || {
                for session in drained {
                    session.kill();
                }
            })
            .await;
        }
    }
}
