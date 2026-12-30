// SPDX-License-Identifier: MIT
// The source's thread owns everything here but `Impl::Shared`: calls leave a command there and read what the thread
// wrote down last. So no call waits for a disk or a line.
#include "content.h"

#include <algorithm>
#include <chrono>
#include <condition_variable>
#include <cstdio>
#include <deque>
#include <fstream>
#include <future>
#include <map>
#include <mutex>
#include <random>
#include <set>
#include <stdexcept>
#include <thread>
#include "channel.h"
#include "gentle.h"

namespace warriorspy::content {
namespace fs = std::filesystem;
using namespace std::chrono_literals;
using Time = Clock::time_point;

namespace {
constexpr size_t partSize = 16 * 1024, maxRecord = 32 * 1024, maxAsked = 64, maxPacks = 60, maxText = size_t(4) << 20;
/// How long a piece belongs to the direct way after `wanted` named it.
constexpr auto directTime = 15s;
constexpr size_t maxLoaded = 64;

namespace kind {
constexpr uint8_t welcome = 0x81, hello = 0x01, ticket = 0x02, offer = 0x03, withdraw = 0x04, need = 0x05, ask = 0x06, done = 0x07,
                  speed = 0x08, ping = 0x09, forget = 0x0a, text = 0x10, piece = 0x11, want = 0x82,
                  stored = 0x83, pack = 0x84, refused = 0x85, pong = 0x86;
}

fs::path local(std::string_view name) {
    return fs::path(std::u8string(reinterpret_cast<const char8_t*>(name.data()), name.size()));
}
std::string utf8(const fs::path& path) {
    const auto text = path.generic_u8string();
    return {reinterpret_cast<const char*>(text.data()), text.size()};
}
void put(std::string& out, uint64_t value, int size) {
    while (size-- > 0) out += char(value >> (8 * size));
}
std::string_view view(const Hash& hash) { return {reinterpret_cast<const char*>(hash.data()), hash.size()}; }

/// Reads numbers from the front of a message; `good` turns false when it was too short.
struct Reader {
    std::string_view rest;
    bool good = true;
    uint64_t number(size_t size) {
        if (rest.size() < size) {
            good = false;
            return 0;
        }
        uint64_t out = 0;
        for (size_t i = 0; i < size; ++i) out = out << 8 | uint8_t(rest[i]);
        rest.remove_prefix(size);
        return out;
    }
};

std::optional<std::string> readAt(const fs::path& path, uint64_t offset, size_t size) {
    std::ifstream file(path, std::ios::binary);
    std::string out(size, '\0');
    if (!file.seekg(std::streamoff(offset)) || !file.read(out.data(), std::streamsize(size))) return {};
    return out;
}

bool writeAt(const fs::path& path, uint64_t offset, std::string_view bytes) {
    std::error_code error;
    if (!fs::exists(path, error)) std::ofstream(path, std::ios::binary);
    std::fstream file(path, std::ios::binary | std::ios::in | std::ios::out);
    return file.seekp(std::streamoff(offset)) && file.write(bytes.data(), std::streamsize(bytes.size())) && file.flush();
}

/// The size of a plain file, not of a link or a folder.
std::optional<uint64_t> plainFile(const fs::path& path) {
    std::error_code error;
    if (fs::symlink_status(path, error).type() != fs::file_type::regular) return {};
    const auto size = fs::file_size(path, error);
    if (error) return {};
    return size;
}

/// Bytes a second over the last moment.
class Meter {
public:
    void add(uint64_t bytes) { sum += bytes; }
    uint64_t rate(Time now) {
        const double time = seconds(now - since);
        if (time >= 0.5) {
            const double fresh = double(sum) / time;
            value = value ? value * 0.5 + fresh * 0.5 : fresh;
            if (value < 1) value = 0;
            sum = 0;
            since = now;
        }
        return uint64_t(value);
    }

private:
    uint64_t sum = 0;
    double value = 0;
    Time since = Clock::now();
};

/// What the server said about an offer or a need.
struct ServerSide {
    uint32_t number = 0;  // on this connection; 0: it does not know
    Time again{};         // not before
    Reason reason = Reason::None;
    bool ready = false;  // a need: the server has the pack too, so pieces can be asked for
};

struct Offer {
    Pack pack;
    fs::path folder;
    ServerSide server;
    std::deque<uint32_t> want;
    size_t stored = 0;
    bool told = false;
    Meter meter;
    std::string sending;  // the piece on its way
    uint32_t sendingPiece = 0;
    size_t sent = 0;
};

/// Looking at one file of a needed pack, piece by piece, so that everything else goes on meanwhile.
struct Look {
    enum Stage { InPlace, Elsewhere, Part, Whole } stage = InPlace;
    size_t file = 0;
    uint64_t at = 0;
    bool open = false;
    fs::path from;
    std::unique_ptr<Sha256> sum;
    std::vector<fs::path> others;
};

struct Need {
    fs::path into;
    std::optional<Pack> pack;
    std::string text;       // of the description, from the server
    size_t textSize = 0;
    std::string directText;  // and the direct way's
    Time directTextUntil{};
    ServerSide server;
    std::vector<bool> have;
    std::vector<Time> direct;  // until then the direct way has it
    std::set<uint32_t> asked;
    std::vector<size_t> left;  // missing pieces of each file
    std::deque<Look> looks;
    std::vector<bool> looked, placed;
    size_t next = 0;  // all pieces before it are here
    size_t open = 0;  // files that are not in their place
    uint64_t done = 0;
    Reason failed = Reason::None;
    Time heard{};  // from the server
    Meter meter;

