# sc-mp

Private co-presence for [sc-offline](https://github.com/scuba-sc/sc-offline): an optional
`multiplayer` plugin that lets players who all run sc-offline see each other as ghosts in their own
offline games, over a LAN or VPN.

This module used to live in the sc-offline repository. It now has its own home so it can move at its
own pace; sc-offline does not ship it.

## Status

Development preview for the Core SDK 2.5.0 line, not a published 2.5.0 release.
**Not run in game.** Windows and Linux CI build and test the loaded plugin with
synthetic SDK services and the relay with synthetic clients and loopback UDP.
The separate rules host has its own headless regression lane. None of those
checks proves two-PC LAN/VPN play, native game authority or durable recovery.
The plugin uses public sco-core headers and requires positive offline admission.

## Layout

The files keep the paths they had in sc-offline, so history and patches carry over unchanged:

| Path | What it is |
| --- | --- |
| `plugins/multiplayer/` | the plugin: `multiplayer.cpp`, `multiplayer_wire.h`, the concrete `plugin.ini` source manifest, CMake's `plugin.ini.in` platform template, and its own `README.md` (protocol, settings, consent) |
| `tools/multiplayer_workflow_test.cpp` | the module's workflow test |
| `server/` | the Windows/Linux relay server (`sco-relay`): a program that carries a session and is never a player, with its own `README.md`, tests and checks. It shares `plugins/multiplayer/relay_wire.h` with the plugin |
| `external/sco-core` | the sole Core pin, a Git submodule tracking `main` |
| `cmake/` | builds the plugin development SDK and relay `core-source` kit from that checkout |

## Build

Install Git, Python 3, CMake 3.20 or newer and a C++20 compiler (MSVC x64 on Windows).
Initialize the Core submodule before the first build. CMake packages the plugin's `legacy`
development SDK and, on Windows and Linux, the relay's `core-source` kit. Both come from the same
Core commit. Configure does not download releases.

The current Core checkout reports SDK `2.5.0` (`2.5.0-dev.1`), with
`sdk-v2.5.0-rc.1` as a candidate target, not a published tag. The game pack is
`0.8.1`, verified separately by Core on game build `4.10.200.58746`; that is not
gameplay evidence for sc-mp. This plugin uses API 1.x (currently 1.1).
Core's separate ABI 2 / Platform 3.0 work does not qualify this plugin for ABI 2.
The published stable baselines remain
[Core SDK 2.4.0](https://github.com/scuba-sc/sco-core/releases/tag/sdk-v2.4.0) and
[sc-offline 0.7.7](https://github.com/scuba-sc/sc-offline/releases/tag/v0.7.7).
The published pre-releases are Core `sdk-v2.4.1-rc.1` and sc-offline
`v0.8.0-rc.1`/`v0.8.0-rc.2`; they are not inputs to this development build.

```
git submodule update --init
cmake -S . -B build
cmake --build build --config Release
ctest --test-dir build -C Release --output-on-failure
```

Linux uses Unix Makefiles so the relay can audit the actual link line. Set
`-DSC_MP_BUILD_RELAY=OFF` for a plugin-only build (the default on other platforms).
CTest checks the loaded plugin against synthetic SDK services, including rules loopback,
and checks the standalone relay and module manifest. Windows also runs `sco-plugin-check`
and the authenticated loopback and Windows staging tests.

For cross-repository development, pass `-DSCO_CORE_DIR=<clean-core-checkout>` or set the
`SCO_CORE_DIR` environment variable. A nonempty CMake setting takes precedence.
Reconfigure after changing the override. SDK and development versions are read
from the selected Core source and are informational; compatibility still depends
on the plugin API, required service contracts, and the session protocol.

To advance the pin, run `python tools/update_core.py` (Core `origin/main`), or supply
`--rev <commit-or-branch>`. It prints the old and new coordinates and regenerates both kits;
commit the changed submodule pointer after review. CI tests that pin on Linux and Windows.
The separate `core-main` workflow builds against the head of Core main on schedule or on demand.
See [build ADR 0003](docs/adr/0003-core-from-source.md).

## Relay support

The plugin works with a relay server that is never a player (sc-offline PR #133, from an outside contributor;
see [PROVENANCE.md](PROVENANCE.md)): it reads the server's `multiplayer.relay` roster, follows nearby-only
forwarding, and moves ghosts from a buffer of recent poses. The relay server is in [server/](server/README.md):
a Windows/Linux program built from the Core development `core-source` kit, with its socket
behind the kit's `ScopedTransport`, so the LAN rule
applies. Relay and players must use the same multiplayer protocol generation, currently 2; upgrade them together
before starting a session. The generation is separate from binary and SDK versions; see the
[protocol instructions](plugins/multiplayer/README.md). What a relay must meet: [CONTRIBUTING.md](CONTRIBUTING.md).
See the [multiplayer roadmap](docs/relay-roadmap.md) for private qualification,
proposed community internet play, and separate rules-host milestones. Not run in game.

Offline mode does not depend on a declared or reachable remote peer. The launcher
still requires a proven firewall sandbox; the game reaches the relay at its
LAN/private VPN address, not by opening the game to public peers. The relay
operator's `allowed_addresses` controls the relay's own source filter only.

Current single-player, listen-host, relay-only, and future authoritative-server boundaries are
summarized in [docs/session-modes.md](docs/session-modes.md).

## Text chat

Players in a session can send each other short lines of text from the plugin's panel, in a session a player hosts and
through a relay server alike. It is plain text and **not encrypted** (use a VPN, as for the rest of the traffic), and
a player on a plugin build without it never sees it. It adds one channel, `multiplayer.chat`, and leaves protocol
generation 2 unchanged, so the relay is the same program. **Not run in game**: only synthetic tests have run, and
how it looks in game is left to testers. Rules and limits: [plugins/multiplayer/README.md](plugins/multiplayer/README.md#text-chat).

## Local rules host (development)

The rules adapter connects to a separate same-PC rules host using rules protocol v1
from the Multiplayer panel. It does not change co-presence or turn ordinary player
chat into mode input. See the [local controls and test gates](plugins/multiplayer/sc_bridge/README.md).
No rules placement, movement or cleanup has been verified in game.

## Licence

The rules wire header [`sc_protocol.h`](plugins/multiplayer/sc_bridge/sc_protocol.h) is
[MIT](LICENSES/MIT.txt); the rest of sc-mp stays GPL-3.0-only ([LICENSE](LICENSE)).
See [PROVENANCE.md](PROVENANCE.md) and [CONTRIBUTING.md](CONTRIBUTING.md).
