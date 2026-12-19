use anyhow::{bail, Context, Result};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, RootCertStore, SignatureScheme};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::handshake::client::Response as WsResponse;
use tokio_tungstenite::{Connector, MaybeTlsStream, WebSocketStream};
use tracing::warn;

/// Client TLS options shared by `burl worker`, `burl node`, `burl` CLI, and `burl container-run`.
#[derive(Debug, Clone, Default)]
pub struct ClientTlsOptions {
    /// Optional path to a PEM-encoded CA (or self-signed server) certificate bundle.
    pub ca_cert: Option<PathBuf>,
    /// Skip TLS certificate verification (opt-in for self-signed development/LAN servers).
    pub insecure: bool,
}

impl ClientTlsOptions {
    pub fn new(ca_cert: Option<PathBuf>, insecure: bool) -> Self {
        let ca_cert = ca_cert.filter(|p| !p.as_os_str().is_empty());
        Self { ca_cert, insecure }
    }

    pub fn from_env() -> Self {
        let ca_cert = std::env::var("BURL_CA_CERT")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        let insecure = std::env::var("BURL_TLS_INSECURE")
            .ok()
            .is_some_and(|v| parse_env_bool(&v));
        Self { ca_cert, insecure }
    }
}

pub fn parse_env_bool(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

#[derive(Debug)]
struct InsecureSkipCertVerifier;

impl ServerCertVerifier for InsecureSkipCertVerifier {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![
            SignatureScheme::RSA_PKCS1_SHA256,
            SignatureScheme::RSA_PKCS1_SHA384,
            SignatureScheme::RSA_PKCS1_SHA512,
            SignatureScheme::ECDSA_NISTP256_SHA256,
            SignatureScheme::ECDSA_NISTP384_SHA384,
            SignatureScheme::ECDSA_NISTP521_SHA512,
            SignatureScheme::RSA_PSS_SHA256,
            SignatureScheme::RSA_PSS_SHA384,
            SignatureScheme::RSA_PSS_SHA512,
            SignatureScheme::ED25519,
        ]
    }
}

#[derive(Debug)]
struct PinnedOrWebPkiVerifier {
    inner: Arc<dyn ServerCertVerifier>,
    pinned_certs: Vec<Vec<u8>>,
}

impl ServerCertVerifier for PinnedOrWebPkiVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        match self.inner.verify_server_cert(
            end_entity,
            intermediates,
            server_name,
            ocsp_response,
            now,
        ) {
            Ok(ok) => Ok(ok),
            Err(err) => {
                if self
                    .pinned_certs
                    .iter()
                    .any(|pinned| pinned.as_slice() == end_entity.as_ref())
                {
                    Ok(ServerCertVerified::assertion())
                } else {
                    Err(err)
                }
            }
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.inner.supported_verify_schemes()
    }
}

/// Parses one or more PEM `CERTIFICATE` blocks from `path` into DER bytes.
pub fn load_pem_certs_from_file(path: &Path) -> Result<Vec<Vec<u8>>> {
    let pem_text = std::fs::read_to_string(path)
        .with_context(|| format!("failed to read CA certificate file '{}'", path.display()))?;
    let parsed = pem::parse_many(&pem_text)
        .with_context(|| format!("failed to parse PEM certificates in '{}'", path.display()))?;
    let certs: Vec<Vec<u8>> = parsed
        .into_iter()
        .filter(|b| b.tag().eq_ignore_ascii_case("CERTIFICATE"))
        .map(|b| b.into_contents())
        .collect();
    if certs.is_empty() {
        bail!(
            "CA certificate file '{}' contained no CERTIFICATE PEM blocks",
            path.display()
        );
    }
    Ok(certs)
}

