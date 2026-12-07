#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Reduce immutable paired receipts to per-profile medians, spread and observations."""
import argparse
from collections import Counter, defaultdict
import json
from pathlib import Path
import statistics

from baseline import COUNTS, NS, PROFILES, digest, distribution, duration
from compare import (COUNTER_STAGES, FOCUSED, FULL_LANES, PAIR_LANES, REPETITIONS, ROUTE_ORDERS, STAT_FIELDS,
                     TEARDOWN_GRACE_S, counter_scope, counter_stage, order_for_repeat)

LOSS = ("random1", "random3", "random5", "burst1", "burst3", "burst5")
DELAY = ("clean", "rtt20", "rtt80", "rtt200", "reorder")
FAULT = ("outage", "restart")
QUEUE_CAPS = {"queue_high_water_datagrams": 32, "queue_high_water_bytes": 44800}
INPUT_FILES = dict(relay="sco-relay", player="route-b-lab-player", link="sco-route-b", probe="route_b_probe")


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
        result["rejoin_restore_to_ready_p99_ms"] = distribution(p["restore_to_ready_ms"] for p in reconnect)["p99"]
    for cohort, channels in workload["cohorts"].items():
        for label, channel in channels.items():
            prefix = f"{cohort}_{label}"
            for p in ("p50", "p90", "p99", "p99.9", "max"):
                result[f"{prefix}_{p}_ms"] = channel["delivery_ms"][p]
            result[f"{prefix}_send_order_ewma_p99_ms"] = channel["send_order_ewma_stream_jitter_ms"]["p99"]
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
            counters = [counter for stage in stages for counter in stage.get("counters", [])]
            if stages and all(stage.get("counters") for stage in stages):
                for key in ("drop_full", "drop_expired", "drop_invalid", "drop_transport"):
                    result[f"{kind}_{key}"] = sum(r[key] for r in counters)
            for key in ("drop_quinn_expired", "drop_rate", "drop_closed", "drop_resume_discard"):
                if counters and all(key in r for r in counters):
                    result[f"{kind}_{key}"] = sum(r[key] for r in counters)
            if counters:
                for key in QUEUE_CAPS:
                    result[f"{kind}_{key}"] = max(r[key] for r in counters)
            if all("resume_count" in stage for stage in stages):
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


def differences(pair, reference="direct"):
    return {key: pair["candidate"][key] - val for key, val in pair[reference].items()
            if val is not None and pair["candidate"].get(key) is not None}


def lane_view(run):
    keys = ("status", "issues", "exception", "detail", "reason", "duration_s", "exit_codes",
            "observed_ready_players", "join_evidence_error", "wireguard_handshakes")
    view = {key: run[key] for key in keys if key in run}
    if run["status"] == "measured":
        view["observed_ready_players"] = sorted(int(p) for p in run["workload"]["join_per_player_ms"])
    view["candidate_processes"] = run.get("candidate")
    view["metrics"] = extract(run) if run["status"] == "measured" else {}
    if "matched_clean" in run:
        view["matched_clean"] = lane_view(run["matched_clean"])
    return view


def check_forwarding(state, name, gateway, failures):
    if not all(isinstance(state.get(key), list) for key in ("forwarding_ready", "terminal_counters", "counters")):
        failures.append(f"{name}: no scoped forwarding Ready/terminal counter evidence")
        return 0, 0
    ready, latest, terminal, previous, selected = set(), {}, {}, {}, {}
    try:
        for row in state["forwarding_ready"]:
            peer, generation = scope = counter_scope(row)
            if (row.get("event") != "ready" or row.get("v") != 1 or (peer != 0) != gateway or
                    generation != latest.get(peer, 0) + 1 or row.get("resumed") is not (generation > 1)):
                raise ValueError(f"invalid forwarding Ready for peer {peer}, generation {generation}")
            ready.add(scope)
            latest[peer] = generation

        for row in state["terminal_counters"]:
            peer, generation = scope = counter_scope(row)
            stage = counter_stage(row)
            if row.get("event") != "counters" or row.get("v") != 1 or row.get("terminal") is not True:
                raise ValueError("invalid terminal counter record")
            if scope not in ready:
                failures.append(f"{name}: orphan terminal counter for peer {peer}, generation {generation}/{stage}")
                continue
            before = previous.get((peer, stage))
            if before is not None and (generation <= before["generation"] or any(row[k] < before[k] for k in STAT_FIELDS)):
                raise ValueError(f"duplicate or regressed terminal counters for peer {peer}, generation {generation}/{stage}")
            terminal[scope, stage] = previous[peer, stage] = row

        for row in state["counters"]:
            peer, generation = scope = counter_scope(row)
            stage = counter_stage(row)
            if latest.get(peer) != generation or (scope, stage) in selected:
                raise ValueError(f"unexpected latest counters for peer {peer}, generation {generation}/{stage}")
            selected[scope, stage] = row
    except ValueError as exc:
        failures.append(f"{name}: {exc}")

    for peer, generation in sorted(ready):
        for stage in COUNTER_STAGES:
            key = (peer, generation), stage
            end = terminal.get(key)
            if end is None:
                failures.append(f"{name}: missing terminal counters for peer {peer}, generation {generation}/{stage}")
            elif latest[peer] == generation and selected.get(key) != end:
                failures.append(f"{name}: latest counters do not match terminal snapshot for peer {peer}, generation {generation}/{stage}")
    return len(latest), len(ready) - len(latest)


