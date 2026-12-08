// SPDX-License-Identifier: GPL-3.0-only

use std::{
    collections::{HashMap, HashSet},
    fs::{self, File},
    io::{self, Read},
    net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use quinn::{Connection, ConnectionError, Endpoint, Incoming, SendStream, ServerConfig};
#[cfg(not(target_os = "linux"))]
use quinn::EndpointConfig;
use route_b_wire::{
    emit, forward, read_control, write_control, Failure, Metrics, Reply, Request, MIN_QUIC_DATAGRAM,
};
#[cfg(feature = "lab-diagnosis")]
use route_b_wire::{LabPath, LabPathPhase};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
#[cfg(not(target_os = "linux"))]
use socket2::SockRef;
use subtle::ConstantTimeEq;
use tokio::{
    net::UdpSocket,
    sync::oneshot,
    task::{JoinHandle, JoinSet},
    time::{interval_at, sleep_until, timeout, Instant, MissedTickBehavior},
};

use crate::audit::{Audit, Event};
#[cfg(target_os = "linux")]
use crate::egress::{Egress, PeerEgress};

const MAX_HANDSHAKES: usize = 32;
const MAX_PER_IP: usize = 4;
const MAX_VERIFIERS: usize = 256;
const MAX_CONFIG: usize = 16 * 1024;
const MAX_TOKEN_FILE: usize = 64 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(3);
const REPLY_TIMEOUT: Duration = Duration::from_millis(750);
const RELAY_REPLY_TIMEOUT: Duration = Duration::from_secs(4);
const FRESH_JOIN_SPACING: Duration = Duration::from_millis(60);
// Shared handshake buffer; Linux gives each authenticated path its own smaller buffer.
const GATEWAY_SEND_BUFFER: usize = 1024 * 1024;
const METRICS_PERIOD: Duration = Duration::from_secs(1);
const REFUSAL_PERIOD: Duration = Duration::from_secs(1);
const ACTIVITY_PERIOD: Duration = Duration::from_millis(250);
const TOKEN_REFRESH: Duration = Duration::from_millis(500);
const RESUME_WINDOW: Duration = Duration::from_secs(15);
// The supported relay profile uses the stock Core peer timeout. A dropped
// tunnel is not evidence that Core removed its peer or processed a Leave.
const RELAY_SEAT_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_STALE_RELAY_PACKETS: usize = 512;

type Secret = [u8; 32];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    listen: SocketAddr,
    relay: SocketAddrV4,
    certificate: PathBuf,
    private_key: PathBuf,
    relay_passphrase_file: PathBuf,
    tokens_file: PathBuf,
    audit_log: PathBuf,
    audit_key_file: PathBuf,
    max_players: usize,
}

impl Config {
    fn load(path: &Path) -> Result<Self, Failure> {
        let mut config: Self = serde_json::from_slice(&read_file(path, MAX_CONFIG)?)
            .map_err(|_| Failure::Configuration)?;
        if *config.relay.ip() != Ipv4Addr::LOCALHOST
            || config.relay.port() == 0
            || !(1..=15).contains(&config.max_players)
        {
            return Err(Failure::Configuration);
        }
        let directory = path.parent().ok_or(Failure::Configuration)?;
        for child in [
            &mut config.certificate,
            &mut config.private_key,
            &mut config.relay_passphrase_file,
            &mut config.tokens_file,
            &mut config.audit_log,
            &mut config.audit_key_file,
        ] {
            if child.as_os_str().is_empty() {
                return Err(Failure::Configuration);
            }
            if !child.is_absolute() {
                *child = directory.join(&*child);
            }
        }
        Ok(config)
    }
}

fn read_file(path: &Path, limit: usize) -> Result<Vec<u8>, Failure> {
    let metadata = fs::metadata(path).map_err(|_| Failure::Configuration)?;
    if !metadata.is_file() || metadata.len() > limit as u64 {
        return Err(Failure::Configuration);
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    File::open(path)
        .map_err(|_| Failure::Configuration)?
        .take((limit + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| Failure::Configuration)?;
    if bytes.len() > limit {
        return Err(Failure::Configuration);
    }
    Ok(bytes)
}

fn passphrase(path: &Path) -> Result<String, Failure> {
    let mut text = String::from_utf8(read_file(path, 130)?).map_err(|_| Failure::Configuration)?;
    if text.ends_with('\n') {
        text.pop();
        if text.ends_with('\r') {
            text.pop();
        }
    }
    if !(12..=128).contains(&text.len())
        || text.starts_with("CHANGE-ME")
        || text.contains(['\0', '\r', '\n'])
    {
        return Err(Failure::Configuration);
    }
    Ok(text)
}

fn decode_secret(hex: &str) -> Result<Secret, Failure> {
    let mut bytes = [0; 32];
    hex::decode_to_slice(hex, &mut bytes).map_err(|_| Failure::Configuration)?;
    Ok(bytes)
}

fn new_ticket() -> Result<Secret, Failure> {
    let mut bytes = [0; 32];
    getrandom::getrandom(&mut bytes).map_err(|_| Failure::Configuration)?;
    Ok(bytes)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TokenRecord {
    id: String,
    sha256: String,
    expires_unix: u64,
}

struct Verifier {
    id: String,
    digest: Secret,
    expires_unix: u64,
}

struct Tokens {
    revision: Secret,
    entries: Vec<Verifier>,
}

impl Tokens {
    fn load(path: &Path, previous: Option<&Secret>) -> Result<Option<Self>, Failure> {
        let bytes = read_file(path, MAX_TOKEN_FILE)?;
        let revision = Sha256::digest(&bytes).into();
        if previous == Some(&revision) {
            return Ok(None);
        }
        let records: Vec<TokenRecord> =
            serde_json::from_slice(&bytes).map_err(|_| Failure::Configuration)?;
        if records.len() > MAX_VERIFIERS {
            return Err(Failure::Configuration);
        }
        let mut entries = Vec::with_capacity(records.len());
        let mut digests = HashSet::with_capacity(records.len());
        for record in records {
            let digest = decode_secret(&record.sha256)?;
            if !(1..=64).contains(&record.id.len()) || !digests.insert(digest) {
                return Err(Failure::Configuration);
            }
            entries.push(Verifier {
                id: record.id,
                digest,
                expires_unix: record.expires_unix,
            });
        }
        entries.sort_unstable_by(|left, right| left.id.cmp(&right.id));
        if entries.windows(2).any(|pair| pair[0].id == pair[1].id) {
            return Err(Failure::Configuration);
        }
        Ok(Some(Self { revision, entries }))
    }

    fn find(&self, digest: &Secret) -> Option<&Verifier> {
        let mut result = None;
        for entry in &self.entries {
            if bool::from(entry.digest.ct_eq(digest)) {
                result = Some(entry);
            }
        }
        result
    }
}

fn unix_now() -> Result<u64, Failure> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| Failure::Configuration)?
        .as_secs())
}

