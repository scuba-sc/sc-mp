// Self-test for ScBridge: parses config, then speaks protocol v1 against a live sc-server.
// Build: clang++ -std=c++20 -O2 -o bridge_selftest bridge_selftest.cpp sc_bridge/client.cpp -lws2_32
#include "client.h"
#include <chrono>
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

    bool chatted = false;
    for (int a = 0; a < 4 && !chatted; ++a)
    {
        client.Chat("/count");
        for (int i = 0; i < 5 && !chatted; ++i)
        {
            sc::bridge::Client::Handlers h;
            h.user = &chatted;
            h.on_chat = [](void* u, const std::string& text)
            { if (text.rfind("entities=", 0) == 0) *(bool*)u = true; };
            client.Pump(h);
            if (!chatted) std::this_thread::sleep_for(std::chrono::milliseconds(120));
        }
    }
    ok("chat /count", chatted);
    client.Close();
    std::printf(failures == 0 ? "BRIDGE SELFTEST PASS\n" : "%d FAILURES\n", failures);
    return failures == 0 ? 0 : 1;
}