/// Builds a `rustls::ClientConfig` trusting:
/// - bundled Mozilla `webpki-roots`
/// - host OS native trust store (`rustls-native-certs`, honoring `SSL_CERT_FILE` / `SSL_CERT_DIR`)
/// - optional custom CA bundle (`BURL_CA_CERT` / `--ca-cert`)
///
/// Or, when `opts.insecure` is enabled, disables certificate verification for self-signed servers.
pub fn build_rustls_client_config(opts: &ClientTlsOptions) -> Result<Arc<rustls::ClientConfig>> {
    burl_core::init_tls_provider();
    let provider = rustls::crypto::CryptoProvider::get_default()
        .cloned()
        .context("TLS crypto provider not initialized")?;

    if opts.insecure {
        warn!("TLS certificate verification disabled via --insecure / BURL_TLS_INSECURE");
        let tls_cfg = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .context("failed to initialize rustls protocol versions")?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(InsecureSkipCertVerifier))
            .with_no_client_auth();
        return Ok(Arc::new(tls_cfg));
    }

    let mut roots = RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());

    let native = rustls_native_certs::load_native_certs();
    for cert in native.certs {
        let _ = roots.add(cert);
    }

    let mut pinned_certs: Vec<Vec<u8>> = Vec::new();
    if let Some(ca_path) = opts.ca_cert.as_deref() {
        let der_certs = load_pem_certs_from_file(ca_path)?;
        for der in der_certs {
            pinned_certs.push(der.clone());
            roots
                .add(CertificateDer::from(der))
                .with_context(|| format!("invalid X.509 certificate in '{}'", ca_path.display()))?;
        }
    }

    let tls_cfg = if pinned_certs.is_empty() {
        rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .context("failed to initialize rustls protocol versions")?
            .with_root_certificates(roots)
            .with_no_client_auth()
    } else {
        let webpki = rustls::client::WebPkiServerVerifier::builder_with_provider(
            Arc::new(roots),
            provider.clone(),
        )
        .build()
        .context("failed to build WebPkiServerVerifier")?;
        let verifier = Arc::new(PinnedOrWebPkiVerifier {
            inner: webpki,
            pinned_certs,
        });
        rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .context("failed to initialize rustls protocol versions")?
            .dangerous()
            .with_custom_certificate_verifier(verifier)
            .with_no_client_auth()
    };
    Ok(Arc::new(tls_cfg))
}

/// Connects a WebSocket client using Burl's shared TLS configuration (OS roots + webpki-roots +
/// optional custom CA or `--insecure` skip-verify). Plain `ws://` URLs connect without TLS.
pub async fn connect_ws_async<R>(
    request: R,
    opts: &ClientTlsOptions,
) -> Result<(WebSocketStream<MaybeTlsStream<TcpStream>>, WsResponse)>
where
    R: IntoClientRequest + Unpin,
{
    let tls_cfg = build_rustls_client_config(opts)?;
    let connector = Connector::Rustls(tls_cfg);
    tokio_tungstenite::connect_async_tls_with_config(request, None, false, Some(connector))
        .await
        .map_err(|e| {
            let hint = tls_error_hint(&e);
            if hint.is_empty() {
                anyhow::anyhow!("{e}")
            } else {
                anyhow::anyhow!("{e}{hint}")
            }
        })
}

/// Applies `ClientTlsOptions` to a `reqwest::ClientBuilder`.
/// Note: `reqwest` 0.13 with `rustls-no-provider` uses `rustls-platform-verifier` (OS trust store)
/// by default; this additionally layers custom `BURL_CA_CERT` certs or `--insecure` opt-in.
pub fn configure_reqwest_tls(
    mut builder: reqwest::ClientBuilder,
    opts: &ClientTlsOptions,
) -> Result<reqwest::ClientBuilder> {
    burl_core::init_tls_provider();
    if opts.insecure {
        warn!("HTTP TLS certificate verification disabled via --insecure / BURL_TLS_INSECURE");
        builder = builder.danger_accept_invalid_certs(true);
    } else if let Some(ca_path) = opts.ca_cert.as_deref() {
        let der_certs = load_pem_certs_from_file(ca_path)?;
        for der in der_certs {
            let cert = reqwest::Certificate::from_der(&der).with_context(|| {
                format!("invalid X.509 certificate in '{}'", ca_path.display())
            })?;
            builder = builder.add_root_certificate(cert);
        }
    }
    Ok(builder)
}

