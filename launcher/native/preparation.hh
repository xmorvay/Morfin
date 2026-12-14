#pragma once
#include <filesystem>
#include <fstream>
#include <string>
#include <cstdio>
#include <windows.h>

struct Preparation {
    std::filesystem::path output, errors;
    std::string partial;
    unsigned done = 0, total = 0, found = 0, prepared = 0;
    bool summary = false, warning = false, invalidSdk = false;
    long long offset = 0;

    void parse(const std::string& line) {
        unsigned n = 0, m = 0;
        if (sscanf_s(line.c_str(), "PROGRESS %u/%u", &n, &m) == 2 && n <= m) {
            done = n;
            total = m;
        } else if (sscanf_s(line.c_str(), "prepared %u/%u", &n, &m) == 2) {
            summary = true;
            prepared = n;
            total = m;
        } else if (!total && sscanf_s(line.c_str(),
                                      "containers scanning for shaders (files scanned: %*u, unique "
                                      "shaders: %u, processed: %u",
                                      &n, &m) == 2) {
            found = n;
            done = m;
        }
    }

    void poll(bool final) {
        // The child still owns a write handle while compiling.
        HANDLE file = CreateFileW(output.c_str(), GENERIC_READ, FILE_SHARE_READ | FILE_SHARE_WRITE,
                                  nullptr, OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, nullptr);
        if (file != INVALID_HANDLE_VALUE) {
            LARGE_INTEGER pos;
            pos.QuadPart = offset;
            char buf[8192];
            DWORD got;
            if (SetFilePointerEx(file, pos, nullptr, FILE_BEGIN))
                while (ReadFile(file, buf, sizeof buf, &got, nullptr) && got) {
                    offset += got;
                    partial.append(buf, got);
                    size_t end;
                    while ((end = partial.find('\n')) != std::string::npos) {
                        parse(partial.substr(0, end));
                        partial.erase(0, end + 1);
                    }
                }
            CloseHandle(file);
        }
        if (final) {
            if (!partial.empty())
                parse(partial);
            std::ifstream err(errors);
            for (std::string line; std::getline(err, line);) {
                if (line.find("0x887E0003") != std::string::npos)
                    invalidSdk = true;
                if (line.find("pipeline checks failed") != std::string::npos)
                    warning = true;
            }
        }
    }

    std::string label() const {
        if (total)
            return "Compiling shaders  " + std::to_string(done) + "/" + std::to_string(total);
        if (found)
            return "Scanning  " + std::to_string(found) + " found   " + std::to_string(done) +
                   " processed";
        return "Scanning for shaders";
    }

    bool succeeded(DWORD code) const {
        return code == 0 && summary && total > 0 && prepared > 0 && prepared <= total;
    }

    std::string result(DWORD code) const {
        if (invalidSdk && (code || !summary))
            return "Direct3D 12 SDK mismatch. Run cargo xtask runtimes from the source folder.";
        if (code || !summary)
            return "Compile failed   See build logs";
        if (!total)
            return "No shaders found   Check game folder";
        return std::to_string(prepared) + "/" + std::to_string(total) + " shaders ready" +
               (warning || prepared != total ? "   See build logs" : "");
    }
};