def check_pair(cell, raw, lanes=PAIR_LANES):
    def limit(name, actual, bound, units, reference=None):
        passed = actual is not None and bound is not None and actual <= bound
        cell["checks"].append({"name": name, "actual": actual, "limit": bound, "reference": reference,
                               "unit": units, "passed": passed})
        if not passed:
            reason = "no comparable sample" if actual is None or bound is None else f"{actual:.5g} > {bound:.5g} {units}"
            cell["failures"].append(f"{name}: {reason}")

    def inspect(run, lane, label, profile):
        if not run:
            cell["failures"].append(f"{label}: no receipt")
            return {}
        for issue in run.get("issues", []):
            cell["failures"].append(f"{label}: {issue}")
        measured = run["status"] == "measured"
        player_ids = set(range(1, cell["players"] + 1))
        joined = (set(map(int, run["workload"]["join_per_player_ms"])) if measured
                  else set(run.get("observed_ready_players", [])))
        if not measured:
            reason = run.get("detail") or run.get("reason", "no detail")
            cell["failures"].append(f"{label}: {run['status']} ({reason})")
            if "observed_ready_players" in run and joined != player_ids:
                ready = len(joined)
                cell["failures"].append(f"{label}: only {ready}/{cell['players']} initial Joins observed")
        if lane == "candidate":
            processes = run.get("candidate") or {}
            expected = {"gateway", *(f"helper-{p}-1" for p in player_ids)}
            admitted_helpers = {f"helper-{p}-1" for p in joined}
            retired_helper = None
            if profile == "outage":
                last = cell["players"]
                retired_helper = f"helper-{last}-1"
                expected.add(f"helper-{last}-2")
                if measured:
                    recovered = set(map(int, run["workload"]["reconnect_per_player"]))
                    if recovered != {last}:
                        cell["failures"].append(f"{label}: incomplete outage replacement Join")
                    admitted_helpers.update(f"helper-{p}-2" for p in recovered)
            if measured and not expected.issubset(processes):
                cell["failures"].append(f"{label}: incomplete helper or gateway lifecycle")
            observed_helpers, helper_resumes = set(), 0
            gateway_admissions, gateway_resumes = 0, 0
            for process, state in processes.items():
                name = f"{label}/{process}"
                retired = process == retired_helper and state.get("retired_after_fault")
                for event in state.get("failure_status", []):
                    if not retired and (not event.get("retrying") or profile not in FAULT):
                        cell["failures"].append(f"{name}: {event['reason']}")
                if state.get("teardown_deadline_exceeded"):
                    cell["failures"].append(f"{name}: exceeded the original {TEARDOWN_GRACE_S} s teardown deadline")
                if not retired and (state.get("exit_code") != 0 or state.get("sigterm_at_ns") is None or
                                    process != "gateway" and not state.get("stopped")):
                    cell["failures"].append(f"{name}: nonhealthy process exit ({state.get('exit_reason')})")
                if "status_error" in state:
                    cell["failures"].append(f"{name}: unreadable process status ({state['status_error']['detail']})")
                if any(state.get("status_loss", {}).values()):
                    cell["failures"].append(f"{name}: status loss {state['status_loss']}")
                admissions, resumes = check_forwarding(state, name, process == "gateway", cell["failures"])
                if process == "gateway":
                    gateway_admissions, gateway_resumes = admissions, resumes
                elif process.startswith("helper-"):
                    if admissions:
                        observed_helpers.add(process)
                    helper_resumes += resumes
                if not measured:
                    continue
                counters = state.get("counters", [])
                if not counters or "status_loss" not in state:
                    cell["failures"].append(f"{name}: no complete transport counters/status ledger")
                for counter in counters:
                    for key, cap in QUEUE_CAPS.items():
                        if counter[key] > cap:
                            cell["failures"].append(f"{name}/{counter['stage']}: {key}={counter[key]} > {cap}")
                    if profile == "clean" and counter["drop_full"]:
                        cell["failures"].append(f"{name}/{counter['stage']}: clean drop_full={counter['drop_full']}")
            for process in sorted(admitted_helpers - observed_helpers):
                cell["failures"].append(f"{label}/{process}: no forwarding Ready for observed Join")
            # Gateway Ready has an opaque peer label. Core Join and helper Ready
            # independently bound the minimum fresh admissions and resumes it owes.
            required_admissions = len(admitted_helpers | observed_helpers)
            if gateway_admissions < required_admissions:
                cell["failures"].append(f"{label}/gateway: {gateway_admissions}/{required_admissions} fresh admissions for observed helper lifetimes")
            if gateway_resumes < helper_resumes:
                cell["failures"].append(f"{label}/gateway: {gateway_resumes}/{helper_resumes} resumes for observed helper lifetimes")
        if measured:
            seconds = duration("slow" if label.endswith("/control") else profile)
            if (run.get("duration_s") != seconds or run["load_stop_ns"] - run["load_start_ns"] != seconds * NS or
                    run.get("profile") != profile or run.get("players") != cell["players"] or run.get("transport") != lane):
                cell["failures"].append(f"{label}: workload identity/duration mismatch")
            if lane == "wireguard" and run.get("wireguard_handshakes") != cell["players"]:
                cell["failures"].append(f"{label}: incomplete WireGuard handshakes")
            if joined != player_ids or run["workload"]["join_ms"]["n"] != cell["players"]:
                cell["failures"].append(f"{label}: incomplete full-capacity Join")
            for process, code in run["exit_codes"].items():
                if not process.startswith("helper-") and process != "gateway" and code != 0:
                    cell["failures"].append(f"{label}/{process}: exit {code}")
        return extract(run) if measured else {}

    def compare_timing(name, after, before, key, ceiling):
        value = before.get(key)
        limit(name, after.get(key), ceiling(value) if value is not None else None, "ms", value)

    def compare_delivery(name, after, before, channel, allowed_pp):
        key = f"other_to_other_{channel}_delivery_ratio"
        actual, reference = after.get(key), before.get(key)
        # Compare exact receipt fractions with the same tolerance expressed as a percentage-point loss.
        loss = (reference - actual) * 100 if reference is not None and actual is not None else None
        limit(name, round(loss, 10) if loss is not None else None, allowed_pp, "pp loss", reference)

    def compare_paths(profile, direct, candidate, prefix=""):
        compare_timing(prefix + "Join p99", candidate, direct, "join_p99_ms", lambda x: x + 1000)
        if profile in DELAY:
            for channel in ("pose", "chat"):
                compare_delivery(prefix + channel + " delivery", candidate, direct, channel, 0.5)
            compare_timing(prefix + "pose p99", candidate, direct, "other_to_other_pose_p99_ms", lambda x: x + 25)
            compare_timing(prefix + "pose p99.9", candidate, direct, "other_to_other_pose_p99.9_ms", lambda x: x + 50)
            compare_timing(prefix + "chat p99", candidate, direct, "other_to_other_chat_p99_ms", lambda x: max(x + 25, 1.25 * x))
        elif profile in LOSS:
            compare_delivery("pose delivery", candidate, direct, "pose", 3)
            compare_timing("chat p99", candidate, direct, "other_to_other_chat_p99_ms", lambda x: max(x + 200, 2 * x))
        elif profile == "slow":
            compare_timing("unaffected slow chat p99", candidate, direct, "other_to_other_chat_p99_ms",
                           lambda x: max(250, 1.25 * x))
        elif profile in FAULT:
            limit("restore-to-ready p99", candidate.get("rejoin_restore_to_ready_p99_ms"), 3000, "ms")

    profile = cell["profile"]
    direct, candidate = (inspect(raw.get(lane), lane, lane, profile) for lane in PAIR_LANES)
    if "wireguard" in lanes:
        inspect(raw.get("wireguard"), "wireguard", "wireguard", profile)
    compare_paths(profile, direct, candidate)
    if profile == "slow":
        first, second = (inspect(raw.get(lane, {}).get("matched_clean"), lane, f"{lane}/control", "clean")
                         for lane in PAIR_LANES)
        if "wireguard" in lanes:
            inspect(raw.get("wireguard", {}).get("matched_clean"), "wireguard", "wireguard/control", "clean")
        compare_paths("clean", first, second, "matched clean: ")
        for channel in ("pose", "chat"):
            compare_delivery(f"unaffected slow {channel} delivery vs candidate clean", candidate, second, channel, 1)


