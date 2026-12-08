// SPDX-License-Identifier: GPL-3.0-only

//! Linux connected UDP sockets share the listener's port, not its send buffer.
//! Inbound datagrams from a connected tuple go to that socket, so poll every
//! socket into the same Quinn endpoint (including during address validation).

use std::{
    io::{self, IoSliceMut},
    net::{IpAddr, SocketAddr},
    pin::Pin,
    sync::{Arc, Mutex, Weak},
    task::{ready, Context, Poll, Waker},
};

use quinn::{AsyncUdpSocket, Connection, Endpoint, EndpointConfig, ServerConfig, UdpPoller};
use quinn::udp::{RecvMeta, Transmit, UdpSocketState};
use route_b_wire::emit;
use serde_json::json;
use socket2::{Domain, Protocol, Socket, Type};
use tokio::{io::Interest, net::UdpSocket};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DiscardScope {
    Peer(u64),
    Shared,
    Unassigned,
}

impl DiscardScope {
    fn emit(self, count: u64) {
        let (scope, peer) = match self {
            Self::Peer(peer) => ("peer", Some(peer)),
            Self::Shared => ("shared", None),
            Self::Unassigned => ("unassigned", None),
        };
        emit(json!({"event": "egress_discards", "scope": scope, "peer": peer,
                    "queue_full_datagrams": count}));
    }
}

#[derive(Debug, Default)]
struct Discards {
    owners: Vec<u64>,
    count: u64,
}

impl Discards {
    fn scope(&self) -> DiscardScope {
        match self.owners.first().copied() {
            None => DiscardScope::Unassigned,
            Some(peer) if self.owners.iter().all(|&owner| owner == peer) => DiscardScope::Peer(peer),
            Some(_) => DiscardScope::Shared,
        }
    }

    fn record(&mut self, count: u64) {
        self.count = self.count.saturating_add(count);
    }

    fn change(&mut self, owners: impl FnOnce(&mut Vec<u64>)) -> Option<(DiscardScope, u64)> {
        let previous = self.scope();
        owners(&mut self.owners);
        if self.scope() == previous {
            return None;
        }
        let count = std::mem::take(&mut self.count);
        (count != 0 || previous != DiscardScope::Unassigned).then_some((previous, count))
    }
}

#[derive(Debug)]
struct KernelSocket {
    socket: UdpSocket,
    state: UdpSocketState,
    discards: Mutex<Discards>,
}

impl KernelSocket {
    fn wrap(socket: Socket) -> io::Result<Self> {
        let socket: std::net::UdpSocket = socket.into();
        let state = UdpSocketState::new((&socket).into())?;
        Ok(Self {
            socket: UdpSocket::from_std(socket)?,
            state,
            discards: Mutex::default(),
        })
    }

    fn change_owners(&self, change: impl FnOnce(&mut Vec<u64>)) {
        let report = self.discards.lock().unwrap().change(change);
        if let Some((scope, count)) = report {
            scope.emit(count);
        }
    }

    fn poll_recv(
        &self, cx: &mut Context<'_>, bufs: &mut [IoSliceMut<'_>], meta: &mut [RecvMeta],
    ) -> Poll<io::Result<usize>> {
        loop {
            ready!(self.socket.poll_recv_ready(cx))?;
            match self.socket.try_io(Interest::READABLE, || self.state.recv((&self.socket).into(), bufs, meta)) {
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => continue,
                result => return Poll::Ready(result),
            }
        }
    }
}

impl Drop for KernelSocket {
    fn drop(&mut self) {
        // A send already holding a socket reference can finish after its last lease.
        let tail = self.discards.get_mut().unwrap();
        if tail.count != 0 {
            tail.scope().emit(tail.count);
        }
    }
}

struct PeerPath {
    kernel: Arc<KernelSocket>,
    peer: u64,
}

impl PeerPath {
    fn new(kernel: Arc<KernelSocket>, peer: u64) -> Self {
        kernel.change_owners(|owners| owners.push(peer));
        Self { kernel, peer }
    }
}

