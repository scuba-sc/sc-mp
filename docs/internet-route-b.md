# Route B: unlisted community multiplayer

**P3-MP-019 design and Route B implementation draft. Not qualified on the matched
two-network workload, integrated with the launcher, or run in game.**
The owner selected Route B on 2026-12-06:

> Design and qualify the separate, outside-game multiplayer program. KCD:MP is the bar for player experience and polish, not a source to copy. Keep the game sealed and rule 11 intact. Design around a straightforward install and join, reliable reconnect, understandable failures, and good behavior with loss, latency, and slow peers. Prove it in the lab with measured join/reconnect, tail latency, jitter, and queue/drop behavior before proposing wider playtests.

[LAN/VPN](session-modes.md) remains the current private path. Direct public egress
from the game (Route A) stays deferred. The draft does not authorize a directory,
public service, wider playtest, changes to rules-host authority, or launcher UI.
Rule 11 remains intact: no official services, anti-cheat bypass, telemetry, or
account or entitlement tampering.

## Path and existing contracts

```text
sealed game + host-owned private-session broker
  <-> UDP on same-PC 127.0.0.1, exact per-launch endpoints
player helper (separate unprivileged process)
  <-> QUIC/TLS 1.3 to the one gateway named by the selected invite
community gateway (one authenticated tunnel per admitted player)
  <-> one connected UDP socket per player to one configured private relay
sco-relay (transport host, peer 1, never a player)
```

- The [private-session broker][broker] owns the game-side transport, admission
  and fresh Join consent; the plugin still uses typed `sco.net` messages and
  cannot open sockets or change scope. The broker's Route B target is just the
  helper's loopback port. DNS, gateway addresses and public sockets stay outside
  the game process. Core's experimental [`sco.local_endpoint` 1.0][endpoint]
  independently establishes an exact-port, host-owned UDP boundary (8,192 bytes,
  16 datagrams per direction). It is **not** a `sco.net` transport adapter or peer
  authentication. Route B does not give it to the plugin or assume that a grant,
  `OPEN` or a successful send proves identity, consent, readiness or delivery.
- Carry one original Core UDP datagram at a time (maximum 1,400 bytes, including
  framing). The Core wire version is 1; the separate co-presence **application
  generation is 2**. Admission advertises the tunnel version, Core wire version,
  application generation and player role, independently of binary versions. A
  mismatch fails before allocating a relay-facing socket. The gateway's own
  declaration does not replace the client's checks of authenticated relay peer
  1, its generation-2 role and its player-only roster. A QUIC handshake, leased
  tunnel, or Core transport connection alone is not player readiness.
- The relay still has 16 transport seats including itself: at most 15
  players. Generation 2 uses a 2-byte protocol announcement, up to 1,024-byte
  roster messages, up to 1,008-byte inner poses (1,048 up/1,024 down for nearby
  forwarding), and up to 164 bytes of reliable chat (160 bytes of text). Poses
  run up to 10 Hz per player. Chat is at most 3 sends per 5 s per player and 6
  accepted lines per sender per 5 s at each receiver. Gateway framing does not
  change these limits, peer IDs or slot generations. This is co-presence, not
  shared simulation; a roster slot grants no game authority.

## Install and Join

1. Install the verified, versioned, per-user helper alongside the offline
   product. Match the helper to the platform and shipped launch contract; check
   package identity and digest before execution. No player-side build, admin
   rights, auto-start, background service, or port forwarding on the player PC.
2. Paste one invitation or join code from the community operator. It includes
   the gateway host and port, expected server public-key pin, expiry and an
   opaque per-player bearer token. A join code is a compact encoding of the
   invite, not a lookup with a directory. Show the selected community and ask
   for explicit **Join**; viewing or saving an invite does not connect. Never
   treat a display name as a verified gateway identity.
3. Bind the loopback socket exclusively, authenticate the pinned gateway, then
   present the token over the encrypted control stream. Once authorized, the
   trusted launcher/host handoff provides the exact local endpoint and ephemeral
   private-session credential. The player never copies a second passphrase.
   The UI reports **Joined** only after the authenticated, compatible relay and
   local roster membership are observed. **Leave** cancels retries and revokes
   the local handoff immediately. Ordinary offline play remains usable.

