#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Reduce immutable paired receipts to per-profile medians, spread and observations."""
import argparse
from collections import Counter, defaultdict
import json
from pathlib import Path
import statistics

from baseline import COUNTS, PROFILES, digest

REPETITIONS = range(1, 6)


def spread(values):
    if not values:
        return None
    return {"n": len(values), "min": round(min(values), 5), "median": round(statistics.median(values), 5),
            "max": round(max(values), 5)}


def extract(run):
    workload = run["workload"]
    result = {f"join_{key}_ms": workload["join_ms"][key] for key in ("p50", "p99", "max")}
    result["core_join_p50_ms"] = workload["core_join_ms"]["p50"]
    reconnect = workload["reconnect_per_player"].values()
    if reconnect:
        for name in ("restore_to_ready_ms", "join_to_ready_ms", "core_join_to_ready_ms"):
            result[f"rejoin_{name}_max"] = max(p[name] for p in reconnect)
    for cohort, channels in workload["cohorts"].items():
        for label, channel in channels.items():
            prefix = f"{cohort}_{label}"
            for p in ("p50", "p90", "p99", "p99.9", "max"):
                result[f"{prefix}_{p}_ms"] = channel["delivery_ms"][p]
            result[f"{prefix}_rfc3550_stream_p99_ms"] = channel["rfc3550_final_stream_jitter_ms"]["p99"]
            result[f"{prefix}_abs_ipdv_p99_ms"] = channel["ipdv_abs_ms"]["p99"]
            for name in ("delivery_ratio", "deliveries", "unconfirmed_queued_copies", "offered_recipient_copies"):
                result[f"{prefix}_{name}"] = channel[name]
            if cohort == "other_to_other":
                for index, window in enumerate(channel["delivery_time_slices_ms"], 1):
                    result[f"{prefix}_slice_{index}_p99_ms"] = window["p99"]
    hops = run["queue_observations"]["hops"]
    for group, rows in (("qdisc", [q for q in hops.values() if "packets" in q["peak"]]),
                        ("udp", [q for q in hops.values() if "rx_bytes" in q["peak"]])):
        result[f"{group}_drops"] = sum(q["observed_drops"] for q in rows)
        for metric in ("packets", "bytes") if group == "qdisc" else ("rx_bytes", "tx_bytes"):
            result[f"{group}_max_{metric}"] = max(q["peak"][metric] for q in rows)
    if run["profile"] == "slow":
        shaped = hops[f"relay/p{run['slow_cohort_player']}"]
        result["slow_shaped_qdisc_drops"] = shaped["observed_drops"]
        result["slow_other_qdisc_drops"] = result["qdisc_drops"] - shaped["observed_drops"]
    rss = run["queue_observations"]["relay_rss_kib"]
    result.update(relay_rss_max_kib=rss["max"], relay_rss_growth_kib=rss["last"] - rss["first"],
                  core_send_queue_full=sum(p.get("queue_full", 0) for p in workload["send_outcomes"].values()))
    for channel, pair in run.get("slow_peer_delta_vs_matched_clean", {}).items():
        result.update({f"slow_vs_control_{channel}_{metric}": val for metric, val in pair.items()})
    if run.get("candidate"):
        stats = run["candidate"]
        for kind in ("gateway", "helper"):
            stages = [stage for name, stage in stats.items() if name.startswith(kind)]
            counters = [counter for stage in stages for counter in stage["counters"]]
            for key in ("drop_full", "drop_expired", "drop_invalid", "drop_transport"):
                result[f"{kind}_{key}"] = sum(r[key] for r in counters)
            for key in ("drop_quinn_expired", "drop_rate", "drop_closed", "drop_resume_discard"):
                if all(key in r for r in counters):
                    result[f"{kind}_{key}"] = sum(r[key] for r in counters)
            for key in ("queue_high_water_datagrams", "queue_high_water_bytes"):
                result[f"{kind}_{key}"] = max(r[key] for r in counters)
            result[f"{kind}_resumes"] = sum(stage["resume_count"] for stage in stages)
            teardown = [stage["teardown_deadline_exceeded"] for stage in stages if "teardown_deadline_exceeded" in stage]
            if teardown:
                result[f"{kind}_forced_teardown"] = sum(teardown)
            for key in ("dropped_lifecycle", "dropped_counters"):
                if all("status_loss" in stage for stage in stages):
                    result[f"{kind}_status_{key}"] = sum(stage["status_loss"][key] for stage in stages)
    return result


def grouped(records):
    results = defaultdict(list)
    for row in records:
        for key, val in row.items():
            if val is not None:
                results[key].append(val)
    return {key: spread(vals) for key, vals in results.items()}