    bool over() const { return failed != Reason::None || (pack && open == 0); }
    fs::path place(size_t file) const { return into / local(pack->files()[file].name); }
    fs::path part(size_t file, const char* end = ".part") const {
        auto out = place(file);
        out += end;
        return out;
    }
};

struct Command {
    enum Kind { Offer, Withdraw, NeedIt, Cancel, Remove, Load, Give, Forget } kind;
    Hash id{};
    fs::path path;
    std::optional<Pack> pack;
    uint32_t index = 0;
    std::string bytes;
};

/// The connection to the server, from the ticket to the end.
struct Line {
    enum Phase { Connecting, Greeting, Open } phase = Connecting;
    std::unique_ptr<Socket> socket;
    Handshake handshake;
    std::string in, out;
    Time began = Clock::now(), heard = began, pinged{}, opened{};
    struct Ping {
        Time at;
        uint64_t sent;  // bytes of pieces before it
    };
    std::deque<Ping> pings;
    uint32_t next = 1;
    // The piece that comes in.
    uint32_t number = 0, piece = 0;
    std::string partial;
    uint64_t told = 0;  // the speed it was told
};

/// A ticket on its way: the game's function, then the system's names.
struct Fetch {
    std::future<std::optional<Ticket>> ticket;
    std::optional<Ticket> got;
    std::future<std::vector<std::string>> addresses;
};
}  // namespace

struct ContentSource::Impl {
    explicit Impl(Options given) : options(std::move(given)) {
        readIndex();
        thread = std::thread([this] { run(); });
    }
    ~Impl() {
        {
            std::lock_guard lock(mutex);
            stop = true;
        }
        bell.notify_all();
        thread.join();
    }

    // What the calls share with the thread.
    struct Wish {
        size_t count = 0;
        Time asked{};
        std::vector<uint32_t> pieces;
    };
    mutable std::mutex mutex;
    std::condition_variable bell;
    bool stop = false;
    std::vector<Command> commands;
    Limits limits;
    std::map<Hash, Progress> seen;
    std::map<Hash, Wish> wishes;
    std::map<Hash, std::string> texts;
    std::map<std::pair<Hash, uint32_t>, std::string> loaded;
    std::deque<std::pair<Hash, uint32_t>> loadedOrder;
    std::set<std::pair<Hash, uint32_t>> loading;
    size_t giving = 0;

    void command(Command command) {
        {
            std::lock_guard lock(mutex);
            commands.push_back(std::move(command));
        }
        bell.notify_all();
    }

    // The thread's own.
    Options options;
    std::map<Hash, Offer> offers;
    std::map<Hash, Need> needs;
    std::multimap<Hash, fs::path> known;
    Limits limit;
    std::optional<Line> line;
    std::optional<Fetch> fetch;
    std::optional<Ticket> ticket;
    Time ticketSince{};
    double ticketLasts = 1;  // seconds from then on
    std::vector<std::string> addresses;
    size_t address = 0;
    int failures = 0;
    Time retry{};
    Reason lineReason = Reason::None;
    std::mt19937 random{std::random_device{}()};
    bool forget = false;
    Delay delay;
    Gentle gentleDown, gentleUp;
    Time updated = Clock::now(), poured = updated, idleSince = updated;
    uint64_t gotBytes = 0, sentBytes = 0, arrivedBytes = 0;  // arrivedBytes: of those sent, how many are there
    uint64_t gotBefore = 0, arrivedBefore = 0;
    double tokens = 0;
    bool pacing = false, moving = false;
    std::thread thread;

    // --- Known files -------------------------------------------------------------------------------------------

    void readIndex() {
        if (options.index.empty()) return;
        std::ifstream file(options.index, std::ios::binary);
        std::deque<std::string> lines;
        size_t all = 0;
        for (std::string text; std::getline(file, text); ++all) {
            lines.push_back(std::move(text));
            if (lines.size() > 20000) lines.pop_front();
        }
        file.close();
        for (const auto& text : lines) {
            const auto hash = hashFromHex(std::string_view(text).substr(0, 64));
            if (hash && text.size() > 65) known.emplace(*hash, local(std::string_view(text).substr(65)));
        }
        if (all > lines.size() * 2) {
            std::ofstream again(options.index, std::ios::binary | std::ios::trunc);
            for (const auto& text : lines) again << text << '\n';
        }
    }

    void remember(const Hash& hash, const fs::path& path) {
        std::error_code error;
        auto full = fs::absolute(path, error).lexically_normal();
        if (error) full = path;
        const auto [from, to] = known.equal_range(hash);
        if (std::any_of(from, to, [&](const auto& entry) { return entry.second == full; })) return;
        known.emplace(hash, full);
        const auto name = utf8(full);
        if (options.index.empty() || name.find('\n') != std::string::npos) return;
        std::ofstream(options.index, std::ios::binary | std::ios::app) << hex(hash) << ' ' << name << '\n';
    }

    // --- The loop ----------------------------------------------------------------------------------------------

    void run() {
        for (;;) {
            std::vector<Command> todo;
            {
                std::lock_guard lock(mutex);
                if (stop) break;
                todo.swap(commands);
                limit = limits;
                giving = 0;
            }
            for (auto& one : todo) obey(one);
            bool busy = false;
            for (auto& [id, need] : needs) busy |= look(id, need);
            const auto now = Clock::now();
            try {
                connection(now);
            } catch (const std::exception&) {
                drop(Reason::NoServer);
            }
            publish(now);
            if (line) {
                const bool out = line->phase == Line::Connecting || !line->out.empty();
                line->socket->wait(out, busy ? 0 : pacing ? 3 : moving ? 15 : 50);
            } else {
                std::unique_lock lock(mutex);
                const auto pause = busy ? 0ms : fetch ? 20ms : 100ms;
                bell.wait_for(lock, pause, [&] { return stop || !commands.empty(); });
            }
        }
    }

