// SPDX-License-Identifier: MIT
// A player without a game, for the tests:
//   content_tool self FOLDER                                     checks that need no server
//   content_tool offer TICKET FOLDER NAME...   [options]         offers until its input ends
//   content_tool need TICKET ID INTO           [options]         ends when the pack is there
//     --direct FOLDER NAME: a host with this file beside it, reached over a slow connection of the game's own
//   content_tool echo PORT / play HOST PORT SECONDS              a game-like stream (UDP, 60 packets a second)
// options: --greedy  --gentle-after SECONDS (greedy until then)  --down N  --up N  --index FILE  --seconds N
// TICKET is a file: "host port key(hex) ticket(hex) seconds", read anew for each ticket. "-": no server.
#include "../content.h"
#include "../gentle.h"

#include <algorithm>
#include <cstdio>
#include <cstring>
#include <deque>
#include <fstream>
#include <iostream>
#include <map>
#include <stdexcept>
#include <thread>
#ifndef _WIN32
#include <arpa/inet.h>
#include <csignal>
#include <poll.h>
#include <sys/resource.h>
#include <sys/socket.h>
#include <unistd.h>
#endif

using namespace warriorspy::content;
using namespace std::chrono_literals;
namespace fs = std::filesystem;

static int failures = 0;
#define CHECK(what) ((what) ? void() : (++failures, void(std::printf("FAILED line %d: %s\n", __LINE__, #what))))

static std::string unhex(const std::string& text) {
    std::string out;
    for (size_t i = 0; i + 1 < text.size(); i += 2) out += char(std::stoi(text.substr(i, 2), nullptr, 16));
    return out;
}

static std::optional<Ticket> readTicket(const std::string& path) {
    std::ifstream file(path);
    Ticket out;
    std::string key, ticket;
    int port = 0;
    if (!(file >> out.host >> port >> key >> ticket >> out.seconds)) return {};
    out.port = uint16_t(port);
    out.key = hashFromHex(key).value();
    out.ticket = unhex(ticket);
    return out;
}

static void write(const fs::path& path, const std::string& bytes) {
    fs::create_directories(path.parent_path());
    std::ofstream(path, std::ios::binary) << bytes;
}
static std::string read(const fs::path& path) {
    std::ifstream file(path, std::ios::binary);
    return {std::istreambuf_iterator<char>(file), {}};
}
static std::string noise(size_t size, uint32_t seed) {
    std::string out(size, '\0');
    for (auto& c : out) {
        seed = seed * 1664525 + 1013904223;
        c = char(seed >> 24);
    }
    return out;
}

static void names() {
    for (const char* good : {"map.json", "textures/x.png", "a/b/c.d", "Caf\u00e9.png", "a..b", ".hidden", "com10", "console.txt"})
        CHECK(safeName(good));
    for (const char* bad : {"", "/a", "a/", "a//b", "..", "a/../b", "./a", "a/.", "C:a", "a\\b", "a\nb", "con", "CON.txt", "a/Aux.b.c",
                            "nul", "COM1", "lpt9.x", "a.", "a ", "a./b", "a?", "a*", "\xff", "\xc0\xaf", "\xed\xa0\x80", "a|b", "com\u00b9.txt"})
        CHECK(!safeName(bad));
    CHECK(!safeName(std::string(193, 'a')));
    CHECK(!safeName(std::string("a\0b", 3)));
}

