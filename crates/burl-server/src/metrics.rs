use burl_store::StoreMetricsSnapshot;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;

#[derive(Debug, Clone, Copy)]
pub enum WsKind {
    Job,
    Dashboard,
    Terminal,
}

/// Process-wide Prometheus metrics registry (zero external dependencies).
pub struct Metrics {
    ws_job: AtomicI64,
    ws_dashboard: AtomicI64,
    ws_terminal: AtomicI64,
    http_requests: AtomicU64,
    http_rate_limited: AtomicU64,
    runner_errors: AtomicU64,
    gc_jobs_pruned: AtomicU64,
    gc_worktrees_pruned: AtomicU64,
    started_at: Instant,
}

impl Metrics {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            ws_job: AtomicI64::new(0),
            ws_dashboard: AtomicI64::new(0),
            ws_terminal: AtomicI64::new(0),
            http_requests: AtomicU64::new(0),
            http_rate_limited: AtomicU64::new(0),
            runner_errors: AtomicU64::new(0),
            gc_jobs_pruned: AtomicU64::new(0),
            gc_worktrees_pruned: AtomicU64::new(0),
            started_at: Instant::now(),
        })
    }

    pub fn track_ws(self: &Arc<Self>, kind: WsKind) -> WsConnectionGuard {
        self.ws_counter(kind).fetch_add(1, Ordering::Relaxed);
        WsConnectionGuard {
            metrics: Arc::clone(self),
            kind,
        }
    }

    fn ws_counter(&self, kind: WsKind) -> &AtomicI64 {
        match kind {
            WsKind::Job => &self.ws_job,
            WsKind::Dashboard => &self.ws_dashboard,
            WsKind::Terminal => &self.ws_terminal,
        }
    }

    pub fn inc_http_request(&self) {
        self.http_requests.fetch_add(1, Ordering::Relaxed);
    }

    pub fn inc_http_rate_limited(&self) {
        self.http_rate_limited.fetch_add(1, Ordering::Relaxed);
    }

    pub fn inc_runner_error(&self) {
        self.runner_errors.fetch_add(1, Ordering::Relaxed);
    }

    pub fn add_gc_jobs_pruned(&self, n: u64) {
        self.gc_jobs_pruned.fetch_add(n, Ordering::Relaxed);
    }

    pub fn add_gc_worktrees_pruned(&self, n: u64) {
        self.gc_worktrees_pruned.fetch_add(n, Ordering::Relaxed);
    }

    pub fn ws_counts(&self) -> (i64, i64, i64) {
        (
            self.ws_job.load(Ordering::Relaxed),
            self.ws_dashboard.load(Ordering::Relaxed),
            self.ws_terminal.load(Ordering::Relaxed),
        )
    }

    /// Renders metrics in Prometheus text exposition format 0.0.4.
    pub fn render_prometheus(
        &self,
        snapshot: &StoreMetricsSnapshot,
        schema_version: i64,
        runner_mode: &str,
        store_backend: &str,
    ) -> String {
        let mut out = String::with_capacity(2048);
        let uptime = self.started_at.elapsed().as_secs_f64();
        let (ws_job, ws_dash, ws_term) = self.ws_counts();

        let _ = writeln!(
            out,
            "# HELP burl_info Static build and runtime metadata for the Burl control plane.\n\
             # TYPE burl_info gauge\n\
             burl_info{{version=\"{}\",runner=\"{}\",store=\"{}\"}} 1",
            escape_label(env!("CARGO_PKG_VERSION")),
            escape_label(runner_mode),
            escape_label(store_backend),
        );

        let _ = writeln!(
            out,
            "# HELP burl_uptime_seconds Seconds since burl-server started.\n\
             # TYPE burl_uptime_seconds gauge\n\
             burl_uptime_seconds {:.3}",
            uptime
        );

        let _ = writeln!(
            out,
            "# HELP burl_schema_version Current applied database schema migration version.\n\
             # TYPE burl_schema_version gauge\n\
             burl_schema_version {schema_version}"
        );

        let _ = writeln!(
            out,
            "# HELP burl_jobs_total Total persisted jobs grouped by status.\n\
             # TYPE burl_jobs_total gauge"
        );
        const ALL_STATUSES: &[&str] = &[
            "queued",
            "provisioning",
            "running",
            "paused",
            "waiting_for_input",
            "succeeded",
            "failed",
            "cancelled",
            "interrupted",
        ];
        for status in ALL_STATUSES {
            let count = snapshot.by_status.get(*status).copied().unwrap_or(0);
            let _ = writeln!(out, "burl_jobs_total{{status=\"{status}\"}} {count}");
        }

        let _ = writeln!(
            out,
            "# HELP burl_jobs_active Number of currently non-terminal jobs.\n\
             # TYPE burl_jobs_active gauge\n\
             burl_jobs_active {}",
            snapshot.active_jobs
        );

        let _ = writeln!(
            out,
            "# HELP burl_jobs_queued Number of currently queued jobs awaiting execution.\n\
             # TYPE burl_jobs_queued gauge\n\
             burl_jobs_queued {}",
            snapshot.queued_jobs
        );

        let _ = writeln!(
            out,
            "# HELP burl_tokens_total Cumulative LLM tokens recorded across jobs.\n\
             # TYPE burl_tokens_total counter\n\
             burl_tokens_total{{direction=\"input\"}} {}\n\
             burl_tokens_total{{direction=\"output\"}} {}",
            snapshot.total_input_tokens, snapshot.total_output_tokens
        );

        let _ = writeln!(
            out,
            "# HELP burl_estimated_cost_usd_total Cumulative estimated LLM spend in USD across jobs.\n\
             # TYPE burl_estimated_cost_usd_total counter\n\
             burl_estimated_cost_usd_total {:.6}",
            snapshot.total_estimated_cost_usd
        );

        let _ = writeln!(
            out,
            "# HELP burl_ws_connections Active WebSocket connections by channel.\n\
             # TYPE burl_ws_connections gauge\n\
             burl_ws_connections{{channel=\"job\"}} {}\n\
             burl_ws_connections{{channel=\"dashboard\"}} {}\n\
             burl_ws_connections{{channel=\"terminal\"}} {}",
            ws_job.max(0),
            ws_dash.max(0),
            ws_term.max(0)
        );

        let _ = writeln!(
            out,
            "# HELP burl_http_requests_total Total API HTTP requests handled.\n\
             # TYPE burl_http_requests_total counter\n\
             burl_http_requests_total {}",
            self.http_requests.load(Ordering::Relaxed)
        );

        let _ = writeln!(
            out,
            "# HELP burl_http_rate_limited_total Total API requests rejected with HTTP 429.\n\
             # TYPE burl_http_rate_limited_total counter\n\
             burl_http_rate_limited_total {}",
            self.http_rate_limited.load(Ordering::Relaxed)
        );

        let _ = writeln!(
            out,
            "# HELP burl_runner_errors_total Total runner/execution errors encountered.\n\
             # TYPE burl_runner_errors_total counter\n\
             burl_runner_errors_total {}",
            self.runner_errors.load(Ordering::Relaxed)
        );

        let _ = writeln!(
            out,
            "# HELP burl_gc_pruned_total Total resources reclaimed by retention and orphan GC.\n\
             # TYPE burl_gc_pruned_total counter\n\
             burl_gc_pruned_total{{resource=\"jobs\"}} {}\n\
             burl_gc_pruned_total{{resource=\"worktrees\"}} {}",
            self.gc_jobs_pruned.load(Ordering::Relaxed),
            self.gc_worktrees_pruned.load(Ordering::Relaxed)
        );

        out
    }
}