    void obey(Command& todo) {
        switch (todo.kind) {
            case Command::Offer: {
                Offer offer{std::move(*todo.pack), todo.path, {}, {}, 0, false, {}, {}, 0, 0};
                for (const auto& file : offer.pack.files()) remember(file.hash, offer.folder / local(file.name));
                offers.insert_or_assign(todo.id, std::move(offer));
                break;
            }
            case Command::Withdraw:
                if (const auto at = offers.find(todo.id); at != offers.end()) {
                    // Without a connection now, the room forgets it by itself some hours after it closed.
                    if (at->second.server.number && line) {
                        std::string body;
                        put(body, at->second.server.number, 4);
                        send(kind::withdraw, body, view(todo.id));
                    }
                    offers.erase(at);
                }
                break;
            case Command::NeedIt: {
                auto& need = needs[todo.id];
                if (need.failed == Reason::None && !need.into.empty() && need.into == todo.path && !need.over()) break;
                tellDone(need);
                need = Need{};
                need.into = todo.path;
                if (const auto at = offers.find(todo.id); at != offers.end()) described(todo.id, need, at->second.pack);
                break;
            }
            case Command::Cancel:
            case Command::Remove:
                if (const auto at = needs.find(todo.id); at != needs.end()) {
                    tellDone(at->second);
                    std::error_code error;
                    if (todo.kind == Command::Remove && at->second.pack)
                        for (size_t i = 0; i < at->second.pack->files().size(); ++i) {
                            fs::remove(at->second.part(i), error);
                            fs::remove(at->second.part(i, ".copy"), error);
                            if (at->second.placed[i]) fs::remove(at->second.place(i), error);
                        }
                    needs.erase(at);
                }
                break;
            case Command::Load: load(todo.id, todo.index); break;
            case Command::Give:
                if (const auto at = needs.find(todo.id); at != needs.end()) given(todo.id, at->second, todo.index, todo.bytes);
                break;
            case Command::Forget:
                offers.clear();
                forget = true;
                break;
        }
    }

    void load(const Hash& id, uint32_t index) {
        std::optional<std::string> bytes;
        if (const auto at = offers.find(id); at != offers.end() && index < at->second.pack.pieces()) {
            const auto place = at->second.pack.place(index);
            bytes = readAt(at->second.folder / local(at->second.pack.files()[place.file].name), place.offset, place.size);
            // The player changed the file: what is in it now was not offered to anybody.
            if (bytes && Sha256::of(*bytes) != at->second.pack.piece(index)) bytes.reset();
        }
        std::lock_guard lock(mutex);
        loading.erase({id, index});
        if (!bytes) return;
        if (loaded.insert_or_assign({id, index}, std::move(*bytes)).second) loadedOrder.push_back({id, index});
        while (loadedOrder.size() > maxLoaded) {
            loaded.erase(loadedOrder.front());
            loadedOrder.pop_front();
        }
    }

    // --- A needed pack -----------------------------------------------------------------------------------------

    void described(const Hash& id, Need& need, const Pack& pack) {
        if (need.pack || need.failed != Reason::None) return;
        if (pack.bytes() > options.bytes) return fail(need, Reason::TooLarge);
        const bool accepted = !options.accept || options.accept(id, pack.files());
        if (!accepted) return fail(need, Reason::Refused);
        need.pack = pack;
        need.text.clear();
        need.directText.clear();
        const size_t files = pack.files().size();
        need.have.assign(pack.pieces(), false);
        need.direct.assign(pack.pieces(), Time{});
        need.left.resize(files);
        need.looked.assign(files, false);
        need.placed.assign(files, false);
        need.open = files;
        for (size_t i = 0; i < files; ++i) {
            need.left[i] = pack.firstPiece(i + 1) - pack.firstPiece(i);
            Look look;
            look.file = i;
            need.looks.push_back(std::move(look));
        }
    }

    void fail(Need& need, Reason why) {
        tellDone(need);
        need.failed = why;
        need.looks.clear();
    }

    /// No links on the way: a file must not land outside of `into`.
    bool folders(const Need& need, size_t file) {
        std::error_code error;
        fs::create_directories(need.into, error);
        auto at = need.into;
        const auto name = local(need.pack->files()[file].name);
        for (const auto& part : name.parent_path()) {
            at /= part;
            fs::create_directory(at, error);
            if (fs::symlink_status(at, error).type() != fs::file_type::directory) return false;
        }
        return !fs::is_symlink(fs::symlink_status(need.part(file), error)) &&
               !fs::is_symlink(fs::symlink_status(need.part(file, ".copy"), error));
    }

    void inPlace(Need& need, size_t file) {
        need.looked[file] = need.placed[file] = true;
        --need.open;
        for (size_t i = need.pack->firstPiece(file); i < need.pack->firstPiece(file + 1); ++i) have(need, i, false);
        remember(need.pack->files()[file].hash, need.place(file));
        if (need.open == 0) tellDone(need);
    }

    bool have(Need& need, size_t piece, bool checkFile = true) {
        if (need.have[piece]) return false;
        const auto place = need.pack->place(piece);
        need.have[piece] = true;
        need.done += place.size;
        while (need.next < need.have.size() && need.have[need.next]) ++need.next;
        if (--need.left[place.file] == 0 && checkFile) whole(need, place.file);
        return true;
    }

    /// Every piece of the file is here: one more look at the whole, then it gets its name.
    void whole(Need& need, size_t file) {
        Look look;
        look.stage = Look::Whole;
        look.file = file;
        need.looks.push_front(std::move(look));
    }

    bool place(Need& need, size_t file, const fs::path& from) {
        std::error_code error;
        if (plainFile(from) != need.pack->files()[file].size) return false;
        fs::rename(from, need.place(file), error);
        if (error) {  // some systems do not replace
            fs::remove(need.place(file), error);
            fs::rename(from, need.place(file), error);
        }
        return !error;
    }

    /// One step of looking at the files; false when there is nothing to look at.
    bool look(const Hash&, Need& need) {
        if (need.looks.empty() || need.failed != Reason::None) return false;
        const auto now = need.looks.front().file;
        try {
            step(need, need.looks.front());
        } catch (const std::exception&) {
            fail(need, Reason::Disk);
            return true;
        }
        if (need.failed == Reason::None && !need.looks.empty() && need.looks.front().file == now && need.placed[now])
            need.looks.pop_front();
        return true;
    }

