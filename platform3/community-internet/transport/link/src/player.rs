// SPDX-License-Identifier: GPL-3.0-only
use std::{
    future::Future,
    io::{self, Write}, net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4},
    path::Path, sync::{Arc, atomic::{AtomicBool, Ordering}},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use route_b_wire::{CounterScope, Failure, MIN_QUIC_DATAGRAM, Metrics, Reply, Request, emit, forward, read_control, write_control};
#[cfg(feature = "lab-diagnosis")]
use route_b_wire::{LabPath, LabPathPhase, LabShutdownStage};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::{net::UdpSocket, time::{Instant, MissedTickBehavior, interval, sleep_until}};

use crate::{PlayerArgs, failure, local_udp, read_bounded, state, tls};

// Match the stock direct Core Join's ten-second willingness to wait for a host.
// Core itself still starts its independent Join only after tunnel authorization.
const FRESH_JOIN_TIMEOUT: Duration = Duration::from_secs(10);
const FRESH_DIAL_ROUNDS: usize = 3;
const RESUME_ATTEMPT_TIMEOUT: Duration = Duration::from_secs(5);
const RESUME_WINDOW: Duration = Duration::from_secs(15);
const STOP_GRACE: Duration = Duration::from_millis(750);
const CLOSE_LEAVE: u32 = 0;
const CLOSE_ABORT: u32 = 1;
const PEER_LABEL: u64 = 0;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InviteFile {
    gateway: String,
    server_name: String,
    spki_sha256: String,
    token: String,
    expires_unix: u64,
}

struct Invite {
    gateway: String,
    server_name: String,
    pin: [u8; 32],
    token: [u8; 32],
    expires_unix: u64,
}

fn unix_seconds() -> Result<u64, Failure> {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).map_err(|_| Failure::Configuration)
}

impl Invite {
    fn load(path: &Path) -> Result<Self, Failure> {
        let data = read_bounded(path, 4_096).map_err(|_| Failure::InviteInvalid)?;
        let file = serde_json::from_slice(&data).map_err(|_| Failure::InviteInvalid)?;
        Self::validate(file, unix_seconds()?)
    }

    fn validate(file: InviteFile, now: u64) -> Result<Self, Failure> {
        let (host, port) = file.gateway.rsplit_once(':').ok_or(Failure::InviteInvalid)?;
        let authority = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')).unwrap_or(host);
        if authority.is_empty() || authority.len() > 253 || !port.parse::<u16>().is_ok_and(|p| p != 0)
            || rustls::pki_types::ServerName::try_from(authority).is_err()
            || rustls::pki_types::ServerName::try_from(file.server_name.as_str()).is_err()
        {
            return Err(Failure::InviteInvalid);
        }
        fn field(text: &str) -> Result<[u8; 32], Failure> {
            let mut out = [0; 32];
            if !text.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                || hex::decode_to_slice(text, &mut out).is_err()
            {
                return Err(Failure::InviteInvalid);
            }
            Ok(out)
        }
        let pin = field(&file.spki_sha256)?;
        let token = field(&file.token)?;
        if now >= file.expires_unix {
            return Err(Failure::InviteExpired);
        }
        Ok(Self { gateway: file.gateway, server_name: file.server_name, pin, token, expires_unix: file.expires_unix })
    }

    fn check_expiry(&self) -> Result<(), Failure> {
        if unix_seconds()? >= self.expires_unix { Err(Failure::InviteExpired) } else { Ok(()) }
    }
}

#[derive(Serialize)]
struct Handoff<'a> {
    v: u8,
    local_port: u16,
    relay_passphrase: &'a str,
}

#[cfg(unix)]
fn private_output_is_pipe() -> bool {
    use std::{mem::MaybeUninit, os::fd::AsRawFd};
    let mut status = MaybeUninit::<libc::stat>::uninit();
    // stdout is borrowed; fstat fills the stat only on success.
    unsafe {
        libc::fstat(io::stdout().as_raw_fd(), status.as_mut_ptr()) == 0
            && status.assume_init().st_mode & libc::S_IFMT == libc::S_IFIFO
    }
}

