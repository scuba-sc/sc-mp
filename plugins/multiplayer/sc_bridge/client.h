// SPDX-License-Identifier: GPL-3.0-only
#pragma once
// ScBridge: the plugin's client for sc-server protocol v1. Owns one non-blocking UDP socket and
// nothing else; the plugin pumps it from its own frame hook, so no extra thread and no blocking.
// It deliberately does NOT replace the relay: the relay carries poses, this carries rules
// (chat, commands, server events).
#include "config.h"
#include "sc_protocol.h"
#include <cstdint>
#include <string>
#include <vector>
#ifdef _WIN32
#ifndef NOMINMAX
#define NOMINMAX
#endif
#include <winsock2.h>
#include <ws2tcpip.h>
using sc_bridge_sock = SOCKET;
#define SC_BRIDGE_INVALID INVALID_SOCKET
#else
#include <arpa/inet.h>
#include <netinet/in.h>
#include <sys/socket.h>
#include <unistd.h>
using sc_bridge_sock = int;
#define SC_BRIDGE_INVALID (-1)
#endif

namespace sc::bridge {

class Client {
public:
    explicit Client(Config cfg) : cfg_(std::move(cfg)) {}
    ~Client() { Close(); }

    bool Start(std::string* why);
    void Close();
    bool Running() const { return sock_ != SC_BRIDGE_INVALID; }

    // Pump: drains up to 32 datagrams; invokes callbacks for CHAT / STATE_BAG / CLIENT_EVENT /
    // PLAYER_STATES. Returns the number of frames handled.
    struct Handlers {
        void* user = nullptr;
        void (*on_chat)(void*, const std::string& text) = nullptr;
        // Scoped: scope 1 global, 2 player, 3 entity; id 0 for global. The payload is
        // "scope:id:key=value", so a client keeps three bags the way KCD:MP does.
        void (*on_bag_scoped)(void*, int scope, uint64_t id, const std::string& key,
                              const std::string& value) = nullptr;
        // Kept for callers that only want the value; receives scope and id via on_bag_scoped.
        void (*on_bag)(void*, const std::string& key, const std::string& value) = nullptr;
        void (*on_event)(void*, const std::string& name, const std::string& payload) = nullptr;
        void (*on_peers)(void*, const std::vector<wire::PeerState>&) = nullptr;
        void (*on_ack)(void*, const std::string& server_line) = nullptr;
        // Mode-created entities. Server ids are not game ids: the plugin maps one to the other
        // once the entity streams in, so a spawn it cannot place yet is retried, not dropped.
        void (*on_entity_spawn)(void*, uint64_t server_id, const std::string& cls,
                                double x, double y, double z) = nullptr;
        void (*on_entity_remove)(void*, uint64_t server_id) = nullptr;
        // A mode entity moved. The plugin applies it with set_entity_transform once the entity
        // has streamed in, so a moving NPC is visible rather than a statue at its spawn point.
        void (*on_entity_move)(void*, uint64_t server_id, double x, double y, double z) = nullptr;
    };
    int Pump(const Handlers& h);

    // Sends. Return false when not running or the datagram was rejected.
    bool Hello(const std::string& playerName);
    bool Chat(const std::string& text);
    bool SendEvent(const std::string& name, const std::string& payload);
    bool SendPose(double x, double y, double z);
    // Damage: raises OnPlayerDamage / OnPlayerDeath on the server. victimKind is 'e' (a mode
    // entity, by server id) or 'p' (a player, by pid); the server's payload is
    // "victimKind:victimId:amount". Reporting is the client's job because the game's own health
    // is not exposed through a service -- a plugin that tracks health calls this when it drops.
    bool Damage(char victimKind, uint64_t victimId, double amount);

    const Config& Settings() const { return cfg_; }

private:
    bool SendBytes(const std::vector<uint8_t>& frame);
    Config cfg_;
  public:
    const Config& cfg() const { return cfg_; }
  private:
    sc_bridge_sock sock_ = SC_BRIDGE_INVALID;
    sockaddr_in ep_{};
    bool saidHello_ = false;
    std::string helloName_;
};

} // namespace sc::bridge