    void step(Need& need, Look& look) {
        const auto& file = need.pack->files()[look.file];
        auto next = [&](Look::Stage stage) {
            look.stage = stage;
            look.open = false;
            look.at = 0;
        };
        // Reads the next piece of `from` and adds it to the sum; empty at the end.
        auto read = [&](std::string& bytes) {
            const auto size = size_t(std::min<uint64_t>(pieceSize, file.size - look.at));
            auto got = size ? readAt(look.from, look.at, size) : std::string();
            if (!got) return false;
            bytes = std::move(*got);
            look.at += size;
            if (look.sum) look.sum->add(bytes);
            return true;
        };
        std::string bytes;
        switch (look.stage) {
            case Look::InPlace:
                if (!look.open) {
                    if (!folders(need, look.file)) throw std::runtime_error("folder");
                    look.from = need.place(look.file);
                    const auto [from, to] = known.equal_range(file.hash);
                    for (auto at = from; at != to; ++at) look.others.push_back(at->second);
                    if (plainFile(look.from) != file.size) return next(Look::Elsewhere);
                    look.open = true;
                    look.sum = std::make_unique<Sha256>();
                }
                if (!read(bytes)) return next(Look::Elsewhere);
                if (look.at < file.size) return;
                if (look.sum->finish() != file.hash) return next(Look::Elsewhere);
                return inPlace(need, look.file);
            case Look::Elsewhere: {
                const auto copy = need.part(look.file, ".copy");
                std::error_code error;
                if (!look.open) {
                    if (look.others.empty()) return next(Look::Part);
                    look.from = look.others.back();
                    look.others.pop_back();
                    if (plainFile(look.from) != file.size) return;
                    fs::remove(copy, error);
                    look.open = true;
                    look.at = 0;
                    look.sum = std::make_unique<Sha256>();
                }
                const auto at = look.at;
                if (!read(bytes)) {
                    look.open = false;
                    return;
                }
                if (!writeAt(copy, at, bytes)) throw std::runtime_error("write");
                if (look.at < file.size) return;
                look.open = false;
                if (look.sum->finish() != file.hash) {
                    fs::remove(copy, error);
                    return;
                }
                if (!place(need, look.file, copy)) throw std::runtime_error("rename");
                fs::remove(need.part(look.file), error);
                return inPlace(need, look.file);
            }
            case Look::Part: {
                if (!look.open) {
                    look.from = need.part(look.file);
                    look.sum.reset();
                    look.open = true;
                    const auto size = plainFile(look.from);
                    if (file.size == 0) {
                        if (size && *size) fs::resize_file(look.from, 0);
                        if (!writeAt(look.from, 0, {})) throw std::runtime_error("write");
                        return next(Look::Whole);
                    }
                    if (!size) look.at = file.size;
                    // Left by another pack, where the file with this name was longer.
                    if (size && *size > file.size) fs::resize_file(look.from, file.size);
                }
                const auto place = need.pack->firstPiece(look.file) + size_t(look.at / pieceSize);
                if (look.at < file.size && read(bytes)) {
                    // The last piece of the file makes a new look, in front of this one.
                    const bool good = Sha256::of(bytes) == need.pack->piece(place);
                    if (look.at < file.size) {
                        if (good) have(need, place);
                        return;
                    }
                    need.looked[look.file] = true;
                    need.looks.pop_front();
                    if (good) have(need, place);
                    return;
                }
                // A hole at the end: whatever comes after it is not there either.
                need.looked[look.file] = true;
                need.looks.pop_front();
                return;
            }
            case Look::Whole:
                if (!look.open) {
                    look.from = need.part(look.file);
                    look.open = true;
                    look.at = 0;
                    look.sum = std::make_unique<Sha256>();
                }
                if (!read(bytes)) throw std::runtime_error("read");
                if (look.at < file.size) return;
                if (look.sum->finish() != file.hash) {
                    // Each piece was right, so the description itself lies about the file.
                    std::error_code error;
                    fs::remove(look.from, error);
                    return fail(need, Reason::Damaged);
                }
                if (!place(need, look.file, look.from)) throw std::runtime_error("rename");
                return inPlace(need, look.file);
        }
    }

    /// A piece from anywhere. False when it is not the right one.
    bool piece(Need& need, uint32_t index, std::string_view bytes) {
        if (index >= need.have.size()) return false;
        if (need.have[index]) return true;
        const auto place = need.pack->place(index);
        if (!need.looked[place.file]) return true;  // the disk comes first; it is asked for again if it was not there
        if (bytes.size() != place.size || Sha256::of(bytes) != need.pack->piece(index)) return false;
        std::error_code error;
        if (!writeAt(need.part(place.file), place.offset, bytes)) {
            fail(need, Reason::Disk);
            return true;
        }
        need.meter.add(bytes.size());
        have(need, index);
        return true;
    }

    void given(const Hash& id, Need& need, uint32_t index, std::string& bytes) {
        if (need.over()) return;
        if (index >= descriptionPiece) {
            if (need.pack) return;
            const size_t at = size_t(index - descriptionPiece) * pieceSize;
            if (at != need.directText.size() || at + bytes.size() > maxText) return;
            need.directText += bytes;
            need.directTextUntil = {};
            if (bytes.size() == pieceSize) return;
            auto pack = Sha256::of(need.directText) == id ? Pack::read(std::move(need.directText)) : std::nullopt;
            const bool right = pack.has_value();
            need.directText.clear();
            if (right) described(id, need, *pack);
            return;
        }
        if (!need.pack || index >= need.have.size()) return;
        need.direct[index] = {};
        piece(need, index, bytes);
    }

    // --- The connection ----------------------------------------------------------------------------------------

    void drop(Reason why) {
        lineReason = why;
        line.reset();
        delay = {};
        for (auto& [id, offer] : offers) {
            offer.server.number = 0;
            offer.want.clear();
            offer.sending.clear();
        }
        for (auto& [id, need] : needs) {
            need.server.number = 0;
            need.server.ready = false;
            need.asked.clear();
            need.text.clear();
        }
        if (why == Reason::None) return;
        if (failures >= 2) ticket.reset();  // the server may have moved
        failures = std::min(failures + 1, 7);
        ++address;
        const double pause = std::min(30.0, 0.5 * double(1 << failures));
        retry = Clock::now() + std::chrono::milliseconds(int(1000 * pause * std::uniform_real_distribution(0.7, 1.3)(random)));
    }

