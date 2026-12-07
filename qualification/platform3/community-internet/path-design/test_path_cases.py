# SPDX-License-Identifier: GPL-3.0-only
"""Authored case vectors: inputs and expected permissions come from the design."""

from dataclasses import replace
import unittest

from path_policy import Evidence, Relay, Tunnel, assess


JOIN = Evidence(
    offline_admitted=True,
    source="invite",
    join_consent=True,
    invite_current=True,
    helper_live=True,
    socket_open=True,
    handoff_verified=True,
)
TUNNEL = Tunnel(True, True, "player", 1, 1, 2)
RELAY = Relay(1, "relay", 2, True)
CONNECTED = replace(JOIN, tunnel=TUNNEL, relay=RELAY)


class PathCases(unittest.TestCase):
    def assert_decision(self, evidence, expected):
        decision = assess(evidence)
        self.assertEqual((decision.offline_allowed, decision.route.value, decision.reason), expected)

    def test_admission_and_selection(self):
        cases = (
            ("ordinary offline start", Evidence(offline_admitted=True), (True, "none", "offline")),
            ("no consent", replace(CONNECTED, join_consent=False), (True, "none", "no_consent")),
            ("refused sandbox", replace(CONNECTED, offline_admitted=False), (False, "none", "sandbox_refused")),
            ("unknown sandbox", replace(CONNECTED, offline_admitted=None), (False, "none", "sandbox_refused")),
            ("unknown directory data", replace(CONNECTED, source="directory"), (True, "none", "unknown_source")),
        )
        for name, evidence, expected in cases:
            with self.subTest(name=name):
                self.assert_decision(evidence, expected)

    def test_local_socket_alone_grants_neither_a_public_dial_nor_co_presence(self):
        unverified = replace(JOIN, handoff_verified=False)
        self.assert_decision(unverified, (True, "none", "handoff_unverified"))
        # Even cached remote success cannot substitute for a verified local peer.
        self.assert_decision(
            replace(unverified, tunnel=TUNNEL, relay=RELAY), (True, "none", "handoff_unverified")
        )

    def test_readiness_requires_independent_tunnel_and_membership_proof(self):
        stages = (
            (JOIN, (True, "dial", "verify_gateway")),
            (replace(JOIN, tunnel=TUNNEL), (True, "forward_core", "verify_relay")),
            (replace(CONNECTED, relay=replace(RELAY, current_player_seat=False)), (True, "forward_core", "await_roster")),
            (CONNECTED, (True, "co_presence", "joined")),
        )
        for evidence, expected in stages:
            with self.subTest(stage=expected[2]):
                self.assert_decision(evidence, expected)

    def test_wrong_roles_identity_or_generation_refuse(self):
        cases = (
            ("wrong pin", replace(CONNECTED, tunnel=replace(TUNNEL, pinned_identity=False)), "gateway_identity"),
            ("wrong tunnel role", replace(CONNECTED, tunnel=replace(TUNNEL, role="relay")), "tunnel_incompatible"),
            ("wrong tunnel version", replace(CONNECTED, tunnel=replace(TUNNEL, tunnel_version=2)), "tunnel_incompatible"),
            ("wrong Core wire", replace(CONNECTED, tunnel=replace(TUNNEL, core_wire_version=2)), "tunnel_incompatible"),
            ("wrong app generation", replace(CONNECTED, tunnel=replace(TUNNEL, generation=1)), "tunnel_incompatible"),
            ("invite denied", replace(CONNECTED, tunnel=replace(TUNNEL, player_authorized=False)), "invite_refused"),
            ("unverified Core peer", replace(CONNECTED, relay=replace(RELAY, authenticated_peer=None)), "relay_incompatible"),
            ("wrong Core peer", replace(CONNECTED, relay=replace(RELAY, authenticated_peer=2)), "relay_incompatible"),
            ("wrong relay role", replace(CONNECTED, relay=replace(RELAY, role="player")), "relay_incompatible"),
            ("wrong roster generation", replace(CONNECTED, relay=replace(RELAY, generation=1)), "relay_incompatible"),
        )
        for name, evidence, reason in cases:
            with self.subTest(name=name):
                self.assert_decision(evidence, (True, "none", reason))

    def test_helper_loss_preserves_offline_play_and_restart_needs_fresh_join(self):
        self.assert_decision(CONNECTED, (True, "co_presence", "joined"))
        # Loss must take effect even if socket and remote observations lag.
        self.assert_decision(replace(CONNECTED, helper_live=False), (True, "none", "helper_unavailable"))
        restarted = replace(JOIN, join_consent=False, handoff_verified=False)
        self.assert_decision(restarted, (True, "none", "no_consent"))
        self.assert_decision(replace(restarted, join_consent=True), (True, "none", "handoff_unverified"))
        self.assert_decision(JOIN, (True, "dial", "verify_gateway"))

    def test_revocation_or_sandbox_loss_invalidates_previously_ready_path(self):
        self.assert_decision(CONNECTED, (True, "co_presence", "joined"))
        self.assert_decision(replace(CONNECTED, invite_current=False), (True, "none", "invite_not_current"))
        self.assert_decision(replace(CONNECTED, offline_admitted=None), (False, "none", "sandbox_refused"))


if __name__ == "__main__":
    unittest.main()