def receipt_identity(row):
    return {key: row[key] for key in ("head", "core", "runner", "inputs_sha256")}


def qualification_gate(sources, identity, expected, mode, route_order=None, input_error=None):
    lanes = FULL_LANES if route_order else PAIR_LANES
    result = {"schema": 1, **identity, "mode": mode, "budget_status": "proposed_not_owner_accepted",
              "receipt_errors": [], "cells": []}
    if route_order:
        result["route_order"] = route_order
    if input_error:
        result["receipt_errors"].append(input_error)
        sources = ()
    expected_keys = set(expected)
    traces = {}
    for path in sources:
        try:
            row = json.loads(path.read_text(encoding="utf-8"))
            key = row["players"], row["profile"], row["repeat"]
            if key not in expected_keys or key in traces:
                raise ValueError(f"unexpected or duplicate pair {key}")
            if (row["schema"] != 1 or row.get("mode") != mode or receipt_identity(row) != identity or
                    not isinstance(row["runs"], dict) or not set(row["runs"]).issubset(lanes)):
                raise ValueError(f"unbound or invalid pair {key}")
            if row.get("route_order") != route_order or (
                    route_order and tuple(row["lane_order"]) != order_for_repeat(route_order, key[2])):
                raise ValueError(f"unexpected full matrix route order for {key}")
            traces[key] = row, digest(path)
        except (OSError, ValueError, KeyError, TypeError) as exc:
            detail = exc.strerror if isinstance(exc, OSError) else str(exc)
            result["receipt_errors"].append(f"{path.parent.name}: {detail}")
    for players, profile, repeat in expected:
        key = players, profile, repeat
        cell = dict(players=players, profile=profile, repeat=repeat, checks=[], failures=[], status="not_assessed")
        if route_order:
            cell["lane_order"] = order_for_repeat(route_order, repeat)
        for lane in lanes:
            cell[lane] = {"status": "not_assessed", "metrics": {}}
        result["cells"].append(cell)
        if key not in traces:
            cell["failures"].append("missing exact-head pair receipt")
            continue
        row, sha = traces[key]
        cell.update(receipt_sha256=sha, kernel=row.get("kernel"), tc=row.get("tc"))
        for lane, run in row["runs"].items():
            try:
                cell[lane] = lane_view(run)
            except (KeyError, TypeError, ValueError) as exc:
                cell[lane] = {"status": "invalid", "metrics": {}, "detail": str(exc)}
                cell["failures"].append(f"{lane}: invalid workload evidence ({exc})")
        metrics = {lane: cell[lane]["metrics"] for lane in lanes}
        cell["candidate_minus_direct"] = differences(metrics)
        if route_order:
            cell["candidate_minus_wireguard"] = differences(metrics, "wireguard")
        try:
            check_pair(cell, row["runs"], lanes)
        except (KeyError, ValueError, TypeError) as exc:
            cell["failures"].append(f"invalid workload evidence: {exc}")
        cell["status"] = "failed" if cell["failures"] else "passed"
    result["passed"] = not (result["receipt_errors"] or any(cell["failures"] for cell in result["cells"]))
    return result