struct Reservation {
    verifier: Secret,
    ticket: ResumeTicket,
    authenticated_at: Instant,
    hold_until: Instant,
}

enum ResumeTicket {
    Live(Secret),
    Expired(Secret),
    Retired,
}

impl Reservation {
    fn new(verifier: Secret, ticket: Secret, authenticated_at: Instant) -> Self {
        Self {
            verifier,
            ticket: ResumeTicket::Live(ticket),
            authenticated_at,
            hold_until: authenticated_at,
        }
    }

    fn recent(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.authenticated_at) < RESUME_WINDOW
    }

    fn expire(&mut self, now: Instant) -> bool {
        if !self.recent(now) {
            if let ResumeTicket::Live(ticket) = self.ticket {
                self.ticket = ResumeTicket::Expired(ticket);
                return true;
            }
        }
        false
    }

    fn stopped_forwarding(&mut self, at: Option<Instant>) {
        if let Some(at) = at {
            self.hold_until = at + RELAY_SEAT_TIMEOUT;
        }
    }

    fn released(&self, now: Instant) -> bool {
        !matches!(self.ticket, ResumeTicket::Live(_)) && now >= self.hold_until
    }
}

#[derive(Debug, Eq, PartialEq)]
enum Plan {
    Join,
    Resume(usize),
}

fn admission_plan<'a>(
    leases: impl ExactSizeIterator<Item = &'a Reservation>,
    verifier: &Secret,
    proof: Option<&Secret>,
    max_players: usize,
    now: Instant,
) -> Result<Plan, Failure> {
    let seats = leases.len();
    let mut wrong_proof = false;
    for (index, lease) in leases.enumerate() {
        if !bool::from(lease.verifier.ct_eq(verifier)) {
            continue;
        }
        match (&lease.ticket, proof) {
            (ResumeTicket::Live(_), None) => return Err(Failure::HandoffRefused),
            (ResumeTicket::Live(ticket) | ResumeTicket::Expired(ticket), Some(proof)) => {
                if bool::from(ticket.ct_eq(proof)) {
                    return match lease.ticket {
                        ResumeTicket::Live(_) if lease.recent(now) => Ok(Plan::Resume(index)),
                        _ => Err(Failure::NetworkLost),
                    };
                }
                wrong_proof = true;
            }
            _ => {}
        }
    }
    if proof.is_some() {
        Err(if wrong_proof { Failure::HandoffRefused } else { Failure::NetworkLost })
    } else if seats >= max_players {
        Err(Failure::ServerFull)
    } else {
        Ok(Plan::Join)
    }
}

struct Lease {
    reservation: Reservation,
    id: String,
    peer: u64,
    relay: Arc<UdpSocket>,
    metrics: Arc<Metrics>,
    active: Option<Active>,
}

struct Ready {
    at: Instant,
    reply: Reply,
}

struct Active {
    conn: Connection,
    stop: Option<oneshot::Sender<Stop>>,
    task: JoinHandle<Exit>,
    sample_at: Instant,
    frames: [u64; 6],
    #[cfg(target_os = "linux")]
    egress: PeerEgress,
}

impl Active {
    fn start(
        conn: Connection,
        send: SendStream,
        relay: Arc<UdpSocket>,
        peer: u64,
        metrics: Arc<Metrics>,
        resumed: bool,
        ready: Ready,
        #[cfg(target_os = "linux")] egress: PeerEgress,
    ) -> Self {
        let (stop, stopped) = oneshot::channel();
        let frames = authenticated_frames(&conn);
        let sample_at = Instant::now();
        let task = tokio::spawn(tunnel(conn.clone(), send, relay, peer, metrics, resumed, ready, stopped));
        Self {
            conn,
            stop: Some(stop),
            task,
            sample_at,
            frames,
            #[cfg(target_os = "linux")]
            egress,
        }
    }

