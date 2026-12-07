#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Replay the pinned STAR protocol-v1 oracles with local Windows build outputs."""

import argparse
import hashlib
import json
import os
from pathlib import Path
from queue import Empty, Queue
import re
import runpy
import signal
import socket
import subprocess
import sys
from tempfile import TemporaryDirectory
from threading import Thread


HERE = Path(__file__).resolve().parent
MP = HERE.parents[2]
VECTORS = HERE / "star-regression" / "vectors.json"
READY = re.compile(r"^(?:\[\d{2}:\d{2}:\d{2}\] )?listening on UDP 127\.0\.0\.1:(\d+),.*\bmode freeroam\b",
                   re.IGNORECASE)


class Failure(Exception):
    pass


def require(condition, message):
    if not condition:
        raise Failure(message)


def sha256(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def run(argv, record, *, cwd, timeout, env=None):
    argv = [str(arg) for arg in argv]
    record["command"] = argv
    result = subprocess.run(argv, cwd=cwd, env=env, timeout=timeout, stdout=subprocess.PIPE,
                            stderr=subprocess.STDOUT, encoding="utf-8", errors="replace")
    record.update(process_exit=result.returncode, output=result.stdout)
    return result


class WindowsJob:
    def __enter__(self):
        import ctypes
        from ctypes import wintypes

        kernel = ctypes.WinDLL("kernel32", use_last_error=True)
        self.error = ctypes.WinError

        def api(name, result, *args):
            function = getattr(kernel, name)
            function.restype, function.argtypes = result, args
            return function

        handle, flag, word = wintypes.HANDLE, wintypes.BOOL, wintypes.DWORD
        create = api("CreateJobObjectW", handle, wintypes.LPVOID, wintypes.LPCWSTR)
        self.open = api("OpenProcess", handle, word, flag, word)
        self.close = api("CloseHandle", flag, handle)
        self.assign = api("AssignProcessToJobObject", flag, handle, handle)
        self.terminate = api("TerminateJobObject", flag, handle, wintypes.UINT)
        self.job = create(None, None)
        if not self.job:
            raise self.error()
        return self

    def add(self, pid):
        process = self.open(0x0100 | 0x0001, False, pid)  # PROCESS_SET_QUOTA | PROCESS_TERMINATE
        if not process:
            raise self.error()
        try:
            if not self.assign(self.job, process):
                raise self.error()
        finally:
            self.close(process)

    def __exit__(self, *exc):
        try:
            if not self.terminate(self.job, 1):
                raise self.error()
        finally:
            self.close(self.job)


def run_harness(argv, record, *, cwd, timeout, env=None):
    argv = [str(arg) for arg in argv]
    command = [sys.executable, "-I", "-B", *argv]
    record["command"] = command
    log = cwd / "cross-host.log"
    with log.open("wb") as out:
        try:
            if sys.platform == "win32":
                # Do not let the harness spawn a host before the OS owns its tree.
                gate = ("import runpy,sys; sys.stdin.buffer.read(1) == b'1' or sys.exit(1); "
                        "sys.argv.pop(0); runpy.run_path(sys.argv[0],run_name='__main__')")
                with subprocess.Popen([*command[:3], "-c", gate, *argv], cwd=cwd, env=env,
                                      stdin=subprocess.PIPE, stdout=out, stderr=subprocess.STDOUT) as proc:
                    with WindowsJob() as job:
                        job.add(proc.pid)
                        proc.stdin.write(b"1")
                        proc.stdin.close()
                        record["process_exit"] = proc.wait(timeout=timeout)
            else:
                with subprocess.Popen(command, cwd=cwd, env=env, start_new_session=True, stdout=out,
                                      stderr=subprocess.STDOUT) as proc:
                    try:
                        record["process_exit"] = proc.wait(timeout=timeout)
                    finally:
                        try:
                            os.killpg(proc.pid, signal.SIGKILL)
                        except ProcessLookupError:
                            pass
        finally:
            record["output"] = log.read_text(encoding="utf-8", errors="replace")


def git(repo, *args):
    return subprocess.check_output(["git", "-C", str(repo), *args], stderr=subprocess.STDOUT,
                                   encoding="utf-8", timeout=15).strip()


def verify_sdk_build(paths, inputs, source):
    target_roles = {
        "sc-offline-multiplayer": "module",
        "sc-bridge-selftest": "bridge",
        "ipc-live-probe": "ipc_live_probe",
        "multiplayer-module-test": "module_workflow",
    }
    metadata = tuple(inputs[name]["sha256"] for name in ("sdk_inventory", "sdk_compatibility", "cmake_cache"))
    for target, role in target_roles.items():
        stamp = paths["module_build"] / f"star-regression-Release-{target}.txt"
        lines = stamp.read_text(encoding="utf-8").splitlines()
        require(len(lines) == 6 and paths[role].samefile(lines[0]), f"{target}: build stamp names a different artifact")
        require(lines[1] == inputs[role]["sha256"], f"{target}: artifact differs from its post-build stamp")
        require(tuple(lines[2:5]) == metadata, f"{target}: SDK inventory, compatibility, or CMake cache differs from its post-build stamp")
        require(json.loads(lines[5]) == source, f"{target}: sc-mp source HEAD or tree differs from its post-build stamp")
        inputs[f"build_stamp_{role}"] = {"path": str(stamp), "sha256": sha256(stamp)}


def _read_input_paths(manifest, inputs):
    data = json.loads(manifest.read_text(encoding="utf-8"))
    file_roles = ("cs_host", "rust_host", "bridge", "module", "ipc_live_probe", "module_workflow", "ctest",
                  "sdk_inventory", "cross_host_runner", "bridge_lua_fixture", "asop_lua", "pose_smoke_lua")
    dir_roles = ("cs_source", "rust_source", "module_build")
    require(isinstance(data, dict) and set(data) == set(file_roles + dir_roles),
            f"input manifest must name {', '.join(file_roles + dir_roles)}")
    require(all(isinstance(value, str) and value for value in data.values()), "each input must be a path")
    paths = {name: (manifest.parent / value).resolve() for name, value in data.items()}
    missing = []
    for role in file_roles:
        path = paths[role]
        if not path.is_file():
            missing.append(f"{role}: {path}")
        else:
            inputs[role] = {"path": str(path), "sha256": sha256(path)}
    missing.extend(f"{role}: {paths[role]}" for role in dir_roles if not paths[role].is_dir())
    require(not missing, "missing input(s): " + "; ".join(missing))
    require(len(set(paths[role] for role in file_roles)) == len(file_roles),
            "each file input needs a distinct path")
    return paths


def read_inputs(manifest, receipt):
    paths = _read_input_paths(manifest, receipt["inputs"])

    for role, source in (("cs", paths["cs_source"]), ("rust", paths["rust_source"])):
        receipt["sources"][role] = {"path": str(source), "head": git(source, "rev-parse", "HEAD")}
    identity_tool = VECTORS.with_name("source_identity.py")
    mp_source = runpy.run_path(str(identity_tool))["source_identity"](MP)
    receipt["sources"]["mp"] = {"path": str(MP), **mp_source,
                                "core_gitlink": git(MP, "rev-parse", "HEAD:external/sco-core")}

    compatibility = paths["sdk_inventory"].with_name("COMPATIBILITY.json")
    cs_host = paths["cs_host"]
    supporting = {
        "inputs_manifest": manifest,
        "checker": Path(__file__).resolve(),
        "vectors": VECTORS,
        "source_identity_tool": identity_tool,
        "sdk_compatibility": compatibility,
        "cmake_cache": paths["module_build"] / "CMakeCache.txt",
        "cs_managed_host": cs_host.with_suffix(".dll"),
        "cs_dependencies": cs_host.with_suffix(".deps.json"),
        "cs_runtime_config": cs_host.with_suffix(".runtimeconfig.json"),
        "cs_moonsharp": cs_host.with_name("MoonSharp.Interpreter.dll"),
    }
    for role, path in supporting.items():
        receipt["inputs"][role] = {"path": str(path), "sha256": sha256(path)}
    verify_sdk_build(paths, receipt["inputs"], mp_source)
    receipt["sdk"] = json.loads(compatibility.read_text(encoding="utf-8"))
    return paths


def cross_host(paths, vectors, record, scratch):
    run_harness([paths["cross_host_runner"], "--cs-host", paths["cs_host"],
                 "--rust-host", paths["rust_host"], "--bridge", paths["bridge"],
                 "--bridge-lua-fixture", paths["bridge_lua_fixture"],
                 "--asop-lua", paths["asop_lua"], "--pose-smoke-lua", paths["pose_smoke_lua"]],
                record, cwd=scratch, timeout=75,
                env={**os.environ, **dict.fromkeys(("TMPDIR", "TEMP", "TMP"), str(scratch))})
    require(record["process_exit"] == 0, f"cross-host runner exited {record['process_exit']}")
    lines = record["output"].splitlines()
    headers = [i for i, line in enumerate(lines) if line.startswith("-- ") and line.endswith(": C++ consumer --")]
    roles = ("cs_host", "rust_host")
    require(len(headers) == len(roles), "cross-host runner did not exercise both named lanes")
    record["hosts"] = {}
    for role, start, end in zip(roles, headers, [headers[1], len(lines)]):
        name = paths[role].name
        require(lines[start] == f"-- {name}: C++ consumer --", f"unexpected cross-host lane: {lines[start]}")
        observed = set(lines[start + 1:end])
        cases = record["hosts"][role] = {}
        for case, marker in vectors["cross_host"].items():
            expected = marker.format(host=name)
            cases[case] = {"expected": expected, "observed": expected if expected in observed else None}
        require(all(case["observed"] is not None for case in cases.values()),
                f"{role}: missing required cross-host diagnostics")


def live_probe(paths, vectors, record, scratch, role):
    config = scratch / "server.toml"
    config.write_text('[server]\nbind = "127.0.0.1"\nport = 0\nmax_players = 3\n'
                      '[gamemode]\nscript = "freeroam"\n[master]\nurl = ""\n', encoding="utf-8")
    record["config_sha256"] = sha256(config)
    argv = [str(paths[role]), str(config)]
    record["host_command"] = argv
    ready = Queue()
    output = []
    with subprocess.Popen(argv, cwd=scratch, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                          stderr=subprocess.STDOUT, encoding="utf-8", errors="replace") as host:
        record["host_pid"] = host.pid

        def watch():
            for line in host.stdout:
                output.append(line)
                if match := READY.match(line):
                    ready.put((int(match[1]), line.rstrip()))
            ready.put(None)

        reader = Thread(target=watch)
        reader.start()
        try:
            try:
                bind = ready.get(timeout=8)
            except Empty as exc:
                raise Failure("owned host did not report loopback UDP readiness") from exc
            require(bind and 0 < bind[0] <= 65535 and host.poll() is None,
                    "owned host did not bind a live loopback freeroam endpoint")
            port, record["host_bind"] = bind
            probe = run([paths["ipc_live_probe"], paths["module"], port], record, cwd=scratch, timeout=12)
            marker = vectors["ipc"]["admitted"]
            record["confirmation"] = marker if marker in probe.stdout.splitlines() else None
            require(probe.returncode == 0 and record["confirmation"] and host.poll() is None,
                    "live host did not produce rules IPC admission")
        finally:
            if host.poll() is None:
                host.terminate()
            try:
                host.wait(timeout=5)
            except subprocess.TimeoutExpired:
                host.kill()
                host.wait()
            reader.join()
            record["host_output"] = "".join(output)


def no_ack(paths, vectors, record, scratch):
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as endpoint:
        endpoint.bind(("127.0.0.1", 0))
        record["endpoint"] = list(endpoint.getsockname())
        probe = run([paths["ipc_live_probe"], paths["module"], record["endpoint"][1]], record,
                    cwd=scratch, timeout=12)
        endpoint.setblocking(False)
        try:
            frame = endpoint.recv(2048)
        except BlockingIOError as exc:
            raise Failure("silent endpoint received no HELLO frame") from exc
    ipc = vectors["ipc"]
    record["received_hello"] = (len(frame) >= 3 and frame[0] == ipc["hello_kind"]
                                and int.from_bytes(frame[1:3], "little") == len(frame) - 3)
    lines = probe.stdout.splitlines()
    record["confirmation"] = ipc["admitted"] if ipc["admitted"] in lines else None
    require(record["received_hello"] and probe.returncode == ipc["no_ack_exit"]
            and ipc["no_ack"] in lines and record["confirmation"] is None,
            "silent endpoint did not demonstrate the expected admission timeout")


def workflow_cases(lines, spec, record):
    pattern = re.compile(r"[0-9]+: STAR workflow PASS: (.+)")
    observed = [match[1] for line in lines if (match := pattern.fullmatch(line))]
    record["cases"] = {name: observed.count(name) == 1 for name in spec["cases"]}
    missing = [name for name, passed in record["cases"].items() if not passed]
    require(not missing, "missing or duplicate loaded-module workflow cases: " + ", ".join(missing))


def module_workflow(paths, vectors, record, scratch):
    spec = vectors["module_workflow"]
    argv = [paths["ctest"], "--test-dir", paths["module_build"], "-C", "Release",
            "-R", f'^{spec["test"]}$', "--no-tests=error"]
    discovery = record["discovery"] = {}
    result = run([*argv, "--show-only=json-v1"], discovery, cwd=scratch, timeout=12)
    require(result.returncode == 0, "workflow discovery failed")
    tests = json.loads(result.stdout)["tests"]
    require(len(tests) == 1 and tests[0]["name"] == spec["test"], "workflow discovery must select exactly one test")
    command = tests[0].get("command", [])
    expected = (paths["module_workflow"], paths["module"])
    require(len(command) == len(expected) and all(path.samefile(arg) for path, arg in zip(expected, command)),
            "CTest does not load the specified workflow executable and multiplayer module")
    result = run([*argv, "-V"], record, cwd=scratch, timeout=70)
    lines = result.stdout.splitlines()
    summary = next((line for line in lines if re.fullmatch(spec["summary"], line)), None)
    require(result.returncode == 0 and summary, "loaded-module workflow did not report passed assertions")
    record["assertion_summary"] = summary
    workflow_cases(lines, spec, record)


def stage(receipt, name, task, *args, **kwargs):
    record = receipt["steps"][name] = {}
    try:
        result = task(*args, record=record, **kwargs)
    except (Failure, OSError, ValueError, KeyError, subprocess.SubprocessError) as exc:
        record.update(exit=1, error=str(exc))
        if isinstance(exc, subprocess.CalledProcessError) and exc.output:
            record["output"] = exc.output
        print(f"{name}: {exc}", file=sys.stderr)
        return None
    record["exit"] = 0
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--inputs", required=True, type=Path, help="JSON input manifest")
    parser.add_argument("--receipt", type=Path, help="write JSON receipt to this path instead of stdout")
    args = parser.parse_args()
    receipt = {"schema_version": 2, "scope": "STAR protocol v1; synthetic SDK services; not run in game",
               "sources": {}, "inputs": {}, "steps": {}}
    vectors = json.loads(VECTORS.read_text(encoding="utf-8"))
    paths = stage(receipt, "inputs", lambda record: read_inputs(args.inputs.resolve(), receipt))
    if paths is not None:
        with TemporaryDirectory(prefix="star-regression-") as root:
            lanes = [("cross-host", cross_host, {}), ("ipc-cs", live_probe, {"role": "cs_host"}),
                     ("ipc-rust", live_probe, {"role": "rust_host"}), ("ipc-no-ack", no_ack, {}),
                     ("module-workflow", module_workflow, {})]
            for name, task, extra in lanes:
                scratch = Path(root) / name
                scratch.mkdir()
                stage(receipt, name, task, paths, vectors, scratch=scratch, **extra)
    receipt["passed"] = paths is not None and all(step["exit"] == 0 for step in receipt["steps"].values())
    text = json.dumps(receipt, indent=2) + "\n"
    if args.receipt:
        args.receipt.write_text(text, encoding="utf-8")
    else:
        sys.stdout.write(text)
    return 0 if receipt["passed"] else 1


if __name__ == "__main__":
    sys.exit(main())
