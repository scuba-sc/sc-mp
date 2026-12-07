// SPDX-License-Identifier: GPL-3.0-only
// sco-relay: the program. It reads one config file, hosts one sco.net session on one UDP port
// until it gets SIGTERM or SIGINT, then tells the players the session is over, prints a last
// stats line and exits 0. Everything it does besides wiring is in the other files of server/.
//
//     sco-relay [--loopback] <config-file>
//     sco-relay --check-config <config-file>
//
// Normal mode exits 0 after a clean stop, 1 when it cannot start, and 2 when invoked incorrectly.
// --check-config exits 0 for a valid config, 1 when it is invalid, and 2 when invoked incorrectly.
#include "address_rule.h"
#include "config.h"
#include "log.h"
#include "net_boundary.h"
#include "run_loop.h"
#include "session.h"
#include <chrono>
#include <cstdint>
#include <cstdio>
#include <memory>
#include <signal.h>
#include <string>
#include <string_view>
#ifdef _WIN32
#define WIN32_LEAN_AND_MEAN
#define NOMINMAX
#include <windows.h>
#endif

namespace {

using sco::relay::LogLevel;
// The Route B gateway holds a relay seat for this exact Core timeout.
constexpr uint32_t kRouteProfilePeerTimeoutMs = 30000;

#ifdef _WIN32
HANDLE g_stopEvent = nullptr;
BOOL WINAPI OnConsoleStop(DWORD event) {
    if (event != CTRL_C_EVENT && event != CTRL_BREAK_EVENT && event != CTRL_CLOSE_EVENT) return FALSE;
    SetEvent(g_stopEvent);
    return TRUE;
}
#else
volatile sig_atomic_t g_stopSignal = 0;   // set by the signal handler, read by the loop

void OnStopSignal(int signalNumber) { g_stopSignal = signalNumber; }
#endif

// No SA_RESTART: a signal must cut the wait short so the loop sees it at once.
void InstallStopHandlers() {
#ifdef _WIN32
    SetConsoleCtrlHandler(OnConsoleStop, TRUE);
#else
    struct sigaction action{};
    action.sa_handler = OnStopSignal;
    sigemptyset(&action.sa_mask);
    sigaction(SIGTERM, &action, nullptr);
    sigaction(SIGINT, &action, nullptr);
#endif
}

// The caller's clock for the session: milliseconds that only go forward.
uint64_t NowMs() {
    using namespace std::chrono;
    return static_cast<uint64_t>(duration_cast<milliseconds>(steady_clock::now().time_since_epoch()).count());
}

void PrintUsage(std::FILE* out) {
    std::fprintf(out,
                 "usage: sco-relay [--loopback] <config-file>\n"
                 "       sco-relay --check-config <config-file>\n"
                 "\n"
                 "Hosts one sco.net session on one UDP port. Copy server/sco-relay.example.conf, set the\n"
                 "passphrase and max_players in it, and give the copy as the argument. Stop the server\n"
                 "with Ctrl+C (SIGTERM on POSIX): it tells the players and exits 0.\n"
                 "--loopback binds only to 127.0.0.1 and requires the stock 30-second peer timeout.\n"
                 "--check-config reads and validates a config, prints a short summary, and exits without\n"
                 "opening a socket or starting the relay. Its errors do not echo paths or config values.\n"
                 "A config literally named --check-config can be passed as ./--check-config.\n"
                 "Windows wrappers may append --stop-event <existing-local-event>.\n");
}

void PrintConfigCheckSummary(const sco::relay::Settings& settings) {
    std::fprintf(stdout,
                 "Configuration is valid.\n"
                 "UDP port: %u\n"
                 "Maximum players: %u\n"
                 "Passphrase: configured (not shown)\n"
                 "Additional allowed-address ranges: %zu\n"
                 "Nearby-only forwarding: %s\n"
                 "Preflight only: no socket was opened and the relay was not started.\n",
                 static_cast<unsigned>(settings.port), static_cast<unsigned>(settings.maxPlayers),
                 settings.allowedAddresses.size(), settings.nearbyOnly ? "on" : "off");
}

}  // namespace

