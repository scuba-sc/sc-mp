# SPDX-License-Identifier: GPL-3.0-only
"""Negative regressions for the STAR qualification checker."""

import hashlib
import json
import os
from pathlib import Path
import re
import socket
import subprocess
import sys
from tempfile import TemporaryDirectory
from textwrap import dedent
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import check_star_regressions as checker


class CheckerTests(unittest.TestCase):
    def test_manifest_fixtures_are_hashed_and_used_for_replay(self):
        with TemporaryDirectory() as scratch:
            root = Path(scratch)
            files = {}
            for name in ("cs_host", "rust_host", "bridge", "module", "ipc_live_probe",
                         "module_workflow", "ctest", "sdk_inventory"):
                files[name] = root / name
                files[name].touch()
            for name in ("cs_source", "rust_source", "module_build"):
                files[name] = root / name
                files[name].mkdir()
            fixtures = root / "operator inputs"
            fixtures.mkdir()
            markers = {
                "bridge_lua_fixture": "custom bridge case",
                "asop_lua": "custom arbitration case",
                "pose_smoke_lua": "custom pose case",
            }
            for role, marker in markers.items():
                files[role] = fixtures / f"{role}.lua"
                files[role].write_text(marker, encoding="utf-8")
            runner = files["cross_host_runner"] = fixtures / "operator-harness.py"
            runner.write_text(dedent("""\
                import argparse
                from pathlib import Path
                parser = argparse.ArgumentParser()
                for arg in ("cs-host", "rust-host", "bridge", "bridge-lua-fixture",
                            "asop-lua", "pose-smoke-lua"):
                    parser.add_argument(f"--{arg}", required=True, type=Path)
                args = parser.parse_args()
                for host in (args.cs_host, args.rust_host):
                    print(f"-- {host.name}: C++ consumer --")
                    print(f"{host.name}: bridge {args.bridge_lua_fixture.read_text(encoding='utf-8')}")
                    print(f"{host.name}: arbitration {args.asop_lua.read_text(encoding='utf-8')}")
                    print(f"{host.name}: pose {args.pose_smoke_lua.read_text(encoding='utf-8')}")
                """), encoding="utf-8")
            manifest = root / "inputs.json"
            manifest.write_text(json.dumps({role: str(path.relative_to(root))
                                            for role, path in files.items()}), encoding="utf-8")
            inputs = {}
            paths = checker._read_input_paths(manifest, inputs)
            expected = {role: hashlib.sha256(marker.encode()).hexdigest()
                        for role, marker in markers.items()}
            expected["cross_host_runner"] = hashlib.sha256(runner.read_bytes()).hexdigest()
            self.assertEqual({role: inputs[role]["sha256"] for role in expected}, expected)

            vectors = {"cross_host": {
                "bridge": "{host}: bridge custom bridge case",
                "arbitration": "{host}: arbitration custom arbitration case",
                "pose": "{host}: pose custom pose case",
            }}
            record = {}
            checker.cross_host(paths, vectors, record, root)
            for host in ("cs_host", "rust_host"):
                self.assertEqual(record["hosts"][host]["pose"]["observed"],
                                 f"{host}: pose custom pose case")

            files["pose_smoke_lua"].unlink()
            with self.assertRaisesRegex(checker.Failure, "missing input\\(s\\): pose_smoke_lua:"):
                checker._read_input_paths(manifest, {})

    def test_positive_workflow_summary_does_not_replace_a_missing_case(self):
        spec = json.loads(checker.VECTORS.read_text(encoding="utf-8"))["module_workflow"]
        *present, omitted = spec["cases"]
        lines = [f"7: STAR workflow PASS: {case}" for case in present]
        lines.append("7: multiplayer module: 123 passed, 0 failed (synthetic public services and loopback IPC; no game)")
        record = {}
        with self.assertRaisesRegex(checker.Failure, omitted):
            checker.workflow_cases(lines, spec, record)
        self.assertFalse(record["cases"][omitted])

    def test_build_stamp_rejects_stale_inventory_or_source(self):
        with TemporaryDirectory() as scratch:
            build = Path(scratch)
            module = build / "multiplayer.dll"
            module.write_bytes(b"fresh artifact")
            artifact_hash = checker.sha256(module)
            source = {"head": "built", "dirty": True, "tree_sha256": "built tree"}
            stamp = build / "star-regression-Release-sc-offline-multiplayer.txt"
            lines = [str(module), artifact_hash, "new inventory", "compatibility", "cache", json.dumps(source)]
            stamp.write_text("\n".join(lines) + "\n", encoding="utf-8")
            paths = {"module_build": build, "module": module}
            digests = {"module": artifact_hash, "sdk_inventory": "new inventory",
                       "sdk_compatibility": "compatibility", "cmake_cache": "cache"}
            for artifact, checkout, error in (
                (digests | {"sdk_inventory": "old inventory"}, source, "SDK inventory"),
                (digests, source | {"head": "switched"}, "source HEAD or tree"),
                (digests, source | {"tree_sha256": "other dirty tree"}, "source HEAD or tree"),
            ):
                with self.subTest(error=error, checkout=checkout):
                    with self.assertRaisesRegex(checker.Failure, error):
                        checker.verify_sdk_build(paths, {name: {"sha256": digest} for name, digest in artifact.items()},
                                                 checkout)

    def test_timeout_releases_the_child_hosts_udp_bind(self):
        with TemporaryDirectory() as scratch:
            directory = Path(scratch)
            host = os.environ.get("STAR_TEST_CS_HOST")
            if host:
                config = directory / "server.toml"
                config.write_text('[server]\nbind = "127.0.0.1"\nport = 0\n'
                                  '[gamemode]\nscript = "freeroam"\n[master]\nurl = ""\n', encoding="utf-8")
                command = [host, str(config)]
                readiness = checker.READY
            else:
                app = ("import socket,time; s=socket.socket(socket.AF_INET,socket.SOCK_DGRAM); "
                       "s.bind(('127.0.0.1',0)); print(f'bound {s.getsockname()[1]}',flush=True); time.sleep(20)")
                command = [sys.executable, "-I", "-B", "-c", app]
                readiness = re.compile(r"^bound (\d+)$")
            harness = directory / "harness.py"
            harness.write_text("import subprocess\n"
                               f"host = subprocess.Popen({command!r}, stdin=subprocess.DEVNULL)\n"
                               "print(f'child PID: {host.pid}', flush=True)\nhost.wait()\n", encoding="utf-8")
            record = {}
            with self.assertRaises(subprocess.TimeoutExpired):
                checker.run_harness([harness], record, cwd=directory, timeout=3)
            lines = record["output"].splitlines()
            port = next(int(match[1]) for line in lines if (match := readiness.match(line)))
            with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as endpoint:
                if sys.platform == "win32":
                    endpoint.setsockopt(socket.SOL_SOCKET, socket.SO_EXCLUSIVEADDRUSE, 1)
                endpoint.bind(("127.0.0.1", port))
            pid = next(line for line in lines if line.startswith("child PID: "))
            print(f"timeout released loopback port {port} ({pid})")


if __name__ == "__main__":
    unittest.main()