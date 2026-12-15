#include "desktop.hh"
#include "profiles.hh"
#include "runtime.hh"
#include "saves.hh"
#include "audio.hh"
#include "imgui.h"
#include <shellapi.h>
#include <shobjidl.h>
#include <cmath>
#include <map>
#include <algorithm>
#include <vector>
using namespace std;
using namespace morfin;
namespace ui = ImGui;
static float scale;
static ImFont *bodyFont, *bold, *mono, *icons, *brands;
static int page = 5;
static const char* tabs[] = {"Game",        "Graphics", "Controls",  "File locations",
                             "Diagnostics", "Home",     "Recompile", "Launcher"};

void pollLauncher(HWND window) {
    pollRuntime(window, page == 5 ? nullptr : tabs[page]);
}

static void openPath(fs::path path) {
    if ((INT_PTR)ShellExecuteW(nullptr, L"open", path.c_str(), nullptr, nullptr, SW_SHOWNORMAL) <=
        32)
        status = "Could not open " + utf(path.filename());
}

static fs::path pickFolder(HWND owner, const wchar_t* label) {
    fs::path result;
    IFileOpenDialog* dialog = nullptr;
    if (FAILED(CoCreateInstance(CLSID_FileOpenDialog, nullptr, CLSCTX_INPROC_SERVER,
                                IID_PPV_ARGS(&dialog))))
        return {};
    dialog->SetOptions(FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST);
    dialog->SetTitle(label);
    IShellItem* item = nullptr;
    if (SUCCEEDED(dialog->Show(owner)) && SUCCEEDED(dialog->GetResult(&item))) {
        PWSTR p = nullptr;
        if (SUCCEEDED(item->GetDisplayName(SIGDN_FILESYSPATH, &p))) {
            result = p;
            CoTaskMemFree(p);
        }
        item->Release();
    }
    dialog->Release();
    return result;
}

static const ImU32 ink = IM_COL32(249, 249, 249, 255), muted = IM_COL32(160, 160, 160, 255),
                   accent = IM_COL32(242, 242, 242, 255), line = IM_COL32(255, 255, 255, 34),
                   panel = IM_COL32(16, 16, 16, 255), bg = IM_COL32(0, 0, 0, 255),
                   activeBg = IM_COL32(36, 36, 36, 255);
static ImVec2 originPx{};

static ImVec2 uiExtent(float x, float y) {
    return {x * scale, y * scale};
}

static ImVec2 pt(float x, float y) {
    return {originPx.x + x * scale, originPx.y + y * scale};
}

static void at(float x, float y) {
    ui::SetCursorScreenPos(pt(x, y));
}

static void box(float x, float y, float w, float h, ImU32 c, float r = 0) {
    ui::GetWindowDrawList()->AddRectFilled(pt(x, y), pt(x + w, y + h), c, r * scale);
}

static void text(float x, float y, const string& s, ImU32 c = ink, ImFont* font = nullptr,
                 float size = 16) {
    ui::GetWindowDrawList()->AddText(font ? font : bodyFont, roundf((size + 1) * scale),
                                     {roundf(pt(x, y).x), roundf(pt(x, y).y)}, c, s.c_str());
}

static void feedback(Cue cue = Cue::Select, bool preview = false) {
    if (preview || profile.value("ui_sound_enabled", true))
        playCue(cue);
}

static ImGuiID hoveredNow = 0;

static void hoverSound() {
    if (ui::IsItemHovered() && !ui::IsMouseDown(0))
        hoveredNow = ui::GetItemID();
}

static void endHover(bool enabled) {
    static ImGuiID last = 0;
    static double previous = -1;
    if (enabled && hoveredNow && hoveredNow != last && ui::GetTime() - previous > .065 &&
        (ui::GetIO().MouseDelta.x || ui::GetIO().MouseDelta.y)) {
        feedback(Cue::Hover);
        previous = ui::GetTime();
    }
    last = hoveredNow;
    hoveredNow = 0;
}

static float progress(double since, float seconds) {
    float t = clamp(float(ui::GetTime() - since) / seconds, 0.f, 1.f);
    return t * t * (3.f - 2.f * t);
}

static void animateVertices(ImDrawList* draw, int start, float dx, float dy, float opacity) {
    for (int i = start; i < draw->VtxBuffer.Size; i++) {
        auto& v = draw->VtxBuffer[i];
        v.pos.x += dx * scale;
        v.pos.y += dy * scale;
        v.col = (v.col & 0xffffffu) | (ImU32((v.col >> 24) * opacity) << 24);
    }
}

static float smooth(ImGuiID id, float target, float speed = 16.f) {
    auto storage = ui::GetStateStorage();
    float v = storage->GetFloat(id, 0);
    v += (target - v) * (1 - expf(-speed * ui::GetIO().DeltaTime));
    storage->SetFloat(id, v);
    return v;
}

static ImU32 blend(ImU32 a, ImU32 b, float v) {
    auto x = ui::ColorConvertU32ToFloat4(a), y = ui::ColorConvertU32ToFloat4(b);
    return ui::ColorConvertFloat4ToU32({x.x + (y.x - x.x) * v, x.y + (y.y - x.y) * v,
                                        x.z + (y.z - x.z) * v, x.w + (y.w - x.w) * v});
}

static bool hitArea(float x, float y, float w, float h, const char* id) {
    at(x, y);
    bool pressed = ui::InvisibleButton(id, uiExtent(w, h), ImGuiButtonFlags_EnableNav);
    hoverSound();
    if (ui::IsItemHovered())
        ui::SetMouseCursor(ImGuiMouseCursor_Hand);

    return pressed;
}

static bool btn(float x, float y, float w, const char* s, bool primary = false,
                bool previewSound = false) {
    at(x, y);
    ui::PushID("action");
    ui::PushID(s);
    float h = smooth(ui::GetID("##hover"),
                     ui::IsMouseHoveringRect(pt(x, y), pt(x + w, y + 34)) ? 1.f : 0.f);
    ImU32 fill = primary ? blend(accent, ink, h * .5f)
                         : blend(IM_COL32(255, 255, 255, 37), IM_COL32(255, 255, 255, 84), h);
    ui::PushStyleColor(ImGuiCol_Button, fill);
    ui::PushStyleColor(ImGuiCol_Text, primary ? bg : ink);
    ui::PushStyleColor(ImGuiCol_ButtonHovered, fill);
    ui::PushStyleColor(ImGuiCol_ButtonActive, primary ? IM_COL32(185, 185, 185, 255) : activeBg);
    bool hit = ui::Button(s, uiExtent(w, 34));
    hoverSound();
    ui::PopStyleColor(4);
    ui::PopID();
    ui::PopID();
    if (hit && !previewSound)
        feedback();
    return hit;
}

