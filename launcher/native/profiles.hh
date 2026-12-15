#pragma once
#include "json.hpp"
#include <cstdint>
#include <filesystem>
#include <string>
#include <vector>

namespace morfin {
namespace fs = std::filesystem;
using Json = nlohmann::json;
inline constexpr auto title = L"game_scarlett_master.exe";
extern fs::path root, config, logs;
extern Json profile;
extern std::vector<std::string> names;
extern std::string active, status;
extern bool dirty;

std::string utf(const fs::path& path);
fs::path pathOf(const std::string& s);
fs::path gameDir();
fs::path runtime();
Json readJson(fs::path path);
void loadProfiles();
void selectProfile(const std::string& name);
std::string profileForVendor(uint32_t vendor_id);
void duplicateProfile();
void reloadProfile();
void setGameDir(const fs::path& path);
void save();
void applyPicture();
} // namespace morfin
