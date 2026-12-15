#include "profiles.hh"
#include "runtime.hh"
#include <windows.h>
#include <algorithm>
#include <fstream>
#include <map>
using namespace std;

namespace morfin {
fs::path root, config, logs;
static Json systemConfig;
Json profile;
vector<string> names;
string active, status;
bool dirty;

void setGameDir(const fs::path& path) {
    systemConfig["paths"]["gameDir"] = utf(path);
    dirty = true;
    status = "Game folder selected";
}

string utf(const fs::path& p) {
    auto u = p.u8string();
    return {u.begin(), u.end()};
}

fs::path pathOf(const string& s) {
    return fs::u8path(s);
}

fs::path gameDir() {
    return pathOf(systemConfig.at("paths").value("gameDir", ""));
}

fs::path runtime() {
    return root / "bin/morfin.exe";
}

static fs::path settings() {
    return root / "data/7952987A/settings.ini";
}

static fs::path fileFor(const string& name) {
    if (name.empty() ||
        name.find_first_not_of(
            "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789 _-") != string::npos)
        throw runtime_error("Invalid profile name");
    return config / "profiles" / (name + ".json");
}

Json readJson(fs::path path) {
    ifstream in(path, ios::binary);
    if (!in)
        throw runtime_error("Missing " + utf(path.filename()));
    return Json::parse(in);
}

static void writeFileSafe(fs::path path, const string& bytes) {
    auto tmp = path;
    tmp += L".new";
    ofstream out(tmp, ios::binary | ios::trunc);
    out << bytes;
    out.close();
    // A scanner can briefly hold the destination open after a read. Retry
    // only sharing/access denials so the synced replacement still lands.
    bool moved = false;
    for (int attempt = 0; out; ++attempt) {
        if (MoveFileExW(tmp.c_str(), path.c_str(),
                        MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH)) {
            moved = true;
            break;
        }
        DWORD error = GetLastError();
        if (attempt >= 20 ||
            (error != ERROR_SHARING_VIOLATION && error != ERROR_ACCESS_DENIED))
            break;
        Sleep(25);
    }
    if (!moved)
        throw runtime_error("Could not save " + utf(path.filename()));
}

void save() {
    writeFileSafe(fileFor(active), profile.dump(2) + "\n");
    systemConfig["profile"] = active;
    writeFileSafe(config / "launcher-config.json", systemConfig.dump(2) + "\n");
    dirty = false;
    status = "Profile saved";
}

string profileForVendor(uint32_t vendor_id) {
    return vendor_id == 0x1002 ? "Flu" : "Morvay";
}

static string autoProfile() {
    const auto wanted = profileForVendor(gpuInfo().vendor_id);
    if (find(names.begin(), names.end(), wanted) != names.end())
        return wanted;
    if (find(names.begin(), names.end(), "Morvay") != names.end())
        return "Morvay";
    return names.empty() ? "Morvay" : names.front();
}

void selectProfile(const string& name) {
    auto p = readJson(fileFor(name));
    for (auto key : {"console", "resolution", "upscaler", "upscaler_mode", "frame_rate",
                     "frame_generation", "display_mode"})
        if (!p.at(key).is_string())
            throw runtime_error("Incomplete profile");
    if (p["console"] != "series-s" && p["console"] != "series-x")
        throw runtime_error("Invalid console");
    if (p.contains("ui_sound") && !p["ui_sound"].is_number_integer())
        p.erase("ui_sound");
    if (!p.contains("ui_sound_enabled"))
        p["ui_sound_enabled"] = p.value("ui_sound", 1) != 0;
    if (p.value("frame_generator", "") == "fsr" &&
        (p.value("frame_generation", "") == "3x" || p.value("frame_generation", "") == "4x"))
        p["frame_generation"] = "2x";
    for (const char* key : {"texture_bias", "detail_range"})
        if (!p.contains(key))
            p[key] = "default";
    active = name;
    profile = p;
}

static string trim(string s) {
    auto start = s.find_first_not_of(" \t\r");
    return start == string::npos ? "" : s.substr(start, s.find_last_not_of(" \t\r") - start + 1);
}

// Preserve hand-edited or F10 values. Only remove lines the launcher still owns.
static const map<string, string> managedSettings{
    {"dark_edges", "off"},
    {"max_tex_upgrades_per_frame", "10"},
    {"shadow_grass_shadows", "medium"},
    {"grass_lod", "1"},
    {"tex_lod_scale_lod", "3"},
    {"tex_lod_scale_slod1", "6"},
    {"tree_quality", "high"},
    {"imposter_quality", "high"},
    {"texture_streaming_quality", "high"},
    {"tex_lod_scale_buildings", "1.5"},
    {"tex_lod_scale_objects", "1.5"},
};

static string distanceLine(const string& key, const string& value) {
    return key + " = " + value + " ; Morfin distance profile";
}

void applyPicture() {
    auto distance = managedSettings;
    map<string, string> values;
    for (auto key : {"display_mode", "frame_rate", "upscaler", "upscaler_mode", "frame_generation",
                     "frame_generator", "motion_blur", "vignette", "upscaler_sharpener",
                     "upscaler_sharpening"}) {
        string v = profile.at(key);
        if (v.find_first_of("\r\n") != string::npos)
            throw runtime_error("Invalid picture setting");
        values[key] = v;
    }
    if (values["frame_generator"] == "fsr" &&
        (values["frame_generation"] == "3x" || values["frame_generation"] == "4x"))
        values["frame_generation"] = "2x";
    ifstream f(settings(), ios::binary);
    if (!f)
        throw runtime_error("Cannot read settings.ini");
    string line, result;
    bool picture = false, seen = false;
    auto append = [&] {
        for (const auto& [k, v] : values)
            result += k + " = " + v + "\r\n";
        values.clear();
    };
    while (getline(f, line)) {
        if (line.starts_with("\xef\xbb\xbf"))
            line.erase(0, 3);
        auto t = trim(line);
        if (t.starts_with("[")) {
            if (picture)
                append();
            picture = t == "[picture]";
            seen |= picture;
        }
        auto pos = line.find('=');
        auto key = trim(line.substr(0, pos));
        if (auto it = managedSettings.find(key); it != managedSettings.end() && pos != string::npos) {
            if (t == distanceLine(key, it->second) ||
                (key == "tree_quality" && t == distanceLine(key, "medium")))
                continue;
            distance.erase(key);
        }
        if (picture && pos != string::npos && values.contains(key)) {
            line = key + " = " + values.at(key) + "\r";
            values.erase(key);
        }
        result += line + "\n";
    }
    if (f.bad())
        throw runtime_error("Cannot read graphics settings");
    f.close();
    if (!seen)
        result += "[picture]\r\n";
    append();
    for (const auto& [key, value] : distance) {
        // The Series S asset set does not cover the high tree tier.
        if (key == "tree_quality" && profile.at("console") == "series-s") {
            if (profile.value("detail_range", "default") == "scenery")
                result += distanceLine(key, "medium") + "\r\n";
            continue;
        }
        const bool foliage = key == "grass_lod" || key == "shadow_grass_shadows" ||
                             key == "imposter_quality";
        const auto option = key == "dark_edges" ? "clear_edges" : "stream_detail";
        if (foliage ? profile.value("detail_range", "default") == "scenery" : profile.value(option, false))
            result += distanceLine(key, value) + "\r\n";
    }
    writeFileSafe(settings(), result);
}

void loadProfiles() {
    wchar_t exe[32768];
    GetModuleFileNameW(nullptr, exe, 32768);
    root = fs::path(exe).parent_path();
    config = root / "config";
    logs = fs::temp_directory_path() / "Morfin/logs";
    fs::create_directories(logs);
    // Releases ship immutable defaults. Never replace user files on upgrade.
    auto defaults = root / "bin/defaults";
    if (fs::is_directory(defaults)) {
        fs::create_directories(config / "profiles");
        fs::create_directories(settings().parent_path());
        fs::create_directories(root / "radios");
        for (auto [name, path] : vector<pair<string, fs::path>>{
                 {"Morvay.json", fileFor("Morvay")},
                 {"Flu.json", fileFor("Flu")},
                 {"bindings.ini", config / "bindings.ini"},
                 {"settings.ini", settings()},
                 {"launcher-config.json", config / "launcher-config.json"}})
            if (!fs::exists(path))
                fs::copy_file(defaults / name, path, fs::copy_options::skip_existing);
    }
    auto ultra = defaults / "Morvay Ultra.json";
    if (fs::is_regular_file(ultra))
        fs::copy_file(ultra, fileFor("Morvay Ultra"), fs::copy_options::skip_existing);
    systemConfig = readJson(config / "launcher-config.json");
    for (auto& entry : fs::directory_iterator(config / "profiles"))
        if (entry.path().extension() == ".json")
            names.push_back(utf(entry.path().stem()));
    sort(names.begin(), names.end());
    auto selected = systemConfig.value("profile", "auto");
    if (selected.empty() || selected == "auto")
        selected = autoProfile();
    else if (selected == "Morvay AMD")
        selected = "Flu";
    if (find(names.begin(), names.end(), selected) == names.end())
        selected = autoProfile();
    selectProfile(selected);
}

void duplicateProfile() {
    auto original = active;
    for (int i = 1; i < 1000; i++) {
        string copy = "Custom " + to_string(i);
        if (fs::exists(fileFor(copy)))
            continue;
        active = copy;
        try {
            save();
        } catch (...) {
            active = original;
            throw;
        }
        names.push_back(active);
        status = "Profile copied";
        break;
    }
}

void reloadProfile() {
    selectProfile(active);
    systemConfig = readJson(config / "launcher-config.json");
    auto configured = systemConfig.value("profile", "auto");
    if (configured == "Morvay AMD")
        configured = "Flu";
    dirty = !(configured.empty() || configured == "auto" || configured == active);
    status = "Settings reloaded";
}
} // namespace morfin
