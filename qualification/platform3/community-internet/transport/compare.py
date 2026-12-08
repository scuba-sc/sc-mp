#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Measure matched stock UDP, Route B and optional WireGuard workloads on one isolated runner."""
import argparse
import hashlib
import json
from itertools import product
import os
from pathlib import Path
import secrets
import signal
import subprocess
import time

from baseline import (Child, COUNTS, NS, PLAYER_PORT_BASE, PORT, PROFILES, checked, delta,
                      digest, duration, run_case, wait_until)
SHARDS = 10
REPETITIONS = range(1, 6)
PAIR_LANES = ("direct", "candidate")
FULL_LANES = (*PAIR_LANES, "wireguard")
ROUTE_ORDERS = {"direct-first": FULL_LANES, "candidate-first": ("candidate", "wireguard", "direct")}
FOCUSED = (
    ((3, "clean", 1), (3, "rtt200", 1), (3, "burst5", 1)),
    *(((15, profile, 1),) for profile in ("clean", "rtt80", "rtt200", "random5", "burst3", "burst5", "reorder", "slow")),
)
TEARDOWN_GRACE_S = 8

GATEWAY_PORT = 64300
HELPER_PORT = 64400
COUNTER_STAGES = ("udp_to_quic", "quic_to_udp")
STAT_FIELDS = ("rx_datagrams", "tx_datagrams", "drop_full", "drop_expired", "drop_invalid",
               "drop_transport", "queue_high_water_datagrams", "queue_high_water_bytes")


def counter_scope(record):
    if not isinstance(record, dict):
        raise ValueError("invalid forwarding record")
    peer, generation = record.get("peer"), record.get("generation")
    if type(peer) is not int or peer < 0 or type(generation) is not int or generation < 1:
        raise ValueError("invalid forwarding peer/generation")
    return peer, generation


def counter_stage(record):
    stage = record.get("stage")
    if (stage not in COUNTER_STAGES or
            ("generation" in record and record.get("direction") != stage) or
            any(type(record.get(k)) is not int or record[k] < 0 for k in STAT_FIELDS)):
        raise ValueError("invalid forwarding counters")
    return stage


class Status(Child):
    def __init__(self, *args, **kwargs):
        super().__init__(*args, **kwargs)
        self.records = []

    def poll(self, complete=False):
        while True:
            position = self.read.tell()
            line = self.read.readline()
            if not line.endswith("\n"):
                if complete and line:
                    raise RuntimeError(f"{self.path.stem}: truncated helper status record")
                self.read.seek(position)
                return
            record = json.loads(line)
            if not isinstance(record, dict) or record.get("v") != 1 or not isinstance(record.get("event"), str):
                raise RuntimeError(f"{self.path.stem}: invalid helper status record")
            self.records.append(record)

    def observed(self, kind, **fields):
        self.poll()
        return any(r["event"] == kind and all(r.get(k) == v for k, v in fields.items()) for r in self.records)

    def last_failure(self):
        self.poll()
        return next((r for r in reversed(self.records) if r["event"] == "failure"), None)

    def require_live(self):
        if self.proc.poll() is not None:
            failure = self.last_failure() or {}
            raise RuntimeError(f"{self.path.stem}: exit {self.proc.returncode}: {failure.get('reason', 'no failure reason')}")

    def summary(self):
        if self.read.closed:
            # A censored lane has already cleaned up its children. Read the final status,
            # including any emitted during cleanup, rather than treating it as absent.
            self.records.clear()
            with self.path.open(encoding="utf-8") as source:
                self.read = source
                self.poll(complete=True)
        else:
            self.poll(complete=True)
        rows = {}
        ready, terminal = [], []
        egress_discards = {}
        non_peer_discards = {"shared": 0, "unassigned": 0}
        status_loss = dict(dropped_lifecycle=0, dropped_counters=0)
        for r in self.records:
            if r["event"] == "ready":
                ready.append(r)
            if r["event"] == "egress_discards":
                scope, peer, count = r.get("scope"), r.get("peer"), r.get("queue_full_datagrams")
                if type(count) is not int or count < 0:
                    raise ValueError("invalid gateway egress discard count")
                if scope == "peer" and type(peer) is int and peer > 0:
                    egress_discards[peer] = egress_discards.get(peer, 0) + count
                elif peer is None and scope in ("shared", "unassigned"):
                    non_peer_discards[scope] += count
                else:
                    raise ValueError("invalid gateway egress discard scope")
            if r["event"] == "status_loss":
                for key in status_loss:
                    if type(r.get(key)) is not int or r[key] < 0:
                        raise RuntimeError(f"{self.path.stem}: invalid status-loss ledger")
                    status_loss[key] += r[key]
            if r["event"] != "counters":
                continue
            stage = counter_stage(r)
            key = r.get("peer"), stage
            previous = rows.get(key)
            if "generation" in r or "terminal" in r:
                _, generation = counter_scope(r)
                if type(r.get("terminal")) is not bool:
                    raise ValueError("invalid forwarding counter phase")
                if r["terminal"]:
                    terminal.append(r)
                if previous is not None and "generation" in previous:
                    if generation < previous["generation"]:
                        raise ValueError("regressed forwarding generation")
                    if generation == previous["generation"] and previous["terminal"] and not r["terminal"]:
                        if any(r[k] > previous[k] for k in STAT_FIELDS):
                            raise ValueError("forwarding counters advanced after the terminal snapshot")
                        continue
                    if any(r[k] < previous[k] for k in STAT_FIELDS):
                        raise ValueError("regressed forwarding counters")
            elif previous is not None and "generation" in previous:
                raise ValueError("unscoped forwarding counters after scoped counters")
            rows[key] = r
        return {"counters": list(rows.values()),
                "forwarding_ready": ready,
                "terminal_counters": terminal,
                "egress_queue_full_discards_by_peer": egress_discards,
                "egress_queue_full_discards_without_single_owner": non_peer_discards,
                "status_loss": status_loss,
                "failure_status": [r for r in self.records if r["event"] == "failure"],
                "stopped": any(r["event"] == "state" and r.get("state") == "stopped" for r in self.records),
                "resume_count": sum(r.get("resumed") is True for r in ready)}


