# SPDX-License-Identifier: GPL-3.0-only
"""Negative regressions for the STAR qualification checker."""

import json
import os
from pathlib import Path
import re
import socket
import subprocess
import sys
from tempfile import TemporaryDirectory
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import check_star_regressions as checker


class CheckerTests(unittest.TestCase):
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