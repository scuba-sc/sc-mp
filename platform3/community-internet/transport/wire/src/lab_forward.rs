// SPDX-License-Identifier: GPL-3.0-only
//! Isolated matched-lab observations and experimental stream framing. No payload, channel
//! table, peer identity, address, tag or connection allocation address is emitted.

use crate::{diagnosis::connection_epoch, framing::CORE_MAX, Counters, Failure};
use bytes::Bytes;
use quinn::{Connection, RecvStream, SendStream};
use serde::Serialize;
use serde_json::json;
use std::time::Duration;
use tokio::time::Instant;

const PERIOD: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Data {
    Other,
    Pose(u64, u32),
    Chat(u64),
}

fn le16(s: &[u8]) -> Option<u16> {
    Some(u16::from_le_bytes(s.get(..2)?.try_into().ok()?))
}

fn le64(s: &[u8]) -> Option<u64> {
    Some(u64::from_le_bytes(s.get(..8)?.try_into().ok()?))
}

#[derive(Default)]
struct Channels {
    pose: Option<u16>,
    chat: Option<u16>,
}

impl Channels {
    // `Core` remains the sole authority on MACs, channels and messages. This observer uses only
    // the fixed loopback relay's outgoing control data (or its QUIC-authenticated copy). The
    // fixture registers these two exact channels before Join, so the initial SYNC channel table
    // fits even if the peer list at its end spans units. Unknown channels remain opaque.
    fn classify(&mut self, frame: &[u8], from_host: bool) -> Data {
        if frame[5] != 6 {
            return Data::Other;
        }
        let ch = le16(&frame[6..]).unwrap();
        let body = &frame[28..frame.len() - 16];
        if body.len() < 12 || body[0] > 3 || body[1..4] != [0; 3] {
            return Data::Other;
        }
        if ch == 0 && from_host && le64(&frame[8..]) == Some(1) && le64(&body[4..]) == Some(1)
            && body[0] == 1 && body.len() >= 29 && body[24..28] == [0; 4]
        {
            self.observe_table(&body[28..]);
        }
        if Some(ch) == self.pose && body[0] == 0 && body.len() >= 20 && matches!(body[12], 1 | 2) {
            let seq = u32::from_le_bytes(body[16..20].try_into().unwrap());
            return Data::Pose(le64(&body[4..]).unwrap(), seq);
        }
        if Some(ch) == self.chat && body[0] == 1 && body.len() > 28 {
            return Data::Chat(le64(&body[12..]).unwrap());
        }
        Data::Other
    }

    fn observe_table(&mut self, msg: &[u8]) -> Option<()> {
        let (&kind, mut body) = msg.split_first()?;
        let count = match kind {
            1 => {
                let count = le16(body)?;
                body = &body[2..];
                count
            }
            2 => 1,
            _ => return None,
        };
        let mut pose = self.pose;
        let mut chat = self.chat;
        for _ in 0..count {
            let id = le16(body)?;
            let len = le16(body.get(2..)?)? as usize;
            let name = body.get(4..4 + len)?;
            if !(1..=255).contains(&id) {
                return None;
            }
            match name {
                b"multiplayer.pose" => pose = Some(id),
                b"multiplayer.chat" => chat = Some(id),
                _ => (),
            }
            body = &body[4 + len..];
        }
        self.pose = pose;
        self.chat = chat;
        Some(())
    }
}

/// Unit sequences are per Core link/channel/direction. The pinned Core send window is 64 units;
/// 128 observed slots cover retries while allowing for reordering. Retries outside the observer
/// window are reported separately rather than silently treated as first or repeated units.
#[derive(Default)]
struct ChatSequences {
    newest: u64,
    bits: u128,
    attempts: u64,
    repeated: u64,
    below_window: u64,
}

impl ChatSequences {
    fn observe(&mut self, unit: u64) {
        self.attempts += 1;
        if unit > self.newest {
            let shift = unit - self.newest;
            self.bits = if shift < 128 { self.bits << shift } else { 0 };
            self.newest = unit;
        }
        let distance = self.newest - unit;
        if distance >= 128 {
            self.below_window += 1;
        } else {
            let bit = 1u128 << distance;
            self.repeated += u64::from(self.bits & bit != 0);
            self.bits |= bit;
        }
    }
}

