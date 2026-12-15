#include "profiles.hh"
#include "runtime.hh"
#include "desktop.hh"
#include "presence.hh"
#include <tlhelp32.h>
#include <future>
#include <algorithm>
#include <vector>
#include <dxgi1_5.h>
#include <cstdio>
using namespace std;

namespace morfin {
bool running, preparing, ready;
Preparation job;
static HANDLE game;
static bool playAfterPrepare = false;
static string pendingCacheKey;
static LauncherPresence presence;
static string presenceId = "1542936209540784188";

static bool gameRunning() {
    HANDLE snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
    if (snap == INVALID_HANDLE_VALUE)
        return true;
    PROCESSENTRY32W entry{sizeof(entry)};
    bool found = false;
    if (Process32FirstW(snap, &entry))
        do {
            if (_wcsicmp(entry.szExeFile, L"morfin.exe") ||
                entry.th32ProcessID == GetCurrentProcessId())
                continue;
            HANDLE h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, FALSE, entry.th32ProcessID);
            if (!h) {
                found = true;
                break;
            }
            wchar_t path[32768];
            DWORD count = 32768;
            found = !QueryFullProcessImageNameW(h, 0, path, &count) ||
                    !_wcsicmp(path, runtime().c_str());
            CloseHandle(h);
        } while (!found && Process32NextW(snap, &entry));
    CloseHandle(snap);
    return found;
}

static void env(const wchar_t* k, const wstring& value) {
    if (!SetEnvironmentVariableW(k, value.c_str()))
        throw runtime_error("Cannot set runtime options");
}

static wstring command() {
    return L"\"" + runtime().wstring() + L"\" run \"" + (gameDir() / title).wstring() +
           L"\" --execute --console " + pathOf(profile.at("console")).wstring();
}

static void configurePresence() {
    Json rpc = Json::object();
    if (fs::exists(config / "presence.local.json"))
        rpc = readJson(config / "presence.local.json");
    auto id = rpc.value("application_id", "1542936209540784188");
    if (id.find_first_not_of("0123456789") != string::npos)
        throw runtime_error("Invalid public application ID");
    env(L"MORFIN_DISCORD_APP_ID", pathOf(id));
    env(L"MORFIN_DISCORD_DETAILS", pathOf(rpc.value("details", "In Leonida")));
    env(L"MORFIN_DISCORD_ASSET", pathOf(rpc.value("artwork", "")));
}

static void configureDetail() {
    static const bool externalSun = GetEnvironmentVariableW(L"MORFIN_SUN_TILE_PACK", nullptr, 0) != 0;
    static const bool externalOrder = GetEnvironmentVariableW(L"MORFIN_THIN_LARGEST_FIRST", nullptr, 0) != 0;
    if (!externalSun)
        env(L"MORFIN_SUN_TILE_PACK", profile.value("sun_tiles", false) ? L"1" : L"0");
    if (!externalOrder)
        env(L"MORFIN_THIN_LARGEST_FIRST", profile.value("large_lists_first", false) ? L"1" : L"0");
    static const bool externalMips = GetEnvironmentVariableW(L"MORFIN_KEPT_MIPS_MB", nullptr, 0) != 0;
    if (!externalMips)
        SetEnvironmentVariableW(L"MORFIN_KEPT_MIPS_MB",
                                profile.value("keep_mips", false) ? L"1024" : nullptr);
    static const bool externalFocus = GetEnvironmentVariableW(L"MORFIN_DEPTH_OF_FIELD", nullptr, 0) != 0;
    static const bool externalHaze = GetEnvironmentVariableW(L"MORFIN_HEAT_HAZE", nullptr, 0) != 0;
    const bool clearDistance = profile.value("clear_distance", false);
    if (!externalFocus)
        SetEnvironmentVariableW(L"MORFIN_DEPTH_OF_FIELD", clearDistance ? L"off" : nullptr);
    if (!externalHaze)
        SetEnvironmentVariableW(L"MORFIN_HEAT_HAZE", clearDistance ? L"off" : nullptr);
    // Clear the previous profile's overrides when returning to game settings.
    static const bool externalBias = GetEnvironmentVariableW(L"MORFIN_MIP_BIAS", nullptr, 0) != 0;
    static const bool externalRange = GetEnvironmentVariableW(L"MORFIN_DRAW_SCALE", nullptr, 0) != 0;
    const auto bias = profile.value("texture_bias", "default");
    const auto range = profile.value("detail_range", "default");
    if (!externalBias) {
        const wchar_t* offset = nullptr;
        if (bias == "-0.25")
            offset = L"-0.25";
        else if (bias == "-0.5")
            offset = L"-0.5";
        else if (bias == "default" && range == "scenery")
            offset = L"stable";
        SetEnvironmentVariableW(L"MORFIN_MIP_BIAS", offset);
    }
    if (!externalRange)
        SetEnvironmentVariableW(L"MORFIN_DRAW_SCALE", (range == "110%" || range == "scenery") ? L"110%" :
                                                      range == "125%" ? L"125%" : nullptr);
}