    fn sample(&mut self, reservation: &mut Reservation, now: Instant) {
        #[cfg(target_os = "linux")]
        if self.conn.close_reason().is_none() && self.egress.refresh(&self.conn).is_err() {
            self.request_stop(Stop::Refuse(Failure::NetworkLost));
        }
        let current = authenticated_frames(&self.conn);
        if current != self.frames {
            // The activity was somewhere in this interval. Using its start
            // can shorten, but cannot extend, the reconnect deadline.
            reservation.authenticated_at = reservation.authenticated_at.max(self.sample_at);
            self.frames = current;
        }
        self.sample_at = now;
    }

    fn request_stop(&mut self, command: Stop) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(command);
        }
    }
}

fn authenticated_frames(conn: &Connection) -> [u64; 6] {
    // Use decoded frames, not udp_rx: receiving an unverified UDP packet is
    // not evidence of authenticated path activity.
    let rx = conn.stats().frame_rx;
    [rx.acks, rx.ping, rx.datagram, rx.stream, rx.path_response, rx.connection_close]
}

#[derive(Clone, Copy)]
enum Stop {
    Replace,
    Refuse(Failure),
    Shutdown,
}

#[derive(Clone, Copy)]
enum ExitKind {
    Suspended,
    Left,
    Refused(Failure),
    Closed,
}

struct Exit {
    kind: ExitKind,
    forwarding_stopped_at: Option<Instant>,
}

impl ExitKind {
    fn ordered(order: Result<Stop, oneshot::error::RecvError>, conn: &Connection) -> Self {
        match order {
            Ok(Stop::Refuse(reason)) => Self::Refused(reason),
            Ok(Stop::Replace) if Self::explicit_leave(conn) => Self::Left,
            _ => Self::Closed,
        }
    }

    fn explicit_leave(conn: &Connection) -> bool {
        matches!(conn.close_reason(), Some(ConnectionError::ApplicationClosed(close))
            if close.error_code == quinn::VarInt::from_u32(0) && close.reason.is_empty())
    }

    fn transport(conn: &Connection) -> Self {
        if Self::explicit_leave(conn) {
            Self::Left
        } else {
            Self::Suspended
        }
    }
}

async fn tunnel(
    conn: Connection,
    mut send: SendStream,
    relay: Arc<UdpSocket>,
    peer: u64,
    metrics: Arc<Metrics>,
    resumed: bool,
    ready: Ready,
    mut stopped: oneshot::Receiver<Stop>,
) -> Exit {
    #[cfg(feature = "lab-diagnosis")]
    let lab_path = LabPath::new(&conn, peer);
    let early = tokio::select! {
        biased;
        order = &mut stopped => Some(ExitKind::ordered(order, &conn)),
        // No Ready bytes have been offered, so a fresh lease cannot have a usable ticket.
        _ = conn.closed() => Some(if resumed { ExitKind::transport(&conn) } else { ExitKind::Closed }),
        _ = sleep_until(ready.at) => None,
    };
    let early = match early {
        Some(kind) => Some(kind),
        None => tokio::select! {
            biased;
            order = &mut stopped => Some(ExitKind::ordered(order, &conn)),
            result = timeout(REQUEST_TIMEOUT, write_control(&mut send, &ready.reply)) => {
                // Once a write was attempted it may have reached the helper.
                if matches!(result, Ok(Ok(()))) { None } else { Some(ExitKind::transport(&conn)) }
            }
        },
    };
    drop(ready);
    let (kind, forwarding_stopped_at) = if let Some(kind) = early {
        (kind, None)
    } else {
        let counters = metrics.ready(peer, resumed);
        let sent_before = metrics.udp_datagrams_sent();
        let mut reports = periodic(METRICS_PERIOD);
        let kind = {
            let pump = forward(&conn, &relay, &metrics, Failure::RelayDown, Some(RELAY_REPLY_TIMEOUT));
            tokio::pin!(pump);
            loop {
                tokio::select! {
                    biased;
                    order = &mut stopped => break ExitKind::ordered(order, &conn),
                    _ = send.stopped() => break ExitKind::transport(&conn),
                    result = &mut pump => break match result {
                        Ok(()) | Err(Failure::NetworkLost) => ExitKind::transport(&conn),
                        Err(reason) => ExitKind::Refused(reason),
                    },
                    _ = reports.tick() => {
                        counters.periodic();
                        #[cfg(feature = "lab-diagnosis")]
                        if let Some(path) = &lab_path {
                            path.sample(LabPathPhase::Periodic);
                        }
                    }
                }
            }
        }; // Drop the old forwarder, including its queued frames, before closing.
        let stopped_at = (metrics.udp_datagrams_sent() != sent_before).then(Instant::now);
        counters.finish();
        (kind, stopped_at)
    };
    #[cfg(feature = "lab-diagnosis")]
    {
        if let Some(path) = &lab_path {
            path.sample(LabPathPhase::Final);
        }
        drop(lab_path); // The refusal path takes ownership of the connection.
    }
    if let ExitKind::Refused(reason) = kind {
        emit(json!({"event": "failure", "peer": peer, "reason": reason, "message": reason.message()}));
        send_refusal(conn, send, reason).await;
    } else {
        conn.close(1u8.into(), b"");
    }
    Exit {
        kind,
        forwarding_stopped_at,
    }
}

fn periodic(period: Duration) -> tokio::time::Interval {
    let mut ticks = interval_at(Instant::now() + period, period);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
    ticks
}