#[derive(Default, Serialize)]
pub(super) struct Sizes {
    max: usize,
    bytes: u64,
    up_to_128: u64,
    up_to_512: u64,
    up_to_1024: u64,
    above_1024: u64,
}

impl Sizes {
    pub(super) fn add(&mut self, n: usize) {
        self.max = self.max.max(n);
        self.bytes += n as u64;
        *match n {
            ..=128 => &mut self.up_to_128,
            129..=512 => &mut self.up_to_512,
            513..=1024 => &mut self.up_to_1024,
            _ => &mut self.above_1024,
        } += 1;
    }
}

pub(super) struct LabForward {
    connection: Option<u64>,
    gateway: bool,
    started: Instant,
    next: Instant,
    channels: Channels,
    chat: ChatSequences,
    blocked_start: Option<Instant>,
    blocked: Duration,
    blocked_pumps: u64,
    quinn_fifo_high_bytes: usize,
    datagram_max_min: Option<usize>,
    oversized_fragments: u64,
    pub(super) pose_inputs: u64,
    pub(super) coalesced: u64,
    pub(super) chat_stream_sent: u64,
    pub(super) chat_stream_received: u64,
    pub(super) udp_input: Sizes,
    pub(super) udp_output: Sizes,
    pub(super) fragment_input: Sizes,
    pub(super) fragment_handed: Sizes,
}

impl LabForward {
    pub(super) fn new(conn: &Connection, gateway: bool, now: Instant) -> Self {
        Self {
            connection: connection_epoch(conn), gateway, started: now, next: now + PERIOD,
            channels: Channels::default(), chat: ChatSequences::default(),
            blocked_start: None, blocked: Duration::ZERO, blocked_pumps: 0,
            quinn_fifo_high_bytes: 0, datagram_max_min: None, oversized_fragments: 0,
            pose_inputs: 0, coalesced: 0, chat_stream_sent: 0, chat_stream_received: 0,
            udp_input: Sizes::default(), udp_output: Sizes::default(),
            fragment_input: Sizes::default(), fragment_handed: Sizes::default(),
        }
    }

    pub(super) fn inspect(&mut self, frame: &[u8], outbound: bool) -> Data {
        let data = self.channels.classify(frame, self.gateway == outbound);
        if outbound {
            match data {
                Data::Pose(_, _) => self.pose_inputs += 1,
                Data::Chat(unit) => self.chat.observe(unit),
                Data::Other => (),
            }
        }
        data
    }

    pub(super) fn pump(&mut self, now: Instant, used: usize, blocked: bool) {
        self.quinn_fifo_high_bytes = self.quinn_fifo_high_bytes.max(used);
        if blocked {
            self.blocked_pumps += 1;
            self.blocked_start.get_or_insert(now);
        } else if let Some(start) = self.blocked_start.take() {
            self.blocked += now - start;
        }
    }

    pub(super) fn attempt(&mut self, conn: &Connection, bytes: usize) {
        if let Some(max) = conn.max_datagram_size() {
            self.datagram_max_min = Some(self.datagram_max_min.map_or(max, |old| old.min(max)));
            self.oversized_fragments += u64::from(bytes > max);
        }
    }

    pub(super) fn deadline(&self) -> Instant {
        self.next
    }

