// SPDX-License-Identifier: GPL-3.0-only

use crate::framing::{
    latency_sensitive, valid_core, Encoded, Rate, Reassembly, CORE_MAX, FRESHNESS, GATEWAY_BURST,
    MAX_QUEUED, PLAYER_BURST,
};
use crate::{Counters, Discard, Failure, Metrics, MIN_QUIC_DATAGRAM};
use bytes::Bytes;
use quinn::{Connection, SendDatagramError, Side};
use std::collections::VecDeque;
use std::future::{pending, Future};
use std::io;
use std::time::Duration;
use tokio::net::UdpSocket;
use tokio::time::{sleep_until, Instant};

#[cfg(feature = "lab-diagnosis")]
use crate::{lab_forward::{write_chat, ChatReader, Data, LabForward}, lab_variant};

const MAX_QUEUED_BYTES: usize = 44_800;
const QUINN_POLL: Duration = Duration::from_millis(1);
const FULL_RELAY_QUEUE_GRACE: Duration = Duration::from_millis(4);

// Without independent per-path kernel queues, bias the portable gateway's
// existing one-fragment handoff toward reliable traffic. A pose budget uses
// at most half the path's current congestion window per observed RTT.
const PACE_GATEWAY_POSE: bool = !cfg!(target_os = "linux");

fn pose_spacing(rtt: Duration, cwnd: u64, size: usize) -> Duration {
    let packets = (cwnd / (2 * MIN_QUIC_DATAGRAM as u64)).max(1);
    let fragments = if size > crate::framing::FRAGMENT_BYTES { 2 } else { 1 };
    (rtt * fragments / packets.min(u64::from(u32::MAX)) as u32).clamp(QUINN_POLL, FRESHNESS)
}

struct Tx {
    remainder: Option<(Bytes, Instant)>,
    empty_space: usize,
    pose_after: Option<Instant>,
    pace_pose: bool,
    #[cfg(feature = "lab-diagnosis")]
    buffer32: bool,
}

impl Tx {
    fn new(conn: &Connection, production: bool) -> Result<Self, Failure> {
        let empty_space = conn.datagram_send_buffer_space();
        if empty_space < MIN_QUIC_DATAGRAM {
            return Err(Failure::VersionMismatch);
        }
        Ok(Self {
            remainder: None, empty_space, pose_after: None,
            pace_pose: production && PACE_GATEWAY_POSE && conn.side() == Side::Server,
            #[cfg(feature = "lab-diagnosis")]
            buffer32: lab_variant() == "buffer32",
        })
    }