#[cfg(windows)]
fn private_output_is_pipe() -> bool {
    use windows_sys::Win32::{Storage::FileSystem::{FILE_TYPE_PIPE, GetFileType}, System::Console::{GetStdHandle, STD_OUTPUT_HANDLE}};
    // This only checks the handle type; launcher-owned inheritance and identity readback are a separate gate.
    unsafe { GetFileType(GetStdHandle(STD_OUTPUT_HANDLE)) == FILE_TYPE_PIPE }
}

fn send_handoff(port: u16, passphrase: &str) -> Result<(), Failure> {
    let mut pipe = io::stdout().lock();
    serde_json::to_writer(&mut pipe, &Handoff { v: 1, local_port: port, relay_passphrase: passphrase })
        .map_err(|_| Failure::HandoffRefused)?;
    pipe.write_all(b"\n").and_then(|()| pipe.flush()).map_err(|_| Failure::HandoffRefused)
}

struct Remote<'a> {
    endpoints: [Option<quinn::Endpoint>; 2],
    addresses: Vec<SocketAddr>,
    invite: &'a Invite,
}

struct Active {
    conn: quinn::Connection,
    terminal: quinn::RecvStream,
    ticket: [u8; 32],
    relay_passphrase: String,
}

enum AttemptError {
    Link,
    Refused(Failure),
}

enum DialError {
    TimedOut,
    Failed(AttemptError),
}

// Tokio's timeout polls the operation first. For Join, a ready result must
// not authorize sending the player token or starting Core at the cutoff.
async fn before_deadline<T>(deadline: Instant, operation: impl Future<Output = T>) -> Result<T, ()> {
    use std::{future::poll_fn, task::Poll};
    tokio::pin!(operation);
    tokio::select! {
        biased;
        _ = sleep_until(deadline) => Err(()),
        result = poll_fn(|cx| {
            if Instant::now() >= deadline {
                Poll::Ready(Err(()))
            } else {
                operation.as_mut().poll(cx).map(Ok)
            }
        }) => result,
    }
}

fn require_before(deadline: Instant) -> Result<(), AttemptError> {
    (Instant::now() < deadline).then_some(()).ok_or(AttemptError::Link)
}

