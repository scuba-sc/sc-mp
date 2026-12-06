// SPDX-License-Identifier: GPL-3.0-only
// Live protocol v1 checks. Use --rules-fixture for the two-client rules scenario.
// Build from this directory: clang++ -std=c++20 -O2 -o bridge_selftest bridge_selftest.cpp client.cpp -lws2_32
#include "client.h"
#include <algorithm>
#include <array>
#include <charconv>
#include <chrono>
#include <cstring>
#include <cstdint>
#include <vector>
#include <cstdio>
#include <string>
#include <thread>
#include <utility>

using sc::bridge::Client;
using sc::bridge::Config;

static constexpr char rules_arg[] = "--rules-fixture";

static int failures = 0;
static bool ok(const char* n, bool c)
{
    std::printf("%s %s\n", c ? "ok  " : "FAIL", n);
    if (!c) ++failures;
    return c;
}

static void LegacyTest(const Config& cfg)
{
    Client client(cfg);
    std::string why;
    if (!ok("start", client.Start(&why))) { std::printf("%s\n", why.c_str()); return; }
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
}

static void WireTests()
{

    {
        // WAKE declares no payload. Padding outside that payload is legal v1;
        // a short or partial declared PLAYER_STATES record is not a heartbeat.
        using namespace sc::wire;
        auto wake = Frame(Kind::Wake, nullptr, 0);
        FrameView fv{};
        wake.push_back(0xc3);
        ok("WAKE remains empty with v1 padding", Decode(wake.data(), wake.size(), fv)
            && fv.kind == Kind::Wake && fv.len == 0);

        std::vector<uint8_t> states;
        PutU32(states, 0); PutF64(states, 0); PutF64(states, 0); PutF64(states, 0);
        const auto peers = Frame(Kind::PlayerStates, states.data(), states.size());
        ok("solo PLAYER_STATES snapshot is valid", Decode(peers.data(), peers.size(), fv)
            && DecodeStates(fv, nullptr));
        states.push_back(0);
        const auto malformed = Frame(Kind::PlayerStates, states.data(), states.size());
        ok("PLAYER_STATES rejects partial declared records", Decode(malformed.data(), malformed.size(), fv)
            && !DecodeStates(fv, nullptr));
    }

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

    // Check the parser that the production callback uses, including delimiter and ID edges.
    const auto bag_matches = [](const std::string& payload, int scope, uint64_t id,
                                std::string_view key, std::string_view value) {
        const auto frame = sc::wire::Frame(sc::wire::Kind::StateBag, payload);
        sc::wire::FrameView fv{};
        sc::wire::StateBagView bag{};
        return sc::wire::Decode(frame.data(), frame.size(), fv)
            && fv.kind == sc::wire::Kind::StateBag && sc::wire::DecodeStateBag(fv, bag)
            && bag.scope == scope && bag.id == id && bag.key == key && bag.value == value;
    };
    ok("scoped entity bag preserves delimiters and 64-bit id",
       bag_matches("3:18446744073709551615:door:left=closed:=yes", 3, UINT64_MAX, "door:left", "closed:=yes"));
    ok("scoped player bag accepts pid 0 and an empty value", bag_matches("2:0:key=", 2, 0, "key", ""));
    ok("global bag accepts id 0", bag_matches("1:0:key=value", 1, 0, "key", "value"));
    for (const char* invalid : { "1:1:key=value", "4:0:key=value", "2x:0:key=value",
                                 "2:0x:key=value", "2:-1:key=value", "2::key=value",
                                 "3:18446744073709551616:key=value", "3:42:key", "3:42=key" })
    {
        const auto frame = sc::wire::Frame(sc::wire::Kind::StateBag, std::string(invalid));
        sc::wire::FrameView fv{};
        sc::wire::StateBagView bag{};
        ok(invalid, sc::wire::Decode(frame.data(), frame.size(), fv) && !sc::wire::DecodeStateBag(fv, bag));
    }
}

struct RulesClient {
    using Position = std::array<double, 3>;
    using Event = std::pair<std::string, std::string>;
    struct Bag {
        int scope;
        uint64_t id;
        std::string key, value;
        bool operator==(const Bag&) const = default;
    };
    struct Transform {
        uint64_t id;
        Position xyz;
        bool operator==(const Transform&) const = default;
    };
    struct Spawn {
        Transform transform;
        std::string cls;
        bool operator==(const Spawn&) const = default;
    };