static int demoFrame = -1;

static bool beginChoice(float x, float y, float w, int count, bool preview = false) {
    auto d = ui::GetWindowDrawList();
    bool pressed = hitArea(x, y, w, 36, "##choice");
    bool hot = ui::IsItemHovered() || ui::IsItemFocused();
    if (pressed || preview)
        ui::OpenPopup("##options");
    bool open = ui::IsPopupOpen("##options");
    float focus = smooth(ui::GetID("##focus"), open ? 1.f : hot ? .55f : 0.f);
    box(x, y, w, 36, blend(IM_COL32(11, 11, 11, 250), IM_COL32(20, 20, 20, 255), focus), 9);
    d->AddRect(pt(x, y), pt(x + w, y + 36),
               blend(IM_COL32(255, 255, 255, 34), IM_COL32(198, 198, 198, 174), focus), 9 * scale);
    float turn = smooth(ui::GetID("##turn"), open ? 1.f : 0.f);
    float cx = x + w - 21, cy = y + 18, angle = 3.141593f * turn;
    auto tip = [&](float a, float b) {
        return pt(cx + a * cosf(angle) - b * sinf(angle), cy + a * sinf(angle) + b * cosf(angle));
    };
    ImVec2 chevron[] = {tip(-5, -2), tip(0, 2.5f), tip(5, -2)};
    d->AddPolyline(chevron, 3, blend(muted, accent, focus), 0, 1.6f * scale);
    if (!open)
        return false;
    float h = 10 + 38 * min(6, max(count, 1));
    ui::SetNextWindowPos(pt(x, y + h + 42 < 694 ? y + 42 : y - h - 6));
    ui::SetNextWindowSize(uiExtent(w, h));
    ui::PushStyleVar(ImGuiStyleVar_WindowPadding, uiExtent(6, 6));
    ui::PushStyleVar(ImGuiStyleVar_ItemSpacing, uiExtent(0, 2));
    ui::PushStyleVar(ImGuiStyleVar_PopupRounding, 11 * scale);
    ui::PushStyleColor(ImGuiCol_PopupBg, IM_COL32(13, 13, 13, 255));
    ui::PushStyleColor(ImGuiCol_Border, IM_COL32(198, 198, 198, 70));
    bool visible =
        ui::BeginPopup("##options", ImGuiWindowFlags_NoMove | ImGuiWindowFlags_NoSavedSettings);
    ui::PopStyleColor(2);
    ui::PopStyleVar(3);
    if (visible) {
        if (ui::IsWindowAppearing() && demoFrame < 0)
            feedback();
        ui::PushStyleVar(ImGuiStyleVar_ItemSpacing, uiExtent(0, 2));
    }
    return visible;
}

static bool option(const char* name, bool current) {
    auto a = ui::GetCursorScreenPos();
    float w = ui::GetContentRegionAvail().x;
    ui::PushID(name);
    bool pressed = ui::InvisibleButton("##entry", {w, 36 * scale}, ImGuiButtonFlags_EnableNav);
    hoverSound();
    bool hot = ui::IsItemHovered() || ui::IsItemFocused();
    if (hot)
        ui::SetMouseCursor(ImGuiMouseCursor_Hand);
    float k = smooth(ui::GetID("##glow"), hot ? 1.f : 0.f);
    auto d = ui::GetWindowDrawList();
    auto loc = [&](float x, float y) { return ImVec2(a.x + x * scale, a.y + y * scale); };
    d->AddRectFilled(a, loc(w / scale, 36),
                     blend(current ? IM_COL32(212, 212, 212, 36) : IM_COL32(255, 255, 255, 0),
                           current ? IM_COL32(212, 212, 212, 58) : IM_COL32(255, 255, 255, 22), k),
                     7 * scale);
    d->PushClipRect(a, loc(w / scale - 31, 36), true);
    d->AddText(current ? bold : bodyFont, 18 * scale, loc(10 + 2 * k, 9), current ? accent : ink,
               name);
    d->PopClipRect();
    if (current) {
        float x = w / scale - 18;
        ImVec2 tick[] = {loc(x - 6, 18), loc(x - 2, 22), loc(x + 6, 14)};
        d->AddPolyline(tick, 3, accent, 0, 1.8f * scale);
        ui::SetItemDefaultFocus();
    }
    if (pressed)
        ui::CloseCurrentPopup();
    ui::PopID();
    return pressed;
}

static void endChoice() {
    ui::PopStyleVar();
    ui::EndPopup();
}

static void row(int y, const char* key, const char* title, const char* hint,
                initializer_list<pair<const char*, const char*>> choices) {
    text(306, y, title, ink, bold, 19);
    text(306, y + 22, hint, muted, bodyFont, 16);
    auto value = profile.at(key).get<string>();
    string label = value;
    for (auto [v, name] : choices)
        if (value == v)
            label = name;
    static map<string, pair<string, double>> changes;
    auto& change = changes[key];
    float mix = change.first.empty() ? 1 : progress(change.second, .17f);
    ui::PushID(key);
    bool opened = beginChoice(740, y + 3, 256, int(choices.size()),
                              demoFrame == 882 && string(key) == "console");
    if (opened) {
        if (demoFrame == 970)
            ui::CloseCurrentPopup();
        if (ui::IsWindowAppearing())
            ui::GetStateStorage()->SetFloat(ui::GetID("##reveal"), 0);
        float reveal = smooth(ui::GetID("##reveal"), 1.f, 17.f);
        auto list = ui::GetWindowDrawList();
        int start = list->VtxBuffer.Size;
        for (auto [v, name] : choices) {
            bool selected = option(name, value == v);
            hoverSound();
            if (!selected)
                continue;
            feedback();
            if (value != v) {
                change = {label, ui::GetTime()};
                profile[key] = v;
                dirty = true;
            }
        }
        animateVertices(list, start, 0, -9 * (1 - reveal), .23f + .77f * reveal);
        endChoice();
    }
    auto d = ui::GetWindowDrawList();
    d->PushClipRect(pt(741, y + 4), pt(960, y + 37), true);
    if (mix < 1)
        text(752, y + 10 - 17 * mix, change.first, IM_COL32(243, 243, 243, int(255 * (1 - mix))),
             bodyFont, 18);
    text(752, y + 10 + 17 * (1 - mix), label, IM_COL32(247, 247, 247, int(255 * mix)), bodyFont,
         18);
    d->PopClipRect();
    if (mix < 1)
        box(747, y + 37, 240 * mix, 2, IM_COL32(242, 242, 242, int(255 * (1 - mix))));
    ui::PopID();
    box(306, y + 46, 690, 1, line);
}