static void configureGame() {
    configureDetail();
    // Respect environment overrides across profile changes and repeated launches.
    static const bool inheritedSweep = GetEnvironmentVariableW(L"MORFIN_STRIPED_SWEEP", nullptr, 0) != 0;
    static const bool inheritedTile = GetEnvironmentVariableW(L"MORFIN_SHARPEN_RCAS_TILE", nullptr, 0) != 0;
    if (!inheritedSweep)
        env(L"MORFIN_STRIPED_SWEEP", profile.value("striped_sweep", false) ? L"1" : L"0");
    if (!inheritedTile)
        env(L"MORFIN_SHARPEN_RCAS_TILE", profile.value("tiled_rcas", false) ? L"1" : L"0");
    env(L"MORFIN_MNK_BINDINGS", config / "bindings.ini");
    env(L"MORFIN_DLSS_PATH", root / "bin/dlss");
    env(L"MORFIN_STREAMLINE_DIR", root / "bin/streamline");
    env(L"MORFIN_FSR_PATH", root / "bin/fsr");
    env(L"MORFIN_XESS_PATH", root / "bin/xess");
    env(L"MORFIN_MUSIC_DIR", root / "radios");
    if (profile.contains("fsr_version") && profile["fsr_version"].is_string() &&
        !profile["fsr_version"].get<string>().empty())
        env(L"MORFIN_FSR_VERSION", pathOf(profile["fsr_version"].get<string>()));
    else
        SetEnvironmentVariableW(L"MORFIN_FSR_VERSION", nullptr);
    if (profile.contains("fsr_fg_version") && profile["fsr_fg_version"].is_string() &&
        !profile["fsr_fg_version"].get<string>().empty())
        env(L"MORFIN_FSR_FG_VERSION", pathOf(profile["fsr_fg_version"].get<string>()));
    else
        SetEnvironmentVariableW(L"MORFIN_FSR_FG_VERSION", nullptr);
    const bool turkish = profile.value("turkish_subtitles", false);
    if (turkish)
        env(L"MORFIN_NATIVE_SUBTITLES", root / "subtitles/native");
    else
        SetEnvironmentVariableW(L"MORFIN_NATIVE_SUBTITLES", nullptr);
    SetEnvironmentVariableW(L"MORFIN_LANGUAGE", turkish ? L"tr" : nullptr);
    env(L"MORFIN_RESOLUTION", pathOf(profile.at("resolution")));
    env(L"MORFIN_PERF_OVERLAY", profile.value("overlay", true) ? L"simple" : L"off");
    SetEnvironmentVariableW(L"MORFIN_D3D12_DRED",
                            profile.value("diagnostics", false) ? L"1" : nullptr);
    env(L"MORFIN_NO_MODS", L"1");
    env(L"MORFIN_LOG", L"warn,morfin=info,morfin_gpu::host=info,morfin_gpu::dlss=info,morfin_gpu::"
                       L"dlssfg=info,morfin_gpu::fsr=info,morfin_gpu::fsrfg=info,morfin_gpu::xess=info,"
                       L"morfin_gpu::nvprofile=info,morfin_game::prompts=info");

    configurePresence();
    applyPicture();
}