    fn pump(
        &mut self, conn: &Connection, queue: &mut Queue<Encoded>, now: Instant, up: &mut Counters,
        #[cfg(feature = "lab-diagnosis")] mut lab: Option<&mut LabForward>,
    ) -> Result<Option<Instant>, Failure> {
        queue.expire(now, up);
        if self.remainder.as_ref().is_some_and(|(_, expires)| *expires <= now) {
            self.remainder = None;
            up.discard(Discard::Expired, 1);
        }
        #[cfg(feature = "lab-diagnosis")]
        if self.remainder.is_none() && queue.front().is_none() {
            if let Some(lab) = lab.as_deref_mut() {
                lab.pump(now, self.empty_space - conn.datagram_send_buffer_space(), false);
            }
        }
        while self.remainder.is_some() || queue.front().is_some() {
            let next = now + QUINN_POLL;
            // The ordinary lane only admits to an empty FIFO. The capacity experiment admits if
            // there is room, but still never evicts after handing an entry to Quinn.
            let available = conn.datagram_send_buffer_space();
            let blocked = available != self.empty_space;
            #[cfg(feature = "lab-diagnosis")]
            let blocked = if self.buffer32 {
                let size = self.remainder.as_ref().map_or_else(
                    || queue.front().unwrap().value.first.len(), |(bytes, _)| bytes.len(),
                );
                available < size
            } else {
                blocked
            };
            #[cfg(feature = "lab-diagnosis")]
            if let Some(lab) = lab.as_deref_mut() {
                lab.pump(now, self.empty_space - available, blocked);
            }
            if blocked {
                return Ok(Some(next));
            }
            let (fragment, rest, expires, pose_size) = match self.remainder.take() {
                Some((fragment, expires)) => (fragment, None, expires, None),
                None => {
                    let pose_deadline = self.pose_after.filter(|at| self.pace_pose && *at > now);
                    let item = if let Some(at) = pose_deadline {
                        match queue.pop_protected() {
                            Some(item) => item,
                            None => return Ok(Some(at.min(queue.front().unwrap().expires))),
                        }
                    } else {
                        queue.pop().unwrap()
                    };
                    let pose_size = (self.pace_pose && !item.protected).then_some(item.size);
                    (item.value.first, item.value.second, item.expires, pose_size)
                }
            };
            #[cfg(feature = "lab-diagnosis")]
            let wire_size = fragment.len();
            #[cfg(feature = "lab-diagnosis")]
            if let Some(lab) = lab.as_deref_mut() {
                lab.attempt(conn, wire_size);
            }
            match conn.send_datagram(fragment) {
                Ok(()) => {
                    if let Some(size) = pose_size {
                        let path = conn.stats().path;
                        self.pose_after = Some(now + pose_spacing(path.rtt, path.cwnd, size));
                    }
                    #[cfg(feature = "lab-diagnosis")]
                    if let Some(lab) = lab.as_deref_mut() {
                        lab.fragment_handed.add(wire_size);
                    }
                    up.tx_fragments = up.tx_fragments.saturating_add(1);
                    self.remainder = rest.map(|second| (second, expires));
                    if self.remainder.is_none() {
                        up.tx_datagrams = up.tx_datagrams.saturating_add(1);
                    }
                    return Ok((self.remainder.is_some() || queue.front().is_some()).then_some(next));
                }
                Err(SendDatagramError::TooLarge) => up.discard(Discard::Quinn, 1),
                Err(SendDatagramError::ConnectionLost(_)) => {
                    up.discard(Discard::Closed, 1);
                    return Err(Failure::NetworkLost);
                }
                Err(_) => {
                    up.discard(Discard::Quinn, 1);
                    return Err(Failure::VersionMismatch);
                }
            }
        }
        Ok(None)
    }
}

struct Timed<T> {
    value: T,
    size: usize,
    expires: Instant,
    protected: bool,
    #[cfg(feature = "lab-diagnosis")]
    pose: Option<(u64, u32)>,
}

struct Queue<T> {
    frames: VecDeque<Timed<T>>,
    bytes: usize,
    #[cfg(feature = "lab-diagnosis")]
    freshness: Duration,
}

impl<T> Queue<T> {
    fn new() -> Self {
        Self {
            frames: VecDeque::with_capacity(MAX_QUEUED), bytes: 0,
            #[cfg(feature = "lab-diagnosis")]
            freshness: FRESHNESS,
        }
    }

    fn front(&self) -> Option<&Timed<T>> {
        self.frames.front()
    }

    fn pop(&mut self) -> Option<Timed<T>> {
        let entry = self.frames.pop_front()?;
        self.bytes -= entry.size;
        Some(entry)
    }

    fn pop_protected(&mut self) -> Option<Timed<T>> {
        let index = self.frames.iter().position(|entry| entry.protected)?;
        let entry = self.frames.remove(index).unwrap();
        self.bytes -= entry.size;
        Some(entry)
    }

    fn expire(&mut self, now: Instant, counters: &mut Counters) {
        while self.front().is_some_and(|entry| entry.expires <= now) {
            let _ = self.pop();
            counters.discard(Discard::Expired, 1);
        }
    }

    #[cfg(feature = "lab-diagnosis")]
    fn coalesce(&mut self, source: u64, seq: u32) -> Option<bool> {
        let (i, old) = self.frames.iter().enumerate().find_map(|(i, frame)| {
            let (origin, old) = frame.pose?;
            (origin == source).then_some((i, old))
        })?;
        if seq <= old {
            return Some(false);
        }
        self.bytes -= self.frames.remove(i).unwrap().size;
        Some(true)
    }

    #[cfg(any(test, feature = "lab-diagnosis"))]
    fn push(&mut self, value: T, size: usize, now: Instant, counters: &mut Counters) {
        self.push_protected(value, size, now, counters, false);
    }