impl Remote<'_> {
    fn new(invite: &Invite, addresses: Vec<SocketAddr>) -> Remote<'_> {
        let bind = |address| quinn::Endpoint::client(address).ok();
        let v4 = addresses.iter().any(SocketAddr::is_ipv4)
            .then(|| bind((Ipv4Addr::UNSPECIFIED, 0).into())).flatten();
        let v6 = addresses.iter().any(SocketAddr::is_ipv6)
            .then(|| bind((Ipv6Addr::UNSPECIFIED, 0).into())).flatten();
        Remote { endpoints: [v4, v6], addresses, invite }
    }

    async fn dial(&self, deadline: Instant) -> Result<quinn::Connection, DialError> {
        let refused = |reason| DialError::Failed(AttemptError::Refused(reason));
        let mut timed_out = false;
        for (index, address) in self.addresses.iter().copied().enumerate() {
            let Some(endpoint) = &self.endpoints[usize::from(address.is_ipv6())] else { continue };
            let now = Instant::now();
            let time_left = deadline.saturating_duration_since(now);
            if time_left.is_zero() {
                break;
            }
            // A silent first address must leave time for all remaining answers. Identity
            // failure is terminal, and an abandoned handshake never owns the next attempt's flag.
            let remaining = u32::try_from(self.addresses.len() - index).unwrap_or(u32::MAX);
            let address_deadline = now + time_left / remaining;
            let failed_identity = Arc::new(AtomicBool::new(false));
            let config = tls::player_config(self.invite.pin, Arc::clone(&failed_identity)).map_err(refused)?;
            if Instant::now() >= address_deadline {
                timed_out = true;
                continue;
            }
            let Ok(connecting) = endpoint.connect_with(config, address, &self.invite.server_name) else { continue };
            match before_deadline(address_deadline, connecting).await {
                Ok(Ok(conn)) if Instant::now() < address_deadline => return Ok(conn),
                Ok(Ok(conn)) => {
                    conn.close(CLOSE_ABORT.into(), b"");
                    timed_out = true;
                }
                _ if failed_identity.load(Ordering::Acquire) => return Err(refused(Failure::ServerKeyMismatch)),
                Err(_) | Ok(Err(quinn::ConnectionError::TimedOut)) => timed_out = true,
                _ => {}
            }
        }
        Err(if timed_out { DialError::TimedOut } else { DialError::Failed(AttemptError::Link) })
    }

    async fn connect(&self, ticket: Option<[u8; 32]>, deadline: Instant) -> Result<Active, AttemptError> {
        use AttemptError::{Link, Refused};
        let now = Instant::now();
        let fresh = ticket.is_none();
        let deadline = if fresh { deadline } else { deadline.min(now + RESUME_ATTEMPT_TIMEOUT) };
        let mut dial_rounds = 0;
        let dial = loop {
            self.invite.check_expiry().map_err(Refused)?;
            dial_rounds += 1;
            let phase_end = deadline.min(Instant::now() + tls::HANDSHAKE_BUDGET);
            match self.dial(phase_end).await {
                // An expired pinned handshake has not sent a player token or reserved a
                // relay seat. Retry just that stage within the original explicit Join.
                Err(DialError::TimedOut) if fresh && dial_rounds < FRESH_DIAL_ROUNDS
                    && Instant::now() < deadline => continue,
                Err(DialError::TimedOut) => break Err(Link),
                Err(DialError::Failed(error)) => break Err(error),
                Ok(conn) => break Ok(conn),
            }
        };
        let dial_done = Instant::now();
        let conn = match dial {
            Ok(conn) => conn,
            Err(error) => {
                if fresh {
                    emit(json!({"event": "join_setup", "outcome": "dial_failed",
                                "dial_rounds": dial_rounds, "dial_ms": (dial_done - now).as_millis()}));
                }
                return Err(error);
            }
        };
        if require_before(deadline).is_err() {
            conn.close(CLOSE_ABORT.into(), b"");
            return Err(Link);
        }
        if !conn.max_datagram_size().is_some_and(|size| size >= MIN_QUIC_DATAGRAM) {
            conn.close(CLOSE_ABORT.into(), b"");
            return Err(Refused(Failure::VersionMismatch));
        }
        let mut outcome = before_deadline(deadline, async {
            self.invite.check_expiry().map_err(Refused)?;
            let (mut send, mut terminal) = conn.open_bi().await.map_err(|_| Link)?;
            let request = Request::player(self.invite.token, ticket);
            require_before(deadline)?;
            write_control(&mut send, &request).await.map_err(control_error)?;
            send.finish().map_err(|_| Link)?;
            match read_control(&mut terminal).await.map_err(control_error)? {
                Reply::Ready { resume, relay_passphrase } => {
                    if !(12..=128).contains(&relay_passphrase.len()) || relay_passphrase.contains('\0') {
                        return Err(Refused(Failure::HandoffRefused));
                    }
                    require_before(deadline)?;
                    Ok((terminal, resume, relay_passphrase))
                }
                Reply::Refused { reason } => Err(Refused(reason)),
            }
        }).await;
        if Instant::now() >= deadline {
            outcome = Err(());
        }
        if fresh {
            let setup = if matches!(&outcome, Ok(Ok(_))) { "ready" } else { "authorization_failed" };
            emit(json!({"event": "join_setup", "outcome": setup,
                        "dial_rounds": dial_rounds, "dial_ms": (dial_done - now).as_millis(),
                        "authorization_ms": dial_done.elapsed().as_millis()}));
        }
        match outcome {
            Ok(Ok((terminal, ticket, relay_passphrase))) => {
                Ok(Active { conn, terminal, ticket, relay_passphrase })
            }
            result => {
                conn.close(CLOSE_ABORT.into(), b"");
                Err(match result { Ok(Err(err)) => err, _ => Link })
            }
        }
    }
}

fn control_error(reason: Failure) -> AttemptError {
    if reason == Failure::NetworkLost { AttemptError::Link } else { AttemptError::Refused(reason) }
}

async fn terminal_reason(read: &mut quinn::RecvStream) -> Failure {
    match read_control(read).await {
        Ok(Reply::Refused { reason }) => reason,
        Ok(Reply::Ready { .. }) => Failure::HandoffRefused,
        Err(reason) => reason,
    }
}