// Keep the installed pack intact. Translation supplies these five compute
// programs and their original bindings instead of the optimized replacements.
static fs::path lightingPack() {
    const auto source = root / "bin/shader-replace";
    if (!profile.value("translated_lighting", false))
        return source;

    const auto dest = root / "cache/translated-lighting-v1";
    fs::create_directories(dest);
    auto includeFile = [](const fs::path& path) {
        const auto name = path.filename().string();
        for (auto prefix : {"191ecaed66eea3b1.compute.", "2dc364df5d3278b8.compute.",
                            "940c2635dc1312f4.compute.", "34fb51b8a0312e82.compute.",
                            "f0c91b4d2578f5bf.compute."})
            if (name.starts_with(prefix))
                return false;
        return true;
    };
    for (const auto& entry : fs::directory_iterator(source)) {
        if (entry.is_regular_file() && includeFile(entry.path()))
            fs::copy_file(entry.path(), dest / entry.path().filename(),
                          fs::copy_options::overwrite_existing);
    }
    // A package update may retire a replacement or its binding declarations.
    for (const auto& entry : fs::directory_iterator(dest)) {
        if (entry.is_regular_file() &&
            (!includeFile(entry.path()) || !fs::is_regular_file(source / entry.path().filename())))
            fs::remove(entry.path());
    }
    return dest;
}

static void configurePaths() {
    env(L"MORFIN_GAME_DIR", gameDir());
    env(L"MORFIN_DATA_DIR", root / "data");
    env(L"MORFIN_CACHE_DIR", root / "cache");
    env(L"MORFIN_SHADER_REPLACE", lightingPack());
    env(L"MORFIN_RT", L"hardware");
    env(L"NO_COLOR", L"1");
}

static wstring logName(bool shaders) {
    SYSTEMTIME t;
    GetLocalTime(&t);
    wchar_t name[100];
    swprintf_s(name, L"%ls-%04u%02u%02u-%02u%02u%02u-%03u", shaders ? L"shaders" : L"play", t.wYear,
               t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond, t.wMilliseconds);

    return name;
}

static wstring shaderCommand(ShaderMode mode) {
    const wchar_t* preset = mode == ShaderMode::Fast       ? L"fast"
                            : mode == ShaderMode::Balanced ? L"balanced"
                                                           : L"full";
    auto dir = gameDir().wstring();
    if (dir.ends_with(L"\\"))
        dir += L".";
    return L"\"" + runtime().wstring() + L"\" prepare-shaders --prepare-mode " + preset +
           L" \"" + dir + L"\"";
}

static HANDLE spawn(wstring cmd, const wstring& name) {
    SECURITY_ATTRIBUTES sa{sizeof(sa), nullptr, TRUE};
    STARTUPINFOW si{sizeof(si)};
    PROCESS_INFORMATION pi{};
    auto log = [&](const wchar_t* ext) {
        return CreateFileW((logs / (wstring(name) + ext)).c_str(), GENERIC_WRITE, FILE_SHARE_READ,
                           &sa, CREATE_NEW, FILE_ATTRIBUTE_NORMAL, nullptr);
    };
    si.dwFlags = STARTF_USESTDHANDLES;
    si.hStdInput = CreateFileW(L"NUL", GENERIC_READ, FILE_SHARE_READ | FILE_SHARE_WRITE, &sa,
                               OPEN_EXISTING, 0, nullptr);
    si.hStdOutput = log(L".log");
    si.hStdError = log(L".err.log");
    bool ok = si.hStdInput != INVALID_HANDLE_VALUE && si.hStdOutput != INVALID_HANDLE_VALUE &&
              si.hStdError != INVALID_HANDLE_VALUE &&
              CreateProcessW(runtime().c_str(), cmd.data(), nullptr, nullptr, TRUE,
                             CREATE_NO_WINDOW, nullptr, (root / "bin").c_str(), &si, &pi);
    for (auto h : {si.hStdInput, si.hStdOutput, si.hStdError})
        if (h != INVALID_HANDLE_VALUE)
            CloseHandle(h);
    if (!ok)
        throw runtime_error("Launch failed   Check the log folder");
    CloseHandle(pi.hThread);

    return pi.hProcess;
}

static void refreshPaths() {
    ready = fs::is_regular_file(runtime()) && !gameDir().empty() &&
            fs::is_regular_file(gameDir() / title) &&
            fs::is_regular_file(config / "bindings.ini") &&
            fs::is_directory(root / "bin/shader-replace");
}

void refresh() {
    refreshPaths();
    running = game != nullptr || gameRunning();
}

