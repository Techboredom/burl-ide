use crate::redact::SecretRedactor;
use burl_core::{sha256_hex, ArtifactStorageKind, BurlError, PipelineArtifact, Result};
use chrono::Utc;
use ring::hmac;
use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use tracing::warn;
use uuid::Uuid;

const MAX_ARTIFACT_BYTES: u64 = 32 * 1024 * 1024; // 32 MiB per artifact file

#[derive(Debug, Clone)]
pub struct S3ArtifactConfig {
    pub endpoint: Option<String>,
    pub region: String,
    pub bucket: String,
    pub prefix: String,
    pub access_key: String,
    pub secret_key: String,
}

#[derive(Clone)]
pub struct ArtifactStore {
    base_dir: PathBuf,
    storage_kind: ArtifactStorageKind,
    s3: Option<S3ArtifactConfig>,
    http: reqwest::Client,
}

impl ArtifactStore {
    pub fn new(
        base_dir: PathBuf,
        is_pvc_backed: bool,
        s3: Option<S3ArtifactConfig>,
    ) -> Result<Self> {
        std::fs::create_dir_all(&base_dir)?;
        let storage_kind = if s3.is_some() {
            ArtifactStorageKind::S3
        } else if is_pvc_backed {
            ArtifactStorageKind::Pvc
        } else {
            ArtifactStorageKind::Local
        };
        let http = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(60))
            .build()
            .map_err(|e| BurlError::Store(format!("failed to build artifact HTTP client: {e}")))?;
        Ok(Self {
            base_dir,
            storage_kind,
            s3,
            http,
        })
    }

    pub fn storage_kind(&self) -> ArtifactStorageKind {
        self.storage_kind
    }

    #[allow(dead_code)]
    pub fn base_dir(&self) -> &Path {
        &self.base_dir
    }

    pub fn run_dir(&self, run_id: Uuid) -> PathBuf {
        self.base_dir.join(run_id.to_string())
    }

    pub fn step_output_dir(&self, run_id: Uuid, step_key: &str) -> PathBuf {
        self.run_dir(run_id)
            .join("steps")
            .join(step_key)
            .join("artifacts")
    }

    pub fn step_output_json_path(&self, run_id: Uuid, step_key: &str) -> PathBuf {
        self.run_dir(run_id)
            .join("steps")
            .join(step_key)
            .join("outputs.json")
    }

    pub fn upstream_artifacts_dir(&self, run_id: Uuid) -> PathBuf {
        self.run_dir(run_id).join("inputs")
    }

    pub fn upstream_outputs_path(&self, run_id: Uuid) -> PathBuf {
        self.run_dir(run_id).join("upstream_outputs.json")
    }

    /// Prepares directories for a step run and stages upstream outputs & artifacts so the step
    /// can read `$BURL_UPSTREAM_OUTPUTS_FILE` and `$BURL_UPSTREAM_ARTIFACTS_DIR/<step>/<name>`.
    pub async fn prepare_step_dirs(
        &self,
        run_id: Uuid,
        step_key: &str,
        upstream_outputs: &HashMap<String, serde_json::Value>,
        upstream_artifacts: &[PipelineArtifact],
        input_filter: &[String],
    ) -> Result<()> {
        let out_dir = self.step_output_dir(run_id, step_key);
        let inputs_dir = self.upstream_artifacts_dir(run_id);
        std::fs::create_dir_all(&out_dir)?;
        std::fs::create_dir_all(&inputs_dir)?;

        let outputs_path = self.upstream_outputs_path(run_id);
        let encoded =
            serde_json::to_vec_pretty(upstream_outputs).unwrap_or_else(|_| b"{}".to_vec());
        std::fs::write(&outputs_path, encoded)?;

        let filter_set: HashSet<&str> = input_filter.iter().map(|s| s.as_str()).collect();
        for art in upstream_artifacts {
            let include = filter_set.is_empty()
                || filter_set.contains(art.step_key.as_str())
                || filter_set.contains(format!("{}:{}", art.step_key, art.name).as_str());
            if !include {
                continue;
            }
            let safe_name = match sanitize_artifact_rel_path(&art.name) {
                Ok(p) => p,
                Err(_) => continue,
            };
            let dest = inputs_dir.join(&art.step_key).join(safe_name);
            if dest.exists() {
                continue;
            }
            if let Some(parent) = dest.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            match self.read_artifact_bytes(art).await {
                Ok(bytes) => {
                    let _ = std::fs::write(&dest, bytes);
                }
                Err(e) => {
                    warn!(artifact_id = %art.id, error = %e, "failed staging upstream artifact");
                }
            }
        }
        Ok(())
    }

    pub async fn store_bytes(
        &self,
        run_id: Uuid,
        step_key: &str,
        job_id: Option<Uuid>,
        name: &str,
        bytes: &[u8],
    ) -> Result<PipelineArtifact> {
        let rel = sanitize_artifact_rel_path(name)?;
        if bytes.len() as u64 > MAX_ARTIFACT_BYTES {
            return Err(BurlError::InvalidRequest(format!(
                "artifact '{}' exceeds maximum size of {} bytes",
                name, MAX_ARTIFACT_BYTES
            )));
        }

        let normalized_name = rel.to_string_lossy().replace('\\', "/");
        let digest = sha256_hex(bytes);
        let content_type = mime_guess::from_path(&rel)
            .first_or_octet_stream()
            .essence_str()
            .to_string();

        let local_path = self.step_output_dir(run_id, step_key).join(&rel);
        if let Some(parent) = local_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&local_path, bytes)?;

        let storage_uri = if let Some(s3) = &self.s3 {
            let key = s3_object_key(s3, run_id, step_key, &normalized_name);
            self.s3_put_object(s3, &key, bytes, &content_type).await?;
            format!("s3://{}/{key}", s3.bucket)
        } else {
            local_path.display().to_string()
        };

        Ok(PipelineArtifact {
            id: Uuid::new_v4(),
            run_id,
            step_key: step_key.to_string(),
            job_id,
            name: normalized_name,
            content_type,
            size_bytes: bytes.len() as u64,
            sha256: digest,
            storage_kind: self.storage_kind,
            storage_uri,
            metadata: serde_json::json!({}),
            created_at: Utc::now(),
        })
    }

    /// Harvests the structured JSON output file (`$BURL_STEP_OUTPUT_FILE`) and all generated files
    /// in `$BURL_ARTIFACT_DIR` plus any explicitly declared `output_artifacts` relative to `workspace_path`.
    pub async fn harvest_step_outputs(
        &self,
        run_id: Uuid,
        step_key: &str,
        job_id: Option<Uuid>,
        workspace_path: Option<&Path>,
        declared_output_artifacts: &[String],
        redactor: &Arc<SecretRedactor>,
    ) -> Result<(serde_json::Value, Vec<PipelineArtifact>)> {
        // 1. Parse and redact structured JSON outputs
        let outputs_path = self.step_output_json_path(run_id, step_key);
        let outputs = if outputs_path.is_file() {
            match std::fs::read_to_string(&outputs_path) {
                Ok(raw) => {
                    let scrubbed = redactor.redact_str(&raw);
                    serde_json::from_str::<serde_json::Value>(scrubbed.trim())
                        .unwrap_or_else(|_| serde_json::json!({ "raw": scrubbed.trim() }))
                }
                Err(_) => serde_json::json!({}),
            }
        } else {
            serde_json::json!({})
        };

        let mut collected = Vec::new();
        let mut seen_names = HashSet::new();

        // 2. Collect files dropped into $BURL_ARTIFACT_DIR
        let out_dir = self.step_output_dir(run_id, step_key);
        if out_dir.is_dir() {
            let mut files = Vec::new();
            collect_files_recursive(&out_dir, &out_dir, 0, &mut files);
            for (rel_name, full_path) in files {
                if !seen_names.insert(rel_name.clone()) {
                    continue;
                }
                if let Ok(meta) = std::fs::metadata(&full_path) {
                    if meta.len() > MAX_ARTIFACT_BYTES {
                        continue;
                    }
                }
                if let Ok(bytes) = std::fs::read(&full_path) {
                    let final_bytes = maybe_redact_text_bytes(&rel_name, bytes, redactor);
                    if let Ok(art) = self
                        .store_bytes(run_id, step_key, job_id, &rel_name, &final_bytes)
                        .await
                    {
                        collected.push(art);
                    }
                }
            }
        }

        // 3. Collect explicitly declared workspace output_artifacts (jailed inside workspace_path)
        if let Some(ws) = workspace_path {
            if let Ok(ws_canon) = std::fs::canonicalize(ws) {
                for decl in declared_output_artifacts {
                    let Ok(rel) = sanitize_artifact_rel_path(decl) else {
                        continue;
                    };
                    let candidate = ws_canon.join(&rel);
                    let Ok(cand_canon) = std::fs::canonicalize(&candidate) else {
                        continue;
                    };
                    if !cand_canon.starts_with(&ws_canon) || !cand_canon.is_file() {
                        continue;
                    }
                    let rel_name = rel.to_string_lossy().replace('\\', "/");
                    if !seen_names.insert(rel_name.clone()) {
                        continue;
                    }
                    if let Ok(bytes) = std::fs::read(&cand_canon) {
                        let final_bytes = maybe_redact_text_bytes(&rel_name, bytes, redactor);
                        if let Ok(art) = self
                            .store_bytes(run_id, step_key, job_id, &rel_name, &final_bytes)
                            .await
                        {
                            collected.push(art);
                        }
                    }
                }
            }
        }

        Ok((outputs, collected))
    }

    pub async fn read_artifact_bytes(&self, artifact: &PipelineArtifact) -> Result<Vec<u8>> {
        if artifact.storage_kind == ArtifactStorageKind::S3 {
            if let Some(s3) = &self.s3 {
                let prefix = format!("s3://{}/", s3.bucket);
                if let Some(key) = artifact.storage_uri.strip_prefix(&prefix) {
                    return self.s3_get_object(s3, key).await;
                }
            }
        }

        // Fallback to local/PVC file strictly jailed under base_dir
        let rel = sanitize_artifact_rel_path(&artifact.name)?;
        let expected = self
            .step_output_dir(artifact.run_id, &artifact.step_key)
            .join(rel);
        let base_canon = std::fs::canonicalize(&self.base_dir)?;
        let file_canon = std::fs::canonicalize(&expected).map_err(|_| {
            BurlError::InvalidRequest(format!(
                "artifact file '{}' not found on disk",
                artifact.name
            ))
        })?;
        if !file_canon.starts_with(&base_canon) {
            return Err(BurlError::Forbidden(
                "artifact path escapes configured artifact storage root".to_string(),
            ));
        }
        Ok(std::fs::read(&file_canon)?)
    }

    async fn s3_put_object(
        &self,
        s3: &S3ArtifactConfig,
        key: &str,
        body: &[u8],
        content_type: &str,
    ) -> Result<()> {
        let (url, host, canonical_uri) = s3_url_parts(s3, key);
        let now = Utc::now();
        let payload_hash = sha256_hex(body);
        let auth = sign_aws_sigv4(
            "PUT",
            &host,
            &canonical_uri,
            &payload_hash,
            &s3.region,
            &s3.access_key,
            &s3.secret_key,
            now,
        );
        let resp = self
            .http
            .put(&url)
            .header("Host", &host)
            .header("Content-Type", content_type)
            .header("x-amz-content-sha256", &payload_hash)
            .header("x-amz-date", auth.amz_date)
            .header("Authorization", auth.authorization)
            .body(body.to_vec())
            .send()
            .await
            .map_err(|e| BurlError::Store(format!("S3 PUT artifact failed: {e}")))?;

        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(BurlError::Store(format!(
                "S3 PUT artifact returned {status}: {}",
                text.chars().take(240).collect::<String>()
            )));
        }
        Ok(())
    }

    async fn s3_get_object(&self, s3: &S3ArtifactConfig, key: &str) -> Result<Vec<u8>> {
        let (url, host, canonical_uri) = s3_url_parts(s3, key);
        let now = Utc::now();
        let payload_hash = sha256_hex(b"");
        let auth = sign_aws_sigv4(
            "GET",
            &host,
            &canonical_uri,
            &payload_hash,
            &s3.region,
            &s3.access_key,
            &s3.secret_key,
            now,
        );
        let resp = self
            .http
            .get(&url)
            .header("Host", &host)
            .header("x-amz-content-sha256", &payload_hash)
            .header("x-amz-date", auth.amz_date)
            .header("Authorization", auth.authorization)
            .send()
            .await
            .map_err(|e| BurlError::Store(format!("S3 GET artifact failed: {e}")))?;

        if !resp.status().is_success() {
            return Err(BurlError::Store(format!(
                "S3 GET artifact returned {}",
                resp.status()
            )));
        }
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| BurlError::Store(format!("S3 read body failed: {e}")))?;
        Ok(bytes.to_vec())
    }
}

