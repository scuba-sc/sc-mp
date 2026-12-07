// SPDX-License-Identifier: GPL-3.0-only
// Runs the project's real Core join and plugin encoders, without a game or
// plugin host.
#include "../../../../plugins/multiplayer/multiplayer_wire.h"
#include "../../../../plugins/multiplayer/relay_wire.h"
#include "sco/net/core.h"
#include "sco/net/scope.h"
#include "sco/net/udp.h"

#include <algorithm>
#include <array>
#include <charconv>
#include <chrono>
#include <cinttypes>
#include <cstdio>
#include <fstream>
#include <map>
#include <poll.h>
#include <sstream>
#include <stdexcept>
#include <unistd.h>

namespace {
namespace net = sco::net;
namespace protocol = sco::relay::wire::protocol;
namespace wire = sco::relay::wire;
constexpr uint32_t kPoseMs = 100;      // multiplayer.cpp: Tick
constexpr uint32_t kProtocolMs = 3000; // multiplayer.cpp: Tick
constexpr uint16_t kPlayerPortBase = 64100;
constexpr uint64_t kMs = 1000000;
constexpr const char *kPose = "multiplayer.pose";
constexpr const char *kSpawn = "multiplayer.spawn";
constexpr const char *kDespawn = "multiplayer.despawn";
static_assert(protocol::kGeneration == 2,
              "review the lab workload for a new protocol generation");

uint64_t NowNs() {
  return static_cast<uint64_t>(
      std::chrono::duration_cast<std::chrono::nanoseconds>(
          std::chrono::steady_clock::now().time_since_epoch())
          .count());
}

uint32_t Number(std::string_view text) {
  uint32_t n = 0;
  const auto [end, err] =
      std::from_chars(text.data(), text.data() + text.size(), n);
  if (err != std::errc{} || end != text.data() + text.size())
    throw std::runtime_error("invalid number");
  return n;
}

void Mark(const char *kind, uint64_t value = 0) {
  std::printf("%s %" PRIu64 " %" PRIu64 "\n", kind, NowNs(), value);
  std::fflush(stdout);
}

struct Peer {
  uint32_t player = 0;
  uint8_t role = 0;
  uint32_t lastPose = 0;
  mpwire::RateWindow<mpwire::kChatAcceptPerWindow> chat;
};

class Player {
public:
  Player(uint32_t id, net::udp::Socket &socket, const net::Endpoint &endpoint,
         std::string pass)
      : id_(id), socket_(socket), scoped_(socket, net::Scope{}),
        endpoint_(endpoint), core_(scoped_, MakeCallbacks()) {
    options_.playerName = "lab-" + std::to_string(id);
    options_.passphrase = std::move(pass);
    if (!core_.RegisterChannel(kPose, 0, mpwire::kMaxPose) ||
        !core_.RegisterChannel(kSpawn, net::kReliable, mpwire::kMaxSpawn) ||
        !core_.RegisterChannel(kDespawn, net::kReliable, mpwire::kDespawn) ||
        !core_.RegisterChannel(wire::kRelayChannel,
                               net::kReliable | net::kFromHost,
                               wire::kRelayMaxBytes) ||
        !core_.RegisterChannel(wire::kNearUpChannel, net::kToHost,
                               wire::kNearUpMaxBytes) ||
        !core_.RegisterChannel(protocol::kChannel, net::kReliable,
                               protocol::kBytes) ||
        !core_.RegisterChannel(mpwire::kChatChannel, net::kReliable,
                               mpwire::kMaxChat)) {
      throw std::runtime_error("channel registration failed");
    }
    pose_.ship = id % 3 == 0;
    pose_.shipFirst = pose_.ship ? 1 : 0;
    pose_.levels = pose_.ship ? 5 : 1;
    for (unsigned i = 0; i < pose_.levels; ++i) {
      std::snprintf(pose_.lv[i].name, sizeof pose_.lv[i].name, "LabFrame%04u",
                    i);
      pose_.lv[i].rot[3] = 1;
      pose_.shipRot[i][3] = 1;
    }
  }