#ifdef _WIN32
int wmain(int argc, wchar_t** argv) {
    using Argument = std::wstring_view;
    constexpr auto shortHelp = L"-h", help = L"--help", checkConfig = L"--check-config", loopback = L"--loopback";
#else
int main(int argc, char** argv) {
    using Argument = std::string_view;
    constexpr auto shortHelp = "-h", help = "--help", checkConfig = "--check-config", loopback = "--loopback";
#endif
    if (argc == 2 && (Argument(argv[1]) == shortHelp || Argument(argv[1]) == help)) {
        PrintUsage(stdout);
        return 0;
    }
    if (argc > 1 && Argument(argv[1]) == checkConfig) {
        if (argc != 3) {
            PrintUsage(stderr);
            return 2;
        }
        sco::relay::Settings settings;
        std::string why;
        if (!sco::relay::LoadConfig(argv[2], &settings, &why)) {
            // Validator detail can contain raw paths or invalid values. Keep preflight errors fixed and bounded.
            std::fprintf(stderr,
                         "sco-relay: config check failed; verify the config path and settings. "
                         "No path or config values were printed.\n");
            return 1;
        }
        PrintConfigCheckSummary(settings);
        return 0;
    }
    const bool loopbackOnly = argc > 1 && Argument(argv[1]) == loopback;
    const int configArg = loopbackOnly ? 2 : 1;
    if (argc != configArg + 1
#ifdef _WIN32
        && !(argc == configArg + 3 && Argument(argv[configArg + 1]) == L"--stop-event")
#endif
    ) {
        PrintUsage(stderr);
        return 2;
    }

    sco::relay::Settings settings;
    std::string why;
    const std::filesystem::path configPath(argv[configArg]);
    if (!sco::relay::LoadConfig(configPath, &settings, &why)) {
        if (loopbackOnly) {
            std::fputs("sco-relay: --loopback config invalid; verify the settings and stock peer_timeout_ms of 30000\n",
                       stderr);
        } else {
            std::fprintf(stderr, "sco-relay: %s\n", why.c_str());
        }
        return 1;
    }
    if (loopbackOnly && (settings.peerTimeoutMs != kRouteProfilePeerTimeoutMs ||
                         sco::relay::GetLibraryDefaults().peerTimeoutMs != kRouteProfilePeerTimeoutMs)) {
        std::fputs("sco-relay: --loopback requires the stock peer_timeout_ms of 30000\n", stderr);
        return 1;
    }
    sco::relay::Logger log(settings.logLevel, sco::relay::StderrSink());
    log.Log(LogLevel::Info, "starting with the settings in %s",
            reinterpret_cast<const char*>(configPath.u8string().c_str()));

    // Bind first, so a port that is taken is reported before anything else is set up.
    std::unique_ptr<sco::relay::UdpSocket> socket = sco::relay::UdpSocket::Open(settings.port, loopbackOnly, &why);
    if (!socket) {
        log.Log(LogLevel::Error,
                "cannot listen on UDP port %u: %s. Another program may be using the port. Change 'port' in the "
                "config file, or stop the other program.",
                settings.port, why.c_str());
        return 1;
    }
    log.Log(LogLevel::Info, "listening on UDP port %u", socket->Port());
    if (loopbackOnly) {
        log.Log(LogLevel::Info, "only same-host IPv4 loopback players can reach this listener");
    } else {
        log.Log(LogLevel::Info,
                "players may connect from: %s. Anything from another address is dropped; add ranges to "
                "allowed_addresses to let more players in.",
                sco::relay::DescribeAddressRule(settings.allowedAddresses).c_str());
    }
    log.Log(LogLevel::Info,
            "traffic is signed with the passphrase but not encrypted: players who need privacy should connect "
            "through a VPN");

#ifdef _WIN32
    // A named local event lets an operator/service wrapper stop the process
    // without console injection. Existing events are opened, never replaced.
    g_stopEvent = argc == configArg + 3 ?
        OpenEventW(SYNCHRONIZE | EVENT_MODIFY_STATE, FALSE, argv[configArg + 2]) :
        CreateEventW(nullptr, TRUE, FALSE, nullptr);
    if (!g_stopEvent) { log.Log(LogLevel::Error, "cannot open stop event"); return 1; }
#endif
    sco::relay::RelaySession session(*socket, settings, log);
    if (!session.Start(NowMs(), &why)) {
        log.Log(LogLevel::Error, "cannot start the session: %s", why.c_str());
#ifdef _WIN32
        CloseHandle(g_stopEvent); g_stopEvent = nullptr;
#endif
        return 1;
    }
    InstallStopHandlers();

    sco::relay::RunLoop loop(session, settings, log);
    while (
#ifdef _WIN32
        WaitForSingleObject(g_stopEvent, 0) == WAIT_TIMEOUT
#else
        g_stopSignal == 0
#endif
    ) {
        loop.Pass(NowMs());
        socket->Wait(loop.WaitMs());
    }

#ifdef _WIN32
    SetConsoleCtrlHandler(OnConsoleStop, FALSE);
    CloseHandle(g_stopEvent); g_stopEvent = nullptr;
    log.Log(LogLevel::Info, "received stop event: shutting down");
#else
    log.Log(LogLevel::Info, "received %s: shutting down", g_stopSignal == SIGINT ? "SIGINT" : "SIGTERM");
#endif
    session.Stop("the relay server is shutting down");
    loop.ReportStats(NowMs());
    log.Log(LogLevel::Info, "stopped");
    return 0;
}
