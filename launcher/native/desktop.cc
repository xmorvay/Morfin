#include "desktop.hh"
#include "imgui.h"
#include "json.hpp"
#include "presence.hh"
#include "preparation.hh"
#include <shellapi.h>
#include <shobjidl.h>
#include <tlhelp32.h>
#include <filesystem>
#include <future>
#include <fstream>
#include <map>
#include <string>
#include <vector>
#include <algorithm>
#include <stdexcept>

namespace fs = std::filesystem;
using namespace std;
using Json = nlohmann::json;
namespace ui = ImGui;

static fs::path root, config, logs;
static Json systemConfig, profile;
static vector<string> names;
static string active, status;
static const wchar_t* title = L"game_scarlett_master.exe";
static bool dirty, running, preparing;
static float scale;
static ImFont *bodyFont, *bold, *mono, *icons, *playFont;
static int page=5;
static HANDLE game;
static LauncherPresence presence;
static Preparation job;
static const char* tabs[]={"Game","Graphics","Controls","File locations","Diagnostics","Home","Recompile","Launcher"};
static string presenceId="1542936209540784188";
static bool cacheMissing;
void stopPresence(){presence.stop();}
static string utf(const fs::path& p) { auto u=p.u8string(); return {u.begin(),u.end()}; }
static fs::path pathOf(const string& s) { return fs::u8path(s); }
static fs::path gameDir() { return pathOf(systemConfig.at("paths").value("gameDir","")); }
static fs::path runtime() { return root/"bin/morfin.exe"; }
static fs::path settings() { return root/"data/7952987A/settings.ini"; }
static fs::path fileFor(const string& name) {
    if(name.empty() || name.find_first_not_of("abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789 _-")!=string::npos)
        throw runtime_error("Invalid profile name");
    return config/"profiles"/(name+".json");
}
static Json readJson(fs::path path) {
    ifstream in(path,ios::binary);
    if(!in) throw runtime_error("Missing "+utf(path.filename()));
    return Json::parse(in);
}
static void writeFileSafe(fs::path path, const string& bytes) {
    auto tmp=path;
    tmp+=L".new";
    ofstream out(tmp,ios::binary|ios::trunc);
    out<<bytes;
    out.close();
    if(!out || !MoveFileExW(tmp.c_str(),path.c_str(),MOVEFILE_REPLACE_EXISTING|MOVEFILE_WRITE_THROUGH))
        throw runtime_error("Could not save "+utf(path.filename()));
}
static void save() {
    writeFileSafe(fileFor(active),profile.dump(2)+"\n");
    systemConfig["profile"]=active;
    writeFileSafe(config/"launcher-config.json",systemConfig.dump(2)+"\n");
    dirty=false;
    status="Profile saved";
}
static void selectProfile(const string& name) {
    auto p=readJson(fileFor(name));
    for(auto key:{"console","resolution","upscaler","upscaler_mode","frame_rate","frame_generation","display_mode"})
        if(!p.at(key).is_string()) throw runtime_error("Incomplete profile");
    if(p["console"]!="series-s" && p["console"]!="series-x") throw runtime_error("Invalid console");
    if(p.contains("ui_sound") && !p["ui_sound"].is_number_integer()) p.erase("ui_sound");
    if(!p.contains("ui_sound_enabled"))p["ui_sound_enabled"]=p.value("ui_sound",1)!=0;
    active=name;
    profile=p;
}
static bool gameRunning() {
    HANDLE snap=CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS,0);
    if(snap==INVALID_HANDLE_VALUE) return true;
    PROCESSENTRY32W entry{sizeof(entry)};
    bool found=false;
    if(Process32FirstW(snap,&entry)) do {
        if(_wcsicmp(entry.szExeFile,L"morfin.exe") || entry.th32ProcessID==GetCurrentProcessId()) continue;
        HANDLE h=OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION,FALSE,entry.th32ProcessID);
        if(!h) { found=true; break; }
        wchar_t path[32768]; DWORD count=32768;
        found=!QueryFullProcessImageNameW(h,0,path,&count) || !_wcsicmp(path,runtime().c_str());
        CloseHandle(h);
    } while(!found && Process32NextW(snap,&entry));
    CloseHandle(snap);
    return found;
}
static void openPath(fs::path path) {
    if((INT_PTR)ShellExecuteW(nullptr,L"open",path.c_str(),nullptr,nullptr,SW_SHOWNORMAL)<=32)
        status="Could not open "+utf(path.filename());
}
static void browse(HWND owner) {
    IFileOpenDialog* dialog=nullptr;
    if(FAILED(CoCreateInstance(CLSID_FileOpenDialog,nullptr,CLSCTX_INPROC_SERVER,IID_PPV_ARGS(&dialog)))) return;
    dialog->SetOptions(FOS_PICKFOLDERS|FOS_FORCEFILESYSTEM|FOS_PATHMUSTEXIST);
    dialog->SetTitle(L"Choose game folder");
    IShellItem* item=nullptr;
    if(SUCCEEDED(dialog->Show(owner)) && SUCCEEDED(dialog->GetResult(&item))) {
        PWSTR p=nullptr;
        if(SUCCEEDED(item->GetDisplayName(SIGDN_FILESYSPATH,&p))) {
            if(fs::is_regular_file(fs::path(p)/title)) {
                systemConfig["paths"]["gameDir"]=utf(p);
                dirty=true;
                status="Game folder selected";
            } else status="Game executable not found";
            CoTaskMemFree(p);
        }
        item->Release();
    }
    dialog->Release();
}
static string trim(string s) {
    auto start=s.find_first_not_of(" \t\r");
    return start==string::npos ? "" : s.substr(start,s.find_last_not_of(" \t\r")-start+1);
}
// Update only the selected picture keys. Keep F10 settings and comments intact.
static void applyPicture() {
    map<string,string> values;
    for(auto key:{"display_mode","frame_rate","upscaler","upscaler_mode","frame_generation","frame_generator","motion_blur","vignette","upscaler_sharpener","upscaler_sharpening"}) {
        string v=profile.at(key);
        if(v.find_first_of("\r\n")!=string::npos) throw runtime_error("Invalid picture setting");
        values[key]=v;
    }
    ifstream f(settings(),ios::binary);
    if(!f) throw runtime_error("Cannot read settings.ini");
    string line,result;
    bool picture=false,seen=false;
    auto append=[&]{for(const auto& [k,v]:values) result+=k+" = "+v+"\r\n"; values.clear();};
    while(getline(f,line)) {
        if(line.starts_with("\xef\xbb\xbf")) line.erase(0,3);
        auto t=trim(line);
        if(t.starts_with("[")) {
            if(picture) append();
            picture=t=="[picture]";
            seen|=picture;
        }
        auto pos=line.find('=');
        auto key=trim(line.substr(0,pos));
        if(picture && pos!=string::npos && values.contains(key)) {
            line=key+" = "+values.at(key)+"\r";
            values.erase(key);
        }
        result+=line+"\n";
    }
    if(f.bad()) throw runtime_error("Cannot read graphics settings");
    f.close();
    if(!seen) result+="[picture]\r\n";
    append();
    writeFileSafe(settings(),result);
}
static void env(const wchar_t* k,const wstring& value) {
    if(!SetEnvironmentVariableW(k,value.c_str())) throw runtime_error("Cannot set runtime options");
}
static wstring command() {
    return L"\""+runtime().wstring()+L"\" run \""+(gameDir()/title).wstring()+L"\" --execute --console "+pathOf(profile.at("console")).wstring();
}
static void startRuntime(HWND hwnd,bool shaders) {
    if(game || gameRunning()) throw runtime_error("Already running");
    if(gameDir().empty() || !fs::is_regular_file(gameDir()/title) || !fs::is_regular_file(runtime()) || !fs::is_regular_file(config/"bindings.ini") || !fs::is_directory(root/"bin/shader-replace")) throw runtime_error("Check game and runtime paths");
    if(!shaders) save();
    env(L"MORFIN_GAME_DIR",gameDir());
    env(L"MORFIN_DATA_DIR",root/"data");
    env(L"MORFIN_CACHE_DIR",root/"cache");
    if(!shaders){
        env(L"MORFIN_MNK_BINDINGS",config/"bindings.ini");
        env(L"MORFIN_SHADER_REPLACE",root/"bin/shader-replace");
        env(L"MORFIN_DLSS_PATH",root/"bin/dlss");
        env(L"MORFIN_STREAMLINE_DIR",root/"bin/streamline");
        env(L"MORFIN_MUSIC_DIR",root/"radios");
        env(L"MORFIN_NATIVE_SUBTITLES",root/"subtitles/native");
        env(L"MORFIN_LANGUAGE",L"tr");
        env(L"MORFIN_RESOLUTION",pathOf(profile.at("resolution")));
        env(L"MORFIN_PERF_OVERLAY",profile.value("overlay",true)?L"simple":L"off");
        SetEnvironmentVariableW(L"MORFIN_D3D12_DRED",profile.value("diagnostics",false)?L"1":nullptr);
        env(L"MORFIN_RT",L"hardware");
        env(L"MORFIN_NO_MODS",L"1");
        env(L"NO_COLOR",L"1");
        env(L"MORFIN_LOG",L"warn,morfin=info,morfin_gpu::host=info,morfin_gpu::dlss=info,morfin_gpu::dlssfg=info,morfin_gpu::nvprofile=info,morfin_game::prompts=info");
        Json rpc=Json::object();
        if(fs::exists(config/"presence.local.json")) rpc=readJson(config/"presence.local.json");
        auto id=rpc.value("application_id","1542936209540784188");
        if(id.find_first_not_of("0123456789")!=string::npos) throw runtime_error("Invalid public application ID");
        env(L"LUCVIA_DISCORD_APP_ID",pathOf(id));
        env(L"LUCVIA_DISCORD_DETAILS",pathOf(rpc.value("details","In Leonida")));
        env(L"LUCVIA_DISCORD_ASSET",pathOf(rpc.value("artwork","")));
        applyPicture();
    } else {
        env(L"MORFIN_SHADER_REPLACE",root/"bin/shader-replace");
        env(L"MORFIN_RT",L"hardware");
        env(L"NO_COLOR",L"1");
    }
    SYSTEMTIME t; GetLocalTime(&t);
    wchar_t name[100];
    swprintf_s(name,L"%ls-%04u%02u%02u-%02u%02u%02u-%03u",shaders?L"shaders":L"play",t.wYear,t.wMonth,t.wDay,t.wHour,t.wMinute,t.wSecond,t.wMilliseconds);
    auto dir=gameDir().wstring();
    if(dir.ends_with(L"\\")) dir+=L".";
    auto cmd=shaders?L"\""+runtime().wstring()+L"\" prepare-shaders --prepare-mode full \""+dir+L"\"":command();
    SECURITY_ATTRIBUTES sa{sizeof(sa),nullptr,TRUE};
    STARTUPINFOW si{sizeof(si)};
    PROCESS_INFORMATION pi{};
    auto log=[&](const wchar_t* ext){return CreateFileW((logs/(wstring(name)+ext)).c_str(),GENERIC_WRITE,FILE_SHARE_READ,&sa,CREATE_NEW,FILE_ATTRIBUTE_NORMAL,nullptr);};
    si.dwFlags=STARTF_USESTDHANDLES;
    si.hStdInput=CreateFileW(L"NUL",GENERIC_READ,FILE_SHARE_READ|FILE_SHARE_WRITE,&sa,OPEN_EXISTING,0,nullptr);
    si.hStdOutput=log(L".log");
    si.hStdError=log(L".err.log");
    bool ok=si.hStdInput!=INVALID_HANDLE_VALUE && si.hStdOutput!=INVALID_HANDLE_VALUE && si.hStdError!=INVALID_HANDLE_VALUE &&
        CreateProcessW(runtime().c_str(),cmd.data(),nullptr,nullptr,TRUE,CREATE_NO_WINDOW,nullptr,(root/"bin").c_str(),&si,&pi);
    for(auto h:{si.hStdInput,si.hStdOutput,si.hStdError}) if(h!=INVALID_HANDLE_VALUE) CloseHandle(h);
    if(!ok) throw runtime_error("Launch failed   Check the log folder");
    CloseHandle(pi.hThread);
    game=pi.hProcess;
    preparing=shaders;
    running=true;
    if(shaders){
        job={};
        job.output=logs/(wstring(name)+L".log");
        job.errors=logs/(wstring(name)+L".err.log");
        status=job.label();
        return;
    }
    stopPresence();
    status="Game running";
    if(profile.value("close_after_launch",true)) PostMessageW(hwnd,WM_CLOSE,0,0);
}

