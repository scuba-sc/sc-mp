#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Measure the stock private relay, on a disposable Linux runner only."""

import argparse
from collections import Counter, defaultdict
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
import hashlib
import json
import math
import os
from pathlib import Path
import secrets
import signal
import subprocess
import tempfile
import threading
import time

NS = 1_000_000_000
PORT = 64091
PLAYER_PORT_BASE = 64100
WG_PORT = 64200
COUNTS = (3, 15)
PROFILES = ("clean", "rtt20", "rtt80", "rtt200", "random1", "random3", "random5",
            "burst1", "burst3", "burst5", "reorder", "slow", "outage", "restart")
QUEUE_LIMIT = 64
NEIGHBOR_TIMEOUT = 0.2
NEIGHBOR_STATES = frozenset(("INCOMPLETE", "REACHABLE", "STALE", "DELAY", "PROBE",
                             "FAILED", "NOARP", "PERMANENT"))
NEIGHBOR_STATS = ("used", "confirmed", "updated", "refcnt", "probes")
ARP_STATS = "/proc/net/stat/arp_cache"
ARP_COUNTERS = ("unresolved_discards", "res_failed")


def checked(*args, **kwargs):
    return subprocess.run(args, check=True, text=True, capture_output=True, timeout=10, **kwargs).stdout


def wait_until(predicate, timeout, purpose):
    deadline = time.monotonic() + timeout
    while True:
        result = predicate()
        if result:
            return result
        if time.monotonic() >= deadline:
            raise RuntimeError(f"timed out waiting for {purpose}")
        time.sleep(0.02)


def until_ns(at):
    time.sleep(max(0, (at - time.monotonic_ns()) / NS))


def distribution(values, divisor=1):
    if not values:
        return {"n": 0, "p50": None, "p90": None, "p99": None, "p99.9": None, "max": None}
    ordered = sorted(values)
    n = len(ordered)
    result = {f"p{p:g}": ordered[math.ceil(n * p / 100) - 1] / divisor for p in (50, 90, 99, 99.9)}
    return {"n": n, **result, "max": ordered[-1] / divisor}


def egress(profile, player, from_relay, count):
    options = ["limit", str(QUEUE_LIMIT)]
    if profile.startswith("rtt"):
        rtt = int(profile.removeprefix("rtt"))
        options += ["delay", f"{rtt // 2}ms", f"{rtt // 10}ms", "distribution", "normal"]
    elif profile.startswith("random"):
        options += ["loss", "random", f"{profile[-1]}%"]
    elif profile.startswith("burst"):
        loss = int(profile[-1]) / 100
        # Gilbert-Elliott, all packets in the bad state lost; mean burst length 1/0.4.
        options += ["loss", "gemodel", f"{100 * 0.4 * loss / (1 - loss):.6f}%", "40%", "100%", "0%"]
    elif profile == "reorder":
        options += ["delay", "40ms", "4ms", "reorder", "25%", "0%"]
    elif profile == "slow" and player == count and from_relay:
        options += ["delay", "120ms", "20ms", "rate", "24kbit"]
    return options


