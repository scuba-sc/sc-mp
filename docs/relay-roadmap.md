# Multiplayer roadmap

## SDK 2.5.0 development line: private co-presence

Listen hosting and [sco-relay](../server/README.md) provide the LAN/VPN
co-presence design: explicit Join, local ghosts, and session text chat. The
relay forwards messages and keeps a roster; it does not own a world or count
as a player. Current transport authenticates traffic but does not encrypt it.
The plugin and relay [build from the Core source pin](../README.md#build);
the SDK version is informational, but both sides must use the same co-presence
wire generation.

No peer needs to be configured or reachable for offline mode. The launcher
must establish the game firewall sandbox; the relay's `allowed_addresses`
filter is separate and does not give the game public network access. Windows
and Linux builds, synthetic SDK services, and loopback UDP exercise the current
design. Earlier installer trials ran in containers. None proves two-PC play,
native admission, or gameplay. **Not run in game.**

## Community-run internet play

[KCD:MP's community servers](https://docs.kcd-mp.com/guides/public-server/)
are a reference for what players and operators can do: host a server, choose
where to join, and eventually find listed servers. This is a design reference,
not a choice to copy its implementation or promise feature parity.

1. **Qualify the private path on the 2.5.0 development line.** Exercise explicit
   consent, operator setup and rollback, two-player co-presence, and cleanup
   after leaving or losing the host. Keep synthetic and native evidence
   separate. This milestone is not an internet-play claim or a release.
2. **Design and lab-qualify Route B: explicit, unlisted internet join.** The
   owner selected [Route B](internet-route-b.md) on 2026-12-06 for design and lab
   qualification only. A separate helper connects to the chosen community
   gateway over an authenticated, encrypted connection; the game's only Route B
   endpoint is same-PC loopback. Direct public game egress remains deferred.
   LAN/VPN remains the current private path. No public service is authorized,
   and no wider playtest proposal precedes measured lab evidence for join,
   reconnect, tail latency, jitter, and queue and drop behavior.
3. **Consider optional discovery later.** A browser could help players find
   community servers, but it would not join for them or replace consent.
   Unlisted join must work without it; offline play needs neither. A directory
   or public service needs a separate decision about who operates it.

Rule 11 still applies: no connection to Cloud Imperium Games' services, no
anti-cheat bypass, no telemetry, and no account tampering. Internet play here
means players choosing a community-run server, not reconnecting to official
services. Multiplayer failure must not block an otherwise isolated offline launch.

## Separate rules-host qualification

The same-PC [rules adapter](../plugins/multiplayer/sc_bridge/README.md) is
separate from co-presence. [Headless regressions](../qualification/platform3/session-authority/star-regression/README.md)
exercise local IPC and rules behavior, not native effects, durable recovery,
or ABI 2 acceptance. The first shared outcome is still the owner's decision
(`GATE-MP-OUTCOME` is open). Prove who committed that outcome, what the other
player sees, and what can be recovered after failure before considering more
modes or durable saves. Co-presence does not wait for this decision or become
shared simulation when the rules host is absent.

## Historical baseline (2026-11-02)

At that date main was `9b73627b07a4d7a585b68f38ba6a50e4fb3968fa`, with
integration PRs #14–#18 and #20 merged. The published SDK 2.4.0 source was
`6106fa3639cbcc28f78a1ded8de2707de019f4d3`.

The initial [relay support and ghost smoothing](https://github.com/scuba-sc/sc-offline/pull/133)
introduced a player-only roster, nearby-only forwarding, and buffered poses.
Its Windows/Linux build, golden-wire, synthetic motion, and loopback join
results describe that historical baseline, not the current source pin or a
native game run. The current supported topologies and their limits are in
[Session modes](session-modes.md).
