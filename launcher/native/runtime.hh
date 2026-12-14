#pragma once
#include "preparation.hh"

namespace morfin {
extern bool running, preparing, ready, cacheMissing;
extern Preparation job;
float launchSeconds();
void setupRuntime();
void refresh();
void prepareShaders();
void pollRuntime(HWND window, const char* section);
} // namespace morfin