class Topology:
    def __init__(self, count, profile, stack, uid, gid):
        nonce = secrets.token_hex(4)
        self.relay = f"scb-{nonce}-r"
        self.players = {p: f"scb-{nonce}-p{p}" for p in range(1, count + 1)}
        self.uid, self.gid = uid, gid
        self.ns = {"relay": self.relay, **{f"p{p}": name for p, name in self.players.items()}}
        self.options = {}
        self.endpoints = {}
        self.arp_hops = {"relay": {}}
        for name in self.ns.values():
            checked("ip", "netns", "add", name)
            stack.callback(checked, "ip", "netns", "delete", name)
            checked("ip", "-n", name, "link", "set", "lo", "up")
        for p, name in self.players.items():
            dev = f"p{p}"
            checked("ip", "link", "add", dev, "netns", self.relay, "type", "veth",
                    "peer", "name", "eth0", "netns", name)
            relay_ip, player_ip = f"10.40.{p}.1", f"10.40.{p}.2"
            self.endpoints[p] = relay_ip
            # Only these Ethernet next hops use ARP, including WireGuard's underlay.
            self.arp_hops["relay"][dev, player_ip] = f"relay/{dev}"
            self.arp_hops[dev] = {("eth0", relay_ip): f"{dev}/eth0"}
            for label, nic, ip in (("relay", dev, f"{relay_ip}/30"), (dev, "eth0", f"{player_ip}/30")):
                ns = self.ns[label]
                checked("ip", "-n", ns, "address", "add", ip, "dev", nic)
                checked("ip", "-n", ns, "link", "set", nic, "up")
                options = egress(profile, p, label == "relay", count)
                self.options[f"{label}/{nic}"] = options
                self.exec(ns, "tc", "qdisc", "add", "dev", nic, "root", "handle", "1:", "netem", *options)

    @staticmethod
    def exec(ns, *args):
        return checked("ip", "netns", "exec", ns, *args)

    def launch(self, ns, *args, **kwargs):
        return subprocess.Popen(("ip", "netns", "exec", ns, "setpriv", "--reuid", str(self.uid),
                                 "--regid", str(self.gid), "--clear-groups", "--no-new-privs", *args),
                                text=True, **kwargs)

    def outage(self, p, drop):
        for label, dev in (("relay", f"p{p}"), (f"p{p}", "eth0")):
            options = self.options[f"{label}/{dev}"]
            self.exec(self.ns[label], "tc", "qdisc", "change", "dev", dev, "root", "handle", "1:",
                      "netem", *options, "loss", "100%" if drop else "0%")

    def wireguard(self, scratch):
        probe = subprocess.run(("ip", "-n", self.relay, "link", "add", "wg0", "type", "wireguard"),
                               check=False, text=True, capture_output=True, timeout=10)
        if probe.returncode:
            if any(msg in probe.stderr.lower() for msg in ("operation not supported", "unknown device type",
                                                               "protocol not supported")):
                return False
            probe.check_returncode()
        private = scratch / "wg-key"
        private.touch(mode=0o600, exist_ok=False)

        def setup(ns, address):
            key = checked("wg", "genkey")
            private.write_text(key, encoding="ascii")
            self.exec(ns, "wg", "set", "wg0", "private-key", str(private), "listen-port", str(WG_PORT))
            checked("ip", "-n", ns, "address", "add", address, "dev", "wg0")
            checked("ip", "-n", ns, "link", "set", "wg0", "mtu", "1420", "up")
            return checked("wg", "pubkey", input=key).strip()

        try:
            relay_key = setup(self.relay, "10.41.0.1/24")
            for p, ns in self.players.items():
                checked("ip", "-n", ns, "link", "add", "wg0", "type", "wireguard")
                address = f"10.41.0.{p + 1}/32"
                player_key = setup(ns, address)
                self.exec(self.relay, "wg", "set", "wg0", "peer", player_key, "allowed-ips", address)
                self.exec(ns, "wg", "set", "wg0", "peer", relay_key, "allowed-ips", "10.41.0.1/32",
                          "endpoint", f"10.40.{p}.1:{WG_PORT}")
                checked("ip", "-n", ns, "route", "add", "10.41.0.1/32", "dev", "wg0")
            self.endpoints = {p: "10.41.0.1" for p in self.players}
            return True
        finally:
            private.unlink()

    def wireguard_handshakes(self):
        data = self.exec(self.relay, "wg", "show", "wg0", "latest-handshakes").splitlines()
        return sum(int(line.split()[1]) > 0 for line in data)


def finish(proc):
    if proc.poll() is None:
        proc.terminate()
        try:
            proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait(timeout=5)
    if proc.stdin:
        proc.stdin.close()