class Candidate:
    def __init__(self, args, topology, scratch, passfile, output, stack):
        self.top, self.output, self.stack = topology, output, stack
        self.link, self.probe = args.link, args.probe
        self.lab_variant = getattr(args, "lab_variant", None)
        self.lab_env = ({"PATH": os.environ["PATH"], "ROUTE_B_LAB_VARIANT": self.lab_variant}
                        if self.lab_variant is not None else None)
        self.teardown = {}
        self.lab_teardown = self.teardown if self.lab_variant is not None else None
        self.processes = {}
        self.finished = {}
        self.qualification = getattr(args, "qualification", False)
        self.dir = scratch / "link"
        self.dir.mkdir(mode=0o700)
        os.chown(self.dir, topology.uid, topology.gid)
        identity = topology.launch(topology.relay, self.probe, "identity", str(self.dir), stdout=subprocess.PIPE,
                                   stderr=subprocess.PIPE)
        try:
            stdout, _ = identity.communicate(timeout=8)
        except subprocess.TimeoutExpired:
            identity.kill()
            identity.communicate()
            raise
        self.pin = stdout.strip()
        if identity.returncode or len(self.pin) != 64 or not all(c in "0123456789abcdef" for c in self.pin):
            raise RuntimeError("test-only identity creation failed")
        (self.dir / "private-key.pem").chmod(0o400)
        self.lifetime = int(time.time()) + 1800
        self.active = {}
        self.retired = {}
        self.tokens = {p: secrets.token_hex(32) for p in topology.players}
        self.protect("tokens.json", [dict(id=f"lab-{p}", expires_unix=self.lifetime,
                                          sha256=hashlib.sha256(bytes.fromhex(token)).hexdigest())
                                      for p, token in self.tokens.items()])
        self.protect("audit-key", secrets.token_hex(32))
        self.config = self.protect("gateway.json", dict(listen=f"0.0.0.0:{GATEWAY_PORT}", relay=f"127.0.0.1:{PORT}",
                                   certificate="certificate.pem", private_key="private-key.pem",
                                   relay_passphrase_file=str(passfile), tokens_file="tokens.json", audit_log="audit.ndjson",
                                   audit_key_file="audit-key", max_players=len(self.tokens)))

    def protect(self, name, datum):
        path = self.dir / name
        fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o400)
        with os.fdopen(fd, "w", encoding="ascii") as out:
            out.write(datum if isinstance(datum, str) else json.dumps(datum))
            os.fchown(out.fileno(), self.top.uid, self.top.gid)
        return str(path)

    @staticmethod
    def port(p):
        return HELPER_PORT + p

    def start_gateway(self, observed):
        self.gateway = Status(self.top, self.top.relay, "gateway", self.output, self.stack,
                              self.link, "gateway", "--config", self.config, env=self.lab_env)
        self.processes["gateway"] = self.gateway
        observed.processes["gateway"] = self.gateway.proc.pid
        def listening():
            self.gateway.require_live()
            return self.gateway.observed("listening", port=GATEWAY_PORT)
        wait_until(listening, 10, "isolated gateway listener")

    def start_player(self, player, epoch, observed):
        if player in self.active:
            label, old = self.active.pop(player)
            code = old.proc.wait(timeout=5)
            failure = old.last_failure() or {}
            if not code or failure.get("reason") not in ("network_lost", "relay_down", "handoff_refused"):
                raise RuntimeError(f"{label}: long outage did not terminate the previous helper")
            self.retired[label] = (code, old.summary())
        label = f"helper-{player}-{epoch}"
        invite = self.protect(f"invite-{player}-{epoch}.json", dict(gateway=f"{self.top.endpoints[player]}:{GATEWAY_PORT}",
                              server_name="route-b.test", spki_sha256=self.pin, token=self.tokens[player],
                              expires_unix=self.lifetime))
        helper = Status(self.top, self.top.players[player], label, self.output, self.stack,
                        self.link, "player", "--invite-file", invite, "--local-port", str(self.port(player)),
                        "--local-peer-port", str(PLAYER_PORT_BASE + player), env=self.lab_env)
        self.processes[label] = helper
        self.active[player] = (label, helper)
        observed.processes[label] = helper.proc.pid

    def advance(self, players):
        pending = dict(players)
        def authorize_then_join():
            for p, core in list(pending.items()):
                _, helper = self.active[p]
                helper.require_live()
                if helper.observed("ready", resumed=False):
                    core.send("join")
                    del pending[p]
            return not pending
        wait_until(authorize_then_join, 10, "authorized candidate tunnels")

    def stop_group(self, group, exits):
        # Like the stock harness, signal all helpers together, then allow the
        # gateway its own grace period after the helper phase completes.
        phase_started = time.monotonic_ns()
        original_deadline = phase_started + TEARDOWN_GRACE_S * NS
        pending = dict(group)
        for label, child in group:
            at = time.monotonic_ns() if child.proc.poll() is None else None
            self.teardown[label] = {"sigterm_at_ns": at, "original_deadline_ns": original_deadline,
                                    "teardown_deadline_exceeded": False}
            if at is not None:
                child.proc.send_signal(signal.SIGTERM)

        def collect_until(deadline):
            while pending:
                for label, child in list(pending.items()):
                    code = child.proc.poll()
                    if code is not None:
                        exits[label] = code
                        self.teardown[label].update(exit_code=code, exit_observed_at_ns=time.monotonic_ns())
                        del pending[label]
                checked_at = time.monotonic_ns()
                if not pending or checked_at >= deadline:
                    return checked_at
                time.sleep(min(0.02, (deadline - checked_at) / NS))

        checked_at = collect_until(original_deadline)
        for label in pending:
            self.teardown[label].update(teardown_deadline_exceeded=True, original_deadline_checked_at_ns=checked_at)
        if pending and self.lab_variant == "stop-probe":
            extended_deadline = phase_started + 30 * NS
            for label in pending:
                self.teardown[label]["extended_deadline_ns"] = extended_deadline
            collect_until(extended_deadline)
        for label, child in pending.items():
            self.teardown[label]["sigkill_at_ns"] = time.monotonic_ns()
            child.proc.kill()
        for label, child in pending.items():
            exits[label] = child.proc.wait(timeout=5)
            self.teardown[label].update(exit_code=exits[label], exit_observed_at_ns=time.monotonic_ns())
        for label, child in group:
            metrics = self.read_status(child) if self.qualification else child.summary()
            status = {**metrics, **self.teardown[label]}
            status["exit_reason"] = exit_reason(exits[label], status)
            self.finished[label] = status
            if not status.get("counters") and not (self.qualification or self.lab_variant is not None):
                raise RuntimeError(f"{label}: no transport counters")

    def stop(self, exits):
        self.stop_group(list(self.active.values()), exits)
        self.stop_group([("gateway", self.gateway)], exits)
        stats = self.finished
        # Expected fault termination is evidence, not a hidden CI pass or a lost process lifetime.
        for label, (code, summary) in self.retired.items():
            exits[label] = code
            stats[label] = {**summary, "retired_after_fault": True, "exit_code": code,
                            "exit_reason": exit_reason(code, summary)}
        return stats

    @staticmethod
    def read_status(child):
        try:
            return child.summary()
        except (OSError, ValueError, RuntimeError) as exc:
            return {"status_error": exception_record(exc)}

    def censored(self):
        result = dict(self.finished)
        for label, child in self.processes.items():
            if label in result:
                continue
            code = child.proc.poll()
            status = {**self.teardown.get(label, {}), **self.read_status(child)}
            result[label] = {**status, "exit_code": code,
                             "exit_reason": exit_reason(code, status), "cleanup": "censored"}
        return result