async fn report(
    counters: &CounterScope<'_>,
    invite: &Invite,
    #[cfg(feature = "lab-diagnosis")] lab_path: Option<&LabPath<'_>>,
) -> Result<(), Failure> {
    let mut tick = interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        tick.tick().await;
        counters.periodic();
        #[cfg(feature = "lab-diagnosis")]
        if let Some(path) = lab_path {
            path.sample(LabPathPhase::Periodic);
        }
        invite.check_expiry()?;
    }
}

async fn stop_requested() -> io::Result<()> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut term = signal(SignalKind::terminate())?;
        tokio::select! { result = tokio::signal::ctrl_c() => result, _ = term.recv() => Ok(()) }
    }
    #[cfg(windows)]
    { tokio::signal::ctrl_c().await }
}

async fn drain_before(
    endpoints: impl Iterator<Item = impl Future<Output = ()>>,
    grace: impl Future<Output = ()>,
) -> bool {
    tokio::select! {
        biased;
        _ = async {
            for endpoint in endpoints {
                endpoint.await;
            }
        } => true,
        _ = grace => false,
    }
}

fn local_port_error(err: &io::Error) -> Failure {
    if err.kind() == io::ErrorKind::AddrInUse || (cfg!(windows) && err.raw_os_error() == Some(10_013)) {
        Failure::LocalPortInUse
    } else {
        Failure::HandoffRefused
    }
}

fn clear_waiting(udp: &UdpSocket, metrics: &Metrics) -> Result<(), Failure> {
    // Loopback datagrams can be queued by the kernel during an outage. Discard them, not replay
    // them on the new connection. Bound even this drain if a local sender never yields.
    let mut buf = [0u8; 1_401];
    for skipped in 0..4_096 {
        match udp.try_recv(&mut buf) {
            Ok(_) => {},
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                metrics.record_resume_discards(skipped);
                return Ok(());
            }
            // Winsock reports datagram truncation as an error after consuming it.
            Err(err) if cfg!(windows) && err.raw_os_error() == Some(10_040) => {},
            Err(_) => {
                metrics.record_resume_discards(skipped);
                return Err(Failure::HandoffRefused);
            }
        }
    }
    metrics.record_resume_discards(4_096);
    Err(Failure::HandoffRefused)
}

async fn reopen(remote: &Remote<'_>, ticket: [u8; 32], end: Instant) -> Result<Active, Failure> {
    let mut base = 250;
    loop {
        let mut random = [0u8; 2];
        getrandom::getrandom(&mut random).map_err(|_| Failure::Configuration)?;
        let jitter = u64::from(u16::from_le_bytes(random)) % (base / 4 + 1);
        let next = Instant::now() + Duration::from_millis((base + jitter).min(2_000));
        if next >= end {
            return Err(Failure::NetworkLost);
        }
        sleep_until(next).await;
        match remote.connect(Some(ticket), end).await {
            Ok(active) => return Ok(active),
            Err(AttemptError::Refused(reason)) => return Err(reason),
            Err(AttemptError::Link) => base = (2 * base).min(2_000),
        }
    }
}

