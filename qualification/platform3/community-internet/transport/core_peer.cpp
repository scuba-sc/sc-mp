// SPDX-License-Identifier: GPL-3.0-only
// A game-free endpoint using the same Core transport and application wire as
// the plugin.
#include "plugins/multiplayer/multiplayer_wire.h"
#include "plugins/multiplayer/relay_wire.h"
#include "sco/net/core.h"
#include "sco/net/scope.h"
#include "sco/net/udp.h"
#include <algorithm>
#include <charconv>
#include <chrono>
#include <cstring>
#include <deque>
#include <iostream>
#include <mutex>
#include <sstream>
#include <string>
#include <string_view>
#include <system_error>
#include <thread>
#include <utility>
#include <vector>

namespace {
namespace wire = sco::relay::wire;
namespace protocol = wire::protocol;
using sco::net::kHostPeer;
using sco::net::PeerId;
using namespace std::chrono;
constexpr std::string_view kChatMarker = "route-b-fixture-chat-";

uint64_t NowMs() {
  return static_cast<uint64_t>(
      duration_cast<milliseconds>(steady_clock::now().time_since_epoch())
          .count());
}

template <typename Number>
bool ParseNumber(std::string_view text, Number &number) {
  if (text.empty())
    return false;
  const auto end = text.data() + text.size();
  const auto result = std::from_chars(text.data(), end, number);
  return result.ec == std::errc{} && result.ptr == end;
}

void Message(const sco::net::Message &message) {
  if (message.channel == protocol::kChannel && message.from == kHostPeer) {
    uint8_t role = 0;
    if (protocol::Decode(message.data, message.len, &role) &&
        role == protocol::kRelay)
      std::cout << "{\"event\":\"relay_role\",\"generation\":"
                << unsigned(protocol::kGeneration) << "}\n";
  } else if (message.channel == wire::kRelayChannel &&
             message.from == kHostPeer) {
    wire::RelayRoster roster;
    if (!wire::DecodeRelay(message.data, message.len, &roster))
      return;
    std::sort(roster.players.begin(), roster.players.end(),
              [](const auto &left, const auto &right) {
                return left.peer < right.peer;
              });
    std::cout << "{\"event\":\"roster\",\"players\":[";
    for (size_t index = 0; index < roster.players.size(); ++index) {
      const auto &player = roster.players[index];
      if (index != 0)
        std::cout << ',';
      std::cout << '[' << player.peer << ',' << player.slot << ','
                << unsigned(player.generation) << ']';
    }
    std::cout << "]}\n";
  } else if (message.channel == mpwire::kChatChannel) {
    mpwire::ChatLine text{};
    uint32_t marker = 0;
    if (!mpwire::DecodeChat(message.data, message.len, text))
      return;
    const std::string_view decoded(text.text, text.length);
    if (decoded.starts_with(kChatMarker) &&
        ParseNumber(decoded.substr(kChatMarker.size()), marker))
      std::cout << "{\"event\":\"chat\",\"from\":" << message.from
                << ",\"marker\":" << marker << "}\n";
  } else if (message.channel == "multiplayer.pose") {
    mpwire::Pose pose{};
    if (message.len == mpwire::kMaxPose &&
        mpwire::DecodePose(message.data, message.len, pose))
      std::cout << "{\"event\":\"pose\",\"from\":" << message.from
                << ",\"marker\":" << pose.seq << "}\n";
  }
}

bool Chat(sco::net::Core &core, uint32_t marker) {
  std::string text(kChatMarker);
  text += std::to_string(marker);
  uint8_t bytes[mpwire::kMaxChat];
  const auto size =
      mpwire::EncodeChat(text.data(), text.size(), bytes, sizeof bytes);
  return size &&
         core.Send(mpwire::kChatChannel, bytes, static_cast<uint32_t>(size)) ==
             sco::net::SendResult::Ok;
}

bool Pose(sco::net::Core &core, uint32_t marker) {
  // Max-sized valid v2 frame, with synthetic transforms and printable dummy
  // names.
  mpwire::Pose pose{};
  pose.seq = marker;
  pose.levels = mpwire::kMaxLevels;
  pose.ship = true;
  pose.shipFirst = 1;
  for (int level = 0; level < pose.levels; ++level) {
    const size_t nameSize =
        mpwire::kMaxZoneName - (level == 0 ? mpwire::kPoseV2Extra : 0);
    std::memset(pose.lv[level].name, 'z', nameSize);
    pose.lv[level].rot[3] = pose.shipRot[level][3] = 1.0;
  }
  uint8_t bytes[mpwire::kMaxPose];
  const auto size = mpwire::EncodePose(pose, bytes, sizeof bytes);
  return size == sizeof bytes &&
         core.Send("multiplayer.pose", bytes, static_cast<uint32_t>(size)) ==
             sco::net::SendResult::Ok;
}

bool Join(sco::net::Core &core, uint16_t port, const std::string &passphrase) {
  sco::net::Endpoint host;
  if (!sco::net::ParseAddress("127.0.0.1", port, &host))
    return false;
  sco::net::Options options;
  options.playerName = "fixture-peer";
  options.passphrase = passphrase;
  return core.Join(options, host, NowMs());
}
} // namespace

