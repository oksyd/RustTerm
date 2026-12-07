use super::{CertificateSender, PveError, Result};
use crate::session::stream::NetworkStream;
use rustls::{
    CertificateError, DigitallySignedStruct, Error, RootCertStore, SignatureScheme,
    client::{
        danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
        verify_server_cert_signed_by_trust_anchor, verify_server_name,
    },
    crypto::{WebPkiSupportedAlgorithms, verify_tls12_signature, verify_tls13_signature},
    pki_types::{CertificateDer, ServerName, UnixTime, pem::PemObject},
    server::ParsedCertificate,
};
use sha2::{Digest, Sha256};
use std::{
    io::Read,
    path::Path,
    sync::{Arc, OnceLock},
};
use tokio::sync::{OnceCell, oneshot};
use tokio_rustls::{TlsConnector, client::TlsStream};
use tokio_util::sync::CancellationToken;

/// The TLS peer has proved ownership of this leaf key. No HTTP bytes have been sent.
pub struct CertificateChallenge {
    pub host: String,
    pub port: u16,
    pub fingerprint: String,
    pub previous_fingerprint: Option<String>,
    pub reply: oneshot::Sender<bool>,
    pub cancelled: CancellationToken,
}

pub(super) struct ClientTls {
    connector: TlsConnector,
    verifier: Arc<Verifier>,
    prompts: Option<CertificateSender>,
    approved: OnceCell<()>,
}

impl ClientTls {
    pub(super) fn new(
        ca: Option<&Path>,
        saved: Option<String>,
        prompts: Option<CertificateSender>,
    ) -> Result<Self> {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let verifier = Arc::new(Verifier {
            roots: roots(ca)?,
            algorithms: provider.signature_verification_algorithms,
            allow_private: ca.is_none(),
            interactive: prompts.is_some(),
            saved,
            identity: OnceLock::new(),
        });
        let mut config = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|_| PveError::Certificate)?
            .dangerous()
            .with_custom_certificate_verifier(verifier.clone())
            .with_no_client_auth();
        // Every new API or console socket must pass the established origin policy.
        config.resumption = rustls::client::Resumption::disabled();
        Ok(Self {
            connector: Arc::new(config).into(),
            verifier,
            prompts,
            approved: OnceCell::new(),
        })
    }

    pub(super) async fn connect(
        &self,
        host: &str,
        port: u16,
        timeout: std::time::Duration,
        socket: impl Future<Output = Result<NetworkStream>>,
    ) -> Result<TlsStream<NetworkStream>> {
        let name = ServerName::try_from(host.to_owned()).map_err(|_| PveError::Certificate)?;
        let tls =
            tokio::time::timeout(timeout, async { self.handshake(name, socket.await?).await })
                .await
                .map_err(|_| PveError::Timeout)??;
        // The interactive decision can outlast a network timeout. Hold this exact
        // authenticated socket here until the user authorizes any application traffic.
        self.authorize(host, port).await?;
        Ok(tls)
    }

    async fn handshake(
        &self,
        name: ServerName<'static>,
        stream: NetworkStream,
    ) -> Result<TlsStream<NetworkStream>> {
        self.connector.connect(name, stream).await.map_err(|err| {
            let source = err.get_ref().and_then(|e| e.downcast_ref::<Error>());
            match source {
                Some(Error::InvalidCertificate(
                    CertificateError::NotValidForName
                    | CertificateError::NotValidForNameContext { .. },
                )) => PveError::CertificateName,
                Some(Error::InvalidCertificate(
                    CertificateError::Expired
                    | CertificateError::ExpiredContext { .. }
                    | CertificateError::NotValidYet
                    | CertificateError::NotValidYetContext { .. },
                )) => PveError::CertificateDate,
                Some(Error::InvalidCertificate(
                    CertificateError::ApplicationVerificationFailure,
                )) => PveError::CertificateChanged,
                _ => PveError::Certificate,
            }
        })
    }

    async fn authorize(&self, host: &str, port: u16) -> Result<()> {
        let identity = self.verifier.identity.get().ok_or(PveError::Certificate)?;
        if let Identity::Leaf {
            fingerprint,
            confirm: true,
        } = identity
        {
            self.approved
                .get_or_try_init(|| async {
                    let prompts = self.prompts.as_ref().ok_or(PveError::Certificate)?;
                    let (reply, answer) = oneshot::channel();
                    let cancelled = CancellationToken::new();
                    let _guard = cancelled.clone().drop_guard();
                    prompts
                        .send(CertificateChallenge {
                            host: host.to_owned(),
                            port,
                            fingerprint: fingerprint.clone(),
                            previous_fingerprint: self.verifier.saved.clone(),
                            reply,
                            cancelled,
                        })
                        .await
                        .map_err(|_| PveError::Cancelled)?;
                    if answer.await != Ok(true) {
                        return Err(PveError::Cancelled);
                    }
                    Ok(())
                })
                .await?;
        }
        Ok(())
    }
}