class Child:
    def __init__(self, topology, ns, label, output, stack, *args, commands=False, env=None, cwd=None):
        self.path = output / f"{label}.log"
        with self.path.open("w", encoding="utf-8") as sink:
            self.proc = topology.launch(ns, *args, stdin=subprocess.PIPE if commands else subprocess.DEVNULL,
                                        stdout=sink, stderr=subprocess.STDOUT, env=env, cwd=cwd)
        stack.callback(finish, self.proc)
        self.events = set()
        self.read = stack.enter_context(self.path.open(encoding="utf-8"))

    def send(self, command):
        self.proc.stdin.write(command + "\n")
        self.proc.stdin.flush()

    def has(self, marker, value=None):
        if self.proc.poll() is not None:
            raise RuntimeError(f"{self.path.name} exited {self.proc.returncode} before {marker}")
        # A writer can still be appending at EOF. Do not consume a partial record.
        while True:
            position = self.read.tell()
            line = self.read.readline()
            if not line.endswith("\n"):
                self.read.seek(position)
                break
            words = line.split()
            if marker == "listening" and "session is up:" in line:
                self.events.add((marker, None))
            elif len(words) == 3 and words[0] in ("active", "bound", "ready", "down", "join", "left"):
                self.events.add((words[0], int(words[2])))
        return (marker, value) in self.events

    def stop_relay(self):
        self.proc.send_signal(signal.SIGTERM)
        code = self.proc.wait(timeout=5)
        if code != 0:
            raise RuntimeError(f"{self.path.name} relay shutdown exited {code}")


class Observations:
    """Samples Linux queues and IPv4 neighbors. Sampled queue maxima are lower bounds."""
    def __init__(self, topology, output):
        self.top = topology
        self.output = output / "observations.jsonl"
        self.processes = {}
        self.no_arp_stats = set()
        self.stop = threading.Event()
        self.error = None
        self.thread = threading.Thread(target=self.run, name="lab-observations")

    def __enter__(self):
        self.thread.start()
        return self

    def __exit__(self, error_type, _error, _tb):
        self.stop.set()
        self.thread.join()
        if self.error is not None and error_type is None:
            raise self.error

    def qdiscs(self, item):
        label, ns = item
        at = time.monotonic_ns()
        data = json.loads(self.top.exec(ns, "tc", "-j", "-s", "qdisc", "show"))
        return [{"at_ns": at, "kind": "qdisc", "hop": f"{label}/{q['dev']}",
                 "packets": int(q["qlen"]), "bytes": int(q["backlog"]), "drops": int(q["drops"]),
                 "sent_packets": int(q["packets"]), "overlimits": int(q["overlimits"]),
                 "requeues": int(q["requeues"])}
                for q in data if q.get("kind") == "netem"]

    def sockets(self, item):
        label, pid = item
        base = Path("/proc") / str(pid)
        at = time.monotonic_ns()
        try:
            rows = (base / "net/udp").read_text(encoding="ascii").splitlines()[1:]
            owned = {os.readlink(fd) for fd in (base / "fd").iterdir() if fd.is_symlink()}
            status = (base / "status").read_text(encoding="ascii") if label == "relay" else ""
        except (FileNotFoundError, ProcessLookupError):
            return []  # Relay restart may retire the process between registry and read.
        samples = []
        for row in rows:
            fields = row.split()
            port = int(fields[1].split(":")[1], 16)
            inode = fields[9]
            if f"socket:[{inode}]" not in owned and not (
                    port == WG_PORT and (label == "relay" or label.startswith("p"))):
                continue
            tx, rx = (int(value, 16) for value in fields[4].split(":"))
            hop = f"{label}:{port}"
            if label == "gateway":
                # The listener and connected peer sockets share the local port.
                # Keep each queue's samples separate without recording addresses.
                scope = "listener" if fields[2].endswith(":0000") else f"peer/{inode}"
                hop = f"{hop}:{scope}"
            samples.append({"at_ns": at, "kind": "udp", "hop": hop, "instance": f"{pid}/{inode}",
                            "tx_bytes": tx, "rx_bytes": rx, "drops": int(fields[-1])})
        if status:
            for line in status.splitlines():
                if line.startswith("VmRSS:"):
                    samples.append({"at_ns": at, "kind": "relay_rss", "instance": pid,
                                    "rss_kib": int(line.split()[1])})
                    break
        return samples

    def neighbors(self, item):
        label, ns = item
        sample = {"at_ns": time.monotonic_ns(), "kind": "ipv4_neighbors", "namespace": label,
                  "source": "ip -4 -j -s neigh show nud all", "hops": None}
        try:
            text = subprocess.run(("ip", "-n", ns, "-4", "-j", "-s", "neigh", "show", "nud", "all"),
                                  check=True, text=True, capture_output=True, timeout=NEIGHBOR_TIMEOUT).stdout
            entries = json.loads(text)
        except (OSError, subprocess.SubprocessError, ValueError):
            entries = None
        if isinstance(entries, list) and all(isinstance(entry, dict) for entry in entries):
            aliases = self.top.arp_hops[label]
            hops = dict.fromkeys(aliases.values())
            for entry in entries:
                hop = aliases.get((entry.get("dev"), entry.get("dst")))
                if hop is None:
                    continue
                # ip omits state for NUD_NONE and may omit individual numeric attributes.
                state = entry.get("state", [])
                states = state if isinstance(state, list) and all(
                    isinstance(value, str) and value in NEIGHBOR_STATES for value in state) else None
                hops[hop] = {"state": states, **{field: entry[field] if type(entry.get(field)) is int else None
                                               for field in NEIGHBOR_STATS}}
            sample["hops"] = hops
        return sample, self.arp_counters(label, ns)

    def arp_counters(self, label, ns):
        sample = {"at_ns": time.monotonic_ns(), "kind": "ipv4_arp_counters", "namespace": label,
                  "source": ARP_STATS, "status": "unavailable", **dict.fromkeys(ARP_COUNTERS)}
        if label not in self.no_arp_stats:
            # Older kernels only expose a host-wide table in init_net. Never substitute it.
            try:
                result = subprocess.run(
                    ("ip", "netns", "exec", ns, "sh", "-c", 'test -e "$1" || exit 44; exec cat "$1"', "sh", ARP_STATS),
                    text=True, capture_output=True, timeout=NEIGHBOR_TIMEOUT)
            except (OSError, subprocess.SubprocessError, ValueError):
                return sample
            if result.returncode == 44:
                self.no_arp_stats.add(label)
            elif result.returncode == 0:
                lines = result.stdout.splitlines()
                if len(lines) < 2:
                    return sample
                columns = lines[0].split()
                cpu_rows = [line.split() for line in lines[1:]]
                for field in ARP_COUNTERS:
                    if field in columns:
                        column = columns.index(field)
                        try:
                            sample[field] = sum(int(cpu[column], 16) for cpu in cpu_rows)
                        except (IndexError, ValueError):
                            continue
                if sample["unresolved_discards"] is not None:
                    sample["status"] = "ok"
                elif "unresolved_discards" not in columns:
                    sample["status"] = "unsupported"
                return sample
        if label in self.no_arp_stats:
            sample["status"] = "unsupported"
        return sample

    def run(self):
        try:
            with self.output.open("w", encoding="utf-8") as sink, ThreadPoolExecutor(max_workers=8) as pool:
                while not self.stop.is_set():
                    at = time.monotonic()
                    for group in (*pool.map(self.qdiscs, self.top.ns.items()),
                                  *map(self.sockets, self.processes.copy().items())):
                        for sample in group:
                            sink.write(json.dumps(sample, separators=(",", ":")) + "\n")
                    for group in pool.map(self.neighbors, self.top.ns.items()):
                        for sample in group:
                            sink.write(json.dumps(sample, separators=(",", ":")) + "\n")
                    self.stop.wait(max(0, 0.5 - (time.monotonic() - at)))
        except Exception as exc:
            self.error = exc


