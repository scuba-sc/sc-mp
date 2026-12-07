// SPDX-License-Identifier: GPL-3.0-only
// ScBridge implementation. No threads: every call is non-blocking and safe from the plugin's
// frame hook. See client.h for the contract.
#include "client.h"
#include <cstring>
#include <cstdio>
#ifndef _WIN32
#include <fcntl.h>
#endif

namespace sc::bridge {

bool Client::Start(std::string* why)
{
#ifdef _WIN32
    static bool wsa = false;
    if (!wsa)
    {
        WSADATA d{};
        if (WSAStartup(MAKEWORD(2, 2), &d) != 0) { *why = "WSAStartup failed"; return false; }
        wsa = true;
    }
#endif
    if (cfg_.host.empty()) { *why = "bridge.host is empty"; return false; }
    sock_ = ::socket(AF_INET, SOCK_DGRAM, 0);
    if (sock_ == SC_BRIDGE_INVALID) { *why = "socket() failed"; return false; }
    ep_ = sockaddr_in{};
    ep_.sin_family = AF_INET;
    ep_.sin_port = htons(cfg_.port);
    if (::inet_pton(AF_INET, cfg_.host.c_str(), &ep_.sin_addr) != 1)
    { *why = "bridge.host is not an IPv4 address"; Close(); return false; }
    // non-blocking receives
#ifdef _WIN32
    u_long on = 1; ioctlsocket(sock_, FIONBIO, &on);
#else
    int flags = fcntl(sock_, F_GETFL, 0); fcntl(sock_, F_SETFL, flags | O_NONBLOCK);
#endif
    return true;
}

void Client::Close()
{
    if (sock_ != SC_BRIDGE_INVALID)
    {
#ifdef _WIN32
        closesocket(sock_);
#else
        ::close(sock_);
#endif
        sock_ = SC_BRIDGE_INVALID;
    }
}

bool Client::SendBytes(const std::vector<uint8_t>& f)
{
    if (sock_ == SC_BRIDGE_INVALID || f.empty()) return false;
    return ::sendto(sock_, reinterpret_cast<const char*>(f.data()), int(f.size()), 0,
                    reinterpret_cast<const sockaddr*>(&ep_), sizeof ep_) == int(f.size());
}

bool Client::Hello(const std::string& playerName)
{
    helloName_ = playerName;
    saidHello_ = SendBytes(wire::Frame(wire::Kind::Hello, wire::HelloPayload(playerName, cfg_.password)));
    return saidHello_;
}

bool Client::Chat(const std::string& text) { return SendBytes(wire::Frame(wire::Kind::Chat, text)); }

bool Client::SendEvent(const std::string& name, const std::string& payload)
{
    return SendBytes(wire::Frame(wire::Kind::ClientEvent, name + "\n" + payload));
}

bool Client::Damage(char victimKind, uint64_t victimId, double amount) {
    char buf[64];
    std::snprintf(buf,sizeof(buf),"%c:%llu:%.3f",victimKind,
        (unsigned long long)victimId,amount);
    return SendEvent("damage",buf);
}

bool Client::SendPose(double x, double y, double z) { return SendBytes(wire::PlayerState(x, y, z)); }

int Client::Pump(const Handlers& h)
{
    if (sock_ == SC_BRIDGE_INVALID) return 0;
    int handled = 0;
    uint8_t buf[2048];
    for (int i = 0; i < 32; ++i)
    {
        const int n = ::recv(sock_, reinterpret_cast<char*>(buf), int(sizeof buf), 0);
        if (n <= 0) break;
        wire::FrameView fv{};
        if (!wire::Decode(buf, size_t(n), fv)) continue;
        ++handled;
        switch (fv.kind)
        {
            case wire::Kind::HelloAck:
                if (h.on_ack) h.on_ack(h.user, wire::Text(fv));
                break;
            case wire::Kind::Chat:
                if (h.on_chat) h.on_chat(h.user, wire::Text(fv));
                break;
            case wire::Kind::StateBag:
            {
                const std::string t = wire::Text(fv);
                const size_t eq = t.find('=');
                if (eq != std::string::npos && h.on_bag) h.on_bag(h.user, t.substr(0, eq), t.substr(eq + 1));
                break;
            }
            case wire::Kind::ClientEvent:
            {
                const std::string t = wire::Text(fv);
                const size_t nl = t.find('\n');
                if (nl != std::string::npos && h.on_event) h.on_event(h.user, t.substr(0, nl), t.substr(nl + 1));
                break;
            }
            case wire::Kind::PlayerStates:
                if (h.on_peers) h.on_peers(h.user, wire::DecodeStates(fv));
                break;
            case wire::Kind::EntitySpawn:
            {
                // [u64 id][f64 x][f64 y][f64 z][class] -- a short frame is ignored, not guessed at
                if (fv.len < 32) break;
                const uint64_t id = wire::GetU64(fv.payload);
                double c[3];
                for (int k = 0; k < 3; ++k)
                {
                    uint64_t u = wire::GetU64(fv.payload + 8 + 8 * k);
                    std::memcpy(&c[k], &u, 8);
                }
                const std::string cls(reinterpret_cast<const char*>(fv.payload + 32), fv.len - 32);
                if (h.on_entity_spawn) h.on_entity_spawn(h.user, id, cls, c[0], c[1], c[2]);
                break;
            }
            case wire::Kind::EntityRemove:
                if (fv.len >= 8 && h.on_entity_remove) h.on_entity_remove(h.user, wire::GetU64(fv.payload));
                break;
            case wire::Kind::EntityMove:
            {
                if (fv.len < 32) break;
                double c[3];
                for (int k = 0; k < 3; ++k)
                {
                    uint64_t u = wire::GetU64(fv.payload + 8 + 8 * k);
                    std::memcpy(&c[k], &u, 8);
                }
                if (h.on_entity_move) h.on_entity_move(h.user, wire::GetU64(fv.payload), c[0], c[1], c[2]);
                break;
            }
            default:
                break;
        }
    }
    return handled;
}

} // namespace sc::bridge