/// Returns an actionable troubleshooting hint when `err` looks like a TLS certificate verification failure.
pub fn tls_error_hint(err: &dyn std::fmt::Display) -> &'static str {
    let lower = err.to_string().to_ascii_lowercase();
    if lower.contains("unknownissuer")
        || lower.contains("invalid peer certificate")
        || lower.contains("notvalidforname")
        || lower.contains("certificate")
        || lower.contains("self-signed")
        || lower.contains("self signed")
    {
        " (hint: trust your CA certificate in the OS trust store, pass --ca-cert / BURL_CA_CERT=/path/to/ca.crt, or set --insecure / BURL_TLS_INSECURE=true for self-signed certificates)"
    } else {
        ""
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_default_and_insecure_rustls_configs() {
        let default_cfg = build_rustls_client_config(&ClientTlsOptions::default());
        assert!(default_cfg.is_ok());

        let insecure_cfg = build_rustls_client_config(&ClientTlsOptions {
            ca_cert: None,
            insecure: true,
        });
        assert!(insecure_cfg.is_ok());
    }

    #[test]
    fn rejects_missing_or_empty_ca_cert_file() {
        let missing = build_rustls_client_config(&ClientTlsOptions {
            ca_cert: Some(PathBuf::from("/nonexistent/burl-test-ca.pem")),
            insecure: false,
        });
        assert!(missing.is_err());

        let tmp = std::env::temp_dir().join(format!("burl-empty-ca-{}.pem", uuid::Uuid::new_v4()));
        std::fs::write(&tmp, "not a pem cert").unwrap();
        let empty = build_rustls_client_config(&ClientTlsOptions {
            ca_cert: Some(tmp.clone()),
            insecure: false,
        });
        let _ = std::fs::remove_file(&tmp);
        assert!(empty.is_err());
    }

    #[test]
    fn tls_hint_triggers_on_cert_errors() {
        assert!(!tls_error_hint(&"invalid peer certificate: UnknownIssuer").is_empty());
        assert!(tls_error_hint(&"connection refused").is_empty());
    }

    #[test]
    fn parse_env_bool_accepts_standard_truthy_values() {
        for v in ["1", "true", "TRUE", "yes", "On"] {
            assert!(parse_env_bool(v), "expected {v} to be true");
        }
        for v in ["", "0", "false", "no", "off"] {
            assert!(!parse_env_bool(v), "expected {v} to be false");
        }
    }

    #[tokio::test]
    async fn connect_ws_async_handles_plain_ws_and_self_signed_wss() {
        use futures_util::{SinkExt, StreamExt};
        use tokio::net::TcpListener;
        use tokio_tungstenite::tungstenite::Message;

        // 1. Plain ws:// connection works with default ClientTlsOptions
        let plain_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let plain_addr = plain_listener.local_addr().unwrap();
        let plain_srv = tokio::spawn(async move {
            let (stream, _) = plain_listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            if let Some(Ok(Message::Text(txt))) = ws.next().await {
                ws.send(Message::Text(txt)).await.unwrap();
            }
        });
        let (mut ws, _) = connect_ws_async(
            format!("ws://127.0.0.1:{}/bridge", plain_addr.port()),
            &ClientTlsOptions::default(),
        )
        .await
        .expect("plain ws:// connection should succeed");
        ws.send(Message::Text("ping".into())).await.unwrap();
        let echoed = ws.next().await.unwrap().unwrap();
        assert_eq!(echoed, Message::Text("ping".into()));
        let _ = ws.close(None).await;
        plain_srv.await.unwrap();

        // 2. Self-signed wss:// test (requires openssl CLI)
        let tmp_dir =
            std::env::temp_dir().join(format!("burl-tls-ws-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp_dir).unwrap();
        let key_path = tmp_dir.join("server.key");
        let cert_path = tmp_dir.join("server.crt");
        let openssl_ok = std::process::Command::new("openssl")
            .args([
                "req",
                "-x509",
                "-nodes",
                "-newkey",
                "rsa:2048",
                "-days",
                "1",
                "-keyout",
            ])
            .arg(&key_path)
            .arg("-out")
            .arg(&cert_path)
            .args([
                "-subj",
                "/CN=localhost",
                "-addext",
                "subjectAltName=DNS:localhost,IP:127.0.0.1",
            ])
            .status()
            .is_ok_and(|s| s.success());
        if !openssl_ok {
            let _ = std::fs::remove_dir_all(&tmp_dir);
            return;
        }

        burl_core::init_tls_provider();
        let cert_ders = load_pem_certs_from_file(&cert_path).unwrap();
        let cert_chain: Vec<CertificateDer<'static>> =
            cert_ders.into_iter().map(CertificateDer::from).collect();
        let key_pem = std::fs::read_to_string(&key_path).unwrap();
        let key_block = pem::parse(&key_pem).unwrap();
        let private_key = rustls::pki_types::PrivateKeyDer::try_from(key_block.into_contents())
            .expect("valid private key DER");

        let provider = rustls::crypto::CryptoProvider::get_default()
            .cloned()
            .unwrap();
        let server_cfg = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(cert_chain, private_key)
            .unwrap();
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(server_cfg));

        let tls_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let tls_port = tls_listener.local_addr().unwrap().port();
        let tls_srv = tokio::spawn(async move {
            // Serve 3 connection attempts: (1) rejected by client, (2) ca_cert, (3) insecure
            for _ in 0..3 {
                let Ok((tcp, _)) = tls_listener.accept().await else {
                    break;
                };
                let acceptor = acceptor.clone();
                tokio::spawn(async move {
                    if let Ok(tls_stream) = acceptor.accept(tcp).await {
                        if let Ok(mut ws) = tokio_tungstenite::accept_async(tls_stream).await {
                            if let Some(Ok(Message::Text(txt))) = ws.next().await {
                                let _ = ws.send(Message::Text(txt)).await;
                            }
                        }
                    }
                });
            }
        });

        let wss_url = format!("wss://localhost:{tls_port}/bridge");

        // 2a. Default config rejects untrusted self-signed cert with actionable hint
        let err = connect_ws_async(wss_url.as_str(), &ClientTlsOptions::default())
            .await
            .expect_err("default TLS config must reject untrusted self-signed cert");
        assert!(
            err.to_string().contains("BURL_CA_CERT"),
            "expected TLS hint in error, got: {err}"
        );

        // 2b. Explicit BURL_CA_CERT trusts the self-signed certificate
        let (mut ws_ca, _) = connect_ws_async(
            wss_url.as_str(),
            &ClientTlsOptions {
                ca_cert: Some(cert_path.clone()),
                insecure: false,
            },
        )
        .await
        .expect("wss:// with matching BURL_CA_CERT should succeed");
        ws_ca.send(Message::Text("ca-ok".into())).await.unwrap();
        assert_eq!(
            ws_ca.next().await.unwrap().unwrap(),
            Message::Text("ca-ok".into())
        );
        let _ = ws_ca.close(None).await;

        // 2c. Explicit insecure mode trusts self-signed certificate without CA file
        let (mut ws_insec, _) = connect_ws_async(
            wss_url.as_str(),
            &ClientTlsOptions {
                ca_cert: None,
                insecure: true,
            },
        )
        .await
        .expect("wss:// with insecure=true should succeed");
        ws_insec.send(Message::Text("insec-ok".into())).await.unwrap();
        assert_eq!(
            ws_insec.next().await.unwrap().unwrap(),
            Message::Text("insec-ok".into())
        );
        let _ = ws_insec.close(None).await;

        let _ = tls_srv.await;
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }
}
