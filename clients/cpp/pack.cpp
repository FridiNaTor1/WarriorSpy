// SPDX-License-Identifier: MIT
// A pack's description. Its form is the server's: crates/proto/src/content.rs.
#include "content.h"

#include <algorithm>
#include <cstring>
#include <fstream>
#include <set>
#include <stdexcept>
#include "channel.h"

namespace warriorspy::content {
namespace {
constexpr size_t maxFiles = 4096, maxText = size_t(4) << 20;

std::filesystem::path local(std::string_view name) {
    return std::filesystem::path(std::u8string(reinterpret_cast<const char8_t*>(name.data()), name.size()));
}
void number(std::string& out, uint64_t value, int size) {
    while (size-- > 0) out += char(value >> (8 * size));
}
char lower(char c) { return c >= 'A' && c <= 'Z' ? char(c - 'A' + 'a') : c; }
std::string_view view(const Hash& hash) { return {reinterpret_cast<const char*>(hash.data()), hash.size()}; }

bool utf8(std::string_view s) {
    for (size_t i = 0; i < s.size();) {
        const auto c = uint8_t(s[i++]);
        const int more = c < 0x80 ? 0 : c >= 0xc2 && c < 0xe0 ? 1 : (c & 0xf0) == 0xe0 ? 2 : c >= 0xf0 && c < 0xf5 ? 3 : -1;
        if (more < 0 || s.size() - i < size_t(more)) return false;
        for (int n = 0; n < more; ++n) {
            const auto next = uint8_t(s[i++]);
            if ((next & 0xc0) != 0x80) return false;
            if (n == 0 && ((c == 0xe0 && next < 0xa0) || (c == 0xed && next >= 0xa0) || (c == 0xf0 && next < 0x90) ||
                           (c == 0xf4 && next >= 0x90)))
                return false;
        }
    }
    return true;
}
/// The name as systems see it that do not tell capitals from small letters: Latin, Greek and Cyrillic ones. `s` is UTF-8.
std::string plain(std::string_view s) {
    std::string out;
    for (size_t i = 0; i < s.size(); ++i) {
        const auto first = uint8_t(s[i]);
        if (first < 0xc3 || first > 0xd4 || i + 1 == s.size()) {
            out += lower(s[i]);
            continue;
        }
        uint32_t c = uint32_t(first & 31) << 6 | (uint8_t(s[++i]) & 63);
        auto in = [&](uint32_t from, uint32_t to) { return c >= from && c <= to; };
        if ((in(0xc0, 0xde) && c != 0xd7) || in(0x391, 0x3ab) || in(0x410, 0x42f)) c += 32;
        else if (c == 0x178) c = 0xff;
        else if (in(0x139, 0x148) || in(0x179, 0x17e) || in(0x4c1, 0x4ce)) c += c & 1;
        else if ((in(0x100, 0x177) && !in(0x130, 0x131) && c != 0x138) || in(0x460, 0x481) || in(0x48a, 0x4bf) || in(0x4d0, 0x52f)) c |= 1;
        else if (c == 0x386) c = 0x3ac;
        else if (in(0x388, 0x38a)) c += 37;
        else if (c == 0x38c) c = 0x3cc;
        else if (in(0x38e, 0x38f)) c += 63;
        else if (c == 0x3c2) c = 0x3c3;
        else if (in(0x400, 0x40f)) c += 80;
        out += char(0xc0 | c >> 6);
        out += char(0x80 | (c & 63));
    }
    return out;
}
}  // namespace

std::string hex(const Hash& hash) {
    std::string out;
    for (const auto byte : hash) {
        out += "0123456789abcdef"[byte >> 4];
        out += "0123456789abcdef"[byte & 15];
    }
    return out;
}

std::optional<Hash> hashFromHex(std::string_view text) {
    Hash out{};
    if (text.size() != out.size() * 2) return {};
    for (size_t i = 0; i < text.size(); ++i) {
        const char c = lower(text[i]);
        const int digit = c >= '0' && c <= '9' ? c - '0' : c >= 'a' && c <= 'f' ? c - 'a' + 10 : -1;
        if (digit < 0) return {};
        out[i / 2] = uint8_t(out[i / 2] << 4 | digit);
    }
    return out;
}

bool safeName(std::string_view name) {
    if (name.empty() || name.size() > 192 || !utf8(name)) return false;
    for (const char c : name)
        if (uint8_t(c) < 32 || c == 127 || std::strchr("\\:<>\"|?*", c)) return false;
    for (size_t at = 0; at <= name.size();) {
        const size_t end = std::min(name.find('/', at), name.size());
        const auto part = name.substr(at, end - at);
        if (part.empty() || part.back() == '.' || part.back() == ' ' || part.front() == ' ') return false;
        // Windows opens a device under these names, whatever comes after a dot.
        std::string stem;
        for (const char c : part.substr(0, part.find('.'))) stem += lower(c);
        while (!stem.empty() && stem.back() == ' ') stem.pop_back();
        if (stem == "con" || stem == "prn" || stem == "aux" || stem == "nul" || stem == "conin$" || stem == "conout$") return false;
        if (stem.size() >= 4 && (stem.starts_with("com") || stem.starts_with("lpt")) &&
            ((stem.size() == 4 && stem[3] >= '0' && stem[3] <= '9') || stem.substr(3) == "\u00b9" ||
             stem.substr(3) == "\u00b2" || stem.substr(3) == "\u00b3"))
            return false;
        at = end + 1;
    }
    return true;
}

Pack Pack::make(const std::filesystem::path& folder, const std::vector<std::string>& names, const std::atomic<bool>* stop) {
    if (names.empty() || names.size() > maxFiles) throw std::runtime_error("a pack has 1 to 4096 files");
    std::string pieces, buffer(pieceSize, '\0');
    Pack pack;
    pack.text_ = "WSP1";
    number(pack.text_, names.size(), 2);
    for (const auto& name : names) {
        if (!safeName(name)) throw std::runtime_error("not a name for every system: " + name);
        std::ifstream file(folder / local(name), std::ios::binary);
        if (!file) throw std::runtime_error("cannot read " + name);
        Sha256 whole;
        uint64_t size = 0;
        while (file) {
            if (stop && *stop) throw std::runtime_error("stopped");
            file.read(buffer.data(), std::streamsize(buffer.size()));
            const std::string_view got(buffer.data(), size_t(file.gcount()));
            if (got.empty()) break;
            whole.add(got);
            pieces += view(Sha256::of(got));
            size += got.size();
        }
        if (file.bad()) throw std::runtime_error("cannot read " + name);
        number(pack.text_, size, 8);
        pack.text_ += view(whole.finish());
        number(pack.text_, name.size(), 1);
        pack.text_ += name;
    }
    pack.text_ += pieces;
    if (!pack.parse()) throw std::runtime_error("two files with names that are too much alike, or too much of something");
    return pack;
}

std::optional<Pack> Pack::read(std::string text) {
    Pack pack;
    pack.text_ = std::move(text);
    if (!pack.parse()) return {};
    return pack;
}

bool Pack::parse() {
    std::string_view rest = text_;
    auto take = [&](size_t count) {
        const auto out = rest.substr(0, count);
        rest.remove_prefix(out.size());
        return out;
    };
    auto value = [&](size_t count) {
        uint64_t out = 0;
        for (const char c : take(count)) out = out << 8 | uint8_t(c);
        return out;
    };
    auto hash = [&] {
        Hash out{};
        const auto from = take(32);
        std::copy(from.begin(), from.end(), out.begin());
        return out;
    };
    if (text_.size() > maxText || take(4) != "WSP1") return false;
    const auto count = value(2);
    if (count < 1 || count > maxFiles) return false;
    std::set<std::string> names, folders;
    size_t pieceCount = 0;
    for (uint64_t i = 0; i < count; ++i) {
        if (rest.size() < 41) return false;
        File file;
        file.size = value(8);
        file.hash = hash();
        const auto length = size_t(value(1));
        if (rest.size() < length) return false;
        file.name = take(length);
        if (!safeName(file.name)) return false;
        // "A" and "a" are one file on some systems, and a file cannot be a folder too.
        const auto name = plain(file.name);
        for (size_t at = name.find('/'); at != std::string::npos; at = name.find('/', at + 1)) folders.insert(name.substr(0, at));
        if (!names.insert(name).second || folders.size() > maxFiles) return false;
        if (file.size > uint64_t(maxText) / 32 * pieceSize) return false;
        first_.push_back(pieceCount);
        pieceCount += size_t((file.size + pieceSize - 1) / pieceSize);
        bytes_ += file.size;
        files_.push_back(std::move(file));
    }
    first_.push_back(pieceCount);
    // Nor may it have the name that another one has while it comes in.
    auto taken = [&](const std::string& name) { return names.contains(name) || folders.contains(name); };
    if (std::any_of(names.begin(), names.end(), [&](const auto& name) {
            return folders.contains(name) || taken(name + ".part") || taken(name + ".copy");
        }))
        return false;
    if (rest.size() != pieceCount * 32) return false;
    pieces_.reserve(pieceCount);
    while (!rest.empty()) pieces_.push_back(hash());
    id_ = Sha256::of(text_);
    return true;
}

Pack::Place Pack::place(size_t index) const {
    if (index >= pieces_.size()) throw std::invalid_argument("no such piece");
    const auto file = size_t(std::upper_bound(first_.begin(), first_.end(), index) - first_.begin()) - 1;
    const uint64_t offset = uint64_t(index - first_[file]) * pieceSize;
    return {file, offset, size_t(std::min<uint64_t>(files_[file].size - offset, pieceSize))};
}

const char* text(Reason reason) {
    switch (reason) {
        case Reason::None: return "";
        case Reason::BadRequest: return "the server did not understand";
        case Reason::Ticket: return "no ticket for the content server";
        case Reason::NotAllowed: return "not allowed to offer files here";
        case Reason::TooLarge: return "too large";
        case Reason::Full: return "the content server is full";
        case Reason::Limited: return "the allowance for today is used up";
        case Reason::Blocked: return "blocked by an administrator";
        case Reason::Gone: return "the host took it back";
        case Reason::Damaged: return "the files are not what they should be";
        case Reason::NoServer: return "no connection to the content server";
        case Reason::Refused: return "not accepted";
        case Reason::Disk: return "a file could not be read or written";
    }
    return "";
}

}  // namespace warriorspy::content