## Trust boundary and tradeoffs

| Threat | Default and tradeoff |
| --- | --- |
| Impersonation, DNS manipulation, or public-leg snooping | Use QUIC/TLS 1.3 with a versioned application protocol ID and exact SHA-256 server SPKI pin from the invite. Share a single dial deadline across resolved addresses and check validity, name and pin on each attempt before transmitting credentials. Identity mismatch is terminal, even if a later address might work. No first-use trust, redirects, plaintext fallback or 0-RTT data. Public observers can still see endpoints, lengths and timing. |
| Stolen invite, replay, or stale authorization | Random bearer credentials (at least 128 bits), per-player expiry, one active tunnel per token, fresh authenticated control, and short, single-use resume tickets. A duplicate ordinary admission cannot evict a live connection. A stolen usable invite can still be used by its holder; revocation and expiry bound the exposure. No default persistence of credentials. |
| Using the helper as a proxy, or bouncing through the public listener to another target | No remote target in the data/control frame. Only the selected gateway can be dialed; no redirects. The player helper binds exact IPv4 loopback; the gateway forwards bounded Core frames only to an operator-fixed loopback relay on the same host. It does not forward raw IP, generic UDP, or commands. Give the gateway public bind rights only on its service port. Isolate/firewall the relay port from every external interface and exclude direct clients from this relay instance; existing `ScopedTransport` stays enabled but does not by itself make a wildcard relay bind private. |
| Local port squatting or a wrong local process | The launcher verifies child executable/identity and controls handoff with inherited private handles; it checks the live owner of the bound helper port and authorizes only the expected local peer tuple. Reject unexpected sources and never use first UDP sender as proof. The private-session exchange then still has to authenticate the relay. A hostile administrator or compromised trusted in-process code is outside this boundary; loopback is not a general same-user sandbox. |
| Slow or malicious peers; amplification and exhaustion | Bound incomplete handshakes, unauthenticated work and per-tunnel bytes, packets and rate; use QUIC path validation and its anti-amplification limit before address validation. Allocate relay-facing resources only after authorizing a player and checking capacity. Per-player queues and fair scheduling prevent a stalled one from blocking others. Bounded work can refuse legitimate joins or drop data on bad paths. |
| A compromised operator or host | TLS terminates at the gateway. The scoped relay leg carries the original authenticated but unencrypted Core wire; there is no end-to-end privacy from the chosen operator. Relay and gateway secrets are protected separately from player invites. Do not send sensitive material. No accounts, message-content logs, or telemetry. |

The public data path uses QUIC DATAGRAM ([RFC 9221][datagram]) to avoid ordered
stream head-of-line blocking under loss. A small bounded reliable stream is for
control only. The helper does not retry application datagrams; Core retains its
existing reliability semantics. UDP-blocked networks are reported as unreachable;
this lane does not silently switch to TCP or route through another service.
The draft's TLS provider uses classical cryptography; it does not negotiate
post-quantum key exchange.

## Loss, queues and counters

The starting lab bounds below are design limits, not measured budgets. Track
capacities separately by hop and direction, and count bytes as well as items.
Every forwarder is nonblocking. On a full queue, discard the oldest entry
that is neither Core control nor reliable data. If none exists, reject the
incoming datagram so the earliest pending Core traffic can still unblock its
ordered streams. Never grow the queue or hold up another peer or direction.
This uses only the public Core wire header and DATA reliability flag; Core
still authenticates and interprets messages and owns all retries.