struct Control {
    conn: Connection,
    send: SendStream,
    request: Result<Request, Failure>,
    authenticated_at: Instant,
}

async fn handshake(incoming: Incoming) -> Option<Control> {
    let connecting = incoming.accept().ok()?;
    let conn = timeout(CONNECT_TIMEOUT, connecting).await.ok()?.ok()?;
    let stream = match timeout(REQUEST_TIMEOUT, conn.accept_bi()).await {
        Ok(Ok(stream)) => stream,
        _ => {
            conn.close(1u8.into(), b"");
            return None;
        }
    };
    let (send, mut recv) = stream;
    let request = timeout(REQUEST_TIMEOUT, async {
        let request = read_control(&mut recv).await?;
        match recv.read(&mut [0; 1]).await {
            Ok(None) => Ok(request),
            _ => Err(Failure::HandoffRefused),
        }
    })
    .await
    .unwrap_or(Err(Failure::HandoffRefused));
    Some(Control {
        conn,
        send,
        request,
        authenticated_at: Instant::now(),
    })
}

async fn send_refusal(conn: Connection, mut send: SendStream, reason: Failure) {
    let _ = timeout(REPLY_TIMEOUT, async {
        if write_control(&mut send, &Reply::Refused { reason }).await.is_ok() && send.finish().is_ok() {
            let _ = send.stopped().await;
        }
    })
    .await;
    conn.close(1u8.into(), b"");
}

#[derive(Default)]
struct RefusalReports {
    unauthenticated: u64,
    authenticated: u64,
    resume_lost: u64,
    next_audit: Option<Instant>,
}

impl RefusalReports {
    // A known invite may get a durable refusal, but not on the input clock.
    fn note(&mut self, authenticated: bool, reason: Failure, now: Instant) -> bool {
        if !authenticated {
            self.unauthenticated = self.unauthenticated.saturating_add(1);
            return false;
        }
        self.authenticated = self.authenticated.saturating_add(1);
        if reason == Failure::NetworkLost {
            self.resume_lost = self.resume_lost.saturating_add(1);
        }
        if self.next_audit.is_some_and(|next| now < next) {
            return false;
        }
        self.next_audit = Some(now + REFUSAL_PERIOD);
        true
    }

    fn emit(&mut self) {
        let unauthenticated = std::mem::take(&mut self.unauthenticated);
        let authenticated = std::mem::take(&mut self.authenticated);
        let resume_lost = std::mem::take(&mut self.resume_lost);
        if unauthenticated != 0 || authenticated != 0 {
            emit(json!({"event": "refusals", "unauthenticated": unauthenticated, "authenticated": authenticated}));
        }
        if resume_lost != 0 {
            emit(json!({"event": "resume_refused", "reason": Failure::NetworkLost, "count": resume_lost}));
        }
    }
}

#[derive(Default)]
struct Pending {
    tasks: JoinSet<(IpAddr, Option<Control>)>,
    by_ip: HashMap<IpAddr, usize>,
    reports: RefusalReports,
}

impl Pending {
    fn incoming(&mut self, incoming: Incoming) {
        if !incoming.remote_address_validated() {
            if incoming.may_retry() {
                let _ = incoming.retry();
            } else {
                incoming.ignore();
            }
            return;
        }
        let ip = incoming.remote_address().ip();
        if self.tasks.len() >= MAX_HANDSHAKES || self.by_ip.get(&ip).copied().unwrap_or(0) >= MAX_PER_IP {
            incoming.refuse();
            return;
        }
        *self.by_ip.entry(ip).or_default() += 1;
        self.tasks.spawn(async move { (ip, handshake(incoming).await) });
    }

    fn finish(&mut self, ip: IpAddr) {
        if let std::collections::hash_map::Entry::Occupied(mut entry) = self.by_ip.entry(ip) {
            *entry.get_mut() -= 1;
            if *entry.get() == 0 {
                entry.remove();
            }
        }
    }

    fn refuse(&mut self, ip: IpAddr, control: Control, reason: Failure) {
        self.tasks.spawn(async move {
            send_refusal(control.conn, control.send, reason).await;
            (ip, None)
        });
    }
}

struct Gateway {
    config: Config,
    #[cfg(target_os = "linux")]
    egress: Arc<Egress>,
    relay_passphrase: String,
    tokens: Tokens,
    audit: Audit,
    leases: Vec<Lease>,
    next_peer: u64,
    next_fresh_join: Instant,
}

impl Gateway {
    fn audit(&mut self, event: Event, index: usize, reason: Option<Failure>) -> Result<(), Failure> {
        self.audit.record(event, Some(&self.leases[index].id), reason)
    }

    async fn service(&mut self, endpoint: &Endpoint, pending: &mut Pending) -> Result<(), Failure> {
        let mut activity = periodic(ACTIVITY_PERIOD);
        let mut refresh = periodic(TOKEN_REFRESH);
        let mut reports = periodic(REFUSAL_PERIOD);
        let shutdown = shutdown_signal();
        tokio::pin!(shutdown);
        loop {
            tokio::select! {
                biased;
                result = &mut shutdown => return result,
                _ = refresh.tick() => {
                    self.refresh_tokens()?;
                    self.maintain().await?;
                }
                _ = activity.tick() => self.maintain().await?,
                _ = reports.tick() => pending.reports.emit(),
                finished = pending.tasks.join_next(), if !pending.tasks.is_empty() => {
                    let (ip, control) = finished.ok_or(Failure::Configuration)?.map_err(|_| Failure::Configuration)?;
                    if let Some(control) = control {
                        self.maintain().await?;
                        self.admit(ip, control, pending).await?;
                    } else {
                        pending.finish(ip);
                    }
                }
                incoming = endpoint.accept() => {
                    pending.incoming(incoming.ok_or(Failure::Configuration)?);
                }
            }
        }
    }

