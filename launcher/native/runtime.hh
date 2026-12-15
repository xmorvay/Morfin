#pragma once
#include "preparation.hh"
#include <cstdint>
#include <string>

namespace morfin {
extern bool running, preparing, ready;
extern Preparation job;
void setupRuntime();
void refresh();
enum class ShaderMode { Fast, Balanced, Full };
void prepareShaders(ShaderMode mode = ShaderMode::Full);
void pollRuntime(HWND window, const char* section);
struct GpuInfo {
    std::string name;
    std::string summary;
    uint32_t vendor_id = 0;
    uint32_t device_id = 0;
};
const GpuInfo& gpuInfo();
std::string gpuDiagnostics();
} // namespace morfin