    Client client;
    Client::Handlers handlers;
    std::vector<int32_t> acks;
    std::vector<Event> events;
    std::vector<Bag> bags;
    std::vector<Spawn> spawns;
    std::vector<Transform> moves;
    std::vector<uint64_t> removes;
    std::vector<sc::wire::PeerState> poses;

    explicit RulesClient(const Config& cfg) : client(cfg)
    {
        handlers.user = this;
        handlers.on_ack = [](void* u, const std::string& line) {
            const auto last = line.rfind('|');
            int32_t pid = -1;
            if (last != line.npos && line.find('|') < last)
            {
                const char* end = line.data() + line.size();
                const auto [p, ec] = std::from_chars(line.data() + last + 1, end, pid);
                if (ec != std::errc{} || p != end) pid = -1;
            }
            static_cast<RulesClient*>(u)->acks.push_back(pid);
        };
        handlers.on_event = [](void* u, const std::string& name, const std::string& payload) {
            static_cast<RulesClient*>(u)->events.emplace_back(name, payload);
        };
        handlers.on_bag_scoped = [](void* u, int scope, uint64_t id, const std::string& key, const std::string& value) {
            static_cast<RulesClient*>(u)->bags.push_back({scope, id, key, value});
        };
        handlers.on_entity_spawn = [](void* u, uint64_t id, const std::string& cls, double x, double y, double z) {
            static_cast<RulesClient*>(u)->spawns.push_back({{id, {x, y, z}}, cls});
        };
        handlers.on_entity_move = [](void* u, uint64_t id, double x, double y, double z) {
            static_cast<RulesClient*>(u)->moves.push_back({id, {x, y, z}});
        };
        handlers.on_entity_remove = [](void* u, uint64_t id) {
            static_cast<RulesClient*>(u)->removes.push_back(id);
        };
        handlers.on_peers = [](void* u, const std::vector<sc::wire::PeerState>& states) {
            static_cast<RulesClient*>(u)->poses = states;
        };
    }

    bool HasCreateBags(uint64_t entity_id) const
    {
        return std::find(bags.begin(), bags.end(), Bag{1, 0, "phase", "active"}) != bags.end()
            && std::find(bags.begin(), bags.end(), Bag{3, entity_id, "fixture", "present"}) != bags.end();
    }
};

