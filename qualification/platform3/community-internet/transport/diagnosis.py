#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Run (or reduce) one-variable Route B comparisons, not another qualification matrix."""
import argparse
import json
import os
from pathlib import Path
import subprocess
import sys

from baseline import checked, digest, duration, run_case
from compare import Candidate

# Each row is one hosted runner; arms run sequentially against its own baseline.
LANES = {
    "p3-clean": (3, "clean", ("chat-stream", "latest")),
    "p15-rtt80": (15, "rtt80", ("buffer32", "deadline1rtt", "deadline4rtt", "latest", "chat-stream")),
    "p15-rtt200": (15, "rtt200", ("buffer32", "newreno", "bbr", "iw32", "deadline1rtt",
                              "deadline4rtt", "latest", "chat-stream")),
    "p15-slow": (15, "slow", ("stop-probe",)),
    "p15-random5": (15, "random5", ("bbr", "chat-stream")),
    "p15-burst5": (15, "burst5", ("newreno", "bbr", "latest", "chat-stream")),
}
BINARIES = ("relay", "player", "link", "probe")
EVENT_GROUPS = {"lab_quic_path": "lab_quic", "lab_forward": "lab_forward", "lab_player_shutdown": "lab_shutdown"}


def specifications(lane):
    count, profile, challengers = LANES[lane]
    for order, variant in enumerate(("baseline", *challengers), 1):
        yield {"lane": lane, "players": count, "profile": profile, "lab_variant": variant,
               "order": order, "duration_s": duration(profile)}


def write_json(path, value):
    temporary = path.with_suffix(".tmp")
    temporary.write_text(json.dumps(value, indent=2) + "\n", encoding="utf-8")
    temporary.replace(path)


def exception_record(exc):
    # Subprocess command lines and OSError filenames can include scratch paths.
    row = {"exception": type(exc).__name__}
    if isinstance(exc, subprocess.CalledProcessError):
        row.update(command=Path(exc.cmd[0]).name, returncode=exc.returncode)
    elif isinstance(exc, subprocess.TimeoutExpired):
        row.update(command=Path(exc.cmd[0]).name, timeout_s=exc.timeout)
    elif isinstance(exc, OSError):
        row.update(errno=exc.errno, detail=exc.strerror)
    else:
        row["detail"] = str(exc)
    return row


def lab_events(output):
    records = {}
    for path in (output / "gateway.log", *sorted(output.glob("helper-*.log"))):
        if not path.exists():
            continue
        groups = records[path.stem] = {name: [] for name in EVENT_GROUPS.values()}
        with path.open("rb") as source:
            for line in source:
                # A process can be killed mid-record. Preserve that line in the raw log.
                if not line.endswith(b"\n") or not line.startswith(b"{"):
                    continue
                try:
                    row = json.loads(line)
                except (UnicodeDecodeError, json.JSONDecodeError):
                    continue  # The ordinary status parser reports malformed rows in the run.
                group = EVENT_GROUPS.get(row.get("event"))
                if group:
                    groups[group].append(row)
    return records


def run_cell(args, output, spec):
    args.players = spec["players"]
    args.lab_variant = spec["lab_variant"]
    candidate = None

    def capture_candidate(*parts):
        nonlocal candidate
        candidate = Candidate(*parts)
        return candidate

    issues = []
    try:
        result = run_case(args, output, spec["profile"], "candidate", spec["duration_s"], capture_candidate, issues)
    except (OSError, RuntimeError, ValueError, KeyError, subprocess.SubprocessError) as exc:
        result = {"status": "failed", **exception_record(exc)}
    try:
        result["lab_events_by_process"] = events = lab_events(output)
    except OSError as exc:
        result["lab_event_read_error"] = exception_record(exc)
        events = {}
        issues.append("could not read process diagnostics")
    result["teardown_by_process"] = teardown = candidate.lab_teardown if candidate else {}
    result["verified_variant_processes"] = []
    for label, groups in events.items():
        quic = groups["lab_quic"]
        if quic and all(row.get("variant") == args.lab_variant for row in (*quic, *groups["lab_shutdown"])):
            result["verified_variant_processes"].append(label)
        elif quic:
            issues.append(f"{label}: lab variant mismatch")
    if result["status"] == "measured":
        expected = {"gateway", *(f"helper-{p}-1" for p in range(1, args.players + 1))}
        for label in sorted(expected - set(result["verified_variant_processes"])):
            issues.append(f"{label}: missing effective-variant evidence")
        for label in sorted(expected):
            if not events.get(label, {}).get("lab_forward"):
                issues.append(f"{label}: missing forward diagnostics")
        for label, stats in result["candidate"].items():
            if not stats["counters"]:
                issues.append(f"{label}: missing transport counters")
            if result["exit_codes"][label] and "sigkill_at_ns" not in teardown[label]:
                issues.append(f"{label}: nonzero exit without a harness kill")
    if issues:
        result["measurement_status"] = result["status"]
        result["status"] = "failed"
        result["issues"] = issues
    return result


