#pragma once
#include "preparation.hh"
#include <string>

namespace morfin {
extern bool running, preparing, ready;
extern Preparation job;
void setupRuntime();
void refresh();
enum class ShaderMode { Fast, Balanced, Full };
void prepareShaders(ShaderMode mode = ShaderMode::Full);
void pollRuntime(HWND window, const char* section);
std::string gpuDiagnostics();
} // namespace morfin