def reduce_focused(sources, identity, input_error=None):
    expected = tuple(cell for shard in FOCUSED for cell in shard)
    result = qualification_gate(sources, identity, expected, "focused", input_error=input_error)
    result["timed_recovery"] = "not_assessed_in_focused_profiles"
    return result


def gate_table(summary):
    def escape(text):
        return str(text).replace("|", r"\|").replace("\n", " ")

    result = ["# Route B proposed-budget gate", "",
              "These are screening thresholds, not owner-accepted release or playtest limits.",
              "Clean, delay and reorder chat p99: candidate ≤ max(direct + 25 ms, 1.25 × direct).",
              "Slow-profile p99 slices are evidence for review; no numeric sustained-growth limit was proposed.", ""]
    if summary["mode"] == "focused":
        result.extend(("Timed recovery is not sampled by the focused profiles. The functional recovery/refusal job is",
                       "separate; the 3 s restore-to-ready p99 is evaluated in the full matrix.", ""))
    lanes = FULL_LANES if summary.get("route_order") else PAIR_LANES
    if summary.get("route_order"):
        result.extend((f"Full-matrix order selector: {summary['route_order']}.",
                       "WireGuard is a matched reference. Candidate thresholds still use direct UDP.", ""))
    headers = ["Players", "Profile", "Repeat", *lanes, "Result", "Reasons"]
    result.extend(("| " + " | ".join(headers) + " |",
                   "| " + " | ".join(("---:", "---", "---:", *("---" for _ in lanes), "---", "---")) + " |"))
    for cell in summary["cells"]:
        row = [cell["players"], cell["profile"], cell["repeat"], *(cell[lane]["status"] for lane in lanes),
               {"passed": "PASS", "failed": "FAIL", "not_assessed": "NOT ASSESSED"}[cell["status"]],
               "; ".join(cell["failures"]) or "-"]
        result.append("| " + " | ".join(map(escape, row)) + " |")
    if summary.get("receipt_errors"):
        result.extend(("", "Receipt errors:"))
        result.extend(f"- {escape(error)}" for error in summary["receipt_errors"])
    return "\n".join(result) + "\n"