void launch(HWND hwnd){startRuntime(hwnd,false);}
static const ImU32 ink=IM_COL32(249,249,249,255), muted=IM_COL32(160,160,160,255),
    accent=IM_COL32(242,242,242,255), line=IM_COL32(255,255,255,34),
    panel=IM_COL32(16,16,16,255), bg=IM_COL32(0,0,0,255), activeBg=IM_COL32(36,36,36,255);
static ImVec2 originPx{};
static ImVec2 uiExtent(float x,float y){return {x*scale,y*scale};}
static ImVec2 pt(float x,float y){return {originPx.x+x*scale,originPx.y+y*scale};}
static void at(float x,float y){ui::SetCursorScreenPos(pt(x,y));}
static void box(float x,float y,float w,float h,ImU32 c,float r=0){
    ui::GetWindowDrawList()->AddRectFilled(pt(x,y),pt(x+w,y+h),c,r*scale);
}
static ImFont* introFont=nullptr;
static void text(float x,float y,const string& s,ImU32 c=ink,ImFont* font=nullptr,float size=16){
    ui::GetWindowDrawList()->AddText(font?font:bodyFont,roundf((size+1)*scale),{roundf(pt(x,y).x),roundf(pt(x,y).y)},c,s.c_str());
}
#include <wincodec.h>
#include <wrl/client.h>
#pragma comment(lib,"windowscodecs.lib")