pub struct WsConnectionGuard {
    metrics: Arc<Metrics>,
    kind: WsKind,
}

impl Drop for WsConnectionGuard {
    fn drop(&mut self) {
        self.metrics.ws_counter(self.kind).fetch_sub(1, Ordering::Relaxed);
    }
}

fn escape_label(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn tracks_ws_connections_with_raii_guard_and_renders_prometheus() {
        let metrics = Metrics::new();
        {
            let _g1 = metrics.track_ws(WsKind::Job);
            let _g2 = metrics.track_ws(WsKind::Dashboard);
            let _g3 = metrics.track_ws(WsKind::Terminal);
            assert_eq!(metrics.ws_counts(), (1, 1, 1));
        }
        assert_eq!(metrics.ws_counts(), (0, 0, 0));

        metrics.inc_http_request();
        metrics.inc_http_rate_limited();
        metrics.inc_runner_error();
        metrics.add_gc_jobs_pruned(3);
        metrics.add_gc_worktrees_pruned(2);

        let mut by_status = BTreeMap::new();
        by_status.insert("running".to_string(), 2);
        by_status.insert("succeeded".to_string(), 5);
        let snap = StoreMetricsSnapshot {
            by_status,
            active_jobs: 2,
            queued_jobs: 0,
            total_input_tokens: 1000,
            total_output_tokens: 500,
            total_estimated_cost_usd: 0.125,
        };

        let text = metrics.render_prometheus(&snap, 3, "local-worktree", "sqlite");
        assert!(text.contains("burl_schema_version 3"));
        assert!(text.contains("burl_jobs_total{status=\"running\"} 2"));
        assert!(text.contains("burl_jobs_total{status=\"succeeded\"} 5"));
        assert!(text.contains("burl_jobs_active 2"));
        assert!(text.contains("burl_jobs_queued 0"));
        assert!(text.contains("burl_tokens_total{direction=\"input\"} 1000"));
        assert!(text.contains("burl_http_requests_total 1"));
        assert!(text.contains("burl_http_rate_limited_total 1"));
        assert!(text.contains("burl_runner_errors_total 1"));
        assert!(text.contains("burl_gc_pruned_total{resource=\"jobs\"} 3"));
        assert!(text.contains("burl_gc_pruned_total{resource=\"worktrees\"} 2"));
    }
}