pub(crate) async fn run(args: PlayerArgs) -> Result<(), Failure> {
    let invite = Invite::load(&args.invite)?;
    if args.handoff_stdout && !private_output_is_pipe() {
        return Err(Failure::HandoffRefused);
    }
    let local = local_udp(args.local_port).map_err(|err| local_port_error(&err))?;
    let port = local.local_addr().map_err(|_| Failure::HandoffRefused)?.port();
    if port == args.local_peer_port {
        return Err(Failure::HandoffRefused);
    }
    local.connect(SocketAddrV4::new(Ipv4Addr::LOCALHOST, args.local_peer_port)).await.map_err(|_| Failure::HandoffRefused)?;
    emit(json!({"event":"listening", "port":port}));
    state("connecting");

    let stop = stop_requested();
    tokio::pin!(stop);
    let deadline = Instant::now() + FRESH_JOIN_TIMEOUT;
    let addresses = tokio::select! {
        result = before_deadline(deadline, tokio::net::lookup_host(&invite.gateway)) =>
            result.map_err(|_| Failure::ServerUnreachable)?.map_err(|_| Failure::ServerUnreachable)?
                .collect(),
        result = &mut stop => return result.map_err(|_| Failure::HandoffRefused),
    };
    let remote = Remote::new(&invite, addresses);
    let mut active = tokio::select! {
        attempt = remote.connect(None, deadline) => match attempt {
            Ok(active) => active,
            Err(AttemptError::Link) => return Err(Failure::ServerUnreachable),
            Err(AttemptError::Refused(reason)) => return Err(reason),
        },
        result = &mut stop => return result.map_err(|_| Failure::HandoffRefused),
    };
    if require_before(deadline).is_err() {
        active.conn.close(CLOSE_ABORT.into(), b"");
        return Err(Failure::ServerUnreachable);
    }
    let metrics = Metrics::default();
    if args.handoff_stdout {
        send_handoff(port, &active.relay_passphrase)?;
    }
    let mut resumed = false;

    loop {
        let Active { conn, mut terminal, ticket, relay_passphrase: _ } = active;
        #[cfg(feature = "lab-diagnosis")]
        let lab_path = LabPath::new(&conn, PEER_LABEL);
        let counters = metrics.ready(PEER_LABEL, resumed);
        state("tunnel_ready");
        let outcome = tokio::select! {
            biased;
            result = &mut stop => Err(result),
            reason = terminal_reason(&mut terminal) => Ok(reason),
            result = forward(&conn, &local, &metrics, Failure::HandoffRefused, None) =>
                Ok(result.err().unwrap_or(Failure::NetworkLost)),
            result = report(
                &counters, &invite,
                #[cfg(feature = "lab-diagnosis")] lab_path.as_ref(),
            ) => Ok(result.err().unwrap_or(Failure::InviteExpired)),
        };
        let reason = match outcome {
            Ok(reason) => reason,
            Err(result) => {
                // The select has dropped the forwarder and its queue. Close is best-effort.
                drop(local);
                #[cfg(feature = "lab-diagnosis")]
                if let Some(path) = &lab_path {
                    path.player_shutdown(LabShutdownStage::Begin);
                    path.sample(LabPathPhase::BeforeClose);
                }
                let deadline = Instant::now() + STOP_GRACE;
                conn.close(CLOSE_LEAVE.into(), b"");
                drop(terminal);
                counters.finish();
                #[cfg(feature = "lab-diagnosis")]
                if let Some(path) = &lab_path {
                    path.player_shutdown(LabShutdownStage::Wait);
                }
                let _drained = drain_before(
                    remote.endpoints.iter().flatten().map(quinn::Endpoint::wait_idle),
                    sleep_until(deadline),
                ).await;
                #[cfg(feature = "lab-diagnosis")]
                {
                    if let Some(path) = &lab_path {
                        path.player_shutdown(LabShutdownStage::End);
                        if _drained {
                            path.sample(LabPathPhase::AfterWait);
                        }
                    }
                    drop(lab_path);
                }
                drop(conn);
                drop(remote);
                state("stopped");
                return result.map_err(|_| Failure::HandoffRefused);
            }
        };
        #[cfg(feature = "lab-diagnosis")]
        if let Some(path) = &lab_path {
            path.sample(LabPathPhase::Final);
        }
        conn.close(CLOSE_ABORT.into(), b"");
        counters.finish();
        if reason != Failure::NetworkLost {
            return Err(reason);
        }
        failure(Failure::NetworkLost, true);
        state("reconnecting");
        // Gateway is the authoritative lease clock; this is the maximum local retry budget after detection.
        active = tokio::select! {
            result = reopen(&remote, ticket, Instant::now() + RESUME_WINDOW) => result?,
            result = &mut stop => return result.map_err(|_| Failure::HandoffRefused),
        };
        clear_waiting(&local, &metrics)?;
        resumed = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn invite(expires_unix: u64) -> InviteFile {
        InviteFile { gateway: "127.0.0.1:1234".into(), server_name: "gateway.test".into(),
            token: "a1".repeat(32), spki_sha256: "b2".repeat(32), expires_unix }
    }

    #[test]
    fn invite_checks_expiry_and_does_not_accept_redirect_syntax() {
        assert!(matches!(Invite::validate(invite(100), 100), Err(Failure::InviteExpired)));
        let mut malformed = invite(101);
        malformed.gateway = "https://gateway.test:1234".into();
        assert!(matches!(Invite::validate(malformed, 100), Err(Failure::InviteInvalid)));
        assert_eq!(Invite::validate(invite(101), 100).unwrap().pin, [0xb2; 32]);
    }

    #[tokio::test]
    async fn setup_expiry_wins_over_an_operation_that_is_already_ready() {
        use std::{cell::Cell, future::poll_fn, pin::pin, task::Poll};

        let deadline = Instant::now() + Duration::from_millis(30);
        let completed = Cell::new(false);
        let late_poll = Cell::new(false);
        let buffered = poll_fn(|_| {
            if completed.get() {
                late_poll.set(true);
                Poll::Ready("buffered completion")
            } else {
                Poll::Pending
            }
        });
        let mut setup = pin!(before_deadline(deadline, buffered));
        poll_fn(|cx| {
            assert!(setup.as_mut().poll(cx).is_pending());
            Poll::Ready(())
        }).await;
        sleep_until(deadline + Duration::from_millis(5)).await;
        completed.set(true);
        assert_eq!(setup.await, Err(()));
        assert!(!late_poll.get(), "late TLS or authorization work must not be polled");
        assert_eq!(
            before_deadline(Instant::now() + Duration::from_secs(1), std::future::ready("on time")).await,
            Ok("on time"),
        );
    }

    #[test]
    fn player_drain_has_one_grace_for_all_endpoints() {
        use std::{cell::Cell, future::poll_fn, pin::pin, task::{Context, Poll, Waker}};

        fn ready_when(ready: &Cell<bool>) -> impl Future<Output = ()> + '_ {
            poll_fn(|_| if ready.get() { Poll::Ready(()) } else { Poll::Pending })
        }

        let first_idle = Cell::new(false);
        let second_idle = Cell::new(false);
        let expired = Cell::new(false);
        let drain = || drain_before([&first_idle, &second_idle].into_iter().map(ready_when), ready_when(&expired));
        let mut cx = Context::from_waker(Waker::noop());

        let mut wait = pin!(drain());
        assert_eq!(wait.as_mut().poll(&mut cx), Poll::Pending);
        first_idle.set(true);
        assert_eq!(wait.as_mut().poll(&mut cx), Poll::Pending);
        expired.set(true);
        assert_eq!(wait.as_mut().poll(&mut cx), Poll::Ready(false));

        expired.set(false);
        let mut wait = pin!(drain());
        assert_eq!(wait.as_mut().poll(&mut cx), Poll::Pending);
        second_idle.set(true);
        assert_eq!(wait.as_mut().poll(&mut cx), Poll::Ready(true));
    }
}

