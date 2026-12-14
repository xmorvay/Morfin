#include "profiles.hh"
#include "runtime.hh"
#include "audio.hh"
#include "desktop.hh"
#include "presence.hh"
#include <tlhelp32.h>
#include <future>
using namespace std;

namespace morfin {
bool running, preparing, ready, cacheMissing;
Preparation job;
static HANDLE game;
static ULONGLONG launchStart = 0;
static bool closing = false;

float launchSeconds() {
    return launchStart ? float(GetTickCount64() - launchStart) * .001f : -1.f;
}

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

static void configureGame() {
    env(L"MORFIN_MNK_BINDINGS", config / "bindings.ini");
    env(L"MORFIN_DLSS_PATH", root / "bin/dlss");
    env(L"MORFIN_STREAMLINE_DIR", root / "bin/streamline");
    env(L"MORFIN_MUSIC_DIR", root / "radios");
    env(L"MORFIN_NATIVE_SUBTITLES", root / "subtitles/native");
    env(L"MORFIN_LANGUAGE", L"tr");
    env(L"MORFIN_RESOLUTION", pathOf(profile.at("resolution")));
    env(L"MORFIN_PERF_OVERLAY", profile.value("overlay", true) ? L"simple" : L"off");
    SetEnvironmentVariableW(L"MORFIN_D3D12_DRED",
                            profile.value("diagnostics", false) ? L"1" : nullptr);
    env(L"MORFIN_NO_MODS", L"1");
    env(L"MORFIN_LOG", L"warn,morfin=info,morfin_gpu::host=info,morfin_gpu::dlss=info,morfin_gpu::"
                       L"dlssfg=info,morfin_gpu::nvprofile=info,morfin_game::prompts=info");

    configurePresence();
    applyPicture();
}

static void configurePaths() {
    env(L"MORFIN_GAME_DIR", gameDir());
    env(L"MORFIN_DATA_DIR", root / "data");
    env(L"MORFIN_CACHE_DIR", root / "cache");
    env(L"MORFIN_SHADER_REPLACE", root / "bin/shader-replace");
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

static wstring shaderCommand() {
    auto dir = gameDir().wstring();
    if (dir.ends_with(L"\\"))
        dir += L".";
    return L"\"" + runtime().wstring() + L"\" prepare-shaders --prepare-mode full \"" + dir + L"\"";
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

static bool hasCache() {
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

void setupRuntime() {
    refresh();
    cacheMissing = !hasCache();
    if (fs::exists(config / "presence.local.json")) {
        auto rpc = readJson(config / "presence.local.json");
        auto id = rpc.value("launcher_application_id", presenceId);
        if (id.size() >= 17 && id.size() <= 20 &&
            id.find_first_not_of("0123456789") == string::npos)
            presenceId = id;
    }
}
enum class LaunchMode { Game, PrepareShaders };

static void startRuntime(LaunchMode mode) {
    const bool shaders = mode == LaunchMode::PrepareShaders;
    if (game || gameRunning())
        throw runtime_error("Already running");

    refreshPaths();
    if (!ready)
        throw runtime_error("Check game and runtime paths");
    configurePaths();
    if (!shaders) {
        save();
        configureGame();
    }
    auto name = logName(shaders);
    game = spawn(shaders ? shaderCommand() : command(), name);
    preparing = shaders;
    running = true;
    if (shaders) {
        job = {};
        job.output = logs / (wstring(name) + L".log");
        job.errors = logs / (wstring(name) + L".err.log");
        status = job.label();
        return;
    }

    presence.stop();
    status = "Game running";
}

void prepareShaders() {
    startRuntime(LaunchMode::PrepareShaders);
}

void pollRuntime(HWND window, const char* section) {
    static ULONGLONG next = 0;
    auto now = GetTickCount64();
    if (closing && launchSeconds() >= 1.1f) {
        if (IsWindowVisible(window))
            ShowWindow(window, SW_HIDE);
        if (launchSeconds() >= 2.6f || !cuePlaying(Cue::Launch))
            PostMessageW(window, WM_CLOSE, 0, 0);
        return;
    }
    if (!closing && launchSeconds() >= 1.6f)
        launchStart = 0;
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
            if (preparing)
                cacheMissing = !hasCache();
            preparing = false;
            refresh();
            if (IsIconic(window))
                ShowWindow(window, SW_RESTORE);
        }
    }

    string state = preparing ? job.label()
                   : running ? ""
                   : section ? string("Settings  /  ") + section
                             : "Main";
    presence.update(state, presenceId, logs / "launcher-rpc.log");
}

} // namespace morfin

void stopPresence() {
    morfin::presence.stop();
}

void launch(HWND hwnd) {
    morfin::startRuntime(morfin::LaunchMode::Game);
    if (morfin::profile.value("ui_sound_enabled", true))
        playCue(Cue::Launch);
    morfin::launchStart = GetTickCount64();
    morfin::closing = morfin::profile.value("close_after_launch", true);
}
