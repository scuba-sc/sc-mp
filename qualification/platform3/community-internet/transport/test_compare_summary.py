# SPDX-License-Identifier: GPL-3.0-only
import io
import json
from pathlib import Path
import unittest

from baseline import NS, distribution, duration
from compare import COUNTER_STAGES, STAT_FIELDS, Status
from compare_summary import check_pair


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
    def pair_failures(self, label=None, omit=lambda _row: False, status_loss=False):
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
        cell = dict(players=players, profile=profile, checks=[], failures=[])
        check_pair(cell, {"direct": dict(measured, transport="direct"),
                          "candidate": dict(measured, transport="candidate", candidate=processes)})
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


if __name__ == "__main__":
    unittest.main()