    /// Something to do for the server.
    bool wantsLine() const {
        return forget || !offers.empty() ||
               std::any_of(needs.begin(), needs.end(), [](const auto& entry) { return !entry.second.over(); });
    }

    void getTicket() {
        fetch.emplace();
        fetch->ticket = std::async(std::launch::async, [tickets = options.tickets]() -> std::optional<Ticket> {
            try {
                return tickets();
            } catch (...) {
                return {};
            }
        });
    }

    bool allowed(const std::string& host) const {
        return options.hosts.empty() || std::any_of(options.hosts.begin(), options.hosts.end(), [&](const auto& name) {
            return host == name || (host.size() > name.size() && host.ends_with(name) && host[host.size() - name.size() - 1] == '.');
        });
    }

    /// Follows a ticket on its way.
    void fetching(Time now) {
        if (fetch->ticket.valid()) {
            if (fetch->ticket.wait_for(0s) != std::future_status::ready) return;
            fetch->got = fetch->ticket.get();
            auto& got = fetch->got;
            if (got && (got->ticket.empty() || got->ticket.size() > 1024 || !got->port || !allowed(got->host))) got.reset();
            if (!got) {
                fetch.reset();
                if (!line) return drop(Reason::Ticket);
                retry = now + 30s;
                return;
            }
            if (line && ticket && ticket->key == got->key && ticket->host == got->host && ticket->port == got->port) {
                ticket = std::move(got);
                counts(ticket->seconds, now);
                retry = now + 10s;
                fetch.reset();
                send(kind::ticket, ticket->ticket);
                return;
            }
            // The system's search for a name cannot be stopped, so nobody waits for its thread.
            std::promise<std::vector<std::string>> promise;
            fetch->addresses = promise.get_future();
            std::thread([promise = std::move(promise), host = got->host, port = got->port]() mutable {
                try {
                    promise.set_value(resolve(host, port));
                } catch (...) {
                    promise.set_value({});
                }
            }).detach();
            return;
        }
        if (fetch->addresses.wait_for(0s) != std::future_status::ready) return;
        addresses = fetch->addresses.get();
        ticket = std::move(fetch->got);
        counts(ticket->seconds, now);
        fetch.reset();
        if (line) drop(Reason::None);
        if (addresses.empty()) {
            ticket.reset();
            drop(Reason::NoServer);
        }
    }

    void counts(double lasts, Time now) {
        ticketSince = now;
        ticketLasts = std::max(1.0, lasts);
    }
    double ticketAge(Time now) const { return seconds(now - ticketSince) / ticketLasts; }

    void connection(Time now) {
        if (!options.tickets) return;
        if (fetch) fetching(now);
        if (wantsLine()) idleSince = now;
        if (!line) {
            if (!wantsLine() || fetch || now < retry) return;
            if (!ticket || ticketAge(now) > 0.8) return getTicket();
            line.emplace();
            arrivedBytes = arrivedBefore = sentBytes;  // what was on the way is lost
            line->socket = std::make_unique<Socket>(addresses[address % addresses.size()]);
            return;
        }
        if (now - idleSince > 10s) return drop(Reason::None);
        if (line->phase == Line::Connecting) {
            if (now - line->began > 8s) throw std::runtime_error("no answer");
            if (!line->socket->connected()) return;
            line->out = line->handshake.hello();
            line->phase = Line::Greeting;
        }
        std::exception_ptr ended;
        try {
            for (int i = 0; i < 32 && line->socket->read(line->in); ++i) line->heard = now;
        } catch (const std::exception&) {
            ended = std::current_exception();  // what came before may say why
        }
        if (line->phase == Line::Greeting) {
            if (ended) std::rethrow_exception(ended);
            if (now - line->began > 15s) throw std::runtime_error("no answer");
            line->socket->write(line->out);
            if (line->in.size() < Handshake::replySize) return;
            line->handshake.finish(std::string_view(line->in).substr(0, Handshake::replySize), ticket->key);
            line->in.erase(0, Handshake::replySize);
            line->phase = Line::Open;
            line->opened = now;
            send(kind::hello, "\x01", ticket->ticket);
        }
        if (!receive(now)) return;
        if (ended) std::rethrow_exception(ended);
        if (now - line->heard > 40s) throw std::runtime_error("silence");
        if (now - line->opened > 20s) failures = 0;
        if (!fetch && now > retry && ticketAge(now) > 0.5) getTicket();
        talk(now);
        speeds(now);
        upload(now);
        line->socket->write(line->out);
    }

    void send(uint8_t kind, std::string_view body, std::string_view more = {}) {
        if (!line || line->phase != Line::Open) return;
        std::string plain(1, char(kind));
        plain += body;
        plain += more;
        line->handshake.out->seal(plain, line->out);
    }

    void tellDone(Need& need) {
        if (need.server.number && line) {
            std::string body;
            put(body, need.server.number, 4);
            send(kind::done, body);
        }
        need.server.number = 0;
        need.server.ready = false;
        need.asked.clear();
    }

    /// Reads what came; false when the connection is over.
    bool receive(Time now) {
        size_t at = 0;
        std::string plain;
        const std::string_view in = line->in;
        while (in.size() - at >= 2) {
            const size_t size = size_t(uint8_t(in[at])) << 8 | uint8_t(in[at + 1]);
            if (size < 17 || size > maxRecord + 16) throw std::runtime_error("bad record");
            if (in.size() - at - 2 < size) break;
            if (!line->handshake.in->open(in.substr(at + 2, size), plain)) throw std::runtime_error("bad record");
            at += 2 + size;
            if (!message(uint8_t(plain[0]), std::string_view(plain).substr(1), now)) return false;
        }
        line->in.erase(0, at);
        return true;
    }