static void packs(const fs::path& folder) {
    write(folder / "map.json", "{}");
    write(folder / "empty", "");
    write(folder / "t/big.png", noise(2 * pieceSize + 1, 1));
    const auto pack = Pack::make(folder, {"map.json", "empty", "t/big.png"});
    CHECK(pack.pieces() == 4 && pack.bytes() == 2 * pieceSize + 3 && pack.files()[1].size == 0);
    CHECK(pack.place(0).file == 0 && pack.place(1).file == 2 && pack.place(3).offset == 2 * pieceSize && pack.place(3).size == 1);
    const auto text = pack.text();
    CHECK(Pack::read(text)->id() == pack.id());
    for (size_t size = 0; size < text.size(); ++size) CHECK(!Pack::read(text.substr(0, size)));
    CHECK(!Pack::read(text + "x") && !Pack::read(text + std::string(32, 'x')));
    auto changed = [&](const std::string& from, const std::string& to) {
        auto out = text;
        return out.replace(out.find(from), from.size(), to);
    };
    CHECK(Pack::read(changed("map.json", "mop.json")));
    CHECK(!Pack::read(changed("map.json", "../.json")));
    CHECK(!Pack::read(changed("t/big.png", "T/big.pn/")));
    auto twice = text;
    twice.replace(twice.find("empty"), 5, "T/BIG");  // not the same file
    CHECK(Pack::read(twice));
    // Names that are one file on some systems, or that a file has while it comes in.
    using Names = std::vector<std::string>;
    auto together = [](const Names& names) {
        std::string out = "WSP1";
        out += char(names.size() >> 8);
        out += char(names.size());
        for (const auto& name : names) out += std::string(40, '\0') + char(name.size()) + name;
        return Pack::read(out).has_value();
    };
    CHECK(together({"a", "b.part", "\u00c1.png", "\u00ed.png", "\u0416", "\u0436\u0436", "a.copy.b"}));
    for (const auto& bad : {Names{"a", "A"}, {"a", "a.part"}, {"x/a.Copy", "x/A"}, {"a", "a.part/b"}, {"\u00c1.png", "\u00e1.png"},
                            {"\u0160", "\u0161"}, {"\u0179", "\u017a"}, {"\u03a3", "\u03c2"}, {"\u0416", "\u0436"}, {"\u0401", "\u0451"}})
        CHECK(!together(bad));
    // Thousands of folders for each file.
    Names deep;
    for (int i = 0; i < 100; ++i) {
        deep.push_back(std::to_string(1000 + i));
        while (deep.back().size() < 180) deep.back() += "/a";
    }
    CHECK(!together(deep));
    for (const auto& bad : {std::vector<std::string>{}, {"nothing"}, {"map.json", "map.json"}, {"../x"}}) {
        bool threw = false;
        try {
            Pack::make(folder, bad);
        } catch (const std::runtime_error&) {
            threw = true;
        }
        CHECK(threw);
    }
}

static bool until(const std::function<bool()>& what, double most = 20) {
    const auto start = Clock::now();
    while (!what()) {
        if (seconds(Clock::now() - start) > most) return false;
        std::this_thread::sleep_for(2ms);
    }
    return true;
}

/// Moves pieces by hand, as a game does over its own connection.
static bool pass(ContentSource& host, ContentSource& guest, const Hash& id, double most = 20, bool spoil = false) {
    std::map<uint32_t, bool> open;
    return until([&] {
        for (const auto index : guest.wanted(id, 8)) open[index] = true;
        for (auto at = open.begin(); at != open.end();) {
            auto bytes = host.piece(id, at->first);
            if (!bytes) {
                ++at;
                continue;
            }
            if (spoil && !bytes->empty() && at->first < descriptionPiece) (*bytes)[0] ^= 1;
            guest.give(id, at->first, std::move(*bytes));
            at = open.erase(at);
        }
        const auto state = guest.progress(id).state;
        return state == State::Done || state == State::Failed;
    }, most);
}

