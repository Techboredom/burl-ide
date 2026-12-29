use async_trait::async_trait;
use burl_core::{
    is_allowed_launch_env, is_blocked_child_env, is_control_plane_secret_env,
    normalize_lexical_rel_path, validate_auth_subpath, validate_container_image_ref,
    validate_env_key, validate_git_ref_name, AuthTerminalSpec, BurlError, ContainerExecResult,
    ContainerExecSpec, ExecOutput, JobRunner, LaunchSpec, OutputChunk, OutputStream,
    PreviewEndpoint, RecoveredJob, RecoveredJobState, RemoteTerminal, Result, RunSpec,
    RunningProcess, WorkspaceHandle,
};
use futures_util::{AsyncBufReadExt, SinkExt, StreamExt};
use k8s_openapi::api::core::v1::{
    Capabilities, Container, EmptyDirVolumeSource, EnvFromSource, EnvVar,
    PersistentVolumeClaimVolumeSource, Pod, PodSecurityContext, PodSpec, ResourceRequirements,
    SeccompProfile, SecretEnvSource, SecurityContext, Volume, VolumeMount,
};
use k8s_openapi::apimachinery::pkg::api::resource::Quantity;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::{ObjectMeta, Status};
use kube::api::{Api, AttachParams, DeleteParams, ListParams, LogParams, PostParams, TerminalSize};
use kube::Client;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot};
use tracing::{debug, info, warn};
use uuid::Uuid;

const MANAGED_BY_LABEL: &str = "app.kubernetes.io/managed-by";
const JOB_ID_LABEL: &str = "burl.dev/job-id";
const PARENT_JOB_ID_LABEL: &str = "burl.dev/parent-job-id";
const EXEC_ID_LABEL: &str = "burl.dev/exec-id";
const WORKSPACE_MOUNT_PATH: &str = "/workspace";
const MAX_EXEC_OUTPUT_BYTES: usize = 4 * 1024 * 1024;
const MAX_CONTAINER_EXEC_OUTPUT_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone)]
pub struct K8sRunnerConfig {
    pub namespace: String,
    pub image: String,
    pub git_clone_image: String,
    pub image_pull_policy: String,
    pub service_account: Option<String>,
    pub secret_name: Option<String>,
    pub pvc_name: Option<String>,
    /// Optional dedicated PVC for shared provider CLI auth tokens (defaults to `pvc_name` when unset).
    pub auth_pvc_name: Option<String>,
    pub cpu_request: String,
    pub cpu_limit: String,
    pub memory_request: String,
    pub memory_limit: String,
}

impl Default for K8sRunnerConfig {
    fn default() -> Self {
        Self {
            namespace: "default".to_string(),
            image: "ghcr.io/burl-dev/burl-agent:latest".to_string(),
            git_clone_image: "alpine/git:2.47.2".to_string(),
            image_pull_policy: "IfNotPresent".to_string(),
            service_account: None,
            secret_name: None,
            pvc_name: None,
            auth_pvc_name: None,
            cpu_request: "250m".to_string(),
            cpu_limit: "2".to_string(),
            memory_request: "512Mi".to_string(),
            memory_limit: "4Gi".to_string(),
        }
    }
}

pub struct K8sPodRunner {
    client: Client,
    config: K8sRunnerConfig,
}

impl K8sPodRunner {
    pub async fn try_default(config: K8sRunnerConfig) -> Result<Self> {
        let client = Client::try_default()
            .await
            .map_err(|e| BurlError::Runner(format!("failed to initialize kube client: {e}")))?;
        Ok(Self { client, config })
    }

    fn pods_api(&self) -> Api<Pod> {
        Api::namespaced(self.client.clone(), &self.config.namespace)
    }

    async fn ensure_running_pod(&self, pods: &Api<Pod>, pod_name: &str, hint: &str) -> Result<()> {
        let pod = match pods.get(pod_name).await {
            Ok(p) => p,
            Err(kube::Error::Api(err)) if err.code == 404 => {
                return Err(BurlError::InvalidState(format!(
                    "Kubernetes pod '{pod_name}' is not running or has already been cleaned up{hint}"
                )));
            }
            Err(e) => {
                return Err(BurlError::Runner(format!(
                    "failed to inspect pod '{pod_name}': {e}"
                )));
            }
        };
        let phase = pod
            .status
            .as_ref()
            .and_then(|s| s.phase.as_deref())
            .unwrap_or("Unknown");
        if phase != "Running" {
            return Err(BurlError::InvalidState(format!(
                "Kubernetes pod '{pod_name}' is in phase '{phase}'; operation requires a Running pod{hint}"
            )));
        }
        Ok(())
    }
}

fn pod_name_for_job(job_id: Uuid) -> String {
    let short = &job_id.simple().to_string()[..12];
    format!("burl-job-{short}")
}

/// Deterministic PVC subPath used for a job's `/workspace` volume when a shared PVC is configured.
pub fn workspace_subpath_for_job(job_id: Uuid) -> String {
    let short = &job_id.simple().to_string()[..12];
    format!("job-{short}")
}

/// Interactive TTY attach parameters for `pods/exec` into the agent container.
fn exec_attach_params(container: &str) -> AttachParams {
    AttachParams::interactive_tty().container(container)
}

/// Non-interactive attach parameters for one-shot `pods/exec` commands (file browsing, git).
fn non_tty_exec_params(container: &str, with_stdin: bool) -> AttachParams {
    AttachParams::default()
        .container(container)
        .stdin(with_stdin)
        .stdout(true)
        .stderr(true)
        .tty(false)
}

/// Interactive shell command executed inside remote agent Pods via `pods/exec`.
fn exec_shell_command() -> Vec<String> {
    vec![
        "/bin/sh".to_string(),
        "-c".to_string(),
        format!(
            "cd {WORKSPACE_MOUNT_PATH} 2>/dev/null || true; if command -v bash >/dev/null 2>&1; then exec bash -i; else exec sh -i; fi"
        ),
    ]
}

/// Maps a Kubernetes `Pod` resource to its `RecoveredJobState`.
fn classify_pod_state(pod: &Pod) -> RecoveredJobState {
    let Some(status) = &pod.status else {
        return RecoveredJobState::Running;
    };

    if let Some(inits) = &status.init_container_statuses {
        for init in inits {
            if let Some(term) = init.state.as_ref().and_then(|s| s.terminated.as_ref()) {
                if term.exit_code != 0 {
                    let msg = term
                        .message
                        .clone()
                        .filter(|m| !m.trim().is_empty())
                        .unwrap_or_else(|| {
                            format!(
                                "init container '{}' failed with exit code {}",
                                init.name, term.exit_code
                            )
                        });
                    return RecoveredJobState::Failed {
                        exit_code: Some(term.exit_code),
                        message: Some(msg),
                    };
                }
            }
        }
    }

    if let Some(statuses) = &status.container_statuses {
        if let Some(agent_st) = statuses.iter().find(|s| s.name == "agent") {
            if let Some(term) = agent_st.state.as_ref().and_then(|s| s.terminated.as_ref()) {
                return if term.exit_code == 0 {
                    RecoveredJobState::Succeeded {
                        exit_code: Some(0),
                    }
                } else {
                    RecoveredJobState::Failed {
                        exit_code: Some(term.exit_code),
                        message: term
                            .message
                            .clone()
                            .filter(|m| !m.trim().is_empty())
                            .or_else(|| term.reason.clone()),
                    }
                };
            }
        }
    }

    match status.phase.as_deref() {
        Some("Pending") | Some("Running") => RecoveredJobState::Running,
        Some("Succeeded") => RecoveredJobState::Succeeded {
            exit_code: Some(0),
        },
        Some("Failed") => RecoveredJobState::Failed {
            exit_code: Some(1),
            message: status.message.clone().or_else(|| status.reason.clone()),
        },
        other => RecoveredJobState::Failed {
            exit_code: None,
            message: Some(format!(
                "pod in unexpected phase '{}'",
                other.unwrap_or("Unknown")
            )),
        },
    }
}

/// Extracts a process exit code from a Kubernetes `pods/exec` status channel payload.
fn parse_exec_status_exit_code(status: Option<&Status>) -> i32 {
    let Some(st) = status else {
        return 0;
    };
    if st.status.as_deref() == Some("Success") {
        return 0;
    }
    if let Some(details) = &st.details {
        if let Some(causes) = &details.causes {
            for cause in causes {
                if cause.reason.as_deref() == Some("ExitCode") {
                    if let Some(code) = cause
                        .message
                        .as_deref()
                        .and_then(|m| m.trim().parse::<i32>().ok())
                    {
                        return code;
                    }
                }
            }
        }
    }
    1
}

fn is_remote_git_url(repo: &str) -> bool {
    let trimmed = repo.trim();
    !trimmed.starts_with('-')
        && (trimmed.starts_with("https://")
            || trimmed.starts_with("http://")
            || trimmed.starts_with("ssh://")
            || trimmed.starts_with("git@"))
}