    fn push_protected(&mut self, value: T, size: usize, now: Instant, counters: &mut Counters, protected: bool) {
        self.expire(now, counters);
        while self.frames.len() == MAX_QUEUED || self.bytes + size > MAX_QUEUED_BYTES {
            counters.discard(Discard::Full, 1);
            // Fresh pose traffic must not evict a pending control or reliable frame. If all
            // entries are protected, keep the earliest pending units to unblock Core's streams.
            if self.front().is_some_and(|entry| !entry.protected) {
                self.pop();
            } else if let Some(i) = self.frames.iter().position(|entry| !entry.protected) {
                self.bytes -= self.frames.remove(i).unwrap().size;
            } else {
                return;
            }
        }
        self.insert(value, size, now);
        self.frames.back_mut().unwrap().protected = protected;
        self.high(counters);
    }

    fn insert(&mut self, value: T, size: usize, now: Instant) {
        #[cfg(feature = "lab-diagnosis")]
        let freshness = self.freshness;
        #[cfg(not(feature = "lab-diagnosis"))]
        let freshness = FRESHNESS;
        self.frames.push_back(Timed {
            value, size, expires: now + freshness, protected: false,
            #[cfg(feature = "lab-diagnosis")]
            pose: None,
        });
        self.bytes += size;
    }

    fn high(&self, counters: &mut Counters) {
        counters.queue_high_water_datagrams = counters.queue_high_water_datagrams.max(self.frames.len());
        counters.queue_high_water_bytes = counters.queue_high_water_bytes.max(self.bytes);
    }
}

struct Path<'a> {
    outbound: Queue<Encoded>,
    inbound: Queue<Bytes>,
    tx: Tx,
    fragments: Reassembly,
    metrics: &'a Metrics,
    #[cfg(feature = "lab-diagnosis")]
    lab: Option<Box<LabForward>>,
    #[cfg(feature = "lab-diagnosis")]
    chat: Option<Box<ChatPipe>>,
    #[cfg(feature = "lab-diagnosis")]
    latest: bool,
}

#[cfg(feature = "lab-diagnosis")]
struct ChatPipe {
    queue: Queue<Bytes>,
    read: ChatReader,
    send: Option<quinn::SendStream>,
    // Once a prefix was accepted, finish that record, not an invalid stream prefix followed by
    // another record. One partial record and the existing 8 KiB QUIC stream windows are bounded.
    partial: Option<Bytes>,
}

#[cfg(feature = "lab-diagnosis")]
impl ChatPipe {
    fn new() -> Self {
        Self { queue: Queue::new(), read: ChatReader::default(), send: None, partial: None }
    }

    fn sent(&mut self, n: usize) -> bool {
        let value = self.partial.take().unwrap_or_else(|| self.queue.pop().unwrap().value);
        if n == value.len() {
            true
        } else {
            self.partial = Some(value.slice(n..));
            false
        }
    }
}

#[cfg(feature = "lab-diagnosis")]
impl Path<'_> {
    fn depth(&self) -> [usize; 5] {
        let chat_depth = self.chat.as_ref().map_or(0, |chat| chat.queue.frames.len());
        let chat_bytes = self.chat.as_ref().map_or(0, |chat| chat.queue.bytes);
        [self.outbound.frames.len() + chat_depth, self.outbound.bytes + chat_bytes,
         self.inbound.frames.len(), self.inbound.bytes, self.fragments.len()]
    }

    fn send_chat_or_datagram(&mut self, data: Data, seq: u64, bytes: &[u8], now: Instant, up: &mut Counters) {
        let n = bytes.len();
        let pose = match (self.latest, data) {
            (true, Data::Pose(source, pose_seq)) => {
                self.outbound.expire(now, up);
                if let Some(replace) = self.outbound.coalesce(source, pose_seq) {
                    self.lab.as_mut().unwrap().coalesced += 1;
                    if !replace {
                        return;
                    }
                }
                Some((source, pose_seq))
            }
            _ => None,
        };
        if let Some(chat) = self.chat.as_mut() {
            self.outbound.expire(now, up);
            chat.queue.expire(now, up);
            while self.outbound.frames.len() + chat.queue.frames.len() >= MAX_QUEUED
                || self.outbound.bytes + chat.queue.bytes + n > MAX_QUEUED_BYTES
            {
                if self.outbound.front().map(|frame| frame.expires)
                    .is_some_and(|at| chat.queue.front().is_none_or(|frame| at <= frame.expires))
                {
                    self.outbound.pop();
                } else {
                    chat.queue.pop();
                }
                up.discard(Discard::Full, 1);
            }
            if matches!(data, Data::Chat(_)) {
                let mut wire = bytes::BytesMut::with_capacity(n + 2);
                wire.extend_from_slice(&(n as u16).to_be_bytes());
                wire.extend_from_slice(bytes);
                chat.queue.insert(wire.freeze(), n, now);
            } else {
                self.outbound.insert(Encoded::new(seq, bytes), n, now);
            }
            up.queue_high_water_datagrams = up.queue_high_water_datagrams.max(self.outbound.frames.len() + chat.queue.frames.len());
            up.queue_high_water_bytes = up.queue_high_water_bytes.max(self.outbound.bytes + chat.queue.bytes);
        } else {
            self.outbound.push(Encoded::new(seq, bytes), n, now, up);
            self.outbound.frames.back_mut().unwrap().pose = pose;
        }
    }
}