impl Drop for PeerPath {
    fn drop(&mut self) {
        self.kernel.change_owners(|owners| {
            let index = owners.iter().position(|&id| id == self.peer).expect("registered path owner");
            owners.swap_remove(index);
        });
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Route {
    remote: SocketAddr,
    local: IpAddr,
}

#[derive(Debug, Default)]
struct Sockets {
    peers: Vec<(Route, Weak<KernelSocket>)>,
    next: usize,
    receiver: Option<Waker>,
}

#[derive(Debug)]
pub(crate) struct Egress {
    listener: KernelSocket,
    address: SocketAddr,
    peer_buffer: usize,
    sockets: Mutex<Sockets>,
}

fn socket(local: SocketAddr, send_buffer: usize, peer: bool) -> io::Result<Socket> {
    let socket = Socket::new(Domain::for_address(local), Type::DGRAM, Some(Protocol::UDP))?;
    // A gateway binds with sharing disabled, even against already-sharing
    // sockets. Only after claiming its address does it allow its peer binds.
    if peer {
        socket.set_reuse_address(true)?;
    }
    socket.set_nonblocking(true)?;
    socket.set_send_buffer_size(send_buffer)?;
    socket.bind(&local.into())?;
    if !peer {
        socket.set_reuse_address(true)?;
    }
    Ok(socket)
}

impl Egress {
    pub(crate) fn bind(
        config: ServerConfig,
        listen: SocketAddr,
        listen_buffer: usize,
        peer_buffer: usize,
    ) -> io::Result<(Endpoint, usize, Arc<Self>)> {
        let runtime = quinn::default_runtime().ok_or_else(|| io::Error::other("no async runtime found"))?;
        let (bound, send_buffer) = Self::open(listen, listen_buffer, peer_buffer)?;
        let egress = Arc::new(bound);
        let endpoint = Endpoint::new_with_abstract_socket(
            EndpointConfig::default(), Some(config), egress.clone(), runtime,
        )?;
        Ok((endpoint, send_buffer, egress))
    }

    fn open(listen: SocketAddr, listen_buffer: usize, peer_buffer: usize) -> io::Result<(Self, usize)> {
        let listener = socket(listen, listen_buffer, false)?;
        let send_buffer = listener.send_buffer_size()?;
        let listener = KernelSocket::wrap(listener)?;
        Ok((Self {
            address: listener.socket.local_addr()?,
            listener,
            peer_buffer,
            sockets: Mutex::default(),
        }, send_buffer))
    }

    fn route(&self, remote: SocketAddr, local: Option<IpAddr>) -> Route {
        Route { remote, local: local.unwrap_or(self.address.ip()) }
    }

    fn open_peer(&self, route: Route, peer: u64) -> io::Result<PeerPath> {
        let mut sockets = self.sockets.lock().unwrap();
        sockets.peers.retain(|(_, socket)| socket.strong_count() != 0);
        if let Some(socket) = sockets.peers.iter().find_map(|(key, socket)| {
            (*key == route).then(|| socket.upgrade()).flatten()
        }) {
            return Ok(PeerPath::new(socket, peer));
        }
        // Use the authenticated local destination, not a route-selected source.
        // Preserve the listener's IPv6 scope on explicitly bound link-local addresses.
        let mut local = self.address;
        let source = match route.remote {
            SocketAddr::V4(_) => route.local.to_canonical(),
            SocketAddr::V6(_) => match route.local {
                IpAddr::V4(ip) => IpAddr::V6(ip.to_ipv6_mapped()),
                ip => ip,
            },
        };
        local.set_ip(source);
        let socket = socket(local, self.peer_buffer, true)?;
        socket.connect(&route.remote.into())?;
        let path = PeerPath::new(Arc::new(KernelSocket::wrap(socket)?), peer);
        sockets.peers.push((route, Arc::downgrade(&path.kernel)));
        let receiver = sockets.receiver.take();
        drop(sockets);
        if let Some(waker) = receiver {
            waker.wake();
        }
        Ok(path)
    }
}

/// Exactly one extra socket per live authenticated network tuple. The old
/// socket remains readable only until its lease (or an in-progress poll) ends.
pub(crate) struct PeerEgress {
    owner: Arc<Egress>,
    route: Route,
    peer: u64,
    path: PeerPath,
}

impl PeerEgress {
    pub(crate) fn new(owner: &Arc<Egress>, conn: &Connection, peer: u64) -> io::Result<Self> {
        let route = owner.route(conn.remote_address(), conn.local_ip());
        Ok(Self { owner: Arc::clone(owner), route, peer, path: owner.open_peer(route, peer)? })
    }

    pub(crate) fn refresh(&mut self, conn: &Connection) -> io::Result<()> {
        let route = self.owner.route(conn.remote_address(), conn.local_ip());
        if self.route != route {
            self.path = self.owner.open_peer(route, self.peer)?;
            self.route = route;
        }
        Ok(())
    }
}

#[derive(Debug)]
struct Writable;

impl UdpPoller for Writable {
    fn poll_writable(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        // Quinn clones one endpoint socket into all connections. A poller has
        // no destination, so only try_send can select a writability domain.
        Poll::Ready(Ok(()))
    }
}

impl AsyncUdpSocket for Egress {
    fn create_io_poller(self: Arc<Self>) -> Pin<Box<dyn UdpPoller>> {
        Box::pin(Writable)
    }

    fn try_send(&self, transmit: &Transmit<'_>) -> io::Result<()> {
        let route = self.route(transmit.destination, transmit.src_ip);
        let sockets = self.sockets.lock().unwrap();
        let peer = sockets.peers.iter().find_map(|(key, socket)| {
            (*key == route).then(|| socket.upgrade()).flatten()
        });
        drop(sockets);
        // Quinn normally waits on EPOLLOUT before calling try_send. Perform a raw
        // nonblocking send instead: when one kernel queue fills, this datagram is
        // lost just as at a full qdisc; Quinn handles reliable frame retransmits.
        // Reporting WouldBlock here would spin Quinn's destination-blind poller.
        let path = peer.as_deref().unwrap_or(&self.listener);
        // Serialize a nonblocking peer send with ownership changes on that
        // socket only, so a concurrent retirement cannot relabel its discard.
        let mut discards = peer.as_ref().map(|peer| peer.discards.lock().unwrap());
        match path.state.send((&path.socket).into(), transmit) {
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                if let Some(discards) = &mut discards {
                    // One failed send may carry a batch of UDP datagrams.
                    let dropped = transmit.segment_size.map_or(1, |segment| {
                        transmit.contents.len().div_ceil(segment).max(1)
                    });
                    discards.record(dropped as u64);
                }
                Ok(())
            }
            result => result,
        }
    }

    fn poll_recv(
        &self, cx: &mut Context<'_>, bufs: &mut [IoSliceMut<'_>], meta: &mut [RecvMeta],
    ) -> Poll<io::Result<usize>> {
        let mut sockets = self.sockets.lock().unwrap();
        let count = 1 + sockets.peers.len();
        let mut retry_peer = false;
        for offset in 0..count {
            let candidate = (sockets.next + offset) % count;
            let result = if candidate == 0 {
                self.listener.poll_recv(cx, bufs, meta)
            } else if let Some(peer) = sockets.peers[candidate - 1].1.upgrade() {
                peer.poll_recv(cx, bufs, meta)
            } else {
                continue;
            };
            if candidate != 0 && matches!(result, Poll::Ready(Err(_))) {
                // ICMP for a vanished peer must not escape to Quinn's shared driver.
                // Revisit its cached Tokio readiness: the error consumed no data and
                // another receive must either read it or clear and re-arm readiness.
                retry_peer = true;
                continue;
            }
            if result.is_ready() {
                sockets.next = (candidate + 1) % count;
                return result;
            }
        }
        sockets.receiver = Some(cx.waker().clone());
        drop(sockets);
        if retry_peer {
            cx.waker().wake_by_ref();
        }
        Poll::Pending
    }

