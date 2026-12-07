// SPDX-License-Identifier: GPL-3.0-only
use std::{path::Path, sync::{Arc, atomic::{AtomicBool, Ordering}}, time::Duration};

use quinn::crypto::rustls::{QuicClientConfig, QuicServerConfig};
use route_b_wire::Failure;
use rustls::{
    CertificateError, DigitallySignedStruct, Error, SignatureScheme,
    client::{Resumption, danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier}},
    crypto::{CryptoProvider, verify_tls12_signature, verify_tls13_signature},
    pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime, pem::PemObject},
};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use x509_parser::{certificate::X509Certificate, prelude::FromDer, time::ASN1Time};

const ALPN: &[u8] = b"sco-route-b/1";
const TLS_FILE_LIMIT: u64 = 64 * 1024;

fn transport(incoming_control: bool) -> Arc<quinn::TransportConfig> {
    let mut config = quinn::TransportConfig::default();
    config
        .max_concurrent_bidi_streams(u32::from(incoming_control).into())
        .max_concurrent_uni_streams(0u32.into())
        .max_idle_timeout(Some(quinn::VarInt::from_u32(4_000).into()))
        .keep_alive_interval(Some(Duration::from_secs(1)))
        .stream_receive_window(8_192u32.into())
        .receive_window(8_192u32.into())
        .send_window(8_192)
        .crypto_buffer_size(16_384)
        .allow_spin(false)
        .initial_mtu(1_200)
        .min_mtu(1_200)
        .mtu_discovery_config(None)
        .datagram_receive_buffer_size(Some(44_800))
        .datagram_send_buffer_size(44_800);
    Arc::new(config)
}

pub(crate) fn gateway_config(
    certificate: &Path,
    private_key: &Path,
) -> Result<quinn::ServerConfig, Failure> {
    let pem = crate::read_bounded(certificate, TLS_FILE_LIMIT).map_err(|_| Failure::Configuration)?;
    let chain = CertificateDer::pem_slice_iter(&pem)
        .collect::<Result<Vec<_>, _>>().map_err(|_| Failure::Configuration)?;
    let pem = crate::read_bounded(private_key, TLS_FILE_LIMIT).map_err(|_| Failure::Configuration)?;
    let key = PrivateKeyDer::from_pem_slice(&pem).map_err(|_| Failure::Configuration)?;
    let mut tls = rustls::ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_protocol_versions(&[&rustls::version::TLS13]).map_err(|_| Failure::Configuration)?
        .with_no_client_auth()
        .with_single_cert(chain, key).map_err(|_| Failure::Configuration)?;
    tls.alpn_protocols = vec![ALPN.to_vec()];
    tls.max_early_data_size = 0;
    tls.send_tls13_tickets = 0;
    let crypto = QuicServerConfig::try_from(tls).map_err(|_| Failure::Configuration)?;
    let mut quic = quinn::ServerConfig::with_crypto(Arc::new(crypto));
    quic.max_incoming(64)
        .incoming_buffer_size(8_192)
        .incoming_buffer_size_total(262_144);
    quic.migration(false);
    quic.transport_config(transport(true));
    Ok(quic)
}

pub(crate) fn player_config(pin: [u8; 32], failed_identity: Arc<AtomicBool>) -> Result<quinn::ClientConfig, Failure> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let verifier = PinnedIdentity { provider: Arc::clone(&provider), pin, failed_identity };
    let mut tls = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13]).map_err(|_| Failure::Configuration)?
        .dangerous().with_custom_certificate_verifier(Arc::new(verifier)).with_no_client_auth();
    tls.alpn_protocols = vec![ALPN.to_vec()];
    tls.enable_early_data = false;
    // Every new QUIC connection proves the selected key before sending a token or resume proof.
    tls.resumption = Resumption::disabled();
    let crypto = QuicClientConfig::try_from(tls).map_err(|_| Failure::Configuration)?;
    let mut quic = quinn::ClientConfig::new(Arc::new(crypto));
    quic.transport_config(transport(false));
    Ok(quic)
}

struct PinnedIdentity {
    provider: Arc<CryptoProvider>,
    pin: [u8; 32],
    failed_identity: Arc<AtomicBool>,
}

impl std::fmt::Debug for PinnedIdentity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PinnedIdentity")
    }
}

impl ServerCertVerifier for PinnedIdentity {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        // The invite pins the leaf key directly. There is no ambient CA trust or first-use trust.
        let verified = (|| {
            let bad_encoding = CertificateError::BadEncoding;
            let (tail, cert) = X509Certificate::from_der(end_entity.as_ref()).map_err(|_| bad_encoding.clone())?;
            if !tail.is_empty() {
                return Err(bad_encoding);
            }
            let pin: [u8; 32] = Sha256::digest(cert.public_key().raw).into();
            if !bool::from(self.pin.ct_eq(&pin)) {
                return Err(CertificateError::UnknownIssuer);
            }
            let now = i64::try_from(now.as_secs()).ok().and_then(|s| ASN1Time::from_timestamp(s).ok())
                .ok_or(CertificateError::Expired)?;
            if !cert.validity().is_valid_at(now) {
                return Err(CertificateError::Expired);
            }
            let parsed = webpki::EndEntityCert::try_from(end_entity).map_err(|_| CertificateError::BadEncoding)?;
            parsed.verify_is_valid_for_subject_name(server_name).map_err(|_| CertificateError::NotValidForName)?;
            let eku = cert.extended_key_usage().map_err(|_| CertificateError::BadEncoding)?;
            if eku.is_some_and(|v| !v.value.server_auth && !v.value.any) {
                return Err(CertificateError::InvalidPurpose);
            }
            Ok(ServerCertVerified::assertion())
        })();
        if verified.is_err() {
            self.failed_identity.store(true, Ordering::Release);
        }
        verified.map_err(Error::InvalidCertificate)
    }

    fn verify_tls12_signature(&self, message: &[u8], cert: &CertificateDer<'_>, sig: &DigitallySignedStruct)
        -> Result<HandshakeSignatureValid, Error>
    {
        verify_tls12_signature(message, cert, sig, &self.provider.signature_verification_algorithms)
    }

    fn verify_tls13_signature(&self, message: &[u8], cert: &CertificateDer<'_>, sig: &DigitallySignedStruct)
        -> Result<HandshakeSignatureValid, Error>
    {
        let verified = verify_tls13_signature(message, cert, sig, &self.provider.signature_verification_algorithms);
        if verified.is_err() {
            self.failed_identity.store(true, Ordering::Release);
        }
        verified
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider.signature_verification_algorithms.supported_schemes()
    }
}