static void toggle(int y, const char* key, const char* title, const char* hint) {
    text(306, y, title, ink, bold, 19);
    text(306, y + 22, hint, muted, bodyFont, 16);
    bool v = profile.value(key, false);
    at(937, y + 5);
    ui::PushID(key);
    auto id = ui::GetID("##position");
    float old = ui::GetStateStorage()->GetFloat(id, v ? 1.f : 0.f);
    if (ui::InvisibleButton("##enabled", uiExtent(58, 34), ImGuiButtonFlags_EnableNav)) {
        v = !v;
        profile[key] = v;
        dirty = true;
        feedback();
    }
    hoverSound();
    if (ui::IsItemHovered())
        ui::SetMouseCursor(ImGuiMouseCursor_Hand);
    float k = old + ((v ? 1.f : 0.f) - old) * (1 - expf(-ui::GetIO().DeltaTime * 19));
    ui::GetStateStorage()->SetFloat(id, k);
    box(939, y + 9, 54, 26, blend(IM_COL32(50, 50, 50, 255), accent, k), 13);
    ui::GetWindowDrawList()->AddCircleFilled(
        pt(952 + 28 * k, y + 22), scale * (ui::IsItemHovered() ? 10 : 9), blend(ink, bg, k));
    ui::PopID();
    box(306, y + 47, 690, 1, line);
}

static string compactPath(fs::path path) {
    auto name = utf(path.make_preferred());
    auto fits = [](const string& v) {
        return bodyFont->CalcTextSizeA(17 * scale, FLT_MAX, 0, v.c_str()).x <= 550 * scale;
    };
    if (fits(name))
        return name;
    auto tail = path.filename();
    for (auto dir = path.parent_path(); !dir.empty() && dir != dir.root_path();
         dir = dir.parent_path()) {
        auto next = dir.filename() / tail;
        if (!fits(utf(path.root_path() / "..." / next)))
            break;
        tail = next;
    }
    return utf(path.root_path() / "..." / tail);
}

static void fileRow(int y, const char* title, const fs::path& path, float right = 863) {
    text(306, y, title, ink, bodyFont);
    auto draw = ui::GetWindowDrawList();
    draw->PushClipRect(pt(306, y + 19), pt(right, y + 46), true);
    text(306, y + 23, compactPath(path), muted, nullptr, 16);
    draw->PopClipRect();
    if (ui::IsMouseHoveringRect(pt(306, y + 18), pt(right, y + 46)))
        ui::SetTooltip("%s", utf(path).c_str());
    ui::PushID(y);
    if (btn(890, y + 3, 106, "Open"))
        openPath(path);
    ui::PopID();
    box(306, y + 53, 690, 1, line);
}

void setup(float dpi) {
    scale = dpi;

    loadProfiles();
    setupRuntime();
    initAudio(root / "music");
    auto& io = ui::GetIO();
    wchar_t windir[MAX_PATH];
    GetWindowsDirectoryW(windir, MAX_PATH);
    auto load = [&](const char* name, float size) {
        auto path = root / "bin/skin" / name;
        if (!fs::exists(path))
            path = fs::path(windir) / "Fonts" / name;
        ImFontConfig cfg;
        cfg.OversampleH = 3;
        cfg.OversampleV = 2;
        cfg.RasterizerMultiply = 1.08f;
        return fs::exists(path) ? io.Fonts->AddFontFromFileTTF(utf(path).c_str(), size * dpi, &cfg)
                                : nullptr;
    };
    io.Fonts->TexMinWidth = 2048;
    io.Fonts->TexMinHeight = 2048;
    io.Fonts->TexDesiredFormat = ImTextureFormat_RGBA32;
    bodyFont = load("MonaText.ttf", 18);
    if (!bodyFont)
        bodyFont = load("segoeui.ttf", 19);
    if (!bodyFont)
        bodyFont = io.Fonts->AddFontDefault();

    bold = load("MonaTitle.ttf", 18);
    if (!bold)
        bold = load("seguisb.ttf", 19);
    if (!bold)
        bold = bodyFont;
    mono = load("consola.ttf", 14);
    icons = load("segmdl2.ttf", 18);
    brands = load("fa-brands-400.ttf", 25);
    io.FontDefault = bodyFont;
    auto& s = ui::GetStyle();
    s.FrameRounding = 6;
    s.PopupRounding = 8;
    s.ScrollbarSize = 8;
    s.WindowBorderSize = 0;
    s.WindowPadding = {0, 0};
    s.FramePadding = {11, 8};
    s.ItemSpacing = {8, 8};
    s.ScaleAllSizes(dpi);
    auto color = [&](ImGuiCol i, ImU32 c) { s.Colors[i] = ui::ColorConvertU32ToFloat4(c); };
    for (int i = 0; i < ImGuiCol_COUNT; i++) {
        auto& c = s.Colors[i];
        c.x = c.y = c.z = (c.x + c.y + c.z) / 3.f;
    }
    color(ImGuiCol_Text, ink);
    color(ImGuiCol_WindowBg, bg);
    color(ImGuiCol_PopupBg, panel);
    color(ImGuiCol_Border, line);
    color(ImGuiCol_FrameBg, IM_COL32(75, 75, 75, 53));
    color(ImGuiCol_CheckMark, accent);
    color(ImGuiCol_Header, activeBg);
    for (auto i :
         {ImGuiCol_HeaderHovered, ImGuiCol_HeaderActive, ImGuiCol_FrameBgHovered,
          ImGuiCol_FrameBgActive, ImGuiCol_Button, ImGuiCol_ButtonHovered, ImGuiCol_ButtonActive})
        color(i, IM_COL32(39, 39, 39, 255));
}

float introTime = -1;