def profile_cell(cases, lanes):
    first = cases[0]
    samples, deltas, failures, signals = defaultdict(list), defaultdict(list), defaultdict(Counter), defaultdict(Counter)
    for case in cases:
        pair = {}
        for lane in lanes:
            view = case[lane]
            if view["status"] == "measured":
                pair[lane] = view["metrics"]
                samples[lane].append(pair[lane])
                for state in (view.get("candidate_processes") or {}).values():
                    for event in state.get("failure_status", []):
                        signals[lane][event["reason"]] += 1
            else:
                detail = view.get("detail") or view.get("reason") or view["status"]
                failures[lane][detail] += 1
        if "candidate" in pair:
            for reference in ("direct", "wireguard"):
                if reference in pair:
                    deltas[reference].append(differences(pair, reference))
    return {"players": first["players"], "profile": first["profile"],
            "receipt_sha256_by_repeat": [case.get("receipt_sha256") for case in cases],
            "measured": {lane: len(samples[lane]) for lane in lanes},
            **{lane: grouped(samples[lane]) for lane in lanes},
            **{f"candidate_minus_{lane}": grouped(deltas[lane]) for lane in lanes if lane != "candidate"},
            "lane_failures": failures, "emitted_failure_counts": signals}


def reduce_receipts(sources, identity=None, route_order=None, input_error=None):
    expected = tuple((n, profile, rep) for n in COUNTS for profile in PROFILES for rep in REPETITIONS)
    lanes = FULL_LANES if route_order else PAIR_LANES
    if identity is not None:
        gate = qualification_gate(sources, identity, expected, "qualified-full", route_order, input_error)
        result = {key: gate[key] for key in ("mode", "budget_status", "passed")}
        if route_order:
            result["route_order"] = route_order
        cases = gate["cells"]
        result["gate"] = {"cells": cases, "receipt_errors": gate["receipt_errors"]}
    else:
        identity, cases = historical_cases(sources, set(expected))
        result = {}
    repeats = len(REPETITIONS)
    result.update(schema=1, head=identity["head"], core=identity["core"], hosted_run=identity["runner"],
                  inputs_sha256=identity["inputs_sha256"], repetitions_per_cell=repeats,
                  cells=[profile_cell(cases[i:i + repeats], lanes) for i in range(0, len(cases), repeats)])
    return result


def historical_cases(sources, expected):
    traces = {}
    input_identities = set()
    for path in sources:
        row = json.loads(path.read_text(encoding="utf-8"))
        if row["schema"] != 1 or not isinstance(row["runs"], dict) or set(row["runs"]) != set(PAIR_LANES):
            raise ValueError(f"invalid paired receipt: {path.parent.name}")
        expected_key = row["players"], row["profile"], row["repeat"]
        if expected_key not in expected or expected_key in traces:
            raise ValueError(f"unexpected or duplicate repetition: {expected_key}")
        traces[expected_key] = (row["runs"], digest(path))
        input_identities.add((row["head"], row["core"], row["runner"], tuple(sorted(row["inputs_sha256"].items()))))
    if len(input_identities) != 1 or set(traces) != expected:
        raise ValueError(f"incomplete or mixed-source matrix; missing {sorted(expected - set(traces))}")
    head, core, run_url, binaries = input_identities.pop()
    cases = []
    for n in COUNTS:
        for name in PROFILES:
            for rep in REPETITIONS:
                runs, sha = traces[n, name, rep]
                cases.append(dict(players=n, profile=name, repeat=rep, receipt_sha256=sha,
                                  **{lane: lane_view(run) for lane, run in runs.items()}))
    return dict(head=head, core=core, runner=run_url, inputs_sha256=dict(binaries)), cases


