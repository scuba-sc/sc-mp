// SPDX-License-Identifier: GPL-3.0-only
use std::{path::Path, sync::{Arc, atomic::{AtomicBool, Ordering}}, time::Duration};

use quinn::crypto::rustls::{QuicClientConfig, QuicServerConfig};
use route_b_wire::{Failure, QUINN_TX_BUFFER_BYTES};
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
const INITIAL_WINDOW_BYTES: u64 = 12_000;
pub(crate) const HANDSHAKE_BUDGET: Duration = Duration::from_secs(4);
const INITIAL_RTT: Duration = Duration::from_millis(175);

fn datagram_controller() -> Arc<quinn::congestion::BbrConfig> {
    let mut bbr = quinn::congestion::BbrConfig::default();
    bbr.initial_window(INITIAL_WINDOW_BYTES);
    Arc::new(bbr)
}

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
        .datagram_send_buffer_size(QUINN_TX_BUFFER_BYTES);
    #[cfg(feature = "lab-diagnosis")]
    if route_b_wire::lab_variant() != "off" {
        // Keep the diagnostic arms anchored to the original Cubic baseline.
        apply_lab_transport(&mut config);
        return Arc::new(config);
    }
    // The measured jitter path repeatedly drove Cubic to its minimum window.
    // Use Quinn's delivery-model controller and packet pacer, not a deeper FIFO.
    let mut ack = quinn::AckFrequencyConfig::default();
    ack.ack_eliciting_threshold(7u32.into())
        .reordering_threshold(7u32.into());
    config
        // Before any RTT sample, Quinn's PTO starts at 3 * INITIAL_RTT and doubles.
        // The 0.525, 1.575 and 3.675 s probe slots leave a probe after a short link
        // startup blackout, without sending the first retry before a shaped Initial can drain.
        .initial_rtt(INITIAL_RTT)
        // Delay variation can reorder more than three packets on the busy fan-out path.
        // Avoid a reverse-leg ACK for every reordered packet; the ACK delay remains bounded.
        .packet_threshold(8)
        .ack_frequency_config(Some(ack))
        .congestion_controller_factory(datagram_controller());
    Arc::new(config)
}

#[cfg(feature = "lab-diagnosis")]
fn apply_lab_transport(config: &mut quinn::TransportConfig) {
    use quinn::congestion::{CubicConfig, NewRenoConfig};

    match route_b_wire::lab_variant() {
        "buffer32" => {
            config.datagram_send_buffer_size(32 * QUINN_TX_BUFFER_BYTES);
        }
        "newreno" => {
            let mut controller = NewRenoConfig::default();
            controller.initial_window(INITIAL_WINDOW_BYTES);
            config.congestion_controller_factory(Arc::new(controller));
        }
        "bbr" => {
            config.congestion_controller_factory(datagram_controller());
        }
        "iw32" => {
            let mut controller = CubicConfig::default();
            controller.initial_window(38_400);
            config.congestion_controller_factory(Arc::new(controller));
        }
        "chat-stream" => {
            config.max_concurrent_uni_streams(1u32.into());
        }
        _ => {}
    }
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
    server_config(chain, key)
}