#[derive(Debug)]
enum Identity {
    CertificateAuthority,
    Leaf { fingerprint: String, confirm: bool },
}

#[derive(Debug)]
struct Verifier {
    roots: RootCertStore,
    algorithms: WebPkiSupportedAlgorithms,
    allow_private: bool,
    interactive: bool,
    saved: Option<String>,
    identity: OnceLock<Identity>,
}

impl ServerCertVerifier for Verifier {
    fn verify_server_cert(
        &self,
        end: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        name: &ServerName<'_>,
        _: &[u8],
        now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, Error> {
        let leaf = ParsedCertificate::try_from(end)?;
        verify_server_name(&leaf, name)?;
        // WebPKI checks validity, leaf constraints and serverAuth before it looks up the issuer.
        let from_ca = match verify_server_cert_signed_by_trust_anchor(
            &leaf,
            &self.roots,
            intermediates,
            now,
            self.algorithms.all,
        ) {
            Ok(()) => true,
            Err(Error::InvalidCertificate(CertificateError::UnknownIssuer))
                if self.allow_private =>
            {
                false
            }
            Err(err) => return Err(err),
        };
        let fingerprint = format!("{:x}", Sha256::digest(end.as_ref()));
        let identity = self.identity.get_or_init(|| {
            if self.saved.is_none() && from_ca {
                Identity::CertificateAuthority
            } else {
                Identity::Leaf {
                    confirm: self
                        .saved
                        .as_deref()
                        .is_none_or(|saved| !saved.eq_ignore_ascii_case(&fingerprint)),
                    fingerprint: fingerprint.clone(),
                }
            }
        });
        match identity {
            Identity::CertificateAuthority if from_ca => Ok(ServerCertVerified::assertion()),
            Identity::CertificateAuthority => Err(CertificateError::UnknownIssuer.into()),
            Identity::Leaf {
                fingerprint: expected,
                confirm,
            } if fingerprint == *expected && (!confirm || self.interactive) => {
                Ok(ServerCertVerified::assertion())
            }
            Identity::Leaf { .. } if self.saved.is_none() && !self.interactive => {
                Err(CertificateError::UnknownIssuer.into())
            }
            _ => Err(CertificateError::ApplicationVerificationFailure.into()),
        }
    }

    fn verify_tls12_signature(
        &self,
        msg: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, Error> {
        verify_tls12_signature(msg, cert, dss, &self.algorithms)
    }

    fn verify_tls13_signature(
        &self,
        msg: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, Error> {
        verify_tls13_signature(msg, cert, dss, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algorithms.supported_schemes()
    }
}

fn roots(ca: Option<&Path>) -> Result<RootCertStore> {
    let mut roots = rustls::RootCertStore::empty();
    roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
    if let Some(path) = ca {
        const MAX_CA: u64 = 1024 * 1024;
        let mut pem = Vec::new();
        std::fs::File::open(path)
            .and_then(|f| f.take(MAX_CA + 1).read_to_end(&mut pem))
            .map_err(|_| PveError::Certificate)?;
        if pem.len() as u64 > MAX_CA {
            return Err(PveError::Certificate);
        }
        let mut count = 0;
        for certificate in CertificateDer::pem_slice_iter(&pem) {
            roots
                .add(certificate.map_err(|_| PveError::Certificate)?)
                .map_err(|_| PveError::Certificate)?;
            count += 1;
        }
        if count == 0 {
            return Err(PveError::Certificate);
        }
    }
    Ok(roots)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn a_trusted_private_leaf_must_be_valid_at_the_time_of_each_handshake() {
        let (prompts, _) = tokio::sync::mpsc::channel(1);
        let tls = ClientTls::new(
            None,
            Some(super::super::tests::FIXTURE_SHA256.to_owned()),
            Some(prompts),
        )
        .unwrap();
        let der = CertificateDer::from_pem_slice(include_bytes!(
            "../../tests/fixtures/elasticsearch/server.pem"
        ))
        .unwrap();
        let name = ServerName::try_from("127.0.0.1").unwrap();
        assert!(
            tls.verifier
                .verify_server_cert(&der, &[], &name, &[], UnixTime::now())
                .is_ok()
        );
        for time in [Duration::ZERO, Duration::from_secs(4_102_444_801)] {
            assert!(matches!(
                tls.verifier.verify_server_cert(
                    &der,
                    &[],
                    &name,
                    &[],
                    UnixTime::since_unix_epoch(time)
                ),
                Err(Error::InvalidCertificate(
                    CertificateError::ExpiredContext { .. }
                        | CertificateError::NotValidYetContext { .. }
                ))
            ));
        }
    }
}