static string cacheKey() {
    // A completed scan belongs to one runtime and title, never to a partial cache.
    error_code ec;
    auto stamp = fs::last_write_time(runtime(), ec);
    if (ec)
        return {};
    auto exe = gameDir() / title;
    auto modified = fs::last_write_time(exe, ec);
    if (ec)
        return {};
    return Json::array({utf(exe), stamp.time_since_epoch().count(),
                        modified.time_since_epoch().count(), profile.value("console", "")}).dump();
}

static fs::path marker() {
    return root / "cache/shaders/prepared.json";
}

static bool hasCache(const string& key) {
    string saved;
    if (key.empty() || !getline(ifstream(marker()), saved) || saved != key)
        return false;
    std::error_code ec;
    for (fs::directory_iterator it(root / "cache/shaders", ec), end; !ec && it != end;
         it.increment(ec)) {
        if (it->path().filename().wstring().size() != 2)
            continue;
        fs::directory_iterator bucket(it->path(), ec);
        if (!ec && bucket != end)
            return true;
    }
    return false;
}

static bool systemFile(const wchar_t* name) {
    wchar_t dir[MAX_PATH];
    UINT n = GetSystemDirectoryW(dir, MAX_PATH);
    if (!n || n >= MAX_PATH)
        return false;
    std::error_code ec;
    return fs::is_regular_file(fs::path(dir) / name, ec);
}

// Pick the same high-performance hardware adapter the runtime prefers: skip
// software adapters and prefer the GPU with the largest dedicated memory.
static GpuInfo detectGpu() {
    GpuInfo info;
    info.summary = "GPU unavailable";
    IDXGIFactory1* factory = nullptr;
    if (FAILED(CreateDXGIFactory1(IID_PPV_ARGS(&factory))) || !factory)
        return info;
    vector<pair<IDXGIAdapter1*, DXGI_ADAPTER_DESC1>> adapters;
    for (UINT i = 0;; i++) {
        IDXGIAdapter1* adapter = nullptr;
        if (factory->EnumAdapters1(i, &adapter) == DXGI_ERROR_NOT_FOUND)
            break;
        if (!adapter)
            continue;
        DXGI_ADAPTER_DESC1 desc{};
        const bool usable =
            SUCCEEDED(adapter->GetDesc1(&desc)) &&
            !(desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE) &&
            (desc.VendorId != 0x1414 || desc.DeviceId != 0x8c);
        if (usable)
            adapters.emplace_back(adapter, desc);
        else
            adapter->Release();
    }
    factory->Release();
    if (!adapters.empty()) {
        stable_sort(adapters.begin(), adapters.end(),
                    [](const auto& a, const auto& b) {
                        return a.second.DedicatedVideoMemory > b.second.DedicatedVideoMemory;
                    });
        const auto& [adapter, desc] = adapters.front();
        (void)adapter;
        wstring name(desc.Description);
        while (!name.empty() && (name.back() == L' ' || name.back() == L'\0'))
            name.pop_back();
        const char* vendor = desc.VendorId == 0x1002   ? "AMD"
                             : desc.VendorId == 0x10DE ? "NVIDIA"
                             : desc.VendorId == 0x8086 ? "Intel"
                                                       : "Other";
        char ids[64];
        snprintf(ids, sizeof(ids), " (%s %04X:%04X)", vendor, desc.VendorId, desc.DeviceId);
        info.name = utf(fs::path(name));
        info.vendor_id = desc.VendorId;
        info.device_id = desc.DeviceId;
        info.summary = info.name + ids;
        if (desc.VendorId == 0x1002)
            info.summary += systemFile(L"amdxx64.dll") ? " | AMD driver DLL present"
                                                       : " | AMD driver DLL missing";
    }
    for (auto& [adapter, desc] : adapters)
        adapter->Release();
    return info;
}

const GpuInfo& gpuInfo() {
    static const GpuInfo info = detectGpu();
    return info;
}

string gpuDiagnostics() {
    return gpuInfo().summary;
}

void setupRuntime() {
    refresh();
    if (fs::exists(config / "presence.local.json")) {
        auto rpc = readJson(config / "presence.local.json");
        auto id = rpc.value("launcher_application_id", presenceId);
        if (id.size() >= 17 && id.size() <= 20 &&
            id.find_first_not_of("0123456789") == string::npos)
            presenceId = id;
    }
}
enum class LaunchMode { Game, PrepareShaders };

