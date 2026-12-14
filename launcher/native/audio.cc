#include "audio.hh"
#include <fstream>
#include <vector>
#include <windows.h>
#include <wrl/client.h>
#include <array>
#include <xaudio2.h>
#pragma comment(lib, "xaudio2.lib")
using namespace std;

namespace {
struct InterfaceAudio {
    Microsoft::WRL::ComPtr<IXAudio2> mixer;
    IXAudio2MasteringVoice* output = nullptr;

    struct Sound {
        vector<unsigned char> data;
        IXAudio2SourceVoice* voice = nullptr;
    };

    array<Sound, int(Cue::Count)> sounds;

    void init(const filesystem::path& directory) {
        if (FAILED(XAudio2Create(&mixer)) || FAILED(mixer->CreateMasteringVoice(&output)))
            return;
        WAVEFORMATEX fmt{WAVE_FORMAT_PCM, 1, 44100, 88200, 2, 16, 0};
        int i = 0;
        for (auto name : {"hover.wav", "select.wav", "arrival.wav", "launch.wav"}) {
            auto& s = sounds[i++];
            ifstream f(directory / name, ios::binary);
            if (!f)
                continue;
            f.seekg(0, ios::end);
            auto n = f.tellg();
            if (n <= 44 || n > 2000000)
                continue;
            f.seekg(0);
            unsigned char header[44];
            if (!f.read((char*)header, 44) || memcmp(header, "RIFF", 4) ||
                memcmp(header + 36, "data", 4))
                continue;
            s.data.resize(size_t(n) - 44);
            if (f.read((char*)s.data.data(), s.data.size()))
                mixer->CreateSourceVoice(&s.voice, &fmt);
        }
    }

    void stop(Cue cue) {
        if (auto v = sounds[int(cue)].voice) {
            v->Stop();
            v->FlushSourceBuffers();
        }
    }

    void play(Cue cue) {
        auto& sound = sounds[int(cue)];
        if (!sound.voice)
            return;
        stop(cue);
        XAUDIO2_BUFFER buf{};
        buf.AudioBytes = UINT32(sound.data.size());
        buf.pAudioData = sound.data.data();
        buf.Flags = XAUDIO2_END_OF_STREAM;
        sound.voice->SubmitSourceBuffer(&buf);
        sound.voice->Start();
    }

    void close() {
        for (auto& sound : sounds)
            if (sound.voice) {
                sound.voice->DestroyVoice();
                sound.voice = nullptr;
            }
        if (output) {
            output->DestroyVoice();
            output = nullptr;
        }
        mixer.Reset();
    }
} effects;

} // namespace

void initAudio(const filesystem::path& directory) {
    effects.init(directory);
}

void playCue(Cue cue) {
    effects.play(cue);
}

void stopCue(Cue cue) {
    effects.stop(cue);
}

bool cuePlaying(Cue cue) {
    auto voice = effects.sounds[int(cue)].voice;
    if (!voice)
        return false;
    XAUDIO2_VOICE_STATE state{};
    voice->GetState(&state, XAUDIO2_VOICE_NOSAMPLESPLAYED);
    return state.BuffersQueued != 0;
}

void closeAudio() {
    effects.close();
}
