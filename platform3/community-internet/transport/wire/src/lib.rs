// SPDX-License-Identifier: GPL-3.0-only

#[cfg(feature = "lab-diagnosis")]
mod diagnosis;
#[cfg(feature = "lab-diagnosis")]
mod lab_forward;
mod forward;
mod framing;
mod status;

use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::fmt;
use std::io::Cursor;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Duration;

#[cfg(feature = "lab-diagnosis")]
pub use diagnosis::{check_lab_variant, lab_variant, LabPath, LabPathPhase, LabShutdownStage};
pub use forward::forward;
pub use status::{emit, emit_audit_unhealthy, flush_status};

pub const TUNNEL_VERSION: u8 = 1;
pub const CORE_VERSION: u8 = 1;
pub const MIN_QUIC_DATAGRAM: usize = framing::ENVELOPE_SIZE + framing::FRAGMENT_BYTES;
/// Byte budget for Quinn's outgoing datagram FIFO.
pub const QUINN_TX_BUFFER_BYTES: usize = 1152;

const CONTROL_LIMIT: usize = 4096;
const CONTROL_DEADLINE: Duration = Duration::from_secs(5);

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub tunnel_version: u8,
    pub core_version: u8,
    pub generation: u8,
    pub role: u8,
    pub token: [u8; 32],
    pub resume: Option<[u8; 32]>,
}

impl Request {
    pub fn player(token: [u8; 32], resume: Option<[u8; 32]>) -> Self {
        Self { tunnel_version: TUNNEL_VERSION, core_version: CORE_VERSION, generation: 2, role: 1, token, resume }
    }