    fn refresh_tokens(&mut self) -> Result<(), Failure> {
        if let Some(tokens) = Tokens::load(&self.config.tokens_file, Some(&self.tokens.revision))? {
            self.tokens = tokens;
        }
        Ok(())
    }

    async fn maintain(&mut self) -> Result<(), Failure> {
        let now = Instant::now();
        let unix = unix_now()?;
        let mut revocations = [None; 15];
        for (index, lease) in self.leases.iter_mut().enumerate() {
            if let Some(active) = lease.active.as_mut() {
                active.sample(&mut lease.reservation, now);
            }
            if !matches!(lease.reservation.ticket, ResumeTicket::Live(_)) {
                continue;
            }
            let stop = match self.tokens.find(&lease.reservation.verifier) {
                Some(entry) if entry.id == lease.id && entry.expires_unix > unix => None,
                Some(entry) if entry.id == lease.id => Some(Failure::InviteExpired),
                _ => Some(Failure::InviteRevoked),
            };
            if let Some(reason) = stop {
                lease.reservation.ticket = ResumeTicket::Retired;
                if let Some(active) = lease.active.as_mut() {
                    active.request_stop(Stop::Refuse(reason));
                }
                revocations[index] = stop;
            }
        }
        for (index, reason) in revocations.into_iter().enumerate() {
            if let Some(reason) = reason {
                self.audit(Event::Revoked, index, Some(reason))?;
            }
        }
        let mut index = 0;
        while index < self.leases.len() {
            let lease = &mut self.leases[index];
            let mut stopped_reason = None;
            if lease.active.as_ref().is_some_and(|active| active.task.is_finished()) {
                let active = lease.active.take().expect("finished active tunnel");
                let exit = active.task.await.map_err(|_| Failure::Configuration)?;
                lease.reservation.stopped_forwarding(exit.forwarding_stopped_at);
                if matches!(lease.reservation.ticket, ResumeTicket::Live(_)) {
                    match exit.kind {
                        ExitKind::Suspended => {
                            emit(json!({"event": "state", "state": "suspended", "peer": lease.peer}));
                        }
                        ExitKind::Left | ExitKind::Closed => stopped_reason = Some(None),
                        ExitKind::Refused(reason) => stopped_reason = Some(Some(reason)),
                    }
                }
            }
            if lease.active.is_none() && stopped_reason.is_none() && lease.reservation.expire(now) {
                let peer = lease.peer;
                self.audit(Event::Stopped, index, Some(Failure::NetworkLost))?;
                emit(json!({"event": "lease_expired", "peer": peer}));
            } else if let Some(reason) = stopped_reason {
                lease.reservation.ticket = ResumeTicket::Retired;
                self.audit(Event::Stopped, index, reason)?;
            }
            let lease = &self.leases[index];
            if lease.active.is_none() && lease.reservation.released(now) {
                self.leases.swap_remove(index);
            } else {
                index += 1;
            }
        }
        Ok(())
    }