static void direct(const fs::path& folder) {
    const auto from = folder / "from", to = folder / "to";
    const std::vector<std::string> list{"map.json", "a/one.mesh", "a/two.mesh", "empty.json", "twin.mesh"};
    write(from / list[0], "{\"name\":\"x\"}");
    write(from / list[1], noise(5 * pieceSize + 77, 2));
    write(from / list[2], noise(pieceSize, 3));
    write(from / list[3], "");
    write(from / list[4], noise(5 * pieceSize + 77, 2));
    const auto pack = Pack::make(from, list);
    const auto id = pack.id();
    auto same = [&](const fs::path& other) {
        return std::all_of(list.begin(), list.end(), [&](const auto& name) { return read(from / name) == read(other / name); });
    };
    ContentSource host({});
    CHECK(host.progress(id).state == State::Unknown);
    CHECK(!host.piece(id, 0));
    host.offer(pack, from);
    {
        ContentSource guest({});
        CHECK(guest.wanted(id, 8).empty());
        guest.need(id, to);
        CHECK(!pass(host, guest, id, 1, true));  // false bytes never get anywhere
        CHECK(guest.progress(id).state != State::Done && !fs::exists(to / list[1]));
    }
    {
        // What was there before is found again; a file with other bytes is replaced.
        fs::remove_all(to);
        write(to / "a/one.mesh.part", read(from / list[1]).substr(0, 3 * pieceSize) + "rubbish");
        write(to / "map.json", "{\"name\":\"y\"}");
        write(to / "twin.mesh.part", read(from / list[4]) + "of another one that was longer");
        write(to / "empty.json.part", "so was this");
        write(to / "a/two.mesh", read(from / list[2]));
        ContentSource guest({{}, {}, {}, folder / "index"});
        guest.need(id, to);
        CHECK(until([&] { return guest.progress(id).total == 0; }));
        CHECK(pass(host, guest, id));
        const auto end = guest.progress(id);
        CHECK(end.state == State::Done && end.done == pack.bytes() && end.total == pack.bytes());
        CHECK(same(to));
        CHECK(!fs::exists(to / "a/one.mesh.part"));
    }
    {
        // Another evening, another folder: the index knows where the files are. Only the description is fetched.
        ContentSource guest({{}, {}, {}, folder / "index"});
        guest.need(id, folder / "again");
        size_t pieces = 0;
        CHECK(until([&] {
            for (const auto index : guest.wanted(id, 8)) {
                pieces += index < descriptionPiece;
                if (auto bytes = host.piece(id, index)) guest.give(id, index, std::move(*bytes));
            }
            return guest.progress(id).state == State::Done;
        }));
        CHECK(pieces == 0 && same(folder / "again"));
        guest.cancel(id, true);
        CHECK(guest.progress(id).state == State::Unknown);
        CHECK(until([&] { return !fs::exists(folder / "again/map.json"); }));
    }
    {
        // The game says no, before a piece was fetched.
        ContentSource guest({{}, {}, [](const Hash&, const std::vector<File>& files) { return files.size() < 3; }, {}});
        guest.need(id, folder / "refused");
        CHECK(pass(host, guest, id));
        CHECK(guest.progress(id).state == State::Failed && guest.progress(id).reason == Reason::Refused);
        CHECK(!fs::exists(folder / "refused"));
    }
    {
        // Nor does more come than the game expects of any pack.
        Options options;
        options.bytes = pack.bytes() - 1;
        ContentSource guest(options);
        guest.need(id, folder / "refused");
        CHECK(pass(host, guest, id));
        CHECK(guest.progress(id).reason == Reason::TooLarge && !fs::exists(folder / "refused"));
    }
    {
        // A file that changed after it was offered is not given away: nobody was told of what is in it now.
        write(folder / "own/notes.txt", "a map");
        const auto own = Pack::make(folder / "own", {"notes.txt"});
        ContentSource other({});
        other.offer(own, folder / "own");
        write(folder / "own/notes.txt", "mine!");
        CHECK(!until([&] { return other.piece(own.id(), 0).has_value(); }, 0.5));
    }
#ifndef _WIN32
    {
        // A link in the way must not lead out of the folder.
        fs::create_directories(folder / "trap");
        fs::create_directories(folder / "outside");
        fs::create_directory_symlink(folder / "outside", folder / "trap/a");
        ContentSource guest({});
        guest.need(id, folder / "trap");
        CHECK(pass(host, guest, id));
        CHECK(guest.progress(id).reason == Reason::Disk && fs::is_empty(folder / "outside"));
    }
#endif
}

/// What a line in Europe did by itself, without any load: ms above its least time, every 0.23 s.
static const int uneven[] = {
    56, 6, 21, 7, 44, 62, 17, 37, 9, 6, 34, 29, 37, 49, 10, 37, 0, 34, 24, 25, 2, 10, 17, 7, 4, 32, 24, 27, 27, 27,
    1, 24, 16, 4, 10, 49, 5, 3, 23, 30, 6, 11, 28, 31, 10, 19, 12, 14, 4, 11, 22, 18, 29, 72, 15, 34, 9, 15, 11, 22,
    16, 1, 30, 37, 22, 4, 22, 37, 37, 37, 37, 37, 37, 37, 42, 31, 38, 42, 32, 30, 44, 37, 42, 33, 29, 44, 37, 38,
    34, 33, 49, 37, 37, 32, 42, 33, 26, 14, 23, 7, 12, 26, 59, 2, 82, 24, 50, 19, 55};