#include <cmath>
#include <array>
#include <xaudio2.h>
#pragma comment(lib,"xaudio2.lib")
enum class Cue { Hover, Select, Intro };
struct InterfaceAudio {
    Microsoft::WRL::ComPtr<IXAudio2> mixer;
    IXAudio2MasteringVoice* output=nullptr;
    struct Sound { vector<unsigned char> data; IXAudio2SourceVoice* voice=nullptr; };
    array<Sound,3> sounds;
    void init(){
        if(FAILED(XAudio2Create(&mixer))||FAILED(mixer->CreateMasteringVoice(&output))) return;
        WAVEFORMATEX fmt{WAVE_FORMAT_PCM,1,44100,88200,2,16,0};
        int i=0;
        for(auto name:{"hover.wav","select.wav","arrival.wav"}){
            auto& s=sounds[i++];
            ifstream f(root/"music"/name,ios::binary);
            if(!f) continue;
            f.seekg(0,ios::end);
            auto n=f.tellg();
            if(n<=44 || n>2000000) continue;
            f.seekg(0);
            unsigned char header[44];
            if(!f.read((char*)header,44)||memcmp(header,"RIFF",4)||memcmp(header+36,"data",4)) continue;
            s.data.resize(size_t(n)-44);
            if(f.read((char*)s.data.data(),s.data.size())) mixer->CreateSourceVoice(&s.voice,&fmt);
        }
    }
    void stop(Cue cue){
        if(auto v=sounds[int(cue)].voice){v->Stop();v->FlushSourceBuffers();}
    }
    void play(Cue cue){
        auto& sound=sounds[int(cue)];
        if(!sound.voice)return;
        stop(cue);
        XAUDIO2_BUFFER buf{};
        buf.AudioBytes=UINT32(sound.data.size());
        buf.pAudioData=sound.data.data();
        buf.Flags=XAUDIO2_END_OF_STREAM;
        sound.voice->SubmitSourceBuffer(&buf);
        sound.voice->Start();
    }
    void close(){
        for(auto& sound:sounds)if(sound.voice){sound.voice->DestroyVoice();sound.voice=nullptr;}
        if(output){output->DestroyVoice();output=nullptr;}
        mixer.Reset();
    }
} effects;
void closeAudio(){effects.close();}
static void feedback(Cue cue=Cue::Select,bool preview=false){
    if(preview||profile.value("ui_sound_enabled",true)) effects.play(cue);
}
static ImGuiID hoveredNow=0;
static void hoverSound(){
    if(ui::IsItemHovered() && !ui::IsMouseDown(0)) hoveredNow=ui::GetItemID();
}
static void endHover(bool enabled){
    static ImGuiID last=0;
    static double previous=-1;
    if(enabled && hoveredNow && hoveredNow!=last && ui::GetTime()-previous>.065 &&
       (ui::GetIO().MouseDelta.x || ui::GetIO().MouseDelta.y)){
        feedback(Cue::Hover);
        previous=ui::GetTime();
    }
    last=hoveredNow;
    hoveredNow=0;
}
static float progress(double since,float seconds){
    float t=clamp(float(ui::GetTime()-since)/seconds,0.f,1.f);
    return t*t*(3.f-2.f*t);
}
static void animateVertices(ImDrawList* draw,int start,float dx,float dy,float opacity){
    for(int i=start;i<draw->VtxBuffer.Size;i++){
        auto& v=draw->VtxBuffer[i];
        v.pos.x+=dx*scale; v.pos.y+=dy*scale;
        v.col=(v.col&0xffffffu)|(ImU32((v.col>>24)*opacity)<<24);
    }
}
static float smooth(ImGuiID id,float target,float speed=16.f) {
    auto storage=ui::GetStateStorage();
    float v=storage->GetFloat(id,0);
    v+=(target-v)*(1-expf(-speed*ui::GetIO().DeltaTime));
    storage->SetFloat(id,v);
    return v;
}
static ImU32 blend(ImU32 a,ImU32 b,float v){
    auto x=ui::ColorConvertU32ToFloat4(a),y=ui::ColorConvertU32ToFloat4(b);
    return ui::ColorConvertFloat4ToU32({x.x+(y.x-x.x)*v,x.y+(y.y-x.y)*v,x.z+(y.z-x.z)*v,x.w+(y.w-x.w)*v});
}
static bool hitArea(float x,float y,float w,float h,const char* id) {
    at(x,y);
    bool pressed=ui::InvisibleButton(id,uiExtent(w,h),ImGuiButtonFlags_EnableNav);
    hoverSound();
    if(ui::IsItemHovered()) ui::SetMouseCursor(ImGuiMouseCursor_Hand);

    return pressed;
}
static bool btn(float x,float y,float w,const char* s,bool primary=false,bool previewSound=false){
    at(x,y);
    ui::PushID("action"); ui::PushID(s);
    float h=smooth(ui::GetID("##hover"),ui::IsMouseHoveringRect(pt(x,y),pt(x+w,y+34))?1.f:0.f);
    ImU32 fill=primary?blend(accent,ink,h*.5f):blend(IM_COL32(255,255,255,37),IM_COL32(255,255,255,84),h);
    ui::PushStyleColor(ImGuiCol_Button,fill);
    ui::PushStyleColor(ImGuiCol_Text,primary?bg:ink);
    ui::PushStyleColor(ImGuiCol_ButtonHovered,fill);
    ui::PushStyleColor(ImGuiCol_ButtonActive,primary?IM_COL32(185,185,185,255):activeBg);
    bool hit=ui::Button(s,uiExtent(w,34));
    hoverSound();
    ui::PopStyleColor(4); ui::PopID();
    ui::PopID();
    if(hit && !previewSound) feedback();
    return hit;
}
static int demoFrame=-1;
static bool beginChoice(float x,float y,float w,int count,bool preview=false){
    auto d=ui::GetWindowDrawList();
    bool pressed=hitArea(x,y,w,36,"##choice");
    bool hot=ui::IsItemHovered()||ui::IsItemFocused();
    if(pressed||preview) ui::OpenPopup("##options");
    bool open=ui::IsPopupOpen("##options");
    float focus=smooth(ui::GetID("##focus"),open?1.f:hot?.55f:0.f);
    box(x,y,w,36,blend(IM_COL32(11,11,11,250),IM_COL32(20,20,20,255),focus),9);
    d->AddRect(pt(x,y),pt(x+w,y+36),blend(IM_COL32(255,255,255,34),IM_COL32(198,198,198,174),focus),9*scale);
    float turn=smooth(ui::GetID("##turn"),open?1.f:0.f);
    float cx=x+w-21,cy=y+18,angle=3.141593f*turn;
    auto tip=[&](float a,float b){return pt(cx+a*cosf(angle)-b*sinf(angle),cy+a*sinf(angle)+b*cosf(angle));};
    ImVec2 chevron[]={tip(-5,-2),tip(0,2.5f),tip(5,-2)};
    d->AddPolyline(chevron,3,blend(muted,accent,focus),0,1.6f*scale);
    if(!open)return false;
    float h=10+38*min(6,max(count,1));
    ui::SetNextWindowPos(pt(x,y+h+42<694?y+42:y-h-6));
    ui::SetNextWindowSize(uiExtent(w,h));
    ui::PushStyleVar(ImGuiStyleVar_WindowPadding,uiExtent(6,6));
    ui::PushStyleVar(ImGuiStyleVar_ItemSpacing,uiExtent(0,2));
    ui::PushStyleVar(ImGuiStyleVar_PopupRounding,11*scale);
    ui::PushStyleColor(ImGuiCol_PopupBg,IM_COL32(13,13,13,255));
    ui::PushStyleColor(ImGuiCol_Border,IM_COL32(198,198,198,70));
    bool visible=ui::BeginPopup("##options",ImGuiWindowFlags_NoMove|ImGuiWindowFlags_NoSavedSettings);
    ui::PopStyleColor(2);
    ui::PopStyleVar(3);
    if(visible){
        if(ui::IsWindowAppearing() && demoFrame<0)feedback();
        ui::PushStyleVar(ImGuiStyleVar_ItemSpacing,uiExtent(0,2));
    }
    return visible;
}
static bool option(const char* name,bool current){
    auto a=ui::GetCursorScreenPos();
    float w=ui::GetContentRegionAvail().x;
    ui::PushID(name);
    bool pressed=ui::InvisibleButton("##entry",{w,36*scale},ImGuiButtonFlags_EnableNav);
    hoverSound();
    bool hot=ui::IsItemHovered()||ui::IsItemFocused();
    if(hot)ui::SetMouseCursor(ImGuiMouseCursor_Hand);
    float k=smooth(ui::GetID("##glow"),hot?1.f:0.f);
    auto d=ui::GetWindowDrawList();
    auto loc=[&](float x,float y){return ImVec2(a.x+x*scale,a.y+y*scale);};
    d->AddRectFilled(a,loc(w/scale,36),blend(current?IM_COL32(212,212,212,36):IM_COL32(255,255,255,0),
        current?IM_COL32(212,212,212,58):IM_COL32(255,255,255,22),k),7*scale);
    d->PushClipRect(a,loc(w/scale-31,36),true);
    d->AddText(current?bold:bodyFont,18*scale,loc(10+2*k,9),current?accent:ink,name);
    d->PopClipRect();
    if(current){
        float x=w/scale-18;
        ImVec2 tick[]={loc(x-6,18),loc(x-2,22),loc(x+6,14)};
        d->AddPolyline(tick,3,accent,0,1.8f*scale);
        ui::SetItemDefaultFocus();
    }
    if(pressed)ui::CloseCurrentPopup();
    ui::PopID();
    return pressed;
}
static void endChoice(){
    ui::PopStyleVar();
    ui::EndPopup();
}
static void row(int y,const char* key,const char* title,const char* hint,initializer_list<pair<const char*,const char*>> choices) {
    text(306,y,title,ink,bold,19); text(306,y+25,hint,muted,bodyFont,16);
    auto value=profile.at(key).get<string>();
    string label=value;
    for(auto [v,name]:choices) if(value==v) label=name;
    static map<string,pair<string,double>> changes;
    auto& change=changes[key];
    float mix=change.first.empty()?1:progress(change.second,.17f);
    ui::PushID(key);
    bool opened=beginChoice(740,y+3,256,int(choices.size()),demoFrame==882 && string(key)=="console");
    if(opened) {
        if(demoFrame==970)ui::CloseCurrentPopup();
        if(ui::IsWindowAppearing())ui::GetStateStorage()->SetFloat(ui::GetID("##reveal"),0);
        float reveal=smooth(ui::GetID("##reveal"),1.f,17.f);
        auto list=ui::GetWindowDrawList();
        int start=list->VtxBuffer.Size;
        for(auto [v,name]:choices) {
            bool selected=option(name,value==v);
            hoverSound();
            if(!selected) continue;
            feedback();
            if(value!=v){change={label,ui::GetTime()};profile[key]=v;dirty=true;}
        }
        animateVertices(list,start,0,-9*(1-reveal),.23f+.77f*reveal);
        endChoice();
    }
    auto d=ui::GetWindowDrawList();
    d->PushClipRect(pt(741,y+4),pt(960,y+37),true);
    if(mix<1) text(752,y+10-17*mix,change.first,IM_COL32(243,243,243,int(255*(1-mix))),bodyFont,18);
    text(752,y+10+17*(1-mix),label,IM_COL32(247,247,247,int(255*mix)),bodyFont,18);
    d->PopClipRect();
    if(mix<1) box(747,y+37,240*mix,2,IM_COL32(242,242,242,int(255*(1-mix))));
    ui::PopID();
    box(306,y+53,690,1,line);
}
static void toggle(int y,const char* key,const char* title,const char* hint) {
    text(306,y,title,ink,bold,19); text(306,y+25,hint,muted,bodyFont,16);
    bool v=profile.value(key,false);
    at(937,y+5);ui::PushID(key);
    auto id=ui::GetID("##position");
    float old=ui::GetStateStorage()->GetFloat(id,v?1.f:0.f);
    if(ui::InvisibleButton("##enabled",uiExtent(58,34),ImGuiButtonFlags_EnableNav)){
        v=!v;profile[key]=v; dirty=true; feedback();
    }
    hoverSound();
    if(ui::IsItemHovered())ui::SetMouseCursor(ImGuiMouseCursor_Hand);
    float k=old+((v?1.f:0.f)-old)*(1-expf(-ui::GetIO().DeltaTime*19));
    ui::GetStateStorage()->SetFloat(id,k);
    box(939,y+9,54,26,blend(IM_COL32(50,50,50,255),accent,k),13);
    ui::GetWindowDrawList()->AddCircleFilled(pt(952+28*k,y+22),scale*(ui::IsItemHovered()?10:9),blend(ink,bg,k));
    ui::PopID();box(306,y+53,690,1,line);
}
static string compactPath(fs::path path) {
    auto name=utf(path.make_preferred());
    auto fits=[](const string& v){
        return bodyFont->CalcTextSizeA(17*scale,FLT_MAX,0,v.c_str()).x<=550*scale;
    };
    if(fits(name)) return name;
    auto tail=path.filename();
    for(auto dir=path.parent_path();!dir.empty() && dir!=dir.root_path();dir=dir.parent_path()){
        auto next=dir.filename()/tail;
        if(!fits(utf(path.root_path()/"..."/next))) break;
        tail=next;
    }
    return utf(path.root_path()/"..."/tail);
}
static void fileRow(int y,const char* title,const fs::path& path) {
    text(306,y,title,ink,bodyFont);
    auto draw=ui::GetWindowDrawList();
    draw->PushClipRect(pt(306,y+19),pt(863,y+46),true);
    text(306,y+23,compactPath(path),muted,nullptr,16);
    draw->PopClipRect();
    if(ui::IsMouseHoveringRect(pt(306,y+18),pt(863,y+46))) ui::SetTooltip("%s",utf(path).c_str());
    ui::PushID(y);
    if(btn(890,y+3,106,"Open")) openPath(path);
    ui::PopID();
    box(306,y+53,690,1,line);
}
static bool ready;
static void refreshPaths() {
    ready=fs::is_regular_file(runtime()) && !gameDir().empty() && fs::is_regular_file(gameDir()/title)
        && fs::is_regular_file(config/"bindings.ini") && fs::is_directory(root/"bin/shader-replace");
}
static void refresh(){
    refreshPaths();
    running=game!=nullptr || gameRunning();
}
static bool hasCache(){
    std::error_code ec;
    for(fs::directory_iterator it(root/"cache/shaders",ec),end; !ec && it!=end;it.increment(ec)){
        if(it->path().filename().wstring().size()!=2) continue;
        fs::directory_iterator bucket(it->path(),ec);
        if(!ec && bucket!=end)return true;
    }
    return false;
}
void pollLauncher(HWND window){
    static ULONGLONG next=0;
    auto now=GetTickCount64();
    if(now<next)return;
    next=now+1000;
    // The child handle gives us immediate state. External process enumeration
    // is only needed occasionally, and startRuntime checks again on demand.
    static ULONGLONG nextScan=0;
    static future<bool> scan;
    if(scan.valid() && scan.wait_for(chrono::seconds(0))==future_status::ready){
        bool external=scan.get();
        if(!game) running=external;
    }
    if(!game && !scan.valid() && now>=nextScan){
        refreshPaths();
        scan=std::async(std::launch::async,gameRunning);
        nextScan=now+5000;
    }
    if(game){
        bool exited=WaitForSingleObject(game,0)==WAIT_OBJECT_0;
        if(preparing) job.poll(exited);
        if(exited){
            DWORD code=0; GetExitCodeProcess(game,&code);
            CloseHandle(game); game=nullptr;
            status=preparing?job.result(code):(code?"Game exited. Check session logs":"Session ended");
            if(preparing)cacheMissing=!hasCache();
            preparing=false;
            refresh();
            if(IsIconic(window)) ShowWindow(window,SW_RESTORE);
        }
    }
    string state=preparing?job.label():running?"":page==5?"Main menu":string("Settings  /  ")+tabs[page];
    presence.update(state,presenceId,logs/"launcher-rpc.log");
}
void setup(float dpi) {
    scale=dpi;
    wchar_t exe[32768];
    GetModuleFileNameW(nullptr,exe,32768);
    root=fs::path(exe).parent_path();
    config=root/"config";
    logs=fs::temp_directory_path()/"Morfin/logs";
    fs::create_directories(logs);
    // Releases ship immutable defaults. Never replace user files on upgrade.
    auto defaults=root/"bin/defaults";
    if(fs::is_directory(defaults)){
        fs::create_directories(config/"profiles");
        fs::create_directories(settings().parent_path());
        fs::create_directories(root/"radios");
        for(auto [name,path]:vector<pair<string,fs::path>>{
            {"Morvay.json",fileFor("Morvay")},{"bindings.ini",config/"bindings.ini"},
            {"settings.ini",settings()},{"launcher-config.json",config/"launcher-config.json"}})
            if(!fs::exists(path)) fs::copy_file(defaults/name,path,fs::copy_options::skip_existing);
    }
    systemConfig=readJson(config/"launcher-config.json");
    for(auto& entry:fs::directory_iterator(config/"profiles"))
        if(entry.path().extension()==".json") names.push_back(utf(entry.path().stem()));
    sort(names.begin(),names.end());
    selectProfile(systemConfig.value("profile","Morvay"));
    refresh();
    cacheMissing=!hasCache();
    if(fs::exists(config/"presence.local.json")) {
        auto rpc=readJson(config/"presence.local.json");
        auto id=rpc.value("launcher_application_id",presenceId);
        if(id.size()>=17 && id.size()<=20 && id.find_first_not_of("0123456789")==string::npos)presenceId=id;
    }
    effects.init();
    auto& io=ui::GetIO();
    wchar_t windir[MAX_PATH]; GetWindowsDirectoryW(windir,MAX_PATH);
    auto load=[&](const char* name,float size){
        auto path=root/"bin/skin"/name;
        if(!fs::exists(path)) path=fs::path(windir)/"Fonts"/name;
        ImFontConfig cfg;
        cfg.OversampleH=3; cfg.OversampleV=2; cfg.RasterizerMultiply=1.08f;
        return fs::exists(path)?io.Fonts->AddFontFromFileTTF(utf(path).c_str(),size*dpi,&cfg):nullptr;
    };
    io.Fonts->TexMinWidth=2048;
    io.Fonts->TexMinHeight=2048;
    io.Fonts->TexDesiredFormat=ImTextureFormat_RGBA32;
    introFont=load("segoeuil.ttf",34);
    bodyFont=load("MonaText.ttf",18);
    if(!bodyFont) bodyFont=load("segoeui.ttf",19);
    if(!bodyFont) bodyFont=io.Fonts->AddFontDefault();


    if(!introFont) introFont=bodyFont;
    bold=load("MonaTitle.ttf",18);
    if(!bold) bold=load("seguisb.ttf",19);
    if(!bold) bold=bodyFont;
    playFont=load("Oswald.ttf",58);
    if(!playFont) playFont=bold;
    mono=load("consola.ttf",14);
    icons=load("segmdl2.ttf",18);
    io.FontDefault=bodyFont;
    auto& s=ui::GetStyle();
    s.FrameRounding=6; s.PopupRounding=8; s.ScrollbarSize=8;
    s.WindowBorderSize=0; s.WindowPadding={0,0}; s.FramePadding={11,8}; s.ItemSpacing={8,8};
    s.ScaleAllSizes(dpi);
    auto color=[&](ImGuiCol i,ImU32 c){s.Colors[i]=ui::ColorConvertU32ToFloat4(c);};
    for(int i=0;i<ImGuiCol_COUNT;i++){auto& c=s.Colors[i];c.x=c.y=c.z=(c.x+c.y+c.z)/3.f;}
    color(ImGuiCol_Text,ink);color(ImGuiCol_WindowBg,bg);color(ImGuiCol_PopupBg,panel);
    color(ImGuiCol_Border,line);color(ImGuiCol_FrameBg,IM_COL32(75,75,75,53));
    color(ImGuiCol_CheckMark,accent);color(ImGuiCol_Header,activeBg);
    for(auto i:{ImGuiCol_HeaderHovered,ImGuiCol_HeaderActive,ImGuiCol_FrameBgHovered,ImGuiCol_FrameBgActive,ImGuiCol_Button,ImGuiCol_ButtonHovered,ImGuiCol_ButtonActive})
        color(i,IM_COL32(39,39,39,255));
}
float introTime=-1;
void introLabels(){
    auto draw=ui::GetForegroundDrawList();
    auto fade=[](float x){float k=clamp(x,0.f,1.f);return k*k*(3-2*k);};
    float alpha=.76f*(1-fade((introTime-5.32f)/.64f));
    float center=ui::GetIO().DisplaySize.x*.5f;
    auto run=[&](const char* label,ImFont* font,float size,float gap,float y,float start,float interval){
        float span=-gap;
        for(const char* p=label;*p;p++)
            span+=font->CalcTextSizeA(size*scale,FLT_MAX,0,p,p+1).x/scale+gap;
        float x=center-.5f*span*scale;
        for(const char* p=label;*p;p++){
            float k=fade((introTime-start-(p-label)*interval)/.32f);
            draw->AddText(font,size*scale,{roundf(x),roundf(originPx.y+(y+9*(1-k))*scale)},
                IM_COL32(237,237,237,int(255*k*alpha)),p,p+1);
            x+=font->CalcTextSizeA(size*scale,FLT_MAX,0,p,p+1).x+gap*scale;
        }
    };
    if(introTime<5.98f){
        run("github.com/xmorvay/Morfin",bodyFont,15,1,505,2.91f,.014f);
        return;
    }
    const float dt=introTime-6.12f;
    alpha=(.085f+.51f*fade((dt-1.43f)/3.1f))*(1-fade((introTime-10.47f)/.57f));
    run("MORFIN",introFont,43,12,407,6.26f,.055f);
    alpha=.275f*fade(dt/.29f)*(1-fade((introTime-10.22f)/.34f));
    run("Preparing environment...",bodyFont,16,.29f,517,6.12f,0);
    // Stagger entry and exit. Each dot coasts across the top of its orbit.
    for(int i=0;i<5;i++){
        float age=dt-.134f*i;
        float phase=age*3.76f;
        float angle=phase+.64f*sinf(phase)+1.57f;
        ImVec2 at(center+17*scale*cosf(angle),originPx.y+(592+17*sinf(angle))*scale);
        float radius=(1.98f-i*.07f)*scale;
        int opacity=int(139*fade(age/.16f)*(1-fade((age-3.49f)/.25f)));
        draw->AddCircleFilled(at,radius*1.6f,IM_COL32(238,238,238,opacity/5));
        draw->AddCircleFilled(at,radius,IM_COL32(248,248,248,opacity));
    }
}

