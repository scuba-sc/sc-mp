#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Cross-platform process fixture. Every socket, including the relay, is loopback-only."""

from contextlib import ExitStack, closing
import hashlib
import json
import os
from pathlib import Path
import re
import secrets
import socket
import subprocess
import sys
import tempfile
import threading
import time


LOOPBACK = "127.0.0.1"
RELAY_GENERATION = 2
STAT_KEYS = (
    "rx_datagrams", "tx_datagrams", "drop_full", "drop_expired", "drop_invalid",
    "drop_transport", "queue_high_water_datagrams", "queue_high_water_bytes",
)


class FixtureError(Exception):
    pass


def require(condition, description):
    if not condition:
        raise FixtureError(description)


def udp():
    sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    try:
        if os.name == "nt":
            sock.setsockopt(socket.SOL_SOCKET, socket.SO_EXCLUSIVEADDRUSE, 1)
        sock.bind((LOOPBACK, 0))
        return sock
    except OSError:
        sock.close()
        raise


def endpoint(port):
    return f"{LOOPBACK}:{port}"


def reserved_file(path, text):
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    with os.fdopen(fd, "w", encoding="utf-8", newline="\n") as file:
        file.write(text)
    return path


def json_file(path, data):
    return reserved_file(path, json.dumps(data, separators=(",", ":")))


class Child:
    def __init__(self, label, argv, *, stream="stderr", relay=False):
        self.label = label
        self.lines = []
        self.changed = threading.Condition()
        self.eof = False
        self.error = None
        self.relay = relay
        self.events = []
        self.process = subprocess.Popen(
            argv, stdin=subprocess.PIPE if stream == "stdout" else subprocess.DEVNULL,
            stdout=subprocess.PIPE if stream == "stdout" else subprocess.DEVNULL,
            stderr=subprocess.PIPE if stream == "stderr" else subprocess.DEVNULL,
            encoding="utf-8", errors="replace",
        )
        self.output = getattr(self.process, stream)
        self.reader = threading.Thread(target=self._read, daemon=True)
        self.reader.start()

    def _read(self):
        try:
            for line in self.output:
                with self.changed:
                    self.lines.append(line)
                    if not self.relay:
                        try:
                            event = json.loads(line)
                            if not isinstance(event, dict) or not isinstance(event.get("event"), str):
                                raise ValueError
                            if self.output is self.process.stderr and (type(event.get("v")) is not int or event["v"] != 1):
                                raise ValueError
                        except ValueError:
                            self.error = "invalid status line"
                            self.changed.notify_all()
                            return
                        if event["event"] == "fixture_error":
                            self.error = "Core stand-in rejected fixture command"
                        self.events.append(event)
                    elif "session is up" in line:
                        self.events.append({"event": "relay_ready"})
                    if len(self.lines) > 8192:
                        self.error = "status output exceeded the fixture bound"
                        self.changed.notify_all()
                        return
                    self.changed.notify_all()
        finally:
            with self.changed:
                self.eof = True
                self.changed.notify_all()

    def __enter__(self):
        return self

    def __exit__(self, *_):
        if self.process.stdin is not None:
            self.process.stdin.close()  # The stand-in cleanly leaves and exits on EOF.
        if self.process.poll() is None:
            if self.process.stdin is None:
                self.process.terminate()
            try:
                self.process.wait(timeout=2)
            except subprocess.TimeoutExpired:
                self.process.kill()
                self.process.wait(timeout=2)
        self.reader.join(timeout=2)
        self.output.close()

    def mark(self):
        with self.changed:
            return len(self.events)

    def send(self, command):
        self.process.stdin.write(command + "\n")
        self.process.stdin.flush()

    def _look(self, kind, seconds, since, predicate, optional):
        until = time.monotonic() + seconds
        with self.changed:
            while True:
                if self.error:
                    raise FixtureError(f"{self.label}: {self.error}")
                for event in self.events[since:]:
                    if event["event"] == kind and predicate(event):
                        return event
                since = len(self.events)
                remaining = until - time.monotonic()
                if remaining <= 0 or self.eof:
                    if optional and not self.eof:
                        return None
                    raise FixtureError(f"{self.label}: did not observe {kind}")
                self.changed.wait(remaining)

    def event(self, kind, seconds=8, since=0, **fields):
        return self._look(kind, seconds, since, lambda event: all(event.get(k) == v for k, v in fields.items()), False)

    def none(self, kind, seconds, since=0, **fields):
        event = self._look(kind, seconds, since, lambda item: all(item.get(k) == v for k, v in fields.items()), True)
        require(event is None, f"{self.label}: unexpected {kind}")

    def failure(self, reason, seconds=8, since=0):
        event = self._look("failure", seconds, since, lambda item: item.get("reason") == reason, False)
        require(isinstance(event.get("message"), str) and 0 < len(event["message"]) <= 256,
                f"{self.label}: missing bounded failure message")

    def terminal(self, reason, seconds=8, since=0):
        deadline = time.monotonic() + seconds
        self.failure(reason, seconds, since)
        require(self.process.wait(timeout=max(0, deadline - time.monotonic())) != 0,
                f"{self.label}: refusal exited successfully")
        self.reader.join(timeout=2)
        with self.changed:
            require(not self.error, f"{self.label}: invalid terminal status")
            reasons = [item.get("reason") for item in self.events[since:] if item["event"] == "failure"]
            require(reasons and reasons[-1] == reason, f"{self.label}: wrong terminal failure")

    def counters(self, stage):
        event = self._look("counters", 8, 0, lambda item: item.get("stage") == stage and item.get("tx_datagrams", 0) > 0, False)
        require(all(type(event.get(key)) is int and event[key] >= 0 for key in STAT_KEYS),
                f"{self.label}: invalid {stage} counters")
        require(event["rx_datagrams"] >= event["tx_datagrams"], f"{self.label}: counter accounting lost samples")


