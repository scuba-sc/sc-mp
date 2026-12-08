#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Cross-platform process fixture. Every socket, including the relay, is loopback-only."""

from collections import deque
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
HANDOFF_LINE_LIMIT = 1024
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


def read_handoff_line(pipe):
    line = pipe.readline(HANDOFF_LINE_LIMIT + 1)
    if len(line) > HANDOFF_LINE_LIMIT or not line.endswith(b"\n"):
        raise ValueError
    data = json.loads(line.decode("utf-8"))
    if not isinstance(data, dict) or data.keys() != {"v", "local_port", "relay_passphrase"}:
        raise ValueError
    port, passphrase = data["local_port"], data["relay_passphrase"]
    if (type(data["v"]) is not int or data["v"] != 1 or type(port) is not int or not 0 < port <= 65535
            or not isinstance(passphrase, str) or re.fullmatch(r"[!-~]{12,128}", passphrase) is None):
        raise ValueError
    return port, passphrase


class Child:
    def __init__(self, label, argv, *, stream="stderr", relay=False, handoff=False):
        self.label = label
        self.lines = []
        self.changed = threading.Condition()
        self.eof = False
        self.error = None
        self.relay = relay
        self.events = []
        self.process = subprocess.Popen(
            argv, stdin=subprocess.PIPE if stream == "stdout" else subprocess.DEVNULL,
            stdout=subprocess.PIPE if stream == "stdout" or handoff else subprocess.DEVNULL,
            stderr=subprocess.PIPE if stream == "stderr" else subprocess.DEVNULL,
            encoding="utf-8", errors="replace",
        )
        self.output = getattr(self.process, stream)
        self.reader = threading.Thread(target=self._read, daemon=True)
        self.reader.start()
        self.handoff = None
        self.handoff_reader = None
        if handoff:
            self.handoff_reader = threading.Thread(target=self._read_handoff, daemon=True)
            self.handoff_reader.start()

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

    def _read_handoff(self):
        # This inherited pipe carries a credential, not observable status.
        pipe = self.process.stdout.buffer
        try:
            private = read_handoff_line(pipe)
            with self.changed:
                self.handoff = private
                self.changed.notify_all()
            del private
            if pipe.read(1):
                raise ValueError
        except (OSError, ValueError, RecursionError):
            with self.changed:
                self.error = "invalid private handoff output"
                self.changed.notify_all()

    def take_handoff(self):
        with self.changed:
            self.changed.wait_for(lambda: self.handoff is not None or self.error, timeout=8)
            require(self.handoff is not None and not self.error, f"{self.label}: did not receive one valid private handoff")
            private, self.handoff = self.handoff, None
            return private

    def __enter__(self):
        return self

    def __exit__(self, exc_type, *_):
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
        if self.handoff_reader is not None:
            self.handoff_reader.join(timeout=2)
            finished = not self.handoff_reader.is_alive()
            if finished:
                self.process.stdout.close()
            with self.changed:
                self.handoff = None
                if exc_type is None:
                    require(finished and not self.error, f"{self.label}: invalid private handoff output")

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

    def failure(self, reason, seconds=8, since=0, **fields):
        event = self.event("failure", seconds, since, reason=reason, **fields)
        require(isinstance(event.get("message"), str) and 0 < len(event["message"]) <= 256,
                f"{self.label}: missing bounded failure message")
        return event

    def terminal(self, reason, seconds=8, since=0, *, exit_code=1):
        deadline = time.monotonic() + seconds
        terminal = self.failure(reason, seconds, since, retrying=False)
        actual = self.process.wait(timeout=max(0, deadline - time.monotonic()))
        require(actual == exit_code, f"{self.label}: expected exit {exit_code}, got {actual}")
        self.reader.join(timeout=2)
        with self.changed:
            require(self.eof and not self.error, f"{self.label}: invalid terminal status")
            failures = [item for item in self.events[since:] if item["event"] == "failure"]
            require(failures and failures[-1] is terminal, f"{self.label}: wrong terminal failure")
        return terminal

    def counters(self, stage):
        event = self._look("counters", 8, 0, lambda item: item.get("stage") == stage and item.get("tx_datagrams", 0) > 0, False)
        require(all(type(event.get(key)) is int and event[key] >= 0 for key in STAT_KEYS),
                f"{self.label}: invalid {stage} counters")
        require(event["rx_datagrams"] >= event["tx_datagrams"], f"{self.label}: counter accounting lost samples")

    def terminal_counters(self, ready):
        for stage in ("udp_to_quic", "quic_to_udp"):
            self.event("counters", peer=ready["peer"], generation=ready["generation"],
                       terminal=True, stage=stage, direction=stage)


