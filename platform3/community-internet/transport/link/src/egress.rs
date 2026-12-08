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
use socket2::{Domain, Protocol, Socket, Type};
use tokio::{io::Interest, net::UdpSocket};

#[derive(Debug)]
struct KernelSocket {
    socket: UdpSocket,
    state: UdpSocketState,
}

impl KernelSocket {
    fn wrap(socket: Socket) -> io::Result<Self> {
        let socket: std::net::UdpSocket = socket.into();
        let state = UdpSocketState::new((&socket).into())?;
        Ok(Self { socket: UdpSocket::from_std(socket)?, state })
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

fn socket(local: SocketAddr, send_buffer: usize) -> io::Result<Socket> {
    let socket = Socket::new(Domain::for_address(local), Type::DGRAM, Some(Protocol::UDP))?;
    // Linux requires the same effective UID for all sockets sharing this port.
    socket.set_reuse_port(true)?;
    socket.set_nonblocking(true)?;
    socket.set_send_buffer_size(send_buffer)?;
    socket.bind(&local.into())?;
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
        let listener = socket(listen, listen_buffer)?;
        let send_buffer = listener.send_buffer_size()?;
        let listener = KernelSocket::wrap(listener)?;
        let egress = Arc::new(Self {
            address: listener.socket.local_addr()?,
            listener,
            peer_buffer,
            sockets: Mutex::default(),
        });
        let endpoint = Endpoint::new_with_abstract_socket(
            EndpointConfig::default(), Some(config), egress.clone(), runtime,
        )?;
        Ok((endpoint, send_buffer, egress))
    }

    fn route(&self, remote: SocketAddr, local: Option<IpAddr>) -> Route {
        Route { remote, local: local.unwrap_or(self.address.ip()) }
    }

    fn open_peer(&self, route: Route) -> io::Result<Arc<KernelSocket>> {
        let mut sockets = self.sockets.lock().unwrap();
        sockets.peers.retain(|(_, socket)| socket.strong_count() != 0);
        if let Some(socket) = sockets.peers.iter().find_map(|(key, socket)| {
            (*key == route).then(|| socket.upgrade()).flatten()
        }) {
            return Ok(socket);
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
        let socket = socket(local, self.peer_buffer)?;
        socket.connect(&route.remote.into())?;
        let socket = Arc::new(KernelSocket::wrap(socket)?);
        sockets.peers.push((route, Arc::downgrade(&socket)));
        let receiver = sockets.receiver.take();
        drop(sockets);
        if let Some(waker) = receiver {
            waker.wake();
        }
        Ok(socket)
    }
}

/// Exactly one extra socket per live authenticated network tuple. The old
/// socket remains readable only until its lease (or an in-progress poll) ends.
pub(crate) struct PeerEgress {
    owner: Arc<Egress>,
    route: Route,
    _socket: Arc<KernelSocket>,
}

impl PeerEgress {
    pub(crate) fn new(owner: &Arc<Egress>, conn: &Connection) -> io::Result<Self> {
        let route = owner.route(conn.remote_address(), conn.local_ip());
        Ok(Self { owner: Arc::clone(owner), route, _socket: owner.open_peer(route)? })
    }

    pub(crate) fn refresh(&mut self, conn: &Connection) -> io::Result<()> {
        let route = self.owner.route(conn.remote_address(), conn.local_ip());
        if self.route != route {
            self._socket = self.owner.open_peer(route)?;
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
        match path.state.send((&path.socket).into(), transmit) {
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => Ok(()),
            result => result,
        }
    }

    fn poll_recv(
        &self, cx: &mut Context<'_>, bufs: &mut [IoSliceMut<'_>], meta: &mut [RecvMeta],
    ) -> Poll<io::Result<usize>> {
        let mut sockets = self.sockets.lock().unwrap();
        let count = 1 + sockets.peers.len();
        for offset in 0..count {
            let candidate = (sockets.next + offset) % count;
            let result = if candidate == 0 {
                self.listener.poll_recv(cx, bufs, meta)
            } else if let Some(peer) = sockets.peers[candidate - 1].1.upgrade() {
                peer.poll_recv(cx, bufs, meta)
            } else {
                continue;
            };
            if result.is_ready() {
                sockets.next = (candidate + 1) % count;
                return result;
            }
        }
        sockets.receiver = Some(cx.waker().clone());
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
    use std::{os::fd::AsRawFd, time::Duration};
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
        let slow_path = PeerEgress::new(&egress, &slow_conn).unwrap();
        let slow_socket = &slow_path._socket.socket;
        assert!(socket2::SockRef::from(slow_socket).send_buffer_size().unwrap() <= 16 * 1024);
        let (healthy_client, healthy_conn) = timeout(Duration::from_secs(2), async {
            tokio::join!(connect(&healthy), async { server.accept().await.unwrap().await })
        }).await.unwrap();
        let (healthy_client, healthy_conn) = (healthy_client.unwrap(), healthy_conn.unwrap());
        let _healthy_path = PeerEgress::new(&egress, &healthy_conn).unwrap();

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
            while !write_blocked(slow_socket) {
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
        eprintln!("8 healthy chat datagrams crossed in <150 ms while the slow socket was not writable ({queued} queued bytes)");
        flood.abort();
        forwarder.abort();
    }
}