def run_lane(args):
    args.out.mkdir()
    common = {"schema": 1, "head": args.head, "core": args.core, "runner": args.runner,
              "kernel": os.uname().release, "tc": checked("tc", "-V").strip(),
              "inputs_sha256": {name: digest(getattr(args, name)) for name in BINARIES}}
    any_failed = False
    for spec in specifications(args.lane):
        variant = spec["lab_variant"]
        result = run_cell(args, args.out / variant, spec)
        # Every completed cell is durable independently, even when a later cell cannot run.
        receipt = {**result, **spec, **common}
        write_json(args.out / f"cell-{variant}.json", receipt)
        status = result["status"]
        any_failed |= status != "measured"
        print(json.dumps({"lane": args.lane, "lab_variant": variant, "status": status}), flush=True)
    return any_failed


def metrics(receipt):
    timings = receipt.get("teardown_by_process", {}).values()
    values = {}
    if timings:
        values.update(teardown_original_deadlines_exceeded=sum(row["teardown_deadline_exceeded"] for row in timings),
                      teardown_harness_kills=sum("sigkill_at_ns" in row for row in timings),
                      teardown_graceful_after_original_deadline=sum(
                          row["teardown_deadline_exceeded"] and row.get("exit_code") == 0 for row in timings))
    workload = receipt.get("workload")
    if workload is None:
        return values
    values["join_p99_ms"] = workload["join_ms"]["p99"]
    values["core_retransmits"] = sum(row["retransmits"] for row in workload["core_client_counters"].values())
    for cohort, channels in workload["cohorts"].items():
        for channel, row in channels.items():
            prefix = f"{cohort}_{channel}"
            values[f"{prefix}_p99_ms"] = row["delivery_ms"]["p99"]
            for metric in ("deliveries", "delivery_ratio", "unconfirmed_queued_copies"):
                values[f"{prefix}_{metric}"] = row[metric]
    return values


def reduce_lanes(args):
    receipts = {}
    invalid = set()
    errors = []
    hashes = None
    for path in sorted(args.receipts.rglob("cell-*.json")):
        try:
            row = json.loads(path.read_text(encoding="utf-8"))
            lane, variant = row["lane"], row["lab_variant"]
            key = lane, variant
            spec = next(spec for spec in specifications(lane) if spec["lab_variant"] == variant)
            if (row.get("schema") != 1 or row["head"] != args.head or row["core"] != args.core
                    or row["runner"] != args.runner or any(row[field] != value for field, value in spec.items())
                    or row["status"] not in {"measured", "failed"}):
                invalid.add(key)
                raise ValueError("receipt identity or status differs from the approved plan")
            current = row["inputs_sha256"]
            if (set(current) != set(BINARIES) or any(len(value) != 64 or int(value, 16) < 0 for value in current.values())
                    or (hashes is not None and current != hashes)):
                invalid.add(key)
                raise ValueError("input identities do not match")
            if key in receipts:
                invalid.add(key)
                raise ValueError("duplicate measurement")
            hashes = current
            receipts[key] = row, f"{path.parent.name}/{path.name}"
        except (OSError, KeyError, StopIteration, TypeError, ValueError) as exc:
            errors.append({"artifact": path.parent.name, "receipt": path.name, **exception_record(exc)})

    cells = []
    for lane in LANES:
        baseline = None
        for spec in specifications(lane):
            variant = spec["lab_variant"]
            key = lane, variant
            if key not in receipts or key in invalid:
                cells.append({**spec, "status": "not_assessed",
                              "reason": "invalid_receipt" if key in invalid else "no_receipt"})
                continue
            row, receipt_path = receipts[key]
            cell = {**spec, "status": row["status"], "metrics": metrics(row), "receipt": receipt_path}
            for field in ("measurement_status", "exception", "detail", "issues", "returncode", "errno", "command", "timeout_s"):
                if field in row:
                    cell[field] = row[field]
            if row["status"] == "measured":
                if variant == "baseline":
                    baseline = cell["metrics"]
                elif baseline is not None:
                    cell["delta_vs_baseline"] = {k: v - baseline[k] for k, v in cell["metrics"].items()
                                                 if v is not None and baseline.get(k) is not None}
            cells.append(cell)
    write_json(args.out, {"schema": 1, "head": args.head, "core": args.core, "runner": args.runner,
                          "inputs_sha256": hashes, "receipt_errors": errors, "cells": cells,
                          "limitations": ["One observation per arm; no inference of statistical significance.",
                                          "Matched configuration, not matched netem random draws.",
                                          "Measured is workload completeness, not a passed performance or shutdown gate."]})
    for cell in cells:
        print(f"{cell['lane']} {cell['lab_variant']}: {cell['status']}")
    return bool(errors) or any(cell["status"] != "measured" for cell in cells)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    run = commands.add_parser("run", help="run one hosted lane as sudo on disposable Linux")
    run.add_argument("--lane", choices=LANES, required=True)
    for name in BINARIES:
        run.add_argument(f"--{name}", type=lambda p: str(Path(p).resolve(strict=True)), required=True)
    reduce = commands.add_parser("reduce", help="reconcile receipts against all planned cells")
    reduce.add_argument("--receipts", type=Path, required=True)
    for command in (run, reduce):
        for flag in ("head", "core", "runner"):
            command.add_argument(f"--{flag}", required=True)
        command.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    if args.command == "run":
        if os.geteuid() or int(os.environ.get("SUDO_UID", "0")) <= 0 or int(os.environ.get("SUDO_GID", "0")) <= 0:
            run.error("run with sudo from an unprivileged user on a disposable Linux runner")
        failed = run_lane(args)
    else:
        failed = reduce_lanes(args)
    sys.exit(int(failed))


if __name__ == "__main__":
    main()