    template <class Map>
    static auto* byNumber(Map& map, uint64_t number) {
        for (auto& entry : map)
            if (number && entry.second.server.number == number) return &entry;
        return static_cast<typename Map::value_type*>(nullptr);
    }

    static bool lasts(Reason why) {  // a reason that another try does not change
        return why == Reason::NotAllowed || why == Reason::TooLarge || why == Reason::Blocked || why == Reason::Gone ||
               why == Reason::Damaged || why == Reason::BadRequest;
    }

    bool message(uint8_t what, std::string_view body, Time now) {
        Reader read{body};
        switch (what) {
            case kind::welcome: {
                // Its clock decides, and may not be the one of the server that gave the ticket.
                const auto lasts = read.number(4);
                if (read.good && ticket) counts(double(lasts), now);
                break;
            }
            case kind::want: {
                auto* offer = byNumber(offers, read.number(4));
                if (!offer) break;
                while (read.rest.size() >= 4) {
                    const auto index = uint32_t(read.number(4));
                    if (index < offer->second.pack.pieces() && offer->second.want.size() < 1024) offer->second.want.push_back(index);
                }
                break;
            }
            case kind::stored: {
                auto* offer = byNumber(offers, read.number(4));
                const auto stored = size_t(read.number(4));
                if (!offer || !read.good) break;
                offer->second.stored = std::min(stored, offer->second.pack.pieces());
                offer->second.told = true;
                break;
            }
            case kind::pack: {
                auto* need = byNumber(needs, read.number(4));
                const auto size = size_t(read.number(4));
                if (!read.good || size > maxText) throw std::runtime_error("bad message");
                if (!need) break;
                need->second.server.ready = true;
                need->second.text.clear();
                need->second.textSize = size;
                break;
            }
            case kind::text: {
                auto* entry = byNumber(needs, read.number(4));
                gotBytes += read.rest.size();
                if (!entry || entry->second.pack) break;
                auto& need = entry->second;
                need.text += read.rest;
                if (need.text.size() < need.textSize) break;
                auto pack = Sha256::of(need.text) == entry->first ? Pack::read(std::move(need.text)) : std::nullopt;
                if (pack) described(entry->first, need, *pack);
                else fail(need, Reason::Refused);
                break;
            }
            case kind::piece: arrived(read, now); break;
            case kind::pong: {
                if (line->pings.empty()) break;
                delay.sample(seconds(now - line->pings.front().at));
                arrivedBytes = std::max(arrivedBytes, line->pings.front().sent);
                line->pings.pop_front();
                break;
            }
            case kind::refused: {
                const auto number = read.number(4);
                const auto code = read.number(1);
                const auto again = read.number(4);
                if (!read.good) break;
                const auto why = code >= 1 && code <= 9 ? Reason(int(Reason::BadRequest) + int(code) - 1) : Reason::BadRequest;
                if (number == 0) {
                    // A ticket that counted for a while has only become old.
                    if (why == Reason::Ticket) ticket.reset();
                    drop(why);
                    if (again) retry = Clock::now() + std::chrono::seconds(std::min<uint64_t>(again, 3600));
                    return false;
                }
                const auto when = now + std::chrono::seconds(std::clamp<uint64_t>(again, 30, 86400));
                if (auto* offer = byNumber(offers, number)) offer->second.server = {0, when, why, false};
                if (auto* offer = byNumber(offers, number)) offer->second.want.clear();
                if (auto* need = byNumber(needs, number)) {
                    need->second.server = {0, when, why, false};
                    need->second.asked.clear();
                }
                break;
            }
            default: break;  // of a later version
        }
        return true;
    }

    void arrived(Reader read, Time now) {
        const auto number = uint32_t(read.number(4)), index = uint32_t(read.number(4));
        const auto place = size_t(read.number(4));
        if (!read.good) throw std::runtime_error("bad message");
        gotBytes += read.rest.size();
        if (place == 0) {
            line->number = number;
            line->piece = index;
            line->partial.clear();
        }
        if (line->number != number || line->piece != index || line->partial.size() != place ||
            place + read.rest.size() > pieceSize)
            throw std::runtime_error("bad message");
        line->partial += read.rest;
        auto* entry = byNumber(needs, number);
        if (!entry || !entry->second.pack || index >= entry->second.pack->pieces()) return;
        auto& need = entry->second;
        need.heard = now;
        if (line->partial.size() < need.pack->place(index).size) return;
        need.asked.erase(index);
        if (!piece(need, index, line->partial)) throw std::runtime_error("false piece");
        line->partial.clear();
    }

    /// Tells the server what this player has and needs.
    void talk(Time now) {
        if (forget) {
            send(kind::forget, {});
            forget = false;
        }
        size_t open = 0;
        for (auto& [id, offer] : offers) open += offer.server.number != 0;
        for (auto& [id, offer] : offers) {
            auto& server = offer.server;
            if (server.number || lasts(server.reason) || now < server.again || open >= maxPacks) continue;
            server = {line->next++, {}, Reason::None, false};
            ++open;
            offer.told = false;
            std::string body;
            put(body, server.number, 4);
            body += view(id);
            const auto& text = offer.pack.text();
            put(body, text.size(), 4);
            send(kind::offer, body);
            for (size_t at = 0; at < text.size(); at += partSize) {
                body.clear();
                put(body, server.number, 4);
                send(kind::text, body, std::string_view(text).substr(at, partSize));
            }
        }
        open = 0;
        for (auto& [id, need] : needs) open += need.server.number != 0;
        for (auto& [id, need] : needs) {
            if (need.over()) continue;
            auto& server = need.server;
            if (!server.number) {
                if (lasts(server.reason) || now < server.again || open >= maxPacks) continue;
                server = {line->next++, {}, Reason::None, false};
                ++open;
                std::string body;
                put(body, server.number, 4);
                send(kind::need, body, view(id));
            }
        }
        ask(now);
    }

