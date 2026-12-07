# Route B lab results

This is an isolated Linux transport comparison, not a release, operating budget,
public service, independent-host WAN trial, or Windows sandbox qualification.
**Not run in game.** Rule 11 is unchanged.

## Tuned Route B: focused exact-head comparison

The [focused hosted run](https://github.com/scuba-sc/sc-mp/actions/runs/47812460818)
measured `09a9ff9cddba993cd11dd6b70cdf6965f88f9f7e` against stock direct UDP
on the same runner for each pair, with Core
`764ef7e5f97218c2dfabb0278a3e95e4838c51b2`. The candidate binary was built
without the diagnostic feature. The full receipt hashes, binary hashes,
jitter, queue highs, drops, unconfirmed copies, and gate inputs are in the
[focused JSON](route-b-tune-summary.json). The screen used **one observation
per cell, always direct first**. It was not a repeated or counterbalanced
A/B study, and it does not establish statistical significance.

The fix uses Quinn's stock BBR congestion controller with the previous
12,000-byte initial window. It keeps the 250 ms freshness limit and the
single-fragment residual in Quinn. Neither the latest-wins nor the
reliable-chat diagnostic became product behavior: latest-wins alone
reduced delivered poses under delay, and the extra ordered stream made
the burst-loss chat tail worse. See the [mechanism report](route-b-diagnosis.md).
The helper now gives all Quinn endpoints a shared 750 ms to drain after
requesting Leave. Local exit is not proof of delivery; remote timeout and
lease rules are unchanged.

The [Linux and Windows loopback workflow](https://github.com/scuba-sc/sc-mp/actions/runs/47812460632)
passed on the measured head. The Linux fixture covers an authorized
helper stopping on a blackholed, previously delayed path and separately
proves that a delivered close permits a fresh authenticated Join. The Rust
tests cover the shared grace, the actual controller on both pinned QUIC
endpoints, and the one-late-fragment limit.

The exact-head functional recovery/refusal job also passed. Timed
restore-to-ready was not measured by the focused network profiles; the
3 s timed recovery budget belongs to the full matrix.

**Seven of eleven focused pairs met the proposed budgets. Four did not, so
the full 140-pair matrix was not started.** Direct and candidate both
completed all eleven workloads and all expected joins. The figures below
are **before / paired direct / after**: “before” is the prior Route B
matrix median, and “paired direct” and “after” are the new single matched
pair. Delivery and latency use the unaffected cohort.

| Players / profile | Pose delivered (%) | Chat delivered (%) | Pose p99 (ms) | Chat p99 (ms) | Join p50 (ms) |
| --- | ---: | ---: | ---: | ---: | ---: |
| 3 / clean | 100.00 / 100.00 / 100.00 | 100.00 / 100.00 / 100.00 | 3.09 / 2.30 / 4.76 | 2.94 / 2.30 / 2.74 | 166.29 / 174.42 / 197.90 |
| 3 / RTT200 | 90.21 / 99.79 / 99.38 | 100.00 / 100.00 / 100.00 | 484.54 / 262.13 / 270.63 | 430.57 / 269.39 / 240.06 | 1,984.52 / 1,204.14 / 1,798.77 |
| 3 / burst5 | 94.17 / 89.17 / 94.58 | 100.00 / 100.00 / 100.00 | 2.87 / 2.27 / 5.51 | 203.77 / 202.29 / 2.76 | 203.38 / 172.84 / 402.31 |
| 15 / clean | 100.00 / 100.00 / 100.00 | 100.00 / 100.00 / 100.00 | 4.53 / 2.84 / 4.66 | 4.36 / 3.17 / 3.92 | 780.91 / 441.14 / 460.97 |
| 15 / RTT80 | 46.15 / 100.00 / 100.00 | 89.43 / 100.00 / 100.00 | 345.11 / 108.10 / 108.05 | 14,431.42 / 105.46 / 107.93 | 1,218.83 / 996.94 / 1,360.23 |
| 15 / RTT200 | 17.57 / 99.48 / 99.08 | 30.27 / 100.00 / 100.00 | 639.94 / 264.67 / 265.45 | 25,261.18 / 272.10 / 394.55 | 2,183.93 / 1,391.86 / 1,888.53 |
| 15 / random5 | 90.38 / 90.39 / 90.38 | 100.00 / 100.00 / 100.00 | 8.36 / 2.85 / 3.06 | 403.50 / 303.56 / 400.92 | 663.62 / 585.10 / 726.60 |
| 15 / burst3 | 93.44 / 93.56 / 94.12 | 100.00 / 100.00 / 100.00 | 60.74 / 3.67 / 7.07 | 603.92 / 206.78 / 205.06 | 721.35 / 634.44 / 702.05 |
| 15 / burst5 | 87.24 / 89.72 / 89.62 | 100.00 / 100.00 / 100.00 | 102.87 / 2.91 / 4.43 | 2,769.85 / 603.37 / 602.86 | 527.31 / 507.23 / 428.05 |
| 15 / reorder | 78.10 / 100.00 / 100.00 | 99.96 / 100.00 / 100.00 | 311.27 / 88.59 / 88.83 | 3,167.53 / 88.60 / 88.76 | 1,274.04 / 968.26 / 1,107.12 |
| 15 / slow | 100.00 / 100.00 / 99.03 | 100.00 / 100.00 / 100.00 | 6.10 / 2.72 / 4.99 | 5.21 / 2.88 / 735.09 | 754.01 / 584.30 / 549.41 |

Join p99, pose delay variation (p99 absolute consecutive delay change in
**send-sequence order** within a directed stream), and Linux netem drops are
**direct / candidate**. Sampled UDP socket drops were zero in every focused
pair. Replaying the retained application logs in send order reproduced the
same numbers in all 24 measured arms, including the two slow controls. The
JSON records the original run and per-arm log manifest hashes. The
archived counter receipts predate terminal tags and cannot satisfy the
revised counter-coverage gate; the archived performance verdict stays red.

| Players / profile | Join p99 (ms) | Pose IPDV p99 (ms) | Netem drops |
| --- | ---: | ---: | ---: |
| 3 / clean | 176.51 / 200.29 | 0.23 / 2.77 | 0 / 0 |
| 3 / RTT200 | 1,334.18 / 2,274.63 | 91.04 / 91.71 | 0 / 0 |
| 3 / burst5 | 375.02 / 726.45 | 1.93 / 3.54 | 168 / 258 |
| 15 / clean | 465.58 / 506.56 | 1.86 / 3.01 | 0 / 0 |
| 15 / RTT80 | 1,407.83 / 2,080.77 | 41.12 / 40.52 | 0 / 174 |
| 15 / RTT200 | 2,660.13 / 2,672.31 | 95.18 / 96.48 | 638 / 2,606 |
| 15 / random5 | 1,179.45 / 2,116.33 | 1.99 / 1.36 | 3,548 / 5,154 |
| 15 / burst3 | 1,669.32 / 1,242.57 | 1.98 / 5.88 | 1,990 / 3,099 |
| 15 / burst5 | 1,184.43 / 2,197.17 | 1.98 / 2.93 | 3,555 / 5,440 |
| 15 / reorder | 1,424.18 / 1,621.47 | 83.97 / 83.74 | 0 / 0 |
| 15 / slow | 1,011.50 / 1,901.43 | 1.96 / 3.71 | 22,765 / 6,648 |

**What remains worse:**

- **RTT200, 15 players:** Pose p99 and p99.9 were within 1.1 ms of direct,
  and chat delivery recovered to 100%. Gateway `drop_full` fell from a
  historical median of 62,971 to seven (all rate drops); its max queue
  depth fell from 32 to nine and no outbound frames expired. But chat p99
  was 395 ms versus 272 ms direct, above the 340 ms focused limit, and
  Linux netem counted 2,606 drops versus 638 direct. These counts include
  different wire traffic; they are not application loss rates.
- **Clean, 15 players:** Both paths delivered every offered pose and chat
  copy, but the normal clean lane and the same-duration slow control both
  failed the zero-`drop_full` budget. The normal lane's gateway recorded
  1,662 `drop_full`, 1,660 of them rate drops, and the matched clean
  control recorded 1,605 and 1,577 respectively. Helpers contributed a
  further 8 and 12, all rate drops. The cumulative counts do not show
  when they occurred; they do not justify raising the rate limit.
- **Burst5, 15 players:** Join p99 was 2,197 ms versus 1,184 ms direct,
  exceeding the `direct + 1,000 ms` budget by about 13 ms in this pair.
  Pose delivery and chat p99 met their loss-profile limits. Under random5,
  tuned chat p99 was 401 ms versus 304 ms direct but still within budget.
- **Slow receiver, 15 players:** Unaffected chat p99 was 735 ms versus
  2.88 ms direct and 4.08 ms in the candidate's full-duration clean
  control, above the 250 ms limit. All chat copies to unaffected peers
  arrived, but the fifth slice hit 1,406 ms p99 and the next fell back to
  2.84 ms; there was no sustained rise across the six slices. The only
  observed candidate netem drops were on the shaped egress. The shaped
  receiver itself got 0.51% of offered chat copies versus 2.74% direct.
  The focused run does not localize the unaffected chat spike.

**Shutdown passed:** the shaped helper was observed exited with code 0
about **763 ms** after TERM, with `stopped` and no forced kill. None of the
other helpers or the gateway breached the original 8-second grace. The
[time-to-exit probe before the fix](route-b-diagnosis.md#why-the-slow-helper-exceeds-8-seconds)
saw the unbounded `wait_idle()` take 29.016 s, and the prior matrix had
ten forced slow-helper kills. This is a fixed local shutdown bound,
not a guarantee that a dropped Leave reached the remote relay.

The focused screen uses the proposals below, treats `reorder` like the
delay profiles, and sets clean/delay/reorder chat p99 at the larger of
`direct + 25 ms` or `1.25 × direct`. These are screening thresholds, not
approved release limits.

## Prior matched qualification

The [first paired workflow](https://github.com/scuba-sc/sc-mp/actions/runs/47780482941)
was canceled because its candidate was superseded by review changes to status
I/O, transport queue freshness, relay silence detection and lease timing.
Its incomplete comparison is not a qualification receipt.

## Evidence and reproduction

[The final paired run](https://github.com/scuba-sc/sc-mp/actions/runs/47791308745)
uses lab revision `f8f8eeaf40974cca95e1a755ccbaf78d4a9c1f19`, transport
`48379ae523d1ad53052594f7ab13305b6ba1c8f2`, and Core
`764ef7e5f97218c2dfabb0278a3e95e4838c51b2`. A later reviewed transport commit,
`10980787eb398d9a1201a4db6da9d333c67e9f19`, adds a terminal discard-counter
update and a dev-only test dependency. It does not change forwarding, queue
behavior, deadlines, or wire bytes. The measured binary identities remain
those of the run, not of that later accounting change.

The PR triggers a clean paired smoke and an isolated failure suite.
To run the full matrix from a named review branch:

```sh
gh workflow run build.yml --ref agent/mp-route-b-lab -f route_b_full=true
```

The hosted job builds `sco-relay`, `route-b-lab-player`, and `route_b_core_peer`
with CMake from the checked-out Core submodule, and builds the link and probe
with `cargo +stable build --locked --release`. Each of ten runner shards
executes 14 pairs sequentially. A full matrix contains 140 pairs, five repeats
of each of the 28 count/profile cells. Repetitions of a given cell land on
five distinct shards. The rollup checks the head, Core pin, run identity,
binary hashes and complete repetition inventory before grouping results.

## Do not promote Route B at this capacity

The final run retained all 140 planned pairs. The baseline measured all 140
lanes; Route B measured 138. Two candidate-only failures made the workload
workflow red. The rollup and separate PR smoke and negative suite passed.
Healthy clean-path timings did not predict capacity under delay.

- **15 players, 200 ms RTT + jitter:** Median delivery between the unaffected
  cohort fell from 99.36% to 17.57% for pose and from 100% to 30.27% for
  chat. Delivered pose p99 rose from 266 to 640 ms; delivered chat p99 rose
  from 268 ms to 25.26 s. Candidate chat p99 ranged from 25.14 to 25.29 s,
  and pose delivery from 17.04% to 17.71%, across all five runs. This is
  repeatable loss and delay, not just a noisier tail.
- **15 players, 80 ms RTT + jitter:** Direct delivered 100% of both traffic
  classes between the unaffected players. Route B medians were 46.15% pose
  and 89.43% chat. Chat p99 rose from 108 ms to 14.43 s (14.04–20.33 s).
  The 200 ms profile at three players still lost more poses on Route B
  (90.21% versus 99.58%); chat stayed at 100%.
- **One slow receiver at capacity:** The other players largely retained
  delivery (candidate pose 99.88–100%, chat 100%), but median pose p99
  increased from 2.84 to 6.10 ms and chat p99 from 2.46 to 5.21 ms. Candidate
  unaffected chat p99 stayed between 4.59 and 6.04 ms across the six slice
  medians, not a steadily rising tail. The slow receiver saw 4.71% pose
  and 1.38% chat versus 4.51% and 1.92% direct, respectively. Both paths
  reached the 64-packet qdisc cap on its shaped receive link.
- **Forced teardown:** The slow receiver's helper exceeded the 8-second
  SIGTERM grace in **10 of 10** final slow runs: five at three players
  and five at fifteen. The harness recorded SIGKILL and kept the completed
  workload; no gateway was forcibly stopped. This is a lifecycle failure,
  not an application delivery sample or a pass.
- **Two incomplete candidate lanes:** One three-player 5% burst Join
  ended with `server_unreachable`. One 15-player relay restart did not
  recover all players before the 20-second post-restore deadline. Helpers
  emitted `relay_down` and terminated; a fresh Core Join through a dead
  helper cannot work. The direct companions completed. A launcher-mediated
  fresh helper start after a terminal relay error is not qualified by this
  restart case.

At 200 ms, the candidate gateway UDP→QUIC queue reached **32 datagrams /
12,479 bytes** (median run high), counted 62,971 `drop_full` including 1,547
`drop_rate`, and counted 1,946 expiry drops (separate per-run medians).
The helper UDP→QUIC maximum was 32 datagrams / 2,967 bytes (22 full,
273 expired median); reverse directions peaked at two datagrams and
reported no drops. Candidate netem drops were 12 median versus 543 direct;
sampled UDP drops were zero median on both paths, although two runs lost
some at the gateway socket (maximum 71). Relay RSS maxima were 5,228 KiB
median candidate versus 4,408 KiB direct. Client Core retransmits rose
from 338 to 1,618; no final-slice RTT200 chat copies arrived by the drain
deadline in any candidate run. At 80 ms the candidate qdiscs and sockets dropped
nothing in all five runs, but its gateway counted 37,672 full/rate drops
median. This localizes the dominant observed loss to feeding QUIC from
the gateway, rather than the stock relay's observed Linux queues. Stock
Core's internal queues, and Quinn congestion window, flight size, pacer
state and loss/recovery counts, are not exposed. Window/pacer stalls and
ordered Core chat retries are plausible contributors, not isolated causes.

**Follow-up proposals, not fixes in this comparison:** Export per-connection
smoothed RTT, congestion window, bytes in flight, packets lost, and time unable
to hand a fresh datagram to Quinn. Pair the same 15-player workload at RTT200
with and without configured jitter; then vary the congestion controller or
pacing policy one at a time only if those measurements isolate it. If blocked
handoff persists without transport congestion, compare a wake-driven
single-fragment handoff against the current polling loop without widening
queues or deadlines. Require the p99, discard reasons and unaffected delivery
to improve together. Separately, bound graceful helper close under the same
shaped peer and assert the launcher can reap it without reopening consent.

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

The historical receipt retains p50/p90/p99/p99.9/max, arrival-order per-stream
RFC 3550 jitter and absolute delay variation, expected/queued/delivered copies,
sampled kernel queue highs/drops, client `QueueFull`, relay RSS, and candidate
forwarder counters. The send-sequence metric was not re-reduced for this
historical matrix. A shaped receiver is separated from the other-to-other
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

## Final per-profile measurements

Values are median [min–max] across repetitions, direct → candidate.
Times are ms; delivery columns are percentages. A dash means no measured sample.

### 3 players

| Profile | Runs D/C | Join p50 | Pose p99 | Chat p99 | Pose delivery | Chat delivery |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| clean | 5/5 | 142.02 [116.39–172.81] → 166.29 [136.08–197.57] | 2.22 [2.14–2.53] → 3.09 [2.68–3.46] | 2.41 [2.17–2.48] → 2.94 [2.50–3.93] | 100.00 [100.00–100.00] → 100.00 [100.00–100.00] | 100.00 [100.00–100.00] → 100.00 [100.00–100.00] |
| rtt20 | 5/5 | 783.22 [404.03–830.09] → 567.29 [465.47–576.24] | 29.18 [28.17–30.08] → 29.35 [28.85–31.56] | 27.82 [25.87–28.09] → 27.83 [26.34–29.11] | 100.00 [100.00–100.00] → 100.00 [100.00–100.00] | 100.00 [100.00–100.00] → 100.00 [100.00–100.00] |
| rtt80 | 5/5 | 915.43 [561.71–986.19] → 1221.91 [608.92–1450.24] | 107.01 [106.01–111.22] → 113.44 [109.99–121.89] | 105.45 [98.89–117.86] → 111.80 [104.70–132.70] | 100.00 [100.00–100.00] → 100.00 [100.00–100.00] | 100.00 [100.00–100.00] → 100.00 [100.00–100.00] |
| rtt200 | 5/5 | 1021.61 [964.63–1299.49] → 1984.52 [1740.17–2347.88] | 269.54 [263.44–270.33] → 484.54 [465.01–508.90] | 254.24 [236.32–267.07] → 430.57 [388.26–556.32] | 99.58 [99.38–100.00] → 90.21 [86.67–93.33] | 100.00 [100.00–100.00] → 100.00 [100.00–100.00] |
| random1 | 5/5 | 141.25 [113.39–173.86] → 163.06 [138.10–194.82] | 2.51 [2.23–2.54] → 2.98 [2.80–3.31] | 2.45 [2.14–206.41] → 2.85 [2.49–205.17] | 97.92 [97.08–98.75] → 98.12 [97.92–98.75] | 100.00 [100.00–100.00] → 100.00 [100.00–100.00] |
| random3 | 5/5 | 171.79 [143.36–188.62] → 164.07 [129.17–217.44] | 2.22 [2.18–2.52] → 3.01 [2.72–4.53] | 204.14 [2.47–605.99] → 205.06 [2.53–207.13] | 93.75 [92.50–95.00] → 94.17 [93.75–95.21] | 100.00 [100.00–100.00] → 100.00 [100.00–100.00] |
| random5 | 5/5 | 118.31 [102.59–174.74] → 144.50 [124.84–1723.01] | 2.45 [2.22–2.48] → 3.30 [3.05–4.06] | 205.34 [203.64–206.55] → 204.47 [203.86–603.35] | 90.00 [88.75–91.67] → 90.83 [89.17–92.29] | 100.00 [100.00–100.00] → 100.00 [100.00–100.00] |
| burst1 | 5/5 | 171.94 [142.01–187.66] → 179.82 [164.32–208.11] | 2.23 [2.20–2.58] → 2.92 [2.51–3.10] | 202.00 [2.27–604.91] → 2.98 [2.56–203.39] | 97.92 [97.08–99.58] → 98.54 [97.92–99.17] | 100.00 [100.00–100.00] → 100.00 [100.00–100.00] |
| burst3 | 5/5 | 141.82 [117.94–171.70] → 149.06 [115.06–165.32] | 2.39 [2.19–2.51] → 3.04 [2.83–3.10] | 203.05 [2.29–602.77] → 3.89 [2.51–206.53] | 94.79 [93.12–96.04] → 97.71 [95.83–98.12] | 100.00 [100.00–100.00] → 100.00 [100.00–100.00] |
| burst5 | 5/4 | 171.59 [142.57–330.39] → 203.38 [144.87–345.29] | 2.22 [2.19–2.55] → 2.87 [2.61–3.33] | 206.02 [202.46–608.51] → 203.77 [2.65–206.85] | 91.88 [88.33–92.71] → 94.17 [92.29–94.79] | 100.00 [100.00–100.00] → 100.00 [100.00–100.00] |
| reorder | 5/5 | 496.78 [489.16–530.29] → 741.73 [733.87–1198.16] | 88.41 [88.18–89.56] → 89.60 [89.04–89.86] | 87.12 [86.18–88.72] → 87.66 [86.97–90.07] | 100.00 [100.00–100.00] → 100.00 [100.00–100.00] | 100.00 [100.00–100.00] → 100.00 [100.00–100.00] |
| slow | 5/5 | 102.48 [89.85–118.65] → 125.02 [111.45–149.06] | 2.31 [2.19–2.51] → 3.21 [3.05–3.51] | 2.42 [2.16–2.54] → 2.89 [2.40–3.32] | 100.00 [100.00–100.00] → 100.00 [100.00–100.00] | 100.00 [100.00–100.00] → 100.00 [100.00–100.00] |
| outage | 5/5 | 141.71 [116.14–173.95] → 163.22 [136.70–198.24] | 2.44 [2.23–2.71] → 3.00 [2.78–3.12] | 2.46 [2.17–2.65] → 2.90 [2.66–3.40] | 100.00 [100.00–100.00] → 100.00 [100.00–100.00] | 100.00 [100.00–100.00] → 100.00 [100.00–100.00] |
| restart | 5/5 | 142.21 [113.97–170.98] → 164.32 [142.09–200.77] | 2.28 [2.24–2.55] → 3.13 [2.59–5.09] | 2.41 [2.27–2.46] → 2.78 [2.34–2.99] | 96.29 [96.29–96.56] → 96.29 [96.14–96.42] | 95.00 [95.00–95.12] → 95.24 [95.00–95.24] |

### 15 players

| Profile | Runs D/C | Join p50 | Pose p99 | Chat p99 | Pose delivery | Chat delivery |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| clean | 5/5 | 720.32 [527.00–741.96] → 780.91 [572.01–818.15] | 3.02 [2.58–4.29] → 4.53 [4.23–7.31] | 3.32 [2.51–3.96] → 4.36 [2.87–6.67] | 100.00 [100.00–100.00] → 100.00 [100.00–100.00] | 100.00 [100.00–100.00] → 100.00 [100.00–100.00] |
| rtt20 | 5/5 | 811.12 [696.12–1010.96] → 738.94 [688.30–918.85] | 28.55 [28.53–28.67] → 32.31 [30.91–37.03] | 28.48 [28.09–28.65] → 35.11 [30.79–39.99] | 100.00 [100.00–100.00] → 100.00 [100.00–100.00] | 100.00 [100.00–100.00] → 100.00 [100.00–100.00] |
| rtt80 | 5/5 | 1179.19 [990.44–1239.29] → 1218.83 [1197.26–1496.77] | 108.20 [107.93–108.61] → 345.11 [341.73–346.63] | 108.43 [107.15–110.10] → 14431.42 [14040.85–20325.21] | 100.00 [100.00–100.00] → 46.15 [45.42–46.43] | 100.00 [100.00–100.00] → 89.43 [83.99–93.05] |
| rtt200 | 5/5 | 1339.53 [1203.00–1523.68] → 2183.93 [1876.82–2387.30] | 265.67 [265.06–266.79] → 639.94 [631.35–666.14] | 267.92 [263.37–269.95] → 25261.18 [25139.91–25286.59] | 99.36 [99.32–99.39] → 17.57 [17.04–17.71] | 100.00 [100.00–100.00] → 30.27 [24.05–35.61] |
| random1 | 5/5 | 721.96 [532.71–751.47] → 741.84 [540.10–768.75] | 2.53 [2.34–4.19] → 6.45 [3.07–7.06] | 202.54 [104.24–202.61] → 202.43 [201.34–204.31] | 98.14 [97.84–98.16] → 98.02 [97.97–98.13] | 100.00 [100.00–100.00] → 100.00 [100.00–100.00] |
| random3 | 5/5 | 457.00 [431.82–729.21] → 484.68 [435.75–700.35] | 2.80 [2.40–3.84] → 5.52 [3.88–10.55] | 205.14 [203.51–206.20] → 204.98 [203.88–403.12] | 94.34 [93.75–94.70] → 94.14 [93.42–94.62] | 100.00 [100.00–100.00] → 100.00 [100.00–100.00] |
| random5 | 5/5 | 634.36 [469.45–660.71] → 663.62 [460.35–684.29] | 3.18 [2.61–3.69] → 8.36 [7.59–10.52] | 403.30 [301.82–539.91] → 403.50 [304.63–602.73] | 90.09 [89.77–90.62] → 90.38 [90.17–90.72] | 100.00 [100.00–100.00] → 100.00 [100.00–100.00] |
| burst1 | 5/5 | 577.89 [444.35–717.35] → 565.87 [467.53–820.24] | 2.95 [2.61–4.01] → 7.89 [5.67–8.97] | 202.40 [199.77–202.48] → 203.96 [202.41–205.23] | 97.96 [97.73–98.24] → 97.93 [97.63–98.12] | 100.00 [100.00–100.00] → 100.00 [100.00–100.00] |
| burst3 | 5/5 | 699.00 [574.63–765.12] → 721.35 [554.30–765.22] | 3.06 [2.72–3.66] → 60.74 [48.52–72.55] | 203.67 [203.62–206.72] → 603.92 [210.43–3003.18] | 94.31 [94.03–94.73] → 93.44 [91.73–93.80] | 100.00 [100.00–100.00] → 100.00 [100.00–100.00] |
| burst5 | 5/5 | 532.99 [411.68–677.88] → 527.31 [462.44–637.28] | 2.90 [2.44–3.88] → 102.87 [84.34–138.56] | 402.98 [206.11–503.57] → 2769.85 [603.26–5004.71] | 90.95 [90.44–91.20] → 87.24 [86.73–89.12] | 100.00 [100.00–100.00] → 100.00 [99.85–100.00] |
| reorder | 5/5 | 1031.96 [873.26–1147.72] → 1274.04 [968.66–1356.10] | 88.60 [88.51–88.63] → 311.27 [310.16–314.14] | 88.43 [88.20–88.64] → 3167.53 [2614.50–5056.29] | 100.00 [100.00–100.00] → 78.10 [77.39–79.66] | 100.00 [100.00–100.00] → 99.96 [99.52–100.00] |
| slow | 5/5 | 722.61 [543.62–751.93] → 754.01 [566.90–769.46] | 2.84 [2.47–3.82] → 6.10 [4.51–8.55] | 2.46 [2.33–3.82] → 5.21 [4.28–9.74] | 100.00 [100.00–100.00] → 100.00 [99.88–100.00] | 100.00 [100.00–100.00] → 100.00 [100.00–100.00] |
| outage | 5/5 | 698.85 [550.77–796.20] → 806.47 [557.22–826.37] | 2.80 [2.41–3.75] → 5.48 [4.40–7.49] | 2.51 [2.33–4.26] → 3.76 [3.56–6.42] | 100.00 [100.00–100.00] → 100.00 [100.00–100.00] | 100.00 [100.00–100.00] → 100.00 [100.00–100.00] |
| restart | 5/4 | 758.07 [541.51–772.60] → 695.46 [570.22–842.78] | 2.81 [2.67–3.70] → 5.14 [3.22–7.30] | 3.50 [2.36–4.32] → 5.55 [4.03–6.65] | 96.22 [96.02–96.43] → 95.07 [94.93–95.20] | 94.78 [94.21–95.23] → 93.45 [93.14–93.73] |

### Restore-to-ready

Values use the slowest applicable player in each run; imposed outage is excluded.

| Players | Fault | Restore-to-ready (ms) |
| ---: | --- | ---: |
| 3 | outage | 102.31 [90.06–118.64] → 124.55 [111.52–143.12] |
| 3 | restart | 142.21 [119.14–180.25] → 148.03 [122.19–176.04] |
| 15 | outage | 132.88 [103.24–136.47] → 150.60 [127.83–161.70] |
| 15 | restart | 790.94 [601.53–836.29] → 738.68 [611.99–869.40] |

## Failure and recovery messages

The [isolated loopback failure job](https://github.com/scuba-sc/sc-mp/actions/runs/47791318584/job/146535529788)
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
| Disallowed backend target, missing or malformed gateway configuration | “Multiplayer configuration is invalid or unavailable.” Operator status; gateway did not listen. |
| Tampered audit | “The community server's audit is unavailable. Contact the host.” Gateway exited 3 without listening. The distinct exit was observed even with a dead status sink. |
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

## Appendix: preliminary paired run

[Run 47785731540](https://github.com/scuba-sc/sc-mp/actions/runs/47785731540)
used lab `13531abdeb407b554ce6e2da518b9deeccb4caf8` and transport `19e0f669`.
One runner shard was canceled and produced no receipt. Nine shards retained
126 pairs: all 126 direct lanes measured and 115 candidate lanes measured.
The other eleven candidate lanes included nine 8-second deadlines closing a
helper in the slow profile, one failed recovery after restart
(`reconnect after restore` timed out), and one `server_unreachable` during
burst loss. The old harness discarded the slow lanes' app metrics when
teardown timed out. Those outcomes are not zeros or additional repetitions.

| Capacity case | Retained pairs | Direct pose / chat delivery | Preliminary candidate pose / chat delivery | Direct / candidate chat p99 |
| --- | ---: | ---: | ---: | ---: |
| 80 ms RTT + jitter | 4 | 100% / 100% | 45.88% / 92.84% | 108 ms / 14.67 s |
| 200 ms RTT + jitter | 5 | 99.38% / 100% | 17.94% / 27.60% | 264 ms / 25.23 s |

The preliminary transport attempted to evict old Quinn FIFO entries with a
marker and counted those attempted evictions. The final transport removed the
race and the purge marker, bounds the FIFO to one handed-off fragment, and
counts application-side expiry. The old `drop_quinn_expired` detail is not
comparable to a final application discard total. The final harness also
retains completed measurements when shaped teardown needs a kill. Compare
the transport runs using delivery and latency first; do not infer a queue or
delivery improvement simply because the counters now classify drops
differently.

At 15 players and 200 ms, final median pose p99 was 640 ms versus 543 ms
preliminary, with non-overlapping run ranges; chat delivery rose from 27.60%
to 30.27% but its range overlaps, and the delivered chat tail remained about
25 s. At 80 ms, the retained preliminary and final chat tail ranges overlap
and both lose over half the candidate's pose copies at capacity. Final RTT
behavior did not improve enough to change the decision. The final slow-peer
data is visible because of measurement/cleanup separation, not because slow
helper shutdown was fixed.
