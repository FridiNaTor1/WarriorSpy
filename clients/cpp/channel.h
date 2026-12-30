// SPDX-License-Identifier: MIT
// A TCP connection that never blocks, and WarriorSpy's encrypted channel over it.
#pragma once
#include <array>
#include <cstdint>
#include <memory>
#include <optional>
#include <string>
#include <string_view>
#include <vector>

namespace warriorspy::content {

using Hash = std::array<uint8_t, 32>;

class Sha256 {
public:
    Sha256();
    ~Sha256();
    Sha256(const Sha256&) = delete;
    Sha256& operator=(const Sha256&) = delete;
    void add(std::string_view bytes);
    Hash finish();
    static Hash of(std::string_view bytes);

private:
    void* context;
};

/// Addresses as the system has them (a sockaddr each). Blocks while it asks.
std::vector<std::string> resolve(const std::string& host, uint16_t port);

class Socket {
public:
    explicit Socket(const std::string& address);  // begins to connect
    ~Socket();
    Socket(const Socket&) = delete;
    Socket& operator=(const Socket&) = delete;
    /// Waits until something can be read (or sent, with `out`), at most `ms`.
    void wait(bool out, int ms) const;
    /// True when the connection stands. Throws when it failed.
    bool connected();
    /// Adds what is there to `into`; false when there was nothing. Throws when the connection ended.
    bool read(std::string& into);
    /// Sends the front of `from` and removes it.
    void write(std::string& from);

private:
    struct Handle;
    std::unique_ptr<Handle> handle;
};

/// One direction of the channel: records of ChaCha20-Poly1305, numbered.
class Records {
public:
    Records(const uint8_t* key, uint64_t counter);
    ~Records();
    Records(const Records&) = delete;
    Records& operator=(const Records&) = delete;
    void seal(std::string_view plain, std::string& out);  // with its length in front
    bool open(std::string_view sealed, std::string& plain, std::string_view with = {});

private:
    void* context;
    uint64_t counter;
};

/// The client's side of the handshake.
class Handshake {
public:
    static constexpr size_t replySize = 32 + 32 + 16;
    Handshake();
    ~Handshake();
    Handshake(const Handshake&) = delete;
    Handshake& operator=(const Handshake&) = delete;
    const std::string& hello() const { return hello_; }
    /// The keys, when the server holds `server`, the key it should have. Throws otherwise.
    void finish(std::string_view reply, const Hash& server);
    std::unique_ptr<Records> out, in;

private:
    void* key = nullptr;
    std::string hello_;
};

}  // namespace warriorspy::content