class Gate:
    """Drop encrypted UDP in both directions without reassigning either visible port."""

    def __init__(self, target_port):
        self.sock = udp()
        self.port = self.sock.getsockname()[1]
        self.sock.settimeout(0.1)
        self.target = (LOOPBACK, target_port)
        self.paused = threading.Event()
        self.dropped = threading.Event()
        self.stop = threading.Event()
        self.error = False
        self.thread = threading.Thread(target=self._forward, daemon=True)
        self.thread.start()

    def _forward(self):
        client = None
        while not self.stop.is_set():
            try:
                data, source = self.sock.recvfrom(65535)
                if self.paused.is_set():
                    self.dropped.set()
                elif source == self.target:
                    if client is not None:
                        self.sock.sendto(data, client)
                elif source[0] == LOOPBACK:
                    client = source
                    self.sock.sendto(data, self.target)
            except TimeoutError:
                continue
            except OSError:
                if not self.stop.is_set():
                    self.error = True
                return

    def __enter__(self):
        return self

    def __exit__(self, *_):
        self.stop.set()
        self.thread.join(timeout=2)
        self.sock.close()

    def block(self):
        self.dropped.clear()
        self.paused.set()

    def restore(self):
        require(self.dropped.is_set() and not self.error, "loss gate did not actually drop transport traffic")
        self.paused.clear()