static void pointerFx(HWND window) {
    auto& io=ui::GetIO();
    auto p=io.MousePos;
    static ImVec2 lag{};
    static bool visible=false;
    static double burst=-1;
    static ImVec2 origin;
    if(!ui::IsMousePosValid() || GetForegroundWindow()!=window || p.x<0 || p.y<32*scale ||
       p.x>=io.DisplaySize.x || p.y>=io.DisplaySize.y) {visible=false;return;}
    ui::SetMouseCursor(ImGuiMouseCursor_None);
    if(!visible){lag=p;visible=true;}
    float f=1-expf(-io.DeltaTime*32);
    lag.x+=(p.x-lag.x)*f; lag.y+=(p.y-lag.y)*f;
    auto d=ui::GetForegroundDrawList();
    if(ui::IsMouseClicked(0)){burst=ui::GetTime();origin=p;}
    float b=progress(burst,.26f);
    if(b<1)d->AddCircle(origin,(3+b*15)*scale,IM_COL32(227,227,227,int(170*(1-b))),28,scale);
    for(int i=0;i<8;i++){
        float k=i/8.f;
        d->AddCircleFilled({p.x+(lag.x-p.x)*k,p.y+(lag.y-p.y)*k},scale*(3-k*2),IM_COL32(208,208,208,int(69*(1-k))));
    }
    d->AddCircleFilled(p,4*scale,IM_COL32(9,9,9,190));
    d->AddCircleFilled(p,2.65f*scale,IM_COL32_WHITE);
}