    async fn admit(&mut self, ip: IpAddr, control: Control, pending: &mut Pending) -> Result<(), Failure> {
        let request = match &control.request {
            Ok(request) => request,
            &Err(reason) => {
                return Self::refuse(&mut self.audit, ip, control, pending, None, reason).await;
            }
        };
        let digest = Sha256::digest(request.token).into();
        let verifier = self.tokens.find(&digest);
        let id = verifier.map(|entry| entry.id.as_str());
        let now = Instant::now();
        let unix = unix_now()?;
        let plan = match verifier {
            _ if !request.compatible() => Err(Failure::VersionMismatch),
            None => Err(Failure::InviteInvalid),
            Some(entry) if entry.expires_unix <= unix => Err(Failure::InviteExpired),
            Some(_) if control.conn.max_datagram_size().unwrap_or(0) < MIN_QUIC_DATAGRAM => {
                Err(Failure::VersionMismatch)
            }
            Some(_) => admission_plan(
                self.leases.iter().map(|lease| &lease.reservation),
                &digest,
                request.resume.as_ref(),
                self.config.max_players,
                now,
            ),
        };
        let plan = match plan {
            Ok(plan) => plan,
            Err(reason) => return Self::refuse(&mut self.audit, ip, control, pending, id, reason).await,
        };
        #[cfg(target_os = "linux")]
        let egress = {
            let peer = match plan {
                Plan::Join => self.next_peer,
                Plan::Resume(index) => self.leases[index].peer,
            };
            match PeerEgress::new(&self.egress, &control.conn, peer) {
                Ok(egress) => egress,
                Err(_) => return Self::refuse(&mut self.audit, ip, control, pending, id, Failure::NetworkLost).await,
            }
        };
        let ticket = match new_ticket() {
            Ok(ticket) => ticket,
            Err(reason) => return Self::refuse(&mut self.audit, ip, control, pending, id, reason).await,
        };
        let event = match plan {
            Plan::Join => Event::Joined,
            Plan::Resume(_) => Event::Resumed,
        };
        let index = match plan {
            Plan::Join => {
                let relay = match crate::local_udp(0) {
                    Ok(relay) => relay,
                    Err(_) => {
                        return Self::refuse(&mut self.audit, ip, control, pending, id, Failure::RelayDown).await;
                    }
                };
                if relay.connect(self.config.relay).await.is_err() {
                    return Self::refuse(&mut self.audit, ip, control, pending, id, Failure::RelayDown).await;
                }
                let peer = self.next_peer;
                self.next_peer += 1;
                let index = self.leases.len();
                self.leases.push(Lease {
                    reservation: Reservation::new(digest, ticket, control.authenticated_at),
                    id: id.expect("authorized token record").to_owned(),
                    peer,
                    relay: Arc::new(relay),
                    metrics: Arc::new(Metrics::default()),
                    active: None,
                });
                index
            }
            Plan::Resume(index) => {
                let lease = &mut self.leases[index];
                lease.reservation.ticket = ResumeTicket::Retired; // Consume before giving up the old forwarder.
                if let Some(mut active) = lease.active.take() {
                    active.request_stop(Stop::Replace);
                    let exit = active.task.await.map_err(|_| Failure::Configuration)?;
                    lease.reservation.stopped_forwarding(exit.forwarding_stopped_at);
                    let stopped = match exit.kind {
                        ExitKind::Left => Some(None),
                        ExitKind::Refused(reason) => Some(Some(reason)),
                        _ => None,
                    };
                    if let Some(reason) = stopped {
                        self.audit.record(Event::Stopped, Some(&lease.id), reason)?;
                        return Self::refuse(&mut self.audit, ip, control, pending, id, Failure::NetworkLost).await;
                    }
                }
                if !drain_relay(&lease.relay) {
                    return Self::refuse(&mut self.audit, ip, control, pending, id, Failure::RelayDown).await;
                }
                lease.reservation.ticket = ResumeTicket::Live(ticket);
                lease.reservation.authenticated_at = control.authenticated_at;
                index
            }
        };
        if let Err(reason) = self.audit(event, index, None) {
            send_refusal(control.conn, control.send, reason).await;
            return Err(reason);
        }
        let resumed = matches!(event, Event::Resumed);
        let now = Instant::now();
        let ready_at = if resumed {
            now
        } else {
            // Stagger only fresh, authorized Joins. The relay sends new membership and
            // roster traffic to every player for each Join. Reserve a clock slot, not a
            // wait on another link: an admitted peer's network cannot hold later slots.
            let at = self.next_fresh_join.max(now);
            self.next_fresh_join = at + FRESH_JOIN_SPACING;
            at
        };
        let lease = &mut self.leases[index];
        lease.active = Some(Active::start(
            control.conn,
            control.send,
            Arc::clone(&lease.relay),
            lease.peer,
            Arc::clone(&lease.metrics),
            resumed,
            Ready {
                at: ready_at,
                reply: Reply::Ready {
                    resume: ticket,
                    relay_passphrase: self.relay_passphrase.clone(),
                },
            },
            #[cfg(target_os = "linux")]
            egress,
        ));
        pending.finish(ip);
        Ok(())
    }

    async fn refuse(
        audit: &mut Audit,
        ip: IpAddr,
        control: Control,
        pending: &mut Pending,
        id: Option<&str>,
        reason: Failure,
    ) -> Result<(), Failure> {
        if pending.reports.note(id.is_some(), reason, Instant::now()) {
            if let Err(unhealthy) = audit.record(Event::Refused, id, Some(reason)) {
                send_refusal(control.conn, control.send, unhealthy).await;
                return Err(unhealthy);
            }
        }
        pending.refuse(ip, control, reason);
        Ok(())
    }

    async fn stop(&mut self, reason: Option<Failure>) -> Result<(), Failure> {
        let command = reason.map_or(Stop::Shutdown, Stop::Refuse);
        for lease in &mut self.leases {
            if let Some(active) = lease.active.as_mut() {
                active.request_stop(command);
            }
        }
        for lease in &mut self.leases {
            if let Some(active) = lease.active.take() {
                let _ = active.task.await;
            }
        }
        self.audit.record(Event::Stopped, None, reason)
    }
}

fn drain_relay(relay: &UdpSocket) -> bool {
    let mut packet = [0; 1401];
    for _ in 0..MAX_STALE_RELAY_PACKETS {
        match relay.try_recv(&mut packet) {
            Ok(_) => {}
            // Winsock dequeues an oversized UDP packet but reports WSAEMSGSIZE.
            Err(error) if cfg!(windows) && error.raw_os_error() == Some(10040) => {}
            Err(error) => return error.kind() == io::ErrorKind::WouldBlock,
        }
    }
    false
}

async fn shutdown_signal() -> Result<(), Failure> {
    #[cfg(unix)]
    {
        let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .map_err(|_| Failure::Configuration)?;
        tokio::select! {
            result = tokio::signal::ctrl_c() => result.map_err(|_| Failure::Configuration),
            _ = terminate.recv() => Ok(()),
        }
    }
    #[cfg(not(unix))]
    {
        tokio::signal::ctrl_c().await.map_err(|_| Failure::Configuration)
    }
}

struct BoundGateway {
    endpoint: Endpoint,
    send_buffer: usize,
    #[cfg(target_os = "linux")]
    egress: Arc<Egress>,
}