class Fixture:
    def __init__(self, root, relay, core, link, probe):
        self.root, self.relay, self.core, self.link, self.probe = root, relay, core, link, probe
        self.passphrase = secrets.token_hex(24)
        self.key = secrets.token_hex(32)
        self.until = int(time.time()) + 300
        self.tokens = {name: secrets.token_hex(32) for name in ("alice", "bob", "spare", "expired")}
        self.tokens_path = root / "tokens.json"
        self.records = [dict(id=f"fixture-{name}", sha256=hashlib.sha256(bytes.fromhex(token)).hexdigest(),
                             expires_unix=1 if name == "expired" else self.until)
                        for name, token in self.tokens.items()]
        json_file(self.tokens_path, self.records)
        reserved_file(root / "relay-passphrase", self.passphrase)
        reserved_file(root / "audit-key", self.key)
        result = subprocess.run([probe, "identity", root], capture_output=True, text=True, timeout=8, check=False)
        self.pin = result.stdout.strip()
        require(result.returncode == 0 and re.fullmatch(r"[0-9a-f]{64}", self.pin), "fixture identity generation failed")
        if os.name != "nt":
            (root / "private-key.pem").chmod(0o600)
        self.monitored = []

    def gateway_config(self, label, relay, audit):
        return json_file(self.root / f"{label}.json", dict(
            listen=endpoint(0), relay=relay, certificate="certificate.pem", private_key="private-key.pem",
            relay_passphrase_file="relay-passphrase", tokens_file="tokens.json", audit_log=audit, audit_key_file="audit-key",
            max_players=2,
        ))

    def gateway(self, label, config):
        child = Child(label, [self.link, "gateway", "--config", config])
        self.monitored.append(child)
        return child

    def invite(self, label, port, name="spare", **changes):
        invite = dict(gateway=endpoint(port), server_name="route-b.test", spki_sha256=self.pin,
                      token=self.tokens[name], expires_unix=self.until)
        invite.update(changes)
        return json_file(self.root / f"{label}.invite", invite)

    def player(self, label, invite, peer_port, port=0):
        child = Child(label, [self.link, "player", "--invite-file", invite,
                              "--local-port", str(port), "--local-peer-port", str(peer_port)])
        self.monitored.append(child)
        return child

    def core_peer(self, label):
        return Child(label, [self.core], stream="stdout")

    def join(self, peer, port):
        peer.send(f"join {port} {self.passphrase}")

    def refuse_player(self, label, invite, peer_port, reason, port=0):
        with self.player(label, invite, peer_port, port) as player:
            player.terminal(reason)
            require(not any(item["event"] == "ready" for item in player.events), f"{label}: refusal also authorized tunnel")

    def port(self, process, event="listening"):
        port = process.event(event).get("port")
        require(type(port) is int and 0 < port <= 65535, f"{process.label}: invalid bound port")
        return port

    def secrets_absent(self, data):
        prohibited = [self.passphrase, self.key, self.pin, *self.tokens.values(), "127.0.0.1:", "route-b-fixture-chat-"]
        prohibited.extend(item["sha256"] for item in self.records)
        normalized = data.lower()
        require(not any(value in normalized for value in prohibited), "credentials, endpoints or payload escaped redaction")


def roster(peer, ids, since=0):
    event = peer._look("roster", 8, since, lambda value: [item[0] for item in value.get("players", [])] == ids, False)
    entries = event["players"]
    require(all(len(item) == 3 and item[0] > 1 and item[1] >= 0 and item[2] > 0 for item in entries),
            "authenticated roster has invalid peer, slot or generation")
    require(len({entry[1] for entry in entries}) == len(entries), "authenticated roster has duplicate slots")
    return entries


def exchange(alice, bob, alice_id, bob_id, marker):
    alice.send(f"chat {marker}")
    bob.send(f"chat {marker + 1}")
    bob.event("chat", **{"from": alice_id, "marker": marker})
    alice.event("chat", **{"from": bob_id, "marker": marker + 1})
    # Pose is intentionally unreliable. A bounded retry uses a fresh application sequence each time.
    for sender, receiver, origin, base in [(alice, bob, alice_id, marker + 10), (bob, alice, bob_id, marker + 20)]:
        for seq in range(base, base + 5):
            sender.send(f"pose {seq}")
            event = receiver._look("pose", 0.25, 0, lambda item: item.get("from") == origin and item.get("marker") == seq, True)
            if event is not None:
                break
        else:
            raise FixtureError(f"{receiver.label}: max-size plugin-wire pose did not arrive")


def admission_negatives(lab, gateway_port):
    with closing(udp()) as local, closing(udp()) as silent:
        source, unused = local.getsockname()[1], silent.getsockname()[1]
        for label, port, reason, changes in [
            ("malformed", gateway_port, "invite_invalid", {"token": "not-hex"}),
            ("unknown", gateway_port, "invite_invalid", {"token": secrets.token_hex(32)}),
            ("expired-invite", gateway_port, "invite_expired", {"expires_unix": 1}),
            ("expired-verifier", gateway_port, "invite_expired", {"name": "expired"}),
            ("wrong-pin", gateway_port, "server_key_mismatch", {"spki_sha256": "00" * 32}),
            ("silent-gateway", unused, "server_unreachable", {}),
        ]:
            lab.refuse_player(label, lab.invite(label, port, **changes), source, reason)
        occupied = lab.invite("occupied", gateway_port)
        lab.refuse_player("occupied", occupied, source, "local_port_in_use", unused)
        version = lab.invite("version", gateway_port)
        result = subprocess.run([lab.probe, "incompatible", lab.root, version], capture_output=True, timeout=10, check=False)
        require(result.returncode == 0, "gateway did not explicitly refuse incompatible control coordinates")

        config = lab.gateway_config("non-loopback", "192.0.2.1:5000", "invalid-audit.ndjson")
        with lab.gateway("non-loopback relay", config) as bad:
            bad.terminal("configuration")
            require(not any(item["event"] == "listening" for item in bad.events), "gateway listened with an out-of-scope relay")

        config = lab.gateway_config("silent-relay", endpoint(unused), "silent-audit.ndjson")
        with lab.gateway("silent relay gateway", config) as gateway, lab.core_peer("silent relay Core") as peer:
            invite = lab.invite("silent-relay", lab.port(gateway))
            with lab.player("silent relay player", invite, lab.port(peer, "bound")) as player:
                port = lab.port(player)
                player.event("ready", resumed=False)  # Authorization is not an upstream health assertion.
                lab.join(peer, port)
                player.terminal("relay_down")
                require(not any(item["event"] == "joined" for item in peer.events), "Core joined a silent relay")
    print("Route B: admission, version, relay health and loopback scope refusals observed", flush=True)


