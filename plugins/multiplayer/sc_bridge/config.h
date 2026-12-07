// SPDX-License-Identifier: GPL-3.0-only
#pragma once
// Parameters of the standalone rules-wire client. The game adapter supplies only loopback.
#include <cstdint>
#include <string>

namespace sc::bridge {

struct Config {
    std::string host = "127.0.0.1";
    uint16_t port = 7777;
    std::string password;          // empty = open server
};

} // namespace sc::bridge
