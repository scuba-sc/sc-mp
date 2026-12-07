# Changelog

## Unreleased

- Build the plugin and relay from the `external/sco-core` source pin on the SDK 2.5.0 development line. SDK versions identify the build; the plugin API and session wire contracts still determine compatibility. This is not a published 2.5.0 release.
- Remote peers, including skipped public entries or unreachable peers, do not prevent offline mode when the firewall sandbox is proven. Reach peers or the relay at a LAN/private VPN address. The relay keeps its own `allowed_addresses` filter, which does not open the game firewall.
- Correct the development host's native startup status. Conditional startup support does not establish in-game multiplayer acceptance. Not run in game.
- The same-PC rules adapter uses rules protocol v1, separate from co-presence. Loaded-module and headless loopback tests do not verify native game authority, gameplay, or durable recovery.
