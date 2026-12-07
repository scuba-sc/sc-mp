# Build ADR 0003: Build SDK kits from the Core gitlink

Status: **Current on the SDK 2.5.0 development line**; not a published release.

**Decision:** sc-mp builds the development SDK and the relay's `core-source` kit from
`external/sco-core`, the one Core source pin. The submodule tracks Core `main`; a
normal build does not fetch or update it. CMake reads `sdk/VERSION` and
`DEVELOPMENT_VERSION`, builds both profiles with Core's `sdk/package.py --development`,
and verifies the generated inventories before using either kit. Those versions
identify the build; the ABI is defined by Core's headers, and the co-presence
wire protocol is its own contract.

Developers may set `SCO_CORE_DIR` to a clean local checkout. `tools/update_core.py`
advances the pinned checkout and regenerates the kits. CI tests the committed gitlink;
a scheduled and manually dispatchable `core-main` job tests the latest Core without
changing that pin.

This supersedes the published SDK as the **development build** authority. The input
and results of the earlier [published-SDK authority experiment](../adr-0002-published-sdk-authority.md)
remain historical evidence. The separate bounded-receipt experiment is unchanged.
Release asset authentication and publishing are separate human release decisions.

The module still uses only public SDK headers, and the relay uses only the network
portion of the game-neutral source kit. The layout, network behavior, compiler and
linker boundary checks still apply. Source-built CI is not in-game acceptance.
