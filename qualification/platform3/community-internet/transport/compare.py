#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""One paired stock-direct / Route B workload on the same isolated hosted runner."""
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

GATEWAY_PORT = 64300
HELPER_PORT = 64400
STAT_FIELDS = ("rx_datagrams", "tx_datagrams", "drop_full", "drop_expired", "drop_invalid",
               "drop_transport", "queue_high_water_datagrams", "queue_high_water_bytes")


class Status(Child):
    def __init__(self, *args, **kwargs):
        super().__init__(*args, **kwargs)
        self.records = []

    def poll(self):
        while True:
            position = self.read.tell()
            line = self.read.readline()
            if not line.endswith("\n"):
                self.read.seek(position)
                return
            record = json.loads(line)
            if record.get("v") != 1 or not isinstance(record.get("event"), str):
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
        self.poll()
        rows = {}
        status_loss = dict(dropped_lifecycle=0, dropped_counters=0)
        for r in self.records:
            if r["event"] == "status_loss":
                for key in status_loss:
                    if type(r.get(key)) is not int or r[key] < 0:
                        raise RuntimeError(f"{self.path.stem}: invalid status-loss ledger")
                    status_loss[key] += r[key]
            if r["event"] != "counters":
                continue
            if r.get("stage") not in {"udp_to_quic", "quic_to_udp"} or any(
                    type(r.get(k)) is not int or r[k] < 0 for k in STAT_FIELDS):
                raise RuntimeError(f"{self.path.stem}: invalid forwarding counters")
            rows[(r.get("peer"), r["stage"])] = r
        return {"counters": list(rows.values()),
                "status_loss": status_loss,
                "failure_status": [r for r in self.records if r["event"] == "failure"],
                "resume_count": sum(r["event"] == "ready" and r.get("resumed") is True for r in self.records)}