    pub(super) fn sample(&mut self, now: Instant, freshness: Duration, depth: [usize; 5], counters: &[Counters; 2], final_sample: bool) {
        if !final_sample && now < self.next {
            return;
        }
        self.next = now + PERIOD;
        let blocked = self.blocked + self.blocked_start.map_or(Duration::ZERO, |t| now - t);
        crate::emit(json!({
            "event": "lab_forward", "connection": self.connection,
            "phase": if final_sample { "final" } else { "sample" },
            "elapsed_ms": (now - self.started).as_millis() as u64, "freshness_ms": freshness.as_millis() as u64,
            "out_depth": depth[0], "out_bytes": depth[1], "in_depth": depth[2], "in_bytes": depth[3],
            "incomplete_fragments": depth[4], "quinn_fifo_high_bytes": self.quinn_fifo_high_bytes,
            "handoff_blocked_pumps": self.blocked_pumps, "handoff_blocked_us": blocked.as_micros() as u64,
            "attempted_datagram_max_min": self.datagram_max_min, "oversized_fragments": self.oversized_fragments,
            "pose_inputs": self.pose_inputs, "coalesced_poses": self.coalesced,
            "chat_attempts": self.chat.attempts, "chat_repeated_units": self.chat.repeated,
            "chat_units_below_observer_window": self.chat.below_window,
            "chat_stream_sent": self.chat_stream_sent, "chat_stream_received": self.chat_stream_received,
            "udp_input_size": self.udp_input, "udp_output_size": self.udp_output,
            "fragment_input_size": self.fragment_input, "fragment_handed_size": self.fragment_handed,
            "udp_to_quic": counters[0], "quic_to_udp": counters[1],
        }));
    }
}

pub(super) struct ChatReader {
    stream: Option<RecvStream>,
    bytes: [u8; CORE_MAX + 2],
    read: usize,
}

impl Default for ChatReader {
    fn default() -> Self {
        Self { stream: None, bytes: [0; CORE_MAX + 2], read: 0 }
    }
}

impl ChatReader {
    pub(super) async fn read(&mut self, conn: &Connection) -> Result<Bytes, Failure> {
        if self.stream.is_none() {
            self.stream = Some(conn.accept_uni().await.map_err(|_| Failure::NetworkLost)?);
        }
        let stream = self.stream.as_mut().unwrap();
        loop {
            let end = if self.read < 2 {
                2
            } else {
                let n = u16::from_be_bytes([self.bytes[0], self.bytes[1]]) as usize;
                if !(28..=CORE_MAX).contains(&n) {
                    return Err(Failure::VersionMismatch);
                }
                n + 2
            };
            if self.read == end {
                self.read = 0;
                return Ok(Bytes::copy_from_slice(&self.bytes[2..end]));
            }
            let n = stream.read(&mut self.bytes[self.read..end]).await.map_err(|_| Failure::NetworkLost)?
                .ok_or(Failure::NetworkLost)?;
            self.read += n;
        }
    }
}

pub(super) async fn write_chat(stream: &mut Option<SendStream>, conn: &Connection, wire: &[u8]) -> Result<usize, Failure> {
    if stream.is_none() {
        *stream = Some(conn.open_uni().await.map_err(|_| Failure::NetworkLost)?);
    }
    stream.as_mut().unwrap().write(wire).await.map_err(|_| Failure::NetworkLost)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn learns_only_relay_announced_chat_and_counts_wire_retries() {
        let mut c = Channels::default();
        let mut frame = vec![0; 28 + 28];
        frame[5] = 6;
        frame[8] = 1;
        frame[28] = 1;
        frame[32] = 1;
        frame.extend_from_slice(b"\x01\x01\x00\x07\x00\x10\x00multiplayer.chat");
        frame.extend_from_slice(&[0; 16]);
        assert_eq!(c.classify(&frame, false), Data::Other);
        assert_eq!(c.chat, None);
        c.classify(&frame, true);
        assert_eq!(c.chat, Some(7));
        let mut chat = [0; 28 + 28 + 5 + 16];
        chat[5] = 6;
        chat[6] = 7;
        chat[28] = 1;
        chat[40] = 67;
        assert!(matches!(c.classify(&chat, false), Data::Chat(67)));
        chat[28] = 0;
        assert!(matches!(c.classify(&chat, false), Data::Other));
        let mut retries = ChatSequences::default();
        for n in [67, 68, 67, 8, 8, 196, 67] {
            retries.observe(n);
        }
        assert_eq!((retries.attempts, retries.repeated, retries.below_window), (7, 2, 1));
    }
}
