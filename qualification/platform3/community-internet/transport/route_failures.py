#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Project actual failure status from the isolated Route B functional fixture."""
import argparse
from contextlib import closing
import json
from pathlib import Path
import tempfile

from baseline import digest
from route_b_loopback import (Child, Fixture, admission_negatives, audit_integrity, endpoint,
                              reconnect_and_expire, relay_profile_negative, require, reserved_file, roster, udp)


def stop_and_join(lab, relay_port, result):
    config = lab.gateway_config("explicit", endpoint(relay_port), "explicit-audit.ndjson")
    with lab.gateway("explicit gateway", config) as gateway, lab.core_peer("unconsented Core") as idle:
        gateway_port = lab.port(gateway)
        lab.port(idle, "bound")
        before = gateway.mark()
        idle.none("joined", 0.5)
        gateway.none("ready", 0.5, since=before)
        result["without_explicit_join"] = {"observed": "no authorization or Core join; no player status emitted"}
        invite = lab.invite("explicit", gateway_port, "alice")
        with Child("unsafe handoff sink", [lab.link, "player", "--invite-file", invite, "--local-port", "0",
                   "--local-peer-port", str(lab.port(idle, "bound")), "--handoff-stdout"]) as bad_sink:
            lab.monitored.append(bad_sink)
            bad_sink.terminal("handoff_refused")
            require(not any(e["event"] == "ready" for e in bad_sink.events), "unsafe sink authorized a tunnel")
        with lab.core_peer("terminated Core") as first:
            with lab.player("explicit first", invite, lab.port(first, "bound")) as helper:
                helper.event("ready", resumed=False)
                lab.join(first, lab.port(helper))
                first_id = first.event("joined")["peer"]
                first.event("relay_role", generation=2)
                roster(first, [first_id])
                before = helper.mark()
                helper.process.terminate()
                helper.event("state", since=before, state="stopped")
                require(helper.process.wait(timeout=5) == 0, "helper did not stop cleanly")
                result["helper_termination"] = {"observed": "stopped after SIGTERM; exit 0; no failure message"}
        # A fresh trusted activation uses a separately issued token; this is not resume.
        with lab.core_peer("fresh Core") as second:
            invite = lab.invite("fresh", gateway_port, "spare")
            with lab.player("explicit fresh", invite, lab.port(second, "bound")) as helper:
                helper.event("ready", resumed=False)
                lab.join(second, lab.port(helper))
                second_id = second.event("joined")["peer"]
                require(second_id != first_id, "fresh explicit Core Join reused the old ID")
                second.event("relay_role", generation=2)
                roster(second, [first_id, second_id])
                result["fresh_after_stop"] = {"observed": "distinct authenticated Core peer after fresh explicit Join"}


def run(args):
    statuses = {}
    with tempfile.TemporaryDirectory(prefix="route-b-failures-") as temp:
        lab = Fixture(Path(temp), args.relay, args.core_peer, args.link, args.probe)
        relay_profile_negative(lab)
        statuses["nonstock_relay_timeout"] = {"observed": "operator relay refused before bind",
                                              "message": "sco-relay: --loopback requires the stock peer_timeout_ms of 30000"}
        with closing(udp()) as reserved:
            relay_port = reserved.getsockname()[1]
        relay_config = reserved_file(lab.root / "relay.conf", f"passphrase = {lab.passphrase}\n"
                                     f"max_players = 2\nport = {relay_port}\nannounce_interval_ms = 1000\n")
        with Child("stock relay", [lab.relay, "--loopback", relay_config], relay=True) as relay:
            relay.event("relay_ready")
            config = lab.gateway_config("gateway", endpoint(relay_port), "gateway-audit.ndjson")
            with lab.gateway("gateway", config) as gateway:
                gateway_port = lab.port(gateway)
                admission_negatives(lab, gateway_port)
                reconnect_and_expire(lab, gateway, gateway_port)
            require(relay.process.poll() is None, "real relay exited early")
            audit_integrity(lab, relay_port)
        # Clean independent relay instance; no carry-over reservations from the fault fixture.
        with Child("fresh stock relay", [lab.relay, "--loopback", relay_config], relay=True) as relay:
            relay.event("relay_ready")
            stop_and_join(lab, relay_port, statuses)
        for child in lab.monitored:
            lab.secrets_absent("".join(child.lines))
            rows = []
            for event in child.events:
                if event["event"] != "failure":
                    continue
                reason, message = event.get("reason"), event.get("message")
                require(isinstance(reason, str) and isinstance(message, str) and 0 < len(message) <= 256,
                        "missing bounded failure text")
                record = {"reason": reason, "message": message}
                if "retrying" in event:
                    record["retrying"] = event["retrying"]
                if record not in rows:
                    rows.append(record)
            if rows:
                statuses[child.label] = {"exit": child.process.returncode, "failures": rows}
    statuses["wrong_local_source"] = {"observed": "wrong source Core did not join or reach forwarder; no player status emitted"}
    statuses["incompatible_control"] = {
        "observed": "pinned probe received version_mismatch for tunnel wire, Core wire, application generation and player role",
        "player_message": "Your multiplayer version doesn't match the server. Update to the same version as the host.",
        "message_source": "production failure-code mapping; ordinary player was not used to send the wrong coordinates",
    }
    statuses["production_launcher_sandbox"] = {"status": "not_assessed", "reason": "isolated Linux transport only; no game or launcher was run"}
    return statuses


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("relay", "core-peer", "link", "probe"):
        parser.add_argument(f"--{name}", type=lambda p: str(Path(p).resolve(strict=True)), required=True)
    parser.add_argument("--head", required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    result = {"schema": 1, "head": args.head,
              "inputs_sha256": {name: digest(getattr(args, name)) for name in ("relay", "core_peer", "link", "probe")},
              "cases": run(args)}
    with args.out.open("x", encoding="utf-8") as out:
        out.write(json.dumps(result, indent=2, ensure_ascii=False) + "\n")


if __name__ == "__main__":
    main()