    pub fn compatible(&self) -> bool {
        (self.tunnel_version, self.core_version, self.generation, self.role)
            == (TUNNEL_VERSION, CORE_VERSION, 2, 1)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Reply {
    Ready {
        resume: [u8; 32],
        relay_passphrase: String,
    },
    Refused {
        reason: Failure,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Failure {
    InviteInvalid,
    InviteExpired,
    ServerKeyMismatch,
    ServerUnreachable,
    ServerFull,
    VersionMismatch,
    RelayDown,
    LocalPortInUse,
    NetworkLost,
    InviteRevoked,
    HandoffRefused,
    Configuration,
    AuditUnhealthy,
}

impl Failure {
    pub fn message(self) -> &'static str {
        match self {
            Self::InviteInvalid | Self::InviteExpired => {
                "This invite is invalid or has expired. Ask the host for a new one."
            }
            Self::ServerKeyMismatch => {
                "This server's identity does not match your invite. Check with the host and get a fresh invite."
            }
            Self::ServerUnreachable => {
                "Couldn't reach the community server. Check your connection or ask the host whether it's available."
            }
            Self::ServerFull => "This session is full. Try again after someone leaves.",
            Self::VersionMismatch => {
                "Your multiplayer version doesn't match the server. Update to the same version as the host."
            }
            Self::RelayDown => {
                "The community server answered, but its game relay isn't responding. Ask the host to restart or check it."
            }
            Self::LocalPortInUse => {
                "Multiplayer couldn't open its local port. Close the other helper, then try Join again."
            }
            Self::NetworkLost => "Connection lost. Trying to reconnect…",
            Self::InviteRevoked => "The host ended access for this invite. Contact the host for a new one.",
            Self::HandoffRefused => {
                "Multiplayer couldn't start safely. Offline play is still available if its sandbox is ready."
            }
            Self::Configuration => "Multiplayer configuration is invalid or unavailable.",
            Self::AuditUnhealthy => "The community server's audit is unavailable. Contact the host.",
        }
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for Failure {}

/// One big-endian length and one JSON value. The first byte may arrive at any time (e.g.
/// terminal refusal after Ready); the caller supplies an outer timeout for admission reads.
pub async fn read_control<T: DeserializeOwned>(recv: &mut quinn::RecvStream) -> Result<T, Failure> {
    let mut size = [0; 4];
    recv.read_exact(&mut size[..1]).await.map_err(|_| Failure::NetworkLost)?;
    let result = tokio::time::timeout(CONTROL_DEADLINE, async {
        recv.read_exact(&mut size[1..]).await.map_err(|_| Failure::NetworkLost)?;
        let len = u32::from_be_bytes(size) as usize;
        if !(1..=CONTROL_LIMIT).contains(&len) {
            return Err(Failure::HandoffRefused);
        }
        let mut body = [0; CONTROL_LIMIT];
        recv.read_exact(&mut body[..len]).await.map_err(|_| Failure::NetworkLost)?;
        serde_json::from_slice(&body[..len]).map_err(|_| Failure::HandoffRefused)
    })
    .await
    .unwrap_or(Err(Failure::NetworkLost));
    if result.is_err() {
        let _ = recv.stop(0u8.into());
    }
    result
}

pub async fn write_control<T: Serialize>(send: &mut quinn::SendStream, value: &T) -> Result<(), Failure> {
    let mut frame = [0; 4 + CONTROL_LIMIT];
    let mut body = Cursor::new(&mut frame[4..]);
    serde_json::to_writer(&mut body, value).map_err(|_| Failure::HandoffRefused)?;
    let len = body.position() as usize;
    frame[..4].copy_from_slice(&(len as u32).to_be_bytes());
    if !matches!(tokio::time::timeout(CONTROL_DEADLINE, send.write_all(&frame[..4 + len])).await, Ok(Ok(()))) {
        let _ = send.reset(0u8.into());
        return Err(Failure::NetworkLost);
    }
    Ok(())
}

#[derive(Default)]
pub struct Metrics {
    stages: Mutex<[Counters; 2]>,
    generations: AtomicU64,
}

impl Metrics {
    pub fn record_resume_discards(&self, count: u64) {
        self.stages.lock().unwrap()[0].discard(Discard::Resume, count);
    }

    /// Successful socket writes, not evidence of upstream receipt or relay membership.
    pub fn udp_datagrams_sent(&self) -> u64 {
        self.stages.lock().unwrap()[1].tx_datagrams
    }

    /// UDP input, complete datagrams handed to Quinn, and application-side expiry drops.
    pub fn outbound_counts(&self) -> (u64, u64, u64) {
        let outbound = &self.stages.lock().unwrap()[0];
        (outbound.rx_datagrams, outbound.tx_datagrams, outbound.drop_expired)
    }

    /// Open a forwarding lifetime after admission. A resumed peer keeps its counters,
    /// but owes a new terminal snapshot for the new forwarding lifetime.
    pub fn ready(&self, peer: u64, resumed: bool) -> CounterScope<'_> {
        let generation = self.generations.fetch_add(1, Ordering::Relaxed) + 1;
        emit(serde_json::json!({"event": "ready", "peer": peer, "generation": generation, "resumed": resumed}));
        CounterScope { metrics: self, peer, generation }
    }
}

pub struct CounterScope<'a> {
    metrics: &'a Metrics,
    peer: u64,
    generation: u64,
}

impl CounterScope<'_> {
    pub fn periodic(&self) {
        status::emit_counters(self, false);
    }

    /// Snapshot both directions after the forwarder and its queues have been dropped.
    pub fn finish(self) {
        status::emit_counters(&self, true);
    }
}

#[derive(Clone, Copy, Default, Serialize)]
struct Counters {
    rx_datagrams: u64,
    tx_datagrams: u64,
    drop_full: u64,
    drop_expired: u64,
    drop_invalid: u64,
    drop_transport: u64,
    queue_high_water_datagrams: usize,
    queue_high_water_bytes: usize,
    rx_fragments: u64,
    tx_fragments: u64,
    drop_rate: u64,
    drop_truncated: u64,
    drop_core: u64,
    drop_fragment_invalid: u64,
    drop_resume_discard: u64,
    drop_fragment_duplicate: u64,
    drop_fragment_stale: u64,
    drop_fragment_full: u64,
    drop_fragment_expired: u64,
    drop_quinn: u64,
    drop_udp: u64,
    drop_closed: u64,
}

#[derive(Clone, Copy)]
enum Discard {
    Full,
    Expired,
    Rate,
    Truncated,
    Resume,
    Core,
    FragmentInvalid,
    FragmentDuplicate,
    FragmentStale,
    FragmentFull,
    FragmentExpired,
    Quinn,
    Udp,
    Closed,
}

impl Counters {
    fn discard(&mut self, reason: Discard, n: u64) {
        use Discard::*;
        let (total, detail) = match reason {
            Full => (&mut self.drop_full, None),
            Expired => (&mut self.drop_expired, None),
            Rate => (&mut self.drop_full, Some(&mut self.drop_rate)),
            Resume => (&mut self.drop_expired, Some(&mut self.drop_resume_discard)),
            Truncated => (&mut self.drop_invalid, Some(&mut self.drop_truncated)),
            Core => (&mut self.drop_invalid, Some(&mut self.drop_core)),
            FragmentInvalid => (&mut self.drop_invalid, Some(&mut self.drop_fragment_invalid)),
            FragmentDuplicate => (&mut self.drop_invalid, Some(&mut self.drop_fragment_duplicate)),
            FragmentStale => (&mut self.drop_invalid, Some(&mut self.drop_fragment_stale)),
            FragmentFull => (&mut self.drop_full, Some(&mut self.drop_fragment_full)),
            FragmentExpired => (&mut self.drop_expired, Some(&mut self.drop_fragment_expired)),
            Quinn => (&mut self.drop_transport, Some(&mut self.drop_quinn)),
            Udp => (&mut self.drop_transport, Some(&mut self.drop_udp)),
            Closed => (&mut self.drop_transport, Some(&mut self.drop_closed)),
        };
        *total = total.saturating_add(n);
        if let Some(detail) = detail {
            *detail = detail.saturating_add(n);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn admission_requires_all_version_coordinates() {
        let mut request = Request {
            tunnel_version: 1, core_version: 1, generation: 2, role: 1,
            token: [0; 32], resume: None,
        };
        for (tunnel, core, generation, role) in [(2, 1, 2, 1), (1, 2, 2, 1), (1, 1, 1, 1), (1, 1, 2, 2)] {
            (request.tunnel_version, request.core_version, request.generation, request.role)
                = (tunnel, core, generation, role);
            assert!(!request.compatible());
        }
        request.role = 1;
        assert!(request.compatible());
    }

    #[test]
    fn control_rejects_extra_and_duplicate_fields() {
        assert!(serde_json::from_str::<Reply>(r#"{"refused":{"reason":"server_full"}}"#).is_ok());
        assert!(serde_json::from_str::<Reply>(r#"{"refused":{"reason":"server_full","extra":true}}"#).is_err());
        assert!(serde_json::from_str::<Reply>(r#"{"refused":{"reason":"server_full","reason":"network_lost"}}"#).is_err());
    }
}
