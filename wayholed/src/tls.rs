use anyhow::{Context, Result};
use quinn::crypto::rustls::{QuicClientConfig, QuicServerConfig};
use rcgen::{CertificateParams, DistinguishedName, KeyPair};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{verify_tls12_signature, verify_tls13_signature, CryptoProvider};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::{DigitallySignedStruct, DistinguishedName as RustlsDn, Error as TlsError, SignatureScheme};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;
use wayhole_core::{format_fingerprint, sha256_fingerprint, short_verification_code, ALPN_WAYHOLE};

/// Identidade criptográfica local (certificado X.509 autoassinado + chave privada ECDSA P-256).
#[derive(Clone)]
pub struct LocalIdentity {
    pub cert_der: CertificateDer<'static>,
    pub key_der: Vec<u8>,
    pub fingerprint_sha256: String,
    pub short_code: String,
}

impl LocalIdentity {
    /// Carrega o par certificado/chave do diretório de identidade ou gera um novo persistentemente.
    pub fn load_or_generate(identity_dir: &Path, device_id: &str, hostname: &str) -> Result<Self> {
        fs::create_dir_all(identity_dir)
            .with_context(|| format!("failed to create identity dir {}", identity_dir.display()))?;

        let cert_path = identity_dir.join("cert.der");
        let key_path = identity_dir.join("key.pkcs8.der");

        let (cert_bytes, key_bytes) = if cert_path.exists() && key_path.exists() {
            (fs::read(&cert_path)?, fs::read(&key_path)?)
        } else {
            let mut params = CertificateParams::new(vec![
                format!("{device_id}.wayhole.local"),
                hostname.to_string(),
                "localhost".to_string(),
            ])?;
            let mut dn = DistinguishedName::new();
            dn.push(rcgen::DnType::CommonName, format!("wayhole-{hostname}"));
            params.distinguished_name = dn;

            let key_pair = KeyPair::generate()?;
            let cert = params.self_signed(&key_pair)?;
            let cert_bytes = cert.der().to_vec();
            let key_bytes = key_pair.serialize_der();

            fs::write(&cert_path, &cert_bytes)?;
            fs::write(&key_path, &key_bytes)?;
            // Restringe leitura da chave privada apenas ao dono do processo.
            let _ = fs::set_permissions(&key_path, fs::Permissions::from_mode(0o600));
            (cert_bytes, key_bytes)
        };

        let digest = sha256_fingerprint(&cert_bytes);
        let fingerprint_sha256 = format_fingerprint(&digest);
        let short_code = short_verification_code(&fingerprint_sha256);

        Ok(Self {
            cert_der: CertificateDer::from(cert_bytes),
            key_der: key_bytes,
            fingerprint_sha256,
            short_code,
        })
    }

    fn private_key(&self) -> PrivateKeyDer<'static> {
        PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(self.key_der.clone()))
    }
}

/// Extrai o fingerprint SHA-256 formatado (`AA:BB:...`) do certificado mTLS apresentado pelo peer.
pub fn extract_peer_fingerprint(conn: &quinn::Connection) -> Option<String> {
    let identity = conn.peer_identity()?;
    let certs = identity.downcast::<Vec<CertificateDer<'static>>>().ok()?;
    let leaf = certs.first()?;
    let digest = sha256_fingerprint(leaf.as_ref());
    Some(format_fingerprint(&digest))
}

#[allow(deprecated)]
fn crypto_provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// Constrói a configuração de servidor QUIC (TLS 1.3 + mTLS obrigatório).
///
/// A validação de confiança por fingerprint SHA-256 (pinning / pareamento na GUI) ocorre
/// imediatamente após o handshake no stream `Control`, mantendo todos os canais de dados
/// bloqueados até que o peer esteja explicitamente pinado em `trusted_peers`.
pub fn build_server_config(identity: &LocalIdentity) -> Result<quinn::ServerConfig> {
    let provider = crypto_provider();
    let client_verifier = Arc::new(PinningPeerVerifier {
        provider: provider.clone(),
    });

    let mut tls = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_client_cert_verifier(client_verifier)
        .with_single_cert(vec![identity.cert_der.clone()], identity.private_key())?;

    tls.alpn_protocols = vec![ALPN_WAYHOLE.to_vec()];

    let quic_crypto = QuicServerConfig::try_from(tls)?;
    let mut server_config = quinn::ServerConfig::with_crypto(Arc::new(quic_crypto));
    server_config.transport_config(Arc::new(build_transport_config()));
    Ok(server_config)
}

/// Constrói a configuração de cliente QUIC (TLS 1.3 + apresentação do certificado local mTLS).
pub fn build_client_config(identity: &LocalIdentity) -> Result<quinn::ClientConfig> {
    let provider = crypto_provider();
    let server_verifier = Arc::new(PinningPeerVerifier {
        provider: provider.clone(),
    });

    let mut tls = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .dangerous()
        .with_custom_certificate_verifier(server_verifier)
        .with_client_auth_cert(vec![identity.cert_der.clone()], identity.private_key())?;

    tls.alpn_protocols = vec![ALPN_WAYHOLE.to_vec()];

    let quic_crypto = QuicClientConfig::try_from(tls)?;
    let mut client_config = quinn::ClientConfig::new(Arc::new(quic_crypto));
    client_config.transport_config(Arc::new(build_transport_config()));
    Ok(client_config)
}

fn build_transport_config() -> quinn::TransportConfig {
    let mut transport = quinn::TransportConfig::default();
    transport.keep_alive_interval(Some(std::time::Duration::from_secs(5)));
    transport.max_idle_timeout(Some(
        std::time::Duration::from_secs(20)
            .try_into()
            .expect("valid idle timeout"),
    ));
    transport
}

/// Verificador TLS 1.3 para certificados autoassinados com prova criptográfica da chave privada.
///
/// Ele verifica rigorosamente as assinaturas do handshake TLS 1.3 (impedindo forjamento de
/// identidade), delegando a decisão de confiança por fingerprint SHA-256 (TOFU/pareamento)
/// para o gerenciador de peers do `wayholed`.
#[derive(Debug)]
struct PinningPeerVerifier {
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for PinningPeerVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, TlsError> {
        if end_entity.is_empty() {
            return Err(TlsError::NoCertificatesPresented);
        }
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

impl ClientCertVerifier for PinningPeerVerifier {
    fn root_hint_subjects(&self) -> &[RustlsDn] {
        &[]
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> Result<ClientCertVerified, TlsError> {
        if end_entity.is_empty() {
            return Err(TlsError::NoCertificatesPresented);
        }
        Ok(ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }

    fn client_auth_mandatory(&self) -> bool {
        true
    }
}