fn sanitize_artifact_rel_path(name: &str) -> Result<PathBuf> {
    let trimmed = name.trim().trim_start_matches("./");
    if trimmed.is_empty() {
        return Err(BurlError::InvalidRequest(
            "artifact name cannot be empty".to_string(),
        ));
    }
    let path = Path::new(trimmed);
    let mut clean = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Normal(seg) => clean.push(seg),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(BurlError::InvalidRequest(format!(
                    "invalid artifact path '{name}'"
                )));
            }
        }
    }
    if clean.as_os_str().is_empty() {
        return Err(BurlError::InvalidRequest(format!(
            "invalid artifact path '{name}'"
        )));
    }
    Ok(clean)
}

fn collect_files_recursive(
    root: &Path,
    dir: &Path,
    depth: usize,
    out: &mut Vec<(String, PathBuf)>,
) {
    if depth > 4 || out.len() >= 100 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if let Ok(meta) = std::fs::symlink_metadata(&path) {
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_dir() {
                collect_files_recursive(root, &path, depth + 1, out);
            } else if meta.is_file() {
                if let Ok(rel) = path.strip_prefix(root) {
                    let rel_str = rel.to_string_lossy().replace('\\', "/");
                    out.push((rel_str, path));
                }
            }
        }
    }
}