fn server_config(
    chain: Vec<CertificateDer<'static>>,
    key: PrivateKeyDer<'static>,
) -> Result<quinn::ServerConfig, Failure> {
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

#[cfg(test)]
pub(crate) fn test_server_config(name: &str) -> (quinn::ServerConfig, [u8; 32]) {
    use rustls::pki_types::PrivatePkcs8KeyDer;
    let rcgen::CertifiedKey { cert, key_pair } =
        rcgen::generate_simple_self_signed(vec![name.to_owned()]).unwrap();
    let pin = Sha256::digest(key_pair.public_key_der()).into();
    let key = PrivatePkcs8KeyDer::from(key_pair.serialize_der()).into();
    (server_config(vec![cert.der().clone()], key).unwrap(), pin)
}

#[cfg(test)]
pub(crate) fn test_server(name: &str) -> (quinn::Endpoint, [u8; 32]) {
    let (config, pin) = test_server_config(name);
    (quinn::Endpoint::server(config, "127.0.0.1:0".parse().unwrap()).unwrap(), pin)
}

#[cfg(test)]
mod tests {
    use super::*;
    use route_b_wire::{Metrics, forward};
    use quinn::congestion::{Controller, ControllerFactory};
    use std::{any::Any, sync::atomic::AtomicU64, time::Instant as StdInstant};
    use tokio::time::{Instant, sleep, timeout, timeout_at};

    #[derive(Clone)]
    struct TestWindow(Arc<AtomicU64>);

    impl TestWindow {
        const OPEN: u64 = 64 * 1024;
    }

    impl ControllerFactory for TestWindow {
        fn build(self: Arc<Self>, _: StdInstant, _: u16) -> Box<dyn Controller> {
            Box::new((*self).clone())
        }
    }

    impl Controller for TestWindow {
        fn on_congestion_event(&mut self, _: StdInstant, _: StdInstant, _: bool, _: u64) {}
        fn on_mtu_update(&mut self, _: u16) {}
        fn window(&self) -> u64 { self.0.load(Ordering::Acquire) }
        fn clone_box(&self) -> Box<dyn Controller> { Box::new(self.clone()) }
        fn initial_window(&self) -> u64 { Self::OPEN }
        fn into_any(self: Box<Self>) -> Box<dyn Any> { self }
    }

    #[tokio::test]
    async fn pinned_loopback_negotiates_the_realtime_path_in_both_directions() {
        const NAME: &str = "route-b.test";
        let (server, pin) = test_server(NAME);
        let client = quinn::Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
        let config = player_config(pin, Arc::new(AtomicBool::new(false))).unwrap();
        let (player, gateway) = timeout(Duration::from_secs(3), async {
            tokio::join!(
                async { client.connect_with(config, server.local_addr().unwrap(), NAME).unwrap().await.unwrap() },
                async { server.accept().await.unwrap().await.unwrap() },
            )
        }).await.expect("pinned QUIC handshake");
        for conn in [&player, &gateway] {
            let controller = conn.congestion_state();
            assert!(controller.into_any().is::<quinn::congestion::Bbr>());
            // Still enough room for a maximum Route B fragment, not two such fragments.
            let empty = conn.datagram_send_buffer_space();
            assert!((route_b_wire::MIN_QUIC_DATAGRAM..=QUINN_TX_BUFFER_BYTES).contains(&empty));
        }
    }

    #[tokio::test]
    async fn reopening_a_stalled_path_releases_at_most_one_late_fragment() {
        const NAME: &str = "route-b.test";
        let (server, pin) = test_server(NAME);
        let client = quinn::Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
        let window = TestWindow(Arc::new(AtomicU64::new(TestWindow::OPEN)));
        let mut config = player_config(pin, Arc::new(AtomicBool::new(false))).unwrap();
        let mut params = transport(false);
        Arc::get_mut(&mut params).unwrap().congestion_controller_factory(Arc::new(window.clone()));
        config.transport_config(params);
        let (sending, receiving) = timeout(Duration::from_secs(3), async {
            tokio::join!(
                async { client.connect_with(config, server.local_addr().unwrap(), NAME).unwrap().await.unwrap() },
                async { server.accept().await.unwrap().await.unwrap() },
            )
        }).await.expect("pinned QUIC handshake");
        let core = crate::local_udp(0).unwrap();
        let proxy = crate::local_udp(0).unwrap();
        proxy.connect(core.local_addr().unwrap()).await.unwrap();
        core.connect(proxy.local_addr().unwrap()).await.unwrap();
        let metrics = Arc::new(Metrics::default());
        let pump = tokio::spawn({
            let metrics = Arc::clone(&metrics);
            let conn = sending.clone();
            async move { forward(&conn, &proxy, &metrics, Failure::HandoffRefused, None).await }
        });

        // Settle handshake ACKs first, then stop the real Quinn driver from dequeuing
        // application traffic. Each distinct Core datagram fits in a single fragment.
        sleep(Duration::from_millis(40)).await;
        let empty_space = sending.datagram_send_buffer_space();
        window.0.store(0, Ordering::Release);
        let mut frame = [0_u8; 1_000];
        frame[..6].copy_from_slice(b"SCON\x01\x06");
        frame[24..28].copy_from_slice(&956_u32.to_le_bytes());
        const COUNT: u64 = 4;
        for marker in 0..COUNT as u8 {
            frame[28] = marker;
            core.send(&frame).await.unwrap();
        }
        timeout(Duration::from_secs(2), async {
            while metrics.outbound_counts().2 < COUNT - 1 {
                sleep(Duration::from_millis(5)).await;
            }
        }).await.expect("the application queue must expire its retained datagrams");
        assert_eq!(metrics.outbound_counts(), (COUNT, 1, COUNT - 1));
        assert!(sending.datagram_send_buffer_space() < empty_space, "one old fragment remains in Quinn");

        // Open the path after the application deadline and wake the driver without a purge.
        // At most the one fragment already handed to Quinn can now escape.
        window.0.store(TestWindow::OPEN, Ordering::Release);
        let (mut wake, _) = sending.open_bi().await.unwrap();
        wake.write_all(b"wake").await.unwrap();
        wake.finish().unwrap();
        let mut late = 0;
        let mut saw_fresh = false;
        let mut deadline = Instant::now() + Duration::from_secs(2);
        const FRESH: u8 = 255;
        frame[28] = FRESH;
        core.send(&frame).await.unwrap();
        while let Ok(Ok(wire)) = timeout_at(deadline, receiving.read_datagram()).await {
            match wire[12 + 28] {
                FRESH => {
                    assert!(!saw_fresh, "application datagram was duplicated");
                    saw_fresh = true;
                    deadline = Instant::now() + Duration::from_millis(200);
                }
                marker => {
                    late += 1;
                    assert_eq!(marker, 0, "an application-expired fragment escaped");
                    assert!(late <= 1, "more than one stale Quinn fragment was released");
                }
            }
        }
        assert!(saw_fresh, "fresh datagram did not cross the restored path");
        assert_eq!(metrics.outbound_counts(), (COUNT + 1, 2, COUNT - 1));
        pump.abort();
    }
}