void introLabels() {
    auto draw = ui::GetForegroundDrawList();
    auto fade = [](float x) {
        float k = clamp(x, 0.f, 1.f);
        return k * k * (3 - 2 * k);
    };
    float alpha = .76f * (1 - fade((introTime - 5.32f) / .64f));
    float center = ui::GetIO().DisplaySize.x * .5f;
    auto run = [&](const char* label, ImFont* font, float size, float gap, float y, float start,
                   float interval) {
        float span = -gap;
        for (const char* p = label; *p; p++)
            span += font->CalcTextSizeA(size * scale, FLT_MAX, 0, p, p + 1).x / scale + gap;
        float x = center - .5f * span * scale;
        for (const char* p = label; *p; p++) {
            float k = fade((introTime - start - (p - label) * interval) / .32f);
            draw->AddText(font, size * scale,
                          {roundf(x), roundf(originPx.y + (y + 9 * (1 - k)) * scale)},
                          IM_COL32(237, 237, 237, int(255 * k * alpha)), p, p + 1);
            x += font->CalcTextSizeA(size * scale, FLT_MAX, 0, p, p + 1).x + gap * scale;
        }
    };
    if (introTime < 5.98f) {
        run("github.com/xmorvay/Morfin", bodyFont, 15, 1, 505, 2.91f, .014f);
        return;
    }
    const float dt = introTime - 6.12f;
    alpha = .275f * fade(dt / .29f) * (1 - fade((introTime - 10.22f) / .34f));
    run("Loading...", bodyFont, 16, .29f, 432, 6.12f, 0);
    // Stagger entry and exit. Each dot coasts across the top of its orbit.
    for (int i = 0; i < 5; i++) {
        float age = dt - .134f * i;
        float phase = age * 3.76f;
        float angle = phase + .64f * sinf(phase) + 1.57f;
        ImVec2 at(center + 17 * scale * cosf(angle), originPx.y + (498 + 17 * sinf(angle)) * scale);
        float radius = (1.98f - i * .07f) * scale;
        int opacity = int(139 * fade(age / .16f) * (1 - fade((age - 3.49f) / .25f)));
        draw->AddCircleFilled(at, radius * 1.6f, IM_COL32(238, 238, 238, opacity / 5));
        draw->AddCircleFilled(at, radius, IM_COL32(248, 248, 248, opacity));
    }
}

static void pointerFx(HWND window) {
    auto& io = ui::GetIO();
    auto p = io.MousePos;
    static ImVec2 lag{};
    static bool visible = false;
    static double burst = -1;
    static ImVec2 origin;
    if (!ui::IsMousePosValid() || GetForegroundWindow() != window || p.x < 0 || p.y < 32 * scale ||
        p.x >= io.DisplaySize.x || p.y >= io.DisplaySize.y) {
        visible = false;
        return;
    }
    ui::SetMouseCursor(ImGuiMouseCursor_None);
    if (!visible) {
        lag = p;
        visible = true;
    }
    float f = 1 - expf(-io.DeltaTime * 80);
    lag.x += (p.x - lag.x) * f;
    lag.y += (p.y - lag.y) * f;
    auto d = ui::GetForegroundDrawList();
    if (ui::IsMouseClicked(0)) {
        burst = ui::GetTime();
        origin = p;
    }
    float b = progress(burst, .26f);
    if (b < 1)
        d->AddCircle(origin, (3 + b * 15) * scale, IM_COL32(227, 227, 227, int(170 * (1 - b))), 28,
                     scale);
    for (int i = 0; i < 4; i++) {
        float k = i / 4.f;
        d->AddCircleFilled({p.x + (lag.x - p.x) * k, p.y + (lag.y - p.y) * k}, scale * (3 - k * 2),
                           IM_COL32(208, 208, 208, int(69 * (1 - k))));
    }
    d->AddCircleFilled(p, 4 * scale, IM_COL32(9, 9, 9, 190));
    d->AddCircleFilled(p, 2.65f * scale, IM_COL32_WHITE);
}

static void drawShaderCache(int testPage, ImGuiID navRecompile) {
    text(306, 169, "Shader cache", ink, bodyFont, 23);
    text(306, 208, "Fast translates shaders. Balanced also prepares recently used pipelines.", ink,
         nullptr, 17);
    text(306, 233, "Compile all checks every supported pipeline. All modes reuse cached shaders.", muted,
         nullptr, 16);
    ui::BeginDisabled(!ready || running || preparing);
    bool prepare = btn(306, 278, 188, preparing ? "Compiling..." : "Compile all", true);
    if (testPage >= 0 && ui::GetItemID() == navRecompile)
        throw runtime_error("Recompile action conflicts with navigation");
    bool balanced = !preparing && btn(514, 278, 188, "Balanced");
    bool fast = !preparing && btn(722, 278, 188, "Fast");
    ui::EndDisabled();
    if ((prepare || balanced || fast) && testPage < 0)
        prepareShaders(fast ? ShaderMode::Fast : balanced ? ShaderMode::Balanced : ShaderMode::Full);
    if (preparing) {
        text(515, 285, job.label(), accent, bodyFont, 16);
        box(306, 343, 690, 4, line, 2);
        if (job.total)
            box(306, 343, 690.f * job.done / job.total, 4, ink, 2);
        else
            box(306 + 280 * (1 + sin(float(ui::GetTime()) * 2)), 343, 130, 4, ink, 2);
    } else
        box(306, 343, 690, 1, line);
    fileRow(366, "Cache folder", root / "cache");
    fileRow(437, "Build logs", logs);
}

static void drawProfiles(ImDrawList* draw) {
    text(306, 169, "Active profile", ink, bodyFont, 23);
    ui::PushID("profiles");
    bool profileOpen = beginChoice(306, 218, 283, int(names.size()));
    if (profileOpen) {
        for (auto& name : names) {
            bool selected = option(name.c_str(), name == active);
            hoverSound();
            if (!selected || name == active)
                continue;
            if (dirty)
                save();
            feedback();
            selectProfile(name);
            dirty = true;
            status = "Profile selected";
        }
        endChoice();
    }
    ui::PopID();
    draw->PushClipRect(pt(318, 218), pt(547, 254), true);
    text(318, 226, active, ink, bodyFont, 18);
    draw->PopClipRect();
    if (btn(613, 218, 164, "Duplicate")) {
        duplicateProfile();
    }
    if (btn(795, 218, 164, "Reload")) {
        reloadProfile();
        refresh();
    }
    fileRow(314, "Saved profiles", config / "profiles");
    toggle(377, "ui_sound_enabled", "Interface sounds", "Startup, hover and selection");
    if (btn(306, 456, 160, "Hover", false, true))
        feedback(Cue::Hover, true);
    if (btn(480, 456, 160, "Select", false, true))
        feedback(Cue::Select, true);
    toggle(510, "clear_distance", "Clear distance", "Disable depth of field and heat haze on launch");
}