def reduce_receipts(sources):
    expected = {(n, profile, rep) for n in COUNTS for profile in PROFILES for rep in REPETITIONS}
    traces = {}
    input_identities = set()
    for path in sources:
        row = json.loads(path.read_text(encoding="utf-8"))
        if row["schema"] != 1 or not isinstance(row["runs"], dict) or set(row["runs"]) != {"direct", "candidate"}:
            raise ValueError(f"invalid paired receipt: {path.parent.name}")
        expected_key = row["players"], row["profile"], row["repeat"]
        if expected_key not in expected or expected_key in traces:
            raise ValueError(f"unexpected or duplicate repetition: {expected_key}")
        traces[expected_key] = (row["runs"], digest(path))
        input_identities.add((row["head"], row["core"], row["runner"], tuple(sorted(row["inputs_sha256"].items()))))
    if len(input_identities) != 1 or set(traces) != expected:
        raise ValueError(f"incomplete or mixed-source matrix; missing {sorted(expected - set(traces))}")
    head, core, run_url, binaries = input_identities.pop()
    result = {"schema": 1, "head": head, "core": core, "hosted_run": run_url, "inputs_sha256": dict(binaries),
              "repetitions_per_cell": len(REPETITIONS), "cells": []}
    for n in COUNTS:
        for name in PROFILES:
            lanes, differences, hashes = defaultdict(list), [], []
            failures = defaultdict(Counter)
            signals = defaultdict(Counter)
            for rep in REPETITIONS:
                runs, identity = traces[n, name, rep]
                hashes.append(identity)
                pair = {}
                for kind, run in runs.items():
                    if run["status"] == "measured":
                        pair[kind] = extract(run)
                        lanes[kind].append(pair[kind])
                        if kind == "candidate":
                            for state in run["candidate"].values():
                                for event in state["failure_status"]:
                                    signals[kind][event["reason"]] += 1
                    else:
                        failures[kind][run["detail"]] += 1
                if len(pair) == 2:
                    differences.append({key: pair["candidate"][key] - val for key, val in pair["direct"].items()
                                        if val is not None and pair["candidate"].get(key) is not None})
            result["cells"].append({"players": n, "profile": name, "receipt_sha256_by_repeat": hashes,
                                    "measured": {lane: len(lanes[lane]) for lane in ("direct", "candidate")},
                                    "direct": grouped(lanes["direct"]), "candidate": grouped(lanes["candidate"]),
                                    "candidate_minus_direct": grouped(differences), "lane_failures": failures,
                                    "emitted_failure_counts": signals})
    return result


def profile_tables(summary):
    """Reviewer view of the per-run spread; the JSON keeps all metric slices."""
    names = ("join_p50_ms", "other_to_other_pose_p99_ms", "other_to_other_chat_p99_ms",
             "other_to_other_pose_delivery_ratio", "other_to_other_chat_delivery_ratio")

    def pair(cell, key):
        def fmt(lane):
            values = cell[lane].get(key)
            if values is None:
                return "—"
            scale = 100 if key.endswith("_ratio") else 1
            mid, lo, hi = (values[k] * scale for k in ("median", "min", "max"))
            return f"{mid:.2f} [{lo:.2f}–{hi:.2f}]"
        return f"{fmt('direct')} → {fmt('candidate')}"

    result = ["Values are median [min–max] across repetitions, direct → candidate.",
              "Times are ms; delivery columns are percentages. A dash means no measured sample.", ""]
    for n in COUNTS:
        result.extend((f"### {n} players", "",
                       "| Profile | Runs D/C | Join p50 | Pose p99 | Chat p99 | Pose delivery | Chat delivery |",
                       "| --- | ---: | ---: | ---: | ---: | ---: | ---: |"))
        for cell in summary["cells"]:
            if cell["players"] == n:
                counts = cell["measured"]
                result.append("| " + " | ".join((cell["profile"], f"{counts['direct']}/{counts['candidate']}",
                                                 *(pair(cell, key) for key in names))) + " |")
        result.append("")
    result.extend(("### Restore-to-ready", "",
                   "Values use the slowest applicable player in each run; imposed outage is excluded.", "",
                   "| Players | Fault | Restore-to-ready (ms) |", "| ---: | --- | ---: |"))
    for cell in summary["cells"]:
        if cell["profile"] in ("outage", "restart"):
            result.append(f"| {cell['players']} | {cell['profile']} | {pair(cell, 'rejoin_restore_to_ready_ms_max')} |")
    return "\n".join(result) + "\n"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("inputs", type=Path)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--markdown-out", type=Path)
    args = parser.parse_args()
    result = reduce_receipts(sorted(args.inputs.rglob("pair.json")))
    with args.out.open("x", encoding="utf-8") as out:
        out.write(json.dumps(result, indent=2, sort_keys=True) + "\n")
    if args.markdown_out:
        with args.markdown_out.open("x", encoding="utf-8") as out:
            out.write(profile_tables(result))


if __name__ == "__main__":
    main()
