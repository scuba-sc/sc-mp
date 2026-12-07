// SPDX-License-Identifier: GPL-3.0-only

use crate::framing::{valid_core, Encoded, Rate, Reassembly, CORE_MAX, FRESHNESS};
use crate::{Counters, Discard, Failure, Metrics, MIN_QUIC_DATAGRAM};
use bytes::Bytes;
use quinn::{Connection, SendDatagramError};
use std::collections::VecDeque;
use std::future::{pending, Future};
use std::io;
use std::time::Duration;
use tokio::net::UdpSocket;
use tokio::time::{sleep_until, Instant};

const MAX_QUEUED: usize = 32;
const MAX_QUEUED_BYTES: usize = 44_800;
const QUINN_POLL: Duration = Duration::from_millis(1);

struct Tx {
    remainder: Option<(Bytes, Instant)>,
    empty_space: usize,
}

impl Tx {
    fn new(conn: &Connection) -> Result<Self, Failure> {
        let empty_space = conn.datagram_send_buffer_space();
        if empty_space < MIN_QUIC_DATAGRAM {
            return Err(Failure::VersionMismatch);
        }
        Ok(Self { remainder: None, empty_space })
    }

    fn pump(&mut self, conn: &Connection, queue: &mut Queue<Encoded>, now: Instant, up: &mut Counters)
        -> Result<Option<Instant>, Failure>
    {
        queue.expire(now, up);
        if self.remainder.as_ref().is_some_and(|(_, expires)| *expires <= now) {
            self.remainder = None;
            up.discard(Discard::Expired, 1);
        }
        while self.remainder.is_some() || queue.front().is_some() {
            let next = now + QUINN_POLL;
            // Only this pump queues DATAGRAMs; the driver can only remove them. Checking
            // for an empty FIFO before sending cannot evict or stack on an older fragment.
            // Once handed to Quinn the fragment may be late and is no longer ours to drop.
            if conn.datagram_send_buffer_space() != self.empty_space {
                return Ok(Some(next));
            }
            let (fragment, rest, expires) = match self.remainder.take() {
                Some((fragment, expires)) => (fragment, None, expires),
                None => {
                    let item = queue.pop().unwrap();
                    (item.value.first, item.value.second, item.expires)
                }
            };
            match conn.send_datagram(fragment) {
                Ok(()) => {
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
}

struct Queue<T> {
    frames: VecDeque<Timed<T>>,
    bytes: usize,
}

impl<T> Queue<T> {
    fn new() -> Self {
        Self { frames: VecDeque::with_capacity(MAX_QUEUED), bytes: 0 }
    }

    fn front(&self) -> Option<&Timed<T>> {
        self.frames.front()
    }

    fn pop(&mut self) -> Option<Timed<T>> {
        let entry = self.frames.pop_front()?;
        self.bytes -= entry.size;
        Some(entry)
    }

    fn expire(&mut self, now: Instant, counters: &mut Counters) {
        while self.front().is_some_and(|entry| entry.expires <= now) {
            let _ = self.pop();
            counters.discard(Discard::Expired, 1);
        }
    }

    fn push(&mut self, value: T, size: usize, now: Instant, counters: &mut Counters) {
        self.expire(now, counters);
        while self.frames.len() == MAX_QUEUED || self.bytes + size > MAX_QUEUED_BYTES {
            let _ = self.pop();
            counters.discard(Discard::Full, 1);
        }
        self.frames.push_back(Timed { value, size, expires: now + FRESHNESS });
        self.bytes += size;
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
}

impl Drop for Path<'_> {
    fn drop(&mut self) {
        let [up, down] = &mut *self.metrics.stages.lock().unwrap();
        let in_flight = usize::from(self.tx.remainder.is_some());
        up.discard(Discard::Closed, (self.outbound.frames.len() + in_flight) as u64);
        down.discard(Discard::Closed, (self.inbound.frames.len() + self.fragments.len()) as u64);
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
    let mut path = Path {
        outbound: Queue::new(), inbound: Queue::new(), tx: Tx::new(conn)?,
        fragments: Reassembly::new(now), metrics,
    };
    let mut rate = Rate::new(now);
    let mut seq = 0u64;
    let mut awaiting_reply: Option<Instant> = None;
    // Use one extra byte so an oversized UDP datagram cannot pass the 1,400-byte check even on
    // platforms that report only the bytes copied into the application buffer.
    let mut udp_buf = [0; CORE_MAX + 1];

    enum Event {
        UdpRead(io::Result<usize>),
        QuinnRead(Result<Bytes, quinn::ConnectionError>),
        UdpWrite(Option<io::Result<usize>>),
        Timer,
    }

    loop {
        let send_wake = {
            let up = &mut metrics.stages.lock().unwrap()[0];
            path.tx.pump(conn, &mut path.outbound, Instant::now(), up)?
        };
        let expiry = [path.fragments.deadline(), awaiting_reply, send_wake].into_iter().flatten().min();
        let to_udp = path.inbound.front();
        let event = tokio::select! {
            result = udp.recv(&mut udp_buf) => Event::UdpRead(result),
            result = conn.read_datagram() => Event::QuinnRead(result),
            result = async {
                let item = to_udp.unwrap();
                before(item.expires, udp.send(&item.value)).await
            }, if to_udp.is_some() => Event::UdpWrite(result),
            _ = deadline(expiry) => Event::Timer,
        };
        let now = Instant::now();
        let [up, down] = &mut *metrics.stages.lock().unwrap();
        match event {
            Event::UdpRead(Ok(n)) => {
                up.rx_datagrams = up.rx_datagrams.saturating_add(1);
                if n > CORE_MAX {
                    up.discard(Discard::Truncated, 1);
                } else if !valid_core(&udp_buf[..n]) {
                    up.discard(Discard::Core, 1);
                } else {
                    awaiting_reply = None;
                    if rate.accept(now) {
                        seq = seq.checked_add(1).ok_or(Failure::NetworkLost)?;
                        path.outbound.push(Encoded::new(seq, &udp_buf[..n]), n, now, up);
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
                if let Some(frame) = path.fragments.ingest(wire, now, down) {
                    let size = frame.len();
                    path.inbound.push(frame, size, now, down);
                }
            }
            Event::QuinnRead(Err(_)) => return Err(Failure::NetworkLost),
            Event::UdpWrite(Some(result)) => {
                let size = path.inbound.pop().unwrap().size;
                if !matches!(result, Ok(n) if n == size) {
                    down.discard(Discard::Udp, 1);
                    return Err(udp_failure);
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

    #[tokio::test]
    async fn closing_with_fragment_in_flight_counts_one_discard() {
        use quinn::rustls::{pki_types::PrivatePkcs8KeyDer, RootCertStore};
        use quinn::{ClientConfig, Endpoint, ServerConfig};
        use std::sync::Arc;
        use tokio::time::timeout;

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

        timeout(Duration::from_secs(3), async {
            let connecting = client.connect(server.local_addr().unwrap(), name).unwrap();
            let (conn, peer) = tokio::join!(connecting, async { server.accept().await.unwrap().await });
            let (conn, peer) = (conn.unwrap(), peer.unwrap());
            let now = Instant::now();
            let metrics = Metrics::default();
            let mut path = Path {
                outbound: Queue::new(), inbound: Queue::new(), tx: Tx::new(&conn).unwrap(),
                fragments: Reassembly::new(now), metrics: &metrics,
            };
            {
                let up = &mut metrics.stages.lock().unwrap()[0];
                path.outbound.push(Encoded::new(0, &[0; CORE_MAX]), CORE_MAX, now, up);
                assert!(path.tx.pump(&conn, &mut path.outbound, now, up).unwrap().is_some());
            }
            // Receiving fragment one proves the Quinn send FIFO has drained; fragment two
            // is still application-owned. Use the same logical clock to isolate closure from expiry.
            peer.read_datagram().await.unwrap();
            conn.close(0u8.into(), b"");
            {
                let up = &mut metrics.stages.lock().unwrap()[0];
                assert!(matches!(path.tx.pump(&conn, &mut path.outbound, now, up), Err(Failure::NetworkLost)));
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