fn hardened_container_security_context() -> SecurityContext {
    SecurityContext {
        allow_privilege_escalation: Some(false),
        run_as_non_root: Some(true),
        read_only_root_filesystem: Some(true),
        capabilities: Some(Capabilities {
            drop: Some(vec!["ALL".to_string()]),
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn validate_k8s_quantity(raw: &str, fallback: &str) -> String {
    let s = raw.trim();
    if !s.is_empty()
        && s.len() <= 24
        && !s.starts_with('-')
        && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '.')
    {
        s.to_string()
    } else {
        fallback.to_string()
    }
}

fn env_or(env: &std::collections::HashMap<String, String>, key: &str, default: &str) -> String {
    env.get(key)
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or(default)
        .to_string()
}

/// Pure Pod builder so cluster Pod specs can be unit-tested deterministically offline.
fn build_pod_spec(
    config: &K8sRunnerConfig,
    handle: &WorkspaceHandle,
    launch: &LaunchSpec,
) -> Result<Pod> {
    let pod_name = pod_name_for_job(handle.job_id);

    let mut labels = BTreeMap::new();
    labels.insert(MANAGED_BY_LABEL.to_string(), "burl".to_string());
    labels.insert(
        "app.kubernetes.io/component".to_string(),
        "agent-job".to_string(),
    );
    labels.insert(JOB_ID_LABEL.to_string(), handle.job_id.to_string());

    const INTERNAL_K8S_OVERRIDE_ENVS: &[&str] = &[
        "BURL_K8S_STEP_IMAGE",
        "BURL_K8S_STEP_CPU_REQUEST",
        "BURL_K8S_STEP_CPU_LIMIT",
        "BURL_K8S_STEP_MEMORY_REQUEST",
        "BURL_K8S_STEP_MEMORY_LIMIT",
        "BURL_AUTH_SUBPATH",
        "BURL_USER_HOME_SUBPATH",
        "BURL_USER_HOME_DIR",
    ];
    let step_image = env_or(&launch.env, "BURL_K8S_STEP_IMAGE", &config.image);
    validate_container_image_ref(&step_image)?;
    validate_container_image_ref(&config.git_clone_image)?;

    let cpu_req = validate_k8s_quantity(
        &env_or(&launch.env, "BURL_K8S_STEP_CPU_REQUEST", &config.cpu_request),
        &config.cpu_request,
    );
    let cpu_lim = validate_k8s_quantity(
        &env_or(&launch.env, "BURL_K8S_STEP_CPU_LIMIT", &config.cpu_limit),
        &config.cpu_limit,
    );
    let mem_req = validate_k8s_quantity(
        &env_or(
            &launch.env,
            "BURL_K8S_STEP_MEMORY_REQUEST",
            &config.memory_request,
        ),
        &config.memory_request,
    );
    let mem_lim = validate_k8s_quantity(
        &env_or(
            &launch.env,
            "BURL_K8S_STEP_MEMORY_LIMIT",
            &config.memory_limit,
        ),
        &config.memory_limit,
    );

    let mut env_vars: Vec<EnvVar> = launch
        .env
        .iter()
        .filter(|(k, v)| {
            is_allowed_launch_env(&launch.program, &launch.args, k)
                && !INTERNAL_K8S_OVERRIDE_ENVS
                    .iter()
                    .any(|ik| ik.eq_ignore_ascii_case(k))
                && !v.contains('\0')
        })
        .map(|(k, v)| EnvVar {
            name: k.clone(),
            value: Some(v.clone()),
            ..Default::default()
        })
        .collect();
    env_vars.sort_by(|a, b| a.name.cmp(&b.name));

    let env_from = config.secret_name.as_ref().map(|secret| {
        vec![EnvFromSource {
            secret_ref: Some(SecretEnvSource {
                name: secret.clone(),
                optional: Some(true),
            }),
            ..Default::default()
        }]
    });

    let mut requests = BTreeMap::new();
    requests.insert("cpu".to_string(), Quantity(cpu_req));
    requests.insert("memory".to_string(), Quantity(mem_req));

    let mut limits = BTreeMap::new();
    limits.insert("cpu".to_string(), Quantity(cpu_lim));
    limits.insert("memory".to_string(), Quantity(mem_lim));

    let workspace_subpath = config
        .pvc_name
        .as_ref()
        .map(|_| workspace_subpath_for_job(handle.job_id));
    let volume_mount = VolumeMount {
        name: "workspace".to_string(),
        mount_path: WORKSPACE_MOUNT_PATH.to_string(),
        sub_path: workspace_subpath,
        ..Default::default()
    };
    let tmp_mount = VolumeMount {
        name: "tmp".to_string(),
        mount_path: "/tmp".to_string(),
        ..Default::default()
    };
    let mut agent_volume_mounts = vec![volume_mount.clone(), tmp_mount.clone()];
    if config.pvc_name.is_some() {
        if let Some(run_id) = launch
            .env
            .get("BURL_PIPELINE_RUN_ID")
            .map(|s| s.trim())
            .filter(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'))
        {
            agent_volume_mounts.push(VolumeMount {
                name: "workspace".to_string(),
                mount_path: "/burl-artifacts".to_string(),
                sub_path: Some(format!("artifacts/{run_id}")),
                ..Default::default()
            });
        }
    }

    let workspace_volume = match &config.pvc_name {
        Some(pvc) => Volume {
            name: "workspace".to_string(),
            persistent_volume_claim: Some(PersistentVolumeClaimVolumeSource {
                claim_name: pvc.clone(),
                read_only: Some(false),
            }),
            ..Default::default()
        },
        None => Volume {
            name: "workspace".to_string(),
            empty_dir: Some(EmptyDirVolumeSource::default()),
            ..Default::default()
        },
    };

    let mut extra_volumes: Vec<Volume> = Vec::new();
    let mut mounted_home_burl = false;
    if let Some(raw_home_subpath) = launch.env.get("BURL_USER_HOME_SUBPATH") {
        mounted_home_burl = true;
        let subpath = validate_auth_subpath(raw_home_subpath)?;
        let pvc_subpath = format!("homes/{subpath}");
        let effective_home_pvc = config
            .auth_pvc_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                config
                    .pvc_name
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            });
        match effective_home_pvc {
            Some(pvc) if config.pvc_name.as_deref() == Some(pvc) => {
                agent_volume_mounts.push(VolumeMount {
                    name: "workspace".to_string(),
                    mount_path: "/home/burl".to_string(),
                    sub_path: Some(pvc_subpath),
                    ..Default::default()
                });
            }
            Some(dedicated_pvc) => {
                extra_volumes.push(Volume {
                    name: "burl-user-home".to_string(),
                    persistent_volume_claim: Some(PersistentVolumeClaimVolumeSource {
                        claim_name: dedicated_pvc.to_string(),
                        read_only: Some(false),
                    }),
                    ..Default::default()
                });
                agent_volume_mounts.push(VolumeMount {
                    name: "burl-user-home".to_string(),
                    mount_path: "/home/burl".to_string(),
                    sub_path: Some(pvc_subpath),
                    ..Default::default()
                });
            }
            None => {
                extra_volumes.push(Volume {
                    name: "burl-user-home".to_string(),
                    empty_dir: Some(EmptyDirVolumeSource {
                        size_limit: Some(Quantity("256Mi".to_string())),
                        ..Default::default()
                    }),
                    ..Default::default()
                });
                agent_volume_mounts.push(VolumeMount {
                    name: "burl-user-home".to_string(),
                    mount_path: "/home/burl".to_string(),
                    ..Default::default()
                });
            }
        }
    }
    let mut mounted_auth_burl = false;
    if let Some(raw_auth_subpath) = launch.env.get("BURL_AUTH_SUBPATH") {
        mounted_auth_burl = true;
        let subpath = validate_auth_subpath(raw_auth_subpath)?;
        let pvc_subpath = format!("homes/{subpath}");
        let effective_auth_pvc = config
            .auth_pvc_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                config
                    .pvc_name
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            });

        match effective_auth_pvc {
            Some(pvc) if config.pvc_name.as_deref() == Some(pvc) => {
                agent_volume_mounts.push(VolumeMount {
                    name: "workspace".to_string(),
                    mount_path: "/burl-auth".to_string(),
                    sub_path: Some(pvc_subpath),
                    ..Default::default()
                });
            }
            Some(dedicated_pvc) => {
                extra_volumes.push(Volume {
                    name: "burl-auth".to_string(),
                    persistent_volume_claim: Some(PersistentVolumeClaimVolumeSource {
                        claim_name: dedicated_pvc.to_string(),
                        read_only: Some(false),
                    }),
                    ..Default::default()
                });
                agent_volume_mounts.push(VolumeMount {
                    name: "burl-auth".to_string(),
                    mount_path: "/burl-auth".to_string(),
                    sub_path: Some(pvc_subpath),
                    ..Default::default()
                });
            }
            None => {
                extra_volumes.push(Volume {
                    name: "burl-auth".to_string(),
                    empty_dir: Some(EmptyDirVolumeSource {
                        size_limit: Some(Quantity("256Mi".to_string())),
                        ..Default::default()
                    }),
                    ..Default::default()
                });
                agent_volume_mounts.push(VolumeMount {
                    name: "burl-auth".to_string(),
                    mount_path: "/burl-auth".to_string(),
                    ..Default::default()
                });
            }
        }
    }

    if !env_vars.iter().any(|e| e.name == "HOME") {
        if mounted_home_burl {
            env_vars.push(EnvVar {
                name: "HOME".to_string(),
                value: Some("/home/burl".to_string()),
                ..Default::default()
            });
            env_vars.sort_by(|a, b| a.name.cmp(&b.name));
        } else if mounted_auth_burl {
            env_vars.push(EnvVar {
                name: "HOME".to_string(),
                value: Some("/burl-auth".to_string()),
                ..Default::default()
            });
            env_vars.sort_by(|a, b| a.name.cmp(&b.name));
        }
    }

    let container_sec_ctx = hardened_container_security_context();

    // If the job references a remote git URL, inject a git-clone initContainer.
    let mut init_containers = Vec::new();
    if let Some(repo_root) = &handle.repo_root {
        let repo_str = repo_root.to_string_lossy().to_string();
        if is_remote_git_url(&repo_str) {
            let mut clone_script = String::from("set -eu; ");
            let mut init_env = vec![EnvVar {
                name: "BURL_GIT_REPO".to_string(),
                value: Some(repo_str),
                ..Default::default()
            }];

            let base_branch = handle
                .base_branch
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());

            let clone_cmd = if let Some(base) = base_branch {
                init_env.push(EnvVar {
                    name: "BURL_GIT_BASE_BRANCH".to_string(),
                    value: Some(base.to_string()),
                    ..Default::default()
                });
                format!(
                    "git clone --depth 1 --branch \"$BURL_GIT_BASE_BRANCH\" -- \"$BURL_GIT_REPO\" {WORKSPACE_MOUNT_PATH}"
                )
            } else {
                format!("git clone --depth 1 -- \"$BURL_GIT_REPO\" {WORKSPACE_MOUNT_PATH}")
            };

            if let Some(branch) = handle.branch.as_deref() {
                init_env.push(EnvVar {
                    name: "BURL_GIT_BRANCH".to_string(),
                    value: Some(branch.to_string()),
                    ..Default::default()
                });
                clone_script.push_str(&format!(
                    "{clone_cmd} && cd {WORKSPACE_MOUNT_PATH} && git checkout -B \"$BURL_GIT_BRANCH\""
                ));
            } else {
                clone_script.push_str(&clone_cmd);
            }

            let mut init_req = BTreeMap::new();
            init_req.insert("cpu".to_string(), Quantity("100m".to_string()));
            init_req.insert("memory".to_string(), Quantity("128Mi".to_string()));
            let mut init_lim = BTreeMap::new();
            init_lim.insert("cpu".to_string(), Quantity("500m".to_string()));
            init_lim.insert("memory".to_string(), Quantity("512Mi".to_string()));

            init_containers.push(Container {
                name: "git-clone".to_string(),
                image: Some(config.git_clone_image.clone()),
                image_pull_policy: Some(config.image_pull_policy.clone()),
                command: Some(vec!["/bin/sh".to_string(), "-c".to_string(), clone_script]),
                env: Some(init_env),
                // Do NOT mount LLM/agent secrets into git-clone initContainer
                env_from: None,
                security_context: Some(container_sec_ctx.clone()),
                resources: Some(ResourceRequirements {
                    requests: Some(init_req),
                    limits: Some(init_lim),
                    ..Default::default()
                }),
                volume_mounts: Some(vec![volume_mount.clone(), tmp_mount.clone()]),
                ..Default::default()
            });
        }
    }

    let agent_container = Container {
        name: "agent".to_string(),
        image: Some(step_image),
        image_pull_policy: Some(config.image_pull_policy.clone()),
        command: Some(vec![launch.program.clone()]),
        args: if launch.args.is_empty() {
            None
        } else {
            Some(launch.args.clone())
        },
        working_dir: Some(WORKSPACE_MOUNT_PATH.to_string()),
        env: Some(env_vars),
        env_from,
        security_context: Some(container_sec_ctx),
        resources: Some(ResourceRequirements {
            requests: Some(requests),
            limits: Some(limits),
            ..Default::default()
        }),
        volume_mounts: Some(agent_volume_mounts),
        ..Default::default()
    };

    let tmp_volume = Volume {
        name: "tmp".to_string(),
        empty_dir: Some(EmptyDirVolumeSource {
            size_limit: Some(Quantity("1Gi".to_string())),
            ..Default::default()
        }),
        ..Default::default()
    };

    Ok(Pod {
        metadata: ObjectMeta {
            name: Some(pod_name),
            namespace: Some(config.namespace.clone()),
            labels: Some(labels),
            ..Default::default()
        },
        spec: Some(PodSpec {
            restart_policy: Some("Never".to_string()),
            service_account_name: config.service_account.clone(),
            automount_service_account_token: Some(false),
            security_context: Some(PodSecurityContext {
                run_as_non_root: Some(true),
                run_as_user: Some(10001),
                run_as_group: Some(10001),
                fs_group: Some(10001),
                seccomp_profile: Some(SeccompProfile {
                    type_: "RuntimeDefault".to_string(),
                    ..Default::default()
                }),
                ..Default::default()
            }),
            init_containers: if init_containers.is_empty() {
                None
            } else {
                Some(init_containers)
            },
            containers: vec![agent_container],
            volumes: Some({
                let mut vols = vec![workspace_volume, tmp_volume];
                vols.extend(extra_volumes);
                vols
            }),
            ..Default::default()
        }),
        ..Default::default()
    })
}