    /// Two seconds' worth of pieces are on order, so that a new speed or the direct way counts soon.
    void ask(Time now) {
        size_t most = maxAsked;
        if (line->told) most = std::clamp<size_t>(size_t(double(line->told) * 2 / double(pieceSize)), 2, maxAsked);
        size_t asked = 0;
        for (const auto& [id, need] : needs) asked += need.asked.size();
        if (asked * 4 > most * 3) return;
        for (auto& [id, need] : needs) {
            if (!need.server.ready || !need.pack || need.over()) continue;
            std::string body;
            put(body, need.server.number, 4);
            const size_t before = asked;
            for (size_t i = need.next; i < need.have.size() && asked < most; ++i) {
                if (!missingNow(need, i, now)) continue;
                need.asked.insert(uint32_t(i));
                put(body, i, 4);
                ++asked;
            }
            if (asked > before) {
                if (need.asked.size() == asked - before) need.heard = now;
                send(kind::ask, body);
            }
        }
    }

    /// Nobody was asked for it, and the disk was looked at.
    static bool missingNow(const Need& need, size_t i, Time now) {
        return !need.have[i] && need.direct[i] < now && !need.asked.contains(uint32_t(i)) &&
               need.looked[need.pack->place(i).file];
    }

    void speeds(Time now) {
        bool up = false, down = false;
        for (const auto& [id, offer] : offers) up |= !offer.want.empty() || !offer.sending.empty();
        for (const auto& [id, need] : needs) down |= !need.asked.empty();
        moving = up || down;
        const auto pause = !moving ? 20000ms : gotBytes - gotBefore + sentBytes - arrivedBytes > 25000 ? 25ms : 50ms;
        if (now - line->pinged >= pause && line->pings.size() < 64) {
            std::string body;
            put(body, uint64_t(line->pings.size()), 8);
            send(kind::ping, body);
            line->pings.push_back({now, sentBytes});
            line->pinged = now;
        }
        const double time = seconds(now - updated);
        if (time < 0.1) return;
        const double open = line->pings.empty() ? 0 : seconds(now - line->pings.front().at);
        const auto way = delay.take(open);
        if (way) {
            // Without holding back the queue is ours all the time: nothing to learn from, and it starts anew afterwards.
            if (!limit.gentle) gentleDown = gentleUp = Gentle(delay.shortest());
            else if (down) gentleDown.update(*way, double(gotBytes - gotBefore) / time);
            if (up && limit.gentle) gentleUp.update(*way, double(arrivedBytes - arrivedBefore) / time);
        }
        // A lost packet holds everything up, and what comes after it came in all of this time.
        if (way || !moving || time > 2) {
            updated = now;
            gotBefore = gotBytes;
            arrivedBefore = arrivedBytes;
        }
        const auto speed = uint64_t(pace(limit.down, gentleDown));
        const double change = double(speed) - double(line->told);
        if (speed != line->told && (!speed || !line->told || std::abs(change) > 0.03 * double(line->told))) {
            std::string body;
            put(body, speed, 8);
            send(kind::speed, body);
            line->told = speed;
        }
    }

    double pace(uint64_t most, const Gentle& gentle) const {
        if (!limit.gentle) return double(most);
        return most ? std::min(double(most), gentle.rate()) : gentle.rate();
    }

    /// Sends pieces that the server asked for, at the speed that is allowed.
    void upload(Time now) {
        const double rate = pace(limit.up, gentleUp);
        const size_t part = rate > 0 ? std::clamp<size_t>(size_t(rate / 100), 1200, partSize) : partSize;
        tokens = std::min(tokens + rate * seconds(now - poured), std::max(rate * 0.03, double(part)));
        poured = now;
        pacing = false;
        for (auto& [id, offer] : offers) {
            while (offer.server.number && (!offer.sending.empty() || !offer.want.empty())) {
                if (line->out.size() > 256 * 1024) return;
                if (rate > 0 && tokens < double(part)) {
                    pacing = true;
                    return;
                }
                if (offer.sending.empty()) {
                    offer.sendingPiece = offer.want.front();
                    offer.want.pop_front();
                    const auto place = offer.pack.place(offer.sendingPiece);
                    auto bytes = readAt(offer.folder / local(offer.pack.files()[place.file].name), place.offset, place.size);
                    if (!bytes || Sha256::of(*bytes) != offer.pack.piece(offer.sendingPiece)) {
                        // The player changed the file. Another one may still have it as it was.
                        std::string body;
                        put(body, offer.server.number, 4);
                        send(kind::withdraw, body, view(id));
                        offer.server = {0, {}, Reason::Damaged, false};
                        offer.want.clear();
                        break;
                    }
                    offer.sending = std::move(*bytes);
                    offer.sent = 0;
                }
                const auto bytes = std::string_view(offer.sending).substr(offer.sent, part);
                std::string body;
                put(body, offer.server.number, 4);
                put(body, offer.sendingPiece, 4);
                put(body, offer.sent, 4);
                send(kind::piece, body, bytes);
                offer.sent += bytes.size();
                offer.meter.add(bytes.size());
                sentBytes += bytes.size();
                tokens -= double(bytes.size());
                if (offer.sent == offer.sending.size()) offer.sending.clear();
            }
        }
    }

    // --- What the calls see ------------------------------------------------------------------------------------

    void publish(Time now) {
        const Reason server = line && line->phase == Line::Open ? Reason::None : lineReason;
        std::lock_guard lock(mutex);
        for (auto& [id, need] : needs) {
            const auto at = seen.find(id);
            if (at != seen.end()) at->second = progress(need, server, now);
        }
        for (auto& [id, offer] : offers) {
            const auto at = seen.find(id);
            if (at == seen.end() || needs.contains(id)) continue;
            Progress out;
            out.total = offer.pack.bytes();
            out.done = offer.pack.pieces() ? uint64_t(double(out.total) * double(offer.stored) / double(offer.pack.pieces())) : 0;
            out.rate = offer.meter.rate(now);
            out.reason = offer.server.reason != Reason::None ? offer.server.reason : server;
            const bool all = offer.told && offer.stored == offer.pack.pieces();
            out.state = lasts(offer.server.reason)                                            ? State::Failed
                        : all                                                                 ? State::Done
                        : out.rate || !offer.want.empty() || !offer.sending.empty()           ? State::Running
                                                                                              : State::Waiting;
            at->second = out;
        }
        for (auto& [id, wish] : wishes) {
            const auto at = needs.find(id);
            if (at == needs.end() || at->second.over()) wish = {};
            else fill(at->second, wish, now);
        }
    }

