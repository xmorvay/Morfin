#pragma once
#include <windows.h>
void setup(float scale);
void desktop(HWND window, int testPage);
void launch(HWND window);

extern float introTime;
void closeAudio();
void introLabels();

struct ImDrawList;
void drawBackdrop(ImDrawList* draw, float seconds, float launch);
void pollLauncher(HWND window);
void stopPresence();
