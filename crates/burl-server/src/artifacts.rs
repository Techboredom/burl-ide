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
const MAX_OUTPUTS_JSON_BYTES: u64 = 2 * 1024 * 1024; // 2 MiB for outputs.json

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
        burl_core::init_tls_provider();
        let http = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(60))
            .redirect(reqwest::redirect::Policy::none())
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

    pub fn run_dir(&self, run_id: Uuid) -> PathBuf {
        self.base_dir.join(run_id.to_string())
    }

    pub fn step_output_dir(&self, run_id: Uuid, step_key: &str) -> PathBuf {
        let safe_step = sanitize_step_key_lossy(step_key);
        self.run_dir(run_id)
            .join("steps")
            .join(safe_step)
            .join("artifacts")
    }

    pub fn step_output_json_path(&self, run_id: Uuid, step_key: &str) -> PathBuf {
        let safe_step = sanitize_step_key_lossy(step_key);
        self.run_dir(run_id)
            .join("steps")
            .join(safe_step)
            .join("outputs.json")
    }

    pub fn upstream_artifacts_dir(&self, run_id: Uuid, step_key: &str) -> PathBuf {
        let safe_step = sanitize_step_key_lossy(step_key);
        self.run_dir(run_id)
            .join("steps")
            .join(safe_step)
            .join("inputs")
    }

    pub fn upstream_outputs_path(&self, run_id: Uuid, step_key: &str) -> PathBuf {
        let safe_step = sanitize_step_key_lossy(step_key);
        self.run_dir(run_id)
            .join("steps")
            .join(safe_step)
            .join("upstream_outputs.json")
    }

    /// Prepares isolated per-step directories and stages upstream outputs & artifacts so the step
    /// can read `$BURL_UPSTREAM_OUTPUTS_FILE` and `$BURL_UPSTREAM_ARTIFACTS_DIR/<step>/<name>`
    /// without racing with parallel sibling steps.
    pub async fn prepare_step_dirs(
        &self,
        run_id: Uuid,
        step_key: &str,
        upstream_outputs: &HashMap<String, serde_json::Value>,
        upstream_artifacts: &[PipelineArtifact],
        input_filter: &[String],
    ) -> Result<()> {
        let safe_step = sanitize_step_key(step_key)?;
        let out_dir = self.step_output_dir(run_id, &safe_step);
        let inputs_dir = self.upstream_artifacts_dir(run_id, &safe_step);
        tokio::fs::create_dir_all(&out_dir).await?;
        tokio::fs::create_dir_all(&inputs_dir).await?;

        let outputs_path = self.upstream_outputs_path(run_id, &safe_step);
        let encoded =
            serde_json::to_vec_pretty(upstream_outputs).unwrap_or_else(|_| b"{}".to_vec());
        tokio::fs::write(&outputs_path, encoded).await?;

        let filter_set: HashSet<&str> = input_filter.iter().map(|s| s.as_str()).collect();
        for art in upstream_artifacts {
            let include = filter_set.is_empty()
                || filter_set.contains(art.step_key.as_str())
                || filter_set.contains(format!("{}:{}", art.step_key, art.name).as_str());
            if !include {
                continue;
            }
            let Ok(art_step) = sanitize_step_key(&art.step_key) else {
                continue;
            };
            let safe_name = match sanitize_artifact_rel_path(&art.name) {
                Ok(p) => p,
                Err(_) => continue,
            };
            let dest = inputs_dir.join(&art_step).join(safe_name);
            if tokio::fs::try_exists(&dest).await.unwrap_or(false) {
                continue;
            }
            if let Some(parent) = dest.parent() {
                let _ = tokio::fs::create_dir_all(parent).await;
            }
            match self.read_artifact_bytes(art).await {
                Ok(bytes) => {
                    let _ = tokio::fs::write(&dest, bytes).await;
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
        let safe_step = sanitize_step_key(step_key)?;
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

        let local_path = self.step_output_dir(run_id, &safe_step).join(&rel);
        if let Some(parent) = local_path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        tokio::fs::write(&local_path, bytes).await?;

        let storage_uri = if let Some(s3) = &self.s3 {
            let key = s3_object_key(s3, run_id, &safe_step, &normalized_name);
            self.s3_put_object(s3, &key, bytes, &content_type).await?;
            format!("s3://{}/{key}", s3.bucket)
        } else {
            local_path.display().to_string()
        };

        Ok(PipelineArtifact {
            id: Uuid::new_v4(),
            run_id,
            step_key: safe_step,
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
        let safe_step = sanitize_step_key(step_key)?;

        // 1. Parse and redact structured JSON outputs (reject symlinks & enforce size limit)
        let outputs_path = self.step_output_json_path(run_id, &safe_step);
        let outputs = match tokio::fs::symlink_metadata(&outputs_path).await {
            Ok(meta)
                if !meta.file_type().is_symlink()
                    && meta.is_file()
                    && meta.len() <= MAX_OUTPUTS_JSON_BYTES =>
            {
                match tokio::fs::read_to_string(&outputs_path).await {
                    Ok(raw) => {
                        let scrubbed = redactor.redact_str(&raw);
                        serde_json::from_str::<serde_json::Value>(scrubbed.trim())
                            .unwrap_or_else(|_| serde_json::json!({ "raw": scrubbed.trim() }))
                    }
                    Err(_) => serde_json::json!({}),
                }
            }
            _ => serde_json::json!({}),
        };

        let mut collected = Vec::new();
        let mut seen_names = HashSet::new();

        // 2. Collect files dropped into $BURL_ARTIFACT_DIR (symlinks rejected, size capped before read)
        let out_dir = self.step_output_dir(run_id, &safe_step);
        if tokio::fs::symlink_metadata(&out_dir)
            .await
            .map(|m| !m.file_type().is_symlink() && m.is_dir())
            .unwrap_or(false)
        {
            let scan_root = out_dir.clone();
            let files = tokio::task::spawn_blocking(move || {
                let mut files = Vec::new();
                collect_files_recursive(&scan_root, &scan_root, 0, &mut files);
                files
            })
            .await
            .unwrap_or_default();

            for (rel_name, full_path) in files {
                if !seen_names.insert(rel_name.clone()) {
                    continue;
                }
                let Ok(meta) = tokio::fs::symlink_metadata(&full_path).await else {
                    continue;
                };
                if meta.file_type().is_symlink()
                    || !meta.is_file()
                    || meta.len() > MAX_ARTIFACT_BYTES
                {
                    continue;
                }
                if let Ok(bytes) = tokio::fs::read(&full_path).await {
                    let final_bytes = maybe_redact_text_bytes(bytes, redactor);
                    if let Ok(art) = self
                        .store_bytes(run_id, &safe_step, job_id, &rel_name, &final_bytes)
                        .await
                    {
                        collected.push(art);
                    }
                }
            }
        }

        // 3. Collect explicitly declared workspace output_artifacts (jailed inside workspace_path,
        //    symlinks rejected, size capped before read)
        if let Some(ws) = workspace_path {
            if let Ok(ws_canon) = tokio::fs::canonicalize(ws).await {
                for decl in declared_output_artifacts {
                    let Ok(rel) = sanitize_artifact_rel_path(decl) else {
                        continue;
                    };
                    let candidate = ws_canon.join(&rel);
                    let Ok(sym_meta) = tokio::fs::symlink_metadata(&candidate).await else {
                        continue;
                    };
                    if sym_meta.file_type().is_symlink()
                        || !sym_meta.is_file()
                        || sym_meta.len() > MAX_ARTIFACT_BYTES
                    {
                        continue;
                    }
                    let Ok(cand_canon) = tokio::fs::canonicalize(&candidate).await else {
                        continue;
                    };
                    if !cand_canon.starts_with(&ws_canon) {
                        continue;
                    }
                    let rel_name = rel.to_string_lossy().replace('\\', "/");
                    if !seen_names.insert(rel_name.clone()) {
                        continue;
                    }
                    if let Ok(bytes) = tokio::fs::read(&cand_canon).await {
                        let final_bytes = maybe_redact_text_bytes(bytes, redactor);
                        if let Ok(art) = self
                            .store_bytes(run_id, &safe_step, job_id, &rel_name, &final_bytes)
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
        let safe_step = sanitize_step_key(&artifact.step_key)?;
        let rel = sanitize_artifact_rel_path(&artifact.name)?;
        let expected = self.step_output_dir(artifact.run_id, &safe_step).join(rel);
        let base_canon = tokio::fs::canonicalize(&self.base_dir).await?;
        let sym_meta = tokio::fs::symlink_metadata(&expected).await.map_err(|_| {
            BurlError::NotFound(format!(
                "artifact file '{}' not found on disk",
                artifact.name
            ))
        })?;
        if sym_meta.file_type().is_symlink() || !sym_meta.is_file() {
            return Err(BurlError::Forbidden(
                "artifact path must be a regular file".to_string(),
            ));
        }
        if sym_meta.len() > MAX_ARTIFACT_BYTES {
            return Err(BurlError::InvalidRequest(format!(
                "artifact '{}' exceeds maximum allowed size",
                artifact.name
            )));
        }
        let file_canon = tokio::fs::canonicalize(&expected).await.map_err(|_| {
            BurlError::NotFound(format!(
                "artifact file '{}' not found on disk",
                artifact.name
            ))
        })?;
        if !file_canon.starts_with(&base_canon) {
            return Err(BurlError::Forbidden(
                "artifact path escapes configured artifact storage root".to_string(),
            ));
        }
        Ok(tokio::fs::read(&file_canon).await?)
    }

    async fn s3_signed_request(
        &self,
        s3: &S3ArtifactConfig,
        method: reqwest::Method,
        key: &str,
        body: Option<(&[u8], &str)>,
    ) -> Result<reqwest::Response> {
        let (url, host, canonical_uri) = s3_url_parts(s3, key);
        let payload_hash = sha256_hex(body.map(|(b, _)| b).unwrap_or(b""));
        let method_str = method.as_str();
        let auth = sign_aws_sigv4(
            method_str,
            &host,
            &canonical_uri,
            &payload_hash,
            &s3.region,
            &s3.access_key,
            &s3.secret_key,
            Utc::now(),
        );
        let mut req = self
            .http
            .request(method.clone(), &url)
            .header("Host", &host)
            .header("x-amz-content-sha256", &payload_hash)
            .header("x-amz-date", auth.amz_date)
            .header("Authorization", auth.authorization);
        if let Some((bytes, content_type)) = body {
            req = req
                .header("Content-Type", content_type)
                .body(bytes.to_vec());
        }
        let resp = req
            .send()
            .await
            .map_err(|e| BurlError::Store(format!("S3 {method_str} artifact failed: {e}")))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            let detail: String = text.chars().take(240).collect();
            return Err(BurlError::Store(if detail.is_empty() {
                format!("S3 {method_str} artifact returned {status}")
            } else {
                format!("S3 {method_str} artifact returned {status}: {detail}")
            }));
        }
        Ok(resp)
    }

    async fn s3_put_object(
        &self,
        s3: &S3ArtifactConfig,
        key: &str,
        body: &[u8],
        content_type: &str,
    ) -> Result<()> {
        self.s3_signed_request(s3, reqwest::Method::PUT, key, Some((body, content_type)))
            .await?;
        Ok(())
    }

    async fn s3_get_object(&self, s3: &S3ArtifactConfig, key: &str) -> Result<Vec<u8>> {
        let resp = self
            .s3_signed_request(s3, reqwest::Method::GET, key, None)
            .await?;
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| BurlError::Store(format!("S3 read body failed: {e}")))?;
        Ok(bytes.to_vec())
    }
}

pub fn sanitize_step_key(step_key: &str) -> Result<String> {
    let trimmed = step_key.trim();
    if trimmed.is_empty()
        || trimmed.len() > 64
        || !trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return Err(BurlError::InvalidRequest(format!(
            "invalid pipeline step key '{step_key}'"
        )));
    }
    Ok(trimmed.to_string())
}

fn sanitize_step_key_lossy(step_key: &str) -> String {
    sanitize_step_key(step_key).unwrap_or_else(|_| "invalid-step".to_string())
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

/// Redacts any valid UTF-8, NUL-free artifact content regardless of file extension
/// so secrets in `.env`, `.xml`, `.html`, `.py`, `.sh`, or extensionless files are never leaked.
fn maybe_redact_text_bytes(bytes: Vec<u8>, redactor: &Arc<SecretRedactor>) -> Vec<u8> {
    if !bytes.contains(&0) {
        if let Ok(s) = std::str::from_utf8(&bytes) {
            return redactor.redact_str(s).into_bytes();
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
        if let Ok(parsed) = reqwest::Url::parse(base) {
            let ep_path = parsed.path().trim_end_matches('/');
            let canonical_uri = if ep_path.is_empty() {
                format!("/{}/{}", s3.bucket, encoded_key)
            } else {
                format!("{ep_path}/{}/{}", s3.bucket, encoded_key)
            };
            let host = match (parsed.host_str(), parsed.port()) {
                (Some(h), Some(p)) => format!("{h}:{p}"),
                (Some(h), None) => h.to_string(),
                _ => base.to_string(),
            };
            let full_url = format!("{}://{host}{canonical_uri}", parsed.scheme());
            return (full_url, host, canonical_uri);
        }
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

        // Reject traversal in artifact name and step key
        assert!(store
            .store_bytes(run_id, "step1", None, "../escape.txt", b"nope")
            .await
            .is_err());
        assert!(store
            .store_bytes(run_id, "../bad", None, "report.txt", b"nope")
            .await
            .is_err());

        // Prepare dirs and simulate step outputs (including non-standard text extension)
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
            store.step_output_dir(run_id, "step1").join("report.env"),
            "SECRET=sk-ant-secret1234567890",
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
        assert_eq!(artifacts[0].name, "report.env");

        let read_back = store.read_artifact_bytes(&artifacts[0]).await.unwrap();
        let text = String::from_utf8(read_back).unwrap();
        assert!(!text.contains("sk-ant-secret1234567890"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn s3_url_parts_preserves_endpoint_path_prefix_in_canonical_uri() {
        let cfg = S3ArtifactConfig {
            endpoint: Some("https://storage.example.com:9000/s3-prefix/".into()),
            region: "us-east-1".into(),
            bucket: "burl-artifacts".into(),
            prefix: String::new(),
            access_key: "ak".into(),
            secret_key: "sk".into(),
        };
        let (url, host, uri) = s3_url_parts(&cfg, "run1/step1/out.txt");
        assert_eq!(host, "storage.example.com:9000");
        assert_eq!(uri, "/s3-prefix/burl-artifacts/run1/step1/out.txt");
        assert_eq!(
            url,
            "https://storage.example.com:9000/s3-prefix/burl-artifacts/run1/step1/out.txt"
        );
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