impl Drop for Path<'_> {
    fn drop(&mut self) {
        let mut stages = self.metrics.stages.lock().unwrap();
        let [up, down] = &mut *stages;
        let in_flight = usize::from(self.tx.remainder.is_some());
        #[cfg(feature = "lab-diagnosis")]
        let in_flight = in_flight + self.chat.as_ref().map_or(0, |chat| {
            chat.queue.frames.len() + usize::from(chat.partial.is_some())
        });
        up.discard(Discard::Closed, (self.outbound.frames.len() + in_flight) as u64);
        down.discard(Discard::Closed, (self.inbound.frames.len() + self.fragments.len()) as u64);
        #[cfg(feature = "lab-diagnosis")]
        {
            let depth = self.depth();
            if let Some(lab) = self.lab.as_mut() {
                lab.sample(Instant::now(), self.outbound.freshness, depth, &stages, true);
            }
        }
    }
}

async fn deadline(at: Option<Instant>) {
    match at {
        Some(at) => sleep_until(at).await,
        None => pending().await,
    }
}

async fn before<T>(at: Instant, io: impl Future<Output = T>) -> Option<T> {
    if Instant::now() >= at {
        return None;
    }
    // A stalled send never wins over expiry at the next poll. The outer select remains unbiased
    // across independent read/write directions and cancels these futures without losing a frame.
    tokio::select! {
        biased;
        _ = sleep_until(at) => None,
        result = io => Some(result),
    }
}

fn truncated(err: &io::Error) -> bool {
    // Windows reports WSAEMSGSIZE on recv instead of returning the truncated byte count.
    cfg!(windows) && err.raw_os_error() == Some(10040)
}

