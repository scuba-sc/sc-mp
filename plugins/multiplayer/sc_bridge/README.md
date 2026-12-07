# Local rules IPC (development)

`sc-mp` still uses `sco.net` and the private-session broker for co-presence. This directory
adds a separate, same-PC connection to an operator-supplied rules host. The host may be the
C# reference or a compatible Rust executable. This is not a LAN transport, a security
boundary against other same-PC programs, or the official game protocol. **Not run in game.**

## Start and use the connection

1. Start the selected rules host bound to `127.0.0.1`, with your desired port and no v1 password
   for this local command path. Do not open a separate UDP port to the LAN.
2. In an admitted offline private session, open **Multiplayer → Rules**. Enter the
   local port and connect. **Ctrl+Alt+M** is the shortcut for `7777`. A socket opening
   is not admission; wait for the ready state and `rules IPC handshake complete`.
3. Enter a mode command such as `/claim` in the Rules field and send it. A local send
   result is not a host acknowledgment. Host replies are labelled separately and
   ordinary multiplayer chat never executes a rules command.
4. Disconnect Rules to stop only the local link and clean up its props. To change its
   port after the first connection, start a new private session. Leaving that session
   also stops rules and cleans up its props.

## Wire and game-side placement

Rules protocol v1 uses `[u8 kind][u16 len LE][payload]`, with frame kinds 1–11.
Player records contain an i32 PID and three f64 values (28 bytes).
`StateBag` is `scope:id:key=value` (1 global, 2 player, 3 entity) and `ClientEvent` is
`name` followed by a newline and the mode payload. The generic consumer decodes them;
it does not give a remote event permission to invoke an SDK command.

`EntitySpawn` and `EntityMove` carry rules IDs and positions in root/world metres.
The adapter converts those positions into an observed zone and places, moves, and
removes entities through `game.entities` under its own handle. Submission is not
proof that an entity became visible.

While ready, the adapter sends an empty `WAKE` even if the game cannot supply a pose.
If the host stops responding, the adapter discards the old entity mapping and obtains
fresh admission on the selected loopback port. This does not recover individual lost
datagrams or supply authenticated LAN rules or a resumable snapshot.

## Test separately

Compile `bridge_selftest.cpp` and `client.cpp` with a C++20 compiler (link `ws2_32` on Windows).
`bridge_selftest <host> <port>` is a HELLO/chat and codec probe. Its `--rules-fixture`
option requires a host configured for the independent wire fixture and checks callbacks
for two actual clients, including late join and entity movement/removal. The
loaded-module workflow uses the Core development SDK and synthetic services;
the [separate headless regressions](../../../qualification/platform3/session-authority/star-regression/README.md)
exercise explicitly supplied rules hosts over loopback. None proves an admitted,
visible in-game run.

[Session ownership and limits](../../../docs/session-modes.md)

