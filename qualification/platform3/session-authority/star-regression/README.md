# STAR regression oracles (P3-MP-003)

These Windows loopback regressions are for **separate authoritative-host qualification**. They replay the reviewed STAR protocol-v1 behavior with synthetic SDK services. They are **not proof that ABI 2 works** or that the launcher, relay, or native game services work. **Not run in game.** ASOP pad claim/delivery is a regression case, not a decision: its selection as the first named authoritative outcome, scope, and recovery promise await the owner's choice in `GATE-MP-OUTCOME`.

## Run the reviewed replay

Use Python 3.11+, Git, and CTest. Build the C# and Rust hosts from the separate source checkouts in `vectors.json`. Keep the C# apphost beside its Release runtime files. The checker requires the host source pins because it runs the C# checkout's existing `tests/check_bridge_hosts.py` against both real hosts and the C++ selftest. The Lua modes and synthetic placement frames stay in that source of truth; no game exports are needed.

The reviewed sc-mp baseline `74ce84ef` is an ancestor of `d27cee95` on `agent/sc-2.5-core-from-source`. Initialize the pinned `external/sco-core` submodule, then configure a fresh sc-mp build directory with `-DSC_MP_BUILD_RELAY=OFF -DSC_MP_BUILD_TESTS=ON -DSCO_BRIDGE_SELFTEST=ON`. Build the Release targets `sc-offline-multiplayer`, `sc-bridge-selftest`, `ipc-live-probe`, and `multiplayer-module-test` in that directory. Keep all build outputs, input manifests and receipts outside the source trees. The checker does not build, fetch, or download anything.

Write a JSON manifest. Paths are relative to the manifest or absolute; these are example paths, not defaults:

```json
{
  "cs_host": "build/cs/sc-server.exe",
  "rust_host": "build/rust/release/sc-server-rs.exe",
  "bridge": "build/mp/plugins/multiplayer/Release/sc-bridge-selftest.exe",
  "module": "build/mp/plugins/multiplayer/multiplayer.dll",
  "ipc_live_probe": "build/mp/plugins/multiplayer/Release/ipc-live-probe.exe",
  "module_workflow": "build/mp/plugins/multiplayer/Release/multiplayer-module-test.exe",
  "ctest": "tools/cmake/bin/ctest.exe",
  "cs_source": "source/sc-server",
  "rust_source": "source/sc-server-rs",
  "module_build": "build/mp"
}
```

```powershell
python -B qualification/platform3/session-authority/check_star_regressions.py --inputs "$env:STAR_INPUTS" --receipt "$env:STAR_RECEIPT"
```

Omit `--receipt` to write JSON to stdout. A missing input, wrong source revision, absent case, or failed lane exits nonzero. The input hashes identify the exact files exercised; they do not certify who built the binaries or when. Use freshly built outputs for qualification and retain the build commands separately from the receipt. Keep each host's scratch config and writable state separate from other lanes and earlier runs.

## Read the receipt

- **Cross-host:** both host executables must produce the named bridge, ASOP, and pose-smoke cases in `vectors.json`; the upstream harness waits for each owned UDP bind before it sends any traffic. The vectors are authored expectations, not recordings.
- **Live IPC:** each owned freeroam process has to report an actual loopback UDP bind before the loaded module probes it. Success needs the probe's handshake confirmation and exit 0. The no-ACK socket must receive a v1 HELLO, send nothing, and produce the probe's admission timeout (probe exit 1, oracle exit 0).
- **Loaded workflow:** CTest must discover exactly `multiplayer-module-workflow` and select the supplied executable and module. The receipt names the scenarios covered by the pinned workflow and preserves its checked assertion summary; the workflow does not emit individual success lines for each assertion.

Keep this receipt separate from historical STAR receipts and later candidate ABI 2 evidence. P3-MP-010 through P3-MP-012 can reuse the named expectations and input identities, not the headless pass as an ABI 2 gate.

## Provenance

| File | Source | License |
| --- | --- | --- |
| `../check_star_regressions.py` | sc-mp P3-MP-003 checker adapted from the owner's STAR headless loopback runner; invokes the pinned host harness without copying it | GPL-3.0-only |
| `vectors.json` | Authored expectations from the reviewed sc-mp bridge and loaded-module checks and the pinned C# host harness | GPL-3.0-only |
| `README.md` | Original P3-MP-003 operator and evidence-scope notes | GPL-3.0-only |
