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
    if (Running()) return true;
    if (cfg_.host.empty()) { *why = "bridge.host is empty"; return false; }

#ifdef _WIN32
    WSADATA d{};
    if (::WSAStartup(MAKEWORD(2, 2), &d) != 0) { *why = "WSAStartup failed"; return false; }
#endif
    sock_ = ::socket(AF_INET, SOCK_DGRAM, 0);
    if (sock_ == SC_BRIDGE_INVALID)
    {
#ifdef _WIN32
        ::WSACleanup();
#endif
        *why = "socket() failed";
        return false;
    }
    const auto fail = [&](const char* reason) {
        Close();
        *why = reason;
        return false;
    };
    sockaddr_in endpoint{};
    endpoint.sin_family = AF_INET;
    endpoint.sin_port = htons(cfg_.port);
    if (::inet_pton(AF_INET, cfg_.host.c_str(), &endpoint.sin_addr) != 1)
        return fail("bridge.host is not an IPv4 address");

#ifdef _WIN32
    u_long on = 1;
    if (::ioctlsocket(sock_, FIONBIO, &on) != 0) return fail("setting UDP non-blocking mode failed");
#else
    const int flags = ::fcntl(sock_, F_GETFL);
    if (flags < 0 || ::fcntl(sock_, F_SETFL, flags | O_NONBLOCK) < 0)
        return fail("setting UDP non-blocking mode failed");
#endif
    // UDP connect associates the peer without a handshake and filters incoming source endpoints.
    if (::connect(sock_, reinterpret_cast<const sockaddr*>(&endpoint), sizeof endpoint) != 0)
        return fail("connecting UDP socket failed");
    return true;
}

static void CloseSocket(sc_bridge_sock sock)
{
    if (sock == SC_BRIDGE_INVALID) return;
#ifdef _WIN32
    ::closesocket(sock);
    ::WSACleanup();
#else
    ::close(sock);
#endif
}

bool Client::Restart(std::string* why)
{
    // Keep the previous local port occupied while the replacement gets its port.
    // No data is sent until that previous endpoint has been closed.
    const auto old = std::exchange(sock_, SC_BRIDGE_INVALID);
    const bool opened = Start(why);
    CloseSocket(old);
    return opened;
}

void Client::Close()
{
    CloseSocket(std::exchange(sock_, SC_BRIDGE_INVALID));
}

bool Client::SendBytes(const uint8_t* f, size_t size)
{
    return Running() && size &&
        ::send(sock_, reinterpret_cast<const char*>(f), int(size), 0) == int(size);
}

bool Client::Hello(const std::string& playerName)
{
    return SendBytes(wire::Frame(wire::Kind::Hello, wire::HelloPayload(playerName, cfg_.password)));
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

bool Client::Wake()
{
    constexpr uint8_t frame[] = {uint8_t(wire::Kind::Wake), 0, 0};
    return SendBytes(frame, sizeof frame);
}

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
        switch (fv.kind)
        {
            case wire::Kind::HelloAck:
                if (!wire::ValidHelloAck(wire::TextView(fv))) continue;
                if (h.on_ack) h.on_ack(h.user, wire::Text(fv));
                break;
            case wire::Kind::Chat:
                if (!fv.len) continue;
                if (h.on_chat) h.on_chat(h.user, wire::Text(fv));
                break;
            case wire::Kind::StateBag:
            {
                wire::StateBagView bag{};
                if (!wire::DecodeStateBag(fv, bag)) continue;
                if (h.on_bag_scoped)
                    h.on_bag_scoped(h.user, bag.scope, bag.id, std::string(bag.key), std::string(bag.value));
                break;
            }
            case wire::Kind::ClientEvent:
            {
                const auto t = wire::TextView(fv);
                const size_t nl = t.find('\n');
                if (nl == t.npos || nl == 0) continue;
                if (h.on_event) h.on_event(h.user, std::string(t.substr(0, nl)), std::string(t.substr(nl + 1)));
                break;
            }
            case wire::Kind::PlayerStates:
            {
                std::vector<wire::PeerState> peers;
                if (!wire::DecodeStates(fv, h.on_peers ? &peers : nullptr)) continue;
                if (h.on_peers) h.on_peers(h.user, peers);
                break;
            }
            case wire::Kind::EntitySpawn:
            {
                // [u64 id][f64 x][f64 y][f64 z][class]
                if (fv.len <= 32) continue;
                const uint64_t id = wire::GetU64(fv.payload);
                double c[3];
                const std::string_view cls(reinterpret_cast<const char*>(fv.payload + 32), fv.len - 32);
                if (!id || !wire::ReadPosition(fv.payload + 8, c) || cls.find('\0') != cls.npos) continue;
                if (h.on_entity_spawn) h.on_entity_spawn(h.user, id, std::string(cls), c[0], c[1], c[2]);
                break;
            }
            case wire::Kind::EntityRemove:
                if (fv.len != 8 || !wire::GetU64(fv.payload)) continue;
                if (h.on_entity_remove) h.on_entity_remove(h.user, wire::GetU64(fv.payload));
                break;
            case wire::Kind::EntityMove:
            {
                if (fv.len != 32) continue;
                const uint64_t id = wire::GetU64(fv.payload);
                double c[3];
                if (!id || !wire::ReadPosition(fv.payload + 8, c)) continue;
                if (h.on_entity_move) h.on_entity_move(h.user, id, c[0], c[1], c[2]);
                break;
            }
            default:
                continue; // client-only message, not evidence of server admission
        }
        ++handled;
    }
    return handled;
}

} // namespace sc::bridge
