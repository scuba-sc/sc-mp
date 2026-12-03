# sc_bridge — the plugin's client for `sc-server`

The plugin's rule is **"never sockets"**, so the bridge is a small, self-contained client the plugin
pumps from its own frame hook. It speaks `sc-server` protocol v1 and nothing else; the relay keeps
carrying poses, the bridge carries rules (chat, commands, server events).

| File | What |
| --- | --- |
| `sc_protocol.h` | frames, kinds 1–8, 28-byte `PLAYER_STATES` records (same bytes as `scubamount/sc-server/bridge/sc_protocol.h`) |
| `config.h` | `bridge.enabled/host/port/password/pose_hz` parser (`key=value`, `;`/`#` comments) |
| `client.h/.cpp` | `sc::bridge::Client`: one non-blocking UDP socket, `Hello/Chat/SendEvent/SendPose`, `Pump(handlers)` |
| `bridge_selftest.cpp` | config parsing + live HELLO/`/count` round trip |

## Verified 2026-12-03

```
clang++ -std=c++20 -Wall -Wextra -Werror -c client.cpp      → clean (llvm-mingw, UCRT x64)
bridge_selftest.exe 127.0.0.1 7777                          → BRIDGE SELFTEST PASS (6 checks)
```

## Wiring into `multiplayer.cpp`

1. Add `#include "sc_bridge/client.h"`, a `sc::bridge::Client` member, and read settings from the
   plugin's storage under the keys above.
2. On Host/Join activation: `client.Start(&why)` then `client.Hello(playerName)`.
3. In the plugin's frame hook: `client.Pump(handlers)`; in `on_chat` show the text in the panel;
   in `on_bag` update panel state; in `on_event` dispatch the mode event.
4. When the player sends a chat line in the panel: `client.Chat(text)` (a leading `/` is a command).
5. Optional: `client.SendPose(x,y,z)` at `pose_hz` if the server needs server-side positions
   (ASOP proximity checks); leave it off while the relay carries poses.

No sockets are opened in the plugin beyond this client's one; no threads are added.

## Entity frames (protocol kinds 9 and 10)

`EntitySpawn` carries `[u64 id][f64 x][f64 y][f64 z][class]`; `EntityRemove` carries `[u64 id]`.
`Client::Handlers` exposes `on_entity_spawn` / `on_entity_remove`. The server id is **not** a game id:
the plugin calls `spawn_as` (spawn.entities 1.2) and remembers the mapping, so the props a mode
creates actually appear in game.

`Decode()`'s kind ceiling is `Kind::EntityRemove`, not a literal — a hard-coded 8 silently dropped
both frames until `bridge_selftest` caught it.

`StateBag` payloads are `scope:id:key=value` (1 global, 2 player, 3 entity), so a client keeps
three bags the way KCD:MP does; `on_bag_scoped` receives all of it.

`EntityMove` (kind 11) carries `[u64 id][f64 x][f64 y][f64 z]`; `on_entity_move` receives it and the
plugin applies `set_entity_transform`, retrying while the entity has not streamed in yet. Without
this, a mode's NPCs appear at their spawn point and never move.