static void drawGameSettings() {
    row(159, "console", "Console profile", "Series S uses less video memory",
        {{"series-s", "Series S"}, {"series-x", "Series X"}});
    row(211, "resolution", "Output resolution", "Window size in pixels",
        {{"1280x720", "1280 × 720"},
         {"1600x900", "1600 × 900"},
         {"1920x1080", "1920 × 1080"},
         {"2560x1440", "2560 × 1440"}});
    row(263, "display_mode", "Window mode", "Choose how the game fills your display",
        {{"borderless", "Borderless"}, {"windowed", "Windowed"}});
    row(315, "frame_rate", "Frame limit", "Before frame generation",
        {{"30", "30 fps"}, {"40", "40 fps"}, {"60", "60 fps"}});
    toggle(367, "overlay", "Performance overlay", "Show frame timing and presented frames");
    toggle(419, "close_after_launch", "Close after launch",
           "Release launcher resources while playing");
    toggle(471, "stream_detail", "Scenery detail", "Higher tree quality and distant texture detail");
    toggle(523, "sun_tiles", "Sun shadow correction", "Preserve both shadow flags on tiled surfaces");
}

static void drawGraphics() {
    row(159, "upscaler", "Upscaler", "Reconstruct the output image",
        {{"dlss", "Nvidia DLSS"}, {"fsr", "AMD FSR"}, {"xess", "Intel XeSS"}});
    row(211, "upscaler_mode", "Render quality", "Native uses DLAA with DLSS",
        {{"native", "Native"},
         {"ultra quality", "Ultra Quality"},
         {"quality", "Quality"},
         {"balanced", "Balanced"},
         {"performance", "Performance"}});
    row(263, "frame_generation", "Frame generation", "Requires a compatible graphics runtime",
        {{"off", "Off"}, {"2x", "2×"}, {"3x", "3×"}, {"4x", "4×"}});
    row(315, "frame_generator", "Generator", "Choose the installed provider",
        {{"dlss", "Nvidia DLSS"}, {"fsr", "AMD FSR"}, {"xess", "Intel XeSS"}});
    if (profile.at("frame_generator") == "fsr" &&
        (profile.at("frame_generation") == "3x" || profile.at("frame_generation") == "4x")) {
        profile["frame_generation"] = "2x";
        dirty = true;
    }
    row(367, "upscaler_sharpening", "Sharpening", "Lower to soften shimmering edges",
        {{"off", "Off"}, {"0.3", "0.3"}, {"0.5", "0.5"}, {"0.7", "0.7"}, {"1.0", "1.0"}});
    row(419, "motion_blur", "Motion blur", "Camera movement", {{"off", "Off"}, {"on", "On"}});
    row(471, "texture_bias", "Distant textures", "Finer detail may shimmer in motion",
        {{"default", "Default"}, {"-0.25", "Fine"}, {"-0.5", "Extra fine"}});
    row(523, "detail_range", "Draw distance", "Object and grass detail range",
        {{"default", "Game default"}, {"scenery", "Scenery + grass"},
         {"110%", "110%"}, {"125%", "125%"}});
}

static void drawControls() {
    fileRow(170, "Keyboard bindings", config / "bindings.ini");
    text(306, 246, "TR-Q   /   DEFAULT SHORTCUTS", accent, mono, 14);
    static constexpr struct {
        const char* action;
        const char* keys;
    } shortcuts[] = {
        {"Interact", "E   /   Hold E"},
        {"Sprint", "Shift"},
        {"Enter or leave vehicle", "F"},
        {"Handbrake", "Space"},
        {"Open vehicle radio", "Hold Q"},
        {"Previous / next station", "Q + Tab   /   Q + E"},
        {"Equipment pages", "Hold Tab then Q"},
    };
    int y = 280;
    for (const auto& shortcut : shortcuts) {
        text(306, y, shortcut.action);
        text(759, y, shortcut.keys, ink, mono, 15);
        box(306, y + 30, 690, 1, line);
        y += 41;
    }
}

static void drawLocations(HWND window) {
    static set<fs::path> available, selected;
    if (!available.empty()) {
        text(306, 170, "Import saved games", ink, bold, 22);
        text(306, 204, "Matching slots will be backed up before replacement.", muted, bodyFont, 16);
        text(306, 231, compactPath(available.begin()->parent_path().parent_path().parent_path()),
             muted, nullptr, 15);
        at(306, 265);
        if (ui::BeginChild("save-slots", uiExtent(690, 230))) {
            for (const auto& slot : available) {
                bool checked = selected.contains(slot);
                bool replace = fs::exists(root / saves::folder / saves::account / slot.filename());
                string label = slot.filename().string().substr(0, 8);
                if (replace)
                    label += "    (replace)";
                if (ui::Checkbox(label.c_str(), &checked)) {
                    if (checked)
                        selected.insert(slot);
                    else
                        selected.erase(slot);
                }
            }
        }
        ui::EndChild();
        if (btn(306, 517, 146, "Cancel")) {
            available.clear();
            selected.clear();
            return;
        }
        ui::BeginDisabled(running || selected.empty());
        bool confirmed = btn(796, 517, 200, "Import selected", true);
        ui::EndDisabled();
        if (confirmed) {
            refresh();
            if (running)
                throw runtime_error("Close the game before importing saves.");
            saves::importSlots(selected);
            status = "Imported " + to_string(selected.size()) + " saved games";
            selected.clear();
            available.clear();
        }
        return;
    }
    auto draw = ui::GetWindowDrawList();
    text(306, 170, "Game folder", ink, bold);
    draw->PushClipRect(pt(306, 191), pt(863, 217), true);
    text(306, 192, gameDir().empty() ? "Choose a folder" : compactPath(gameDir()), muted, nullptr,
         16);
    draw->PopClipRect();
    if (ui::IsMouseHoveringRect(pt(306, 191), pt(863, 217)))
        ui::SetTooltip("%s", utf(gameDir()).c_str());
    if (btn(890, 173, 106, "Browse")) {
        auto path = pickFolder(window, L"Choose game folder");
        if (!path.empty() && fs::is_regular_file(path / title))
            setGameDir(path);
        else if (!path.empty())
            status = "Game executable not found";
        refresh();
    }
    box(306, 223, 690, 1, line);
    fileRow(235, "Radio playlists", root / "radios");
    toggle(300, "turkish_subtitles", "Turkish subtitles", "Translate dialogue on the next game launch");
    fileRow(365, "Profiles", config / "profiles");
    fileRow(430, "Game data", root / "data", 684);
    ui::BeginDisabled(running);
    bool import = btn(700, 433, 174, "Import saves");
    ui::EndDisabled();
    if (import) {
        auto path = pickFolder(window, L"Choose another Morfin installation or saves folder");
        if (!path.empty()) {
            available = saves::discover(path);
            selected.clear();
            for (const auto& slot : available)
                if (!fs::exists(root / saves::folder / saves::account / slot.filename()))
                    selected.insert(slot);
        }
    }
    fileRow(495, "Graphics runtimes", root / "bin");
}

