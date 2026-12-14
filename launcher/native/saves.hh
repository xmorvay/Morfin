#pragma once
#include "profiles.hh"
#include <fstream>
#include <format>
#include <set>
#include <windows.h>

namespace morfin::saves {
inline const fs::path account = "0009000000000001/00000000-0000-0000-0000-00007952987a";
inline const fs::path folder = "data/7952987A/saves";

inline void checkPath(const fs::path& path) {
    auto attrs = GetFileAttributesW(path.c_str());
    if (attrs == INVALID_FILE_ATTRIBUTES || (attrs & FILE_ATTRIBUTE_REPARSE_POINT))
        throw std::runtime_error("Save folder contains a link or an inaccessible file.");
}

inline void validate(const fs::path& slot) {
    auto id = slot.filename().string().substr(0, 8);
    uint64_t hash = 0xcbf29ce484222325ULL;
    for (unsigned char ch : id)
        hash = (hash ^ ch) * 0x100000001b3ULL;
    if (id.size() != 8 || id.substr(0, 4) != "SARC" ||
        id.find_first_not_of("0123456789", 4) != std::string::npos ||
        slot.filename() != std::format("{}~{:016x}", id, hash))
        throw std::runtime_error("Invalid save slot name.");
    checkPath(slot);
    bool found = false;
    for (const auto& version : fs::directory_iterator(slot)) {
        checkPath(version.path());
        auto name = version.path().filename().string();
        if (!version.is_directory() || name.size() < 2 || name[0] != 'v' ||
            name.find_first_not_of("0123456789", 1) != std::string::npos)
            throw std::runtime_error("Unexpected save version.");
        for (const auto& file : fs::directory_iterator(version)) {
            checkPath(file.path());
            auto n = file.path().filename();
            if (!file.is_regular_file() || (n != "0" && n != "1" && n != "manifest" && n != "blobs"))
                throw std::runtime_error("Unexpected file in save slot.");
        }
        auto path = version.path();
        std::ifstream in(path / "manifest", std::ios::binary);
        auto field = [&]() {
            uint32_t size{};
            if (!in.read(reinterpret_cast<char*>(&size), 4) || size > 1024)
                throw std::runtime_error("Invalid save manifest.");
            std::string value(size, '\0');
            if (!in.read(value.data(), size))
                throw std::runtime_error("Incomplete save manifest.");
            return value;
        };
        if (field() != id)
            throw std::runtime_error("Save slot does not match its manifest.");
        field(); // Display name
        auto first = field();
        auto second = field();
        if (std::set{first, second} != std::set<std::string>{"Save Game Data", "Save Game Header"} ||
            in.peek() != EOF || !fs::file_size(path / "0") || !fs::file_size(path / "1"))
            throw std::runtime_error("Incomplete save slot.");
        if (fs::exists(path / "blobs")) {
            std::ifstream count(path / "blobs", std::ios::binary);
            uint32_t n{};
            if (!count.read(reinterpret_cast<char*>(&n), 4) || n != 2 || count.peek() != EOF)
                throw std::runtime_error("Invalid save file count.");
        }
        found = true;
    }
    if (!found)
        throw std::runtime_error("Empty save slot.");
}

inline std::set<fs::path> discover(fs::path source) {
    if (fs::is_directory(source / folder))
        source /= folder;
    auto dir = source / account;
    if (!fs::is_directory(dir))
        throw std::runtime_error("Choose a Morfin installation or its saves folder.");
    auto active = root / folder / account;
    if (fs::exists(active) && fs::equivalent(dir, active))
        throw std::runtime_error("Choose a different installation.");
    std::set<fs::path> slots;
    for (const auto& item : fs::directory_iterator(dir)) {
        if (item.path().filename().wstring().starts_with(L"SARC")) {
            validate(item.path());
            slots.insert(item.path());
        }
    }
    if (slots.empty())
        throw std::runtime_error("No saved games found.");
    return slots;
}

inline void importSlots(const std::set<fs::path>& slots) {
    if (slots.empty())
        return;
    auto active = root / folder;
    auto backup = root / "save-backups" / std::format("import-{}", fs::file_time_type::clock::now().time_since_epoch().count());
    auto stage = backup / "staging";
    fs::create_directories(active.parent_path());
    if (!fs::create_directories(backup))
        throw std::runtime_error("Could not reserve a save backup.");
    bool existing = fs::exists(active);
    if (existing) {
        checkPath(active);
        for (const auto& item : fs::recursive_directory_iterator(active))
            checkPath(item.path());
        fs::copy(active, stage, fs::copy_options::recursive);
    }
    fs::create_directories(stage / account);
    for (const auto& slot : slots) {
        validate(slot);
        auto dest = stage / account / slot.filename();
        if (fs::exists(dest)) {
            fs::create_directories(backup / "replaced");
            fs::rename(dest, backup / "replaced" / slot.filename());
        }
        fs::copy(slot, dest, fs::copy_options::recursive);
        validate(dest);
    }
    if (existing)
        fs::rename(active, backup / "saves");
    try {
        fs::rename(stage, active);
    } catch (...) {
        if (existing)
            fs::rename(backup / "saves", active);
        throw;
    }
}
} // namespace morfin::saves
