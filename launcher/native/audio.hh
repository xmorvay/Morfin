#pragma once
#include <filesystem>
enum class Cue { Hover, Select, Intro, Launch, Count };
void initAudio(const std::filesystem::path& directory);
void playCue(Cue cue);
void stopCue(Cue cue);
bool cuePlaying(Cue cue);
void closeAudio();