static void startRuntime(LaunchMode mode, ShaderMode preset = ShaderMode::Full) {
    const bool shaders = mode == LaunchMode::PrepareShaders;
    if (game || gameRunning())
        throw runtime_error("Already running");

    refreshPaths();
    if (!ready)
        throw runtime_error("Check game and runtime paths");
    if (!fs::is_regular_file(root / "bin/D3D12/D3D12Core.dll"))
        throw runtime_error("Direct3D 12 Agility SDK is missing.\n"
                            "Run cargo xtask runtimes from the source folder or run "
                            "bin/scripts/get-runtimes.ps1 -Components D3D12 in this installation.");
    configurePaths();
    save();
    configureGame();
    if (!shaders)
        presence.stop();
    else
        pendingCacheKey = cacheKey();
    auto name = logName(shaders);
    game = spawn(shaders ? shaderCommand(preset) : command(), name);
    preparing = shaders;
    running = true;
    if (shaders) {
        job = {};
        job.output = logs / (wstring(name) + L".log");
        job.errors = logs / (wstring(name) + L".err.log");
        status = job.label();
        return;
    }

    status = "Game running";
}

void prepareShaders(ShaderMode mode) {
    startRuntime(LaunchMode::PrepareShaders, mode);
}

void pollRuntime(HWND window, const char* section) {
    static ULONGLONG next = 0;
    auto now = GetTickCount64();
    if (now < next)
        return;
    next = now + 1000;
    // The child handle gives us immediate state. External process enumeration
    // is only needed occasionally, and startRuntime checks again on demand.
    static ULONGLONG nextScan = 0;
    static future<bool> scan;
    if (scan.valid() && scan.wait_for(chrono::seconds(0)) == future_status::ready) {
        bool external = scan.get();
        if (!game)
            running = external;
    }
    if (!game && !scan.valid() && now >= nextScan) {
        refreshPaths();
        scan = std::async(std::launch::async, gameRunning);
        nextScan = now + 5000;
    }
    if (game) {
        bool exited = WaitForSingleObject(game, 0) == WAIT_OBJECT_0;
        if (preparing)
            job.poll(exited);
        if (exited) {
            DWORD code = 0;
            GetExitCodeProcess(game, &code);
            CloseHandle(game);
            game = nullptr;
            status = preparing ? job.result(code)
                               : (code ? "Game exited. Check session logs" : "Session ended");
            const bool resume = preparing && playAfterPrepare;
            const bool valid = preparing && job.succeeded(code) && !pendingCacheKey.empty() &&
                               pendingCacheKey == cacheKey();
            if (valid) {
                ofstream(marker(), ios::trunc) << pendingCacheKey << '\n';
            }
            playAfterPrepare = false;
            preparing = false;
            refresh();
            if (resume) {
                try {
                    if (!valid)
                        throw runtime_error(job.succeeded(code) ? "Game or profile changed. Press Play again."
                                                                : status);
                    startRuntime(LaunchMode::Game);
                    if (profile.value("close_after_launch", true))
                        PostMessageW(window, WM_CLOSE, 0, 0);
                    return;
                } catch (const exception& e) {
                    status = e.what();
                    MessageBoxA(window, e.what(), "Morfin", MB_ICONWARNING);
                }
            }
            if (IsIconic(window))
                ShowWindow(window, SW_RESTORE);
        }
    }

    if (running && !preparing) {
        presence.stop();
        return;
    }
    string state = preparing ? job.label()
                   : section ? string("Settings  /  ") + section
                             : "Main";
    presence.update(state, presenceId, logs / "launcher-rpc.log");
}

} // namespace morfin

void stopPresence() {
    morfin::presence.stop();
}

void launch(HWND hwnd) {
    if (!morfin::hasCache(morfin::cacheKey())) {
        morfin::prepareShaders(morfin::ShaderMode::Balanced);
        morfin::playAfterPrepare = true;
        return;
    }
    morfin::startRuntime(morfin::LaunchMode::Game);
    if (morfin::profile.value("close_after_launch", true))
        PostMessageW(hwnd, WM_CLOSE, 0, 0);
}