    static Progress progress(Need& need, Reason server, Time now) {
        Progress out;
        out.rate = need.meter.rate(now);
        if (need.pack) out.total = need.pack->bytes();
        out.done = need.done;
        out.reason = need.failed != Reason::None ? need.failed : need.server.reason != Reason::None ? need.server.reason : server;
        out.state = need.failed != Reason::None ? State::Failed
                    : need.over()               ? State::Done
                    : !need.looks.empty() && need.asked.empty() ? State::Checking
                    : out.rate                  ? State::Running
                                                : State::Waiting;
        if (out.state == State::Done) out.reason = Reason::None;
        return out;
    }

    /// Pieces for the direct way, up to what the last call wanted.
    static void fill(Need& need, Wish& wish, Time now) {
        if (now - wish.asked > 1s) wish.count = 0;  // nobody asks any more: the server gets them back
        if (!need.pack) {
            if (wish.count && need.directTextUntil < now) {
                wish.pieces = {descriptionPiece + uint32_t(need.directText.size() / pieceSize)};
                need.directTextUntil = now + directTime;
            }
            return;
        }
        std::erase_if(wish.pieces, [&](uint32_t i) { return i >= need.have.size() || need.have[i] || need.direct[i] < now; });
        auto add = [&](size_t i) {
            wish.pieces.push_back(uint32_t(i));
            need.direct[i] = now + directTime;
        };
        for (size_t i = need.next; i < need.have.size() && wish.pieces.size() < wish.count; ++i)
            if (missingNow(need, i, now)) add(i);
        // The server was asked for the rest. If it brings nothing, the direct way may try too.
        if (now - need.heard < 5s) return;
        for (const auto i : need.asked) {
            if (wish.pieces.size() >= wish.count) break;
            if (!need.have[i] && need.direct[i] < now) add(i);
        }
    }
};

ContentSource::ContentSource(Options options) : impl(std::make_unique<Impl>(std::move(options))) {}
ContentSource::~ContentSource() = default;

void ContentSource::offer(const Pack& pack, const fs::path& folder) {
    if (!pack.pieces() && pack.files().empty()) throw std::invalid_argument("an empty pack");
    {
        std::lock_guard lock(impl->mutex);
        impl->texts[pack.id()] = pack.text();
        impl->seen[pack.id()] = {State::Waiting, Reason::None, 0, pack.bytes(), 0};
    }
    impl->command({Command::Offer, pack.id(), folder, pack, 0, {}});
}

void ContentSource::withdraw(const Hash& id) {
    {
        std::lock_guard lock(impl->mutex);
        impl->texts.erase(id);
        impl->seen.erase(id);
    }
    impl->command({Command::Withdraw, id, {}, {}, 0, {}});
}

void ContentSource::need(const Hash& id, const fs::path& into) {
    if (into.empty()) throw std::invalid_argument("no folder");
    {
        std::lock_guard lock(impl->mutex);
        impl->seen[id] = {State::Waiting, Reason::None, 0, 0, 0};
    }
    impl->command({Command::NeedIt, id, into, {}, 0, {}});
}

void ContentSource::cancel(const Hash& id, bool remove) {
    {
        std::lock_guard lock(impl->mutex);
        impl->seen.erase(id);
        impl->wishes.erase(id);
    }
    impl->command({remove ? Command::Remove : Command::Cancel, id, {}, {}, 0, {}});
}

Progress ContentSource::progress(const Hash& id) const {
    std::lock_guard lock(impl->mutex);
    const auto at = impl->seen.find(id);
    return at == impl->seen.end() ? Progress{} : at->second;
}

void ContentSource::limit(const Limits& limits) {
    std::lock_guard lock(impl->mutex);
    impl->limits = limits;
}

void ContentSource::forgetMine() {
    {
        std::lock_guard lock(impl->mutex);
        for (const auto& [id, text] : impl->texts) impl->seen.erase(id);
        impl->texts.clear();
    }
    impl->command({Command::Forget, {}, {}, {}, 0, {}});
}

std::vector<uint32_t> ContentSource::wanted(const Hash& id, size_t count) {
    std::lock_guard lock(impl->mutex);
    if (!impl->seen.contains(id)) return {};
    auto& wish = impl->wishes[id];
    wish.count = std::min<size_t>(count, 256);
    wish.asked = Clock::now();
    std::vector<uint32_t> out;
    const auto given = wish.pieces.begin() + std::ptrdiff_t(std::min(count, wish.pieces.size()));
    out.assign(wish.pieces.begin(), given);
    wish.pieces.erase(wish.pieces.begin(), given);
    return out;
}

std::optional<std::string> ContentSource::piece(const Hash& id, uint32_t index) {
    {
        std::lock_guard lock(impl->mutex);
        const auto text = impl->texts.find(id);
        if (text == impl->texts.end()) return {};
        if (index >= descriptionPiece) {
            const size_t at = size_t(index - descriptionPiece) * pieceSize;
            if (at > text->second.size()) return {};
            return text->second.substr(at, pieceSize);
        }
        const auto at = impl->loaded.find({id, index});
        if (at != impl->loaded.end()) return at->second;
        if (impl->loading.size() >= maxLoaded || !impl->loading.insert({id, index}).second) return {};
    }
    impl->command({Command::Load, id, {}, {}, index, {}});
    return {};
}

void ContentSource::give(const Hash& id, uint32_t index, std::string bytes) {
    if (bytes.size() > pieceSize) return;
    {
        std::lock_guard lock(impl->mutex);
        if (++impl->giving > 256) return;  // faster than the disk: it is wanted again later
    }
    impl->command({Command::Give, id, {}, {}, index, std::move(bytes)});
}

}  // namespace warriorspy::content