def reconnect_and_expire(lab, gateway_port):
    with ExitStack() as stack:
        gate = stack.enter_context(Gate(gateway_port))
        alice = stack.enter_context(lab.core_peer("Core alice"))
        bob = stack.enter_context(lab.core_peer("Core bob"))
        alice_invite = lab.invite("alice", gate.port, "alice")
        bob_invite = lab.invite("bob", gateway_port, "bob")
        player = stack.enter_context(lab.player("player alice", alice_invite, lab.port(alice, "bound")))
        alice_port = lab.port(player)
        player.event("ready", resumed=False)

        # The expected Core endpoint is quiet. A different actual endpoint knows the relay
        # passphrase and tries the exact helper port; check even ingress is not forwarded.
        with lab.core_peer("wrong local source") as rogue:
            lab.port(rogue, "bound")
            lab.join(rogue, alice_port)
            rogue.none("joined", 1.5)
            counters = player.event("counters", since=player.mark(), stage="udp_to_quic")
            require(counters["rx_datagrams"] == 0, "helper received Core traffic from the wrong UDP source")
        lab.join(alice, alice_port)
        alice_id = alice.event("joined")["peer"]
        alice.event("relay_role", generation=RELAY_GENERATION)
        roster(alice, [alice_id])

        with closing(udp()) as duplicate_source:
            duplicate = lab.invite("duplicate", gateway_port, "alice")
            lab.refuse_player("duplicate without resume proof", duplicate, duplicate_source.getsockname()[1],
                              "handoff_refused")

        bob_player = stack.enter_context(lab.player("player bob", bob_invite, lab.port(bob, "bound")))
        bob_port = lab.port(bob_player)
        bob_player.event("ready", resumed=False)
        lab.join(bob, bob_port)
        bob_id = bob.event("joined")["peer"]
        bob.event("relay_role", generation=RELAY_GENERATION)
        require(alice_id != bob_id, "Core peers do not have distinct identities")
        ids = sorted([alice_id, bob_id])
        original = roster(alice, ids)
        require(roster(bob, ids) == original, "Core peers disagree on authenticated roster")
        exchange(alice, bob, alice_id, bob_id, 100)
        with closing(udp()) as extra_source:
            full = lab.invite("full", gateway_port)
            lab.refuse_player("full", full, extra_source.getsockname()[1], "server_full")
        print("Route B: authenticated generation and roster; reliable chat and max-size pose both directions", flush=True)

        # Blackhole actual 127.0.0.1 traffic until QUIC times out; then restore it within the lease.
        checkpoint, core_checkpoint = player.mark(), alice.mark()
        began = time.monotonic()
        gate.block()
        player.failure("network_lost", since=checkpoint)
        gate.restore()
        player.event("ready", since=checkpoint, resumed=True)
        require(time.monotonic() - began < 15, "resume did not stay inside the 15-second lease")
        exchange(alice, bob, alice_id, bob_id, 200)
        fresh = alice.mark()
        alice.event("relay_role", since=fresh, generation=RELAY_GENERATION)
        require(roster(alice, ids, since=fresh) == original, "resumed Core roster changed peer, slot or generation")
        alice.send("inspect")
        alice.event("identity", since=fresh, peer=alice_id)
        require(not any(item["event"] in ("joined", "session_down") for item in alice.events[core_checkpoint:]),
                "Core rejoined or lost its session during transport resume")
        for direction in ("udp_to_quic", "quic_to_udp"):
            player.counters(direction)

        bob_cutoff = bob_player.mark()
        new_records = [item for item in lab.records if item["id"] != "fixture-bob"]
        replacement = json_file(lab.root / "tokens.replacement", new_records)
        os.replace(replacement, lab.tokens_path)
        bob_player.terminal("invite_revoked", since=bob_cutoff)
        # A new admission after removal sees an unknown verifier, not the live-tunnel revocation notice.
        lab.refuse_player("revoked Bob", bob_invite, lab.port(bob, "bound"), "invite_invalid")
        print("Route B: restored the same Core peer/seat and observed live and fresh revocation", flush=True)

        # This time never restore before the lease ends. Status may report a transient loss first;
        # the still-running original helper must exit rather than silently perform a new Join.
        checkpoint = player.mark()
        began = time.monotonic()
        gate.block()
        player.terminal("network_lost", 23, checkpoint)
        require(time.monotonic() - began < 23, "transport loss exceeded bounded reconnect window")
        gate.restore()
        require(not any(item["event"] == "ready" for item in player.events[checkpoint:]), "expired loss silently authorized a tunnel")
        print("Route B: persistent loss terminated the helper without a fresh Join", flush=True)


