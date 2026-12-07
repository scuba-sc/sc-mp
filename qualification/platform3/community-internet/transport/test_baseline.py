# SPDX-License-Identifier: GPL-3.0-only
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from baseline import summarize_load


class DelayVariation(unittest.TestCase):
    def test_reordered_receives_use_sender_sequence(self):
        # Delays in send order are 100, 14, 40 ms; arrivals are 2, 3, 1.
        # Absolute consecutive variation must therefore have a maximum of 86 ms,
        # not the 60 ms that a receive-order reduction would report.
        peer_logs = {
            1: "tx 50000000 pose 1 10 ok\ntx 51000000 pose 2 10 ok\n"
               "tx 60000000 pose 3 10 ok\ntx 61000000 chat 1 10 ok\n",
            2: "rx 62000000 chat 1 10 1\nrx 65000000 pose 2 10 1\n"
               "rx 100000000 pose 3 10 1\nrx 150000000 pose 1 10 1\n",
        }
        players = range(1, 4)
        with TemporaryDirectory() as work:
            for player in players:
                (Path(work) / f"p{player}.log").write_text(
                    "join 1 1\nready 2 1\n" + peer_logs.get(player, "") +
                    "stats 0 0 0 0 0 0 0 0\n", encoding="utf-8",
                )
            result = summarize_load(Path(work), players, 50_000_000, 160_000_000, {},
                                    "reorder", 3, dict.fromkeys(players, 0), {})
        pose = result["cohorts"]["other_to_other"]["pose"]
        self.assertEqual(pose["ipdv_abs_ms"]["max"], 86)
        self.assertEqual(pose["ipdv_abs_ms"]["n"], 2)
        self.assertAlmostEqual(pose["send_order_ewma_stream_jitter_ms"]["p99"], 6.6640625)