  int Run() {
    Mark("bound", socket_.Port());
    std::string control;
    for (;;) {
      if (!Commands(control))
        break;
      const auto now = NowNs();
      core_.Pump(now / kMs);
      if (core_.Active() && (announce_ || now >= nextAnnounce_)) {
        Announce(now);
        announce_ = false;
      }
      if (start_ && now >= start_ && now < stop_) {
        if (now >= nextPose_) {
          // Do not send a burst to catch up if scheduling fell behind.
          nextPose_ +=
              ((now - nextPose_) / (kPoseMs * kMs) + 1) * kPoseMs * kMs;
          SendPose();
        }
        if (now >= nextChat_) {
          // Spread the configured cap evenly and phase-shift players.
          constexpr uint64_t step =
              (mpwire::kChatWindowMs / mpwire::kChatSendsPerWindow + 1) * kMs;
          nextChat_ += ((now - nextChat_) / step + 1) * step;
          SendChat();
        }
      }
      socket_.Wait(2);
    }
    core_.Leave("lab finished");
    const auto &s = core_.GetStats();
    std::printf("stats %" PRIu64 " %" PRIu64 " %" PRIu64 " %" PRIu64 " %" PRIu64
                " %" PRIu64 " %" PRIu64 " %" PRIu64 "\n",
                s.datagramsIn, s.datagramsOut, s.retransmits, s.replayed,
                s.refused, s.unknownChannel, s.handshakeDropped, unverified_);
    Mark("exit");
    return 0;
  }

private:
  net::Callbacks MakeCallbacks() {
    net::Callbacks cb;
    cb.state = [this](bool up, std::string_view) {
      if (!up) {
        peers_.clear();
        ready_ = false;
        roster_ = false;
        chatSent_ = {};
      }
      announce_ = up;
      Mark(up ? "active" : "down", generation_);
    };
    cb.peer = [this](net::PeerEvent event, net::PeerId id,
                     std::string_view name) {
      if (event == net::PeerEvent::Left) {
        peers_.erase(id);
        if (id == net::kHostPeer) {
          ready_ = false;
          roster_ = false;
        }
      } else {
        if (id == net::kHostPeer)
          peers_.try_emplace(id);
        else if (id != core_.Self() && name.starts_with("lab-")) {
          auto &peer = peers_[id];
          peer.player = Number(name.substr(4));
        }
      }
      announce_ = true; // the plugin re-announces on membership changes
    };
    cb.message = [this](const net::Message &message) { Receive(message); };
    return cb;
  }

  bool Commands(std::string &buffered) {
    pollfd fd{STDIN_FILENO, POLLIN, 0};
    if (::poll(&fd, 1, 0) <= 0)
      return true;
    std::array<char, 512> more{};
    const auto count = ::read(STDIN_FILENO, more.data(), more.size());
    if (count <= 0)
      return false;
    buffered.append(more.data(), static_cast<size_t>(count));
    for (size_t end; (end = buffered.find('\n')) != std::string::npos;) {
      std::istringstream row(buffered.substr(0, end));
      buffered.erase(0, end + 1);
      std::string cmd;
      row >> cmd;
      if (cmd == "quit")
        return false;
      if (cmd == "join") {
        ++generation_;
        Mark("join", generation_);
        if (!core_.Join(options_, endpoint_, NowNs() / kMs))
          throw std::runtime_error("Join refused locally");
      } else if (cmd == "load") {
        if (!(row >> start_ >> stop_) || start_ >= stop_)
          throw std::runtime_error("bad load interval");
        nextPose_ = start_ + id_ * 6 * kMs;
        nextChat_ = start_ + id_ * 100 * kMs;
      } else if (cmd == "leave") {
        core_.Leave("lab finished");
        Mark("left");
      } else {
        throw std::runtime_error("invalid control command");
      }
    }
    if (buffered.size() > more.size())
      throw std::runtime_error("oversize control command");
    return true;
  }

  void Announce(uint64_t now) {
    nextAnnounce_ = now + kProtocolMs * kMs;
    const uint8_t role[]{protocol::kGeneration, protocol::kPlayer};
    core_.Send(protocol::kChannel, role, sizeof role);
    Spawn(mpwire::kAvatar, "SyntheticLabAvatar");
    if (pose_.ship)
      Spawn(mpwire::kShip, "SyntheticLabShip");
  }

  void Spawn(uint8_t kind, const char *name) {
    mpwire::Spawn spawn{};
    spawn.kind = kind;
    spawn.sessionId = mpwire::SessionId(core_.Self(), kind);
    std::strcpy(spawn.cls, name);
    uint8_t data[mpwire::kMaxSpawn];
    const auto len = mpwire::EncodeSpawn(spawn, data, sizeof data);
    core_.Send(kSpawn, data, static_cast<uint32_t>(len));
  }

  void Send(const char *tag, const char *channel, uint32_t seq,
            const uint8_t *data, size_t len) {
    if (!len)
      throw std::runtime_error("invalid synthetic payload");
    const auto at = NowNs();
    const char *result = "not_ready";
    if (ready_) {
      switch (core_.Send(channel, data, static_cast<uint32_t>(len))) {
      case net::SendResult::Ok:
        result = "ok";
        break;
      case net::SendResult::QueueFull:
        result = "queue_full";
        break;
      case net::SendResult::NoSession:
        result = "no_session";
        break;
      case net::SendResult::UnknownChannel:
        result = "unknown_channel";
        break;
      case net::SendResult::NotRemote:
        result = "not_remote";
        break;
      default:
        throw std::runtime_error("unexpected send refusal");
      }
    }
    std::printf("tx %" PRIu64 " %s %u %zu %s\n", at, tag, seq, len, result);
  }

  void SendPose() {
    ++pose_.seq;
    pose_.senderMs = NowNs() / kMs;
    pose_.lv[0].pos[0] = static_cast<double>(pose_.seq) * 0.1;
    pose_.velocity[0] = 1;
    uint8_t data[mpwire::kMaxPose];
    const auto len = mpwire::EncodePose(pose_, data, sizeof data);
    Send("pose", kPose, pose_.seq, data, len);
  }