#[cfg(test)]
mod dial_tests {
    use super::*;

    const NAME: &str = "gateway.test";

    fn expected(pin: [u8; 32]) -> Invite {
        Invite {
            gateway: String::new(),
            server_name: NAME.into(),
            token: [1; 32],
            pin,
            expires_unix: u64::MAX,
        }
    }

    #[tokio::test]
    async fn pinned_dial_reaches_second_answer_when_first_address_is_silent() {
        let silent = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let (server, pin) = tls::test_server(NAME);
        let addr = server.local_addr().unwrap();
        let invite = expected(pin);
        let remote = Remote::new(&invite, vec![silent.local_addr().unwrap(), addr]);
        let result = tokio::time::timeout(Duration::from_secs(3), async {
            tokio::join!(
                remote.dial(Instant::now() + Duration::from_secs(2)),
                async { server.accept().await.unwrap().await.unwrap() },
            )
        }).await.expect("address fallback within one bounded deadline");
        let Ok(connection) = result.0 else { panic!("second address did not authenticate") };
        assert_eq!(connection.remote_address(), addr);
    }

    #[tokio::test]
    async fn wrong_key_on_first_answer_refuses_without_trying_good_second_address() {
        let (wrong, _) = tls::test_server(NAME);
        let (right, pin) = tls::test_server(NAME);
        let invite = expected(pin);
        let remote = Remote::new(&invite, vec![wrong.local_addr().unwrap(), right.local_addr().unwrap()]);
        let accepting = tokio::spawn(async move {
            if let Some(incoming) = wrong.accept().await {
                let _ = incoming.await;
            }
        });
        assert!(matches!(
            remote.dial(Instant::now() + Duration::from_secs(2)).await,
            Err(DialError::Failed(AttemptError::Refused(Failure::ServerKeyMismatch)))
        ));
        assert!(tokio::time::timeout(Duration::from_millis(100), right.accept()).await.is_err());
        accepting.abort();
    }
}
