# Provenance

Extracted from scubamount/sc-offline v0.7.8 (commit `4db58d237c5f77ef6b017c135a91970ae7806838`),
paths `plugins/multiplayer/` and `tools/multiplayer_workflow_test.cpp`, unchanged. GPL-3.0-only, as
in sc-offline. The `external/sco-core` gitlink records the Core source commit used for
development. The plugin uses the generated public headers; the relay uses only the network
portion of the `core-source` development kit. Core-produced packages carry their own
inventory, compatibility metadata and provenance. Local overrides are reported at configure time.

The `relay-import` branch adds sc-offline PR #133 (commit `97b0b7a`), restricted to the module's own
files; that PR's CHANGELOG and `docs/features.md` hunks belong to sc-offline and were left out.

sc-offline's own lineage and third-party notices:
[THIRD_PARTY_NOTICES.md](https://github.com/scuba-sc/sc-offline/blob/main/THIRD_PARTY_NOTICES.md).

## Rules protocol

The copyright holder, scubamount, contributed the rules host's original
protocol v1 header under an MIT grant on 2026-12-06. sc-mp subsequently
extended it as `plugins/multiplayer/sc_bridge/sc_protocol.h`. The grant
covers only this shared header; the client, its fixture, and the separate
co-presence wire code remain GPL-3.0-only. See [the per-file records](docs/legal/provenance.json).

## Experimental bounded medium

`spikes/authority-sdk/bounded_mem.h` adapts `tests/net_mem.h` from the published
sco-core `sdk-v2.4.0-rc.2` core-source kit, source
`844e136ccb280ad8cb43f73bc43c9447e8f6799d`, under GPL-3.0-only. The adapted helper
adds shared queue/payload limits, rejection accounting, and fail-closed receive.
The repository GPL license applies; this attribution does not settle the pending
outside-contribution rights below.

## Route B

`docs/internet-route-b.md` is an original, AI-assisted design contributed
under GPL-3.0-only. It references the public Core and sc-mp contracts and
RFC 9221; it includes no third-party implementation or game material.

The original AI-assisted path design (`docs/design/community-internet-path.md`)
and its reference cases (`qualification/platform3/community-internet/path-design/path_policy.py`
and `qualification/platform3/community-internet/path-design/test_path_cases.py`)
are contributed under GPL-3.0-only. They contain no third-party or game material.

`platform3/community-internet/transport/` contains the original AI-assisted
player, gateway and shared wire code, manifest, separately identified
development probe, lock and [dependency notices](platform3/community-internet/transport/THIRD_PARTY_NOTICES.md).
The lock resolves upstream crates; their source and compiled artifacts are not
vendored. The loopback fixture under
`qualification/platform3/community-internet/transport/` and its workflow
`.github/workflows/route-b.yml` are original GPL-3.0-only qualification code
using the real relay built from the pinned Core submodule. The relay's
`--loopback` switch uses the existing SDK UDP bind scope. No game material is
used or distributed.

The Route B bounded status writer (`wire/src/status.rs` within the transport
workspace) and its tests are original GPL-3.0-only code; no new external
dependency is added.

## Isolated relay qualification

`qualification/platform3/community-internet/transport/lab_player.cpp`,
`qualification/platform3/community-internet/transport/baseline.py`, and
`.github/workflows/route-b-baseline.yml` are original GPL-3.0-only qualification
code for sc-mp. The player uses the existing sc-mp wire encoders and the pinned
Core development kit. The harness uses Linux namespace, netem and optional
WireGuard interfaces and per-stream delay-variation metrics. It uses synthetic
payloads and no game material.

The paired lab adds original GPL-3.0-only code in
`qualification/platform3/community-internet/transport/{compare,compare_summary,route_failures}.py`
and `.github/workflows/route-b-compare.yml`. This code uses the existing Route B
fixture, pinned product binaries and Linux namespace controls. Results and the
redacted measurement/failure summaries are recorded in `docs/lab/`. No
additional third-party implementation or game material is distributed.

The focused Route B diagnosis adds original GPL-3.0-only lab code in
`transport/wire/src/{diagnosis,lab_forward}.rs` under
`platform3/community-internet/`, in
`qualification/platform3/community-internet/transport/diagnosis.py`, and in
`.github/workflows/route-b-diagnosis.yml`. It uses public Quinn APIs, the
pinned Core wire contract and the existing sc-mp pose/chat contracts. The
diagnosis report and redacted observations in `docs/lab/` are original hosted
lab output and analysis. No additional dependency or game material is
distributed.

`docs/lab/route-b-tune-summary.json` records the focused tuned comparison,
reduced from exact-revision hosted receipts. Its source artifact hash and
per-pair receipt hashes are included. The tuned transport and paired
fixture changes are original GPL-3.0-only code using the same public
interfaces, with no added dependency or game material.

The Route B receipt regressions in
`qualification/platform3/community-internet/transport/test_baseline.py` and
`test_compare_summary.py` in the same directory are original GPL-3.0-only
tests. The send-order delay-variation figures in the two focused reports
were reduced again from retained synthetic workload logs.

## Outside contributions

Code from anyone other than the maintainer is recorded here when it lands, under the terms in
[CONTRIBUTING.md](CONTRIBUTING.md). One row per contribution:

| Contributor (GitHub) | What and where | Source | Terms it came in under | Credit in history | Owner review |
| --- | --- | --- | --- | --- | --- |
| `zarilo88-ui` | The relay-support and ghost-smoothing work on this branch: `plugins/multiplayer/relay_wire.h`, `plugins/multiplayer/motion.h`, the relay and nearby-only paths in `plugins/multiplayer/multiplayer.cpp`, `plugins/multiplayer/.gitattributes`, `tools/multiplayer_motion_test.cpp`, additions to `tools/multiplayer_workflow_test.cpp` and `plugins/multiplayer/README.md`, `docs/relay-roadmap.md`, and the motion test target in `plugins/multiplayer/CMakeLists.txt` | sc-offline pull request #133 (closed), commit `97b0b7a`; `relay_wire.h` was originally described as a byte-for-byte copy of the standalone relay contract; the imported server now shares this header | Pull request to sc-offline; sc-offline's CONTRIBUTING says "By opening a pull request you agree your contribution is licensed under GPL-3.0-only." (see [CONTRIBUTING.md](CONTRIBUTING.md)) | Commit `1ad9e7b` is authored `scubamount` with `Co-authored-by: zarilo88-ui` and a `Co-Authored-By` trailer for an AI assistant; the merge of this branch keeps that commit | owner-attested by maintainer 2026-11-01; attribution and source record retained |
| `zarilo88-ui` | The bounded roster-read approach past 16 members in `plugins/multiplayer/multiplayer.cpp` (`Members`), re-implemented by the maintainer in commit `64c2dbe`, which names it; sc-mp pull request #1 closed without merge | sc-mp pull request #1 (closed) | Pull request to sc-mp; its historical terms and rights remain subject to maintainer review (see [CONTRIBUTING.md](CONTRIBUTING.md)) | Named in the commit message of `64c2dbe` | pending |
| `zarilo88-ui` | The relay server: `server/` (the program, its tests, its checks and the example config) and `cmake/ScoCoreSource.cmake`, with the matching lines in `CMakeLists.txt`, `README.md` and `plugins/multiplayer/README.md`. The imported server shares `plugins/multiplayer/relay_wire.h` with the plugin | `sco-relay` main at commit `c71f92a`, the contributor's standalone relay (described by the submitter as GPL-3.0-only and never published; its history is not part of this change). The submitter says the program was taken as it was, with its paths, includes and a few messages changed to this layout. The two boundary checks were adapted, not only moved: `server/tools/check-no-game-code.sh` reads a facts file that CMake writes, scans an explicit production set, admits only `relay_wire.h` outside `server/` and has two new checks (the kit's own tests are off; the CMake module sets the game pack off); `server/tools/check-net-boundary.sh` takes the kit as an argument and pins 15 kit files instead of 10. One test line was rewritten for GCC 13 (`server/tests/test_relay_wire.cpp`). The build is new: the server is built from the SDK's `core-source` kit instead of a submodule (`cmake/ScoCoreSource.cmake`). [sc-mp pull request #6](https://github.com/scuba-sc/sc-mp/pull/6) (closed; originally draft) | The submitter declared GPL-3.0-only and answered the source, rights and game-material questions in #6; see the maintainer's owner statement below (the submitter's attribution and source record are unchanged) | New commits authored `zarilo88-ui`, each with a `Co-Authored-By` trailer for an AI assistant | owner-attested by maintainer 2026-11-01; attribution and source record retained |
| `zarilo88-ui` | The relay no-game-code checker, install kit and their tests: `server/tools/check-no-game-code.sh`, `server/tests/test_no_game_code.sh`, `server/tests/CMakeLists.txt`, `server/deploy/install.sh`, `server/deploy/sco-relay.service`, `server/deploy/README.md`, and the corresponding `server/README.md` sections | sc-mp pull request #15, “relay: a one-command Linux install kit, and a tighter no-game-code check” | The submitter declares GPL-3.0-only and answered the source, rights and game-material questions in that pull request (see [CONTRIBUTING.md](CONTRIBUTING.md)) | Original contributor commits remain authored by the submitter with existing AI co-author trailers; maintainer hardening is in separate commits | owner-attested by maintainer 2026-11-01; attribution and source record retained |
| `zarilo88-ui` | Text chat in the multiplayer panel: the `multiplayer.chat` v1 layout in `plugins/multiplayer/multiplayer_wire.h`, the chat paths and panel nodes 20-23 in `plugins/multiplayer/multiplayer.cpp`, additions to `tools/multiplayer_workflow_test.cpp` and `server/tests/test_udp.cpp`, and chat/admission status documentation in `plugins/multiplayer/README.md`, `README.md` and `docs/session-modes.md` | sc-mp pull request "multiplayer: text chat in the panel (multiplayer.chat v1)" | Pull request to sc-mp under GPL-3.0-only; maintainer owner statement recorded below (see [CONTRIBUTING.md](CONTRIBUTING.md)) | Original commits remain authored by the contributor with existing AI co-author trailers | owner-attested by maintainer 2026-11-01; attribution and source record retained |

The maintainer selected GPL-3.0-only contribution checks while preserving
contributor credit. On 2026-11-01, the maintainer stated that they own the rights
to the code involved in sc-mp PRs #14–#20. This is recorded as a user statement,
not an independent legal determination. Contributor attribution, sources and
terms above remain as recorded; this entry does not claim separate verification
of the underlying history. "Pending" means the maintainer has not yet reviewed
that row or recorded an applicable owner statement.
