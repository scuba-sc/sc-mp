# STAR loopback regression checker (P3-MP-003)

This Windows checker defines how to replay STAR rules protocol v1 against two
separately supplied rules hosts with synthetic SDK services. It does not qualify
ABI 2, the launcher, the relay, or native game services. **Not run in game.**
ASOP pad claim/delivery is a regression case, not a decision: the owner has
not yet selected the first authoritative outcome in `GATE-MP-OUTCOME`.

## Verification status

**Integrated cross-host replay is open.** The harness used in the earlier
replay accepts only `--cs-host`, `--rust-host`, and `--bridge`. It cannot run
this lane as-is. The current contract also requires `--bridge-lua-fixture`,
`--asop-lua`, and `--pose-smoke-lua`; a compatible runner must accept those
arguments and use the same files the checker hashes.

The checker tests use synthetic inputs. They verify fixture hashing and
argument passing, refusal on a missing fixture or stale build stamp, rejection
of a missing workflow case, and cleanup after a child-process timeout. Neither
those tests nor hosted CI demonstrate a replay against both rules hosts under
this contract.

## Run with a compatible harness

Use Python 3.11+, Git, and CTest. Build the C# and Rust implementations of the rules host from separate source checkouts. Keep the C# apphost beside its Release runtime files. Supply a trusted Python loopback harness and the three authored Lua fixtures as separate manifest inputs. No fixture is looked up relative to either source checkout, and no game exports are needed.

Initialize `external/sco-core` and configure sc-mp with `-DSC_MP_BUILD_RELAY=OFF -DSC_MP_BUILD_TESTS=ON -DSCO_BRIDGE_SELFTEST=ON`. Build the Release targets `sc-offline-multiplayer`, `sc-bridge-selftest`, `ipc-live-probe`, and `multiplayer-module-test`. Supply the `SHA256SUMS` from the extracted SDK used by that build; keep its `COMPATIBILITY.json` beside it. Keep build outputs, manifests and receipts outside the source trees. The checker does not build, fetch, or download anything.

Use a fresh CMake build tree so all four targets emit their Release post-build stamps. The checker matches each exact artifact path and SHA-256 to its stamp and requires agreement with the SDK inventory, compatibility metadata, CMake cache, and sc-mp checkout. The build and replay must agree on sc-mp's Git HEAD, dirty flag, and fingerprint of its Git-visible working-tree changes, including nonignored untracked files. A newer checkout can qualify after rebuilding; it cannot borrow a previous checkout's artifacts. These local build records establish consistency, not signed provenance.

Write a JSON manifest. Paths are relative to the manifest or absolute; these are example paths, not defaults:

```json
{
  "cs_host": "path/to/csharp/rules-host.exe",
  "rust_host": "path/to/rust/rules-host.exe",
  "bridge": "build/mp/plugins/multiplayer/Release/sc-bridge-selftest.exe",
  "module": "build/mp/plugins/multiplayer/multiplayer.dll",
  "ipc_live_probe": "build/mp/plugins/multiplayer/Release/ipc-live-probe.exe",
  "module_workflow": "build/mp/plugins/multiplayer/Release/multiplayer-module-test.exe",
  "ctest": "tools/cmake/bin/ctest.exe",
  "sdk_inventory": "build/mp/_sdk/core-revision/inventory-digest/sdk-kit/SHA256SUMS",
  "cross_host_runner": "path/to/loopback-harness.py",
  "bridge_lua_fixture": "path/to/bridge-fixture.lua",
  "asop_lua": "path/to/asop-fixture.lua",
  "pose_smoke_lua": "path/to/pose-fixture.lua",
  "cs_source": "path/to/csharp/source",
  "rust_source": "path/to/rust/source",
  "module_build": "build/mp"
}
```

The harness is run from a scratch directory with `--cs-host`, `--rust-host`,
`--bridge`, `--bridge-lua-fixture`, `--asop-lua`, and `--pose-smoke-lua`.
It must use the supplied fixture files for the two host runs and emit the
diagnostics described below. If an existing harness expects fixtures from its
own checkout, supply an adapter that accepts these arguments and uses these
files. The checker hashes the harness and each fixture under its manifest role
before starting any replay.

```powershell
python -B qualification/platform3/session-authority/check_star_regressions.py --inputs "$env:STAR_INPUTS" --receipt "$env:STAR_RECEIPT"
```

Omit `--receipt` to write JSON to stdout. A missing input, absent case, or failed lane exits nonzero. Source commits, the Core gitlink, kit metadata, and file hashes identify the inputs; they are not version gates or proof of who built the binaries. Keep raw receipts and build commands local rather than attaching them to PRs. Each host runs with its own scratch config and writable state.

## Read the receipt

- **Cross-host:** both host executables must produce the named bridge, ASOP, and pose-smoke cases in `vectors.json`. The runner must wait for each owned UDP bind before sending traffic. The checker stops the owned process tree before removing the scratch files, including after a timeout. The vectors are authored expectations, not recordings.
- **Live IPC:** each owned freeroam process has to report an actual loopback UDP bind before the loaded module probes it. Success needs the probe's handshake confirmation and exit 0. The no-ACK socket must receive a v1 HELLO, send nothing, and produce the probe's admission timeout (probe exit 1, oracle exit 0).
- **Loaded workflow:** CTest must discover exactly `multiplayer-module-workflow` and select the supplied executable and module. The test reports each scenario by name after the corresponding assertions pass. A positive aggregate assertion summary cannot replace a missing scenario.

A future passing receipt applies to the exact supplied inputs. P3-MP-010
through P3-MP-012 can reuse the named expectations, but a headless replay
does not qualify ABI 2.

## Provenance

| File | Source | License |
| --- | --- | --- |
| `../check_star_regressions.py` | sc-mp P3-MP-003 checker adapted from the owner's loopback qualification runner; invokes an operator-supplied harness against explicit inputs | GPL-3.0-only |
| `vectors.json` | Authored expectations from the reviewed sc-mp bridge and loaded-module checks and the C# host harness | GPL-3.0-only |
| `README.md` | Original P3-MP-003 operator and evidence-scope notes | GPL-3.0-only |
| `test_checker.py` | Authored negative regressions for the qualification checker | GPL-3.0-only |
| `record_sdk_build.cmake` | Authored post-build stamp for the four sc-mp qualification inputs | GPL-3.0-only |
| `source_identity.py` | Authored shared checkout fingerprint used by the build stamps and checker | GPL-3.0-only |