int main() {
  std::string why;
  auto socket = sco::net::udp::Socket::Open(0, true, &why);
  if (!socket)
    return 1;
  std::cout << std::unitbuf;
  sco::net::Callbacks callbacks;
  callbacks.message = Message;
  callbacks.state = [](bool up, std::string_view) {
    if (!up)
      std::cout << "{\"event\":\"session_down\"}\n";
  };
  sco::net::Core core(*socket, std::move(callbacks));
  if (!core.RegisterChannel(protocol::kChannel, sco::net::kReliable,
                            protocol::kBytes) ||
      !core.RegisterChannel(wire::kRelayChannel,
                            sco::net::kReliable | sco::net::kFromHost,
                            static_cast<uint32_t>(wire::kRelayMaxBytes)) ||
      !core.RegisterChannel(mpwire::kChatChannel, sco::net::kReliable,
                            static_cast<uint32_t>(mpwire::kMaxChat)) ||
      !core.RegisterChannel("multiplayer.pose", 0,
                            static_cast<uint32_t>(mpwire::kMaxPose)))
    return 1;

  // Core stays on one owner thread. An inherited pipe carries commands without
  // putting credentials in argv.
  std::mutex mutex;
  std::deque<std::string> commands;
  std::thread input([&] {
    for (std::string line; std::getline(std::cin, line);) {
      std::lock_guard lock(mutex);
      commands.push_back(std::move(line));
    }
    std::lock_guard lock(mutex);
    commands.emplace_back("stop");
  });
  std::cout << "{\"event\":\"bound\",\"port\":" << socket->Port() << "}\n";
  PeerId self = 0;
  bool stopped = false;
  while (!stopped) {
    std::deque<std::string> batch;
    {
      std::lock_guard lock(mutex);
      batch.swap(commands);
    }
    for (const auto &command : batch) {
      std::istringstream words(command);
      std::string name;
      words >> name;
      bool accepted = false;
      if (name == "join") {
        std::string portText, passphrase;
        uint16_t port = 0;
        if (words >> portText >> passphrase)
          accepted = ParseNumber(portText, port) && port != 0 &&
                     Join(core, port, passphrase);
      } else if (name == "chat" || name == "pose") {
        std::string markerText;
        uint32_t marker = 0;
        if (words >> markerText && ParseNumber(markerText, marker))
          accepted = name == "chat" ? Chat(core, marker) : Pose(core, marker);
      } else if (name == "inspect") {
        std::cout << "{\"event\":\"identity\",\"peer\":" << self << "}\n";
        accepted = true;
      } else if (name == "stop") {
        stopped = true;
        break;
      }
      if (!accepted)
        std::cout << "{\"event\":\"fixture_error\"}\n";
    }
    if (stopped)
      break;
    core.Pump(NowMs());
    const PeerId current = core.Active() ? core.Self() : 0;
    if (current != self) {
      self = current;
      if (self != 0) {
        const uint8_t role[] = {protocol::kGeneration, protocol::kPlayer};
        if (core.Send(protocol::kChannel, role,
                      static_cast<uint32_t>(sizeof role)) !=
            sco::net::SendResult::Ok)
          std::cout << "{\"event\":\"fixture_error\"}\n";
        std::cout << "{\"event\":\"joined\",\"peer\":" << self << "}\n";
      }
    }
    std::this_thread::sleep_for(milliseconds(2));
  }
  if (self != 0)
    core.Leave("fixture finished");
  input.join();
}
