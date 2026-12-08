# SPDX-License-Identifier: GPL-3.0-only
from collections import Counter
import io
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from baseline import NS, distribution, duration
from compare import COUNTER_STAGES, REPETITIONS, STAT_FIELDS, Status, order_for_repeat
from compare_summary import check_pair, gate_table, reduce_receipts


def forwarding(peer, generations=1):
    rows = []
    for generation in range(1, generations + 1):
        scope = dict(v=1, peer=peer, generation=generation)
        rows.append(dict(scope, event="ready", resumed=generation > 1))
        # Even a later periodic row must not replace the terminal count for either direction.
        for terminal in (False, True, False):
            for stage in COUNTER_STAGES:
                rows.append(dict.fromkeys(STAT_FIELDS, 0) | dict(
                    scope, event="counters", terminal=terminal, stage=stage, direction=stage,
                    tx_datagrams=10 * generation - (not terminal)))
    return rows


def parse_status(label, rows):
    child = Status.__new__(Status)
    child.path = Path(f"{label}.log")
    child.records = []
    with io.StringIO("".join(json.dumps(row) + "\n" for row in rows)) as child.read:
        return child.summary()


class TerminalCoverageTests(unittest.TestCase):
    def outage_runs(self, label=None, omit=lambda _row: False, status_loss=False):
        profile, players = "outage", 3
        recovery = dict(restore_to_ready_ms=100, join_to_ready_ms=50, core_join_to_ready_ms=25)
        summary = distribution([50] * players)
        workload = dict(join_ms=summary, core_join_ms=summary,
                        join_per_player_ms={str(p): 50 for p in range(1, players + 1)},
                        reconnect_per_player={"3": recovery}, cohorts={}, send_outcomes={})
        observations = dict(hops={"path": dict(peak=dict(packets=1, bytes=50), observed_drops=0),
                                  "udp": dict(peak=dict(rx_bytes=50, tx_bytes=50), observed_drops=0)},
                            relay_rss_kib=dict(max=100, first=100, last=100))
        seconds = duration(profile)
        measured = dict(status="measured", duration_s=seconds, profile=profile, players=players,
                        load_start_ns=NS, load_stop_ns=(seconds + 1) * NS, workload=workload,
                        queue_observations=observations, exit_codes={})
        # Peer IDs are opaque and may have gaps, e.g. if a refusal occurred before Ready.
        logs = {"gateway": forwarding(1) + forwarding(2, 2) + forwarding(3) + forwarding(5),
                "helper-1-1": forwarding(0), "helper-2-1": forwarding(0, 2),
                "helper-3-1": forwarding(0), "helper-3-2": forwarding(0)}
        if label is not None:
            logs[label] = [r for r in logs[label] if not omit(r)]
            if status_loss:
                logs[label].append(dict(v=1, event="status_loss", dropped_lifecycle=0, dropped_counters=1))
        processes = {}
        for name, rows in logs.items():
            if name == "helper-3-1":
                rows.append(dict(v=1, event="failure", reason="network_lost", retrying=False))
                lifecycle = dict(retired_after_fault=True, exit_code=1)
            else:
                rows.append(dict(v=1, event="state", state="stopped"))
                lifecycle = dict(exit_code=0, sigterm_at_ns=1)
            processes[name] = parse_status(name, rows) | lifecycle
        return {"direct": dict(measured, transport="direct"),
                "candidate": dict(measured, transport="candidate", candidate=processes)}

    def pair_failures(self, *args):
        cell = dict(players=3, profile="outage", checks=[], failures=[])
        check_pair(cell, self.outage_runs(*args))
        return cell["failures"]

    def test_outage_full_inventory(self):
        self.assertEqual(self.pair_failures(), [])

    def test_missing_terminal_evidence_cannot_be_substituted(self):
        cases = (
            ("missing end after resume", "gateway",
             lambda r: r["peer"] == 2 and r["generation"] == 2 and r.get("terminal"),
             "gateway: missing terminal counters for peer 2, generation 2", False),
            ("missing retired direction", "helper-3-1",
             lambda r: r.get("terminal") and r["direction"] == "quic_to_udp",
             "helper-3-1: missing terminal counters for peer 0, generation 1/quic_to_udp", True),
            ("missing replacement peer", "gateway", lambda r: r["peer"] == 5,
             "gateway: 3/4 fresh admissions", False),
            ("terminal without Ready", "gateway", lambda r: r["peer"] == 5 and r["event"] == "ready",
             "gateway: orphan terminal counter for peer 5", False),
        )
        for name, label, omit, expected, loss in cases:
            with self.subTest(name=name):
                failures = self.pair_failures(label, omit, loss)
                self.assertIn(expected, "\n".join(failures))
                if loss:
                    self.assertIn("status loss", "\n".join(failures))

    def test_legacy_periodic_record_is_not_terminal(self):
        rows = forwarding(0)
        for row in rows:
            row.pop("generation")
            row.pop("terminal", None)
        self.assertEqual(parse_status("legacy", rows)["terminal_counters"], [])

    def test_gateway_egress_totals_keep_peer_lifetimes_separate(self):
        rows = [dict(v=1, event="egress_discards", scope=scope, peer=peer, queue_full_datagrams=count)
                for scope, peer, count in (("peer", 1, 9), ("peer", 2, 0), ("shared", None, 4),
                                           ("peer", 1, 3), ("shared", None, 2), ("unassigned", None, 1))]
        result = parse_status("gateway", rows)
        self.assertEqual(result["egress_queue_full_discards_by_peer"], {1: 12, 2: 0})
        self.assertEqual(result["egress_queue_full_discards_without_single_owner"], {"shared": 6, "unassigned": 1})

    def test_full_gate_retains_red_budget_and_incomplete_cells(self):
        identity = dict(head="candidate-head", core="core-pin", runner="hosted-attempt", inputs_sha256={"link": "digest"})
        route_order = "candidate-first"
        nominal = self.outage_runs()
        wireguard = dict(nominal["direct"], transport="wireguard", wireguard_handshakes=3)
        slow_recovery = nominal["candidate"]["workload"]["reconnect_per_player"]["3"] | {"restore_to_ready_ms": 3001}
        candidate = dict(nominal["candidate"], workload=nominal["candidate"]["workload"] |
                         {"reconnect_per_player": {"3": slow_recovery}})
        unsupported = {"status": "not_assessed", "reason": "runner kernel lacks WireGuard"}
        failed = {"status": "failed", "detail": "initial compatible joins", "observed_ready_players": [1, 2]}
        with TemporaryDirectory() as temp:
            def capture(rep, runs, **override):
                path = Path(temp) / str(rep) / "pair.json"
                path.parent.mkdir()
                row = dict(schema=1, **identity, mode="qualified-full", route_order=route_order,
                           players=3, profile="outage", repeat=rep, runs=runs,
                           lane_order=order_for_repeat(route_order, rep))
                path.write_text(json.dumps(row | override), encoding="utf-8")
                return path

            both = dict(nominal, wireguard=wireguard)
            sources = [
                capture(1, dict(nominal, candidate=candidate, wireguard=unsupported)),
                capture(2, both, runner="different-attempt"),
                capture(3, both, lane_order=order_for_repeat("direct-first", 3)),
                capture(4, {"candidate": failed, "wireguard": wireguard}),
                capture(5, both),
            ]
            result = reduce_receipts(sources, identity, route_order)
        self.assertFalse(result["passed"])
        gate = result["gate"]
        self.assertEqual(len(gate["cells"]), 140)
        cells = {cell["repeat"]: cell for cell in gate["cells"] if cell["players"] == 3 and cell["profile"] == "outage"}
        self.assertEqual(cells[1]["status"], "failed")
        self.assertEqual(cells[1]["wireguard"]["reason"], unsupported["reason"])
        recovery = next(check for check in cells[1]["checks"] if check["name"] == "restore-to-ready p99")
        self.assertEqual((recovery["actual"], recovery["limit"], recovery["passed"]), (3001, 3000, False))
        self.assertEqual(cells[2]["status"], "not_assessed")
        self.assertEqual(cells[3]["status"], "not_assessed")
        self.assertIn("unbound or invalid pair", gate["receipt_errors"][0])
        self.assertIn("unexpected full matrix route order", gate["receipt_errors"][1])
        self.assertEqual(cells[4]["candidate"]["status"], "failed")
        self.assertEqual(cells[4]["direct"]["status"], "not_assessed")
        self.assertEqual(cells[4]["wireguard"]["wireguard_handshakes"], 3)
        self.assertEqual(cells[5]["status"], "passed")
        markdown = gate_table(result | gate)
        self.assertIn("3 | outage | 2 | not_assessed | not_assessed | not_assessed | NOT ASSESSED", markdown)


class RouteOrderTests(unittest.TestCase):
    def test_dispatches_counterbalance_each_repeat_and_slot(self):
        first = [order_for_repeat("direct-first", rep) for rep in REPETITIONS]
        second = [order_for_repeat("candidate-first", rep) for rep in REPETITIONS]
        self.assertEqual(first[0][0], "direct")
        self.assertEqual(second[0][0], "candidate")
        for before, after in zip(first, second):
            self.assertTrue(all(a != b for a, b in zip(before, after)))
        for slot in zip(*(first + second)):
            self.assertEqual(set(slot), {"direct", "candidate", "wireguard"})
            self.assertEqual(sorted(Counter(slot).values()), [3, 3, 4])


if __name__ == "__main__":
    unittest.main()