| Hop or queue | Bound and overload behavior |
| --- | --- |
| Existing game-side Core and relay | Preserve Core's existing bounded reliable/unreliable queues and retries, plugin quotas and relay pump/seat limits. Do not add a plugin buffer. Record Core and relay counters (including refused/retransmitted traffic) and socket loss where observable. |
| Player helper loopback and gateway relay socket, send/receive | At most 32 complete datagrams / 44,800 payload bytes per direction per peer at each forwarding stage. Drop entries older than 250 ms; count rate, full-queue, truncation, wrong source, OS refusal and close discards. Size kernel buffers explicitly and report OS buffer drops when exposed; unknown is not zero. |
| QUIC data | Same complete-frame queue limit per direction; a too-large Core frame is carried in at most two independently droppable tunnel fragments. Cap each fragment payload at 1,024 bytes; negotiate DATAGRAM support and enough capacity for that payload plus the versioned envelope, without IP fragmentation. Identify fragments by connection epoch and datagram sequence; validate lengths/indices and reject stale, duplicate or inconsistent fragments. Hold at most 16 incomplete frames per peer per direction (250 ms from first fragment); evict the oldest when full, discard a partial frame without forwarding on loss/expiry, and count it. Bound the library's own data buffers and count local congestion/transport drops separately from network loss. |
| QUIC control, admission and fan-out | One ordered control stream, control messages capped at 4 KiB and bounded pending writes; close on malformed/overlong or stalled control rather than blocking data or other players. Bound handshakes globally and per source before authentication. Reserve and fairly service independent authorized peers; the relay's 15-player ceiling also caps gateway active leases. |

The limiter refills at 256 datagrams/s per peer per direction. The trusted
fixed-relay direction starts with up to 512 burst credits for simultaneous
membership traffic. Each authenticated player direction has up to 128 burst
credits to absorb the corresponding control and ACK traffic. Credits do not
change the unauthenticated admission limits or either forwarding queue cap.
Fast fresh Joins can be staggered by up to 60 ms per slot, less the measured
link RTT, to spread membership and roster bursts. Slots never wait for another
player's link. Resumes and slower paths do not wait for a slot. The gateway
gives a full relay-to-player queue up to 4 ms to drain before reading the next
loopback packet. It does not grow that queue or hold up another peer.
On Linux, each authorized network path gets a bounded UDP send queue apart
from the shared listener. A full path loses packets without consuming the
listener's or another path's send buffer. On other platforms the gateway
paces pose traffic using each connection's congestion window and RTT, and
lets reliable frames bypass paced pose; the platform socket is still shared.
The `listening` event reports the effective listener `send_buffer_bytes`.
Neither mechanism reserves bandwidth on a shared physical link.

The helper gives an explicit fresh Join one ten-second setup window across
DNS, pinned TLS and authorization. This matches the stock direct Core Join's
ten-second wait for a host; Core still starts its own separate Join after the
tunnel is authorized. A pinned dial round lasts up to four seconds across the
resolved addresses. On a TLS timeout only, the helper can start another round
within the same setup window, at most three rounds total, before sending any
token. Expiry takes precedence over a buffered TLS or authorization result:
the helper will not send a token or start Core Join after the cutoff. Key
mismatch and authorization refusal remain terminal. Resumes retain their
existing deadlines. The gateway's TLS handshake limit stays four seconds.

Before the first RTT sample, Quinn backs off from a 375 ms probe timeout,
giving Initial probes near 0.375, 1.125 and 2.625 seconds within a dial round.
This leaves time for gateway Retry and the TLS flight after a short cold-path
outage. There is no repeat application Join, early token transmission or
protocol fallback.

The application drops data it still owns at the 250 ms deadline and counts
those discards in `drop_expired`. It hands Quinn a fragment only when Quinn's
DATAGRAM FIFO is empty. The FIFO is capped at 1,152 bytes and holds at most one
application fragment per connection; that fragment can still go out late when
a stalled path reopens. It is not counted as an application discard. This is
a bound on queued data, not a guarantee of no late delivery; it does not
bound time in OS socket buffers or on the network.

The tuning candidate uses Quinn's stock BBR controller and packet pacer on
both ends, starting with the same 12,000-byte congestion window as the
original Cubic path. It keeps the one-fragment handoff bound and the
application freshness deadline. The controller changes how fast data can
leave, not which traffic is authorized. The more persistent sending seen in
the delay lab can increase actual on-path drops and contention; a healthy
local queue is not by itself proof of better network behavior. See the
[paired lab results](lab/route-b-lab-results.md).