/// A line in numbers only, for a minute: `capacity` bytes a second, a queue of 0.2 s and a way of 30 ms, or the uneven one.
static void gentle() {
    for (const bool real : {false, true}) {
        for (const double capacity : {150e3, 1.5e6, 12e6}) {
            double used = 0, most = 0, late = 0;
            const int runs = 6;
            for (int run = 0; run < runs; ++run) {
                Gentle speed;
                Delay delay;
                struct Later {
                    double at, value;
                };
                std::deque<Later> pings, told;  // when they are back, when they are heard
                std::vector<double> queues;
                double rate = speed.rate(), queue = 0, back = 0, came = 0;
                for (int i = 0; i < 6000; ++i) {
                    const double now = i * 0.01;
                    const double way = real ? 0.103 + uneven[(size_t(now / 0.23) + size_t(run) * 17) % std::size(uneven)] / 1e3 : 0.03;
                    for (; !told.empty() && told.front().at <= now; told.pop_front()) rate = told.front().value;
                    const double went = std::min(queue + rate * 0.01, capacity * 0.01);
                    queue = std::min(queue + rate * 0.01 - went, capacity * 0.2);
                    came += went;
                    used += went;
                    if (now > 3) queues.push_back(queue / capacity);
                    if (i % 3 == 0) pings.push_back({back = std::max(back, now + way + queue / capacity), now});
                    for (; !pings.empty() && pings.front().at <= now; pings.pop_front()) delay.sample(now - pings.front().value);
                    if (i % 10 != 9) continue;
                    if (const auto one = delay.take(0)) speed.update(*one, came * 10);
                    came = 0;
                    told.push_back({now + 0.02 + way / 2, speed.rate()});
                }
                std::sort(queues.begin(), queues.end());
                late += queues[queues.size() * 95 / 100] / runs;
                most = std::max(most, queues[queues.size() / 2]);
            }
            const double share = used / (capacity * 60 * runs);
            std::printf("gentle at %.0f kB/s%s: %.0f %% used, a packet waits %.0f ms, 95 %% less than %.0f ms\n", capacity / 1000,
                        real ? ", uneven" : "", share * 100, most * 1000, late * 1000);
            CHECK(share > (real ? 0.8 : 0.9) && most < 0.02 && late < 0.08);
        }
    }
}

#ifndef _WIN32
static int udp(const char* host, int port, bool listen) {
    const int fd = socket(AF_INET, SOCK_DGRAM, 0);
    sockaddr_in to{};
    to.sin_family = AF_INET;
    to.sin_port = htons(uint16_t(port));
    inet_pton(AF_INET, host, &to.sin_addr);
    const auto* address = reinterpret_cast<const sockaddr*>(&to);
    if ((listen ? bind(fd, address, sizeof to) : connect(fd, address, sizeof to)) != 0) throw std::runtime_error("udp");
    return fd;
}

static int echo(int port) {
    const int fd = udp("0.0.0.0", port, true);
    for (;;) {
        char bytes[1500];
        sockaddr_in from{};
        socklen_t size = sizeof from;
        const auto count = recvfrom(fd, bytes, sizeof bytes, 0, reinterpret_cast<sockaddr*>(&from), &size);
        if (count > 0) sendto(fd, bytes, size_t(count), 0, reinterpret_cast<sockaddr*>(&from), size);
    }
}

static int play(const char* host, int port, double time) {
    const int fd = udp(host, port, false);
    std::vector<double> waits;
    const auto start = Clock::now();
    auto next = start;
    uint32_t sent = 0;
    static std::atomic<bool> over = false;  // SIGTERM: says what it has seen until now
    std::signal(SIGTERM, [](int) { over = true; });
    while (seconds(Clock::now() - start) < time + 1 && !over) {
        const auto now = Clock::now();
        if (now >= next && seconds(now - start) < time) {
            char bytes[200]{};
            const double at = seconds(now - start);
            std::memcpy(bytes, &at, sizeof at);
            sent += ::send(fd, bytes, sizeof bytes, 0) > 0;
            next += 16667us;
        }
        pollfd one{fd, POLLIN, 0};
        if (::poll(&one, 1, 1) <= 0) continue;
        char bytes[1500];
        double at = 0;
        if (recv(fd, bytes, sizeof bytes, 0) < 200) continue;
        std::memcpy(&at, bytes, sizeof at);
        waits.push_back((seconds(Clock::now() - start) - at) * 1000);
    }
    std::sort(waits.begin(), waits.end());
    auto part = [&](double share) { return waits.empty() ? -1 : waits[size_t(double(waits.size() - 1) * share)]; };
    std::printf("game: %u sent, %.2f %% lost, there and back ms: half %.1f, 95 %% %.1f, 99 %% %.1f, most %.1f\n", sent,
                100.0 - 100.0 * double(waits.size()) / std::max(1u, sent), part(0.5), part(0.95), part(0.99), part(1));
    return 0;
}
#endif

