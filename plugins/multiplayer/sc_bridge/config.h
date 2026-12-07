// SPDX-License-Identifier: GPL-3.0-only
#pragma once
// Bridge settings: where the rules host listens. Read from multiplayer.ini-style keys; the plugin loads
// settings through sco_storage, so these are the defaults and the parser below.
#include <cstdint>
#include <cstdlib>
#include <string>
#include <string_view>

namespace sc::bridge {

struct Config {
    bool enabled = false;
    std::string host = "127.0.0.1";
    uint16_t port = 7777;
    std::string password;          // empty = open server
    double pose_hz = 10.0;         // how often the plugin forwards its own pose
};

// "key=value" lines, ';' or '#' comments, unknown keys ignored. Returns false with why set on a
// malformed value.
inline bool Parse(std::string_view text, Config* out, std::string* why)
{
    size_t lineStart = 0;
    while (lineStart <= text.size())
    {
        size_t lineEnd = text.find('\n', lineStart);
        if (lineEnd == std::string_view::npos) lineEnd = text.size();
        std::string_view line = text.substr(lineStart, lineEnd - lineStart);
        lineStart = lineEnd + 1;
        while (!line.empty() && (line.back() == '\r' || line.back() == ' ')) line.remove_suffix(1);
        while (!line.empty() && line.front() == ' ') line.remove_prefix(1);
        if (line.empty() || line.front() == ';' || line.front() == '#') continue;
        const size_t eq = line.find('=');
        if (eq == std::string_view::npos) continue;
        std::string_view key = line.substr(0, eq), value = line.substr(eq + 1);
        while (!value.empty() && (value.front() == ' ')) value.remove_prefix(1);
        auto sv = [&](std::string_view v) { return std::string(v); };
        if (key == "bridge.enabled") out->enabled = value == "1" || value == "true";
        else if (key == "bridge.host") out->host = sv(value);
        else if (key == "bridge.port")
        {
            int p = std::atoi(std::string(value).c_str());
            if (p < 1 || p > 65535) { *why = "bridge.port must be 1..65535"; return false; }
            out->port = uint16_t(p);
        }
        else if (key == "bridge.password") out->password = sv(value);
        else if (key == "bridge.pose_hz")
        {
            double hz = std::atof(std::string(value).c_str());
            if (hz <= 0.0 || hz > 60.0) { *why = "bridge.pose_hz must be in (0,60]"; return false; }
            out->pose_hz = hz;
        }
    }
    return true;
}

} // namespace sc::bridge