def profile_tables(summary):
    """Reviewer view of the per-run spread; the JSON keeps all metric slices."""
    names = ("join_p50_ms", "other_to_other_pose_p99_ms", "other_to_other_chat_p99_ms",
             "other_to_other_pose_delivery_ratio", "other_to_other_chat_delivery_ratio")

    lanes = FULL_LANES if summary.get("route_order") else PAIR_LANES

    def paths(cell, key):
        def fmt(lane):
            values = cell[lane].get(key)
            if values is None:
                return "—"
            scale = 100 if key.endswith("_ratio") else 1
            mid, lo, hi = (values[k] * scale for k in ("median", "min", "max"))
            return f"{mid:.2f} [{lo:.2f}–{hi:.2f}]"
        return " / ".join(fmt(lane) for lane in lanes)

    result = [f"Values are median [min–max] across repetitions, {' / '.join(lanes)}.",
              "Times are ms; delivery columns are percentages. A dash means no measured sample.", ""]
    for n in COUNTS:
        result.extend((f"### {n} players", "",
                       "| Profile | Runs | Join p50 | Pose p99 | Chat p99 | Pose delivery | Chat delivery |",
                       "| --- | ---: | ---: | ---: | ---: | ---: | ---: |"))
        for cell in summary["cells"]:
            if cell["players"] == n:
                counts = cell["measured"]
                result.append("| " + " | ".join((cell["profile"], "/".join(str(counts[lane]) for lane in lanes),
                                                 *(paths(cell, key) for key in names))) + " |")
        result.append("")
    result.extend(("### Restore-to-ready", "",
                   "Values use the slowest applicable player in each run; imposed outage is excluded.", "",
                   "| Players | Fault | Restore-to-ready (ms) |", "| ---: | --- | ---: |"))
    for cell in summary["cells"]:
        if cell["profile"] in ("outage", "restart"):
            result.append(f"| {cell['players']} | {cell['profile']} | {paths(cell, 'rejoin_restore_to_ready_ms_max')} |")
    return "\n".join(result) + "\n"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("inputs", type=Path)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--markdown-out", type=Path)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--focused", action="store_true", help="screen focused receipts against the proposed budgets")
    mode.add_argument("--qualify-full", action="store_true", help="check the gated full matrix against the proposed budgets")
    parser.add_argument("--head")
    parser.add_argument("--core")
    parser.add_argument("--runner")
    parser.add_argument("--route-order", choices=ROUTE_ORDERS)
    build = parser.add_mutually_exclusive_group()
    build.add_argument("--checksums", type=Path)
    build.add_argument("--input-error")
    args = parser.parse_args()
    if args.route_order and not args.qualify_full:
        parser.error("--route-order requires --qualify-full")
    identity = None
    if args.focused or args.qualify_full:
        if not all((args.head, args.core, args.runner, args.checksums or args.input_error)):
            parser.error("qualification requires --head, --core, --runner and one of --checksums or --input-error")
        binaries = {}
        if args.checksums:
            manifest = {name: sha for sha, name in map(str.split, args.checksums.read_text(encoding="ascii").splitlines())}
            binaries = {key: manifest[name] for key, name in INPUT_FILES.items()}
        identity = {"head": args.head, "core": args.core, "runner": args.runner, "inputs_sha256": binaries}
    sources = sorted(args.inputs.rglob("pair.json"))
    result = (reduce_focused(sources, identity, args.input_error) if args.focused else
              reduce_receipts(sources, identity, args.route_order, args.input_error))
    with args.out.open("x", encoding="utf-8") as out:
        out.write(json.dumps(result, indent=2, sort_keys=True) + "\n")
    if args.markdown_out:
        with args.markdown_out.open("x", encoding="utf-8") as out:
            if args.focused:
                out.write(gate_table(result))
            else:
                out.write(profile_tables(result))
                if args.qualify_full:
                    out.write("\n" + gate_table(result | result["gate"]))
    if identity and not result["passed"]:
        raise SystemExit("Proposed Route B budgets failed; inspect JSON and the gate table")


if __name__ == "__main__":
    main()
