// SPDX-License-Identifier: GPL-3.0-only
// Self-test for ScBridge: parses config, then speaks protocol v1 against a live sc-server.
// Build: clang++ -std=c++20 -O2 -o bridge_selftest bridge_selftest.cpp sc_bridge/client.cpp -lws2_32
#include "client.h"
#include <chrono>
#include <cstring>
#include <cstdint>
#include <vector>
#include <cstdio>
#include <string>
#include <thread>

static int failures = 0;
static void ok(const char* n, bool c) { std::printf("%s %s\n", c ? "ok  " : "FAIL", n); if (!c) ++failures; }

int main(int argc, char** argv)
{
    const char* host = argc > 1 ? argv[1] : "127.0.0.1";
    const int port = argc > 2 ? std::atoi(argv[2]) : 7777;

    sc::bridge::Config cfg; std::string why;
    ok("parse enabled", sc::bridge::Parse("bridge.enabled=1\nbridge.host=127.0.0.1\nbridge.port=7778", &cfg, &why) && cfg.enabled && cfg.port == 7778);
    ok("parse bad port", !sc::bridge::Parse("bridge.port=0", &cfg, &why));
    ok("parse comment", sc::bridge::Parse("; c\nbridge.pose_hz=10", &cfg, &why) && cfg.pose_hz == 10.0);

    cfg.enabled = true; cfg.host = host; cfg.port = uint16_t(port);
    sc::bridge::Client client(cfg);
    ok("start", client.Start(&why));
    bool acked = false;
    for (int a = 0; a < 5 && !acked; ++a)
    {
        client.Hello("selftest");
        for (int i = 0; i < 5 && !acked; ++i)
        {
            sc::bridge::Client::Handlers h;
            h.on_ack = [](void* u, const std::string& line) { *(bool*)u = !line.empty(); };
            h.user = &acked;
            client.Pump(h);
            if (!acked) std::this_thread::sleep_for(std::chrono::milliseconds(120));
        }
    }
    ok("hello ack", acked);

    // Chat round trip. Not "/count": that command only exists in freeroam, so a selftest
    // pointed at any other mode (patrol, station) would fail for a reason unrelated to the
    // bridge. Every shipped mode answers an unknown command with something on the chat
    // channel -- station.lua did not until it was given a fallback, which is what this check
    // found (1 FAILURE, "chat round trip"), rather than being relaxed to pass.
    bool chatted = false;
    for (int a = 0; a < 4 && !chatted; ++a)
    {
        client.Chat("/bridge-selftest-ping");
        for (int i = 0; i < 5 && !chatted; ++i)
        {
            sc::bridge::Client::Handlers h;
            h.user = &chatted;
            h.on_chat = [](void* u, const std::string& text)
            { if (!text.empty()) *(bool*)u = true; };
            client.Pump(h);
            if (!chatted) std::this_thread::sleep_for(std::chrono::milliseconds(120));
        }
    }
    ok("chat round trip", chatted);

    // Authored wire fixture: no game class or game data is required.
    {
        constexpr char fixtureClass[] = "fixture_prop";
        std::vector<uint8_t> payload; sc::wire::PutEntitySpawn(payload, 42, 1.5, 2.5, 3.5, fixtureClass);
        auto f = sc::wire::Frame(sc::wire::Kind::EntitySpawn, payload.data(), payload.size());
        sc::wire::FrameView fv{};
        const bool decoded = sc::wire::Decode(f.data(), f.size(), fv) && fv.kind == sc::wire::Kind::EntitySpawn;
        ok("entity spawn frame decodes", decoded && fv.len == 32 + sizeof(fixtureClass) - 1);
        ok("entity spawn id", decoded && sc::wire::GetU64(fv.payload) == 42);
        double got[3]{};
        for (int k = 0; k < 3; ++k) { uint64_t u = sc::wire::GetU64(fv.payload + 8 + 8 * k); std::memcpy(&got[k], &u, 8); }
        ok("entity spawn position", decoded && got[0] == 1.5 && got[1] == 2.5 && got[2] == 3.5);
        ok("entity spawn class", decoded && std::string((const char*)fv.payload + 32, fv.len - 32) == fixtureClass);
        // a truncated entity frame is rejected, not misread
        sc::wire::FrameView short_fv{};
        ok("entity spawn short frame ignored", sc::wire::Decode(f.data(), 20, short_fv) == false);

        // EntityMove: the kind ceiling used to be a literal, so this frame was dropped unseen.
        std::vector<uint8_t> mv; sc::wire::PutU64(mv, 9);
        sc::wire::PutF64(mv, 7.5); sc::wire::PutF64(mv, -1.5); sc::wire::PutF64(mv, 0.25);
        auto mf = sc::wire::Frame(sc::wire::Kind::EntityMove, mv.data(), mv.size());
        sc::wire::FrameView mfv{};
        ok("entity move frame decodes", sc::wire::Decode(mf.data(), mf.size(), mfv)
            && mfv.kind == sc::wire::Kind::EntityMove && mfv.len == 32
            && sc::wire::GetU64(mfv.payload) == 9);
    }

    // Damage: the frame the plugin sends is a CLIENT_EVENT named "damage" whose payload is
    // "kind:id:amount", which the server splits to raise OnPlayerDamage / OnPlayerDeath.
    {
        auto f = sc::wire::Frame(sc::wire::Kind::ClientEvent, std::string("damage\ne:42:12.500"));
        sc::wire::FrameView dfv{};
        const bool dec = sc::wire::Decode(f.data(), f.size(), dfv) && dfv.kind == sc::wire::Kind::ClientEvent;
        const std::string t = dec ? sc::wire::Text(dfv) : "";
        const size_t nl = t.find('\n');
        ok("damage is a client event", dec && t.substr(0, nl) == "damage");
        const std::string body = nl == std::string::npos ? "" : t.substr(nl + 1);
        const size_t c1 = body.find(':'), c2 = body.find(':', c1 + 1);
        ok("damage payload splits", c1 == 1 && c2 != std::string::npos
            && body[0] == 'e' && std::strtoull(body.substr(c1 + 1, c2 - c1 - 1).c_str(), nullptr, 10) == 42);
    }

    // Scoped bags: "scope:id:key=value" must split into the three fields a client routes on.
    {
        auto f = sc::wire::Frame(sc::wire::Kind::StateBag, std::string("3:42:locked=1"));
        sc::wire::FrameView bfv{};
        ok("scoped bag decodes", sc::wire::Decode(f.data(), f.size(), bfv)
            && bfv.kind == sc::wire::Kind::StateBag);
        const std::string t = sc::wire::Text(bfv);
        const size_t eq = t.find('=');
        const std::string left = t.substr(0, eq);
        const size_t c1 = left.find(':'), c2 = left.find(':', c1 + 1);
        ok("scoped bag has two colons", c1 != std::string::npos && c2 != std::string::npos);
        const int scope = std::atoi(left.substr(0, c1).c_str());
        const uint64_t id = std::strtoull(left.substr(c1 + 1, c2 - c1 - 1).c_str(), nullptr, 10);
        ok("scoped bag fields", scope == 3 && id == 42 && left.substr(c2 + 1) == "locked"
            && t.substr(eq + 1) == "1");
    }
    client.Close();
    std::printf(failures == 0 ? "BRIDGE SELFTEST PASS\n" : "%d FAILURES\n", failures);
    return failures == 0 ? 0 : 1;
}