fn maybe_redact_text_bytes(name: &str, bytes: Vec<u8>, redactor: &Arc<SecretRedactor>) -> Vec<u8> {
    let lower = name.to_ascii_lowercase();
    let looks_text = lower.ends_with(".json")
        || lower.ends_with(".jsonl")
        || lower.ends_with(".txt")
        || lower.ends_with(".md")
        || lower.ends_with(".csv")
        || lower.ends_with(".yaml")
        || lower.ends_with(".yml")
        || lower.ends_with(".log");
    if looks_text {
        if let Ok(s) = String::from_utf8(bytes.clone()) {
            return redactor.redact_str(&s).into_bytes();
        }
    }
    bytes
}

fn s3_object_key(s3: &S3ArtifactConfig, run_id: Uuid, step_key: &str, name: &str) -> String {
    let prefix = s3.prefix.trim_matches('/');
    if prefix.is_empty() {
        format!("{run_id}/{step_key}/{name}")
    } else {
        format!("{prefix}/{run_id}/{step_key}/{name}")
    }
}

fn s3_url_parts(s3: &S3ArtifactConfig, key: &str) -> (String, String, String) {
    let encoded_key = key
        .split('/')
        .map(percent_encode_s3_segment)
        .collect::<Vec<_>>()
        .join("/");
    if let Some(ep) = s3
        .endpoint
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let base = ep.trim_end_matches('/');
        let canonical_uri = format!("/{}/{}", s3.bucket, encoded_key);
        let host = base
            .strip_prefix("https://")
            .or_else(|| base.strip_prefix("http://"))
            .unwrap_or(base)
            .split('/')
            .next()
            .unwrap_or(base)
            .to_string();
        (format!("{base}{canonical_uri}"), host, canonical_uri)
    } else {
        let host = format!("{}.s3.{}.amazonaws.com", s3.bucket, s3.region);
        let canonical_uri = format!("/{encoded_key}");
        (
            format!("https://{host}{canonical_uri}"),
            host,
            canonical_uri,
        )
    }
}