void desktop(HWND window,int testPage) {
    auto screen=ui::GetIO().DisplaySize;
    scale=min(screen.x/1201.f,screen.y/700.f)*.88f;
    originPx={roundf((screen.x-1201*scale)*.5f),roundf((screen.y-700*scale)*.5f)};
    static double began=ui::GetTime();
    static bool skipped=false;
    static float revealAt=10.78f;
    float intro=testPage>=13?(testPage-13)/3.f+1.f/6.f:testPage>=0?12.f:float(ui::GetTime()-began);
    if(testPage>=1000){
        intro=(testPage-1000)/60.f;
        ui::GetIO().ConfigFlags |= ImGuiConfigFlags_NoMouse | ImGuiConfigFlags_NoKeyboard;
    }
    bool skipNow=false;
    if(testPage<0 && !skipped && intro<11.22f){
        if(ui::GetFrameCount()==1)feedback(Cue::Intro);
        if(ui::IsKeyPressed(ImGuiKey_Escape)||ui::IsKeyPressed(ImGuiKey_Space)){
            skipNow=skipped=true;
            revealAt=intro;
            effects.stop(Cue::Intro);
        }
    }
    if(testPage>=13) page=5;
    if(testPage>=0 && testPage<8) {
        page=testPage<6?(testPage+5)%6:testPage;
        ui::GetIO().ConfigFlags |= ImGuiConfigFlags_NoMouse | ImGuiConfigFlags_NoKeyboard;
    }
    if(testPage==0 && ui::GetFrameCount()==1){
        Preparation sample;
        sample.parse("containers   scanning for shaders (files scanned: 10, unique shaders: 12, processed: 4)");
        if(sample.found!=12 || sample.done!=4 || sample.total) throw runtime_error("Scan progress");
        sample.parse("PROGRESS 30363/103631");
        if(sample.label()!="Compiling shaders  30363/103631") throw runtime_error("Compile progress");
        sample.parse("prepared     103630/103631 shaders");
        if(sample.result(0).find("See build logs")==string::npos)throw runtime_error("Skipped shaders");
    }
    ui::SetNextWindowPos({0,0});ui::SetNextWindowSize(ui::GetIO().DisplaySize);
    ui::Begin("##desktop",nullptr,ImGuiWindowFlags_NoDecoration|ImGuiWindowFlags_NoMove|ImGuiWindowFlags_NoSavedSettings|ImGuiWindowFlags_NoScrollWithMouse);
    bool introActive=skipNow || (!skipped && intro<11.22f);
    introTime=introActive&&!skipped?intro:-1;
    if(introActive) ui::BeginDisabled();
    if(testPage>=3000) introTime=-1-(testPage-3000)/60.f;
    auto draw=ui::GetWindowDrawList();

    static int pending=-1,source=5;
    static double started=-2;
    static float shade=0;
    demoFrame=testPage>=1000 && testPage<3000?testPage-1000:-1;
    if(testPage>=13){
        pending=-1;source=5;started=-2;shade=0;
        // Capture the real settings UI without changing saved values or sending input.
        if(demoFrame>=840 && demoFrame<1000){
            page=0;
            float elapsed=min(demoFrame-840,1000-demoFrame)/60.f;
            shade=1-expf(-elapsed*16);
            if(demoFrame<857)started=ui::GetTime()-elapsed;
        }
    }
    if(testPage>=0 && testPage<8){pending=-1;source=page;started=-2;shade=page==5?0.f:1.f;}
    // Sample a settings transition without sending input to the desktop.
    if(testPage==8){source=page;pending=1;started=ui::GetTime();}
    if(testPage==9) started=ui::GetTime()-.06;
    if(testPage==10) started=ui::GetTime()-.13;
    if(testPage==11) started=ui::GetTime()-.15;
    if(testPage==12) started=ui::GetTime()-.32;
    if(testPage==12 && (pending!=-1 || page!=1)) throw runtime_error("Transition did not finish");
    if(pending>=0 && ui::GetTime()-started>=.125){
        page=pending;pending=-1;started=ui::GetTime();
    }
    const bool home=page==5;
    float target=(pending>=0?pending:page)==5?0.f:1.f;
    shade+=(target-shade)*(1-expf(-ui::GetIO().DeltaTime*11));
    auto navigate=[&](int dest){
        if(dest==page || pending>=0)return;
        source=page;pending=dest;started=ui::GetTime();
        feedback();
    };
    if(home && (introTime<0 || introTime>10.78f))
        drawBackdrop(draw,max(0.f,intro-revealAt));
    draw->AddRectFilled({0,0},screen,IM_COL32(0,0,0,home?int(255*shade):255));
    const auto contentOrigin=originPx;
    originPx={screen.x-1201*scale,0};
    for(int i=0;i<2;i++){
        float x=1101+i*50;
        if(hitArea(x,0,50,32,i?"Close":"Minimize") && testPage<0) {
            feedback();
            if(i) PostMessageW(window,WM_CLOSE,0,0); else ShowWindow(window,SW_MINIMIZE);
        }
        if(ui::IsItemHovered()) box(x,0,50,32,i?IM_COL32(55,55,55,230):line);
        text(x+19,9,i?"\uE8BB":"\uE921",ink,icons,12);
    }
    originPx=contentOrigin;
    if(!home)originPx.y=roundf(-24*scale);
    int start=draw->VtxBuffer.Size;
    auto finish=[&]{
        bool exit=pending>=0;
        float amount=exit?progress(started,.125f):powf(1-clamp(float(ui::GetTime()-started)/.32f,0.f,1.f),3.f);
        if(amount>0){
            bool major=home||(exit?pending:source)==5;
            float dir=(exit?pending>page:page>source)?1.f:-1.f;
            float move=amount*(exit?-1.f:1.f);
            animateVertices(draw,start,major?0:dir*move*24,major?move*19:0,1-amount);
        }
        if(introActive)ui::EndDisabled();
        endHover(!introActive && testPage<0);
        if(testPage<0) pointerFx(window);
        ui::End();
    };
    auto link=[&](float x,float y,float width,const char* label,bool selected=false){
        bool pressed=hitArea(x,y,width,33,label);
        bool hot=ui::IsItemHovered()||ui::IsItemFocused();
        float v=smooth(ui::GetID(label)^0x2ad6u,hot?1.f:0.f);
        if(selected && y!=540){
            static float cursor=y;
            cursor=testPage>=0?y:cursor+(y-cursor)*(1-expf(-ui::GetIO().DeltaTime*17));
            box(x-14,cursor+10,3,15,accent,2);
        }
        text(x+roundf(4*v),y+4,label,selected?ink:blend(muted,ink,v),selected?bold:bodyFont,20);
        return pressed;
    };
    string state=preparing?job.label():running?"Game running":!status.empty()?status:!ready?"Check file locations":dirty?"Unsaved changes":"Ready";
    try {
        if(home){
            draw->PushClipRect(pt(875,68),pt(1114,111),true);
            float width=bodyFont->CalcTextSizeA(20*scale,FLT_MAX,0,active.c_str()).x/scale;
            text(max(877.f,1108-width),75,active,ink,bodyFont,19);
            draw->PopClipRect();
            for(int i=0;i<4;i++){
                int dest=i==0?7:i==1?0:i==2?3:6;
                float y=48+i*55;
                if(hitArea(1123,y,49,49,tabs[dest])) navigate(dest);
                bool hot=ui::IsItemHovered()||ui::IsItemFocused();
                float glow=smooth(ui::GetID(tabs[dest])^0xac87u,hot?1.f:0.f);
                draw->AddCircleFilled(pt(1147,y+24),(18+6*glow)*scale,IM_COL32(242,242,242,int(44*glow)));
                if(i==0) draw->AddCircle(pt(1147,y+24),23*scale,hot?accent:muted,48,1.5f*scale);
                text(1136,y+13,i==0?"\uE77B":i==1?"\uE713":i==2?"\uE8DA":"\uE72C",blend(ink,accent,glow),icons,21);
                if(hot) ui::SetTooltip("%s",tabs[dest]);
                if(i==1) box(1135,y+54,24,1,line);
            }
            if(preparing || (cacheMissing && ready && !running)){
                if(btn(62,586,285,preparing?job.label().c_str():"Compile shaders"))navigate(6);
            }
            ui::BeginDisabled(running||preparing);
            bool pressed=hitArea(902,568,258,70,"Play");
            float glow=smooth(ui::GetID("##playGlow"),ui::IsItemHovered()?1.f:0.f);
            auto color=running||preparing?muted:blend(ink,accent,glow);
            const char* label=ready?"PLAY":"SETUP";
            float widthPx=playFont->CalcTextSizeA(65*scale,FLT_MAX,0,label).x;
            text(1031-widthPx/(2*scale),560-roundf(glow*4),label,color,playFont,64);
            ui::EndDisabled();
            if(pressed && testPage<0){if(ready){ feedback();::launch(window); }else navigate(3);}
            finish();
            return;
        }
        text(105,65,"Settings",ink,bold,23);
        ui::PushID("navigation");
        ImGuiID navRecompile=ui::GetID("Recompile");
        int pos=0;
        for(int i:{7,0,1,2,6,3,4}){
            if(link(115,170+pos++*36+(i==3||i==4?24:0),175,tabs[i],i==page)) navigate(i);
        }
        ui::PopID();
        box(115,507,66,1,line);
        if(link(115,540,94,"Done",true)||ui::IsKeyPressed(ImGuiKey_Escape)){
            if(dirty) save();
            navigate(5);
        }
        if((pending>=0?pending:source)!=5) start=draw->VtxBuffer.Size;
        const char* headings[]={"Game settings","Graphics settings","Keyboard and mouse","File locations","Diagnostics","","Recompile shaders","Launcher settings"};
        const char* subtitles[]={"Choose how the game opens","Adjust rendering and frame generation","Turkish Q keyboard layout","Manage the game folder and local files","Check installed components and session logs","","Prepare the shader cache before playing","Select a profile for your next session"};
        text(305,63,headings[page],ink,bold,27);
        text(306,106,subtitles[page],muted,bodyFont,17);
        box(306,144,690,1,line);
        if(page==6){
            text(306,169,"Shader cache",ink,bodyFont,23);
            text(306,208,"Morfin compiles missing shaders and reuses existing cache entries",ink,nullptr,17);
            text(306,233,"Full mode prepares compute and graphics pipelines where supported",muted,nullptr,16);
            ui::BeginDisabled(!ready||running||preparing);
            bool prepare=btn(306,278,188,preparing?"Compiling...":"Compile all",true);
            if(testPage>=0 && ui::GetItemID()==navRecompile)
                throw runtime_error("Recompile action conflicts with navigation");
            ui::EndDisabled();
            if(prepare && testPage<0) startRuntime(window,true);
            if(preparing){
                text(515,285,job.label(),accent,bodyFont,16);
                box(306,343,690,4,line,2);
                if(job.total)box(306,343,690.f*job.done/job.total,4,ink,2);
                else box(306+280*(1+sin(float(ui::GetTime())*2)),343,130,4,ink,2);
            }else box(306,343,690,1,line);
            fileRow(366,"Cache folder",root/"cache");
            fileRow(437,"Build logs",logs);
        } else if(page==7) {
            text(306,169,"Active profile",ink,bodyFont,23);
            ui::PushID("profiles");
            bool profileOpen=beginChoice(306,218,283,int(names.size()));
            if(profileOpen){
                for(auto& name:names){
                    bool selected=option(name.c_str(),name==active);
                    hoverSound();
                    if(!selected||name==active)continue;
                    if(dirty) save();
                    feedback(); selectProfile(name);dirty=true;status="Profile selected";
                }
                endChoice();
            }
            ui::PopID();
            draw->PushClipRect(pt(318,218),pt(547,254),true);
            text(318,226,active,ink,bodyFont,18);
            draw->PopClipRect();
            if(btn(613,218,164,"Duplicate")) {
                auto original=active;
                for(int i=1;i<1000;i++) {
                    string copy="Custom "+to_string(i);
                    if(fs::exists(fileFor(copy))) continue;
                    active=copy;
                    try { save(); } catch(...) { active=original; throw; }
                    names.push_back(active);
                    status="Profile copied";
                    break;
                }
            }
            if(btn(795,218,164,"Reload")) {
                selectProfile(active);
                systemConfig=readJson(config/"launcher-config.json");
                dirty=active!=systemConfig.value("profile","Morvay");
                status="Settings reloaded";
                refresh();
            }
            fileRow(314,"Saved profiles",config/"profiles");
            toggle(377,"ui_sound_enabled","Interface sounds","Startup, hover and selection");
            if(btn(306,456,160,"Hover",false,true)) feedback(Cue::Hover,true);
            if(btn(480,456,160,"Select",false,true)) feedback(Cue::Select,true);
        } else if(page==0) {
            row(170,"console","Console profile","Series S uses less video memory",{{"series-s","Series S"},{"series-x","Series X"}});
            row(235,"resolution","Output resolution","Window size in pixels",{{"1280x720","1280 × 720"},{"1600x900","1600 × 900"},{"1920x1080","1920 × 1080"},{"2560x1440","2560 × 1440"}});
            row(300,"display_mode","Window mode","Choose how the game fills your display",{{"borderless","Borderless"},{"windowed","Windowed"}});
            row(365,"frame_rate","Frame limit","Before frame generation",{{"30","30 fps"},{"40","40 fps"},{"60","60 fps"}});
            toggle(430,"overlay","Performance overlay","Show frame timing and presented frames");
            toggle(495,"close_after_launch","Close after launch","Release launcher resources while playing");
        } else if(page==1) {
            row(170,"upscaler","Upscaler","Reconstruct the output image",{{"dlss","Nvidia DLSS"},{"fsr","AMD FSR"},{"xess","Intel XeSS"}});
            row(235,"upscaler_mode","Render quality","Native renders at output resolution",{{"native","Native"},{"quality","Quality"},{"balanced","Balanced"},{"performance","Performance"}});
            row(300,"frame_generation","Frame generation","Requires a compatible graphics runtime",{{"off","Off"},{"2x","2×"}});
            row(365,"frame_generator","Generator","Choose the installed provider",{{"dlss","Nvidia DLSS"},{"fsr","AMD FSR"},{"xess","Intel XeSS"}});
            row(430,"upscaler_sharpening","Sharpening","RCAS strength",{{"off","Off"},{"0.3","0.3"},{"0.5","0.5"},{"0.7","0.7"},{"1.0","1.0"}});
            row(495,"motion_blur","Motion blur","Camera movement",{{"off","Off"},{"on","On"}});
        } else if(page==2) {
            fileRow(170,"Keyboard bindings",config/"bindings.ini");
            text(306,246,"TR-Q   /   DEFAULT SHORTCUTS",accent,mono,14);
            const char* labels[]={"Sprint","Enter or leave vehicle","Handbrake","Open vehicle radio","Previous / next station","Equipment pages"};
            const char* keys[]={"Shift","F","Space","Hold Q","Q + Tab   /   Q + E","Hold Tab then Q"};
            for(int i=0;i<6;i++){
                text(306,285+i*44,labels[i]); text(759,285+i*44,keys[i],ink,mono,15);
                box(306,315+i*44,690,1,line);
            }
        } else if(page==3) {
            text(306,170,"Game folder",ink,bold);
            draw->PushClipRect(pt(306,191),pt(863,217),true);
            text(306,192,gameDir().empty()?"Choose a folder":compactPath(gameDir()),muted,nullptr,16);
            draw->PopClipRect();
            if(ui::IsMouseHoveringRect(pt(306,191),pt(863,217))) ui::SetTooltip("%s",utf(gameDir()).c_str());
            if(btn(890,173,106,"Browse")) {browse(window);refresh();}
            box(306,223,690,1,line);
            fileRow(235,"Radio playlists",root/"radios");
            fileRow(300,"Turkish text",root/"subtitles/native/tr_yama.ini");
            fileRow(365,"Profiles",config/"profiles");
            fileRow(430,"Game data",root/"data");
            fileRow(495,"Graphics runtimes",root/"bin");
        } else {
            toggle(170,"diagnostics","GPU crash reports","Record GPU faults for the next session");
            fileRow(235,"Session logs",logs);
            text(306,311,"INSTALLED FILES",muted,mono,14);
            int y=351;
            for(auto file:{"morfin.exe","D3D12/D3D12Core.dll","dlss/nvngx_dlss.dll","streamline/sl.interposer.dll","streamline/sl.dlss_g.dll"}) {
                bool ok=fs::is_regular_file(root/"bin"/file);
                text(306,y,file,ink,mono,15);
                text(907,y,ok?"Present":"Missing",ok?accent:IM_COL32(186,186,186,255),bold,15);
                box(306,y+29,690,1,line); y+=42;
            }
        }
        box(306,581,690,1,line);
        draw->PushClipRect(pt(306,596),pt(836,650),true);
        text(306,611,dirty&&!running&&page!=6?"Unsaved changes":state,muted,nullptr,16);
        draw->PopClipRect();
        if(dirty && btn(855,605,141,"Save",true)) save();
    } catch(const exception& e) {
        status=e.what();
        if(testPage>=0) throw;
        MessageBoxA(window,e.what(),"Morfin",MB_ICONWARNING);
    }
    finish();
}
