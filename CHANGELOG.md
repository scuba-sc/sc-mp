# Changelog

## Unreleased

- Clarify that a skipped public peer does not prevent an isolated offline launch. Reach remote players over a private VPN; relay-side `allowed_addresses` does not open the game firewall. The relay still defaults to private sources and permits explicit IPv4 source ranges of `/8` or narrower, including a known home address as `/32`.
- Correct the development host's native startup status. Conditional startup support does not establish in-game multiplayer acceptance. Not run in game.