static void drawDiagnostics() {
    toggle(150, "diagnostics", "GPU crash reports", "Record GPU faults for the next session");
    toggle(201, "striped_sweep", "Spread cleanup", "Release idle GPU views across frames");
    toggle(252, "tiled_rcas", "Tiled RCAS", "Share HDR sharpening samples on the GPU");
    toggle(303, "large_lists_first", "Prioritize large batches", "Prepare longer draw lists first");
    toggle(354, "keep_mips", "Retain textures", "Allow up to 1 GiB for reused textures on high-VRAM cards");
    toggle(405, "translated_lighting", "Original lighting", "Translate five lighting passes to avoid tile artifacts");
    toggle(456, "clear_edges", "Remove edge shading", "Experimental. Switch off if square artifacts appear");
    fileRow(505, "Session logs", logs);
    string missing;
    const string upscaler = profile.value("upscaler", "");
    const string generator = profile.value("frame_generator", "");
    vector<string> required = {"morfin.exe", "D3D12/D3D12Core.dll"};
    if (upscaler == "fsr" || generator == "fsr") {
        required.push_back("fsr/amd_fidelityfx_loader_dx12.dll");
        required.push_back("fsr/amd_fidelityfx_upscaler_dx12.dll");
        required.push_back("fsr/amd_fidelityfx_framegeneration_dx12.dll");
    } else if (upscaler == "xess" || generator == "xess") {
        required.push_back("xess/libxess.dll");
        if (generator == "xess") {
            required.push_back("xess/libxess_fg.dll");
            required.push_back("xess/libxell.dll");
        }
    } else if (upscaler == "dlss" || generator == "dlss") {
        required.push_back("dlss/nvngx_dlss.dll");
        if (generator == "dlss") {
            required.push_back("streamline/sl.interposer.dll");
            required.push_back("streamline/sl.dlss_g.dll");
        }
    } else {
        required.push_back("dlss/nvngx_dlss.dll");
        required.push_back("streamline/sl.interposer.dll");
        required.push_back("streamline/sl.dlss_g.dll");
    }
    for (const auto& file : required) {
        bool ok = fs::is_regular_file(root / "bin" / file);
        if (!ok)
            missing += " " + fs::path(file).filename().string();
    }
    text(306, 560,
         gpuDiagnostics() + "  |  " +
             (missing.empty() ? "Runtime files present" : "Missing:" + missing),
         muted, mono, 13);
}

static void socialLinks(HWND window, int testPage) {
    static constexpr struct {
        const char* label;
        const char* icon;
        const wchar_t* url;
    } links[] = {
        {"GitHub", "\uF09B", L"https://github.com/xmorvay/Morfin"},
        {"Discord", "\uF392", L"https://discord.com/users/965267810831974451"},
        {"X", "\uE61B", L"https://x.com/ifmorvay"},
    };
    auto draw = ui::GetWindowDrawList();
    box(1135, 266, 24, 1, line);
    float y = 298;
    for (auto& link : links) {
        if (hitArea(1123, y - 22, 48, 44, link.label) && testPage < 0) {
            feedback();
            if ((INT_PTR)ShellExecuteW(window, L"open", link.url, nullptr, nullptr,
                                       SW_SHOWNORMAL) <= 32)
                throw runtime_error("Could not open the link in your browser");
        }
        bool hot = ui::IsItemHovered() || ui::IsItemFocused();
        float k = smooth(ui::GetID(link.label) ^ 0x321a, hot ? 1.f : 0.f, 24);
        draw->AddCircleFilled(pt(1147, y), 21 * scale, IM_COL32(255, 255, 255, int(24 * k)));
        auto font = brands ? brands : bodyFont;
        const char* glyph = brands ? link.icon : link.label;
        float size = roundf((brands ? 24 : 13) * scale);
        float width = font->CalcTextSizeA(size, FLT_MAX, 0, glyph).x;
        auto pos = pt(1147, y - k);
        draw->AddText(font, size, {roundf(pos.x - width / 2), roundf(pos.y - size / 2)},
                      blend(muted, ink, k), glyph);
        if (brands && k > .01f) {
            float w = bodyFont->CalcTextSizeA(roundf(18 * scale), FLT_MAX, 0, link.label).x;
            text(1111 - w / scale + 5 * (1 - k), y - 9, link.label,
                 IM_COL32(228, 228, 228, int(255 * k)), bodyFont, 17);
        }
        y += 44;
    }
}

static constexpr float homeCenter = 1201.f / 2;

static float playHover;

static bool launchControl(float elapsed, bool previewHover) {
    const bool busy = running || preparing;
    ui::BeginDisabled(busy);
    bool pressed = hitArea(homeCenter - 85, 549, 170, 76, "Play");
    bool hot = ui::IsItemHovered() || ui::IsItemFocused();
    playHover = smooth(ui::GetID("##playHover"), hot ? 1.f : 0.f, 18);
    ui::EndDisabled();

    const char* label = ready ? "Play" : "Setup";
    float k = previewHover ? 1.f : playHover;
    float size = roundf(44 * scale);
    float width = bold->CalcTextSizeA(size, FLT_MAX, 0, label).x;
    auto pos = pt(homeCenter, 561 - 2 * k);
    float fade = clamp((elapsed - .14f) / .52f, 0.f, 1.f);
    float alpha = busy ? .32f : .78f + .22f * k;
    auto draw = ui::GetWindowDrawList();
    draw->AddText(bold, size, {roundf(pos.x - width / 2), roundf(pos.y)},
                  IM_COL32(255, 255, 255, int(255 * alpha * fade)), label);
    if (k > .01f && !busy) {
        float half = width * .47f * k;
        float y = roundf(pos.y + size * 1.14f);
        draw->AddLine({pos.x - half, y}, {pos.x + half, y},
                      IM_COL32(240, 240, 240, int(190 * k * fade)), scale);
    }
    return pressed;
}

