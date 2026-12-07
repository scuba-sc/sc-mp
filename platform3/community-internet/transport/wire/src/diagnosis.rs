// SPDX-License-Identifier: GPL-3.0-only

use std::{
    sync::{atomic::{AtomicU64, Ordering}, LazyLock, Mutex},
    time::Instant,
};

use quinn::{Connection, Side};
use serde::Serialize;
use serde_json::json;

use crate::{emit, Failure};

const VARIANTS: &[&str] = &[
    "baseline", "buffer32", "newreno", "bbr", "iw32", "deadline1rtt", "deadline4rtt",
    "latest", "chat-stream", "stop-probe",
];

static VARIANT: LazyLock<Result<&'static str, Failure>> = LazyLock::new(|| {
    let Some(value) = std::env::var_os("ROUTE_B_LAB_VARIANT") else { return Ok("off") };
    if value.is_empty() {
        return Ok("off");
    }
    let value = value.to_str().ok_or(Failure::Configuration)?;
    VARIANTS.iter().copied().find(|&variant| variant == value).ok_or(Failure::Configuration)
});

/// Freeze and validate the process's variant before doing any link work.
pub fn check_lab_variant() -> Result<(), Failure> {
    (*VARIANT).map(|_| ())
}

/// The frozen variant name, or `off` when the setting is absent or empty.
pub fn lab_variant() -> &'static str {
    (*VARIANT).expect("invalid ROUTE_B_LAB_VARIANT")
}

// Quinn's stable_id is an allocation address in the pinned version. Use it
// only for an in-process lookup; report the opaque epoch instead.
static EPOCHS: Mutex<Vec<(usize, u64)>> = Mutex::new(Vec::new());
static NEXT_EPOCH: AtomicU64 = AtomicU64::new(1);
static CLOCK: LazyLock<Instant> = LazyLock::new(Instant::now);

pub(crate) fn connection_epoch(conn: &Connection) -> Option<u64> {
    let id = conn.stable_id();
    EPOCHS.lock().unwrap().iter().find_map(|&(key, epoch)| (key == id).then_some(epoch))
}

fn monotonic_us() -> u64 {
    CLOCK.elapsed().as_micros() as u64
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LabPathPhase {
    Periodic,
    Final,
    BeforeClose,
    AfterWait,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LabShutdownStage {
    Begin,
    Wait,
    End,
}

/// Registers a live connection for lab-only diagnostics until its forwarding stops.
pub struct LabPath<'a> {
    conn: &'a Connection,
    connection: u64,
    peer: u64,
    side: &'static str,
    variant: &'static str,
}

impl<'a> LabPath<'a> {
    pub fn new(conn: &'a Connection, peer: u64) -> Option<Self> {
        let variant = lab_variant();
        if variant == "off" {
            return None;
        }
        LazyLock::force(&CLOCK);
        let connection = NEXT_EPOCH.fetch_add(1, Ordering::Relaxed);
        EPOCHS.lock().unwrap().push((conn.stable_id(), connection));
        let side = match conn.side() {
            Side::Client => "player",
            Side::Server => "gateway",
        };
        Some(Self { conn, connection, peer, side, variant })
    }

    pub fn sample(&self, phase: LabPathPhase) {
        let at = monotonic_us();
        let stats = self.conn.stats();
        let controller = self.conn.congestion_state();
        let metrics = controller.metrics();
        emit(json!({
            "event": "lab_quic_path",
            "side": self.side,
            "variant": self.variant,
            "connection": self.connection,
            "peer": self.peer,
            "phase": phase,
            "monotonic_us": at,
            "rtt_us": stats.path.rtt.as_micros() as u64,
            "min_rtt_us": stats.path.min_rtt.as_micros() as u64,
            "cwnd_bytes": stats.path.cwnd,
            "lost_packets": stats.path.lost_packets,
            "lost_bytes": stats.path.lost_bytes,
            "congestion_events": stats.path.congestion_events,
            "quic_packets_sent": stats.path.sent_packets,
            // No QUIC packet receive count is exposed; UDP datagrams are not QUIC packets.
            "udp_datagrams_sent": stats.udp_tx.datagrams,
            "udp_datagrams_received": stats.udp_rx.datagrams,
            "udp_bytes_sent": stats.udp_tx.bytes,
            "udp_bytes_received": stats.udp_rx.bytes,
            "mtu_bytes": stats.path.current_mtu,
            "datagram_max_bytes": self.conn.max_datagram_size(),
            "datagram_send_buffer_available_bytes": self.conn.datagram_send_buffer_space(),
            "initial_window_bytes": controller.initial_window(),
            "ssthresh_bytes": metrics.ssthresh,
            // Controller-reported metric, not Quinn's internal packet pacer.
            "controller_pacing_rate_bps": metrics.pacing_rate,
        }));
    }

    pub fn player_shutdown(&self, stage: LabShutdownStage) {
        emit(json!({
            "event": "lab_player_shutdown",
            "side": self.side,
            "variant": self.variant,
            "connection": self.connection,
            "peer": self.peer,
            "stage": stage,
            "monotonic_us": monotonic_us(),
        }));
    }
}

impl Drop for LabPath<'_> {
    fn drop(&mut self) {
        EPOCHS.lock().unwrap().retain(|&(_, epoch)| epoch != self.connection);
    }
}
