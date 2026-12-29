//! Shared types and validation helpers for the SLURM HPC Connector
//! (cluster submission, monitoring, log tailing, and cancellation from Burl agents).

use crate::{BurlError, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Transport used by the Burl control plane to reach the SLURM login/submit environment.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SlurmTransport {
    /// Invoke `sbatch`/`squeue`/`sacct`/`scancel` directly on the Burl server host.
    #[default]
    Local,
    /// Connect to a remote SLURM login node over SSH (syncing workspace files before `sbatch`).
    Ssh,
}

fn default_ssh_port() -> u16 {
    22
}

fn default_sbatch_bin() -> String {
    "sbatch".to_string()
}

fn default_squeue_bin() -> String {
    "squeue".to_string()
}

fn default_sacct_bin() -> String {
    "sacct".to_string()
}

fn default_scancel_bin() -> String {
    "scancel".to_string()
}

fn default_sinfo_bin() -> String {
    "sinfo".to_string()
}

/// Public (secret-free) representation of the configured SLURM cluster for Settings & API.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SlurmClusterConfigPublic {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub transport: SlurmTransport,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh_host: Option<String>,
    #[serde(default = "default_ssh_port")]
    pub ssh_port: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh_user: Option<String>,
    #[serde(default)]
    pub has_ssh_private_key: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_workdir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub partition: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub qos: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_limit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mem: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpus: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpus: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gres: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub container_image: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub container_runtime: Option<String>,
    #[serde(default)]
    pub extra_sbatch_args: Vec<String>,
    /// Optional allowlist of partitions agents are allowed to target (empty = any partition).
    #[serde(default)]
    pub allowed_partitions: Vec<String>,
    #[serde(default = "default_sbatch_bin")]
    pub sbatch_bin: String,
    #[serde(default = "default_squeue_bin")]
    pub squeue_bin: String,
    #[serde(default = "default_sacct_bin")]
    pub sacct_bin: String,
    #[serde(default = "default_scancel_bin")]
    pub scancel_bin: String,
    #[serde(default = "default_sinfo_bin")]
    pub sinfo_bin: String,
}

impl Default for SlurmClusterConfigPublic {
    fn default() -> Self {
        Self {
            enabled: false,
            transport: SlurmTransport::Local,
            ssh_host: None,
            ssh_port: default_ssh_port(),
            ssh_user: None,
            has_ssh_private_key: false,
            remote_workdir: None,
            partition: None,
            account: None,
            qos: None,
            time_limit: None,
            mem: None,
            cpus: None,
            gpus: None,
            gres: None,
            container_image: None,
            container_runtime: None,
            extra_sbatch_args: Vec::new(),
            allowed_partitions: Vec::new(),
            sbatch_bin: default_sbatch_bin(),
            squeue_bin: default_squeue_bin(),
            sacct_bin: default_sacct_bin(),
            scancel_bin: default_scancel_bin(),
            sinfo_bin: default_sinfo_bin(),
        }
    }
}

/// Request payload to update the SLURM cluster connector configuration in Settings.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpsertSlurmClusterConfigRequest {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub transport: SlurmTransport,
    #[serde(default)]
    pub ssh_host: Option<String>,
    #[serde(default = "default_ssh_port")]
    pub ssh_port: u16,
    #[serde(default)]
    pub ssh_user: Option<String>,
    /// Plaintext SSH private key PEM to encrypt and store (omit or empty to keep existing key).
    #[serde(default)]
    pub ssh_private_key: Option<String>,
    /// When `true`, clears any stored SSH private key.
    #[serde(default)]
    pub clear_ssh_private_key: bool,
    #[serde(default)]
    pub remote_workdir: Option<String>,
    #[serde(default)]
    pub partition: Option<String>,
    #[serde(default)]
    pub account: Option<String>,
    #[serde(default)]
    pub qos: Option<String>,
    #[serde(default)]
    pub time_limit: Option<String>,
    #[serde(default)]
    pub mem: Option<String>,
    #[serde(default)]
    pub cpus: Option<u32>,
    #[serde(default)]
    pub gpus: Option<String>,
    #[serde(default)]
    pub gres: Option<String>,
    #[serde(default)]
    pub container_image: Option<String>,
    #[serde(default)]
    pub container_runtime: Option<String>,
    #[serde(default)]
    pub extra_sbatch_args: Vec<String>,
    #[serde(default)]
    pub allowed_partitions: Vec<String>,
    #[serde(default = "default_sbatch_bin")]
    pub sbatch_bin: String,
    #[serde(default = "default_squeue_bin")]
    pub squeue_bin: String,
    #[serde(default = "default_sacct_bin")]
    pub sacct_bin: String,
    #[serde(default = "default_scancel_bin")]
    pub scancel_bin: String,
    #[serde(default = "default_sinfo_bin")]
    pub sinfo_bin: String,
}

/// Result of testing connectivity to the configured SLURM cluster.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlurmClusterTestResult {
    pub ok: bool,
    pub transport: SlurmTransport,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub partitions: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Request from an active Burl job (`slurm_submit` tool or `burl slurm submit`) to submit