void desktop(HWND window, int testPage) {
    auto screen = ui::GetIO().DisplaySize;
    scale = min(screen.x / 1201.f, screen.y / 700.f) * .88f;
    originPx = {roundf((screen.x - 1201 * scale) * .5f), roundf((screen.y - 700 * scale) * .5f)};
    static double began = ui::GetTime();
    constexpr float revealAt = 10.78f;
    float intro = testPage >= 13  ? (testPage - 13) / 3.f + 1.f / 6.f
                  : testPage >= 0 ? 13.f
                                  : float(ui::GetTime() - began);
    if (testPage >= 1000) {
        intro = (testPage - 1000) / 60.f;
        ui::GetIO().ConfigFlags |= ImGuiConfigFlags_NoMouse | ImGuiConfigFlags_NoKeyboard;
    }
    if (testPage == 42)
        intro = 13.f;
    if (testPage < 0 && ui::GetFrameCount() == 1)
        feedback(Cue::Intro);
    if (testPage >= 13)
        page = 5;
    if (testPage >= 0 && testPage < 8) {
        page = testPage < 6 ? (testPage + 5) % 6 : testPage;
        ui::GetIO().ConfigFlags |= ImGuiConfigFlags_NoMouse | ImGuiConfigFlags_NoKeyboard;
    }
    if (testPage == 0 && ui::GetFrameCount() == 1) {
        Preparation sample;
        sample.parse("containers   scanning for shaders (files scanned: 10, unique shaders: 12, "
                     "processed: 4)");
        if (sample.found != 12 || sample.done != 4 || sample.total)
            throw runtime_error("Scan progress");
        sample.parse("PROGRESS 30363/103631");
        if (sample.label() != "Compiling shaders  30363/103631")
            throw runtime_error("Compile progress");
        sample.parse("prepared     103630/103631 shaders");
        if (!sample.succeeded(0) || sample.succeeded(1) || Preparation{}.succeeded(0))
            throw runtime_error("Shader launch gate");
        if (sample.result(0).find("See build logs") == string::npos)
            throw runtime_error("Skipped shaders");
    }
    ui::SetNextWindowPos({0, 0});
    ui::SetNextWindowSize(ui::GetIO().DisplaySize);
    ui::Begin("##desktop", nullptr,
              ImGuiWindowFlags_NoDecoration | ImGuiWindowFlags_NoMove |
                  ImGuiWindowFlags_NoSavedSettings | ImGuiWindowFlags_NoScrollWithMouse);
    const bool introActive = intro < 11.22f;
    introTime = introActive ? intro : -1;
    // A key held across the transition must be released before it can activate Play.
    static bool waitForRelease = true;
    if (testPage < 0 && !introActive && waitForRelease)
        waitForRelease = ui::IsKeyDown(ImGuiKey_Space) || ui::IsKeyDown(ImGuiKey_Enter) ||
                         ui::IsKeyDown(ImGuiKey_KeypadEnter);
    const bool inputLocked = introActive || (testPage < 0 && waitForRelease);
    if (inputLocked)
        ui::BeginDisabled();
    if (testPage >= 3000)
        introTime = -1 - (testPage - 3000) / 60.f;
    auto draw = ui::GetWindowDrawList();

    static int pending = -1, source = 5;
    static double started = -2;
    static float shade = 0;
    demoFrame = testPage >= 1000 && testPage < 3000 ? testPage - 1000 : -1;
    if (testPage >= 13) {
        pending = -1;
        source = 5;
        started = -2;
        shade = 0;
        // Capture the real settings UI without changing saved values or sending input.
        if (demoFrame >= 840 && demoFrame < 1000) {
            page = 0;
            float elapsed = min(demoFrame - 840, 1000 - demoFrame) / 60.f;
            shade = 1 - expf(-elapsed * 16);
            if (demoFrame < 857)
                started = ui::GetTime() - elapsed;
        }
    }
    if (testPage >= 0 && testPage < 8) {
        pending = -1;
        source = page;
        started = -2;
        shade = page == 5 ? 0.f : 1.f;
    }
    // Sample a settings transition without sending input to the desktop.
    if (testPage == 8) {
        source = page;
        pending = 1;
        started = ui::GetTime();
    }
    if (testPage == 9)
        started = ui::GetTime() - .06;
    if (testPage == 10)
        started = ui::GetTime() - .13;
    if (testPage == 11)
        started = ui::GetTime() - .15;
    if (testPage == 12)
        started = ui::GetTime() - .32;
    if (testPage == 12 && (pending != -1 || page != 1))
        throw runtime_error("Transition did not finish");
    if (pending >= 0 && ui::GetTime() - started >= .125) {
        page = pending;
        pending = -1;
        started = ui::GetTime();
    }
    const bool home = page == 5;
    float target = (pending >= 0 ? pending : page) == 5 ? 0.f : 1.f;
    shade += (target - shade) * (1 - expf(-ui::GetIO().DeltaTime * 11));
    auto navigate = [&](int dest) {
        if (dest == page || pending >= 0)
            return;
        source = page;
        pending = dest;
        started = ui::GetTime();
        feedback();
    };
    // Integrate speed, not phase, to avoid a light jump when hover ends.
    static float extraTime = 0;
    if (home && (introTime < 0 || introTime > revealAt)) {
        extraTime = fmodf(extraTime + 1.65f * playHover * ui::GetIO().DeltaTime, 48.f);
        drawBackdrop(draw, max(0.f, intro - revealAt) + extraTime);
    } else
        playHover = 0;
    draw->AddRectFilled({0, 0}, screen, IM_COL32(0, 0, 0, home ? int(255 * shade) : 255));
    const auto contentOrigin = originPx;
    originPx = {screen.x - 1201 * scale, 0};
    for (int i = 0; i < 2; i++) {
        float x = 1101 + i * 50;
        if (hitArea(x, 0, 50, 32, i ? "Close" : "Minimize") && testPage < 0) {
            feedback();
            if (i)
                PostMessageW(window, WM_CLOSE, 0, 0);
            else
                ShowWindow(window, SW_MINIMIZE);
        }
        if (ui::IsItemHovered())
            box(x, 0, 50, 32, i ? IM_COL32(55, 55, 55, 230) : line);
        text(x + 19, 9, i ? "\uE8BB" : "\uE921", ink, icons, 12);
    }
    originPx = contentOrigin;
    if (!home)
        originPx.y = roundf(-24 * scale);
    int start = draw->VtxBuffer.Size;
    auto finish = [&] {
        bool exit = pending >= 0;
        float amount = exit ? progress(started, .125f)
                            : powf(1 - clamp(float(ui::GetTime() - started) / .32f, 0.f, 1.f), 3.f);
        if (amount > 0) {
            bool major = home || (exit ? pending : source) == 5;
            float dir = (exit ? pending > page : page > source) ? 1.f : -1.f;
            float move = amount * (exit ? -1.f : 1.f);
            animateVertices(draw, start, major ? 0 : dir * move * 24, major ? move * 19 : 0,
                            1 - amount);
        }
        if (inputLocked)
            ui::EndDisabled();
        endHover(!inputLocked && testPage < 0);
        if (testPage < 0)
            pointerFx(window);
        ui::End();
    };
    auto link = [&](float x, float y, float width, const char* label, bool selected = false) {
        bool pressed = hitArea(x, y, width, 33, label);
        bool hot = ui::IsItemHovered() || ui::IsItemFocused();
        float v = smooth(ui::GetID(label) ^ 0x2ad6u, hot ? 1.f : 0.f);
        if (selected && y != 540) {
            static float cursor = y;
            cursor =
                testPage >= 0 ? y : cursor + (y - cursor) * (1 - expf(-ui::GetIO().DeltaTime * 17));
            box(x - 14, cursor + 10, 3, 15, accent, 2);
        }
        text(x + roundf(4 * v), y + 4, label, selected ? ink : blend(muted, ink, v),
             selected ? bold : bodyFont, 20);
        return pressed;
    };
    string state = preparing         ? job.label()
                   : running         ? "Game running"
                   : !status.empty() ? status
                   : !ready          ? "Check file locations"
                   : dirty           ? "Unsaved changes"
                                     : "Ready";
    try {
        if (home) {
            originPx.x = screen.x - 1235 * scale;
            draw->PushClipRect(pt(875, 50), pt(1114, 111), true);
            float width = bodyFont->CalcTextSizeA(20 * scale, FLT_MAX, 0, active.c_str()).x / scale;
            text(max(877.f, 1108 - width), 56, active, ink, bodyFont, 19);
            draw->PopClipRect();
            for (int i = 0; i < 4; i++) {
                int dest = i == 0 ? 7 : i == 1 ? 0 : i == 2 ? 3 : 6;
                float y = 42 + i * 56;
                if (hitArea(1119, y - 4, 56, 56, tabs[dest]))
                    navigate(dest);
                bool hot = ui::IsItemHovered() || ui::IsItemFocused();
                float glow = smooth(ui::GetID(tabs[dest]) ^ 0xac87u, hot ? 1.f : 0.f, 32.f);
                draw->AddCircleFilled(pt(1147, y + 24), (21 + 5 * glow) * scale,
                                      IM_COL32(242, 242, 242, int(44 * glow)));
                if (i == 0)
                    draw->AddCircle(pt(1147, y + 24), 25 * scale, hot ? accent : muted, 48,
                                    1.5f * scale);
                text(1135, y + 12,
                     i == 0   ? "\uE77B"
                     : i == 1 ? "\uE713"
                     : i == 2 ? "\uE8DA"
                              : "\uE72C",
                     blend(ink, accent, glow), icons, 23);
                if (i && glow > .01f) {
                    const char* hint = tabs[dest];
                    float size = roundf(19 * scale);
                    float widthPx = bodyFont->CalcTextSizeA(size, FLT_MAX, 0, hint).x;
                    text(1108 - widthPx / scale + 4 * (1 - glow), y + 14, hint,
                         IM_COL32(230, 230, 230, int(255 * glow)), bodyFont, 18);
                }
                if (i == 1)
                    box(1135, y + 52, 24, 1, line);
            }
            socialLinks(window, testPage);
            originPx = contentOrigin;
            if (preparing) {
                if (btn(62, 586, 285, job.label().c_str()))
                    navigate(6);
            }
            bool pressed = launchControl(intro - revealAt, testPage == 42);
            if (pressed && testPage < 0) {
                if (ready) {
                    ::launch(window);
                } else
                    navigate(3);
            }
            finish();
            return;
        }
        text(105, 65, "Settings", ink, bold, 23);
        ui::PushID("navigation");
        ImGuiID navRecompile = ui::GetID("Recompile");
        int pos = 0;
        for (int i : {7, 0, 1, 2, 6, 3, 4}) {
            if (link(115, 170 + pos++ * 36 + (i == 3 || i == 4 ? 24 : 0), 175, tabs[i], i == page))
                navigate(i);
        }
        ui::PopID();
        box(115, 507, 66, 1, line);
        if (link(115, 540, 94, "Done", true) || ui::IsKeyPressed(ImGuiKey_Escape)) {
            if (dirty)
                save();
            navigate(5);
        }
        if ((pending >= 0 ? pending : source) != 5)
            start = draw->VtxBuffer.Size;
        const char* headings[] = {"Game settings",     "Graphics settings", "Keyboard and mouse",
                                  "File locations",    "Diagnostics",       "",
                                  "Recompile shaders", "Launcher settings"};
        const char* subtitles[] = {"Choose how the game opens",
                                   "Adjust rendering and frame generation",
                                   "Turkish Q keyboard layout",
                                   "Manage the game folder and local files",
                                   "Check installed components and session logs",
                                   "",
                                   "Prepare the shader cache before playing",
                                   "Select a profile for your next session"};
        text(305, 63, headings[page], ink, bold, 27);
        text(306, 106, subtitles[page], muted, bodyFont, 17);
        box(306, 144, 690, 1, line);
        switch (page) {
        case 6:
            drawShaderCache(testPage, navRecompile);
            break;
        case 7:
            drawProfiles(draw);
            break;
        case 0:
            drawGameSettings();
            break;
        case 1:
            drawGraphics();
            break;
        case 2:
            drawControls();
            break;
        case 3:
            drawLocations(window);
            break;
        case 4:
            drawDiagnostics();
            break;
        }
        box(306, 581, 690, 1, line);
        draw->PushClipRect(pt(306, 596), pt(836, 650), true);
        text(306, 611, dirty && !running && page != 6 ? "Unsaved changes" : state, muted, nullptr,
             16);
        draw->PopClipRect();
        if (dirty && btn(855, 605, 141, "Save", true))
            save();
    } catch (const exception& e) {
        status = e.what();
        if (testPage >= 0)
            throw;
        MessageBoxA(window, e.what(), "Morfin", MB_ICONWARNING);
    }
    finish();
}
