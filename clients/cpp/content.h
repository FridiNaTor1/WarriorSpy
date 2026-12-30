// SPDX-License-Identifier: MIT
// Passes packs of files (maps, mods, models) between the players of a room: over the content server, and directly
// between players where the game has a connection for it. docs/CONTENT.md describes the whole.
//
//   Host:   auto pack = Pack::make(folder, names);      // hashes everything: not on the game's thread
//           source.offer(pack, folder);                 // and send pack.id() to the guests over the game's connection
//   Guest:  source.need(id, into);                      // files appear in `into`, each one whole and checked
//           source.progress(id);
//
// One ContentSource is for one room. It has a thread of its own; every call returns at once and may come from any
// thread, once a frame if you like. Only wrong arguments throw (std::invalid_argument).
#pragma once
#include <array>
#include <atomic>
#include <cstdint>
#include <filesystem>
#include <functional>
#include <memory>
#include <optional>
#include <string>
#include <string_view>
#include <vector>

namespace warriorspy::content {

using Hash = std::array<uint8_t, 32>;
std::string hex(const Hash& hash);
std::optional<Hash> hashFromHex(std::string_view text);

inline constexpr size_t pieceSize = 256 * 1024;
/// Numbers from here on are parts of a pack's description: `wanted` names them first, `piece` and `give` take them.
inline constexpr uint32_t descriptionPiece = 0x80000000u;

struct File {
    std::string name;  // UTF-8, folders with '/'
    uint64_t size = 0;
    Hash hash{};
};

/// A relative name that means the same file on every system and never leaves its folder.
bool safeName(std::string_view name);

/// The files of a pack and the hashes of their pieces. Its id is the hash of all that.
class Pack {
public:
    /// Reads and hashes the files. Throws std::runtime_error when one cannot be read, or when `stop` became true.
    static Pack make(const std::filesystem::path& folder, const std::vector<std::string>& names,
                     const std::atomic<bool>* stop = nullptr);
    /// A description from somebody else; empty when it is damaged or names files that are not safe.
    static std::optional<Pack> read(std::string text);

    const Hash& id() const { return id_; }
    const std::string& text() const { return text_; }
    const std::vector<File>& files() const { return files_; }
    uint64_t bytes() const { return bytes_; }

    size_t pieces() const { return pieces_.size(); }
    const Hash& piece(size_t index) const { return pieces_[index]; }
    struct Place {
        size_t file;
        uint64_t offset;
        size_t size;
    };
    Place place(size_t index) const;
    size_t firstPiece(size_t file) const { return first_[file]; }  // of files().size(): pieces()

private:
    bool parse();
    std::string text_;
    Hash id_{};
    std::vector<File> files_;
    std::vector<Hash> pieces_;
    std::vector<size_t> first_;
    uint64_t bytes_ = 0;
};

/// What the main server answers to operation 19.
struct Ticket {
    std::string host;
    uint16_t port = 0;
    Hash key{};
    std::string ticket;
    int seconds = 0;
};

enum class State {
    Unknown,   // never heard of it
    Checking,  // looks at what is on the disk already
    Waiting,   // nothing moves now; `reason` may say why
    Running,
    Done,      // offer: the server has all of it. need: every file is in its place
    Failed,    // for good; `reason` says why
};

enum class Reason {
    None,
    BadRequest,
    Ticket,      // no ticket, or it was not accepted
    NotAllowed,  // this player may not offer packs
    TooLarge,
    Full,        // no room on the server
    Limited,     // today's allowance is used up
    Blocked,
    Gone,        // the host took it back
    Damaged,     // files or pieces are not what the pack says
    NoServer,    // no connection to the content server
    Refused,     // `accept` said no, or a file's name is not safe
    Disk,        // a file could not be read or written here
};
const char* text(Reason reason);

struct Progress {
    State state = State::Unknown;
    Reason reason = Reason::None;
    uint64_t done = 0, total = 0;  // bytes; total is 0 before the description is here
    uint64_t rate = 0;             // bytes a second
};

struct Limits {
    uint64_t down = 0, up = 0;  // bytes a second; 0: none
    /// Holds back so that packets of others on the same line hardly wait (about 25 ms). Turn it off while nobody plays, for
    /// example while guests wait for the map: that is faster. `limit` can be called at any time, with a transfer running.
    bool gentle = true;
};

struct Options {
    /// Gets a ticket from the main server. Called on a thread of the source, may take seconds; empty: not now, it is
    /// asked again later. Without this function there is no server, only `wanted`, `piece` and `give`.
    std::function<std::optional<Ticket>()> tickets;
    /// The names that a ticket's host may have, or be a part of ("example.org" allows "content.example.org"). Empty:
    /// every name, because the main server said it.
    std::vector<std::string> hosts;
    /// Looks at a pack before anything of it is fetched: sizes, kinds of files, the manifest. Called on the source's
    /// thread; may not throw. Without it every pack with safe names and no more than `bytes` is taken.
    std::function<bool(const Hash& id, const std::vector<File>& files)> accept;
    /// A file in which the source remembers where files with which hash are, so that no file is fetched twice.
    std::filesystem::path index;
    /// The most bytes of a pack that is fetched, whatever `accept` says. A description may speak of 32 GiB.
    uint64_t bytes = uint64_t(2) << 30;
};

class ContentSource {
public:
    explicit ContentSource(Options options);
    ~ContentSource();  // waits for a call of `tickets` or `accept` that runs
    ContentSource(const ContentSource&) = delete;
    ContentSource& operator=(const ContentSource&) = delete;

    /// Gives the pack to the room. The files stay in `folder` unchanged until `withdraw`.
    void offer(const Pack& pack, const std::filesystem::path& folder);
    /// The room needs it no more: whoever still fetches it stops.
    void withdraw(const Hash& id);
    /// Fetches the pack. What is there already, whole or in part, is not fetched again. Other files in `into` are
    /// replaced when the pack has their names: give each pack a folder of its own, where nothing else is.
    void need(const Hash& id, const std::filesystem::path& into);
    /// Stops. What has come so far stays for the next time, or is deleted with `remove`.
    void cancel(const Hash& id, bool remove = false);
    Progress progress(const Hash& id) const;
    void limit(const Limits& limits);
    /// Withdraws everything, and asks the server to forget what this account ever offered, in every room.
    void forgetMine();

    // The direct way, over the game's own connection. A guest calls `wanted` now and then, asks the host for these
    // pieces and hands the answers to `give`; the host answers with `piece`.

    /// Up to `count` pieces that nobody was asked for. They come a moment after the first call and are not named
    /// again for 15 seconds.
    std::vector<uint32_t> wanted(const Hash& id, size_t count);
    /// The bytes of a piece of an offered pack; empty: not read from the disk yet (ask again), or there is none.
    std::optional<std::string> piece(const Hash& id, uint32_t index);
    /// The answer to one of `wanted`. False bytes are thrown away and wanted again.
    void give(const Hash& id, uint32_t index, std::string bytes);

private:
    struct Impl;
    std::unique_ptr<Impl> impl;
};

}  // namespace warriorspy::content