def summarize_queues(path, count):
    queues = {}
    rss = []
    with path.open(encoding="utf-8") as source:
        for line in source:
            sample = json.loads(line)
            if sample["kind"] == "relay_rss":
                rss.append(sample)
                continue
            if sample["kind"] not in ("qdisc", "udp"):
                continue
            key = sample["hop"]
            q = queues.setdefault(key, {"samples": 0, "peak": {}, "drops_by_instance": {}})
            q["samples"] += 1
            fields = ("packets", "bytes", "tx_bytes", "rx_bytes", "sent_packets", "overlimits", "requeues")
            for field in fields:
                if field in sample:
                    q["peak"][field] = max(q["peak"].get(field, 0), sample[field])
            instance = str(sample.get("instance", "qdisc"))
            before = q["drops_by_instance"].get(instance, 0)
            if sample["drops"] < before:
                raise RuntimeError(f"queue reset unaccounted for: {key}")
            q["drops_by_instance"][instance] = sample["drops"]
    expected = {f"relay:{PORT}"}
    for p in range(1, count + 1):
        expected.update((f"p{p}:{PLAYER_PORT_BASE + p}", f"relay/p{p}", f"p{p}/eth0"))
    if not expected.issubset(queues) or not rss:
        raise RuntimeError(f"missing queue/RSS observations: {sorted(expected - queues.keys())}")
    for q in queues.values():
        q["observed_drops"] = sum(q["drops_by_instance"].values())
    return {"hops": queues, "relay_rss_kib": {"first": rss[0]["rss_kib"], "last": rss[-1]["rss_kib"],
                                               "max": max(x["rss_kib"] for x in rss), "samples": len(rss)}}