static void RulesFixture(const Config& cfg)
{
    using namespace std::chrono_literals;
    using Clock = std::chrono::steady_clock;
    RulesClient first(cfg), second(cfg);
    std::string why;

    const auto pump_until = [&](auto ready) {
        const auto end = Clock::now() + 2s;
        do {
            first.client.Pump(first.handlers);
            second.client.Pump(second.handlers);
            if (ready()) return true;
            std::this_thread::sleep_for(10ms);
        } while (Clock::now() < end);
        return false;
    };

    if (!ok("rules first opens socket", first.client.Start(&why))) { std::printf("%s\n", why.c_str()); return; }
    if (!ok("rules first sends HELLO", first.client.Hello("bridge-first"))) return;
    if (!ok("rules first gets ACK and join event", pump_until([&] {
        return !first.acks.empty() && !first.events.empty();
    }) && first.acks.size() == 1 && first.acks[0] >= 0)) return;
    const int32_t first_pid = first.acks.front();
    const RulesClient::Event first_join{"bridge", "joined:" + std::to_string(first_pid)};
    const RulesClient::Event created{"bridge", "created"};
    if (!ok("rules first join event identifies its ACK pid", first.events == std::vector{first_join})) return;

    if (!ok("rules resends HELLO", first.client.Hello("bridge-first"))) return;
    if (!ok("rules duplicate HELLO ACK keeps same pid", pump_until([&] { return first.acks.size() >= 2; })
        && first.acks == std::vector{first_pid, first_pid})) return;

    if (!ok("rules first sends create", first.client.Chat("/bridge-create"))) return;
    if (!ok("rules first receives spawn, bags and create event", pump_until([&] {
        return !first.spawns.empty() && first.HasCreateBags(first.spawns.front().transform.id)
            && std::find(first.events.begin(), first.events.end(), created) != first.events.end();
    }))) return;
    const uint64_t entity_id = first.spawns.front().transform.id;
    const RulesClient::Spawn spawned{{entity_id, {1, 2, 3}}, "fixture_prop"};
    if (!ok("rules live spawn class and position", entity_id != 0 && first.spawns == std::vector{spawned})) return;

    if (!ok("rules late client opens socket", second.client.Start(&why))) { std::printf("%s\n", why.c_str()); return; }
    if (!ok("rules late client sends HELLO", second.client.Hello("bridge-late"))) return;
    if (!ok("rules late client gets ACK and join event", pump_until([&] {
        return !second.acks.empty() && !second.events.empty();
    }) && second.acks.size() == 1 && second.acks[0] >= 0 && second.acks[0] != first_pid)) return;
    const int32_t second_pid = second.acks.front();
    const RulesClient::Event second_join{"bridge", "joined:" + std::to_string(second_pid)};

    pump_until([&] { return !second.spawns.empty() && second.HasCreateBags(entity_id); });
    ok("rules late snapshot spawn matches live spawn", second.spawns == std::vector{spawned});
    ok("rules late snapshot includes global and matching entity bags", second.HasCreateBags(entity_id));

    const RulesClient::Position first_pose{12.5, -8, 4}, second_pose{-5, 17.5, 3};
    const auto has_both_poses = [&](const RulesClient& client) {
        const auto match = [](const sc::wire::PeerState& state, int32_t pid, const RulesClient::Position& xyz) {
            return state.pid == pid && RulesClient::Position{state.x, state.y, state.z} == xyz;
        };
        const auto& poses = client.poses;
        return poses.size() == 2 &&
            ((match(poses[0], first_pid, first_pose) && match(poses[1], second_pid, second_pose)) ||
             (match(poses[1], first_pid, first_pose) && match(poses[0], second_pid, second_pose)));
    };
    const bool sent_first = first.client.SendPose(first_pose[0], first_pose[1], first_pose[2]);
    const bool sent_second = second.client.SendPose(second_pose[0], second_pose[1], second_pose[2]);
    ok("rules both pose callbacks receive the two exact pid/position records", sent_first && sent_second
       && pump_until([&] { return has_both_poses(first) && has_both_poses(second); }));

    if (!ok("rules first sends move", first.client.Chat("/bridge-move"))) return;
    const RulesClient::Transform moved{entity_id, {-4, 5, 6}};
    ok("rules move callback gets the exact entity and vector on both clients",
       pump_until([&] { return !first.moves.empty() && !second.moves.empty(); })
       && first.moves == std::vector{moved} && second.moves == std::vector{moved});

    if (!ok("rules first sends remove", first.client.Chat("/bridge-remove"))) return;
    ok("rules remove callback gets the exact entity on both clients",
       pump_until([&] { return !first.removes.empty() && !second.removes.empty(); })
       && first.removes == std::vector{entity_id} && second.removes == std::vector{entity_id});
    ok("rules directed events stay with their recipients; duplicate HELLO does not join again",
       first.events == std::vector{first_join, created} && second.events == std::vector{second_join});
}

int main(int argc, char** argv)
{
    const bool fixture = argc == 4 && std::string_view(argv[3]) == rules_arg;
    const char* host = argc > 1 ? argv[1] : "127.0.0.1";
    int port = 7777;
    bool port_ok = true;
    if (argc > 2)
    {
        const std::string_view arg(argv[2]);
        const auto [end, ec] = std::from_chars(arg.data(), arg.data() + arg.size(), port);
        port_ok = ec == std::errc{} && end == arg.data() + arg.size() && port >= 1 && port <= 65535;
    }
    if (!port_ok || (argc > 3 && !fixture))
    {
        std::fprintf(stderr, "Usage: %s [host [port [%s]]]\n", argv[0], rules_arg);
        return 2;
    }

    Config cfg;
    cfg.host = host; cfg.port = uint16_t(port);
    if (fixture) RulesFixture(cfg);
    else LegacyTest(cfg);
    WireTests();
    std::printf(failures == 0 ? "BRIDGE SELFTEST PASS\n" : "%d FAILURES\n", failures);
    return failures == 0 ? 0 : 1;
}