class Candidate:
    def __init__(self, args, topology, scratch, passfile, output, stack):
        self.top, self.output, self.stack = topology, output, stack
        self.link, self.probe = args.link, args.probe
        self.lab_variant = getattr(args, "lab_variant", None)
        self.lab_env = ({"PATH": os.environ["PATH"], "ROUTE_B_LAB_VARIANT": self.lab_variant}
                        if self.lab_variant is not None else None)
        self.lab_teardown = {} if self.lab_variant is not None else None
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

    @staticmethod
    def finish_status(child, deadline):
        try:
            exit_code = child.proc.wait(timeout=max(0, deadline - time.monotonic()))
            timed_out = False
        except subprocess.TimeoutExpired:
            # Keep the completed workload; don't undo the shaping to make shutdown pass.
            child.proc.kill()
            exit_code = child.proc.wait(timeout=5)
            timed_out = True
        result = child.summary()
        result["teardown_deadline_exceeded"] = timed_out
        return exit_code, result

    def stop_lab_group(self, group, exits):
        # Like the stock harness, signal all helpers together, then allow the
        # gateway its own grace period after the helper phase completes.
        phase_started = time.monotonic_ns()
        original_deadline = phase_started + 8 * NS
        pending = dict(group)
        for label, child in group:
            at = time.monotonic_ns() if child.proc.poll() is None else None
            self.lab_teardown[label] = {"sigterm_at_ns": at, "original_deadline_ns": original_deadline,
                                        "teardown_deadline_exceeded": False}
            if at is not None:
                child.proc.send_signal(signal.SIGTERM)

        def collect_until(deadline):
            while pending:
                for label, child in list(pending.items()):
                    code = child.proc.poll()
                    if code is not None:
                        exits[label] = code
                        self.lab_teardown[label].update(exit_code=code, exit_observed_at_ns=time.monotonic_ns())
                        del pending[label]
                checked_at = time.monotonic_ns()
                if not pending or checked_at >= deadline:
                    return checked_at
                time.sleep(min(0.02, (deadline - checked_at) / NS))

        checked_at = collect_until(original_deadline)
        for label in pending:
            self.lab_teardown[label].update(teardown_deadline_exceeded=True,
                                            original_deadline_checked_at_ns=checked_at)
        if pending and self.lab_variant == "stop-probe":
            extended_deadline = phase_started + 30 * NS
            for label in pending:
                self.lab_teardown[label]["extended_deadline_ns"] = extended_deadline
            collect_until(extended_deadline)
        for label, child in pending.items():
            self.lab_teardown[label]["sigkill_at_ns"] = time.monotonic_ns()
            child.proc.kill()
        for label, child in pending.items():
            exits[label] = child.proc.wait(timeout=5)
            self.lab_teardown[label].update(exit_code=exits[label], exit_observed_at_ns=time.monotonic_ns())
        return {label: {**child.summary(),
                        "teardown_deadline_exceeded": self.lab_teardown[label]["teardown_deadline_exceeded"]}
                for label, child in group}

    def stop(self, exits):
        if self.lab_variant is not None:
            stats = self.stop_lab_group(list(self.active.values()), exits)
            stats.update(self.stop_lab_group([("gateway", self.gateway)], exits))
            for label, (code, summary) in self.retired.items():
                exits[label] = code
                stats[label] = summary
            return stats
        deadline = time.monotonic() + 8
        for _, helper in self.active.values():
            if helper.proc.poll() is None:
                helper.proc.send_signal(signal.SIGTERM)
        stats = {}
        for label, helper in self.active.values():
            exits[label], stats[label] = self.finish_status(helper, deadline)
            if not stats[label]["counters"]:
                raise RuntimeError(f"{label}: no transport counters")
        self.gateway.proc.send_signal(signal.SIGTERM)
        exits["gateway"], stats["gateway"] = self.finish_status(self.gateway, time.monotonic() + 8)
        if not stats["gateway"]["counters"]:
            raise RuntimeError("gateway emitted no transport counters")
        # Expected fault termination is evidence, not a hidden CI pass or a lost process lifetime.
        for label, (code, summary) in self.retired.items():
            exits[label] = code
            stats[label] = summary
        return stats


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
    parser.add_argument("--full", action="store_true", help="run the selected sequential shard of the five-repeat matrix")
    parser.add_argument("--head", required=True)
    parser.add_argument("--core", required=True)
    parser.add_argument("--runner", required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    if os.geteuid() or int(os.environ.get("SUDO_UID", "0")) <= 0 or int(os.environ.get("SUDO_GID", "0")) <= 0:
        parser.error("run with sudo from an unprivileged user on a disposable Linux runner")
    return args


def run_pair(args, common, output):
    output.mkdir()
    receipt = {**common, "repeat": args.repeat, "players": args.players, "profile": args.profile, "runs": {}}
    try:
        for variant in ("direct", "candidate") if args.repeat % 2 else ("candidate", "direct"):
            try:
                if args.profile == "slow":
                    control = run_case(args, output / f"{variant}-control", "clean", variant, duration("slow"), Candidate)
                result = run_case(args, output / variant, args.profile, variant, duration(args.profile), Candidate)
                if args.profile == "slow":
                    result["slow_peer_delta_vs_matched_clean"] = delta(control, result, "other_to_other")
                    result["matched_clean"] = control
                receipt["runs"][variant] = result
            except (OSError, RuntimeError, ValueError, KeyError, subprocess.SubprocessError) as exc:
                # Retain the paired lane even when its companion fails to join or recover.
                receipt["runs"][variant] = {"status": "failed", "exception": type(exc).__name__, "detail": str(exc)}
    finally:
        (output / "pair.json").write_text(json.dumps(receipt, indent=2) + "\n", encoding="utf-8")
    return {kind: r["status"] for kind, r in receipt["runs"].items()}


def main():
    args = args_for_job()
    args.out.mkdir()
    common = {"schema": 1, "head": args.head, "core": args.core, "runner": args.runner,
              "kernel": os.uname().release, "tc": checked("tc", "-V").strip(),
              "inputs_sha256": {name: digest(getattr(args, name)) for name in ("relay", "player", "link", "probe")}}
    selected = schedule()[args.shard] if args.full else [(3, "clean", 1)]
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