def summarize_load(output, players, start, stop, recovered, mode, slow_peer, activated, reactivated, issues=None):
    tx, rx = {}, defaultdict(list)
    lifecycle = defaultdict(dict)
    refusals = defaultdict(Counter)
    core_stats = {}
    rejected = Counter()
    for player in players:
        with (output / f"p{player}.log").open(encoding="utf-8") as source:
            for line in source:
                words = line.split()
                kind = words[0]
                if kind in {"tx", "rx", "late"}:
                    _, ns, channel, seq, size, rest = words
                    key = channel, int(seq), player if kind == "tx" else int(rest)
                    if kind == "tx":
                        if key in tx:
                            raise RuntimeError("duplicate application send identity")
                        tx[key] = (int(ns), int(size), rest)
                        refusals[player][rest] += 1
                    elif kind == "rx":
                        rx[key].append((player, int(ns), int(size)))
                    else:
                        rejected[channel] += 1
                elif kind in {"join", "ready", "down"}:
                    _, ns, generation = words
                    lifecycle[player][kind, int(generation)] = int(ns)
                elif kind == "stats":
                    fields = ("datagrams_in", "datagrams_out", "retransmits", "replayed", "refused",
                              "unknown_channel", "handshake_dropped", "application_unverified")
                    core_stats[player] = dict(zip(fields, map(int, words[1:]), strict=True))
    if len(core_stats) != len(players) or not tx or not rx:
        raise RuntimeError("incomplete client receipts")
    # Delay variation follows sender sequence within each directed channel stream.
    # Cohorts separate traffic involving the slow-link position.
    streams = defaultdict(list)
    attempted = Counter()
    for (channel, seq, sender), (at, _size, status) in tx.items():
        if not start <= at < stop:
            raise RuntimeError("application transmit outside selected interval")
        window = min(5, 6 * (at - start) // (stop - start))
        for dest in players:
            if dest != sender:
                attempted[channel, sender, dest, window, "offered"] += 1
                if status == "ok":
                    attempted[channel, sender, dest, window, "queued"] += 1
    for key, deliveries in rx.items():
        if key not in tx:
            raise RuntimeError("delivery without matching application send")
        sent, size, status = tx[key]
        channel, seq, sender = key
        seen = set()
        for dest, at, received_size in deliveries:
            if at < sent or dest == sender or received_size != size or status != "ok" or dest in seen:
                raise RuntimeError("mismatched, impossible or duplicate application delivery")
            seen.add(dest)
            if at > stop + 3 * NS:
                rejected[f"{channel}_after_drain"] += 1
                continue
            window = min(5, 6 * (sent - start) // (stop - start))
            streams[channel, sender, dest].append((seq, at - sent, window))
    def summarize(cohort, channel):
        latency, differences, jitter = [], [], []
        lat_windows = [[] for _ in range(6)]
        n_queued, n_offered = 0, 0
        for sender in players:
            for dest in players:
                if sender == dest:
                    continue
                category = "to_slow" if dest == slow_peer else "from_slow" if sender == slow_peer else "other_to_other"
                if category != cohort:
                    continue
                for window in range(6):
                    n_queued += attempted[channel, sender, dest, window, "queued"]
                    n_offered += attempted[channel, sender, dest, window, "offered"]
                previous = None
                estimate = 0.0
                stream = sorted(streams[channel, sender, dest])
                for _seq, transit, window in stream:
                    latency.append(transit)
                    lat_windows[window].append(transit)
                    if previous is not None:
                        difference = abs(transit - previous)
                        differences.append(difference)
                        estimate += (difference - estimate) / 16
                    previous = transit
                if len(stream) > 1:
                    jitter.append(estimate)
        return {"delivery_ms": distribution(latency, 1e6), "delivery_time_slices_ms": [distribution(x, 1e6) for x in lat_windows],
                "send_order_ewma_stream_jitter_ms": distribution(jitter, 1e6),
                "ipdv_abs_ms": distribution(differences, 1e6),
                "deliveries": len(latency), "queued_recipient_copies": n_queued, "offered_recipient_copies": n_offered,
                "unconfirmed_queued_copies": n_queued - len(latency),
                "delivery_ratio": len(latency) / n_offered if n_offered else None,
                "queued_delivery_ratio": len(latency) / n_queued if n_queued else None}
    deliveries = {cohort: {ch: summarize(cohort, ch) for ch in ("pose", "chat")}
                  for cohort in ("other_to_other", "to_slow", "from_slow")}
    if any(not deliveries["other_to_other"][ch]["deliveries"] for ch in ("pose", "chat")):
        if issues is None:
            raise RuntimeError("no verified pose/chat forwarded between unaffected players")
        issues.append("no_verified_unaffected_pose_or_chat")
    initial = {p: (lifecycle[p]["ready", 1] - activated[p]) / 1e6 for p in players}
    core_initial = {p: (lifecycle[p]["ready", 1] - lifecycle[p]["join", 1]) / 1e6 for p in players}
    durations = {}
    for p, restore in recovered.items():
        events = lifecycle[p]
        if not events["down", 1] <= restore <= events["join", 2] <= events["ready", 2]:
            raise RuntimeError("reconnect did not follow observed loss and restored path")
        if not any(s == p and any(r >= events["ready", 2] for _, r, _ in deliveries)
                   for (_, _, s), deliveries in rx.items()):
            raise RuntimeError(f"no outbound application delivery from recovered p{p}")
        durations[p] = {"restore_to_ready_ms": (events["ready", 2] - restore) / 1e6,
                        "join_to_ready_ms": (events["ready", 2] - reactivated[p]) / 1e6,
                        "core_join_to_ready_ms": (events["ready", 2] - events["join", 2]) / 1e6}
    if mode == "clean" and any((deliveries["other_to_other"][ch]["delivery_ratio"] or 0) < 0.95 for ch in ("pose", "chat")):
        if issues is None:
            raise RuntimeError("clean control delivered fewer than 95% of unaffected offered copies")
        issues.append("clean_unaffected_delivery_below_95_percent")
    return {"join_per_player_ms": initial, "join_ms": distribution(initial.values()), "reconnect_per_player": durations,
            "core_join_ms": distribution(core_initial.values()),
            "cohorts": deliveries, "send_outcomes": refusals, "application_old_pose_or_chat_rate_refusals": rejected,
            "core_client_counters": core_stats}


def duration(profile):
    return {"slow": 120, "outage": 55, "restart": 35}.get(profile, 24)


def run_case(args, output, profile, variant, seconds, candidate_factory=None, issues=None):
    output.mkdir()
    uid, gid = int(os.environ["SUDO_UID"]), int(os.environ["SUDO_GID"])
    with tempfile.TemporaryDirectory(prefix="sco-relay-lab-") as work, ExitStack() as stack:
        scratch = Path(work)
        topology = Topology(args.players, profile, stack, uid, gid)
        if variant == "wireguard" and not topology.wireguard(scratch):
            return {"status": "not_assessed", "reason": "runner kernel cannot create a WireGuard interface"}
        key = secrets.token_urlsafe(36)
        scratch.chmod(0o711)
        config = scratch / "relay.conf"
        passfile = scratch / "pass"
        config.write_text(f"passphrase = {key}\nmax_players = {args.players}\nport = {PORT}\nstats_interval_ms = 1000\n",
                          encoding="ascii")
        passfile.write_text(key + "\n", encoding="ascii")
        for path in (config, passfile):
            path.chmod(0o400)
            os.chown(path, uid, gid)
        execution_exits = {}
        candidate = None if variant != "candidate" else candidate_factory(args, topology, scratch, passfile, output, stack)
        with Observations(topology, output) as observed:
            def relay(epoch):
                # The diagnostic artifact must not contain the relay's startup path.
                spec = str(config) if issues is None else config.name
                command = (args.relay, "--loopback", spec) if candidate else (args.relay, spec)
                child = Child(topology, topology.relay, f"relay-{epoch}", output, stack, *command,
                              cwd=None if issues is None else scratch)
                observed.processes["relay"] = child.proc.pid
                wait_until(lambda: child.has("listening"), 10, f"relay epoch {epoch}")
                return child

            server = relay(1)
            if candidate:
                candidate.start_gateway(observed)
            players = {}
            for p, ns in topology.players.items():
                address, port = ("127.0.0.1", candidate.port(p)) if candidate else (topology.endpoints[p], PORT)
                players[p] = Child(topology, ns, f"p{p}", output, stack, args.player, str(p), address,
                                   str(port), str(passfile), commands=True)
                observed.processes[f"p{p}"] = players[p].proc.pid
            wait_until(lambda: all(child.has("bound", PLAYER_PORT_BASE + p) for p, child in players.items()), 8, "player sockets")
            activated = {}
            for p, child in players.items():
                activated[p] = time.monotonic_ns()
                if candidate:
                    candidate.start_player(p, 1, observed)
                else:
                    child.send("join")
            if candidate:
                candidate.advance(players)
            wait_until(lambda: all(p.has("ready", 1) for p in players.values()), 25, "initial compatible joins")
            wg_handshakes = topology.wireguard_handshakes() if variant == "wireguard" else None
            if wg_handshakes is not None and wg_handshakes != args.players:
                raise RuntimeError("not all sessions traversed WireGuard")
            # Allow a full plugin announcement period for all peers to learn each other's roles.
            start = time.monotonic_ns() + 4 * NS
            stop = start + seconds * NS
            for child in players.values():
                child.send(f"load {start} {stop}")
            last = args.players
            recovered, faults = {}, []
            if profile == "outage":
                until_ns(start + 5 * NS)
                faults.append({"event": "egresses_drop_all", "player": last, "at_ns": time.monotonic_ns()})
                topology.outage(last, True)
                wait_until(lambda: players[last].has("down", 1), 36, "native idle timeout on the isolated link")
                if candidate_factory:  # Same fixed blackout on both paths in a paired run.
                    until_ns(start + 45 * NS)
                topology.outage(last, False)
                restore = time.monotonic_ns()
                faults.append({"event": "egresses_restored", "player": last, "at_ns": restore})
                recovered[last] = restore
            elif profile == "restart":
                until_ns(start + 5 * NS)
                faults.append({"event": "relay_sigterm", "at_ns": time.monotonic_ns()})
                server.stop_relay()
                execution_exits["relay-1"] = server.proc.returncode
                wait_until(lambda: all(p.has("down", 1) for p in players.values()), 32, "native relay disconnect")
                time.sleep(1)
                server = relay(2)
                restore = time.monotonic_ns()
                faults.append({"event": "relay_ready", "at_ns": restore})
                recovered.update(dict.fromkeys(players, restore))
            reactivated = {}
            for p in recovered:
                reactivated[p] = time.monotonic_ns()
                if candidate and profile == "outage":
                    candidate.start_player(p, 2, observed)
                else:
                    players[p].send("join")
            if candidate and profile == "outage":
                candidate.advance({p: players[p] for p in recovered})
            if recovered:
                wait_until(lambda: all(players[p].has("ready", 2) for p in recovered), 20, "reconnect after restore")
            until_ns(stop + 3 * NS)  # Drain for a fixed window; later deliveries count as unconfirmed.
            if candidate:
                # Leave Core while its loopback UDP port is still bound. Closing it before the
                # helper would create ICMP/hand-off failures after the measurement had ended.
                for child in players.values():
                    child.send("leave")
                wait_until(lambda: all(child.has("left", 0) for child in players.values()), 5, "Core Leave")
                time.sleep(0.1)
                candidate_stats = candidate.stop(execution_exits)
            else:
                candidate_stats = None
            for child in players.values():
                child.send("quit")
            for p, child in players.items():
                code = child.proc.wait(timeout=5)
                execution_exits[f"p{p}"] = code
                if code != 0:
                    raise RuntimeError(f"p{p} exited {code}")
            server.stop_relay()
            execution_exits["relay-2" if profile == "restart" else "relay-1"] = server.proc.returncode
    workload = summarize_load(output, players, start, stop, recovered, profile, last, activated, reactivated, issues)
    queues = summarize_queues(output / "observations.jsonl", args.players)
    if profile == "slow" and queues["hops"][f"relay/p{last}"]["peak"]["packets"] == 0:
        if issues is None:
            raise RuntimeError("no sampled occupancy on the slow receive link")
        issues.append("missing_slow_link_occupancy")
    return {"status": "measured", "profile": profile, "transport": variant, "players": args.players,
            "slow_cohort_player": last, "wireguard_handshakes": wg_handshakes, "egress_netem": topology.options,
            "load_start_ns": start, "load_stop_ns": stop, "faults": faults, "exit_codes": execution_exits,
            "workload": workload, "queue_observations": queues, "candidate": candidate_stats}


def digest(path):
    with open(path, "rb") as source:
        return hashlib.file_digest(source, "sha256").hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--relay", type=lambda p: str(Path(p).resolve()), required=True)
    parser.add_argument("--player", type=lambda p: str(Path(p).resolve()), required=True)
    parser.add_argument("--players", type=int, choices=COUNTS, required=True)
    parser.add_argument("--profile", choices=PROFILES, required=True)
    parser.add_argument("--head", required=True)
    parser.add_argument("--core", required=True)
    parser.add_argument("--runner", required=True, help="hosted runner/run identity")
    parser.add_argument("--out", type=Path, required=True, help="new output directory")
    parser.add_argument("--wireguard", action="store_true", help="also measure the isolated WireGuard variant after direct UDP")
    args = parser.parse_args()
    if os.geteuid() or int(os.environ.get("SUDO_UID", "0")) <= 0 or int(os.environ.get("SUDO_GID", "0")) <= 0:
        parser.error("run with sudo from an unprivileged user on a disposable Linux runner")
    args.out.mkdir()
    receipt = {"schema": 1, "head": args.head, "core": args.core, "runner": args.runner,
               "kernel": os.uname().release, "tc": checked("tc", "-V").strip(),
               "relay_sha256": digest(args.relay), "player_sha256": digest(args.player),
               "rules": ["isolated dual-direction veth; no default route or external peers", "not run in game"],
               "gaps": ["stock Core has no per-link internal queue high-water/drop counters; proposed telemetry follow-up",
                        "qdisc/socket backlog maxima are sampled lower bounds; UDP drops cover observed socket lifetimes",
                        "single hosted kernel/clock; not independent machines or WAN evidence; netem randomness unseeded"],
               "runs": []}
    path = args.out / "receipt.json"
    try:
        variants = ("direct", "wireguard") if args.wireguard else ("direct",)
        for variant in variants:
            if args.profile == "slow":
                control = run_case(args, args.out / f"{variant}-slow-control", "clean", variant, duration("slow"))
                receipt["runs"].append(control)
                if control["status"] != "measured":
                    continue
            result = run_case(args, args.out / f"{variant}-{args.profile}", args.profile, variant, duration(args.profile))
            receipt["runs"].append(result)
            if args.profile == "slow":
                selected = "other_to_other"
                result["slow_peer_delta_vs_matched_clean"] = delta(control, result, selected)
            print(json.dumps({"variant": variant, "status": result["status"], "profile": args.profile, "players": args.players}), flush=True)
    except (RuntimeError, OSError, subprocess.SubprocessError, ValueError, KeyError) as exc:
        receipt["failure"] = str(exc)
        raise
    finally:
        path.write_text(json.dumps(receipt, indent=2) + "\n", encoding="utf-8")


def delta(control, slow, cohort):
    reference = control["workload"]["cohorts"][cohort]
    impaired = slow["workload"]["cohorts"][cohort]
    return {ch: {"p99_ms": impaired[ch]["delivery_ms"]["p99"] - reference[ch]["delivery_ms"]["p99"],
                 "delivery_ratio": impaired[ch]["delivery_ratio"] - reference[ch]["delivery_ratio"]}
            for ch in ("pose", "chat")}


if __name__ == "__main__":
    main()
