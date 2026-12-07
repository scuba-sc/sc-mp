# sco-relay: the relay server

A small server for the `multiplayer` plugin. It hosts one sco.net session that players join and passes their
messages on to each other. It is **not a player**: it gets no ghost, holds no game code and no world, and the
plugin's roster message (`multiplayer.relay`) says so. Players use the relay's LAN or private VPN address from the game.

**Not run in game.** What is tested is the server itself: unit tests, the real program, real UDP on loopback, and
the boundary checks below. No test ran it together with the game. A green CI run is a build and a synthetic test.

The relay lives next to the plugin so that the program and the wire it speaks sit in one repository. The two share one
header, [`plugins/multiplayer/relay_wire.h`](../plugins/multiplayer/relay_wire.h) (standard headers only): the server
includes it, the plugin includes it, and neither has a copy. A new layout gets a new wire version, in a change of its
own; an old version is never reinterpreted.

## Synchronized upgrades

Upgrade the relay and all players together to builds implementing the same multiplayer protocol
generation (which one it is, and what it covers, is in the plugin's
[protocol instructions](../plugins/multiplayer/README.md#co-presence-not-shared-simulation)). The generation is an application compatibility contract, not a binary
version; different builds implementing the same contract are compatible. The relay announces its
generation and role on `multiplayer.protocol` alongside its roster and forwards player announcements
on that reliable channel, including in nearby-only mode. A current plugin excludes peers without
matching evidence and shows their pending or incompatible status. The existing sco.net handshake
cannot refuse a peer based on this application generation or remove an individual peer; an older
client can still establish a transport session and report it connected. The protocol instructions
describe the local gate and its limits.

## Guardrails, and where the server meets them

These are the six rules of [CONTRIBUTING.md](../CONTRIBUTING.md), "Guardrails any relay must meet".

1. **Offline only.** The server opens one UDP port and answers the players that talk to it. It makes no other
   connection: none to Star Citizen's servers or online services, none to a telemetry or update service, no
   accounts (the passphrase is a shared secret, not an account). It does nothing to the game, so there is nothing
   to bypass.
2. **The LAN rule, through `ScopedTransport`.** The socket (`udp::Socket`) is wrapped in the kit's `ScopedTransport`
   before `Core` sees it (`server/net_boundary.cpp`). The default `Scope` is the LAN rule: loopback and the private
   ranges. The operator can add ranges with `allowed_addresses` (each `/8` or narrower), and nothing switches the
   rule off. A datagram from outside it is dropped and counted, and nothing is sent to an address outside it. The
   socket binds every IPv4 interface by default, or just `127.0.0.1` in `--loopback` mode. A host built without
   `ScopedTransport` on a wildcard listener would accept and send datagrams on any reachable address.
3. **No unauthenticated remote commands between peers.** Traffic is authenticated with the passphrase but not
   encrypted. Players who need privacy connect through a VPN. The server reads no command from a player.
4. **Public SDK surface only.** The server builds from the development `core-source` kit
   packaged from the selected Core checkout. It uses `Core`, `udp::Socket`, `ScopedTransport`,
   and the kit's network wire constants in one file (see [The sco-core boundary](#the-sco-core-boundary)).
   Nothing of the kit is copied into this repository.
5. **The relay is never a player.** It is peer 1 of its session, registers no player channel, and sends
   `multiplayer.relay`, whose roster lists the players only.
6. **Evidence.** The tests are synthetic. "Not run in game" stays true until a recorded in-game run says otherwise.

## Build

Windows and Linux. The relay uses the Core development source kit's platform-specific UDP
transport. Windows uses console control or an existing named stop event; POSIX
uses its existing signal handlers. Other platforms leave the relay disabled.

```
cmake -S . -B build
cmake --build build --config Release
ctest --test-dir build -C Release --output-on-failure
```

The relay builds by default on Windows and Linux; use `-DSC_MP_BUILD_RELAY=OFF` to omit it.
Configure packages `core-source` from the same checked-out Core commit as the plugin SDK
and builds only its network library and the platform UDP and scope sources. The game pack
and Core's own tests remain off. No release assets are downloaded. Use the pinned submodule
or the shared `SCO_CORE_DIR` override described in [Build](../README.md#build). The SDK 2.5.0
development version identifies the source build; it does not replace the session wire contract.

The program is `build/server/sco-relay` on a single-config POSIX build, or
`build/server/Release/sco-relay.exe` with the Visual Studio generator.

On Windows, build just the relay with
`cmake --build build --config Release --target sco-relay`. For a per-user
staging directory, update behavior, and foreground start/stop steps, see the
[Windows staging kit](deploy/windows/README.md). It copies an already-built
executable and preserves an existing config; it does not install a service or
alter system policy.

The CI workflow for this source runs the relay lifecycle suite on Windows and Linux, including real
relay-process and loopback transport checks. These synthetic process/transport results do not
establish two-PC LAN behavior, Windows firewall configuration, durable recovery or game acceptance.
POSIX-only shell boundary checks remain separate.

## Run

On POSIX, copy the example config, set a private passphrase (12 to 128 bytes) and `max_players`, then run:

```
cp server/sco-relay.example.conf my.conf
build/server/sco-relay my.conf
```

With the [draft same-host gateway](../docs/internet-route-b.md), use
`sco-relay --loopback my.conf` to keep this listener off the LAN and internet.
The switch leaves the wire, roster and `ScopedTransport` intact. It requires
the stock `peer_timeout_ms` of 30000 before binding, to match the gateway's
seat reservation. The ordinary LAN/VPN mode still accepts a configured timeout.

To validate an operator-supplied config without starting the relay, run:

```
build/server/sco-relay --check-config my.conf
```

This read-only preflight checks the same config rules used at startup and prints a short summary with the passphrase
redacted. It opens or binds no socket, creates no Windows stop event, writes no files, and starts no server. It does
not test reachability, firewall behavior, relay/player interoperability, or gameplay. Exit status 0 means the config
passed validation; status 1 means it could not be read or failed validation; status 2 means the command was used
incorrectly. Failure messages do not echo the path or config values; inspect the file locally to find the issue.

On Windows, follow the [per-user staging and foreground run instructions](deploy/windows/README.md).

The example file lists every setting with one comment line each. It refuses to start while the passphrase is still
the placeholder. The server takes one seat of the session, so 15 players is the most (sco-core's limit of 16 peers
counts the server). It stops on SIGTERM or Ctrl+C: it tells the players, logs a last stats line and exits 0. Exit
status 1 means it could not start (the message says why), 2 means it was started the wrong way.

If your players join through a VPN, add its range to `allowed_addresses`. If the machine has a firewall, allow the
UDP port for your LAN or VPN network only. What players' sc-offline accepts is said under
[Install on a Linux server](#install-on-a-linux-server). How the plugin joins and what it shows: the "Joining a relay
server" section of [plugins/multiplayer/README.md](../plugins/multiplayer/README.md).

## Install on a Linux server

```
sudo sh server/deploy/install.sh
```

Run from your own copy of this repository on a plain Linux machine, it copies the tree into a new root-owned folder and
checks the copy as a safeguard against common mistakes (it refuses symbolic links, files owned by anyone but root and the
user who ran `sudo`, and files writable by everyone or by a group that is not root's or the owner's private group; it
does not defend against someone who already controls your copy, so run it only from a copy you trust). Then it installs the
missing build tools (on Debian and Ubuntu; elsewhere it names them), builds only the copy's relay with the default Unix
Makefiles generator and the recorded Core commit available in the initialized local submodule.
It downloads no SDK release assets and installs the result as `/usr/local/bin/sco-relay`
with an account of its own. It makes `/etc/sco-relay/sco-relay.conf` (mode 0640, owner root,
group `sco-relay`) with a fresh random passphrase that it never prints and keeps when you run it again. With systemd it
starts the relay as a service that comes back after a reboot and returns. Without systemd the same command stays in the
foreground as the relay (Ctrl+C or SIGTERM stops it, exit 0), after printing the command for starting it again later.
[deploy/README.md](deploy/README.md) lists exactly what is checked, every step, every file it changes, and how to remove it.

- **Passphrase.** The `passphrase =` line of `/etc/sco-relay/sco-relay.conf`. Give it to your players.
- **Port.** UDP 64091 (the `port` setting). Open it in your firewall for your LAN or VPN network only; the installer
  changes no firewall.
- **Who can join.** The relay accepts loopback and private source addresses by default.
  Its `allowed_addresses` adds source IPv4 ranges of `/8` or narrower; a known home
  public IPv4 can be listed as `/32`. This only changes the relay's filter. To keep
  the game off the public internet, reach the relay through your LAN or private VPN
  address. A missing, skipped, or unreachable peer does not stop offline mode
  when the firewall sandbox is proven. See [client policy and evidence](../plugins/multiplayer/README.md#explicit-lan-host-policy).

No container image is shipped. The contributor's [earlier container trial](deploy/README.md#evidence)
records install, start, authenticated join, and restart behavior before the current source-build
changes. This is historical installer evidence. **Not run on a real VM. Not run in game.**

## Tests

The relay tests are registered with CTest alongside the rest of sc-mp:

| Test | What it proves |
| --- | --- |
| `test_server` | the unit tests: the config reader, the address rule, the wire bytes (golden vectors for `multiplayer.relay`, `multiplayer.near_up` and `multiplayer.near.<slot>`), the roster, nearby-only forwarding, the session over the kit's in-memory test network, the run loop, and a real session over loopback UDP |
| `sco_relay_program` | the real POSIX CLI: config preflight redaction and behavior with an occupied port, normal startup, bad config, and clean signal shutdown |
| `sco_relay_windows_process` | on Windows, config preflight with its UDP port already bound, then a real relay child, authenticated loopback clients, routing, and clean shutdown |
| `sco_relay_windows_loopback` | on Windows, a loopback-only test relay checks preflight, authentication, bidirectional routing, event-driven shutdown, endpoint disappearance and port rebind; it does not establish parent-death or LAN behavior |
| `net_boundary_checks` | that the checks below fire when they should, on altered copies of the kit's files |
| `relay_no_game_code` | that the server and shared `plugins/multiplayer/relay_wire.h` hold no game code, and that the server touches the kit's network library in one file |
| `relay_no_game_code_checks` | that the source gate permits the guarded Windows SDK headers only at their use sites and rejects other Windows headers or parent paths |
| `relay_no_implicit_link_directives` | that only `#pragma once` is allowed in production sources; direct and macro-expanded `#pragma`, `%:pragma`, `__pragma`, `_Pragma` and token-pasted pragma inputs are rejected on Windows and Linux |
| `relay_compiler_environment_checks` | that implicit compiler paths/options and changed CMake compiler/linker flags are rejected while standard MSVC `INCLUDE` and `LIB` paths stay within the selected compiler, Windows SDK, Visual Studio auxiliary and unit-test library, and installed .NET Framework SDK roots |
| `relay_msvc_pragma_link` | on MSVC, that `_Pragma("comment(lib, ...)")` creates a library search record, and what the compiler reports for a macro-expanded `#pragma` name |
| `relay_install_guard_checks` | mocked account-identity and config-path guard cases using temporary files; the installer is not executed and system accounts are not changed |
| `relay_windows_user_stage` | uses synthetic files to check explicit replacement, config preservation, junction refusal, and rollback when an executable is locked; it does not start the relay |

`test_server` and `relay_no_implicit_link_directives` run on Windows and Linux. The POSIX shell and binary/link-boundary
checks are Linux-only. Both Windows process tests run on Windows; `relay_windows_user_stage` runs there when PowerShell
is available. The loopback-only fixture uses the production relay executable only for `--check-config` preflight.

### Hosted private-path baseline

The `route B private-path baseline` workflow builds the stock `sco-relay` and
the opt-in `route-b-lab-player` target from the same pinned Core source. It
measures 3 and 15 synthetic peers in separate Linux namespaces, one veth pair
and a separate egress netem queue in each direction per peer. There is no
default route. Direct private UDP runs first; where the runner's kernel allows
it, the same profile also runs through ephemeral WireGuard peers.

The fixture uses the generation-2 role announcement and an assigned roster
seat for Join readiness. It sends real v2 poses at 10 Hz, chat paced at three
lines per five seconds, and protocol and spawn announcements every three
seconds and on membership changes. Frame names, geometry and chat content are
synthetic; this does not claim a distribution of live player activity. Faults
use native Core disconnect detection followed by a new explicit lab Join. The
outage drops both directions of just one peer; restart stops and restarts the
stock relay process. The slow receiver has one shaped egress; the other peers
are compared with the same cohort in a separate equal-duration clean run.

Each receipt records exact source and binary identities, impairments, times,
exit codes and per-channel delivery. Offered copies include send refusals and
peers disconnected during faults; queued-but-unobserved copies remain
unconfirmed after the fixed drain window. Latency is from send call to
compatible receiving callback on one kernel's monotonic clock. Percentiles use
nearest rank. Jitter is estimated per source/destination/channel in arrival
order (RFC 3550), and absolute consecutive latency differences are also
reported. Sampled qdisc and UDP socket backlog maxima are lower bounds.
`observations.jsonl` retains per-hop drop counters and relay RSS samples;
latency time slices show whether the unaffected tail grows during the slow
run. These are indirect signs: the stock relay does not expose internal Core
queue high-water or per-link drop counts. Per-link telemetry would need a
separate proposal. These are single-runner lab measurements, not Internet
qualification or performance budgets. Not run in game.

`test_server` includes `tests/net_mem.h` from the extracted kit (a seeded lossy in-memory network); the server
itself does not.

## The sco-core boundary

The server is built on the kit's network library, and on its class `Core`, which sco-core's author never promised to
keep stable. So the server touches the library in one place only.

- `server/net_boundary.cpp` is the only file of `server/` that includes the library's headers or names its types.
  Its header, `server/net_boundary.h`, gives the rest of the server small types of its own and includes nothing from
  sco-core. The relay's own messages come from `plugins/multiplayer/relay_wire.h`, which includes nothing either.
- `server/tools/check-no-game-code.sh` (the test `relay_no_game_code`) reads the production set only,
  `server/*.cpp`, `server/*.h`, the shared `plugins/multiplayer/relay_wire.h`, and the SDK packaging and verification CMake modules. It fails when any file but the boundary file
  includes one of the library's headers (the `sco/net/` ones or `sc_net.h`) or writes `sco::net::`, even in a
  comment; when an `#include` is not a same-directory server header, the shared wire header at its fixed relative
  path, or a standard or POSIX header (plus `windows.h` in `main.cpp` under `_WIN32` and `sal.h` in `log.h` under
  `_MSC_VER`; other Windows headers and uses outside those files need explicit allowances); an SDK header that is
  shadowed before the pinned kit path; any explicit product include path other than the kit's exact `include/` folder;
  or an actual compile command that adds another include path, a forced include, a PCH, a compiler plugin or a response
  file. A repository-root include directory is absent from the product targets, so nested files such as
  `bits/stl_vector.h` cannot shadow transitive system headers. A name with `..` is refused except the shared wire
  header's one fixed relative include.
  The server's compiled source list must match the reviewed
  `server/*.cpp` set, not just archive member names. The gate also checks that the kit was configured with
  `SCO_GAME_SC=OFF`, the program links only the server library, the kit's network library and the two socket files,
  and the network archives contain only their expected objects. It finds an `#include` wherever it hides: behind a
  comment between the `#` and `include`, after a
  backslash-newline splice, or spelt with the `%:` digraph. The adjacent source check also refuses direct `#pragma`
  and `%:pragma` linker comments, `__pragma`, `_Pragma`, and macro token pasting that could synthesize one.
  Environment overrides such as `CPATH`, `CFLAGS`, `CXXFLAGS`, `LDFLAGS` and `LIBRARY_PATH`, custom CMake toolchain or
  rules hooks, and compiler launchers are refused. Generic and per-configuration CMake compiler/linker flags must
  match the selected CMake platform defaults at configure time and stay unchanged through the build. The standard
  MSVC `INCLUDE` and `LIB` lists are allowed only within the selected compiler and Windows SDK version directories
  or the installed .NET Framework SDK root. CMake validates those paths at configuration. The Visual Studio
  generator uses project include properties; Microsoft's compiler documentation says it ignores `INCLUDE` in that
  build mode, so the build-time check uses the validated snapshot instead of MSBuild's changed child environment
  ([include-search documentation](https://learn.microsoft.com/en-us/cpp/preprocessor/hash-include-directive-c-cpp?view=msvc-170)). LINK searches its working directory before `LIB`. A configure-time MSVC probe checks that plain and empty-component `LIB` forms preserve default-library resolution from that already-searched directory. The safety rule for dropping empty components relies on the documented search order rather than claiming the probe distinguishes a repeated working-directory lookup. The build-time gate discards empty `LIB`
  components only for the probed Visual Studio generator and checks every remaining path against the exact versioned
  compiler and SDK roots selected at configuration, together with the selected Visual Studio installation's
  `VC/Auxiliary/VS/lib` and `VC/Auxiliary/VS/UnitTest/lib` subtrees, even when configure did not export `LIB`; an
  empty list reduces search paths. Other
  generators must keep the environment unchanged through the build. The Windows configure step removes inherited
  `LIB` only during CMake's compiler-identification probes, then restores and validates it before generating product
  targets. LINK's search order is documented [here](https://learn.microsoft.com/en-us/cpp/build/reference/dot-lib-files-as-linker-input?view=msvc-170). On Linux, compile input is checked from CMake's generated `compile_commands.json`,
  which includes the global, target and source-specific compiler options used for the relay and its two kit libraries.
  The Windows Visual Studio generator does not produce that database in this workflow; Windows instead runs the
  environment/default-flag guards, source-level pragma scanner, and the MSVC `_Pragma` linker-record probe. The link is read twice: from what
  CMake declares for each target, including the libraries a target passes on to whatever links it
  (`INTERFACE_LINK_LIBRARIES`), and from the program's real link line, the `link.txt` that Makefile generators write.
  The check fails when either generated file is missing: Ninja writes no `link.txt`, so the relay is checked with a
  Makefile generator (the default on Linux). It splits the words of the link line on commas, so a library inside a
  `-Wl,...` list counts like any other, and it fails on an `@response` file, which would hide the words from it. It
  also refuses linker scripts, linker plugins and input remapping, library search paths, raw `.obj` files, duplicate or
  substituted archives, unknown forwarded linker options and positional inputs.
- `net_boundary_checks` checks declarations, constants and behavior the compiler cannot see:
  who gets relayed messages, who checks seats, private ranges and bind behavior. It also
  checks the kit's network files against the selected Git commit and verifies the generated
  compatibility metadata. The `static_assert`s in `server/net_boundary.cpp` check the C++
  boundary at build time.
- `server/tests/test_net_boundary_checks.sh` (the test `net_boundary_checks`) proves that those checks fire, on altered
  copies of the kit's files, and that a changed session limit or `Core::Host` does not compile.
- The session limit is one definition, `SCO_RELAY_EXPECTED_SESSION_LIMIT`, which is 16: it counts the server, so the
  shipped server takes 15 players.

When `check-net-boundary.sh` or the build fails after a kit change, do this in order:

1. Read the message. It names what moved: a declaration, a constant, a line of behaviour or a file.
2. Read the change in Core between the old and new gitlinks for the file it names.
3. Change `server/net_boundary.cpp` if the server needs it.
4. Update the affected behavioral checks in the same change, and run CTest.

## What is not here

These stay in the contributor's standalone relay and can come in later, separate pull requests: the fake-player rig
and its tests, the 50-player test build, the measurement tools, and the long architecture and report documents.
The install kit for Linux (an install script and a systemd unit) is in [deploy/](deploy/README.md); there is no
container image, no release binary (the kit builds from source on the machine that runs the relay) and no Windows
installer. Windows relay builds and tests are already supported.

## Files

- `main.cpp`: the program. Reads the config file, opens the UDP socket, loops until its platform shutdown event
  (console control on Windows, SIGINT or SIGTERM on POSIX), stops the session and exits 0.
- `config.h`, `config.cpp`: the settings and the reader of the config file. A bad file stops the server and the message
  names the line.
- `address_rule.h`, `address_rule.cpp`: which addresses may talk to the server: the private ranges plus `allowed_addresses`.
- `net_boundary.h`, `net_boundary.cpp`: the boundary with the kit's network library.
- `traffic.h`, `traffic.cpp`: counting traffic.
- `session.h`, `session.cpp`: hosts the sco.net session, sends `relay.info` and the roster and repeats them, hands
  nearby poses on. The library does the relaying.
- `roster.h`, `roster.cpp`: who is in the session, and in which slot (a slot is reused; its generation goes up each
  time someone new takes it).
- `nearby.h`, `nearby.cpp`: nearby-only forwarding, off by default.
- `relay_info.h`, `relay_info.cpp`: the bytes of `relay.info`, the first message of the server's own.
- `run_loop.h`, `run_loop.cpp`: one pass of the loop and the stats line.
- `log.h`, `log.cpp`: the operator log.
- `sco-relay.example.conf`: every setting, one comment line each.
- `deploy/`: the Linux installer (`install.sh`, the systemd unit, and its README) and the Windows per-user staging kit (`windows/`).
- `tests/`, `tools/`: the tests and the two checks above.