    fn local_addr(&self) -> io::Result<SocketAddr> { Ok(self.address) }
    fn max_receive_segments(&self) -> usize { self.listener.state.gro_segments() }
    fn may_fragment(&self) -> bool { self.listener.state.may_fragment() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use route_b_wire::{Failure, Metrics, forward};
    use std::{future::poll_fn, net::Ipv4Addr, os::fd::AsRawFd, time::Duration};
    use tokio::time::{sleep, timeout};

    fn write_blocked(socket: &UdpSocket) -> bool {
        let mut descriptor = libc::pollfd { fd: socket.as_raw_fd(), events: libc::POLLOUT, revents: 0 };
        // A live descriptor in this process and one initialized pollfd.
        let result = unsafe { libc::poll(&mut descriptor, 1, 0) };
        assert!(result >= 0, "checking UDP write readiness: {}", io::Error::last_os_error());
        descriptor.revents & libc::POLLOUT == 0
    }

    fn queued_bytes(socket: &UdpSocket) -> libc::c_int {
        let mut queued = 0;
        // TIOCOUTQ writes one integer for this live UDP descriptor.
        let result = unsafe { libc::ioctl(socket.as_raw_fd(), libc::TIOCOUTQ, &raw mut queued) };
        assert_eq!(result, 0, "checking UDP output queue: {}", io::Error::last_os_error());
        queued
    }

    #[tokio::test]
    async fn refuses_overlapping_listeners_but_allows_its_peer() {
        for ip in [Ipv4Addr::LOCALHOST, Ipv4Addr::UNSPECIFIED] {
            let (owner, _) = Egress::open((ip, 0).into(), 8192, 8192).unwrap();
            let local = owner.address.port();
            let remote = UdpSocket::bind("127.0.0.1:0").await.unwrap();
            let peer = owner.open_peer(owner.route(remote.local_addr().unwrap(), Some(Ipv4Addr::LOCALHOST.into())), 1)
                .unwrap();
            for rival in [Ipv4Addr::LOCALHOST, Ipv4Addr::UNSPECIFIED] {
                assert_eq!(Egress::open((rival, local).into(), 8192, 8192).unwrap_err().kind(),
                           io::ErrorKind::AddrInUse, "owner {ip}, competing listener {rival}");
            }
            remote.send_to(b"owner", (Ipv4Addr::LOCALHOST, local)).await.unwrap();
            let mut bytes = [0; 32];
            let got = timeout(Duration::from_secs(1), peer.kernel.socket.recv(&mut bytes)).await.unwrap().unwrap();
            assert_eq!(&bytes[..got], b"owner");
        }
    }

    #[tokio::test]
    async fn peer_icmp_refusal_preserves_other_peer_and_listener_readiness() {
        let (egress, _) = Egress::open("127.0.0.1:0".parse().unwrap(), 8192, 8192).unwrap();
        let gone = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let healthy = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let gone_address = gone.local_addr().unwrap();
        let failed_path = egress.open_peer(egress.route(gone_address, None), 1).unwrap();
        let _healthy_path = egress.open_peer(egress.route(healthy.local_addr().unwrap(), None), 2).unwrap();
        drop(gone);
        failed_path.kernel.socket.send(b"after the helper exited").await.unwrap();
        // EPOLLERR alone need not signal Tokio's read readiness. Keep the
        // pending error and queue normal readable data on the same tuple.
        let ready = timeout(Duration::from_secs(1), failed_path.kernel.socket.ready(Interest::ERROR)).await.unwrap().unwrap();
        assert!(ready.is_error(), "expected the departed helper's pending ICMP refusal");
        let returned = UdpSocket::bind(gone_address).await.unwrap();
        returned.send_to(b"returned peer", egress.address).await.unwrap();
        timeout(Duration::from_secs(1), failed_path.kernel.socket.readable()).await.unwrap().unwrap();
        let mut bytes = [0; 256];
        let mut meta = [RecvMeta::default(); 1];
        let first = poll_fn(|cx| Poll::Ready(egress.poll_recv(cx, &mut [IoSliceMut::new(&mut bytes)], &mut meta))).await;
        assert!(first.is_pending(), "a departed peer reached the shared driver: {first:?}");

        // The queued datagram must still be readable after consuming the error.
        let fresh = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        for (sender, payload) in [(&returned, &b"returned peer"[..]), (&healthy, &b"other peer"[..]), (&fresh, &b"listener"[..])] {
            if sender.local_addr().unwrap() != gone_address {
                sender.send_to(payload, egress.address).await.unwrap();
            }
            let count = timeout(Duration::from_secs(1), poll_fn(|cx| {
                egress.poll_recv(cx, &mut [IoSliceMut::new(&mut bytes)], &mut meta)
            })).await.unwrap().unwrap();
            assert_eq!(count, 1);
            assert_eq!(meta[0].addr, sender.local_addr().unwrap());
            assert_eq!(&bytes[..meta[0].len], payload);
        }
    }

    #[tokio::test]
    async fn shared_tuple_does_not_charge_another_players_discards_to_first_owner() {
        let (egress, _) = Egress::open("127.0.0.1:0".parse().unwrap(), 8192, 8192).unwrap();
        let remote = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let route = egress.route(remote.local_addr().unwrap(), None);
        let first = egress.open_peer(route, 1).unwrap();
        first.kernel.discards.lock().unwrap().record(3);
        let second = egress.open_peer(route, 2).unwrap();
        assert!(Arc::ptr_eq(&first.kernel, &second.kernel), "one UDP tuple has one socket");
        second.kernel.discards.lock().unwrap().record(5);
        {
            let shared = first.kernel.discards.lock().unwrap();
            assert_eq!((shared.scope(), shared.count), (DiscardScope::Shared, 5));
        }
        drop(first);
        second.kernel.discards.lock().unwrap().record(2);
        let single = second.kernel.discards.lock().unwrap();
        assert_eq!((single.scope(), single.count), (DiscardScope::Peer(2), 2));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "requires the CI network namespace with a shaped slow loopback destination"]
    async fn constrained_slow_peer_socket_does_not_block_healthy_chat() {
        const NAME: &str = "route-b.test";
        let (tls, pin) = crate::tls::test_server_config(NAME);
        let (server, send_buffer, egress) = Egress::bind(tls, "127.0.0.1:0".parse().unwrap(), 8192, 8192).unwrap();
        assert!(send_buffer <= 16 * 1024);
        let cfg = crate::tls::player_config(pin, Arc::default()).unwrap();
        let slow = Endpoint::client("127.0.0.2:0".parse().unwrap()).unwrap();
        let healthy = Endpoint::client("127.0.0.3:0".parse().unwrap()).unwrap();
        let connect = |client: &Endpoint| {
            client.connect_with(cfg.clone(), server.local_addr().unwrap(), NAME).unwrap()
        };
        let (slow_client, slow_conn) = timeout(Duration::from_secs(5), async {
            tokio::join!(connect(&slow), async { server.accept().await.unwrap().await })
        }).await.unwrap();
        let (_slow_client, slow_conn) = (slow_client.unwrap(), slow_conn.unwrap());
        let slow_path = PeerEgress::new(&egress, &slow_conn, 1).unwrap();
        let slow_socket = &slow_path.path.kernel.socket;
        assert!(socket2::SockRef::from(slow_socket).send_buffer_size().unwrap() <= 16 * 1024);
        let (healthy_client, healthy_conn) = timeout(Duration::from_secs(2), async {
            tokio::join!(connect(&healthy), async { server.accept().await.unwrap().await })
        }).await.unwrap();
        let (healthy_client, healthy_conn) = (healthy_client.unwrap(), healthy_conn.unwrap());
        let healthy_path = PeerEgress::new(&egress, &healthy_conn, 2).unwrap();
        let healthy_discards = healthy_path.path.kernel.discards.lock().unwrap().count;

        let core = crate::local_udp(0).unwrap();
        let gateway_udp = crate::local_udp(0).unwrap();
        core.connect(gateway_udp.local_addr().unwrap()).await.unwrap();
        gateway_udp.connect(core.local_addr().unwrap()).await.unwrap();
        let forwarder = tokio::spawn(async move {
            forward(&healthy_conn, &gateway_udp, &Metrics::default(), Failure::RelayDown, None).await
        });

        // Exercise the production UDP boundary rather than stopping the application reader.
        // These packets need no QUIC interpretation; their bytes occupy the real kernel queue.
        let flood = tokio::spawn({
            let egress = Arc::clone(&egress);
            let destination = slow_conn.remote_address();
            let src_ip = slow_conn.local_ip();
            async move {
                let transmit = Transmit { destination, src_ip, ecn: None, contents: &[0; 1200], segment_size: None };
                loop {
                    for _ in 0..32 {
                        egress.try_send(&transmit).unwrap();
                    }
                    sleep(Duration::from_millis(1)).await;
                }
            }
        });
        timeout(Duration::from_secs(1), async {
            while slow_path.path.kernel.discards.lock().unwrap().count == 0 || !write_blocked(slow_socket) {
                sleep(Duration::from_millis(1)).await;
            }
        }).await.unwrap_or_else(|_| panic!("slow UDP socket never backpressured; {} queued bytes", queued_bytes(slow_socket)));
        let queued = queued_bytes(slow_socket);
        assert!(queued >= send_buffer as libc::c_int / 2, "slow socket not saturated: {queued} bytes");
        assert!(!write_blocked(&egress.listener.socket), "the handshake socket must retain capacity");

        let mut frame = [0u8; 80];
        frame[..6].copy_from_slice(b"SCON\x01\x06");
        frame[24..28].copy_from_slice(&36u32.to_le_bytes());
        frame[28] = 1; // Core reliable DATA, as used by chat.
        timeout(Duration::from_millis(150), async {
            for marker in 0..8 {
                frame[29] = marker;
                core.send(&frame).await.unwrap();
                let wire = healthy_client.read_datagram().await.unwrap();
                assert_eq!(&wire[12..], &frame);
                assert!(write_blocked(slow_socket), "slow socket drained during the healthy sample");
                sleep(Duration::from_millis(2)).await;
            }
        }).await.expect("the healthy peer must receive all chat while the slow UDP queue is full");
        assert_eq!(healthy_path.path.kernel.discards.lock().unwrap().count, healthy_discards,
                   "queue-full discards must be charged only to the saturated peer");
        eprintln!("8 healthy chat datagrams crossed in <150 ms while the slow socket was not writable ({queued} queued bytes)");
        flood.abort();
        forwarder.abort();
    }
}
