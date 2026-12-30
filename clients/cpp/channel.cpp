// SPDX-License-Identifier: MIT
#include "channel.h"

#include <algorithm>
#include <cstring>
#include <stdexcept>
#include <openssl/crypto.h>
#include <openssl/evp.h>
#include <openssl/kdf.h>
#ifdef _WIN32
#ifndef NOMINMAX
#define NOMINMAX
#endif
#include <winsock2.h>
#include <ws2tcpip.h>
#else
#include <cerrno>
#include <fcntl.h>
#include <netdb.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <poll.h>
#include <sys/socket.h>
#include <unistd.h>
#endif

namespace warriorspy::content {
namespace {
constexpr size_t tagSize = 16;

void require(bool ok, const char* why) {
    if (!ok) throw std::runtime_error(why);
}
const unsigned char* bytes(std::string_view s) { return reinterpret_cast<const unsigned char*>(s.data()); }
unsigned char* bytes(std::string& s) { return reinterpret_cast<unsigned char*>(s.data()); }

#ifdef _WIN32
void startNetwork() {
    static const int started = [] {
        WSADATA data;
        return WSAStartup(MAKEWORD(2, 2), &data);
    }();
    require(started == 0, "no network");
}
bool later() {
    const int error = WSAGetLastError();
    return error == WSAEWOULDBLOCK || error == WSAEINTR;
}
#else
void startNetwork() {}
bool later() { return errno == EAGAIN || errno == EWOULDBLOCK || errno == EINTR; }
#endif
}  // namespace

Sha256::Sha256() : context(EVP_MD_CTX_new()) {
    require(context && EVP_DigestInit_ex(static_cast<EVP_MD_CTX*>(context), EVP_sha256(), nullptr) == 1, "no SHA-256");
}
Sha256::~Sha256() { EVP_MD_CTX_free(static_cast<EVP_MD_CTX*>(context)); }
void Sha256::add(std::string_view data) {
    require(EVP_DigestUpdate(static_cast<EVP_MD_CTX*>(context), data.data(), data.size()) == 1, "no SHA-256");
}
Hash Sha256::finish() {
    Hash out{};
    unsigned int size = 0;
    require(EVP_DigestFinal_ex(static_cast<EVP_MD_CTX*>(context), out.data(), &size) == 1 && size == 32, "no SHA-256");
    return out;
}
Hash Sha256::of(std::string_view data) {
    Sha256 sum;
    sum.add(data);
    return sum.finish();
}

std::vector<std::string> resolve(const std::string& host, uint16_t port) {
    startNetwork();
    addrinfo hints{}, *list = nullptr;
    hints.ai_family = AF_UNSPEC;
    hints.ai_socktype = SOCK_STREAM;
    std::vector<std::string> out;
    if (getaddrinfo(host.c_str(), std::to_string(port).c_str(), &hints, &list) != 0) return out;
    for (auto* at = list; at; at = at->ai_next)
        if (at->ai_family == AF_INET || at->ai_family == AF_INET6)
            out.emplace_back(reinterpret_cast<const char*>(at->ai_addr), size_t(at->ai_addrlen));
    freeaddrinfo(list);
    return out;
}

struct Socket::Handle {
#ifdef _WIN32
    SOCKET fd = INVALID_SOCKET;
    ~Handle() {
        if (fd != INVALID_SOCKET) closesocket(fd);
    }
    bool good() const { return fd != INVALID_SOCKET; }
    int poll(short events, int ms) const {
        WSAPOLLFD one{fd, events, 0};
        return WSAPoll(&one, 1, ms);
    }
#else
    int fd = -1;
    ~Handle() {
        if (fd >= 0) close(fd);
    }
    bool good() const { return fd >= 0; }
    int poll(short events, int ms) const {
        pollfd one{fd, events, 0};
        return ::poll(&one, 1, ms);
    }
#endif
};

Socket::Socket(const std::string& address) : handle(std::make_unique<Handle>()) {
    startNetwork();
    sockaddr_storage to{};
    require(address.size() <= sizeof to, "bad address");
    std::memcpy(&to, address.data(), address.size());
    handle->fd = socket(to.ss_family, SOCK_STREAM, 0);
    require(handle->good(), "no socket");
#ifdef _WIN32
    u_long on = 1;
    require(ioctlsocket(handle->fd, FIONBIO, &on) == 0, "no socket");
#else
    require(fcntl(handle->fd, F_SETFL, O_NONBLOCK) == 0, "no socket");
#endif
    const int yes = 1;
    setsockopt(handle->fd, IPPROTO_TCP, TCP_NODELAY, reinterpret_cast<const char*>(&yes), sizeof yes);
#ifdef SO_NOSIGPIPE
    setsockopt(handle->fd, SOL_SOCKET, SO_NOSIGPIPE, reinterpret_cast<const char*>(&yes), sizeof yes);
#endif
#ifdef TCP_NOTSENT_LOWAT
    // Little waits in the system, so that a new speed counts at once.
    const int waiting = 64 * 1024;
    setsockopt(handle->fd, IPPROTO_TCP, TCP_NOTSENT_LOWAT, reinterpret_cast<const char*>(&waiting), sizeof waiting);
#endif
    if (connect(handle->fd, reinterpret_cast<const sockaddr*>(&to), socklen_t(address.size())) == 0) return;
#ifdef _WIN32
    require(WSAGetLastError() == WSAEWOULDBLOCK, "no connection");
#else
    require(errno == EINPROGRESS, "no connection");
#endif
}
Socket::~Socket() = default;

void Socket::wait(bool out, int ms) const { handle->poll(short(POLLIN | (out ? POLLOUT : 0)), ms); }

bool Socket::connected() {
    if (handle->poll(POLLOUT, 0) <= 0) return false;
    int error = 0;
    socklen_t size = sizeof error;
    require(getsockopt(handle->fd, SOL_SOCKET, SO_ERROR, reinterpret_cast<char*>(&error), &size) == 0 && !error,
            "no connection");
    return true;
}

bool Socket::read(std::string& into) {
    char buffer[65536];
    const auto count = recv(handle->fd, buffer, sizeof buffer, 0);
    if (count < 0 && later()) return false;
    require(count > 0, "the connection ended");
    into.append(buffer, size_t(count));
    return true;
}

void Socket::write(std::string& from) {
#ifdef MSG_NOSIGNAL
    constexpr int flags = MSG_NOSIGNAL;
#else
    constexpr int flags = 0;
#endif
    size_t sent = 0;
    while (sent < from.size()) {
        const auto count = send(handle->fd, from.data() + sent, int(std::min(from.size() - sent, size_t(1) << 20)), flags);
        if (count < 0 && later()) break;
        require(count > 0, "the connection ended");
        sent += size_t(count);
    }
    from.erase(0, sent);
}

Records::Records(const uint8_t* key, uint64_t first) : context(EVP_CIPHER_CTX_new()), counter(first) {
    auto* ctx = static_cast<EVP_CIPHER_CTX*>(context);
    require(ctx && EVP_CipherInit_ex(ctx, EVP_chacha20_poly1305(), nullptr, nullptr, nullptr, 1) == 1 &&
                EVP_CIPHER_CTX_ctrl(ctx, EVP_CTRL_AEAD_SET_IVLEN, 12, nullptr) == 1 &&
                EVP_CipherInit_ex(ctx, nullptr, nullptr, key, nullptr, 1) == 1,
            "no ChaCha20-Poly1305");
}
Records::~Records() { EVP_CIPHER_CTX_free(static_cast<EVP_CIPHER_CTX*>(context)); }

static std::array<uint8_t, 12> nonce(uint64_t counter) {
    std::array<uint8_t, 12> iv{};
    for (int i = 0; i < 8; ++i) iv[size_t(4 + i)] = uint8_t(counter >> (8 * (7 - i)));
    return iv;
}

void Records::seal(std::string_view plain, std::string& out) {
    auto* ctx = static_cast<EVP_CIPHER_CTX*>(context);
    const size_t size = plain.size() + tagSize, start = out.size() + 2;
    require(size <= 0xffff, "record too long");
    out += char(size >> 8);
    out += char(size & 255);
    out.resize(start + size);
    const auto iv = nonce(counter++);
    int count = 0, rest = 0;
    require(EVP_CipherInit_ex(ctx, nullptr, nullptr, nullptr, iv.data(), 1) == 1 &&
                EVP_CipherUpdate(ctx, bytes(out) + start, &count, bytes(plain), int(plain.size())) == 1 &&
                EVP_CipherFinal_ex(ctx, bytes(out) + start + count, &rest) == 1 &&
                EVP_CIPHER_CTX_ctrl(ctx, EVP_CTRL_AEAD_GET_TAG, int(tagSize), bytes(out) + start + plain.size()) == 1,
            "encryption failed");
}

bool Records::open(std::string_view sealed, std::string& plain, std::string_view with) {
    if (sealed.size() < tagSize) return false;
    auto* ctx = static_cast<EVP_CIPHER_CTX*>(context);
    const auto body = sealed.substr(0, sealed.size() - tagSize);
    unsigned char tag[tagSize];
    std::memcpy(tag, sealed.data() + body.size(), tagSize);
    plain.resize(body.size() + 1);  // never an empty buffer
    const auto iv = nonce(counter++);
    int count = 0, rest = 0;
    const bool good = EVP_CipherInit_ex(ctx, nullptr, nullptr, nullptr, iv.data(), 0) == 1 &&
                      EVP_CIPHER_CTX_ctrl(ctx, EVP_CTRL_AEAD_SET_TAG, int(tagSize), tag) == 1 &&
                      (with.empty() || EVP_CipherUpdate(ctx, nullptr, &count, bytes(with), int(with.size())) == 1) &&
                      ((count = 0), body.empty() || EVP_CipherUpdate(ctx, bytes(plain), &count, bytes(body), int(body.size())) == 1) &&
                      EVP_CipherFinal_ex(ctx, bytes(plain) + count, &rest) == 1;
    plain.resize(good ? body.size() : 0);
    return good;
}

Handshake::Handshake() {
    auto* ctx = EVP_PKEY_CTX_new_id(EVP_PKEY_X25519, nullptr);
    EVP_PKEY* made = nullptr;
    uint8_t open[32];
    size_t size = sizeof open;
    const bool ok = ctx && EVP_PKEY_keygen_init(ctx) == 1 && EVP_PKEY_keygen(ctx, &made) == 1 &&
                    EVP_PKEY_get_raw_public_key(made, open, &size) == 1 && size == sizeof open;
    EVP_PKEY_CTX_free(ctx);
    key = made;
    if (!ok) {
        EVP_PKEY_free(made);
        throw std::runtime_error("no X25519");
    }
    hello_ = "WSA1" + std::string(reinterpret_cast<const char*>(open), sizeof open);
}
Handshake::~Handshake() { EVP_PKEY_free(static_cast<EVP_PKEY*>(key)); }

static void agree(void* mine, const char* other, uint8_t* out) {
    auto* theirs = EVP_PKEY_new_raw_public_key(EVP_PKEY_X25519, nullptr, reinterpret_cast<const uint8_t*>(other), 32);
    auto* ctx = theirs ? EVP_PKEY_CTX_new(static_cast<EVP_PKEY*>(mine), nullptr) : nullptr;
    size_t size = 32;
    const bool ok = ctx && EVP_PKEY_derive_init(ctx) == 1 && EVP_PKEY_derive_set_peer(ctx, theirs) == 1 &&
                    EVP_PKEY_derive(ctx, out, &size) == 1 && size == 32;
    EVP_PKEY_CTX_free(ctx);
    EVP_PKEY_free(theirs);
    require(ok, "no key agreement");
}

void Handshake::finish(std::string_view reply, const Hash& server) {
    require(reply.size() == replySize, "bad handshake");
    require(CRYPTO_memcmp(reply.data(), server.data(), server.size()) == 0, "the server has another key");
    const auto transcript = Sha256::of(hello_ + std::string(reply.substr(0, 64)));
    uint8_t shared[64], keys[64];
    agree(key, reply.data() + 32, shared);
    agree(key, reply.data(), shared + 32);
    constexpr std::string_view info = "WarriorSpy account v1";
    size_t size = sizeof keys;
    auto* kdf = EVP_PKEY_CTX_new_id(EVP_PKEY_HKDF, nullptr);
    const bool ok = kdf && EVP_PKEY_derive_init(kdf) == 1 && EVP_PKEY_CTX_set_hkdf_md(kdf, EVP_sha256()) == 1 &&
                    EVP_PKEY_CTX_set1_hkdf_salt(kdf, transcript.data(), int(transcript.size())) == 1 &&
                    EVP_PKEY_CTX_set1_hkdf_key(kdf, shared, int(sizeof shared)) == 1 &&
                    EVP_PKEY_CTX_add1_hkdf_info(kdf, bytes(info), int(info.size())) == 1 &&
                    EVP_PKEY_derive(kdf, keys, &size) == 1 && size == sizeof keys;
    EVP_PKEY_CTX_free(kdf);
    OPENSSL_cleanse(shared, sizeof shared);
    require(ok, "no key derivation");
    out = std::make_unique<Records>(keys, 0);
    in = std::make_unique<Records>(keys + 32, 0);
    OPENSSL_cleanse(keys, sizeof keys);
    std::string nothing;
    require(in->open(reply.substr(64), nothing, {reinterpret_cast<const char*>(transcript.data()), transcript.size()}),
            "the server did not prove its key");
}

}  // namespace warriorspy::content