int main(int argc, char** argv) try {
    std::setvbuf(stdout, nullptr, _IOLBF, 0);
    std::vector<std::string> arguments;
    Limits limits;
    Options options;
    double most = 600, after = 0;
    std::string directFolder, directName;
    for (int i = 1; i < argc; ++i) {
        const std::string one = argv[i];
        auto value = [&] { return i + 1 < argc ? argv[++i] : throw std::invalid_argument(one); };
        if (one == "--greedy") limits.gentle = false;
        else if (one == "--gentle-after") {
            limits.gentle = false;
            after = std::stod(value());
        } else if (one == "--down") limits.down = std::stoull(value());
        else if (one == "--up") limits.up = std::stoull(value());
        else if (one == "--index") options.index = value();
        else if (one == "--direct") {
            directFolder = value();
            directName = value();
        } else if (one == "--seconds") most = std::stod(value());
        else arguments.push_back(one);
    }
    const std::string what = arguments.empty() ? "" : arguments[0];
    if (what == "self" && arguments.size() == 2) {
        names();
        packs(fs::path(arguments[1]) / "packs");
        direct(fs::path(arguments[1]) / "direct");
        gentle();
        std::printf("%s\n", failures ? "FAILED" : "all right");
        return failures != 0;
    }
#ifndef _WIN32
    if (what == "echo") return echo(std::stoi(arguments.at(1)));
    if (what == "play") return play(arguments.at(1).c_str(), std::stoi(arguments.at(2)), std::stod(arguments.at(3)));
#endif
    if (arguments.size() < 4) throw std::invalid_argument("arguments");
    if (arguments[1] != "-") options.tickets = [path = arguments[1]] { return readTicket(path); };
    ContentSource source(options);
    source.limit(limits);
    const char* states[] = {"unknown", "checking", "waiting", "running", "done", "failed"};
    auto say = [&](const Hash& id) {
        const auto now = source.progress(id);
        std::printf("%s %llu/%llu %llu B/s %s\n", states[int(now.state)], (unsigned long long)now.done,
                    (unsigned long long)now.total, (unsigned long long)now.rate, text(now.reason));
        return now.state;
    };
    const auto start = Clock::now();
    if (what == "offer") {
        const auto pack = Pack::make(arguments[2], {arguments.begin() + 3, arguments.end()});
        std::printf("id %s\n", hex(pack.id()).c_str());
        source.offer(pack, arguments[2]);
        std::atomic<bool> over = false;
        bool done = false;
        std::thread input([&] {
            std::string line;
            while (std::getline(std::cin, line)) {
                if (line == "withdraw") source.withdraw(pack.id());
                if (line == "forget") source.forgetMine();
            }
            over = true;
        });
        for (int i = 0; !over; ++i) {
            std::this_thread::sleep_for(50ms);
            const bool now = source.progress(pack.id()).state == State::Done;
            if (i % 20 == 0 || (now && !done)) say(pack.id());
            done = now;
        }
        input.join();
        return 0;
    }
    const auto id = hashFromHex(arguments[2]).value();
    source.need(id, arguments[3]);
    ContentSource beside({});
    if (!directFolder.empty()) beside.offer(Pack::make(directFolder, {directName}), directFolder);
    std::vector<uint32_t> open;
    size_t direct = 0;
    for (int i = 1;; ++i) {
        std::this_thread::sleep_for(20ms);
        if (!directFolder.empty()) {
            if (open.empty()) open = source.wanted(id, 1);
            if (!open.empty())
                if (auto bytes = beside.piece(id, open[0])) {
                    source.give(id, open[0], std::move(*bytes));
                    ++direct;
                    open.clear();
                }
        }
        const auto state = source.progress(id).state;
        const double time = seconds(Clock::now() - start);
        const bool over = state == State::Done || state == State::Failed || time > most;
        if (after > 0 && time > after) {
            after = 0;
            limits.gentle = true;
            source.limit(limits);
        }
        if (i % 50 == 0 || over) say(id);
        if (!over) continue;
        double cpu = 0;
#ifndef _WIN32
        rusage use{};
        getrusage(RUSAGE_SELF, &use);
        cpu = double(use.ru_utime.tv_sec + use.ru_stime.tv_sec) + double(use.ru_utime.tv_usec + use.ru_stime.tv_usec) / 1e6;
#endif
        std::printf("took %.2f s, cpu %.2f s\n", time, cpu);
        if (direct) std::printf("direct %zu\n", direct);
        return state == State::Done ? 0 : 1;
    }
} catch (const std::exception& error) {
    std::fprintf(stderr, "%s\n", error.what());
    return 2;
}
