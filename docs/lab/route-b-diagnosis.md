# Route B: delay, loss and slow-receiver diagnosis

This is a diagnostic experiment, not a transport change recommendation, a capacity
pass, or a public service. **Not run in game.** The relay and Core are unmodified.

## Findings

**The gateway ran out of QUIC send capacity, not datagram size or primarily
deadline.** Cubic fell close to its two-MTU floor while Quinn declared many
more losses than Linux observed drops. The one-fragment handoff compounded
the collapse: it prevented packing multiple fragments into the same packet.
Core's ordered reliable chat amplified local queue loss into multi-second
delivery tails. The independent stop failure is waiting for Quinn's close
timer, not continued application forwarding or a missed TERM.

Of 28 planned arms, 27 completed the workload; the 5% random-loss stock arm
did not get past Join (`helper-10-1: server_unreachable`). The [run is
red](https://github.com/scuba-sc/sc-mp/actions/runs/47805243411), and the
missing workload is not a zero or a matched performance comparison. Both
slow arms measured their workload but failed the original shutdown deadline.

### Where the traffic went

| Stock arm, 15 players | RTT80 + jitter | RTT200 + jitter |
| --- | ---: | ---: |
| Gateway sampled median cwnd | 2,732 B | 2,604 B |
| Gateway reported QUIC losses / packets sent | 9,563 / 39,516 | 5,802 / 21,925 |
| Gateway congestion events | 6,223 | 3,238 |
| Gateway waiting for Quinn, % of summed connection lifetimes | 68.02% | 78.45% |
| Gateway outbound queue high | 32 / 11,396 B | 32 / 12,396 B |
| Gateway outbound full / rate / expiry discards | 37,128 / 917 / 177 | 60,686 / 981 / 1,885 |
| Sampled netem / UDP socket drops, all hops | 34 / 0 | 0 / 0 |
| Gateway observed repeated Core chat units | 4,288 | 6,349 |

The gateway handed off fragments no larger than **665 bytes**, below the
**1,162-byte** negotiated ceiling, with no oversize attempts on either arm.
The other three forwarding directions had zero complete-frame queue-full
drops. At RTT200 the reverse helper-to-gateway handoff was blocked for
15.20% of its summed lifetime versus 78.45% on gateway egress. This rules out
an MTU mismatch and places the largest verified loss in the gateway's
application queue. It does not test saturation by multi-fragment payloads.

**Congestion-response test.** At RTT200, `bbr` changed only the controller,
not the initial window, FIFO, or deadline. Median gateway cwnd rose from
2,604 to 361,984 bytes, handoff blockage fell from 78.45% to 0.70%, and
queue-full discards from 60,686 to zero (459 rate drops still recorded).
Pose p99 fell from 668.4 to 266.0 ms, and the p99 absolute consecutive
delay change in send order fell from 311.0 to 96.8 ms. Join p99 was 4.89 s
stock versus 2.94 s BBR. BBR did **not** remove loss declarations: it
declared 39,905 losses in 83,875 sent packets and coincided with 1,131
netem drops and a full 64-packet
netem queue. Raising only Cubic's initial window still left a 2,748 B
median window, 78.37% blocked handoff and about 60,000 full drops.
NewReno hit 2,400 B and 83.57% blocked. This isolates recovery from repeated
loss signals rather than initial window or simple expiry as the dominant
delay-path limit. **[Inference]** Jitter-induced reordering or late
acknowledgements plausibly explain much of the gap between Quinn's declared
loss and measured kernel drops: Quinn applies packet and time thresholds to
declare loss. This run did not take a packet-by-packet loss trace or separate
fixed RTT from jitter, so it cannot assign individual declarations to either
threshold. Cubic/NewReno supplied no controller pacing value; BBR reported
zero, which is not proof that Quinn's internal packet pacer was inactive.

**Handoff and freshness tests.** At RTT80, widening only the FIFO cut
handoff blockage from 68.02% to 0.53%. The gateway handed off 64,203
fragments while reporting 29,523 QUIC packets, versus 36,043 / 39,516 stock.
At RTT200 those totals were 46,190 / 13,341 versus 19,304 / 21,925. This
ratio is not an exact on-wire packing count, but the multiple-fold increase
shows what the single-fragment feed leaves on the table. The larger FIFO
made delivered poses older (p99 698 ms at RTT80 and 2.44 s at RTT200)
and did not clear the RTT200 backlog; it is a diagnostic, not a viable
freshness fix. Shorter deadlines mostly changed the reason for discard:
at RTT80 the 1× deadline (median 78 ms) changed 37,128 full / 177 expiry
drops into 1,219 full / 37,125 expiry. The longer 4× arm (median 823 ms
at RTT200) cut expiration to 104 but left 62,969 full drops, comparable
delivery and an even higher pose p99.

**Traffic-type tests.** Latest-wins shed 28,565 poses at RTT80 and 37,677
at RTT200 before handoff, freeing room for chat but not relieving the
underlying QUIC wait. At RTT200 it cut raw pose delivery from 17.34% to
7.96%, partly by design: superseded poses remain in the offered
denominator. Chat on a stream gave 100% chat at both RTTs (0.16 and
0.55 s p99), while RTT200 pose delivery remained about 17%. At RTT200
the gateway recorded 5,719 chat stream handoffs and 2,765 repeats versus
6,349 repeats stock, so Core still retried; moving DATA did not move its
ACKs off the shared datagram path. On burst loss the stream's p99 was
worse than stock (1.74 vs 0.41 s), consistent with waiting for ordered stream
recovery despite fewer gateway Core chat repeats (147 vs 209).

### Per-arm delivery and tails

Unaffected cohort. Percent is delivered / offered; p99 is milliseconds.
Rounding here is for readability; the JSON carries unrounded data.

| Lane | Arm | Pose / chat delivered | Pose / chat p99 |
| --- | --- | ---: | ---: |
| 3 clean | stock | 100% / 100% | 2.95 / 2.81 |
| 3 clean | `chat-stream` | 100% / 100% | 3.07 / 3.08 |
| 3 clean | `latest` | 100% / 100% | 3.06 / 2.97 |
| 15 RTT80 | stock | 45.40% / 89.13% | 350 / 13,071 |
| 15 RTT80 | `buffer32` | 99.59% / 100% | 698 / 692 |
| 15 RTT80 | `deadline1rtt` | 47.88% / 93.39% | 228 / 14,415 |
| 15 RTT80 | `deadline4rtt` | 46.61% / 92.86% | 352 / 14,485 |
| 15 RTT80 | `latest` | 42.55% / 100% | 253 / 387 |
| 15 RTT80 | `chat-stream` | 49.88% / 100% | 361 / 160 |
| 15 RTT200 | stock | 17.34% / 28.85% | 668 / 25,026 |
| 15 RTT200 | `buffer32` | 44.85% / 92.70% | 2,442 / 15,314 |
| 15 RTT200 | `newreno` | 14.77% / 21.49% | 724 / 25,401 |
| 15 RTT200 | `bbr` | 99.36% / 100% | 266 / 268 |
| 15 RTT200 | `iw32` | 17.35% / 26.46% | 646 / 25,162 |
| 15 RTT200 | `deadline1rtt` | 17.94% / 34.42% | 625 / 25,021 |
| 15 RTT200 | `deadline4rtt` | 17.29% / 31.13% | 938 / 25,248 |
| 15 RTT200 | `latest` | 7.96% / 97.17% | 620 / 11,055 |
| 15 RTT200 | `chat-stream` | 16.79% / 100% | 705 / 546 |
| 15 slow | stock | 100% / 100% | 6.72 / 6.27 |
| 15 slow | `stop-probe` | 100% / 100% | 6.94 / 5.80 |
| 15 random5 | stock | Join failed | — |
| 15 random5 | `bbr` | 90.11% / 100% | 4.45 / 500 |
| 15 random5 | `chat-stream` | 90.61% / 100% | 8.96 / 32 |
| 15 burst5 | stock | 89.11% / 99.96% | 80 / 405 |
| 15 burst5 | `newreno` | 88.78% / 100% | 127 / 594 |
| 15 burst5 | `bbr` | 90.84% / 100% | 7.68 / 402 |
| 15 burst5 | `latest` | 87.09% / 100% | 67 / 1,001 |
| 15 burst5 | `chat-stream` | 87.13% / 100% | 115 / 1,736 |

The clean control had no congestion events, with 100% delivery and all
helpers reaped at the ordinary deadline. The chat-stream control really
used that path: 86 gateway and 43 helper chat records. The burst profiles
show that the delay-path result need not transfer to true packet loss:
BBR mostly improved pose tail there, not chat p99; the random5 treatment
measurements cannot be ranked against a missing stock sample.

### Why the slow helper exceeds 8 seconds

The shaped return egress reached its 64-packet cap in both arms, with
24,254 / 22,716 sampled backlog bytes (stock / probe); the unaffected
players kept 100% delivery while delivery **to** the slow player was about
4.9% of poses and 1.2% of chat. TERM reached the shaped helper in both arms.
It logged `begin` before asking Quinn to close and `wait` when it entered
the idle wait. The stock arm never emitted `end` before SIGKILL.
Immediate pre-close smoothed RTT was 6.599 s. Under unchanged shaping the extended observation
recorded pre-close RTT 5.795 s and **29.016 s in `wait_idle()`**, followed
by a normal exit. The other 14 helpers finished that wait in 79–91 ms.

The player [waits for endpoint idle without a helper deadline](https://github.com/scuba-sc/sc-mp/blob/c0e8b0660219ecfa1404bcb1aa2de8852ab14295/platform3/community-internet/transport/link/src/player.rs).
Pinned Quinn [drains on its close timer](https://docs.rs/quinn-proto/0.11.19/src/quinn_proto/connection/mod.rs.html#3494)
at three probe timeouts. Probe timeout includes smoothed RTT, RTT variation
and peer ACK delay; three times the shaped RTT alone was already at least
17 s in either arm. The full PTO inputs are not exposed by the path stats,
but the wait-stage timings and natural exit isolate QUIC draining as the
cause of the overrun. A longer harness grace observes the defect; it does
not fix the launcher contract.

## Method

[The previous matched matrix](route-b-lab-results.md) localized drops to the
gateway feeding QUIC but could not distinguish a full transport FIFO from wire
loss, a too-short freshness window, or ordered Core chat retries. The
[focused hosted run](https://github.com/scuba-sc/sc-mp/actions/runs/47805243411)
used revision `c0e8b0660219ecfa1404bcb1aa2de8852ab14295`, stacked on
`9c491a59a71d124cda4a4410bc68e7456c3e7231`, and pinned Core
`764ef7e5f97218c2dfabb0278a3e95e4838c51b2`. The relay, helper/gateway, workload
and identity fixture have one shared set of executable SHA-256 identities; see
[the JSON ledger](route-b-diagnosis.json). The comparison uses this run's
instrumented stock-settings arm on the **same runner and profile**, not the
older full matrix as an A/B control.

Six profiles cover 3-player clean, 15-player 80 and 200 ms RTT plus jitter,
a 15-player `slow` receiver limited to 24 kbit/s on the gateway-to-player
egress, and 15-player 5% random and burst loss. Each variant was selected by
one lab-only environment setting in the same feature-enabled binary. Netem
shaping, offered traffic, participation, durations, join semantics and
measurement clocks come from the existing paired workload. Each arm is one
observation; netem random draws differ, so small changes are not rankings.
The unaffected cohort excludes sends to or from the last player, matching the
previous report even on profiles with no isolated slow receiver. Chat p99 is
conditioned on receipt by the 3 s workload drain, not a bound for missing copies.

| Arm | Only factor changed from the instrumented stock-settings arm |
| --- | --- |
| `buffer32` | Quinn FIFO budget from 1,152 to 36,864 **bytes**. The local queue and one-fragment-per-pump policy remain; the lab can hand a fragment to a nonempty FIFO if it fits. The name does not mean a 32-frame limit. |
| `newreno`, `bbr` | Replace Cubic, matching its 12,000-byte configured initial window. |
| `iw32` | Cubic with a 38,400-byte initial window. |
| `deadline1rtt`, `deadline4rtt` | Replace 250 ms with 1×/4× Quinn's smoothed RTT at forwarding start, clamped to 25–1,000 ms per connection. The selected value also covers reassembly and the UDP queue. |
| `latest` | While an unreliable `multiplayer.pose` is still queued, replace it only with a higher pose sequence for the same Core origin. Never coalesce chat, control or an already handed fragment. |
| `chat-stream` | Carry only `multiplayer.chat` DATA in one ordered QUIC unidirectional stream per direction, length-framed, keeping Core UDP bytes and acknowledgements unchanged. Datagram traffic and chat share the existing application queue budget; a partially written stream record must finish framing. |
| `stop-probe` | Identical transport to stock settings. After the original 8-second cutoff, keep shaping and observe natural helper exit up to 30 seconds instead of killing immediately. |

Each endpoint samples per-connection RTT, cwnd, congestion/loss, MTU and
negotiated datagram space. The controller's optional pacing rate is not the
internal Quinn packet pacer; the public API does not expose internal pacing
stalls or bytes in flight. A separate forwarding record captures queue
occupancy and discards by stage, backlogged handoff time, and fragment sizes
against the negotiated max. Sampled kernel highs are lower bounds; these
counters do not expose stock relay internal queues. The retry observer counts
repeated reliable **Core chat unit sequences**, not QUIC packets or generic
Core retransmits. The workload sends each app line once. Keys, addresses,
payloads and sequence values are not written to the diagnostic events.

Full per-connection samples and Linux queue observations are in the Actions
cell artifacts named by the JSON ledger. A nonzero teardown exit and an
8-second violation remain failures even if application measurements completed.

Delay variation follows sender sequence within each source, destination, and
channel stream. Offline replay of the retained application logs reproduced
the same delay-variation distributions in all 27 measured arms. The JSON
binds each replay to its original hosted cell and player-log manifest. The
failed random-loss Join arm still has no workload delay-variation sample.

## Security and production boundaries

The diagnostic build and explicit variant selection are both required. Pinned
server identity, per-player tokens, fixed relay upstream, exact loopback peers,
audit logging and the no-game-egress boundary are unchanged. The larger FIFO
can retain more stale, unrevocable fragments and consume more memory per
connection; it exceeds the accepted production residual. A different
controller or larger initial window can increase bursts and link contention.
Raising freshness trades less expiry for
older data if the path is backed up. Coalescing intentionally loses superseded
poses and needs a correct channel/origin boundary. The reliable experiment adds
bounded stream state and ordered retransmission, so old chat can temporarily
hold new chat behind it and outlive the datagram freshness budget once accepted
by Quinn. The peer can also open that one stream before token verification and
consume part of the existing bounded connection receive window; its contents
are not forwarded before authorization. The experiment does not relax Core's
MAC, replay or message validation. These are diagnostic tradeoffs, not
production defaults or an external authorization.