The link still uses QUIC DATAGRAMs for Core traffic. It does not identify
application channels or add an ordered chat stream, a second reliability
layer, or a chat replay/delivery receipt.

The congestion regression holds a real Quinn path closed until the application
deadline passes, then opens it. Application expiry accounting must be exact,
at most the one fragment already in Quinn may arrive late, and a fresh
datagram must still cross the restored path.

The lab interface is `sco-route-b gateway --config FILE` and
`sco-route-b player --invite-file FILE --local-port PORT --local-peer-port PORT`.
The second port is the expected sender on `127.0.0.1`, already bound by the lab
stand-in, not a peer learned from the first packet. Use local port `0` for an
ephemeral helper port and read the `listening` event. Keep fixture files
restricted; never put a token on the command line.

Versioned redacted NDJSON on stderr uses integer `v: 1`. Events include
`listening` (`port`), `ready` (`resumed`, tunnel authorized, not player-ready),
`state` (`state`), `failure` (`reason` and `message`), and `counters`. A fresh
Join reports a `join_setup` outcome, dial-round count and separate pinned dial
and authorization times, when available. These durations do not include Core Join. Counter
records identify a process-local `peer` and `stage` (`udp_to_quic` or
`quic_to_udp`) and include cumulative `rx_datagrams`, `tx_datagrams`,
`drop_full`, `drop_expired`, `drop_invalid`, `drop_transport`,
`queue_high_water_datagrams`, and `queue_high_water_bytes`. High-water marks
are per-stage, not end-to-end occupancy. Kernel drops and library drops not
reported by the transport stay unknown.
Rates, fragment losses, delivered samples and unconfirmed application delivery
are not interchangeable. Reports do not export tokens, pins, addresses or
payloads.

Status writes run on a dedicated writer, with separate bounded capacity for
lifecycle records and counters. Backpressure on stderr does not stall packet
forwarding. When capacity is exhausted, the consumer may see a `status_loss`
event with redacted record counts; shutdown only waits briefly for the writer.
The gateway reports aggregate `refusals` and separate `lease_expired` and
`resume_refused` records so a terminal retry refusal is distinguishable from
running out of time locally.

## Reconnect and failures

`listening` -> `connecting` -> `tunnel_ready` -> `joined`. A lost authenticated
path moves to `reconnecting`, not a new Join. Retry the same selected gateway
with bounded, jittered backoff (250 ms to 2 s), with the original consent still
active. The gateway may reattach to the same relay socket for **15 seconds from
last authenticated path activity**, shorter than the pinned Core's 30-second
peer timeout. Only a fresh pinned connection presenting a single-use resume
proof for the same unexpired/unrevoked player, session and gateway epoch can
claim the lease. Resume rotates the proof and invalidates the old tunnel; it
preserves the local and relay-side UDP tuples, not old queued datagrams. Drop
old tunnel fragments and queued frames; no world restoration or chat replay.
The client reports **Reconnected** only after authenticated Core membership,
generation and the current roster are independently observed again. A helper or
relay restart, new gateway epoch, expired lease, explicit Leave, local admission
loss or revocation ends the attempt. Any fresh session requires explicit Join.
A relay seat may remain occupied until Core's existing timeout if no clean
Leave arrived; do not recycle it based on a crashed helper's claim.

An explicit helper stop ends forwarding and attempts the existing QUIC
Leave, then gives all local Quinn endpoints a single shared 750 ms to drain.
A helper exit is not proof of remote Leave delivery. On a heavily delayed
or disconnected path, the gateway and relay still enforce their existing
lease and seat timeouts.

If the gateway refuses a resume because its lease is no longer available, the
helper stops and tells the player to Join again. It never falls back to a fresh
admission. A bad proof for the current lease is refused separately.

