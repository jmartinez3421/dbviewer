use std::{
    io,
    path::{Path, PathBuf},
    sync::Arc,
};

use rustls::{
    ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::{CryptoProvider, aws_lc_rs, verify_tls12_signature, verify_tls13_signature},
    pki_types::{CertificateDer, ServerName, UnixTime, pem::PemObject},
};
use rustls_platform_verifier::BuilderVerifierExt;
use tokio_rustls::TlsConnector;

use crate::{BoxStream, ByteStream};

/// Cómo se comprueba la identidad del servidor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verification {
    /// Certificado válido para el nombre del servidor, según el sistema.
    System,
    /// Igual, pero solo con las autoridades de este archivo PEM.
    Authorities(PathBuf),
    /// Cifra sin comprobar con quién se habla.
    None,
}

/// Configuración TLS lista para conectar con un servidor concreto.
#[derive(Clone)]
pub struct Tls {
    connector: TlsConnector,
    server: ServerName<'static>,
}

impl Tls {
    /// Puede leer certificados del disco.
    pub fn new(host: &str, verification: &Verification) -> io::Result<Self> {
        let provider = Arc::new(aws_lc_rs::default_provider());
        let builder = ClientConfig::builder_with_provider(provider.clone())
            .with_safe_default_protocol_versions()
            .map_err(io::Error::other)?;
        let builder = match verification {
            Verification::System => builder.with_platform_verifier().map_err(io::Error::other)?,
            Verification::Authorities(path) => builder.with_root_certificates(read_roots(path)?),
            Verification::None => builder
                .dangerous()
                .with_custom_certificate_verifier(Arc::new(AcceptAny(provider))),
        };
        Ok(Self {
            connector: Arc::new(builder.with_no_client_auth()).into(),
            server: ServerName::try_from(host.to_owned()).map_err(io::Error::other)?,
        })
    }

    pub async fn connect(&self, stream: impl ByteStream + 'static) -> io::Result<BoxStream> {
        let stream = self.connector.connect(self.server.clone(), stream).await?;
        Ok(Box::new(stream))
    }
}

fn read_roots(path: &Path) -> io::Result<RootCertStore> {
    let mut roots = RootCertStore::empty();
    for certificate in CertificateDer::pem_file_iter(path).map_err(io::Error::other)? {
        let certificate = certificate.map_err(io::Error::other)?;
        roots.add(certificate).map_err(io::Error::other)?;
    }
    Ok(roots)
}

/// Acepta cualquier certificado, pero exige que el servidor tenga su clave.
#[derive(Debug)]
struct AcceptAny(Arc<CryptoProvider>);

impl ServerCertVerifier for AcceptAny {
    fn verify_server_cert(
        &self,
        _: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        let algorithms = &self.0.signature_verification_algorithms;
        verify_tls12_signature(message, certificate, signature, algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        let algorithms = &self.0.signature_verification_algorithms;
        verify_tls13_signature(message, certificate, signature, algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

#[cfg(test)]
mod tests {
    use rustls::{ServerConfig, pki_types::PrivateKeyDer};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio_rustls::TlsAcceptor;

    use super::*;

    /// Conecta con un servidor cuyo certificado es para `db.test` y envía un byte.
    async fn handshake(host: &str, verification: fn(PathBuf) -> Verification) -> io::Result<()> {
        let signed = rcgen::generate_simple_self_signed(["db.test".to_owned()]).unwrap();
        let directory = tempfile::tempdir().unwrap();
        let ca = directory.path().join("ca.pem");
        std::fs::write(&ca, signed.cert.pem()).unwrap();

        let key = PrivateKeyDer::Pkcs8(signed.signing_key.serialize_der().into());
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let config = ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![signed.cert.der().clone()], key)
            .unwrap();
        let (client, server) = tokio::io::duplex(16 * 1024);
        let server = async move {
            let mut stream = TlsAcceptor::from(Arc::new(config)).accept(server).await?;
            stream.write_all(b"!").await?;
            stream.flush().await
        };
        let client = async {
            let mut stream = Tls::new(host, &verification(ca))?.connect(client).await?;
            assert_eq!(stream.read_u8().await?, b'!');
            Ok(())
        };
        tokio::join!(client, server).0
    }

    #[tokio::test]
    async fn a_trusted_certificate_is_accepted() {
        handshake("db.test", Verification::Authorities)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn a_certificate_for_another_host_is_rejected() {
        let error = handshake("otro.test", Verification::Authorities).await;
        assert!(
            error
                .unwrap_err()
                .to_string()
                .contains("not valid for name")
        );
    }

    #[tokio::test]
    async fn an_unknown_authority_is_rejected() {
        let error = handshake("db.test", |_| Verification::System).await;
        let message = error.unwrap_err().to_string();
        assert!(message.contains("certificate"), "{message}");
    }

    #[tokio::test]
    async fn verification_can_be_turned_off() {
        handshake("otro.test", |_| Verification::None)
            .await
            .unwrap();
    }
}