#[cfg(target_os = "linux")]
fn bind_gateway(tls: ServerConfig, listen: SocketAddr, max_players: usize) -> io::Result<BoundGateway> {
    let (endpoint, send_buffer, egress) = Egress::bind(
        tls, listen, GATEWAY_SEND_BUFFER, GATEWAY_SEND_BUFFER / max_players.max(2),
    )?;
    Ok(BoundGateway { endpoint, send_buffer, egress })
}

#[cfg(not(target_os = "linux"))]
fn bind_gateway(tls: ServerConfig, listen: SocketAddr, _: usize) -> io::Result<BoundGateway> {
    let udp = std::net::UdpSocket::bind(listen)?;
    let socket = SockRef::from(&udp);
    socket.set_send_buffer_size(GATEWAY_SEND_BUFFER)?;
    // OS limits may clamp the request. Report the effective size, not the requested value.
    let send_buffer = socket.send_buffer_size()?;
    let runtime = quinn::default_runtime().ok_or_else(|| io::Error::other("no async runtime found"))?;
    let endpoint = Endpoint::new(EndpointConfig::default(), Some(tls), udp, runtime)?;
    Ok(BoundGateway { endpoint, send_buffer })
}

pub(crate) async fn run(path: PathBuf) -> Result<(), Failure> {
    let config = Config::load(&path)?;
    let relay_passphrase = passphrase(&config.relay_passphrase_file)?;
    let tokens = Tokens::load(&config.tokens_file, None)?.ok_or(Failure::Configuration)?;
    let key_file = read_file(&config.audit_key_file, 66)?;
    let key = decode_secret(std::str::from_utf8(&key_file).map_err(|_| Failure::Configuration)?.trim())?;
    let tls = crate::tls::gateway_config(&config.certificate, &config.private_key)?;
    let audit = Audit::open(&config.audit_log, key)?;
    let bound = bind_gateway(tls, config.listen, config.max_players).map_err(|error| {
        if error.kind() == io::ErrorKind::AddrInUse {
            emit(json!({"event": "bind_failure", "reason": "listen_address_in_use",
                        "message": "The gateway listening address is already in use. Stop the other gateway or choose another port."}));
        }
        Failure::Configuration
    })?;
    let endpoint = bound.endpoint;
    let port = endpoint.local_addr().map_err(|_| Failure::Configuration)?.port();
    let mut gateway = Gateway {
        leases: Vec::with_capacity(config.max_players),
        config,
        relay_passphrase,
        tokens,
        audit,
        next_peer: 1,
        next_fresh_join: Instant::now(),
        #[cfg(target_os = "linux")]
        egress: bound.egress,
    };
    let mut pending = Pending::default();
    emit(json!({"event": "listening", "port": port, "send_buffer_bytes": bound.send_buffer}));
    let result = gateway.service(&endpoint, &mut pending).await;
    pending.tasks.abort_all();
    let stopped = gateway.stop(result.as_ref().err().copied()).await;
    endpoint.close(1u8.into(), b"");
    let _ = timeout(REPLY_TIMEOUT, endpoint.wait_idle()).await;
    // The final audit append can fail even when a different error ended service.
    stopped.and(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(
        leases: &[Reservation],
        verifier: u8,
        proof: Option<u8>,
        now: Instant,
    ) -> Result<Plan, Failure> {
        admission_plan(leases.iter(), &[verifier; 32], proof.map(|p| [p; 32]).as_ref(), 1, now)
    }

    #[test]
    fn duplicate_never_evicts_and_resume_requires_recent_own_unspent_ticket() {
        let now = Instant::now();
        let mut leases = [Reservation::new([1; 32], [2; 32], now)];
        assert_eq!(plan(&leases, 1, None, now), Err(Failure::HandoffRefused));
        assert_eq!(plan(&leases, 3, Some(2), now), Err(Failure::NetworkLost));
        assert_eq!(plan(&leases, 1, Some(3), now), Err(Failure::HandoffRefused));
        assert_eq!(plan(&leases, 1, Some(2), now + RESUME_WINDOW), Err(Failure::NetworkLost));
        assert_eq!(plan(&leases, 1, Some(3), now + RESUME_WINDOW), Err(Failure::HandoffRefused));
        assert_eq!(plan(&leases, 1, Some(2), now + RESUME_WINDOW - Duration::from_millis(1)), Ok(Plan::Resume(0)));
        leases[0].ticket = ResumeTicket::Live([3; 32]);
        assert_eq!(plan(&leases, 1, Some(2), now), Err(Failure::HandoffRefused));
        assert_eq!(plan(&leases, 1, Some(3), now), Ok(Plan::Resume(0)));
    }

    #[test]
    fn lost_and_retired_tunnels_reserve_possible_relay_seats() {
        let now = Instant::now();
        let mut leases = [Reservation::new([1; 32], [2; 32], now)];
        let last_send = now + Duration::from_secs(4);
        leases[0].stopped_forwarding(Some(last_send));
        assert_eq!(plan(&leases, 3, None, now + RESUME_WINDOW), Err(Failure::ServerFull));
        assert!(leases[0].expire(now + RESUME_WINDOW));
        assert!(!leases[0].expire(now + RESUME_WINDOW));
        assert!(!leases[0].released(now + RESUME_WINDOW));
        assert_eq!(plan(&leases, 1, Some(2), now + RESUME_WINDOW), Err(Failure::NetworkLost));
        assert_eq!(plan(&leases, 1, Some(3), now + RESUME_WINDOW), Err(Failure::HandoffRefused));
        assert_eq!(plan(&leases, 1, None, now + RESUME_WINDOW), Err(Failure::ServerFull));
        assert!(leases[0].released(last_send + RELAY_SEAT_TIMEOUT));
        assert_eq!(plan(&[], 1, Some(2), last_send + RELAY_SEAT_TIMEOUT), Err(Failure::NetworkLost));
        assert_eq!(plan(&[], 1, None, last_send + RELAY_SEAT_TIMEOUT), Ok(Plan::Join));
    }

    #[test]
    fn retained_expired_seat_does_not_shadow_a_fresh_explicit_join() {
        let now = Instant::now();
        let after = now + RESUME_WINDOW;
        let mut old = Reservation::new([1; 32], [2; 32], now);
        assert!(old.expire(after));
        let leases = [old, Reservation::new([1; 32], [3; 32], after)];
        assert_eq!(plan(&leases, 1, Some(2), after), Err(Failure::NetworkLost));
        assert_eq!(plan(&leases, 1, Some(3), after), Ok(Plan::Resume(1)));
    }

    #[test]
    fn refusal_burst_cannot_spend_durable_budget_or_hide_expired_resume_evidence() {
        let mut reports = RefusalReports::default();
        let now = Instant::now();
        for _ in 0..10_000 {
            assert!(!reports.note(false, Failure::InviteInvalid, now));
        }
        assert!(reports.note(true, Failure::HandoffRefused, now));
        for _ in 0..10_000 {
            assert!(!reports.note(true, Failure::HandoffRefused, now));
        }
        assert!(!reports.note(true, Failure::NetworkLost, now));
        assert_eq!(reports.unauthenticated, 10_000);
        assert_eq!(reports.authenticated, 10_002);
        assert_eq!(reports.resume_lost, 1);
        assert!(reports.note(true, Failure::ServerFull, now + REFUSAL_PERIOD));
    }
}

#[cfg(test)]
mod ready_tests {
    use super::*;

    #[tokio::test]
    async fn fresh_retry_reuses_capacity_when_prior_link_closed_before_ready() {
        const NAME: &str = "route-b.test";
        let (tls, pin) = crate::tls::test_server_config(NAME);
        let bound = bind_gateway(tls, "127.0.0.1:0".parse().unwrap(), 1).unwrap();
        let client = Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
        let pin_config = crate::tls::player_config(pin, Arc::default()).unwrap();
        let relay = crate::local_udp(0).unwrap();
        let dir = std::env::temp_dir().join(format!("route-b-ready-{}", hex::encode(new_ticket().unwrap())));
        fs::create_dir(&dir).unwrap();
        struct Scratch(PathBuf);
        impl Drop for Scratch {
            fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); }
        }
        let dir = Scratch(dir);
        let token = [42; 32];
        let mut gateway = Gateway {
            config: Config {
                listen: bound.endpoint.local_addr().unwrap(),
                relay: match relay.local_addr().unwrap() { SocketAddr::V4(addr) => addr, _ => unreachable!() },
                certificate: PathBuf::new(), private_key: PathBuf::new(), relay_passphrase_file: PathBuf::new(),
                tokens_file: PathBuf::new(), audit_log: PathBuf::new(), audit_key_file: PathBuf::new(),
                max_players: 1,
            },
            #[cfg(target_os = "linux")]
            egress: bound.egress,
            relay_passphrase: "synthetic fixture passphrase".into(),
            tokens: Tokens {
                revision: [0; 32],
                entries: vec![Verifier { id: "fixture".into(), digest: Sha256::digest(token).into(), expires_unix: u64::MAX }],
            },
            audit: Audit::open(&dir.0.join("audit.ndjson"), [1; 32]).unwrap(),
            leases: Vec::new(),
            next_peer: 1,
            next_fresh_join: Instant::now(),
        };
        let mut pending = Pending::default();
        let server = &bound.endpoint;
        let join = || async {
            timeout(CONNECT_TIMEOUT, async {
                tokio::join!(
                    async {
                        let conn = client.connect_with(pin_config.clone(), server.local_addr().unwrap(), NAME)
                            .unwrap().await.unwrap();
                        let (mut send, recv) = conn.open_bi().await.unwrap();
                        write_control(&mut send, &Request::player(token, None)).await.unwrap();
                        send.finish().unwrap();
                        (conn, recv)
                    },
                    async { handshake(server.accept().await.unwrap()).await.unwrap() },
                )
            }).await.unwrap()
        };

        let ((first, _), control) = join().await;
        gateway.next_fresh_join = Instant::now() + Duration::from_secs(1);
        let ip = control.conn.remote_address().ip();
        gateway.admit(ip, control, &mut pending).await.unwrap();
        first.close(9u8.into(), b"network lost before ready");
        timeout(Duration::from_millis(500), async {
            while !gateway.leases[0].active.as_ref().unwrap().task.is_finished() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }).await.expect("a dead connection must not wait for the Ready slot");
        gateway.maintain().await.unwrap();
        assert!(gateway.leases.is_empty(), "no ticket or relay traffic could have escaped");

        let ((_retry, mut recv), control) = join().await;
        gateway.admit(ip, control, &mut pending).await.unwrap();
        assert!(matches!(read_control::<Reply>(&mut recv).await, Ok(Reply::Ready { .. })));
        gateway.stop(None).await.unwrap();
    }
}