| Reason | Player message / next action |
| --- | --- |
| `invite_invalid` / `invite_expired` | “This invite is invalid or has expired. Ask the host for a new one.” |
| `server_key_mismatch` | “This server's identity does not match your invite. Check with the host and get a fresh invite.” No bypass button. |
| `server_unreachable` | “Couldn't reach the community server. Check your connection or ask the host whether it's available.” |
| `server_full` | “This session is full. Try again after someone leaves.” Use only for an explicit capacity refusal. |
| `version_mismatch` | “Your multiplayer version doesn't match the server. Update to the same version as the host.” No downgrade. |
| `relay_down` | “The community server answered, but its game relay isn't responding. Ask the host to restart or check it.” Only after gateway authorization and a failed upstream check or relay-verification deadline; not a claim about why UDP was silent. |
| `local_port_in_use` | “Multiplayer couldn't open its local port. Close the other helper, then try Join again.” Never take another process's port. |
| `network_lost` | “Connection lost. Trying to reconnect…” while eligible; on expiry, “Couldn't reconnect. Join again to re-enter the session.” |
| `invite_revoked` | “The host ended access for this invite. Contact the host for a new one.” |
| `handoff_refused` | “Multiplayer couldn't start safely. Offline play is still available if its sandbox is ready.” Never reinterpret a sandbox failure as availability. |
| `configuration` | “Multiplayer configuration is invalid or unavailable.” |
| `audit_unhealthy` | “The community server's audit is unavailable. Contact the host.” The gateway stops, with exit code 3 even if no status can be written. |

## Operator and launcher contracts

Build the draft with
`cargo build --locked --manifest-path platform3/community-internet/transport/Cargo.toml`.
Run the real `sco-relay --loopback CONFIG` as the gateway backend. This mode
requires the stock `peer_timeout_ms` of 30000 before binding, so the gateway
cannot recycle a seat while a longer-configured relay timeout still holds it.
The default LAN/VPN listener is unchanged.

The gateway config is JSON with `listen`, `relay` (exact `127.0.0.1:PORT`),
`certificate` and `private_key` (PEM), `relay_passphrase_file`, `tokens_file`,
`audit_log`, `audit_key_file`, and `max_players` (match the relay ceiling).
File paths are relative to the config directory unless absolute. The token file
contains an array of `{id,sha256,expires_unix}` records; `sha256` is the digest
of the decoded 32-byte invite token and expiry is Unix seconds. The one invite
file has `gateway`, `server_name` (the certificate name), `spki_sha256`,
`token`, and `expires_unix`. Encode the pin and token as 64 lowercase hex digits.
The audit key file holds a separate random 32-byte key encoded as hex.
Replace the token file atomically to revoke a player or rotate a verifier.
The gateway checks for changes every 500 ms and closes an affected tunnel;
an unreadable or invalid replacement instead stops gateway admission.
Generate fixture keys locally; never commit them or include them in evidence uploads.

Fail preflight for invalid or missing configuration; a relay health
check is distinct from a socket bind. Run as an unprivileged, dedicated identity
with access to only the required secrets. Issue separate invites to players;
store token verifiers rather than tokens on the gateway, and close active and
resumable tunnels immediately on revocation. Rotate tokens independently of the
relay passphrase. Planned key rotation uses a new invite and, if needed, an
explicit overlap of operator-provisioned keys; never accept a new pin from an
untrusted connection. Rotate the shared relay passphrase at a session boundary;
players receive it over the authorized tunnel, so it cannot replace individual
player authentication.

Record timestamp, sequence, pseudonymous token record ID and result for issuance,
admission/refusal, resume, revocation, rotation and stop. Chain audit records
with a keyed digest and anchor protected checkpoints outside the process so
edits, reordering and truncation can be detected; an operator holding the audit
key can still forge records since the last protected checkpoint. No addresses,
player names, tokens, passphrases, chat or pose content in this log. Bound audit
storage and surface an explicit unhealthy state if it cannot record admissions.
Unauthenticated refusals are reported in bounded aggregates, not one durable
record per request. The gateway persists known-invite refusals at most once
per second and spends at most 16 KiB per journal on them. The refusal budget
cannot consume the 4 MiB lifecycle budget or its reserved shutdown record.
Genuine audit write and integrity failures still fail closed.
An audit failure is sticky and takes priority over ordinary status records
after a stalled stderr settles. If stderr never recovers, the gateway still
fails closed with exit code 3, distinct from ordinary configuration errors.