class Gate:
    """Drop encrypted UDP in both directions without reassigning either visible port."""

    def __init__(self, target_port, *, delay=0):
        self.sock = udp()
        self.port = self.sock.getsockname()[1]
        self.sock.settimeout(0.1)
        self.target = (LOOPBACK, target_port)
        self.delay = delay
        self.paused = threading.Event()
        self.dropped = threading.Event()
        self.retried = threading.Event()
        self.stop = threading.Event()
        self.error = False
        self.thread = threading.Thread(target=self._forward, daemon=True)
        self.thread.start()

    def _forward(self):
        client = None
        queued = deque()
        while not self.stop.is_set():
            try:
                if self.delay:
                    while queued and queued[0][0] <= time.monotonic():
                        _, data, destination = queued.popleft()
                        if self.paused.is_set():
                            self.dropped.set()
                        else:
                            self.sock.sendto(data, destination)
                    wait = max(0.001, min(0.1, queued[0][0] - time.monotonic())) if queued else 0.1
                    self.sock.settimeout(wait)
                data, source = self.sock.recvfrom(65535)
                if self.paused.is_set():
                    self.dropped.set()
                    continue
                if source == self.target:
                    if client is None:
                        continue
                    # QUIC v1 Retry is an unencrypted long-header packet (RFC 9000).
                    if len(data) >= 5 and data[0] & 0xf0 == 0xf0 and data[1:5] == b"\0\0\0\1":
                        self.retried.set()
                    destination = client
                elif source[0] == LOOPBACK:
                    client = source
                    destination = self.target
                else:
                    continue
                if self.delay:
                    queued.append((time.monotonic() + self.delay, data, destination))
                else:
                    self.sock.sendto(data, destination)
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

    def gateway_config(self, label, relay, audit, *, listen=None):
        return json_file(self.root / f"{label}.json", dict(
            listen=listen if listen is not None else endpoint(0),
            relay=relay, certificate="certificate.pem", private_key="private-key.pem",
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

    def player(self, label, invite, peer_port, port=0, *, handoff=False):
        argv = [self.link, "player", "--invite-file", invite,
                "--local-port", str(port), "--local-peer-port", str(peer_port)]
        if handoff:
            argv.append("--handoff-stdout")
        child = Child(label, argv, handoff=handoff)
        self.monitored.append(child)
        return child

    def core_peer(self, label):
        child = Child(label, [self.core], stream="stdout")
        self.monitored.append(child)
        return child

    def join(self, peer, port):
        peer.send(f"join {port} {self.passphrase}")

    def join_handoff(self, peer, player, listening_port):
        port, passphrase = player.take_handoff()
        require(port == listening_port, f"{player.label}: private handoff named the wrong local port")
        peer.send(f"join {port} {passphrase}")

    def refuse_player(self, label, invite, peer_port, reason, port=0, *, seconds=8):
        with self.player(label, invite, peer_port, port) as player:
            player.terminal(reason, seconds=seconds)
            require(not any(item["event"] == "ready" for item in player.events), f"{label}: refusal also authorized tunnel")

    def port(self, process, event="listening"):
        port = process.event(event).get("port")
        require(type(port) is int and 0 < port <= 65535, f"{process.label}: invalid bound port")
        return port

    def secrets_absent(self, data):
        prohibited = [self.passphrase, self.key, self.pin, *self.tokens.values(), "127.0.0.1:", "route-b-fixture-chat-"]
        for item in self.records:
            prohibited.extend((item["sha256"], item["id"]))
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


def relay_profile_negative(lab):
    # If the profile check runs after bind, the occupied port yields a different error.
    with closing(udp()) as occupied:
        config = reserved_file(lab.root / "nonstock-relay.conf", f"passphrase = {lab.passphrase}\n"
                               f"max_players = 2\nport = {occupied.getsockname()[1]}\npeer_timeout_ms = 20000\n")
        result = subprocess.run([lab.relay, "--loopback", config], capture_output=True, text=True, timeout=5, check=False)
    require(result.returncode == 1 and not result.stdout and result.stderr.splitlines() == [
        "sco-relay: --loopback requires the stock peer_timeout_ms of 30000"
    ], "relay did not refuse a non-stock loopback peer timeout before bind with a generic diagnostic")
    print("Route B: non-stock loopback relay profile refused before bind", flush=True)


def initial_probe_after_blackout(lab, gateway, gateway_port, label, blackout, rounds):
    with closing(udp()) as core, Gate(gateway_port, delay=0.10) as gate:
        # The pinned dial must leave two round trips for gateway Retry and TLS.
        gate.block()
        invite = lab.invite(label, gate.port)
        with lab.player(label, invite, core.getsockname()[1]) as player:
            require(gate.dropped.wait(2), "initial blackout did not intercept a packet")
            time.sleep(blackout)
            gate.restore()
            player.event("ready", seconds=2, resumed=False)
            require(gate.retried.is_set(), "delayed cold Join did not exercise gateway Retry")
            setup = player.event("join_setup", outcome="ready", dial_rounds=rounds)
            limit_ms = 4000 if rounds == 1 else 10000
            require(int(blackout * 1000) <= setup["dial_ms"] < limit_ms, "delayed pinned dial missed its budget")
            gateway.event("ready", resumed=False)


def admission_negatives(lab, gateway_port):
    with closing(udp()) as local, closing(udp()) as silent:
        source, unused = local.getsockname()[1], silent.getsockname()[1]
        for label, port, reason, changes in [
            ("malformed", gateway_port, "invite_invalid", {"token": "not-hex"}),
            ("unknown", gateway_port, "invite_invalid", {"token": secrets.token_hex(32)}),
            ("expired-invite", gateway_port, "invite_expired", {"expires_unix": 1}),
            ("expired-verifier", gateway_port, "invite_expired", {"name": "expired"}),
            ("wrong-pin", gateway_port, "server_key_mismatch", {"spki_sha256": "00" * 32}),
        ]:
            lab.refuse_player(label, lab.invite(label, port, **changes), source, reason)
        with lab.player("silent gateway", lab.invite("silent-gateway", unused), source) as player:
            player.terminal("server_unreachable", seconds=11)
            setup = player.event("join_setup", outcome="dial_failed", dial_rounds=3)
            require(9_875 <= setup["dial_ms"] <= 10_125, "silent dial did not honor the ten-second setup window")
            require(not any(item["event"] == "ready" for item in player.events), "silent gateway authorized tunnel")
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


def reconnect_and_expire(lab, gateway, gateway_port):
    with ExitStack() as stack:
        gate = stack.enter_context(Gate(gateway_port))
        alice = stack.enter_context(lab.core_peer("Core alice"))
        bob = stack.enter_context(lab.core_peer("Core bob"))
        alice_invite = lab.invite("alice", gate.port, "alice")
        bob_invite = lab.invite("bob", gateway_port, "bob")
        gateway_checkpoint = gateway.mark()
        player = stack.enter_context(lab.player("player alice", alice_invite, lab.port(alice, "bound"), handoff=True))
        alice_port = lab.port(player)
        player.event("ready", resumed=False)
        gateway_peer = gateway.event("ready", since=gateway_checkpoint, resumed=False).get("peer")
        require(type(gateway_peer) is int and gateway_peer > 0, "gateway did not report an authenticated peer")

        # The expected Core endpoint is quiet. A different actual endpoint knows the relay
        # passphrase and tries the exact helper port; check even ingress is not forwarded.
        with lab.core_peer("wrong local source") as rogue:
            lab.port(rogue, "bound")
            lab.join(rogue, alice_port)
            rogue.none("joined", 1.5)
            counters = player.event("counters", since=player.mark(), stage="udp_to_quic")
            require(counters["rx_datagrams"] == 0, "helper received Core traffic from the wrong UDP source")
        lab.join_handoff(alice, player, alice_port)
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
        gateway_checkpoint = gateway.mark()
        began = time.monotonic()
        gate.block()
        player.failure("network_lost", since=checkpoint, retrying=True)
        gate.restore()
        player.event("ready", since=checkpoint, resumed=True)
        gateway.event("ready", since=gateway_checkpoint, peer=gateway_peer, resumed=True)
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
        with lab.player("revoked Bob", bob_invite, lab.port(bob, "bound")) as revoked:
            try:
                refusal = revoked.terminal("invite_invalid")
            except FixtureError:
                require(gateway.process.poll() is None, "gateway exited after the revoked helper disconnected")
                raise
            setups = [row for row in revoked.events if row["event"] == "join_setup"]
            require(len(setups) == 1 and setups[0]["outcome"] == "authorization_failed"
                    and setups[0]["dial_rounds"] == 1, "fresh revocation was not final in the first setup round")
            require([event for event in revoked.events if event["event"] in ("failure", "ready")] == [refusal],
                    "fresh revocation retried, changed its failure, or authorized a tunnel")
        print("Route B: restored the same Core peer/seat and observed live and fresh revocation", flush=True)

        # Restore after the gateway expires this lease, while the helper is still retrying.
        # The gateway clocks from last authenticated activity, the helper from transport loss.
        checkpoint, gateway_checkpoint = player.mark(), gateway.mark()
        gate.block()
        player.failure("network_lost", since=checkpoint, retrying=True)
        gateway.event("lease_expired", seconds=16, since=gateway_checkpoint, peer=gateway_peer)
        refusal_checkpoint = gateway.mark()
        require(player.process.poll() is None, "helper gave up before the expired path could be restored")
        gate.restore()
        terminal = player.terminal("network_lost", seconds=5, since=checkpoint)
        require("Join again" in terminal["message"], "expired resume did not tell the player to Join again")
        refusal = gateway.event("resume_refused", seconds=5, since=refusal_checkpoint, reason="network_lost")
        require(type(refusal.get("count")) is int and refusal["count"] > 0,
                "gateway did not account for the expired resume refusal")
        require(not any(item["event"] == "ready" for item in player.events[checkpoint:]),
                "expired loss silently authorized a tunnel")
        require(not any(item["event"] == "ready" for item in gateway.events[gateway_checkpoint:]),
                "gateway admitted a tunnel after lease expiry")
        print("Route B: restored the expired path; gateway refused resume and helper required a fresh Join", flush=True)


def stop_player(player, *, budget_expired):
    ready = player.event("ready", resumed=False)
    player.event("state", state="tunnel_ready")
    checkpoint = player.mark()
    require(player.process.poll() is None, f"{player.label}: exited before the stop signal")
    started = time.monotonic()
    player.process.terminate()  # SIGTERM on Linux; do not use this as a graceful signal on Windows.
    try:
        code = player.process.wait(timeout=max(0, started + 1.65 - time.monotonic()))
    except subprocess.TimeoutExpired:
        raise FixtureError(f"{player.label}: did not exit within the shared drain grace plus process allowance") from None
    elapsed = time.monotonic() - started
    require(code == 0, f"{player.label}: stop did not exit successfully ({code})")
    require((elapsed >= 0.70) == budget_expired, f"{player.label}: did not observe the expected drain path")
    player.reader.join(timeout=1)
    with player.changed:
        require(player.eof and not player.error, f"{player.label}: invalid final stop status")
        events = player.events[checkpoint:]
        states = [item["state"] for item in events if item["event"] == "state"]
        require(states == ["stopped"] and not any(item["event"] in ("failure", "ready") for item in events),
                f"{player.label}: explicit stop reported failure or reconnected instead of stopping")
    player.terminal_counters(ready)


def explicit_stop(lab, gateway, gateway_port):
    with closing(udp()) as core:
        peer_port = core.getsockname()[1]
        invite = lab.invite("clean-stop", gateway_port)
        checkpoint = gateway.mark()
        with lab.player("clean stop", invite, peer_port) as player:
            admitted = gateway.event("ready", since=checkpoint, resumed=False)
            first = admitted["peer"]
            stop_player(player, budget_expired=False)
            gateway.terminal_counters(admitted)

        # Admit the same token again. No Core datagrams were sent, so a clean
        # gateway Leave retires the lease without holding a relay seat.
        # Start with ~700 ms RTT: Quinn's old three-PTO drain outlives 1.65 s.
        # A blackout on the fast loopback path alone wouldn't force expiry.
        with Gate(gateway_port, delay=0.35) as gate:
            shaped = lab.invite("shaped-stop", gate.port)
            checkpoint = gateway.mark()
            with lab.player("blackholed stop", shaped, peer_port) as player:
                second = gateway.event("ready", since=checkpoint, resumed=False)["peer"]
                require(second != first, "clean stop did not allow a fresh authenticated Join")
                player.event("state", state="tunnel_ready")
                gate.block()
                stop_player(player, budget_expired=True)
            require(gate.dropped.is_set() and not gate.error, "stop loss gate did not drop transport traffic")
            lab.refuse_player("fresh Join after blackholed stop", invite, peer_port, "handoff_refused")
    print("Route B: delivered close allowed a fresh Join; blackholed close exhausted the local stop grace only", flush=True)


def audit_integrity(lab, relay_port):
    original = (lab.root / "gateway-audit.ndjson").read_text(encoding="utf-8")
    lab.secrets_absent(original)
    records = [json.loads(line) for line in original.splitlines()]
    details = [item["details"] for item in records]
    require([item["seq"] for item in details] == list(range(1, len(details) + 1)), "gateway audit sequence is not continuous")
    joined = [item["subject"] for item in details if item["event"] == "joined"]
    require(len(joined) == 2 and all(isinstance(item, str) and re.fullmatch(r"[0-9a-f]{64}", item) for item in joined)
            and joined[0] != joined[1], "gateway audit did not preserve two distinct authenticated admissions")
    alice, bob = joined
    # Unauthenticated refusals can be aggregated; check the durable authenticated lifecycle.
    lifecycle = [(item["event"], item["subject"], item["reason"]) for item in details
                 if item["event"] in ("joined", "resumed", "revoked", "stopped") and item["subject"] is not None]
    require(lifecycle == [("joined", alice, None), ("joined", bob, None), ("resumed", alice, None),
                          ("revoked", bob, "invite_revoked"), ("stopped", alice, "network_lost")],
            "gateway audit did not preserve the resumed, revoked and expired peers' lifecycle")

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
        audited.terminal("audit_unhealthy", exit_code=3)
        require(audited.events[0] == {"event": "state", "state": "audit_unhealthy", "v": 1},
                "audit failure did not start with the redacted audit marker")
        require(not any(item["event"] == "listening" for item in audited.events), "gateway admitted traffic with a tampered audit")

    # With no pipe reader, stderr cannot deliver either status record.
    read_fd, write_fd = os.pipe()
    os.close(read_fd)
    try:
        result = subprocess.run([lab.link, "gateway", "--config", config], timeout=5, check=False,
                                stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=write_fd)
    finally:
        os.close(write_fd)
    require(result.returncode == 3, "dead status sink hid the classified audit exit")

    malformed = reserved_file(lab.root / "malformed-config.json", "{")
    for label, path in [("missing config", lab.root / "missing-config.json"), ("malformed config", malformed)]:
        with lab.gateway(label, path) as bad:
            bad.terminal("configuration")
            require(not any(item["event"] == "listening" or item.get("state") == "audit_unhealthy"
                            for item in bad.events), f"{label}: operational config failure looked like an audit failure")
    result = subprocess.run([lab.link, "gateway", "--config"], timeout=5, check=False,
                            stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    require(result.returncode == 2, "missing CLI argument did not exit with usage status")
    print("Route B: intact audit reopens; wrong MAC exits as audit unhealthy even without stderr", flush=True)


def run(relay, core, link, probe):
    with tempfile.TemporaryDirectory(prefix="route-b-fixture-") as temp:
        lab = Fixture(Path(temp), relay, core, link, probe)
        relay_profile_negative(lab)
        with closing(udp()) as reserved:
            relay_port = reserved.getsockname()[1]
        relay_config = reserved_file(lab.root / "relay.conf", f"passphrase = {lab.passphrase}\n"
                                     f"max_players = 2\nport = {relay_port}\nannounce_interval_ms = 1000\n")
        with Child("stock relay", [relay, "--loopback", relay_config], relay=True) as real_relay:
            real_relay.event("relay_ready")
            for label, blackout, rounds in (("initial-probe", 2.50, 1), ("initial-next-round", 4.35, 2)):
                audit = f"{label}-audit.ndjson"
                setup = lab.gateway_config(label, endpoint(relay_port), audit)
                with lab.gateway(label, setup) as gateway:
                    initial_probe_after_blackout(lab, gateway, lab.port(gateway), label, blackout, rounds)
                lab.secrets_absent((lab.root / audit).read_text(encoding="utf-8"))
            config = lab.gateway_config("gateway", endpoint(relay_port), "gateway-audit.ndjson")
            with lab.gateway("gateway", config) as gateway:
                gateway_port = lab.port(gateway)
                if sys.platform.startswith("linux"):
                    for label, listen in (("same-address", endpoint(gateway_port)),
                                          ("wildcard", f"0.0.0.0:{gateway_port}")):
                        rival = lab.gateway_config(label, endpoint(relay_port), f"{label}-audit.ndjson", listen=listen)
                        with lab.gateway(label, rival) as duplicate:
                            duplicate.event("bind_failure", seconds=2, reason="listen_address_in_use")
                            duplicate.terminal("configuration", seconds=2)
                            require(not any(item["event"] == "listening" for item in duplicate.events),
                                    f"{label}: competing gateway joined the listening port")
                admission_negatives(lab, gateway_port)
                reconnect_and_expire(lab, gateway, gateway_port)
            require(real_relay.process.poll() is None, "real relay exited early")
            if sys.platform.startswith("linux"):
                stop_config = lab.gateway_config("stop", endpoint(relay_port), "stop-audit.ndjson")
                with lab.gateway("stop gateway", stop_config) as gateway:
                    explicit_stop(lab, gateway, lab.port(gateway))
                lab.secrets_absent((lab.root / "stop-audit.ndjson").read_text(encoding="utf-8"))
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
