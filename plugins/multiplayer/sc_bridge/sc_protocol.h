// Copyright (c) 2026 the sc-server contributors
// SPDX-License-Identifier: MIT
#pragma once
// sc-mp bridge <-> sc-server wire protocol v1. Plain bytes, little-endian, no dependencies.
// [u8 kind][u16 len][payload]; kinds match src/ScServer/Protocol.cs and are pinned by
// tests/ProtocolVectors.cs. Bytes after the declared payload are ignored.
#include <charconv>
#include <cmath>
#include <cstdint>
#include <cstring>
#include <string>
#include <string_view>
#include <vector>

namespace sc::wire {

inline constexpr size_t kPayloadMax = 1200;

enum class Kind : uint8_t {
    Hello = 1, HelloAck = 2, Chat = 3, PlayerState = 4, PlayerStates = 5,
    StateBag = 6, ClientEvent = 7, Wake = 8,
    // Mode-created entities (sc-server 8a7d690). v1 had no spawn frame at all.
    // EntitySpawn: [u64 id][f64 x][f64 y][f64 z][class]
    EntitySpawn = 9,
    // EntityRemove: [u64 id]
    EntityRemove = 10,
    // EntityMove: [u64 id][f64 x][f64 y][f64 z] -- a mode entity changed position
    EntityMove = 11,
};

inline void PutU16(std::vector<uint8_t>& b, uint16_t v) { b.push_back(uint8_t(v)); b.push_back(uint8_t(v >> 8)); }
inline void PutU32(std::vector<uint8_t>& b, uint32_t v) { for (int i = 0; i < 4; ++i) b.push_back(uint8_t(v >> (8 * i))); }
inline void PutF64(std::vector<uint8_t>& b, double v) { uint64_t u; std::memcpy(&u, &v, 8); for (int i = 0; i < 8; ++i) b.push_back(uint8_t(u >> (8 * i))); }
inline void PutU64(std::vector<uint8_t>& b, uint64_t v) { for (int i = 0; i < 8; ++i) b.push_back(uint8_t(v >> (8 * i))); }
inline uint64_t GetU64(const uint8_t* p) { uint64_t v = 0; for (int i = 0; i < 8; ++i) v |= uint64_t(p[i]) << (8 * i); return v; }
inline void PutEntitySpawn(std::vector<uint8_t>& b, uint64_t id, double x, double y, double z, const std::string& cls)
{ PutU64(b, id); PutF64(b, x); PutF64(b, y); PutF64(b, z); b.insert(b.end(), cls.begin(), cls.end()); }

inline std::vector<uint8_t> Frame(Kind k, const uint8_t* payload, size_t n)
{
    std::vector<uint8_t> out;
    out.reserve(3 + n);
    out.push_back(uint8_t(k));
    PutU16(out, uint16_t(n));
    if (n) out.insert(out.end(), payload, payload + n);
    return out;
}
inline std::vector<uint8_t> Frame(Kind k, const std::string& s) { return Frame(k, reinterpret_cast<const uint8_t*>(s.data()), s.size()); }

struct FrameView { Kind kind; const uint8_t* payload; size_t len; };

// Returns false for unknown kinds or truncated/oversized payloads.
inline bool Decode(const uint8_t* data, size_t n, FrameView& out)
{
    if (n < 3) return false;
    const uint16_t len = uint16_t(data[1] | (data[2] << 8));
    if (len > kPayloadMax || n < size_t(3) + len) return false;
    const auto k = Kind(data[0]);
    // Ceiling is the last kind in the enum, not a literal: a hard-coded 8 here silently dropped
    // every EntitySpawn/EntityRemove frame (found by bridge_selftest, 2026-12-03).
    if (int(k) < int(Kind::Hello) || int(k) > int(Kind::EntityMove)) return false;
    out = { k, data + 3, len };
    return true;
}

inline std::string_view TextView(const FrameView& f) { return {reinterpret_cast<const char*>(f.payload), f.len}; }
inline std::string Text(const FrameView& f) { return std::string(TextView(f)); }

inline bool ValidHelloAck(std::string_view line)
{
    // Both hosts send name|tick_rate|pid, where pid starts at 0.
    const size_t last = line.rfind('|');
    if (last == line.npos || last == 0) return false;
    const size_t prior = line.rfind('|', last - 1);
    if (prior == line.npos) return false;
    const char* first = line.data();
    const char* end = first + line.size();
    int tick = 0, pid = -1;
    const auto rate = std::from_chars(first + prior + 1, first + last, tick);
    const auto player = std::from_chars(first + last + 1, end, pid);
    return rate.ec == std::errc{} && rate.ptr == first + last && tick > 0 &&
           player.ec == std::errc{} && player.ptr == end && pid >= 0;
}

inline bool ReadPosition(const uint8_t* bytes, double xyz[3])
{
    for (int i = 0; i < 3; ++i)
    {
        const uint64_t bits = GetU64(bytes + i * 8);
        std::memcpy(&xyz[i], &bits, sizeof bits);
        if (!std::isfinite(xyz[i])) return false;
    }
    return true;
}

// STATE_BAG payload: "scope:id:key=value". The first two colons and the first '='
// after them delimit fields; further colons in keys and all delimiters in values are data.
// Views borrow the frame payload.
struct StateBagView { int scope; uint64_t id; std::string_view key, value; };
inline bool DecodeStateBag(const FrameView& f, StateBagView& out)
{
    const std::string_view text(reinterpret_cast<const char*>(f.payload), f.len);
    const auto c1 = text.find(':');
    if (c1 == text.npos) return false;
    const auto c2 = text.find(':', c1 + 1);
    if (c2 == text.npos) return false;
    const auto eq = text.find('=', c2 + 1);
    if (eq == text.npos) return false;

    int scope;
    uint64_t id;
    const char* start = text.data();
    const auto [scope_end, scope_ec] = std::from_chars(start, start + c1, scope);
    if (scope_ec != std::errc{} || scope_end != start + c1 || scope < 1 || scope > 3) return false;
    const auto [id_end, id_ec] = std::from_chars(start + c1 + 1, start + c2, id);
    if (id_ec != std::errc{} || id_end != start + c2 || (scope == 1 && id != 0)) return false;

    out = { scope, id, text.substr(c2 + 1, eq - c2 - 1), text.substr(eq + 1) };
    return true;
}

// HELLO payload: "name" or "name\npassword".
inline std::string HelloPayload(const std::string& name, const std::string& password = {})
{
    return password.empty() ? name : name + "\n" + password;
}

// PLAYER_STATE payload: x,y,z doubles.
inline std::vector<uint8_t> PlayerState(double x, double y, double z)
{
    std::vector<uint8_t> b; b.reserve(24);
    PutF64(b, x); PutF64(b, y); PutF64(b, z);
    return Frame(Kind::PlayerState, b.data(), b.size());
}

// PLAYER_STATES payload: repeated {i32 pid, f64 x, f64 y, f64 z}.
struct PeerState { int32_t pid; double x, y, z; };
inline bool DecodeStates(const FrameView& f, std::vector<PeerState>* out)
{
    constexpr size_t record_size = 28;
    if (!f.len || f.len % record_size) return false;
    if (out) out->reserve(f.len / record_size);
    for (size_t o = 0; o < f.len; o += record_size)
    {
        const auto* p = f.payload + o;
        const uint32_t pid = uint32_t(p[0]) | (uint32_t(p[1]) << 8) | (uint32_t(p[2]) << 16) | (uint32_t(p[3]) << 24);
        double xyz[3];
        if (pid > INT32_MAX || !ReadPosition(p + 4, xyz)) return false;
        if (out) out->push_back({int32_t(pid), xyz[0], xyz[1], xyz[2]});
    }
    return true;
}

} // namespace sc::wire