**P3-MP-020 follow-up (sc-offline).** Keep ordinary offline admission and the
firewall unchanged; Route B adds no gateway range to `multiplayer_allow`.
After explicit selection/Join and successful sandbox readback, the launcher
verifies and launches the unprivileged helper under a scoped process lifetime
and waits for bounded startup status. Keep the invite credential out of argv
and the environment; the production handoff uses inherited restricted handles,
with a launch-local challenge and independently verified socket-to-process
binding. Pass only loopback address/port and a volatile Core relay credential
to the trusted host on that channel, not the public endpoint or token. The host
owns the normal private-session Join and rechecks admission, without replaying
consent. On Leave, admission revocation, game/launcher exit or helper death,
close the host session and channel and stop/reap the helper; on forced exit its
public session times out. The helper cannot make a refused sandbox usable and
its absence or failure cannot refuse otherwise valid offline play. Qualify live
OS scope, wrong local peer, revocation, lifecycle and rollback independently of
the Linux tunnel lab. The exact production handoff is not established by this
spec or by the Core endpoint ABI.

For the controlled stand-in, `--handoff-stdout` writes the selected local
port and volatile relay credential once to a caller-owned pipe; it rejects
ordinary files and terminals. Normal status goes to stderr and never includes
that credential. This pipe option does not establish a launcher's process
identity, socket ownership readback, or sandbox.

## P3-MP-021 lab acceptance

- On owned isolated networks, exercise two independently built client stand-ins,
  a gateway and a real `sco-relay`, plus the current direct private path as the
  baseline. Do not use game binaries, publisher endpoints or a public listener.
  Match client count, traffic mix/rates, endpoint build identities and link
  profiles; apply impairment in both directions at the same client-facing
  namespace boundaries and do not shape gateway-to-relay loopback. Include
  clean, controlled latency/jitter/loss, burst outage and deliberately slow peer
  cases; use the same seeds and runtime for both paths where comparable. The
  private path has no automatic reconnect: report its behavior on restoration
  and time an explicitly labeled fresh rejoin separately.
- Require independently observed authenticated and encrypted public paths, fixed
  destinations, compatible role/version and player-only roster before readiness.
  Include negatives for no consent, wrong local process/port, invalid/expired
  invite, wrong pin, wrong role/version, full relay, relay loss, revocation,
  arbitrary destination attempts, expired resume and process termination. Prove
  fresh explicit rejoin, isolation during failure, clean teardown/rollback, and
  offline play with every remote endpoint absent. The Windows launcher/sandbox
  receipt and isolated transport receipt are separate promotion prerequisites.
- Time Join activation to authenticated Core + compatible role + roster readiness
  at the client. For forced outage report time from loss, and separately from
  network restoration, to the next independently observed readiness. For each
  message class report delivery p50/p95/p99 and jitter (p95/p99 of absolute
  change in successive one-way delays in send-sequence order, adjacent delivered
  pairs only), sample counts, dropped/late/unconfirmed delivery and any clock
  error bounds. Use monotonic timestamps on the same runner, or synchronized
  clocks with measured error. Compare queue high-water bytes/items, drop reasons,
  healthy-peer tails under a slow peer and cleanup with the baseline.
- Record sources and artifact hashes, isolated topology, workloads and impairment
  settings, exact commands/exits, sample denominators, counters and logs in the
  receipt. A functional pass is not a performance pass. Numerical promotion
  budgets require owner approval based on the matched workload and baseline;
  none is approved here. No wider playtest proposal before that evidence.

[broker]: https://github.com/scuba-sc/sco-core/blob/764ef7e5f97218c2dfabb0278a3e95e4838c51b2/docs/game/private-session.md
[endpoint]: https://github.com/scuba-sc/sco-core/blob/17a0ee6bc48dd68e6dda0c479ecbc06e47aebefc/include/sco_local_endpoint.h
[datagram]: https://www.rfc-editor.org/rfc/rfc9221
