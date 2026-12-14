#pragma once
#include <filesystem>
enum class Cue { Hover, Select, Intro };
void initAudio(const std::filesystem::path& directory);
void playCue(Cue cue);
void stopCue(Cue cue);
void closeAudio();
