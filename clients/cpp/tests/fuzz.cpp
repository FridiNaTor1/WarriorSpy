// SPDX-License-Identifier: MIT
// What comes from other players, for clang's fuzzer:
//   clang++ -std=c++20 -g -O1 -fsanitize=fuzzer,address,undefined tests/fuzz.cpp content.cpp pack.cpp channel.cpp -lcrypto
// A description that was read must be safe to use: no name leaves the folder, no piece lies outside of its file.
#include "../content.h"

#include <cstdlib>
#include <set>

using namespace warriorspy::content;

static void require(bool ok) {
    if (!ok) std::abort();
}

extern "C" int LLVMFuzzerTestOneInput(const uint8_t* data, size_t size) {
    const std::string text(reinterpret_cast<const char*>(data), size);
    if (safeName(text)) {
        const auto path = std::filesystem::path(std::u8string(text.begin(), text.end()));
        require(path.is_relative() && path.lexically_normal() == path && path.has_filename() && size <= 192);
        for (const auto& part : path) require(part != ".." && part != ".");
    }
    const auto pack = Pack::read(text);
    if (!pack) return 0;
    require(pack->text() == text && !pack->files().empty());
    std::set<std::string> names;
    for (const auto& file : pack->files()) require(safeName(file.name) && names.insert(file.name).second);
    uint64_t bytes = 0;
    for (size_t at = 0; at < pack->pieces(); ++at) {
        const auto [file, offset, length] = pack->place(at);
        require(file < pack->files().size() && length >= 1 && length <= pieceSize);
        require(offset % pieceSize == 0 && offset + length <= pack->files()[file].size);
        require(at >= pack->firstPiece(file) && at < pack->firstPiece(file + 1));
        bytes += length;
    }
    require(bytes == pack->bytes() && pack->firstPiece(pack->files().size()) == pack->pieces());
    return 0;
}
