# SPDX-License-Identifier: GPL-3.0-only
"""Negative regressions for the STAR qualification checker."""

import json
from pathlib import Path
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import check_star_regressions as checker


class CheckerTests(unittest.TestCase):
    def test_positive_workflow_summary_does_not_replace_a_missing_case(self):
        spec = json.loads(checker.VECTORS.read_text(encoding="utf-8"))["module_workflow"]
        *present, omitted = spec["cases"]
        lines = [f"7: STAR workflow PASS: {case}" for case in present]
        lines.append("7: multiplayer module: 123 passed, 0 failed (synthetic public services and loopback IPC; no game)")
        record = {}
        with self.assertRaisesRegex(checker.Failure, omitted):
            checker.workflow_cases(lines, spec, record)
        self.assertFalse(record["cases"][omitted])


if __name__ == "__main__":
    unittest.main()
