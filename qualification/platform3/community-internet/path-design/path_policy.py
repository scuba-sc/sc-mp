# SPDX-License-Identifier: GPL-3.0-only
"""Reference decisions over trusted, current observations; no I/O or runtime use."""

from dataclasses import dataclass
from enum import Enum


class Permission(Enum):
    NONE = "none"
    DIAL = "dial"
    FORWARD_CORE = "forward_core"
    CO_PRESENCE = "co_presence"


@dataclass(frozen=True)
class Tunnel:
    helper: str
    pinned_identity: bool
    player_authorized: bool
    role: str
    tunnel_version: int
    core_wire_version: int
    generation: int


@dataclass(frozen=True)
class Relay:
    helper: str
    authenticated_peer: int | None
    role: str
    generation: int
    current_player_seat: bool


@dataclass(frozen=True)
class Evidence:
    # Positive host admission includes the launcher sandbox; None is unknown.
    offline_admitted: bool | None = None
    source: str | None = None
    consent_for: str | None = None
    invite_current: bool = False
    live_helper: str | None = None
    verified_helper: str | None = None
    socket_open: bool = False
    handoff_for: str | None = None
    tunnel: Tunnel | None = None
    relay: Relay | None = None


@dataclass(frozen=True)
class Decision:
    offline_allowed: bool
    route: Permission
    reason: str


def assess(evidence: Evidence) -> Decision:
    """Give the highest permission currently supported, never game authority.

    Helper IDs denote trusted launch incarnations, not socket addresses or
    PIDs. A handoff observation covers the verified endpoint pair and the
    volatile Core credential. Terminal events retire the attempt's consent.
    """
    if evidence.offline_admitted is not True:
        return Decision(False, Permission.NONE, "sandbox_refused")
    if evidence.source is None:
        return Decision(True, Permission.NONE, "offline")
    if evidence.consent_for is None:
        return Decision(True, Permission.NONE, "no_consent")
    if evidence.source != "invite":
        return Decision(True, Permission.NONE, "unknown_source")
    if not evidence.invite_current:
        return Decision(True, Permission.NONE, "invite_not_current")
    helper = evidence.live_helper
    if helper is None:
        return Decision(True, Permission.NONE, "helper_unavailable")
    if evidence.consent_for != helper:
        return Decision(True, Permission.NONE, "stale_consent")
    if evidence.verified_helper != helper:
        return Decision(True, Permission.NONE, "helper_unverified")

    tunnel = evidence.tunnel
    if tunnel is None or tunnel.helper != helper:
        return Decision(True, Permission.DIAL, "verify_gateway")
    if not tunnel.pinned_identity:
        return Decision(True, Permission.NONE, "gateway_identity")
    if tunnel.role != "player" or (tunnel.tunnel_version, tunnel.core_wire_version, tunnel.generation) != (1, 1, 2):
        return Decision(True, Permission.NONE, "tunnel_incompatible")
    if not tunnel.player_authorized:
        return Decision(True, Permission.NONE, "invite_refused")
    if not evidence.socket_open or evidence.handoff_for != helper:
        return Decision(True, Permission.NONE, "handoff_unverified")

    # The tunnel must carry the Core handshake before co-presence is usable.
    relay = evidence.relay
    if relay is None or relay.helper != helper:
        return Decision(True, Permission.FORWARD_CORE, "verify_relay")
    if relay.authenticated_peer != 1 or relay.role != "relay" or relay.generation != 2:
        return Decision(True, Permission.NONE, "relay_incompatible")
    if not relay.current_player_seat:
        return Decision(True, Permission.FORWARD_CORE, "await_roster")
    return Decision(True, Permission.CO_PRESENCE, "joined")