fn auth_pod_name(session_id: Uuid) -> String {
    let short = &session_id.simple().to_string()[..12];
    format!("burl-auth-{short}")
}

fn ephemeral_exec_pod_name(job_id: Uuid, exec_id: Uuid) -> String {
    let j = &job_id.simple().to_string()[..8];
    let e = &exec_id.simple().to_string()[..8];
    format!("burl-exec-{j}-{e}")
}

/// Pure builder for an ephemeral build/test Pod that shares the parent job's RWX PVC `/workspace`
/// subpath, runs hardened non-root (UID 10001) with writable `/tmp` toolchain caches, and receives
/// zero K8s RBAC, zero LLM secrets, and zero job-exec tokens.
fn build_ephemeral_container_pod_spec(
    config: &K8sRunnerConfig,
    spec: &ContainerExecSpec,
) -> Result<Pod> {
    let pvc = config
        .pvc_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            BurlError::InvalidState(
                "spawning ephemeral build/test Pods in Kubernetes requires a shared RWX PVC (configure BURL_K8S_PVC_NAME)"
                    .to_string(),
            )
        })?;

    validate_container_image_ref(&spec.image)?;

    let working_dir = match spec
        .workdir
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != ".")
    {
        Some(rel) => {
            let clean = normalize_lexical_rel_path(rel)?;
            if clean == "." || clean.is_empty() {
                WORKSPACE_MOUNT_PATH.to_string()
            } else {
                format!("{WORKSPACE_MOUNT_PATH}/{clean}")
            }
        }
        None => WORKSPACE_MOUNT_PATH.to_string(),
    };

    let pod_name = ephemeral_exec_pod_name(spec.job_id, spec.exec_id);
    let mut labels = BTreeMap::new();
    labels.insert(MANAGED_BY_LABEL.to_string(), "burl".to_string());
    // Reuse `agent-job` component label so `burl-agent-isolation` NetworkPolicy applies identically.
    labels.insert(
        "app.kubernetes.io/component".to_string(),
        "agent-job".to_string(),
    );
    // Intentionally use `parent-job-id` (NOT `burl.dev/job-id`) so startup reconcile() ignores ephemeral exec pods.
    labels.insert(PARENT_JOB_ID_LABEL.to_string(), spec.job_id.to_string());
    labels.insert(EXEC_ID_LABEL.to_string(), spec.exec_id.to_string());

    let default_env: &[(&str, &str)] = &[
        ("HOME", "/tmp/home"),
        ("CARGO_HOME", "/tmp/cargo"),
        ("PIP_CACHE_DIR", "/tmp/pip-cache"),
        ("UV_CACHE_DIR", "/tmp/uv-cache"),
        ("GOCACHE", "/tmp/go-cache"),
        ("GOMODCACHE", "/tmp/go-mod"),
        ("XDG_CACHE_HOME", "/tmp/.cache"),
        ("XDG_CONFIG_HOME", "/tmp/.config"),
        ("npm_config_cache", "/tmp/npm-cache"),
        ("NO_COLOR", "1"),
        ("TERM", "dumb"),
        ("BURL_WORKSPACE_DIR", WORKSPACE_MOUNT_PATH),
    ];

    let mut env_map: BTreeMap<String, String> = default_env
        .iter()
        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
        .collect();

    for (k, v) in &spec.env {
        if validate_env_key(k).is_ok()
            && !is_control_plane_secret_env(k)
            && !is_blocked_child_env(k)
            && !k.eq_ignore_ascii_case("BURL_JOB_EXEC_TOKEN")
            && !k.eq_ignore_ascii_case("BURL_JOB_SPAWN_TOKEN")
            && !k.eq_ignore_ascii_case("BURL_JOB_SLURM_TOKEN")
            && !v.contains('\0')
        {
            env_map.insert(k.clone(), v.clone());
        }
    }

    let env_vars: Vec<EnvVar> = env_map
        .into_iter()
        .map(|(name, value)| EnvVar {
            name,
            value: Some(value),
            ..Default::default()
        })
        .collect();

    let cpu_lim = spec
        .cpu_limit
        .as_deref()
        .map(|v| validate_k8s_quantity(v, &config.cpu_limit))
        .unwrap_or_else(|| config.cpu_limit.clone());
    let mem_lim = spec
        .memory_limit
        .as_deref()
        .map(|v| validate_k8s_quantity(v, &config.memory_limit))
        .unwrap_or_else(|| config.memory_limit.clone());

    let mut requests = BTreeMap::new();
    requests.insert("cpu".to_string(), Quantity(config.cpu_request.clone()));
    requests.insert("memory".to_string(), Quantity(config.memory_request.clone()));
    let mut limits = BTreeMap::new();
    limits.insert("cpu".to_string(), Quantity(cpu_lim));
    limits.insert("memory".to_string(), Quantity(mem_lim));

    let shell_wrapper =
        "mkdir -p /tmp/home /tmp/cargo /tmp/pip-cache /tmp/uv-cache /tmp/.cache /tmp/.config /tmp/go-cache /tmp/go-mod /tmp/npm-cache && exec /bin/sh -c \"$1\"";

    let container = Container {
        name: "runner".to_string(),
        image: Some(spec.image.clone()),
        image_pull_policy: Some(config.image_pull_policy.clone()),
        command: Some(vec![
            "/bin/sh".to_string(),
            "-c".to_string(),
            shell_wrapper.to_string(),
            "burl-exec".to_string(),
            spec.command.clone(),
        ]),
        working_dir: Some(working_dir),
        env: Some(env_vars),
        // Never mount LLM API secrets into ephemeral build/test pods
        env_from: None,
        security_context: Some(hardened_container_security_context()),
        resources: Some(ResourceRequirements {
            requests: Some(requests),
            limits: Some(limits),
            ..Default::default()
        }),
        volume_mounts: Some(vec![
            VolumeMount {
                name: "workspace".to_string(),
                mount_path: WORKSPACE_MOUNT_PATH.to_string(),
                sub_path: Some(workspace_subpath_for_job(spec.job_id)),
                ..Default::default()
            },
            VolumeMount {
                name: "tmp".to_string(),
                mount_path: "/tmp".to_string(),
                ..Default::default()
            },
        ]),
        ..Default::default()
    };

    Ok(Pod {
        metadata: ObjectMeta {
            name: Some(pod_name),
            namespace: Some(config.namespace.clone()),
            labels: Some(labels),
            ..Default::default()
        },
        spec: Some(PodSpec {
            restart_policy: Some("Never".to_string()),
            active_deadline_seconds: Some(spec.timeout_secs.clamp(10, 1800) as i64),
            service_account_name: config.service_account.clone(),
            automount_service_account_token: Some(false),
            security_context: Some(PodSecurityContext {
                run_as_non_root: Some(true),
                run_as_user: Some(10001),
                run_as_group: Some(10001),
                fs_group: Some(10001),
                seccomp_profile: Some(SeccompProfile {
                    type_: "RuntimeDefault".to_string(),
                    ..Default::default()
                }),
                ..Default::default()
            }),
            containers: vec![container],
            volumes: Some(vec![
                Volume {
                    name: "workspace".to_string(),
                    persistent_volume_claim: Some(PersistentVolumeClaimVolumeSource {
                        claim_name: pvc.to_string(),
                        read_only: Some(false),
                    }),
                    ..Default::default()
                },
                Volume {
                    name: "tmp".to_string(),
                    empty_dir: Some(EmptyDirVolumeSource {
                        size_limit: Some(Quantity("4Gi".to_string())),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            ]),
            ..Default::default()
        }),
        ..Default::default()
    })
}

/// Pure builder for an ephemeral interactive provider-auth CLI login Pod backed by the shared PVC.
fn build_auth_login_pod_spec(config: &K8sRunnerConfig, spec: &AuthTerminalSpec) -> Result<Pod> {
    let auth_pvc = config
        .auth_pvc_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            config
                .pvc_name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .ok_or_else(|| {
            BurlError::InvalidState(
                "Interactive CLI login in Kubernetes requires a shared RWX PVC (configure config.k8s.pvcName or config.k8s.authPvcName), or use built-in Web OAuth / Token Import instead"
                    .to_string(),
            )
        })?;

    let subpath = validate_auth_subpath(&spec.auth_subpath)?;
    let image = spec
        .image_override
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| config.image.trim());
    validate_container_image_ref(image)?;

    let pod_name = auth_pod_name(spec.session_id);
    let mut labels = BTreeMap::new();
    labels.insert(MANAGED_BY_LABEL.to_string(), "burl".to_string());
    labels.insert(
        "app.kubernetes.io/component".to_string(),
        "provider-auth".to_string(),
    );

    let mut env_vars: Vec<EnvVar> = spec
        .env
        .iter()
        .filter(|(k, v)| {
            validate_env_key(k).is_ok()
                && !is_control_plane_secret_env(k)
                && !is_blocked_child_env(k)
                && !v.contains('\0')
        })
        .map(|(k, v)| EnvVar {
            name: k.clone(),
            value: Some(v.clone()),
            ..Default::default()
        })
        .collect();
    env_vars.push(EnvVar {
        name: "TERM".to_string(),
        value: Some("xterm-256color".to_string()),
        ..Default::default()
    });
    env_vars.push(EnvVar {
        name: "COLORTERM".to_string(),
        value: Some("truecolor".to_string()),
        ..Default::default()
    });
    env_vars.sort_by(|a, b| a.name.cmp(&b.name));

    let mut requests = BTreeMap::new();
    requests.insert("cpu".to_string(), Quantity("100m".to_string()));
    requests.insert("memory".to_string(), Quantity("256Mi".to_string()));
    let mut limits = BTreeMap::new();
    limits.insert("cpu".to_string(), Quantity("1".to_string()));
    limits.insert("memory".to_string(), Quantity("1Gi".to_string()));

    let container = Container {
        name: "auth".to_string(),
        image: Some(image.to_string()),
        image_pull_policy: Some(config.image_pull_policy.clone()),
        command: Some(vec![
            "/bin/sh".to_string(),
            "-c".to_string(),
            "sleep 900".to_string(),
        ]),
        working_dir: Some("/burl-auth".to_string()),
        env: Some(env_vars),
        security_context: Some(hardened_container_security_context()),
        resources: Some(ResourceRequirements {
            requests: Some(requests),
            limits: Some(limits),
            ..Default::default()
        }),
        volume_mounts: Some(vec![
            VolumeMount {
                name: "burl-auth".to_string(),
                mount_path: "/burl-auth".to_string(),
                sub_path: Some(format!("homes/{subpath}")),
                ..Default::default()
            },
            VolumeMount {
                name: "tmp".to_string(),
                mount_path: "/tmp".to_string(),
                ..Default::default()
            },
        ]),
        ..Default::default()
    };

    Ok(Pod {
        metadata: ObjectMeta {
            name: Some(pod_name),
            namespace: Some(config.namespace.clone()),
            labels: Some(labels),
            ..Default::default()
        },
        spec: Some(PodSpec {
            restart_policy: Some("Never".to_string()),
            service_account_name: config.service_account.clone(),
            automount_service_account_token: Some(false),
            security_context: Some(PodSecurityContext {
                run_as_non_root: Some(true),
                run_as_user: Some(10001),
                run_as_group: Some(10001),
                fs_group: Some(10001),
                seccomp_profile: Some(SeccompProfile {
                    type_: "RuntimeDefault".to_string(),
                    ..Default::default()
                }),
                ..Default::default()
            }),
            containers: vec![container],
            volumes: Some(vec![
                Volume {
                    name: "burl-auth".to_string(),
                    persistent_volume_claim: Some(PersistentVolumeClaimVolumeSource {
                        claim_name: auth_pvc.to_string(),
                        read_only: Some(false),
                    }),
                    ..Default::default()
                },
                Volume {
                    name: "tmp".to_string(),
                    empty_dir: Some(EmptyDirVolumeSource {
                        size_limit: Some(Quantity("256Mi".to_string())),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            ]),
            ..Default::default()
        }),
        ..Default::default()
    })
}

async fn read_bounded<R: tokio::io::AsyncRead + Unpin>(mut reader: R, limit: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        match reader.read(&mut buf).await {
            Ok(0) => break,
            Ok(n) => {
                let remaining = limit.saturating_sub(out.len());
                if remaining == 0 {
                    // Drain remaining bytes so the exec stream finishes cleanly.
                    continue;
                }
                let take = n.min(remaining);
                out.extend_from_slice(&buf[..take]);
            }
            Err(_) => break,
        }
    }
    out
}

#[async_trait]
impl JobRunner for K8sPodRunner {
    async fn provision(&self, spec: &RunSpec) -> Result<WorkspaceHandle> {
        let repo_display = spec.repo_path.display().to_string();
        if repo_display.trim().starts_with('-') {
            return Err(BurlError::InvalidRequest(
                "repository URL or path cannot start with '-'".to_string(),
            ));
        }

        let base_branch = spec
            .base_branch
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        if let Some(ref base) = base_branch {
            validate_git_ref_name(base)?;
        }

        let short = &spec.job_id.simple().to_string()[..8];
        let branch = format!("burl/{short}");
        let note = if is_remote_git_url(&repo_display) {
            if let Some(ref base) = base_branch {
                format!(
                    "Kubernetes Pod workspace in namespace '{}' (init-container cloning {repo_display} from '{base}' onto {branch})",
                    self.config.namespace
                )
            } else {
                format!(
                    "Kubernetes Pod workspace in namespace '{}' (init-container cloning {repo_display} onto {branch})",
                    self.config.namespace
                )
            }
        } else {
            format!(
                "Kubernetes Pod workspace in namespace '{}' using image '{}'",
                self.config.namespace, self.config.image
            )
        };

        Ok(WorkspaceHandle {
            job_id: spec.job_id,
            path: PathBuf::from(WORKSPACE_MOUNT_PATH),
            repo_root: Some(spec.repo_path.clone()),
            base_branch,
            branch: Some(branch),
            is_worktree: false,
            note: Some(note),
        })
    }

    async fn start(&self, handle: &WorkspaceHandle, launch: LaunchSpec) -> Result<RunningProcess> {
        let pods = self.pods_api();
        let pod = build_pod_spec(&self.config, handle, &launch)?;
        let pod_name = pod
            .metadata
            .name
            .clone()
            .unwrap_or_else(|| pod_name_for_job(handle.job_id));

        pods.create(&PostParams::default(), &pod)
            .await
            .map_err(|e| BurlError::Runner(format!("failed to create pod '{pod_name}': {e}")))?;

        info!(
            job_id = %handle.job_id,
            pod = %pod_name,
            namespace = %self.config.namespace,
            "created Kubernetes agent pod"
        );

        Ok(spawn_pod_monitor(pods, pod_name))
    }

    async fn attach_running(&self, job_id: Uuid) -> Result<Option<RunningProcess>> {
        let pods = self.pods_api();
        let pod_name = pod_name_for_job(job_id);
        let pod = match pods.get(&pod_name).await {
            Ok(p) => p,
            Err(kube::Error::Api(err)) if err.code == 404 => return Ok(None),
            Err(e) => {
                return Err(BurlError::Runner(format!(
                    "failed to inspect pod '{pod_name}' for re-attach: {e}"
                )));
            }
        };

        if !matches!(classify_pod_state(&pod), RecoveredJobState::Running) {
            return Ok(None);
        }

        info!(
            job_id = %job_id,
            pod = %pod_name,
            namespace = %self.config.namespace,
            "re-attaching lifecycle monitor to running Kubernetes pod"
        );

        Ok(Some(spawn_pod_monitor(pods, pod_name)))
    }

    async fn cancel(&self, job_id: Uuid) -> Result<()> {
        let pods = self.pods_api();
        // Best-effort cleanup of any ephemeral build/test pods spawned by this job
        let child_lp = ListParams::default().labels(&format!(
            "{MANAGED_BY_LABEL}=burl,{PARENT_JOB_ID_LABEL}={job_id}"
        ));
        if let Ok(children) = pods.list(&child_lp).await {
            for child in children.items {
                if let Some(name) = child.metadata.name {
                    let _ = pods.delete(&name, &DeleteParams::default()).await;
                }
            }
        }

        let pod_name = pod_name_for_job(job_id);
        match pods.delete(&pod_name, &DeleteParams::default()).await {
            Ok(_) => {
                info!(job_id = %job_id, pod = %pod_name, "deleted Kubernetes pod on cancel");
                Ok(())
            }
            Err(kube::Error::Api(err)) if err.code == 404 => Ok(()),
            Err(e) => Err(BurlError::Runner(format!(
                "failed to delete pod '{pod_name}': {e}"
            ))),
        }
    }

    async fn reconcile(&self) -> Result<Vec<RecoveredJob>> {
        let pods = self.pods_api();
        let lp = ListParams::default().labels(&format!("{MANAGED_BY_LABEL}=burl"));
        let list = pods
            .list(&lp)
            .await
            .map_err(|e| BurlError::Runner(format!("failed to list burl pods: {e}")))?;

        let mut recovered = Vec::new();
        for pod in list.items {
            let job_id_str = pod
                .metadata
                .labels
                .as_ref()
                .and_then(|l| l.get(JOB_ID_LABEL))
                .cloned();
            let Some(job_id) = job_id_str.and_then(|s| Uuid::parse_str(&s).ok()) else {
                continue;
            };
            recovered.push(RecoveredJob {
                job_id,
                state: classify_pod_state(&pod),
            });
        }
        Ok(recovered)
    }

    async fn cleanup(&self, handle: &WorkspaceHandle) -> Result<()> {
        self.cancel(handle.job_id).await
    }

    async fn open_terminal(
        &self,
        job_id: Uuid,
        cols: u16,
        rows: u16,
    ) -> Result<Option<RemoteTerminal>> {
        let pods = self.pods_api();
        let pod_name = pod_name_for_job(job_id);

        self.ensure_running_pod(&pods, &pod_name, "").await?;

        let attach_params = exec_attach_params("agent");
        let mut attached = pods
            .exec(&pod_name, exec_shell_command(), &attach_params)
            .await
            .map_err(|e| {
                BurlError::Runner(format!(
                    "failed to start pods/exec interactive shell in '{pod_name}': {e}"
                ))
            })?;

        let (output_tx, output_rx) = mpsc::channel::<Vec<u8>>(256);
        let (input_tx, mut input_rx) = mpsc::channel::<Vec<u8>>(256);
        let (resize_tx, mut resize_rx) = mpsc::channel::<(u16, u16)>(32);

        if let Some(mut stdout) = attached.stdout() {
            let pod_for_log = pod_name.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                loop {
                    match stdout.read(&mut buf).await {
                        Ok(0) => break,
                        Ok(n) => {
                            if output_tx.send(buf[..n].to_vec()).await.is_err() {
                                break;
                            }
                        }
                        Err(e) => {
                            debug!(pod = %pod_for_log, error = %e, "k8s exec stdout stream ended");
                            break;
                        }
                    }
                }
            });
        }

        if let Some(mut stdin) = attached.stdin() {
            let pod_for_log = pod_name.clone();
            tokio::spawn(async move {
                while let Some(bytes) = input_rx.recv().await {
                    if let Err(e) = stdin.write_all(&bytes).await {
                        debug!(pod = %pod_for_log, error = %e, "k8s exec stdin write failed");
                        break;
                    }
                    let _ = stdin.flush().await;
                }
            });
        }

        if let Some(mut term_size_tx) = attached.terminal_size() {
            let initial_cols = cols.max(20);
            let initial_rows = rows.max(4);
            tokio::spawn(async move {
                let _ = term_size_tx
                    .send(TerminalSize {
                        width: initial_cols,
                        height: initial_rows,
                    })
                    .await;
                while let Some((c, r)) = resize_rx.recv().await {
                    if term_size_tx
                        .send(TerminalSize {
                            width: c.max(20),
                            height: r.max(4),
                        })
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
            });
        }

        let pod_for_join = pod_name.clone();
        tokio::spawn(async move {
            if let Err(e) = attached.join().await {
                debug!(pod = %pod_for_join, error = %e, "k8s exec session finished with error");
            } else {
                debug!(pod = %pod_for_join, "k8s exec session closed");
            }
        });

        info!(job_id = %job_id, pod = %pod_name, "attached interactive Kubernetes pods/exec terminal");
        Ok(Some(RemoteTerminal {
            output_rx,
            input_tx,
            resize_tx,
        }))
    }

    async fn open_auth_terminal(&self, spec: AuthTerminalSpec) -> Result<Option<RemoteTerminal>> {
        let pods = self.pods_api();
        let pod = build_auth_login_pod_spec(&self.config, &spec)?;
        let pod_name = pod
            .metadata
            .name
            .clone()
            .unwrap_or_else(|| auth_pod_name(spec.session_id));

        pods.create(&PostParams::default(), &pod)
            .await
            .map_err(|e| {
                BurlError::Runner(format!("failed to create auth login pod '{pod_name}': {e}"))
            })?;

        info!(
            session_id = %spec.session_id,
            pod = %pod_name,
            namespace = %self.config.namespace,
            "created ephemeral Kubernetes provider-auth login pod"
        );

        // Wait up to 60s for the ephemeral login pod to enter Running phase
        let mut ready = false;
        for _ in 0..120 {
            match pods.get(&pod_name).await {
                Ok(p) => {
                    let phase = p
                        .status
                        .as_ref()
                        .and_then(|s| s.phase.as_deref())
                        .unwrap_or("Pending");
                    if phase == "Running" {
                        ready = true;
                        break;
                    }
                    if phase == "Failed" || phase == "Succeeded" {
                        let _ = pods.delete(&pod_name, &DeleteParams::default()).await;
                        return Err(BurlError::Runner(format!(
                            "auth login pod '{pod_name}' exited unexpectedly in phase '{phase}'"
                        )));
                    }
                }
                Err(e) => {
                    let _ = pods.delete(&pod_name, &DeleteParams::default()).await;
                    return Err(BurlError::Runner(format!(
                        "failed inspecting auth login pod '{pod_name}': {e}"
                    )));
                }
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        if !ready {
            let _ = pods.delete(&pod_name, &DeleteParams::default()).await;
            return Err(BurlError::Runner(format!(
                "timed out waiting for auth login pod '{pod_name}' to start"
            )));
        }

        let mut exec_cmd = vec![spec.program.clone()];
        exec_cmd.extend(spec.args.iter().cloned());
        let attach_params = exec_attach_params("auth");
        let mut attached = match pods.exec(&pod_name, exec_cmd, &attach_params).await {
            Ok(a) => a,
            Err(e) => {
                let _ = pods.delete(&pod_name, &DeleteParams::default()).await;
                return Err(BurlError::Runner(format!(
                    "failed to attach interactive login exec in pod '{pod_name}': {e}"
                )));
            }
        };

        let (output_tx, output_rx) = mpsc::channel::<Vec<u8>>(256);
        let (input_tx, mut input_rx) = mpsc::channel::<Vec<u8>>(256);
        let (resize_tx, mut resize_rx) = mpsc::channel::<(u16, u16)>(32);

        let status_rx = attached.take_status();

        if let Some(mut stdout) = attached.stdout() {
            let pod_for_log = pod_name.clone();
            let stdout_tx = output_tx.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                loop {
                    match stdout.read(&mut buf).await {
                        Ok(0) => break,
                        Ok(n) => {
                            if stdout_tx.send(buf[..n].to_vec()).await.is_err() {
                                break;
                            }
                        }
                        Err(e) => {
                            debug!(pod = %pod_for_log, error = %e, "k8s auth exec stdout ended");
                            break;
                        }
                    }
                }
            });
        }

        let pods_for_input_cleanup = pods.clone();
        let pod_for_input_cleanup = pod_name.clone();
        if let Some(mut stdin) = attached.stdin() {
            tokio::spawn(async move {
                while let Some(bytes) = input_rx.recv().await {
                    if stdin.write_all(&bytes).await.is_err() {
                        break;
                    }
                    let _ = stdin.flush().await;
                }
                let _ = pods_for_input_cleanup
                    .delete(&pod_for_input_cleanup, &DeleteParams::default())
                    .await;
            });
        }

        if let Some(mut term_size_tx) = attached.terminal_size() {
            let initial_cols = spec.cols.max(20);
            let initial_rows = spec.rows.max(4);
            tokio::spawn(async move {
                let _ = term_size_tx
                    .send(TerminalSize {
                        width: initial_cols,
                        height: initial_rows,
                    })
                    .await;
                while let Some((c, r)) = resize_rx.recv().await {
                    if term_size_tx
                        .send(TerminalSize {
                            width: c.max(20),
                            height: r.max(4),
                        })
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
            });
        }

        let pods_for_join = pods.clone();
        let pod_for_join = pod_name.clone();
        let status_tx = output_tx;
        tokio::spawn(async move {
            let exec_status = match status_rx {
                Some(fut) => fut.await,
                None => None,
            };
            let _ = attached.join().await;
            if let Some(st) = exec_status {
                if st.status.as_deref() == Some("Failure") {
                    if let Some(msg) = st.message.as_deref().map(str::trim).filter(|m| !m.is_empty())
                    {
                        let _ = status_tx
                            .send(format!("\r\n\x1b[31m[exec error] {msg}\x1b[0m\r\n").into_bytes())
                            .await;
                    }
                }
            }
            drop(status_tx);
            let _ = pods_for_join
                .delete(&pod_for_join, &DeleteParams::default())
                .await;
            debug!(pod = %pod_for_join, "deleted ephemeral Kubernetes auth login pod");
        });

        Ok(Some(RemoteTerminal {
            output_rx,
            input_tx,
            resize_tx,
        }))
    }

    async fn exec_command(
        &self,
        job_id: Uuid,
        cmd: Vec<String>,
        stdin: Option<Vec<u8>>,
    ) -> Result<Option<ExecOutput>> {
        let pods = self.pods_api();
        let pod_name = pod_name_for_job(job_id);

        self.ensure_running_pod(
            &pods,
            &pod_name,
            "; configure a shared RWX PVC (--k8s-pvc-mount-path) to inspect completed job workspaces",
        )
        .await?;

        let params = non_tty_exec_params("agent", stdin.is_some());
        let mut attached = pods.exec(&pod_name, cmd, &params).await.map_err(|e| {
            BurlError::Runner(format!(
                "failed to execute command in pod '{pod_name}': {e}"
            ))
        })?;

        let status_rx = attached.take_status();

        let stdin_task = if let Some(payload) = stdin {
            attached.stdin().map(|mut sink| {
                tokio::spawn(async move {
                    let _ = sink.write_all(&payload).await;
                    let _ = sink.flush().await;
                    let _ = sink.shutdown().await;
                })
            })
        } else {
            None
        };

        let stdout_task = attached
            .stdout()
            .map(|r| tokio::spawn(read_bounded(r, MAX_EXEC_OUTPUT_BYTES)));
        let stderr_task = attached
            .stderr()
            .map(|r| tokio::spawn(read_bounded(r, MAX_EXEC_OUTPUT_BYTES)));

        if let Some(t) = stdin_task {
            let _ = t.await;
        }
        let stdout = match stdout_task {
            Some(t) => t.await.unwrap_or_default(),
            None => Vec::new(),
        };
        let stderr = match stderr_task {
            Some(t) => t.await.unwrap_or_default(),
            None => Vec::new(),
        };

        let status = match status_rx {
            Some(fut) => fut.await,
            None => None,
        };
        let _ = attached.join().await;

        let exit_code = parse_exec_status_exit_code(status.as_ref());
        Ok(Some(ExecOutput {
            stdout,
            stderr,
            exit_code,
        }))
    }

    async fn preview_endpoint(&self, job_id: Uuid) -> Result<PreviewEndpoint> {
        let pods = self.pods_api();
        let pod_name = pod_name_for_job(job_id);
        let pod = match pods.get(&pod_name).await {
            Ok(p) => p,
            Err(kube::Error::Api(err)) if err.code == 404 => {
                return Err(BurlError::InvalidState(format!(
                    "Kubernetes pod '{pod_name}' is not running; preview requires a Running pod"
                )));
            }
            Err(e) => {
                return Err(BurlError::Runner(format!(
                    "failed to inspect pod '{pod_name}': {e}"
                )));
            }
        };
        let phase = pod
            .status
            .as_ref()
            .and_then(|s| s.phase.as_deref())
            .unwrap_or("Unknown");
        if phase != "Running" {
            return Err(BurlError::InvalidState(format!(
                "Kubernetes pod '{pod_name}' is in phase '{phase}'; preview requires a Running pod"
            )));
        }
        let raw_ip = pod
            .status
            .as_ref()
            .and_then(|s| s.pod_ip.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                BurlError::InvalidState(format!(
                    "Kubernetes pod '{pod_name}' has no assigned Pod IP"
                ))
            })?;
        let ip: std::net::IpAddr = raw_ip.parse().map_err(|_| {
            BurlError::Runner(format!(
                "invalid Pod IP '{raw_ip}' reported for '{pod_name}'"
            ))
        })?;
        Ok(PreviewEndpoint::PodIp(ip))
    }

    async fn run_ephemeral_container(
        &self,
        spec: ContainerExecSpec,
    ) -> Result<ContainerExecResult> {
        let started = std::time::Instant::now();
        let pods = self.pods_api();
        let pod = build_ephemeral_container_pod_spec(&self.config, &spec)?;
        let pod_name = pod
            .metadata
            .name
            .clone()
            .unwrap_or_else(|| ephemeral_exec_pod_name(spec.job_id, spec.exec_id));

        info!(
            job_id = %spec.job_id,
            exec_id = %spec.exec_id,
            pod = %pod_name,
            image = %spec.image,
            "spawning ephemeral build/test Kubernetes Pod"
        );

        pods.create(&PostParams::default(), &pod)
            .await
            .map_err(|e| {
                BurlError::Runner(format!(
                    "failed to create ephemeral pod '{pod_name}' ({}): {e}",
                    spec.image
                ))
            })?;

        let timeout_dur = Duration::from_secs(spec.timeout_secs.clamp(10, 1800));
        let deadline = tokio::time::Instant::now() + timeout_dur;
        let mut timed_out = false;
        let mut exit_code: i32 = -1;
        let mut failure_reason: Option<String> = None;

        // Poll until container finishes or deadline elapses
        loop {
            if tokio::time::Instant::now() >= deadline {
                timed_out = true;
                exit_code = 124;
                break;
            }
            let current = match pods.get(&pod_name).await {
                Ok(p) => p,
                Err(e) => {
                    failure_reason = Some(format!("failed to inspect pod '{pod_name}': {e}"));
                    break;
                }
            };

            if let Some(status) = &current.status {
                if let Some(c_statuses) = &status.container_statuses {
                    if let Some(cs) = c_statuses.iter().find(|c| c.name == "runner") {
                        if let Some(term) = cs.state.as_ref().and_then(|s| s.terminated.as_ref()) {
                            exit_code = term.exit_code;
                            if term.exit_code != 0 {
                                failure_reason = term.message.clone().or_else(|| term.reason.clone());
                            }
                            break;
                        }
                        if let Some(wait) = cs.state.as_ref().and_then(|s| s.waiting.as_ref()) {
                            let reason = wait.reason.as_deref().unwrap_or("");
                            if matches!(
                                reason,
                                "ErrImagePull"
                                    | "ImagePullBackOff"
                                    | "InvalidImageName"
                                    | "CreateContainerConfigError"
                                    | "CreateContainerError"
                            ) {
                                exit_code = 125;
                                failure_reason = Some(format!(
                                    "{reason}: {}",
                                    wait.message.as_deref().unwrap_or("failed to start container")
                                ));
                                break;
                            }
                        }
                    }
                }
                match status.phase.as_deref() {
                    Some("Succeeded") => {
                        exit_code = 0;
                        break;
                    }
                    Some("Failed") => {
                        if status.reason.as_deref() == Some("DeadlineExceeded") {
                            timed_out = true;
                            exit_code = 124;
                        } else {
                            exit_code = 1;
                            failure_reason =
                                status.message.clone().or_else(|| status.reason.clone());
                        }
                        break;
                    }
                    _ => {}
                }
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }

        // Collect container logs before deleting the ephemeral Pod
        let log_params = LogParams {
            container: Some("runner".to_string()),
            limit_bytes: Some(MAX_CONTAINER_EXEC_OUTPUT_BYTES as i64),
            ..Default::default()
        };
        let mut output = pods
            .logs(&pod_name, &log_params)
            .await
            .unwrap_or_default();

        if output.trim().is_empty() {
            if let Some(reason) = failure_reason {
                output = reason;
            }
        }
        if timed_out {
            if !output.is_empty() && !output.ends_with('\n') {
                output.push('\n');
            }
            output.push_str(&format!(
                "[burl container-exec timed out after {}s]",
                timeout_dur.as_secs()
            ));
        }

        // Always delete ephemeral Pod cleanly
        let _ = pods.delete(&pod_name, &DeleteParams::default()).await;

        Ok(ContainerExecResult {
            image: spec.image,
            exit_code,
            output,
            timed_out,
            duration_ms: started.elapsed().as_millis() as u64,
        })
    }
}

fn spawn_pod_monitor(pods: Api<Pod>, pod_name: String) -> RunningProcess {
    let (output_tx, output_rx) = mpsc::channel::<OutputChunk>(1024);
    let (exit_tx, exit_rx) = oneshot::channel::<Result<Option<i32>>>();
    tokio::spawn(async move {
        let result = monitor_pod_lifecycle(pods, pod_name, output_tx).await;
        let _ = exit_tx.send(result);
    });
    RunningProcess { output_rx, exit_rx }
}

async fn monitor_pod_lifecycle(
    pods: Api<Pod>,
    pod_name: String,
    output_tx: mpsc::Sender<OutputChunk>,
) -> Result<Option<i32>> {
    // 1. Wait until the `agent` container is running or terminated
    loop {
        let pod = pods
            .get(&pod_name)
            .await
            .map_err(|e| BurlError::Runner(format!("failed to inspect pod '{pod_name}': {e}")))?;

        match classify_pod_state(&pod) {
            RecoveredJobState::Failed {
                message: Some(msg), ..
            } if msg.starts_with("init container ") => {
                return Err(BurlError::Runner(msg));
            }
            RecoveredJobState::Succeeded { .. } | RecoveredJobState::Failed { .. } => break,
            RecoveredJobState::Running => {
                let phase = pod
                    .status
                    .as_ref()
                    .and_then(|s| s.phase.as_deref())
                    .unwrap_or("Pending");
                if phase == "Running" {
                    break;
                }
            }
        }

        tokio::time::sleep(Duration::from_millis(500)).await;
    }

    // 2. Stream container logs line-by-line until EOF
    let log_params = LogParams {
        container: Some("agent".to_string()),
        follow: true,
        ..Default::default()
    };
    match pods.log_stream(&pod_name, &log_params).await {
        Ok(stream) => {
            let mut lines = stream.lines();
            while let Some(item) = lines.next().await {
                match item {
                    Ok(line) => {
                        if output_tx
                            .send(OutputChunk {
                                stream: OutputStream::Stdout,
                                line,
                            })
                            .await
                            .is_err()
                        {
                            break;
                        }
                    }
                    Err(e) => {
                        warn!(pod = %pod_name, error = %e, "pod log stream error");
                        break;
                    }
                }
            }
        }
        Err(e) => {
            warn!(pod = %pod_name, error = %e, "could not attach pod log stream");
        }
    }

    // 3. Poll until terminal phase and return container exit code
    for _ in 0..120 {
        let pod = match pods.get(&pod_name).await {
            Ok(p) => p,
            Err(kube::Error::Api(err)) if err.code == 404 => return Ok(None),
            Err(e) => {
                return Err(BurlError::Runner(format!(
                    "failed to poll terminal status for pod '{pod_name}': {e}"
                )));
            }
        };

        match classify_pod_state(&pod) {
            RecoveredJobState::Succeeded { exit_code }
            | RecoveredJobState::Failed { exit_code, .. } => return Ok(exit_code),
            RecoveredJobState::Running => {}
        }

        tokio::time::sleep(Duration::from_millis(500)).await;
    }

    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use k8s_openapi::api::core::v1::{
        ContainerState, ContainerStateTerminated, ContainerStatus, PodStatus,
    };
    use k8s_openapi::apimachinery::pkg::apis::meta::v1::{StatusCause, StatusDetails};
    use std::collections::HashMap;

    #[test]
    fn builds_pod_spec_with_secret_pvc_and_git_init_container() {
        let job_id = Uuid::new_v4();
        let cfg = K8sRunnerConfig {
            namespace: "burl-jobs".to_string(),
            image: "ghcr.io/burl-dev/burl-agent:v1".to_string(),
            service_account: Some("burl-agent-sa".to_string()),
            secret_name: Some("burl-llm-secrets".to_string()),
            pvc_name: Some("burl-workspaces".to_string()),
            cpu_request: "500m".to_string(),
            cpu_limit: "4".to_string(),
            memory_request: "1Gi".to_string(),
            memory_limit: "8Gi".to_string(),
            ..Default::default()
        };
        let handle = WorkspaceHandle {
            job_id,
            path: PathBuf::from("/workspace"),
            repo_root: Some(PathBuf::from("https://github.com/example/repo.git")),
            base_branch: Some("release/v2".to_string()),
            branch: Some("burl/testbranch".to_string()),
            is_worktree: false,
            note: None,
        };
        let mut env = HashMap::new();
        env.insert("BURL_JOB_ID".to_string(), job_id.to_string());
        env.insert("BURL_TOKEN".to_string(), "should-be-stripped".to_string());
        let launch = LaunchSpec {
            program: "claude".to_string(),
            args: vec!["-p".to_string(), "Fix tests".to_string()],
            env,
            cwd: PathBuf::from("/workspace"),
        };

        let pod = build_pod_spec(&cfg, &handle, &launch).unwrap();
        assert_eq!(pod.metadata.namespace.as_deref(), Some("burl-jobs"));
        assert_eq!(
            pod.metadata.name.as_deref(),
            Some(pod_name_for_job(job_id).as_str())
        );

        let labels = pod.metadata.labels.as_ref().unwrap();
        assert_eq!(
            labels.get(MANAGED_BY_LABEL).map(String::as_str),
            Some("burl")
        );
        assert_eq!(
            labels.get(JOB_ID_LABEL).map(String::as_str),
            Some(job_id.to_string().as_str())
        );

        let spec = pod.spec.as_ref().unwrap();
        assert_eq!(spec.service_account_name.as_deref(), Some("burl-agent-sa"));
        assert_eq!(spec.automount_service_account_token, Some(false));
        assert_eq!(spec.restart_policy.as_deref(), Some("Never"));

        // Verify git-clone init container was created for remote URL with base_branch
        let inits = spec.init_containers.as_ref().unwrap();
        assert_eq!(inits.len(), 1);
        assert_eq!(inits[0].name, "git-clone");
        assert!(inits[0].env_from.is_none());
        assert!(inits[0].resources.is_some());
        assert_eq!(
            inits[0]
                .security_context
                .as_ref()
                .unwrap()
                .read_only_root_filesystem,
            Some(true)
        );
        let init_cmd = inits[0].command.as_ref().unwrap().join(" ");
        assert!(init_cmd.contains("--branch \"$BURL_GIT_BASE_BRANCH\""));
        let init_envs = inits[0].env.as_ref().unwrap();
        assert!(init_envs
            .iter()
            .any(|e| e.name == "BURL_GIT_BASE_BRANCH" && e.value.as_deref() == Some("release/v2")));

        // Verify PVC volume + subPath
        let vols = spec.volumes.as_ref().unwrap();
        assert_eq!(
            vols[0].persistent_volume_claim.as_ref().unwrap().claim_name,
            "burl-workspaces"
        );
        let vm = &spec.containers[0].volume_mounts.as_ref().unwrap()[0];
        assert_eq!(
            vm.sub_path.as_deref(),
            Some(workspace_subpath_for_job(job_id).as_str())
        );

        // Verify agent container spec, stripped control-plane secrets & securityContext
        let c = &spec.containers[0];
        assert_eq!(c.name, "agent");
        assert_eq!(c.image.as_deref(), Some("ghcr.io/burl-dev/burl-agent:v1"));
        assert!(c
            .env
            .as_ref()
            .unwrap()
            .iter()
            .all(|ev| ev.name != "BURL_TOKEN"));
        assert_eq!(
            c.security_context
                .as_ref()
                .unwrap()
                .allow_privilege_escalation,
            Some(false)
        );
        assert_eq!(
            c.env_from.as_ref().unwrap()[0]
                .secret_ref
                .as_ref()
                .unwrap()
                .name,
            "burl-llm-secrets"
        );
        let lims = c.resources.as_ref().unwrap().limits.as_ref().unwrap();
        assert_eq!(lims.get("cpu").unwrap().0, "4");
        assert_eq!(lims.get("memory").unwrap().0, "8Gi");
    }

    #[test]
    fn builds_pod_spec_with_emptydir_and_disabled_sa_token_by_default() {
        let job_id = Uuid::new_v4();
        let cfg = K8sRunnerConfig::default();
        let handle = WorkspaceHandle {
            job_id,
            path: PathBuf::from("/workspace"),
            repo_root: Some(PathBuf::from("/local/repo")),
            base_branch: None,
            branch: None,
            is_worktree: false,
            note: None,
        };
        let launch = LaunchSpec {
            program: "/bin/sh".to_string(),
            args: vec!["-lc".to_string(), "echo ok".to_string()],
            env: HashMap::new(),
            cwd: PathBuf::from("/workspace"),
        };

        let pod = build_pod_spec(&cfg, &handle, &launch).unwrap();
        let spec = pod.spec.as_ref().unwrap();
        assert!(spec.init_containers.is_none());
        assert_eq!(spec.automount_service_account_token, Some(false));
        assert!(spec.volumes.as_ref().unwrap()[0].empty_dir.is_some());
    }

    #[test]
    fn builds_interactive_and_non_tty_exec_params() {
        let ap = exec_attach_params("agent");
        assert!(ap.stdin);
        assert!(ap.stdout);
        assert!(!ap.stderr);
        assert!(ap.tty);
        assert_eq!(ap.container.as_deref(), Some("agent"));

        let non_tty = non_tty_exec_params("agent", true);
        assert!(non_tty.stdin);
        assert!(non_tty.stdout);
        assert!(non_tty.stderr);
        assert!(!non_tty.tty);
        assert_eq!(non_tty.container.as_deref(), Some("agent"));

        let cmd = exec_shell_command();
        assert_eq!(cmd[0], "/bin/sh");
        assert_eq!(cmd[1], "-c");
        assert!(cmd[2].contains("/workspace"));
        assert!(cmd[2].contains("exec bash -i"));
    }

    #[test]
    fn classifies_pod_states_for_reconciliation() {
        let running = Pod {
            status: Some(PodStatus {
                phase: Some("Running".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(classify_pod_state(&running), RecoveredJobState::Running);

        let succeeded = Pod {
            status: Some(PodStatus {
                phase: Some("Succeeded".to_string()),
                container_statuses: Some(vec![ContainerStatus {
                    name: "agent".to_string(),
                    state: Some(ContainerState {
                        terminated: Some(ContainerStateTerminated {
                            exit_code: 0,
                            ..Default::default()
                        }),
                        ..Default::default()
                    }),
                    ..Default::default()
                }]),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(
            classify_pod_state(&succeeded),
            RecoveredJobState::Succeeded {
                exit_code: Some(0)
            }
        );

        let failed = Pod {
            status: Some(PodStatus {
                phase: Some("Failed".to_string()),
                container_statuses: Some(vec![ContainerStatus {
                    name: "agent".to_string(),
                    state: Some(ContainerState {
                        terminated: Some(ContainerStateTerminated {
                            exit_code: 137,
                            reason: Some("OOMKilled".to_string()),
                            ..Default::default()
                        }),
                        ..Default::default()
                    }),
                    ..Default::default()
                }]),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(
            classify_pod_state(&failed),
            RecoveredJobState::Failed {
                exit_code: Some(137),
                message: Some("OOMKilled".to_string())
            }
        );
    }

    #[test]
    fn parses_exec_status_exit_codes() {
        assert_eq!(parse_exec_status_exit_code(None), 0);
        let ok = Status {
            status: Some("Success".to_string()),
            ..Default::default()
        };
        assert_eq!(parse_exec_status_exit_code(Some(&ok)), 0);

        let err = Status {
            status: Some("Failure".to_string()),
            details: Some(StatusDetails {
                causes: Some(vec![StatusCause {
                    reason: Some("ExitCode".to_string()),
                    message: Some("128".to_string()),
                    ..Default::default()
                }]),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(parse_exec_status_exit_code(Some(&err)), 128);
    }

    #[test]
    fn builds_pod_spec_with_pipeline_step_image_resources_and_artifacts_mount() {
        let config = K8sRunnerConfig {
            pvc_name: Some("burl-shared-rwx".to_string()),
            ..Default::default()
        };
        let job_id = Uuid::new_v4();
        let handle = WorkspaceHandle {
            job_id,
            path: PathBuf::from("/workspace"),
            repo_root: None,
            base_branch: None,
            branch: None,
            is_worktree: false,
            note: None,
        };
        let mut env = std::collections::HashMap::new();
        env.insert("BURL_K8S_STEP_IMAGE".to_string(), "python:3.12-slim".to_string());
        env.insert("BURL_K8S_STEP_CPU_REQUEST".to_string(), "500m".to_string());
        env.insert("BURL_K8S_STEP_CPU_LIMIT".to_string(), "4".to_string());
        env.insert("BURL_K8S_STEP_MEMORY_REQUEST".to_string(), "1Gi".to_string());
        env.insert("BURL_K8S_STEP_MEMORY_LIMIT".to_string(), "8Gi".to_string());
        env.insert("BURL_PIPELINE_RUN_ID".to_string(), "run-1234".to_string());
        let launch = LaunchSpec {
            program: "/bin/sh".to_string(),
            args: vec!["-c".to_string(), "echo hi".to_string()],
            env,
            cwd: PathBuf::from("/workspace"),
        };
        let pod = build_pod_spec(&config, &handle, &launch).unwrap();
        let container = &pod.spec.unwrap().containers[0];
        assert_eq!(container.image.as_deref(), Some("python:3.12-slim"));
        let res = container.resources.as_ref().unwrap();
        assert_eq!(res.requests.as_ref().unwrap().get("cpu").unwrap().0, "500m");
        assert_eq!(res.limits.as_ref().unwrap().get("memory").unwrap().0, "8Gi");
        let env_names: Vec<&str> = container.env.as_ref().unwrap().iter().map(|e| e.name.as_str()).collect();
        assert!(!env_names.contains(&"BURL_K8S_STEP_IMAGE"));
        assert!(env_names.contains(&"BURL_PIPELINE_RUN_ID"));
        let mounts = container.volume_mounts.as_ref().unwrap();
        assert!(mounts.iter().any(|m| m.mount_path == "/burl-artifacts" && m.sub_path.as_deref() == Some("artifacts/run-1234")));
    }

    #[test]
    fn builds_pod_spec_with_shared_and_dedicated_provider_auth_pvc() {
        let uid = Uuid::new_v4();
        let job_id = Uuid::new_v4();
        let handle = WorkspaceHandle {
            job_id,
            path: PathBuf::from("/workspace"),
            repo_root: None,
            base_branch: None,
            branch: None,
            is_worktree: false,
            note: None,
        };
        let mut env = std::collections::HashMap::new();
        env.insert("BURL_AUTH_SUBPATH".to_string(), format!("users/{uid}"));
        let launch = LaunchSpec {
            program: "claude".to_string(),
            args: vec!["-p".to_string(), "hello".to_string()],
            env,
            cwd: PathBuf::from("/workspace"),
        };

        // 1. Reusing shared workspaces PVC
        let shared_cfg = K8sRunnerConfig {
            pvc_name: Some("burl-shared-rwx".to_string()),
            ..Default::default()
        };
        let pod = build_pod_spec(&shared_cfg, &handle, &launch).unwrap();
        let c = &pod.spec.as_ref().unwrap().containers[0];
        assert!(c
            .env
            .as_ref()
            .unwrap()
            .iter()
            .all(|e| e.name != "BURL_AUTH_SUBPATH"));
        let mounts = c.volume_mounts.as_ref().unwrap();
        assert!(mounts.iter().any(|m| {
            m.name == "workspace"
                && m.mount_path == "/burl-auth"
                && m.sub_path.as_deref() == Some(&format!("homes/users/{uid}"))
        }));

        // 2. Dedicated auth PVC
        let dedicated_cfg = K8sRunnerConfig {
            pvc_name: Some("burl-workspaces".to_string()),
            auth_pvc_name: Some("burl-auth-rwx".to_string()),
            ..Default::default()
        };
        let pod2 = build_pod_spec(&dedicated_cfg, &handle, &launch).unwrap();
        let spec2 = pod2.spec.as_ref().unwrap();
        assert!(spec2.volumes.as_ref().unwrap().iter().any(|v| {
            v.name == "burl-auth"
                && v.persistent_volume_claim
                    .as_ref()
                    .map(|p| p.claim_name.as_str())
                    == Some("burl-auth-rwx")
        }));

        // 2b. Personal virtual home + shared provider auth fallback sets HOME=/home/burl
        let mut mixed_launch = launch.clone();
        mixed_launch
            .env
            .insert("BURL_USER_HOME_SUBPATH".to_string(), format!("users/{uid}"));
        mixed_launch
            .env
            .insert("BURL_AUTH_SUBPATH".to_string(), "shared".to_string());
        let pod_mixed = build_pod_spec(&shared_cfg, &handle, &mixed_launch).unwrap();
        let cm = &pod_mixed.spec.as_ref().unwrap().containers[0];
        assert!(cm
            .env
            .as_ref()
            .unwrap()
            .iter()
            .any(|e| e.name == "HOME" && e.value.as_deref() == Some("/home/burl")));
        let m_mounts = cm.volume_mounts.as_ref().unwrap();
        assert!(m_mounts.iter().any(|m| {
            m.mount_path == "/home/burl" && m.sub_path.as_deref() == Some(&format!("homes/users/{uid}"))
        }));
        assert!(m_mounts.iter().any(|m| {
            m.mount_path == "/burl-auth" && m.sub_path.as_deref() == Some("homes/shared")
        }));

        // 3. Auth login pod builder requires PVC and mounts provider-auth/shared
        let login_spec = AuthTerminalSpec {
            session_id: Uuid::new_v4(),
            program: "claude".to_string(),
            args: vec!["auth".to_string(), "login".to_string()],
            env: HashMap::from([("HOME".to_string(), "/burl-auth".to_string())]),
            auth_subpath: "shared".to_string(),
            image_override: None,
            cols: 100,
            rows: 30,
        };
        assert!(build_auth_login_pod_spec(&K8sRunnerConfig::default(), &login_spec).is_err());
        let login_pod = build_auth_login_pod_spec(&shared_cfg, &login_spec).unwrap();
        let lc = &login_pod.spec.unwrap().containers[0];
        assert_eq!(lc.name, "auth");
        assert!(lc.volume_mounts.as_ref().unwrap().iter().any(|m| {
            m.mount_path == "/burl-auth" && m.sub_path.as_deref() == Some("homes/shared")
        }));
    }

    #[test]
    fn builds_hardened_ephemeral_container_exec_pod_sharing_job_pvc_subpath() {
        let job_id = Uuid::new_v4();
        let exec_id = Uuid::new_v4();
        let spec = ContainerExecSpec {
            job_id,
            exec_id,
            image: "rust:1-bookworm".to_string(),
            command: "cargo test".to_string(),
            workdir: Some("crates/demo".to_string()),
            workspace_path: PathBuf::from("/workspace"),
            env: HashMap::from([
                ("RUST_BACKTRACE".to_string(), "1".to_string()),
                ("BURL_JOB_EXEC_TOKEN".to_string(), "secret-should-strip".to_string()),
                ("BURL_TOKEN".to_string(), "admin-should-strip".to_string()),
            ]),
            timeout_secs: 300,
            cpu_limit: Some("4".to_string()),
            memory_limit: Some("4Gi".to_string()),
        };

        // Requires PVC
        assert!(build_ephemeral_container_pod_spec(&K8sRunnerConfig::default(), &spec).is_err());

        let cfg = K8sRunnerConfig {
            namespace: "burl".to_string(),
            pvc_name: Some("burl-workspaces-pvc".to_string()),
            service_account: Some("burl-agent".to_string()),
            ..Default::default()
        };
        let pod = build_ephemeral_container_pod_spec(&cfg, &spec).unwrap();
        let labels = pod.metadata.labels.as_ref().unwrap();
        // Uses parent-job-id (NOT job-id) so reconcile() ignores ephemeral exec pods
        assert!(labels.get(JOB_ID_LABEL).is_none());
        assert_eq!(
            labels.get(PARENT_JOB_ID_LABEL).map(String::as_str),
            Some(job_id.to_string().as_str())
        );
        assert_eq!(
            labels.get("app.kubernetes.io/component").map(String::as_str),
            Some("agent-job")
        );

        let pod_spec = pod.spec.as_ref().unwrap();
        assert_eq!(pod_spec.automount_service_account_token, Some(false));
        let c = &pod_spec.containers[0];
        assert_eq!(c.image.as_deref(), Some("rust:1-bookworm"));
        assert_eq!(c.working_dir.as_deref(), Some("/workspace/crates/demo"));
        assert!(c.env_from.is_none());
        let env_names: Vec<&str> = c
            .env
            .as_ref()
            .unwrap()
            .iter()
            .map(|e| e.name.as_str())
            .collect();
        assert!(env_names.contains(&"CARGO_HOME"));
        assert!(env_names.contains(&"RUST_BACKTRACE"));
        assert!(!env_names.contains(&"BURL_JOB_EXEC_TOKEN"));
        assert!(!env_names.contains(&"BURL_TOKEN"));

        let mounts = c.volume_mounts.as_ref().unwrap();
        assert!(mounts.iter().any(|m| {
            m.mount_path == "/workspace"
                && m.sub_path.as_deref() == Some(&workspace_subpath_for_job(job_id))
        }));
    }
}
