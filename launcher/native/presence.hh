#pragma once
#include <thread>
#include <mutex>
#include <chrono>
#include <ctime>
#include <fstream>
#include <filesystem>
#include <string>
#include "json.hpp"
#include <windows.h>

// Discord desktop IPC stays off the render thread. Keep only the latest update.
class LauncherPresence {
    using Json = nlohmann::json;
    std::mutex lock;
    std::string desired;
    std::jthread worker;
    HANDLE pipe = INVALID_HANDLE_VALUE;
    unsigned nonce = 0;
    bool nameConfirmed = false;
    const std::time_t since = std::time(nullptr);

    bool send(unsigned op, const std::string& data) {
        DWORD header[] = {op, DWORD(data.size())}, sent = 0;
        std::string packet(reinterpret_cast<const char*>(header), sizeof header);
        packet += data;
        return WriteFile(pipe, packet.data(), DWORD(packet.size()), &sent, nullptr) &&
               sent == packet.size();
    }

    bool readBytes(char* out, DWORD size, std::stop_token stop) {
        auto end = std::chrono::steady_clock::now() + std::chrono::seconds(3);
        while (size && !stop.stop_requested() && std::chrono::steady_clock::now() < end) {
            DWORD available = 0, got = 0;
            if (!PeekNamedPipe(pipe, nullptr, 0, nullptr, &available, nullptr))
                return false;
            if (!available) {
                Sleep(20);
                continue;
            }
            if (!ReadFile(pipe, out, (std::min)(size, available), &got, nullptr) || !got)
                return false;
            out += got;
            size -= got;
        }
        return size == 0;
    }

    bool reply(std::stop_token stop, const std::string& expected) {
        for (int tries = 0; tries < 8; ++tries) {
            DWORD h[2]{};
            if (!readBytes(reinterpret_cast<char*>(h), sizeof h, stop) || h[1] > 65536)
                return false;
            std::string body(h[1], 0);
            if (!readBytes(body.data(), h[1], stop))
                return false;
            if (h[0] == 3) {
                if (!send(4, body))
                    return false;
                continue;
            }
            if (h[0] != 1)
                return false;
            auto r = Json::parse(body, nullptr, false);
            if (!r.is_object() || r["evt"] == "ERROR")
                return false;
            if (expected.empty() && r["evt"] == "READY")
                return true;
            if (!expected.empty() && r["nonce"] == expected && r["cmd"] == "SET_ACTIVITY") {
                nameConfirmed = r["data"]["name"] == "Morfin";
                return true;
            }
        }
        return false;
    }

    void disconnect() {
        if (pipe != INVALID_HANDLE_VALUE)
            CloseHandle(pipe);
        pipe = INVALID_HANDLE_VALUE;
    }

    bool connect(std::stop_token stop, const std::string& id) {
        for (int i = 0; i < 10; ++i) {
            auto path = L"\\\\.\\pipe\\discord-ipc-" + std::to_wstring(i);
            pipe =
                CreateFileW(path.c_str(), GENERIC_READ | GENERIC_WRITE, 0, nullptr, OPEN_EXISTING,
                            SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION, nullptr);
            if (pipe != INVALID_HANDLE_VALUE)
                break;
        }
        return pipe != INVALID_HANDLE_VALUE && send(0, Json{{"v", 1}, {"client_id", id}}.dump()) &&
               reply(stop, "");
    }

    void run(std::stop_token stop, std::string id, std::filesystem::path log) {
        std::string sent;
        int cooldown = 0;
        auto refresh = std::chrono::steady_clock::now();
        while (!stop.stop_requested()) {
            std::string next;
            {
                std::lock_guard guard(lock);
                next = desired;
            }
            if (next.empty()) {
                disconnect();
                sent.clear();
                cooldown = 0;
            } else if (cooldown > 0)
                --cooldown;
            else if (sent != next || std::chrono::steady_clock::now() >= refresh ||
                     pipe == INVALID_HANDLE_VALUE ||
                     !PeekNamedPipe(pipe, nullptr, 0, nullptr, nullptr, nullptr)) {
                bool fresh = pipe == INVALID_HANDLE_VALUE;
                Json activity = {{"name", "Morfin"},
                                 {"type", 0},
                                 {"details", next},
                                 {"status_display_type", 0},
                                 {"timestamps", {{"start", since}}},
                                 {"assets",
                                  {{"large_image", "https://raw.githubusercontent.com/xmorvay/"
                                                   "Morfin/main/launcher/native/f/Morfin.png"},
                                   {"large_text", "Morfin"}}}};
                auto key = std::to_string(++nonce);
                Json cmd = {{"cmd", "SET_ACTIVITY"},
                            {"nonce", key},
                            {"args", {{"pid", GetCurrentProcessId()}, {"activity", activity}}}};
                if ((fresh && !connect(stop, id)) || !send(1, cmd.dump()) || !reply(stop, key)) {
                    disconnect();
                    sent.clear();
                    cooldown = 80;
                } else {
                    if (fresh)
                        std::ofstream(log) << "Discord accepted activity | Morfin name confirmed: "
                                           << std::boolalpha << nameConfirmed << "\n";
                    sent = next;
                    refresh = std::chrono::steady_clock::now() + std::chrono::seconds(30);
                }
            }
            Sleep(100);
        }
        if (pipe != INVALID_HANDLE_VALUE && !sent.empty()) {
            Json clear = {{"cmd", "SET_ACTIVITY"},
                          {"nonce", std::to_string(++nonce)},
                          {"args", {{"pid", GetCurrentProcessId()}, {"activity", nullptr}}}};
            send(1, clear.dump());
        }
        disconnect();
    }

  public:
    void update(std::string state, const std::string& id, const std::filesystem::path& log) {
        {
            std::lock_guard guard(lock);
            desired = std::move(state);
        }
        if (!worker.joinable())
            worker = std::jthread([this, id, log](std::stop_token stop) {
                try {
                    run(stop, id, log);
                } catch (...) {
                    disconnect();
                }
            });
    }

    void stop() {
        if (worker.joinable()) {
            worker.request_stop();
            worker.join();
        }
    }

    ~LauncherPresence() {
        stop();
    }
};