def audit_integrity(lab, relay_port):
    original = (lab.root / "gateway-audit.ndjson").read_text(encoding="utf-8")
    lab.secrets_absent(original)
    records = [json.loads(line) for line in original.splitlines()]
    details = [item["details"] for item in records]
    require([item["seq"] for item in details] == list(range(1, len(details) + 1)), "gateway audit sequence is not continuous")
    events = {item["event"] for item in details}
    require({"joined", "refused", "resumed", "revoked"} <= events, "gateway audit omitted a lifecycle event")
    resumed = next(item["subject"] for item in details if item["event"] == "resumed")
    require(resumed and any(item["event"] == "stopped" and item["reason"] == "network_lost"
                            and item["subject"] == resumed for item in details),
            "gateway did not expire the disconnected peer's lease")

    # Prove a valid audit can reopen, then flip only one hash nibble and require fail-closed startup.
    reserved_file(lab.root / "audit-valid.ndjson", original)
    config = lab.gateway_config("valid-audit", endpoint(relay_port), "audit-valid.ndjson")
    with lab.gateway("intact audit", config) as audited:
        lab.port(audited)
    mac = records[0]["mac"]
    records[0]["mac"] = ("1" if mac[0] == "0" else "0") + mac[1:]
    tampered = "".join(json.dumps(record, separators=(",", ":")) + "\n" for record in records)
    reserved_file(lab.root / "audit-tampered.ndjson", tampered)
    config = lab.gateway_config("tampered-audit", endpoint(relay_port), "audit-tampered.ndjson")
    with lab.gateway("tampered audit", config) as audited:
        audited.terminal("configuration")
        require(not any(item["event"] == "listening" for item in audited.events), "gateway admitted traffic with a tampered audit")
    print("Route B: intact audit reopens; wrong MAC refuses startup", flush=True)


def run(relay, core, link, probe):
    with tempfile.TemporaryDirectory(prefix="route-b-fixture-") as temp:
        lab = Fixture(Path(temp), relay, core, link, probe)
        with closing(udp()) as reserved:
            relay_port = reserved.getsockname()[1]
        relay_config = reserved_file(lab.root / "relay.conf", f"passphrase = {lab.passphrase}\n"
                                     f"max_players = 2\nport = {relay_port}\nannounce_interval_ms = 1000\n")
        with Child("stock relay", [relay, "--loopback", relay_config], relay=True) as real_relay:
            real_relay.event("relay_ready")
            config = lab.gateway_config("gateway", endpoint(relay_port), "gateway-audit.ndjson")
            with lab.gateway("gateway", config) as gateway:
                gateway_port = lab.port(gateway)
                admission_negatives(lab, gateway_port)
                reconnect_and_expire(lab, gateway_port)
            require(real_relay.process.poll() is None, "real relay exited early")
            audit_integrity(lab, relay_port)
        for child in lab.monitored:
            lab.secrets_absent("".join(child.lines))


if __name__ == "__main__":
    try:
        run(*(Path(arg).resolve(strict=True) for arg in sys.argv[1:]))
    except FixtureError as failure:
        sys.exit(str(failure))
    except subprocess.TimeoutExpired:
        sys.exit("Route B fixture child exceeded its process deadline")
