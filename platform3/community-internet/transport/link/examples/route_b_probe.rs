// SPDX-License-Identifier: GPL-3.0-only
// Test-only certificate generation and incompatible control messages. Uses no system trust store.
use quinn::crypto::rustls::QuicClientConfig;
use route_b_wire::{Failure, Reply, Request, read_control, write_control};
use rustls::{ClientConfig, RootCertStore, pki_types::CertificateDer};
use sha2::{Digest, Sha256};
use std::{error::Error, fs, net::SocketAddr, path::Path, sync::Arc, time::Duration};

const SERVER_NAME: &str = "route-b.test";
const ALPN: &[u8] = b"sco-route-b/1";

fn identity(dir: &Path) -> Result<(), Box<dyn Error>> {
    let rcgen::CertifiedKey { cert, key_pair } =
        rcgen::generate_simple_self_signed(vec![SERVER_NAME.to_owned()])?;
    fs::write(dir.join("certificate.pem"), cert.pem())?;
    fs::write(dir.join("certificate.der"), cert.der())?;
    fs::write(dir.join("private-key.pem"), key_pair.serialize_pem())?;
    println!("{}", hex::encode(Sha256::digest(key_pair.public_key_der())));
    Ok(())
}

#[derive(serde::Deserialize)]
struct Invite {
    gateway: SocketAddr,
    token: String,
}

async fn incompatible(dir: &Path, invite: &Path) -> Result<(), Box<dyn Error>> {
    let invite: Invite = serde_json::from_slice(&fs::read(invite)?)?;
    if !invite.gateway.ip().is_loopback() || !invite.gateway.is_ipv4() {
        return Err("probe target must be IPv4 loopback".into());
    }
    let token: [u8; 32] = hex::decode(invite.token)?.try_into().map_err(|_| "token length")?;
    let mut roots = RootCertStore::empty();
    roots.add(CertificateDer::from(fs::read(dir.join("certificate.der"))?))?;
    let mut config = ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_root_certificates(roots)
        .with_no_client_auth();
    config.alpn_protocols.push(ALPN.to_vec());
    let mut endpoint = quinn::Endpoint::client("127.0.0.1:0".parse()?)?;
    endpoint.set_default_client_config(quinn::ClientConfig::new(Arc::new(QuicClientConfig::try_from(config)?)));

    for (tunnel_version, core_version, generation, role) in [(2, 1, 2, 1), (1, 2, 2, 1), (1, 1, 1, 1), (1, 1, 2, 2)] {
        let connection = endpoint.connect(invite.gateway, SERVER_NAME)?.await?;
        let (mut send, mut receive) = connection.open_bi().await?;
        let request = Request { tunnel_version, core_version, generation, role, token, resume: None };
        write_control(&mut send, &request).await?;
        send.finish()?;
        if !matches!(read_control::<Reply>(&mut receive).await?, Reply::Refused { reason: Failure::VersionMismatch }) {
            return Err("expected explicit version mismatch".into());
        }
        connection.close(0_u32.into(), b"fixture done");
    }
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let result = match args.as_slice() {
        [mode, dir] if mode == "identity" => identity(Path::new(dir)),
        [mode, dir, invite] if mode == "incompatible" => {
            match tokio::time::timeout(Duration::from_secs(8), incompatible(Path::new(dir), Path::new(invite))).await {
                Ok(result) => result,
                Err(_) => Err("control probe timed out".into()),
            }
        }
        _ => Err("invalid probe arguments".into()),
    };
    if result.is_err() {
        eprintln!("Route B control probe failed");
        std::process::exit(1);
    }
}