/// a code test / benchmark / training / build job to the configured SLURM cluster.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlurmSubmitRequest {
    /// Shell command or multi-line bash script to run on the SLURM compute node.
    pub command: String,
    /// Optional human-readable SLURM job name (`--job-name`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Optional workspace-relative subdirectory to `cd` into before executing `command`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workdir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub partition: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub qos: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_limit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mem: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpus: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nodes: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpus: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gres: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub container_image: Option<String>,
    #[serde(default)]
    pub env: HashMap<String, String>,
    /// Optional seconds to wait for the submitted job to finish before returning
    /// (`0` = return immediately after `sbatch`, max `300`). If the job finishes within
    /// `wait_secs`, its final state, exit code, and tailed output are included in the response.
    #[serde(default)]
    pub wait_secs: Option<u64>,
}

/// Metadata & status snapshot of a SLURM job submitted by an agent.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlurmSubmittedJobInfo {
    pub slurm_job_id: String,
    pub name: String,
    pub state: String,
    pub is_terminal: bool,
    pub succeeded: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_list: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elapsed: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub partition: Option<String>,
    pub workdir: String,
    pub log_path: String,
    pub submitted_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tail: Option<String>,
}

/// Logs response returned by `GET /api/v1/worker/jobs/{id}/slurm/{slurm_job_id}/logs`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlurmJobLogsResponse {
    pub slurm_job_id: String,
    pub state: String,
    pub is_terminal: bool,
    pub succeeded: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    pub log_path: String,
    pub output: String,
    pub truncated: bool,
}

/// Validates a SLURM job ID (digits, optional `_array` / `.step` suffix; rejects flags/shell chars).
pub fn validate_slurm_job_id(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 64 {
        return Err(BurlError::InvalidRequest(
            "SLURM job ID must be 1..=64 characters".to_string(),
        ));
    }
    if !trimmed.as_bytes()[0].is_ascii_digit() {
        return Err(BurlError::InvalidRequest(format!(
            "invalid SLURM job ID '{trimmed}': must start with a digit"
        )));
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_digit() || matches!(c, '_' | '.' | '+' | '[' | ']' | '-'))
    {
        return Err(BurlError::InvalidRequest(format!(
            "invalid SLURM job ID '{trimmed}'"
        )));
    }
    Ok(trimmed.to_string())
}

/// Validates a safe SLURM flag value (partition, account, qos, time, mem, gpus, gres, job-name).
/// Rejects leading `-`, whitespace, and shell metacharacters.
pub fn validate_slurm_value(field: &str, raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 128 {
        return Err(BurlError::InvalidRequest(format!(
            "SLURM {field} must be 1..=128 characters"
        )));
    }
    if trimmed.starts_with('-') {
        return Err(BurlError::InvalidRequest(format!(
            "invalid SLURM {field} '{trimmed}': cannot start with '-'"
        )));
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | ':' | ',' | '/' | '+'))
    {
        return Err(BurlError::InvalidRequest(format!(
            "invalid SLURM {field} '{trimmed}': contains unsupported characters"
        )));
    }
    Ok(trimmed.to_string())
}

/// Classifies a SLURM state string (`PENDING`, `RUNNING`, `COMPLETED`, `FAILED`, `TIMEOUT`, etc.)
/// into `(is_terminal, succeeded)`.
pub fn classify_slurm_state(state: &str) -> (bool, bool) {
    let base = state
        .split_whitespace()
        .next()
        .unwrap_or("")
        .trim_end_matches('+')
        .to_ascii_uppercase();
    match base.as_str() {
        "COMPLETED" => (true, true),
        "FAILED" | "BOOT_FAIL" | "DEADLINE" | "NODE_FAIL" | "OUT_OF_MEMORY" | "PREEMPTED"
        | "TIMEOUT" | "CANCELLED" | "REVOKED" => (true, false),
        _ => (false, false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_slurm_ids_and_values() {
        assert_eq!(validate_slurm_job_id("12345").unwrap(), "12345");
        assert_eq!(validate_slurm_job_id("12345_0").unwrap(), "12345_0");
        assert!(validate_slurm_job_id("--all").is_err());
        assert!(validate_slurm_job_id("123; rm -rf /").is_err());

        assert_eq!(validate_slurm_value("partition", "gpu-a100").unwrap(), "gpu-a100");
        assert_eq!(validate_slurm_value("gres", "gpu:a100:2").unwrap(), "gpu:a100:2");
        assert!(validate_slurm_value("partition", "--export=ALL").is_err());
        assert!(validate_slurm_value("mem", "16G; id").is_err());
    }

    #[test]
    fn classifies_slurm_states_accurately() {
        assert_eq!(classify_slurm_state("PENDING"), (false, false));
        assert_eq!(classify_slurm_state("RUNNING"), (false, false));
        assert_eq!(classify_slurm_state("COMPLETING"), (false, false));
        assert_eq!(classify_slurm_state("COMPLETED"), (true, true));
        assert_eq!(classify_slurm_state("FAILED"), (true, false));
        assert_eq!(classify_slurm_state("CANCELLED by 1000"), (true, false));
        assert_eq!(classify_slurm_state("OUT_OF_MEMORY"), (true, false));
        assert_eq!(classify_slurm_state("TIMEOUT"), (true, false));
    }
}