  void SendChat() {
    const auto now = NowNs() / kMs;
    if (ready_ && !chatSent_.Take(now))
      return;
    std::array<char, mpwire::kMaxChatText + 1> text{};
    const auto n = static_cast<size_t>(std::snprintf(
        text.data(), text.size(), "%08u lab message ", ++chatSeq_));
    const auto len = chatSeq_ % 2 ? size_t{48} : mpwire::kMaxChatText;
    std::fill(text.begin() + n, text.begin() + len, 'x');
    uint8_t data[mpwire::kMaxChat];
    const auto encoded =
        mpwire::EncodeChat(text.data(), len, data, sizeof data);
    Send("chat", mpwire::kChatChannel, chatSeq_, data, encoded);
  }

  void MaybeReady() {
    const auto host = peers_.find(net::kHostPeer);
    if (!ready_ && core_.Active() && roster_ && host != peers_.end() &&
        host->second.role == protocol::kRelay) {
      ready_ = true;
      Mark("ready", generation_);
    }
  }

  void Receive(const net::Message &m) {
    const auto at = NowNs();
    const auto peer = peers_.find(m.from);
    if (m.channel == protocol::kChannel) {
      uint8_t role = 0;
      if (peer != peers_.end() && protocol::Decode(m.data, m.len, &role) &&
          role == (m.from == net::kHostPeer ? protocol::kRelay
                                            : protocol::kPlayer)) {
        peer->second.role = role;
        MaybeReady();
      }
      return;
    }
    if (m.channel == wire::kRelayChannel && m.from == net::kHostPeer) {
      wire::RelayRoster roster;
      if (wire::DecodeRelay(m.data, m.len, &roster) && !roster.nearbyOnly) {
        for (const auto &p : roster.players)
          if (p.peer == core_.Self())
            roster_ = true;
        MaybeReady();
      }
      return;
    }
    const bool pose = m.channel == kPose;
    if (!pose && m.channel != mpwire::kChatChannel)
      return;
    if (!ready_ || peer == peers_.end() || !peer->second.player ||
        peer->second.role != protocol::kPlayer) {
      ++unverified_;
      return;
    }
    auto &p = peer->second;
    uint32_t seq = 0;
    const char *tag = pose ? "pose" : "chat";
    if (pose) {
      mpwire::Pose sample{};
      if (!mpwire::DecodePose(m.data, m.len, sample) ||
          sample.version != mpwire::kPoseVersion)
        throw std::runtime_error("invalid lab pose received");
      seq = sample.seq;
      if (seq <= p.lastPose) {
        std::printf("late %" PRIu64 " pose %u %u %u\n", at, seq, m.len,
                    p.player);
        return;
      }
      p.lastPose = seq;
    } else {
      mpwire::ChatLine line{};
      if (!mpwire::DecodeChat(m.data, m.len, line) || line.length < 8)
        throw std::runtime_error("invalid lab chat received");
      seq = Number(std::string_view(line.text, 8));
      if (!p.chat.Take(at / kMs)) {
        std::printf("late %" PRIu64 " chat %u %u %u\n", at, seq, m.len,
                    p.player);
        return;
      }
    }
    std::printf("rx %" PRIu64 " %s %u %u %u\n", at, tag, seq, m.len, p.player);
  }

  const uint32_t id_;
  net::udp::Socket &socket_;
  net::ScopedTransport scoped_;
  const net::Endpoint endpoint_;
  net::Core core_;
  net::Options options_;
  std::map<net::PeerId, Peer> peers_;
  mpwire::Pose pose_{};
  mpwire::RateWindow<mpwire::kChatSendsPerWindow> chatSent_;
  uint32_t generation_ = 0, chatSeq_ = 0;
  uint64_t start_ = 0, stop_ = 0, nextPose_ = 0, nextChat_ = 0,
           nextAnnounce_ = 0, unverified_ = 0;
  bool ready_ = false, roster_ = false, announce_ = false;
};
} // namespace

int main(int argc, char **argv) {
  try {
    if (argc != 5)
      throw std::runtime_error(
          "usage: route-b-lab-player ID RELAY_IPV4 RELAY_PORT PASSFILE");
    const auto id = Number(argv[1]);
    const auto port = Number(argv[3]);
    net::Endpoint endpoint;
    if (id < 1 || id > 15 || port < 1024 || port > 65535 ||
        !net::ParseAddress(argv[2], static_cast<uint16_t>(port), &endpoint))
      throw std::runtime_error("invalid lab endpoint or player ID");
    std::ifstream input(argv[4]);
    std::string pass;
    if (!std::getline(input, pass) || pass.empty())
      throw std::runtime_error("missing lab passphrase");
    std::string why;
    auto socket =
        net::udp::Socket::Open(static_cast<uint16_t>(kPlayerPortBase + id),
                               std::string_view(argv[2]) == "127.0.0.1", &why);
    if (!socket)
      throw std::runtime_error("cannot open player socket: " + why);
    return Player(id, *socket, endpoint, std::move(pass)).Run();
  } catch (const std::exception &e) {
    std::fprintf(stderr, "lab player: %s\n", e.what());
    return 1;
  }
}
