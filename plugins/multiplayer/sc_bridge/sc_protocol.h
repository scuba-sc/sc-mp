// Copyright (c) 2026 the sc-server contributors
// SPDX-License-Identifier: MIT
#pragma once
// sc-mp bridge <-> sc-server wire protocol v1. Plain bytes, little-endian, no dependencies.
// [u8 kind][u16 len][payload]; kinds match src/ScServer/Protocol.cs and are pinned by
// tests/ProtocolVectors.cs. A reader ignores frames with an unknown kind or a length mismatch.
#include <cstdint>
#include <cstring>
#include <string>
#include <vector>

namespace sc::wire {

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
    out.insert(out.end(), payload, payload + n);
    return out;
}
inline std::vector<uint8_t> Frame(Kind k, const std::string& s) { return Frame(k, reinterpret_cast<const uint8_t*>(s.data()), s.size()); }

struct FrameView { Kind kind; const uint8_t* payload; size_t len; };

// Returns false for truncated frames or unknown kinds.
inline bool Decode(const uint8_t* data, size_t n, FrameView& out)
{
    if (n < 3) return false;
    const uint16_t len = uint16_t(data[1] | (data[2] << 8));
    if (n < size_t(3) + len) return false;
    const auto k = Kind(data[0]);
    // Ceiling is the last kind in the enum, not a literal: a hard-coded 8 here silently dropped
    // every EntitySpawn/EntityRemove frame (found by bridge_selftest, 2026-12-03).
    if (int(k) < int(Kind::Hello) || int(k) > int(Kind::EntityMove)) return false;
    out = { k, data + 3, len };
    return true;
}

inline std::string Text(const FrameView& f) { return std::string(reinterpret_cast<const char*>(f.payload), f.len); }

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
inline std::vector<PeerState> DecodeStates(const FrameView& f)
{
    std::vector<PeerState> out;
    for (size_t o = 0; o + 28 <= f.len; o += 28)   // i32 pid + 3 x f64
    {
        uint32_t pid = uint32_t(f.payload[o]) | (uint32_t(f.payload[o+1]) << 8) | (uint32_t(f.payload[o+2]) << 16) | (uint32_t(f.payload[o+3]) << 24);
        double xyz[3];
        for (int i = 0; i < 3; ++i)
        {
            uint64_t u = 0;
            for (int j = 7; j >= 0; --j) u = (u << 8) | f.payload[o + 4 + i * 8 + j];
            std::memcpy(&xyz[i], &u, 8);
        }
        out.push_back({ int32_t(pid), xyz[0], xyz[1], xyz[2] });
    }
    return out;
}

} // namespace sc::wire