def observed_joins(output, players):
    ready = []
    for player in range(1, players + 1):
        path = output / f"p{player}.log"
        if not path.is_file():
            continue
        with path.open(encoding="utf-8", errors="replace") as source:
            if any(len(parts) == 3 and parts[0] == "ready" and parts[2] == "1"
                   for parts in (line.split(maxsplit=3) for line in source)):
                ready.append(player)
    return ready


def exit_reason(code, status):
    if status.get("teardown_deadline_exceeded"):
        return "teardown_deadline_exceeded"
    terminal = next((r["reason"] for r in reversed(status.get("failure_status", []))
                     if r.get("reason") and not r.get("retrying")), None)
    if terminal:
        return terminal
    if code is None:
        return "exit_not_observed"
    if code < 0:
        return f"signal_{-code}"
    return "stopped" if code == 0 and status.get("stopped") else f"exit_{code}"


def exception_record(exc):
    row = {"exception": type(exc).__name__}
    if isinstance(exc, subprocess.CalledProcessError):
        return {**row, "detail": f"{Path(exc.cmd[0]).name} exited {exc.returncode}", "returncode": exc.returncode}
    if isinstance(exc, subprocess.TimeoutExpired):
        return {**row, "detail": f"{Path(exc.cmd[0]).name} timed out after {exc.timeout:.2f} s"}
    if isinstance(exc, OSError):
        return {**row, "detail": exc.strerror, "errno": exc.errno}
    return {**row, "detail": str(exc)}