fn percent_encode_s3_segment(seg: &str) -> String {
    let mut out = String::with_capacity(seg.len());
    for b in seg.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

pub(crate) struct SigV4Headers {
    pub amz_date: String,
    pub authorization: String,
}

fn hmac_sha256_bytes(key: &[u8], msg: &[u8]) -> Vec<u8> {
    let k = hmac::Key::new(hmac::HMAC_SHA256, key);
    hmac::sign(&k, msg).as_ref().to_vec()
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{:02x}", b));
    }
    s
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn sign_aws_sigv4(
    method: &str,
    host: &str,
    canonical_uri: &str,
    payload_sha256: &str,
    region: &str,
    access_key: &str,
    secret_key: &str,
    now: chrono::DateTime<Utc>,
) -> SigV4Headers {
    let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
    let date_stamp = now.format("%Y%m%d").to_string();
    let signed_headers = "host;x-amz-content-sha256;x-amz-date";
    let canonical_headers =
        format!("host:{host}\nx-amz-content-sha256:{payload_sha256}\nx-amz-date:{amz_date}\n");
    let canonical_request = format!(
        "{method}\n{canonical_uri}\n\n{canonical_headers}\n{signed_headers}\n{payload_sha256}"
    );
    let credential_scope = format!("{date_stamp}/{region}/s3/aws4_request");
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{amz_date}\n{credential_scope}\n{}",
        sha256_hex(canonical_request.as_bytes())
    );

    let k_date = hmac_sha256_bytes(
        format!("AWS4{secret_key}").as_bytes(),
        date_stamp.as_bytes(),
    );
    let k_region = hmac_sha256_bytes(&k_date, region.as_bytes());
    let k_service = hmac_sha256_bytes(&k_region, b"s3");
    let k_signing = hmac_sha256_bytes(&k_service, b"aws4_request");
    let signature = hex_lower(&hmac_sha256_bytes(&k_signing, string_to_sign.as_bytes()));

    let authorization = format!(
        "AWS4-HMAC-SHA256 Credential={access_key}/{credential_scope}, SignedHeaders={signed_headers}, Signature={signature}"
    );
    SigV4Headers {
        amz_date,
        authorization,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[tokio::test]
    async fn artifact_store_persists_redacts_and_blocks_traversal() {
        let dir = std::env::temp_dir().join(format!("burl-art-test-{}", Uuid::new_v4()));
        let store = ArtifactStore::new(dir.clone(), false, None).unwrap();
        let redactor = Arc::new(SecretRedactor::new(vec!["sk-ant-secret1234567890".into()]));
        let run_id = Uuid::new_v4();

        // Reject traversal
        assert!(store
            .store_bytes(run_id, "step1", None, "../escape.txt", b"nope")
            .await
            .is_err());

        // Prepare dirs and simulate step outputs
        store
            .prepare_step_dirs(run_id, "step1", &HashMap::new(), &[], &[])
            .await
            .unwrap();
        std::fs::write(
            store.step_output_json_path(run_id, "step1"),
            r#"{"ok": true, "leaked": "sk-ant-secret1234567890"}"#,
        )
        .unwrap();
        std::fs::write(
            store.step_output_dir(run_id, "step1").join("report.md"),
            "Score: 0.95 token=sk-ant-secret1234567890",
        )
        .unwrap();

        let (outputs, artifacts) = store
            .harvest_step_outputs(run_id, "step1", None, None, &[], &redactor)
            .await
            .unwrap();
        assert_eq!(outputs["ok"], true);
        assert!(!outputs["leaked"]
            .as_str()
            .unwrap()
            .contains("sk-ant-secret1234567890"));
        assert_eq!(artifacts.len(), 1);
        assert_eq!(artifacts[0].name, "report.md");

        let read_back = store.read_artifact_bytes(&artifacts[0]).await.unwrap();
        let text = String::from_utf8(read_back).unwrap();
        assert!(!text.contains("sk-ant-secret1234567890"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn aws_sigv4_produces_deterministic_authorization_header() {
        let now = Utc.with_ymd_and_hms(2026, 12, 6, 12, 0, 0).unwrap();
        let headers = sign_aws_sigv4(
            "PUT",
            "my-bucket.s3.us-east-1.amazonaws.com",
            "/run-1/step/out.json",
            &sha256_hex(b"{}"),
            "us-east-1",
            "AKIAEXAMPLE",
            "secretkeyexample",
            now,
        );
        assert_eq!(headers.amz_date, "20261206T120000Z");
        assert!(headers
            .authorization
            .starts_with("AWS4-HMAC-SHA256 Credential=AKIAEXAMPLE/20261206/us-east-1/s3/aws4_request, SignedHeaders=host;x-amz-content-sha256;x-amz-date, Signature="));
        assert_eq!(
            headers
                .authorization
                .split("Signature=")
                .nth(1)
                .unwrap()
                .len(),
            64
        );
    }
}