/// Forward one authorized tunnel. The caller owns the connection and an exact-peer connected
/// loopback socket. All work is local to this future; dropping it also drops the epoch's queues.
pub async fn forward(
    conn: &Connection,
    udp: &UdpSocket,
    metrics: &Metrics,
    udp_failure: Failure,
    udp_reply_timeout: Option<Duration>,
) -> Result<(), Failure> {
    if !udp.local_addr().map_err(|_| udp_failure)?.ip().is_loopback()
        || !udp.peer_addr().map_err(|_| udp_failure)?.ip().is_loopback()
    {
        return Err(Failure::Configuration);
    }
    if conn.close_reason().is_some() {
        return Err(Failure::NetworkLost);
    }
    if conn.max_datagram_size().unwrap_or(0) < MIN_QUIC_DATAGRAM {
        return Err(Failure::VersionMismatch);
    }

    let now = Instant::now();
    let relay_fanout = conn.side() == Side::Server;
    #[cfg(feature = "lab-diagnosis")]
    let variant = lab_variant();
    #[cfg(feature = "lab-diagnosis")]
    let production = variant == "off";
    #[cfg(not(feature = "lab-diagnosis"))]
    let production = true;
    // Concurrent Core membership updates create bursts in both directions (including return
    // ACKs). Credits are per authenticated connection; the host fans out to all players.
    let (out_burst, in_burst) = match (production, relay_fanout) {
        (false, _) => (64, 64), // Historical diagnostic variants.
        (true, false) => (PLAYER_BURST, GATEWAY_BURST),
        (true, true) => (GATEWAY_BURST, PLAYER_BURST),
    };
    #[cfg(feature = "lab-diagnosis")]
    let freshness = match variant {
        "deadline1rtt" => conn.rtt().clamp(Duration::from_millis(25), Duration::from_secs(1)),
        "deadline4rtt" => (conn.rtt() * 4).clamp(Duration::from_millis(25), Duration::from_secs(1)),
        _ => FRESHNESS,
    };
    let mut path = Path {
        outbound: Queue::new(), inbound: Queue::new(), tx: Tx::new(conn, production)?,
        fragments: Reassembly::new(now, in_burst), metrics,
        #[cfg(feature = "lab-diagnosis")]
        lab: (variant != "off").then(|| Box::new(LabForward::new(conn, udp_reply_timeout.is_some(), now))),
        #[cfg(feature = "lab-diagnosis")]
        chat: (variant == "chat-stream").then(|| Box::new(ChatPipe::new())),
        #[cfg(feature = "lab-diagnosis")]
        latest: variant == "latest",
    };
    #[cfg(feature = "lab-diagnosis")]
    {
        path.outbound.freshness = freshness;
        path.inbound.freshness = freshness;
        path.fragments.diagnose_with_freshness(freshness);
    }
    let mut rate = Rate::new(now, out_burst);
    let mut seq = 0u64;
    let mut awaiting_reply: Option<Instant> = None;
    let mut full_relay_queue_until = None;
    // Use one extra byte so an oversized UDP datagram cannot pass the 1,400-byte check even on
    // platforms that report only the bytes copied into the application buffer.
    let mut udp_buf = [0; CORE_MAX + 1];

    enum Event {
        UdpRead(io::Result<usize>),
        QuinnRead(Result<Bytes, quinn::ConnectionError>),
        UdpWrite(Option<io::Result<usize>>),
        #[cfg(feature = "lab-diagnosis")]
        ChatRead(Result<Bytes, Failure>),
        #[cfg(feature = "lab-diagnosis")]
        ChatWrite(Result<usize, Failure>),
        Timer,
    }

    loop {
        let send_wake = {
            let mut stages = metrics.stages.lock().unwrap();
            #[cfg(feature = "lab-diagnosis")]
            {
                let depth = path.depth();
                if let Some(lab) = path.lab.as_mut() {
                    lab.sample(Instant::now(), path.outbound.freshness, depth, &stages, false);
                }
                if let Some(chat) = path.chat.as_mut() {
                    chat.queue.expire(Instant::now(), &mut stages[0]);
                }
            }
            path.tx.pump(conn, &mut path.outbound, Instant::now(), &mut stages[0],
                #[cfg(feature = "lab-diagnosis")]
                path.lab.as_deref_mut(),
            )?
        };
        // A simultaneous membership burst can reach loopback faster than Quinn takes it.
        // Give a full gateway queue one short chance to drain before reading the next UDP
        // frame. Never stop draining a stalled relay socket indefinitely or wait on another peer.
        let now = Instant::now();
        let deferred_read = if production && relay_fanout && path.outbound.frames.len() == MAX_QUEUED {
            let until = *full_relay_queue_until.get_or_insert(now + FULL_RELAY_QUEUE_GRACE);
            (now < until).then_some(until)
        } else {
            full_relay_queue_until = None;
            None
        };
        let expiry = [path.fragments.deadline(), awaiting_reply, send_wake, deferred_read]
            .into_iter().flatten().min();
        #[cfg(feature = "lab-diagnosis")]
        let expiry = expiry.into_iter().chain(path.lab.as_ref().map(|lab| lab.deadline()))
            .chain(path.chat.as_ref().and_then(|chat| chat.queue.front().map(|item| item.expires))).min();
        let to_udp = path.inbound.front();
        macro_rules! wait_io {
            ($($additional:tt)*) => {
                tokio::select! {
                    result = udp.recv(&mut udp_buf), if deferred_read.is_none() => Event::UdpRead(result),
                    result = conn.read_datagram() => Event::QuinnRead(result),
                    result = async {
                        let item = to_udp.unwrap();
                        before(item.expires, udp.send(&item.value)).await
                    }, if to_udp.is_some() => Event::UdpWrite(result),
                    _ = deadline(expiry) => Event::Timer,
                    $($additional)*
                }
            };
        }
        #[cfg(not(feature = "lab-diagnosis"))]
        let event = wait_io!();
        #[cfg(feature = "lab-diagnosis")]
        let event = if let Some(chat) = path.chat.as_mut() {
            let ChatPipe { queue, read, send, partial } = &mut **chat;
            let wire = partial.as_ref().or_else(|| queue.front().map(|item| &item.value));
            wait_io! {
                result = read.read(conn) => Event::ChatRead(result),
                result = async { write_chat(send, conn, wire.unwrap()).await }, if wire.is_some() => Event::ChatWrite(result),
            }
        } else {
            wait_io!()
        };
        let now = Instant::now();
        let [up, down] = &mut *metrics.stages.lock().unwrap();
        match event {
            Event::UdpRead(Ok(n)) => {
                up.rx_datagrams = up.rx_datagrams.saturating_add(1);
                #[cfg(feature = "lab-diagnosis")]
                if let Some(lab) = path.lab.as_mut() {
                    lab.udp_input.add(n);
                }
                if n > CORE_MAX {
                    up.discard(Discard::Truncated, 1);
                } else if !valid_core(&udp_buf[..n]) {
                    up.discard(Discard::Core, 1);
                } else {
                    awaiting_reply = None;
                    #[cfg(feature = "lab-diagnosis")]
                    let data = path.lab.as_mut().map(|lab| lab.inspect(&udp_buf[..n], true));
                    if rate.accept(now) {
                        seq = seq.checked_add(1).ok_or(Failure::NetworkLost)?;
                        #[cfg(feature = "lab-diagnosis")]
                        let handled = if let Some(data) = data {
                            path.send_chat_or_datagram(data, seq, &udp_buf[..n], now, up);
                            true
                        } else {
                            false
                        };
                        #[cfg(not(feature = "lab-diagnosis"))]
                        let handled = false;
                        if !handled {
                            let frame = &udp_buf[..n];
                            path.outbound.push_protected(Encoded::new(seq, frame), n, now, up, latency_sensitive(frame));
                        }
                    } else {
                        up.discard(Discard::Rate, 1);
                    }
                }
            }
            Event::UdpRead(Err(err)) if truncated(&err) => {
                up.rx_datagrams = up.rx_datagrams.saturating_add(1);
                up.discard(Discard::Truncated, 1);
            }
            Event::UdpRead(Err(_)) => return Err(udp_failure),
            Event::QuinnRead(Ok(wire)) => {
                #[cfg(feature = "lab-diagnosis")]
                if let Some(lab) = path.lab.as_mut() {
                    lab.fragment_input.add(wire.len());
                }
                if let Some(frame) = path.fragments.ingest(wire, now, down) {
                    #[cfg(feature = "lab-diagnosis")]
                    if let Some(lab) = path.lab.as_mut() {
                        lab.inspect(&frame, false);
                    }
                    let size = frame.len();
                    let protected = production && latency_sensitive(&frame);
                    path.inbound.push_protected(frame, size, now, down, protected);
                }
            }
            Event::QuinnRead(Err(_)) => return Err(Failure::NetworkLost),
            #[cfg(feature = "lab-diagnosis")]
            Event::ChatRead(Ok(frame)) => {
                let lab = path.lab.as_mut().unwrap();
                if valid_core(&frame) && matches!(lab.inspect(&frame, false), Data::Chat(_)) {
                    if path.fragments.accept_stream(now) {
                        lab.chat_stream_received += 1;
                        down.rx_datagrams += 1;
                        let size = frame.len();
                        path.inbound.push(frame, size, now, down);
                    } else {
                        down.discard(Discard::Rate, 1);
                    }
                } else {
                    down.discard(Discard::Core, 1);
                }
            }
            #[cfg(feature = "lab-diagnosis")]
            Event::ChatWrite(Ok(n)) => {
                if path.chat.as_mut().unwrap().sent(n) {
                    path.lab.as_mut().unwrap().chat_stream_sent += 1;
                    up.tx_datagrams += 1;
                }
            }
            #[cfg(feature = "lab-diagnosis")]
            Event::ChatRead(Err(reason)) | Event::ChatWrite(Err(reason)) => return Err(reason),
            Event::UdpWrite(Some(result)) => {
                let size = path.inbound.pop().unwrap().size;
                if !matches!(result, Ok(n) if n == size) {
                    down.discard(Discard::Udp, 1);
                    return Err(udp_failure);
                }
                #[cfg(feature = "lab-diagnosis")]
                if let Some(lab) = path.lab.as_mut() {
                    lab.udp_output.add(size);
                }
                down.tx_datagrams = down.tx_datagrams.saturating_add(1);
                if awaiting_reply.is_none() {
                    awaiting_reply = udp_reply_timeout.map(|limit| now + limit);
                }
            }
            Event::Timer if awaiting_reply.is_some_and(|until| until <= now) => {
                return Err(Failure::RelayDown);
            }
            Event::Timer | Event::UdpWrite(None) => (),
        }
        path.outbound.expire(now, up);
        path.inbound.expire(now, down);
        path.fragments.expire(now, down);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn complete_queue_evicts_oldest_and_counts_expiry_separately() {
        let old = Instant::now();
        let fresh = old + Duration::from_millis(1);
        let mut stats = Counters::default();
        let mut q = Queue::new();
        for id in 0..MAX_QUEUED {
            q.push(id, CORE_MAX, old, &mut stats);
        }
        q.push(MAX_QUEUED, CORE_MAX, fresh, &mut stats);
        assert_eq!(q.front().unwrap().value, 1);
        assert_eq!(q.bytes, 44_800);
        assert_eq!(stats.drop_full, 1);
        assert_eq!(stats.queue_high_water_datagrams, 32);
        assert_eq!(stats.queue_high_water_bytes, 44_800);
        q.expire(old + FRESHNESS, &mut stats);
        assert_eq!(q.front().unwrap().value, MAX_QUEUED);
        assert_eq!(q.bytes, CORE_MAX);
        assert_eq!(stats.drop_expired, 31);
        assert_eq!(stats.drop_full, 1);
        q.expire(fresh + FRESHNESS, &mut stats);
        assert_eq!(q.bytes, 0);
        assert_eq!(stats.drop_expired, 32);
        assert_eq!(stats.queue_high_water_datagrams, 32);
        assert_eq!(stats.queue_high_water_bytes, 44_800);
    }

    #[test]
    fn poses_cannot_evict_older_control_or_reliable_frames() {
        let now = Instant::now();
        let mut stats = Counters::default();
        let mut q = Queue::new();
        q.push_protected(0, CORE_MAX, now, &mut stats, true);
        for id in 1..MAX_QUEUED {
            q.push(id, CORE_MAX, now, &mut stats);
        }
        q.push_protected(MAX_QUEUED, CORE_MAX, now, &mut stats, true);
        assert_eq!(q.pop().unwrap().value, 0);
        assert_eq!(q.pop().unwrap().value, 2);
        assert_eq!(q.frames.back().unwrap().value, MAX_QUEUED);
        assert_eq!(stats.drop_full, 1);

        let mut q = Queue::new();
        for id in 0..MAX_QUEUED {
            q.push_protected(id, CORE_MAX, now, &mut stats, true);
        }
        q.push(MAX_QUEUED, CORE_MAX, now, &mut stats);
        q.push_protected(MAX_QUEUED + 1, CORE_MAX, now, &mut stats, true);
        assert_eq!(q.bytes, MAX_QUEUED_BYTES);
        assert_eq!(q.pop().unwrap().value, 0);
        assert_eq!(q.frames.back().unwrap().value, MAX_QUEUED - 1);
        assert_eq!(stats.drop_full, 3);
    }

    fn test_endpoints() -> (quinn::Endpoint, quinn::Endpoint, &'static str) {
        use quinn::rustls::{pki_types::PrivatePkcs8KeyDer, RootCertStore};
        use quinn::{ClientConfig, Endpoint, ServerConfig};
        use std::sync::Arc;

        let name = "localhost";
        let rcgen::CertifiedKey { cert, key_pair } =
            rcgen::generate_simple_self_signed(vec![name.to_owned()]).unwrap();
        let mut roots = RootCertStore::empty();
        roots.add(cert.der().clone()).unwrap();
        let key = PrivatePkcs8KeyDer::from(key_pair.serialize_der()).into();
        let server_config = ServerConfig::with_single_cert(vec![cert.der().clone()], key).unwrap();
        let loopback = "127.0.0.1:0".parse().unwrap();
        let server = Endpoint::server(server_config, loopback).unwrap();
        let mut client = Endpoint::client(loopback).unwrap();
        client.set_default_client_config(ClientConfig::with_root_certificates(Arc::new(roots)).unwrap());
        (server, client, name)
    }

    #[tokio::test]
    async fn portable_pose_admission_leaves_room_for_reliable_traffic() {
        use tokio::time::timeout;

        let (server, client, name) = test_endpoints();
        timeout(Duration::from_secs(2), async {
            let connecting = client.connect(server.local_addr().unwrap(), name).unwrap();
            let (player, gateway) = tokio::join!(connecting, async { server.accept().await.unwrap().await });
            let (player, gateway) = (player.unwrap(), gateway.unwrap());
            let mut tx = Tx::new(&gateway, true).unwrap();
            #[cfg(target_os = "linux")]
            {
                tx.pace_pose = true; // Also exercise the portable policy on Linux.
            }
            let mut queue = Queue::new();
            let mut counters = Counters::default();
            let now = Instant::now();
            let pump = |tx: &mut Tx, queue: &mut Queue<Encoded>, counters: &mut Counters, at| {
                tx.pump(&gateway, queue, at, counters, #[cfg(feature = "lab-diagnosis")] None).unwrap()
            };

            queue.push(Encoded::new(1, &[0; 100]), 100, now, &mut counters);
            pump(&mut tx, &mut queue, &mut counters, now);
            assert_eq!(player.read_datagram().await.unwrap()[11], 1);
            queue.push(Encoded::new(2, &[0; 100]), 100, now, &mut counters);
            queue.push_protected(Encoded::new(3, &[0; 100]), 100, now, &mut counters, true);
            pump(&mut tx, &mut queue, &mut counters, now);
            assert_eq!(player.read_datagram().await.unwrap()[11], 3, "chat must bypass this path's paced pose");
            pump(&mut tx, &mut queue, &mut counters, now + FRESHNESS);
            assert_eq!((counters.tx_datagrams, counters.drop_expired), (2, 1));
        }).await.unwrap();
    }

    #[tokio::test]
    async fn closing_with_fragment_in_flight_counts_one_discard() {
        use tokio::time::timeout;
        let (server, client, name) = test_endpoints();

        timeout(Duration::from_secs(3), async {
            let connecting = client.connect(server.local_addr().unwrap(), name).unwrap();
            let (conn, peer) = tokio::join!(connecting, async { server.accept().await.unwrap().await });
            let (conn, peer) = (conn.unwrap(), peer.unwrap());
            let now = Instant::now();
            let metrics = Metrics::default();
            let mut path = Path {
                outbound: Queue::new(), inbound: Queue::new(), tx: Tx::new(&conn, true).unwrap(),
                fragments: Reassembly::new(now, 64), metrics: &metrics,
                #[cfg(feature = "lab-diagnosis")]
                lab: None,
                #[cfg(feature = "lab-diagnosis")]
                chat: None,
                #[cfg(feature = "lab-diagnosis")]
                latest: false,
            };
            {
                let up = &mut metrics.stages.lock().unwrap()[0];
                path.outbound.push(Encoded::new(0, &[0; CORE_MAX]), CORE_MAX, now, up);
                assert!(path.tx.pump(&conn, &mut path.outbound, now, up,
                    #[cfg(feature = "lab-diagnosis")]
                    None,
                ).unwrap().is_some());
            }
            // Receiving fragment one proves the Quinn send FIFO has drained; fragment two
            // is still application-owned. Use the same logical clock to isolate closure from expiry.
            peer.read_datagram().await.unwrap();
            conn.close(0u8.into(), b"");
            {
                let up = &mut metrics.stages.lock().unwrap()[0];
                assert!(matches!(path.tx.pump(&conn, &mut path.outbound, now, up,
                    #[cfg(feature = "lab-diagnosis")]
                    None,
                ), Err(Failure::NetworkLost)));
            }
            drop(path);
            let up = metrics.stages.lock().unwrap()[0];
            assert_eq!(up.tx_fragments, 1);
            assert_eq!(up.tx_datagrams, 0);
            assert_eq!(up.drop_transport, 1);
            assert_eq!(up.drop_closed, 1);
        }).await.unwrap();
    }
}
