# Route B lab results

This is an isolated Linux transport comparison, not a release, operating budget,
public service, independent-host WAN trial, or Windows sandbox qualification.
**Not run in game.** Rule 11 is unchanged.

The [first paired workflow](https://github.com/scuba-sc/sc-mp/actions/runs/47780482941)
was canceled because its candidate was superseded by review changes to status
I/O, transport queue freshness, relay silence detection and lease timing.
Its incomplete comparison is not a qualification receipt.

## What was paired

Both paths use the same compiled `sco-relay` from the pinned Core submodule and
one generation-2 workload executable. The direct baseline has one IPv4 UDP hop
from each player to the relay. The candidate binds the workload to loopback,
adds the per-player helper and one pinned-identity QUIC gateway, and binds the
same relay binary in loopback mode. The gateway-to-relay link is not shaped.
Each player-to-server veth egress and the corresponding return egress use the
same netem configuration in both paths. The namespaces have no external route.

Players produce the same 10 Hz pose stream, plugin-capped chat, and protocol and
spawn traffic on both paths. An explicit lab activation precedes each run. Join
is not counted when QUIC connects: it ends only after Core has authenticated the
relay and the stand-in has observed generation 2 and its roster seat. The
candidate's Join includes helper start and gateway authorization. Core-only
subtiming is also kept in the receipt. Outage timing begins again at link
restoration; the matched long-blackout profile holds both directions down for
40 seconds, past Core timeout and the gateway's resume lease. Relay restart is
SIGTERM of the stock relay, followed by a fresh explicit Core Join after the
new relay is ready. Imposed downtime is not part of the rejoin column. A
separate short-outage negative/positive fixture checks transport resume with
no change to the authenticated Core peer or seat.

Each pair shares one hosted runner and clock; alternating repetitions reverse
variant order. Netem on these runners does not pin random draws, and packet
sequences differ between plain UDP and QUIC even with identical configured
loss. A percentage is per impaired egress, not end-to-end loss. Report
per-run percentiles, then median and min/max between runs rather than pooling
incompatible clock traces. Low-count chat p99.9 values can be sample maxima;
five repeats do not turn them into a stable percentile estimate. A lane that
fails setup, Join or recovery is reported separately, not discarded or counted
as a zero-latency pass. Status messages below are emitted helper text; the lab
does not claim a launcher or game showed them.

The receipt retains p50/p90/p99/p99.9/max, per-stream RFC 3550 jitter, p99
absolute consecutive delay change, expected/queued/delivered copies, sampled
kernel queue highs/drops, client `QueueFull`, relay RSS, and candidate
forwarder counters. A shaped receiver is separated from the other-to-other
cohort. Kernel queue highs are lower bounds; transport counters and UDP
observations do not expose the stock relay's internal Core queues. Those
per-link measurements would need a separate telemetry draft. No throughput or
memory sign alone proves a queue bound.

## Preliminary smoke on transport `19e0f669`

The [paired clean smoke](https://github.com/scuba-sc/sc-mp/actions/runs/47785201695/job/146514292581)
at three players exited 0 on both paths, including every helper and the
gateway. Median Join was 187.47 ms direct versus 195.88 ms through Route B;
pose p99 was 2.22 versus 2.58 ms, and chat p99 was 2.20 versus 2.54 ms.
The samples are in the [JSON summary](route-b-lab-summary.json).
This one clean repetition does not establish tail stability, overhead under
impairment, or a causal explanation for the differences.

## Failure and recovery messages

The [isolated loopback failure job](https://github.com/scuba-sc/sc-mp/actions/runs/47785201695/job/146514292577)
used the real helper, gateway, Core fixture and stock relay. [Failure summary](route-b-lab-failures.json)
contains the reasons, status text and exit codes. The table distinguishes
player emissions, operator diagnostics, and the mapping of a typed probe
refusal to its player message.

| Tested failure | Actual status text |
| --- | --- |
| Malformed/unknown invite, client expiry, or expired verifier | “This invite is invalid or has expired. Ask the host for a new one.” |
| Wrong server pin | “This server's identity does not match your invite. Check with the host and get a fresh invite.” |
| Silent gateway | “Couldn't reach the community server. Check your connection or ask the host whether it's available.” |
| Explicit capacity refusal | “This session is full. Try again after someone leaves.” |
| Wrong tunnel version, Core wire, application generation or player role | “Your multiplayer version doesn't match the server. Update to the same version as the host.” The pinned probe observed `version_mismatch` for all four coordinates; the sentence is the production mapping, not an emitted player status in that probe. |
| Relay unavailable after tunnel authorization | “The community server answered, but its game relay isn't responding. Ask the host to restart or check it.” Core never joined. |
| Local port already bound | “Multiplayer couldn't open its local port. Close the other helper, then try Join again.” |
| Duplicate without resume proof or non-pipe handoff | “Multiplayer couldn't start safely. Offline play is still available if its sandbox is ready.” |
| Link loss, then either resume or lease expiry | “Connection lost. Trying to reconnect…”; terminal on expiry: “Couldn't reconnect. Join again to re-enter the session.” Short loss preserved the Core peer/seat; expiry did not silently admit a fresh session. |
| Live invite revocation | “The host ended access for this invite. Contact the host for a new one.” A fresh attempt with the removed verifier was `invite_invalid`. |
| Disallowed backend target or tampered audit | “Multiplayer configuration is invalid or unavailable.” Operator status; gateway did not listen. |
| Non-stock relay timeout | `sco-relay: --loopback requires the stock peer_timeout_ms of 30000`. Operator diagnostic observed before bind. |
| No explicit Join, wrong local source, or helper SIGTERM | No player error text. No pre-consent join; wrong local source never reached the forwarder; SIGTERM produced `stopped`, exit 0. A fresh explicit Join with a valid invite received a distinct Core peer identity. |

## Budget proposals — owner decision required

These are acceptance proposals for the tested 15-player workload. They are not
approved limits, changes to runtime defaults, or permission for a playtest.
Require a fresh run on the exact candidate head before evaluating them.

| Metric | Proposed gate |
| --- | --- |
| Join | All fresh joins at full capacity complete in each of the five profile repeats; per-run p99 no more than the paired direct p99 plus 1,000 ms. Connectivity failures must be explicit and separately counted. |
| Unshaped or RTT-only delivery | Both measured channels deliver within 0.5 percentage points of direct; pose p99 adds at most 25 ms and p99.9 at most 50 ms. |
| Random or burst loss | Candidate pose delivery within 3 percentage points of direct; reliable chat p99 ≤ the larger of 2× direct p99 or direct p99 + 200 ms; report unconfirmed copies alongside the tail. |
| One 24 kbit/s slow receiver | Other-to-other pose and chat delivery within 1 percentage point of the candidate's same-duration clean control, and other-to-other chat p99 ≤ the larger of 250 ms or 1.25× direct slow-profile p99; look at time slices for sustained growth. No minimum delivery is proposed for the deliberately oversubscribed receiver. |
| Recovery | Restore-to-ready p99 ≤ 3 s after relay/link is available again and valid explicit rejoin is possible. A short eligible outage must restore the same Core peer/seat or fail explicitly; an expired or revoked session must not silently authorize a new Join. |
| Queues | Every instrumented candidate forwarding queue stays within its existing 32-datagram/44,800-byte design cap; no candidate `drop_full` on the clean path. Report shaped-link drops, unconfirmed delivery, and unaffected tails separately; do not treat uninstrumented Core queues as zero. |