def order_for_repeat(route_order, repeat):
    if route_order is None:
        return PAIR_LANES if repeat % 2 else PAIR_LANES[::-1]
    a, b, c = ROUTE_ORDERS[route_order]
    # Visit every slot for all three routes. The second full run rotates each
    # route into a different slot at the same repetition.
    return ((a, b, c), (b, c, a), (c, a, b), (a, c, b), (c, b, a))[repeat - 1]


def schedule():
    """Balance by nominal netem workload, never overlap cells on a runner."""
    jobs = [[] for _ in range(SHARDS)]
    seconds = [0] * SHARDS

    def cost(cell):
        _, profile, _ = cell
        return 2 * (duration(profile) + 10) * (2 if profile == "slow" else 1)

    cells = product(COUNTS, PROFILES, REPETITIONS)
    for cell in sorted(cells, key=cost, reverse=True):
        index = min(range(SHARDS), key=seconds.__getitem__)
        jobs[index].append(cell)
        seconds[index] += cost(cell)
    return jobs


def args_for_job():
    parser = argparse.ArgumentParser(description=__doc__)
    for flag in ("relay", "player", "link", "probe"):
        parser.add_argument(f"--{flag}", type=lambda p: str(Path(p).resolve(strict=True)), required=True)
    parser.add_argument("--shard", type=int, choices=range(SHARDS), required=True)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--full", action="store_true", help="run the selected sequential shard of the five-repeat matrix")
    mode.add_argument("--focused", action="store_true", help="run the selected production-screening shard")
    parser.add_argument("--qualify-full", action="store_true", help="retain all measurements in the gated full matrix")
    parser.add_argument("--route-order", choices=ROUTE_ORDERS,
                        help="include WireGuard and select the first order of the counterbalanced full matrix")
    parser.add_argument("--head", required=True)
    parser.add_argument("--core", required=True)
    parser.add_argument("--runner", required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    if args.qualify_full and not args.full:
        parser.error("--qualify-full requires --full")
    if args.route_order and not args.qualify_full:
        parser.error("--route-order requires --qualify-full")
    if args.focused and args.shard >= len(FOCUSED):
        parser.error("no focused cells on the selected shard")
    args.qualification = args.focused or args.qualify_full
    if os.geteuid() or int(os.environ.get("SUDO_UID", "0")) <= 0 or int(os.environ.get("SUDO_GID", "0")) <= 0:
        parser.error("run with sudo from an unprivileged user on a disposable Linux runner")
    return args


def observe_case(args, output, profile, variant, seconds):
    candidate = None
    issues = [] if args.qualification else None

    def capture_candidate(*parts):
        nonlocal candidate
        candidate = Candidate(*parts)
        return candidate

    try:
        result = run_case(args, output, profile, variant, seconds, capture_candidate, issues)
    except (OSError, RuntimeError, ValueError, KeyError, subprocess.SubprocessError) as exc:
        result = {"status": "failed", **exception_record(exc)}
        if args.qualification:
            try:
                result["observed_ready_players"] = observed_joins(output, args.players)
            except OSError as read_error:
                result["join_evidence_error"] = exception_record(read_error)
        if args.qualification and candidate is not None:
            result["candidate"] = candidate.censored()
    if issues is not None:
        result.update(profile=profile, players=args.players, transport=variant, duration_s=seconds, issues=issues)
    return result


def run_pair(args, common, output):
    output.mkdir()
    receipt = {**common, "repeat": args.repeat, "players": args.players, "profile": args.profile, "runs": {}}
    order = order_for_repeat(args.route_order, args.repeat)
    if args.route_order:
        receipt["lane_order"] = order
    try:
        for variant in order:
            control = None
            if args.profile == "slow":
                control = observe_case(args, output / f"{variant}-control", "clean", variant, duration("slow"))
                if control["status"] != "measured" and not args.qualification:
                    receipt["runs"][variant] = control
                    continue
            result = receipt["runs"][variant] = observe_case(args, output / variant, args.profile, variant,
                                                            duration(args.profile))
            if control is not None:
                result["matched_clean"] = control
                if all(run["status"] == "measured" and all(
                    ch["delivery_ms"]["p99"] is not None and ch["delivery_ratio"] is not None
                    for ch in run["workload"]["cohorts"]["other_to_other"].values()
                ) for run in (control, result)):
                    result["slow_peer_delta_vs_matched_clean"] = delta(control, result, "other_to_other")
    finally:
        (output / "pair.json").write_text(json.dumps(receipt, indent=2) + "\n", encoding="utf-8")

    def outcome(run):
        status = run["status"]
        control = run.get("matched_clean")
        if status == "measured" and control is not None and control["status"] != "measured":
            return f"control_{control['status']}"
        return status

    return {kind: outcome(run) for kind, run in receipt["runs"].items()}


def main():
    args = args_for_job()
    args.out.mkdir()
    common = {"schema": 1, "head": args.head, "core": args.core, "runner": args.runner,
              "kernel": os.uname().release, "tc": checked("tc", "-V").strip(),
              "inputs_sha256": {name: digest(getattr(args, name)) for name in ("relay", "player", "link", "probe")}}
    if args.focused:
        common.update(mode="focused")
    elif args.qualify_full:
        common.update(mode="qualified-full")
        if args.route_order:
            common["route_order"] = args.route_order
    selected = FOCUSED[args.shard] if args.focused else schedule()[args.shard] if args.full else [(3, "clean", 1)]
    any_failed = False
    for count, profile, repeat in selected:
        args.players, args.profile, args.repeat = count, profile, repeat
        outcomes = run_pair(args, common, args.out / f"p{count}-{profile}-{repeat}")
        print(json.dumps({"players": count, "profile": profile, "repeat": repeat, "outcomes": outcomes}), flush=True)
        any_failed |= any(status != "measured" for status in outcomes.values())
    if any_failed:
        raise SystemExit("A paired lane did not complete; inspect the corresponding pair.json and redacted process logs")


if __name__ == "__main__":
    main()
