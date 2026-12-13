#include <chrono>
#include <thread>
#include <algorithm>
#include <fstream>
#include <filesystem>
#include <wrl/client.h>
// DX12 host adapted from Dear ImGui v1.92.5 by Omar Cornut (licenses/imgui-LICENSE.txt)
#include "imgui.h"
#include "imgui_impl_win32.h"
#include "imgui_impl_dx12.h"
#include <d3d12.h>
#include <dxgi1_5.h>
#include <tchar.h>

#ifdef _DEBUG
#define DX12_ENABLE_DEBUG_LAYER
#endif

#ifdef DX12_ENABLE_DEBUG_LAYER
#include <dxgidebug.h>
#pragma comment(lib, "dxguid.lib")
#endif

// Frame latency and descriptor capacity
static const int APP_NUM_FRAMES_IN_FLIGHT = 2;
static const int APP_NUM_BACK_BUFFERS = 2;
static const int APP_SRV_HEAP_SIZE = 64;

struct FrameContext {
    ID3D12CommandAllocator* CommandAllocator;
    UINT64 FenceValue;
};

// Simple free list based allocator
struct DescriptorHeapAllocator {
    ID3D12DescriptorHeap* Heap = nullptr;
    D3D12_DESCRIPTOR_HEAP_TYPE HeapType = D3D12_DESCRIPTOR_HEAP_TYPE_NUM_TYPES;
    D3D12_CPU_DESCRIPTOR_HANDLE HeapStartCpu;
    D3D12_GPU_DESCRIPTOR_HANDLE HeapStartGpu;
    UINT HeapHandleIncrement;
    ImVector<int> FreeIndices;

    void Create(ID3D12Device* device, ID3D12DescriptorHeap* heap) {
        IM_ASSERT(Heap == nullptr && FreeIndices.empty());
        Heap = heap;
        D3D12_DESCRIPTOR_HEAP_DESC desc = heap->GetDesc();
        HeapType = desc.Type;
        HeapStartCpu = Heap->GetCPUDescriptorHandleForHeapStart();
        HeapStartGpu = Heap->GetGPUDescriptorHandleForHeapStart();
        HeapHandleIncrement = device->GetDescriptorHandleIncrementSize(HeapType);
        FreeIndices.reserve((int)desc.NumDescriptors);
        for (int n = desc.NumDescriptors; n > 0; n--)
            FreeIndices.push_back(n - 1);
    }

    void Destroy() {
        Heap = nullptr;
        FreeIndices.clear();
    }

    void Alloc(D3D12_CPU_DESCRIPTOR_HANDLE* out_cpu_desc_handle,
               D3D12_GPU_DESCRIPTOR_HANDLE* out_gpu_desc_handle) {
        IM_ASSERT(FreeIndices.Size > 0);
        int idx = FreeIndices.back();
        FreeIndices.pop_back();
        out_cpu_desc_handle->ptr = HeapStartCpu.ptr + (idx * HeapHandleIncrement);
        out_gpu_desc_handle->ptr = HeapStartGpu.ptr + (idx * HeapHandleIncrement);
    }

    void Free(D3D12_CPU_DESCRIPTOR_HANDLE out_cpu_desc_handle,
              D3D12_GPU_DESCRIPTOR_HANDLE out_gpu_desc_handle) {
        int cpu_idx = (int)((out_cpu_desc_handle.ptr - HeapStartCpu.ptr) / HeapHandleIncrement);
        int gpu_idx = (int)((out_gpu_desc_handle.ptr - HeapStartGpu.ptr) / HeapHandleIncrement);
        IM_ASSERT(cpu_idx == gpu_idx);
        FreeIndices.push_back(cpu_idx);
    }
};

// Data
static FrameContext g_frameContext[APP_NUM_FRAMES_IN_FLIGHT] = {};
static UINT g_frameIndex = 0;

static ID3D12Device* g_pd3dDevice = nullptr;
static ID3D12DescriptorHeap* g_pd3dRtvDescHeap = nullptr;
static ID3D12DescriptorHeap* g_pd3dSrvDescHeap = nullptr;
static DescriptorHeapAllocator g_pd3dSrvDescHeapAlloc;
static ID3D12CommandQueue* g_pd3dCommandQueue = nullptr;
static ID3D12GraphicsCommandList* g_pd3dCommandList = nullptr;
static ID3D12Fence* g_fence = nullptr;
static HANDLE g_fenceEvent = nullptr;
static UINT64 g_fenceLastSignaledValue = 0;
static IDXGISwapChain3* g_pSwapChain = nullptr;
static bool g_SwapChainTearingSupport = false;
static bool g_SwapChainOccluded = false;
static HANDLE g_hSwapChainWaitableObject = nullptr;
static ID3D12Resource* g_mainRenderTargetResource[APP_NUM_BACK_BUFFERS] = {};
static D3D12_CPU_DESCRIPTOR_HANDLE g_mainRenderTargetDescriptor[APP_NUM_BACK_BUFFERS] = {};

// Forward declarations of helper functions
bool CreateDeviceD3D(HWND hWnd);
void CleanupDeviceD3D();
void CreateRenderTarget();
void CleanupRenderTarget();
void WaitForPendingOperations();
FrameContext* WaitForNextFrameContext();
LRESULT WINAPI WndProc(HWND hWnd, UINT msg, WPARAM wParam, LPARAM lParam);

#include <dwmapi.h>
#include <string>
#include <stdexcept>
#include <shellapi.h>
#include <shobjidl.h>
#include <propkey.h>
#include <propvarutil.h>
#pragma comment(lib, "propsys.lib")
#include "desktop.hh"
#include "intro.hh"

static IntroPass* backdropPass;
static float backdropTime;

void drawBackdrop(ImDrawList* draw, float seconds) {
    backdropTime = 100.f + fmodf(seconds, 48.f);
    draw->AddCallback(
        [](const ImDrawList*, const ImDrawCmd* cmd) {
            auto state = static_cast<ImGui_ImplDX12_RenderState*>(
                ImGui::GetPlatformIO().Renderer_RenderState);
            auto size = ImGui::GetIO().DisplaySize;
            static_cast<IntroPass*>(cmd->UserCallbackData)
                ->draw(state->CommandList, backdropTime, size.x, size.y);
        },
        backdropPass);
    draw->AddCallback(ImDrawCallback_ResetRenderState, nullptr);
}

// A separate relaunch identity keeps Explorer from reusing a previous game's icon.
static void taskbarIdentity(HWND hwnd, bool check) {
    Microsoft::WRL::ComPtr<IPropertyStore> properties;
    if (FAILED(SHGetPropertyStoreForWindow(hwnd, IID_PPV_ARGS(&properties)))) {
        if (check)
            throw std::runtime_error("Window properties unavailable");
        return;
    }
    wchar_t path[32768]{};
    GetModuleFileNameW(nullptr, path, 32768);
    const std::filesystem::path icon =
        std::filesystem::path(path).parent_path() / L"bin/skin/Morfin.ico";
    auto set = [&](REFPROPERTYKEY key, const std::wstring& value) {
        PROPVARIANT v{};
        HRESULT hr = InitPropVariantFromString(value.c_str(), &v);
        if (SUCCEEDED(hr))
            hr = properties->SetValue(key, v);
        PropVariantClear(&v);
        if (check && FAILED(hr))
            throw std::runtime_error("Taskbar property failed");
    };
    set(PKEY_AppUserModel_RelaunchCommand, std::wstring(L"\"") + path + L"\"");
    set(PKEY_AppUserModel_RelaunchDisplayNameResource, std::wstring(L"@") + path + L",-201");
    std::wstring resource =
        (std::filesystem::exists(icon) ? icon.wstring() : std::wstring(path)) + L",0";
    set(PKEY_AppUserModel_RelaunchIconResource, resource);
    set(PKEY_AppUserModel_ID, L"Xmorvay.Morfin.Desktop");
    properties->Commit();
    if (check) {
        PROPVARIANT v{};
        properties->GetValue(PKEY_AppUserModel_RelaunchIconResource, &v);
        bool matches = v.vt == VT_LPWSTR && v.pwszVal == resource && std::filesystem::exists(icon);
        PropVariantClear(&v);
        if (!matches)
            throw std::runtime_error("Incorrect taskbar icon");
    }
}

static int run(bool check, bool play) {
    ImGui_ImplWin32_EnableDpiAwareness();
    MONITORINFO display{sizeof(MONITORINFO)};
    if (!GetMonitorInfoW(MonitorFromPoint({}, MONITOR_DEFAULTTOPRIMARY), &display))
        throw std::runtime_error("Could not read display size");
    RECT screen = display.rcMonitor;
    if (check && GetEnvironmentVariableW(L"MORFIN_TEST_4K", nullptr, 0))
        screen = {0, 0, 3840, 2160};
    int width = screen.right - screen.left, height = screen.bottom - screen.top;
    float main_scale = (std::min)(width / 1201.f, height / 700.f) * .88f;
    HINSTANCE instance = GetModuleHandleW(nullptr);
    WNDCLASSEXW wc{sizeof(wc),
                   CS_CLASSDC,
                   WndProc,
                   0,
                   0,
                   instance,
                   LoadIconW(instance, MAKEINTRESOURCEW(101)),
                   LoadCursor(nullptr, IDC_ARROW),
                   (HBRUSH)GetStockObject(BLACK_BRUSH),
                   nullptr,
                   L"MorfinDesktop",
                   nullptr};
    wc.hIconSm = static_cast<HICON>(LoadImageW(instance, MAKEINTRESOURCEW(101), IMAGE_ICON,
                                               GetSystemMetrics(SM_CXSMICON),
                                               GetSystemMetrics(SM_CYSMICON), LR_SHARED));
    RegisterClassExW(&wc);
    DWORD flags = WS_POPUP | WS_SYSMENU | WS_MINIMIZEBOX;
    HWND hwnd = CreateWindowW(wc.lpszClassName, L"Morfin", flags, screen.left, screen.top, width,
                              height, nullptr, nullptr, instance, nullptr);
    if (!hwnd)
        throw std::runtime_error("Window creation failed");
    taskbarIdentity(hwnd, check);
    RECT actual{};
    if (check && (!GetWindowRect(hwnd, &actual) || !EqualRect(&actual, &screen)))
        throw std::runtime_error("Fullscreen bounds mismatch");
    BOOL dark = TRUE;
    DwmSetWindowAttribute(hwnd, 20, &dark, sizeof dark);
    if (!check && !play) {
        ShowWindow(hwnd, SW_SHOW);
        SetWindowPos(hwnd, HWND_TOP, screen.left, screen.top, width, height, SWP_SHOWWINDOW);
        SetForegroundWindow(hwnd);
        UpdateWindow(hwnd);
    }
    if (!CreateDeviceD3D(hwnd))
        throw std::runtime_error("DirectX 12 initialization failed");
    IntroPass opening;
    opening.setup(g_pd3dDevice, APP_NUM_FRAMES_IN_FLIGHT);
    backdropPass = &opening;
    IMGUI_CHECKVERSION();
    ImGui::CreateContext();
    auto& io = ImGui::GetIO();
    io.IniFilename = nullptr;
    io.LogFilename = nullptr;
    io.ConfigFlags |= ImGuiConfigFlags_NavEnableKeyboard;
    setup(main_scale);
    if (play) {
        launch(hwnd);
        ShowWindow(hwnd, SW_SHOW);
    }
    ImVec4 clear_color(0.07f, 0.08f, 0.10f, 1);
    ImGui_ImplWin32_Init(hwnd);

    ImGui_ImplDX12_InitInfo init_info = {};
    init_info.Device = g_pd3dDevice;
    init_info.CommandQueue = g_pd3dCommandQueue;
    init_info.NumFramesInFlight = APP_NUM_FRAMES_IN_FLIGHT;
    init_info.RTVFormat = DXGI_FORMAT_R8G8B8A8_UNORM;
    init_info.DSVFormat = DXGI_FORMAT_UNKNOWN;
    // Allocating SRV descriptors (for textures) is up to the application, so we provide callbacks.
    // (current version of the backend will only allocate one descriptor, future versions will need
    // to allocate more)
    init_info.SrvDescriptorHeap = g_pd3dSrvDescHeap;
    init_info.SrvDescriptorAllocFn = [](ImGui_ImplDX12_InitInfo*,
                                        D3D12_CPU_DESCRIPTOR_HANDLE* out_cpu_handle,
                                        D3D12_GPU_DESCRIPTOR_HANDLE* out_gpu_handle) {
        return g_pd3dSrvDescHeapAlloc.Alloc(out_cpu_handle, out_gpu_handle);
    };
    init_info.SrvDescriptorFreeFn = [](ImGui_ImplDX12_InitInfo*,
                                       D3D12_CPU_DESCRIPTOR_HANDLE cpu_handle,
                                       D3D12_GPU_DESCRIPTOR_HANDLE gpu_handle) {
        return g_pd3dSrvDescHeapAlloc.Free(cpu_handle, gpu_handle);
    };
    ImGui_ImplDX12_Init(&init_info);

    bool movie = check && GetEnvironmentVariableW(L"MORFIN_INTRO_CAPTURE", nullptr, 0);
    bool logo = check && GetEnvironmentVariableW(L"MORFIN_LOGO_CAPTURE", nullptr, 0);
    bool bench = check && GetEnvironmentVariableW(L"MORFIN_TIMINGS", nullptr, 0);
    std::ofstream timings;
    if (bench)
        timings.open(std::filesystem::temp_directory_path() / "morfin-timings.csv");
    int page = 0;
    bool done = false;
    using Clock = std::chrono::steady_clock;
    auto deadline = Clock::now();
    auto previous = deadline;
    HANDLE timer = CreateWaitableTimerExW(nullptr, nullptr, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                                          TIMER_ALL_ACCESS);
    DEVMODEW displayMode{};
    displayMode.dmSize = sizeof displayMode;
    bool pace = bench || (EnumDisplaySettingsW(nullptr, ENUM_CURRENT_SETTINGS, &displayMode) &&
                          displayMode.dmDisplayFrequency > 61);
    while (!done) {
        // Wait before sampling input. At 60 Hz the swap chain already paces us.
        if ((!check || bench) && pace && !IsIconic(hwnd)) {
            constexpr auto interval = std::chrono::nanoseconds(16666667);
            LARGE_INTEGER due{};
            due.QuadPart =
                std::chrono::duration_cast<std::chrono::nanoseconds>(Clock::now() - deadline)
                    .count() /
                100;
            if (due.QuadPart < 0) {
                if (timer && SetWaitableTimer(timer, &due, 0, nullptr, nullptr, FALSE))
                    WaitForSingleObject(timer, 20);
                else
                    std::this_thread::sleep_until(deadline);
            }
            deadline += interval;
            if (deadline < Clock::now())
                deadline = Clock::now();
        }
        // Poll and handle messages (inputs, window resize, etc.)
        // See the WndProc() function below for our to dispatch events to the Win32 backend.
        MSG msg;
        while (::PeekMessage(&msg, nullptr, 0U, 0U, PM_REMOVE)) {
            ::TranslateMessage(&msg);
            ::DispatchMessage(&msg);
            if (msg.message == WM_QUIT)
                done = true;
        }
        if (done)
            break;

        if (!check)
            pollLauncher(hwnd);

        // Handle window screen locked
        if (!check && ((g_SwapChainOccluded &&
                        g_pSwapChain->Present(0, DXGI_PRESENT_TEST) == DXGI_STATUS_OCCLUDED) ||
                       ::IsIconic(hwnd))) {
            ::Sleep(10);
            continue;
        }
        g_SwapChainOccluded = false;

        FrameContext* frameCtx = WaitForNextFrameContext();
        // Start the Dear ImGui frame
        ImGui_ImplDX12_NewFrame();
        ImGui_ImplWin32_NewFrame();
        if (movie)
            ImGui::GetIO().DeltaTime = 1.f / 60;
        ImGui::NewFrame();

        if (bench && !movie) {
            desktop(hwnd, 0);
            ++page;
        } else if (logo)
            desktop(hwnd, 3000 + page++);
        else if (movie)
            desktop(hwnd, 1000 + page++);
        else
            desktop(hwnd, check ? page++ : -1);
        if (check && page == (movie ? 1080 : bench ? 361 : logo ? 60 : 42))
            done = true;
        opening.advance(introTime, UINT(frameCtx - g_frameContext));
        if (introTime >= 0 || logo) {
            auto d = ImGui::GetForegroundDrawList();
            d->AddCallback(
                [](const ImDrawList*, const ImDrawCmd* cmd) {
                    auto state = static_cast<ImGui_ImplDX12_RenderState*>(
                        ImGui::GetPlatformIO().Renderer_RenderState);
                    auto size = ImGui::GetIO().DisplaySize;
                    static_cast<IntroPass*>(cmd->UserCallbackData)
                        ->draw(state->CommandList, introTime, size.x, size.y);
                },
                &opening);
            d->AddCallback(ImDrawCallback_ResetRenderState, nullptr);
            if (!logo)
                introLabels();
        }
        // Rendering
        ImGui::Render();

        UINT backBufferIdx = g_pSwapChain->GetCurrentBackBufferIndex();
        frameCtx->CommandAllocator->Reset();

        D3D12_RESOURCE_BARRIER barrier = {};
        barrier.Type = D3D12_RESOURCE_BARRIER_TYPE_TRANSITION;
        barrier.Flags = D3D12_RESOURCE_BARRIER_FLAG_NONE;
        barrier.Transition.pResource = g_mainRenderTargetResource[backBufferIdx];
        barrier.Transition.Subresource = D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES;
        barrier.Transition.StateBefore = D3D12_RESOURCE_STATE_PRESENT;
        barrier.Transition.StateAfter = D3D12_RESOURCE_STATE_RENDER_TARGET;
        g_pd3dCommandList->Reset(frameCtx->CommandAllocator, nullptr);
        g_pd3dCommandList->ResourceBarrier(1, &barrier);

        // Render Dear ImGui graphics
        const float clear_color_with_alpha[4] = {clear_color.x * clear_color.w,
                                                 clear_color.y * clear_color.w,
                                                 clear_color.z * clear_color.w, clear_color.w};
        g_pd3dCommandList->ClearRenderTargetView(g_mainRenderTargetDescriptor[backBufferIdx],
                                                 clear_color_with_alpha, 0, nullptr);
        g_pd3dCommandList->OMSetRenderTargets(1, &g_mainRenderTargetDescriptor[backBufferIdx],
                                              FALSE, nullptr);
        g_pd3dCommandList->SetDescriptorHeaps(1, &g_pd3dSrvDescHeap);
        ImGui_ImplDX12_RenderDrawData(ImGui::GetDrawData(), g_pd3dCommandList);

        // Optional capture of our own render target for headless layout checks.
        Microsoft::WRL::ComPtr<ID3D12Resource> capture;
        D3D12_PLACED_SUBRESOURCE_FOOTPRINT layout{};
        UINT64 bytes = 0;
        if (check && GetEnvironmentVariableW(L"MORFIN_PREVIEW", nullptr, 0)) {
            auto desc = barrier.Transition.pResource->GetDesc();
            g_pd3dDevice->GetCopyableFootprints(&desc, 0, 1, 0, &layout, nullptr, nullptr, &bytes);
            D3D12_HEAP_PROPERTIES heap{D3D12_HEAP_TYPE_READBACK};
            D3D12_RESOURCE_DESC buffer{
                D3D12_RESOURCE_DIMENSION_BUFFER, 0, bytes, 1, 1, 1, DXGI_FORMAT_UNKNOWN, {1, 0},
                D3D12_TEXTURE_LAYOUT_ROW_MAJOR};
            if (FAILED(g_pd3dDevice->CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &buffer,
                                                             D3D12_RESOURCE_STATE_COPY_DEST,
                                                             nullptr, IID_PPV_ARGS(&capture))))
                return 2;
            barrier.Transition.StateBefore = D3D12_RESOURCE_STATE_RENDER_TARGET;
            barrier.Transition.StateAfter = D3D12_RESOURCE_STATE_COPY_SOURCE;
            g_pd3dCommandList->ResourceBarrier(1, &barrier);
            D3D12_TEXTURE_COPY_LOCATION dest{capture.Get(),
                                             D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT};
            dest.PlacedFootprint = layout;
            D3D12_TEXTURE_COPY_LOCATION src{barrier.Transition.pResource,
                                            D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX};
            g_pd3dCommandList->CopyTextureRegion(&dest, 0, 0, 0, &src, nullptr);
        }
        barrier.Transition.StateBefore =
            capture ? D3D12_RESOURCE_STATE_COPY_SOURCE : D3D12_RESOURCE_STATE_RENDER_TARGET;
        barrier.Transition.StateAfter = D3D12_RESOURCE_STATE_PRESENT;
        g_pd3dCommandList->ResourceBarrier(1, &barrier);
        g_pd3dCommandList->Close();

        g_pd3dCommandQueue->ExecuteCommandLists(1, (ID3D12CommandList* const*)&g_pd3dCommandList);
        g_pd3dCommandQueue->Signal(g_fence, ++g_fenceLastSignaledValue);
        frameCtx->FenceValue = g_fenceLastSignaledValue;

        if (capture) {
            WaitForPendingOperations();
            unsigned char* data = nullptr;
            if (FAILED(capture->Map(0, nullptr, (void**)&data)))
                return 3;
            auto file =
                std::filesystem::temp_directory_path() / (std::string(logo    ? "morfin-pod-"
                                                                      : movie ? "morfin-stellar-"
                                                                              : "morfin-ui-") +
                                                          std::to_string(page) + ".ppm");
            std::ofstream out(file, std::ios::binary);
            auto f = layout.Footprint;
            out << "P6\n" << f.Width << " " << f.Height << "\n255\n";
            std::string row(f.Width * 3, 0);
            for (UINT y = 0; y < f.Height; y++) {
                auto src = (char*)data + y * f.RowPitch;
                for (UINT x = 0; x < f.Width; x++)
                    memcpy(row.data() + 3 * x, src + 4 * x, 3);
                out.write(row.data(), row.size());
            }
            capture->Unmap(0, nullptr);
        }
        // Present
        HRESULT hr = g_pSwapChain->Present(1, 0); // Present with vsync
        // HRESULT hr = g_pSwapChain->Present(0, g_SwapChainTearingSupport ?
        // DXGI_PRESENT_ALLOW_TEARING : 0); // Present without vsync
        if (FAILED(hr))
            throw std::runtime_error("DirectX 12 presentation failed");
        g_SwapChainOccluded = (hr == DXGI_STATUS_OCCLUDED);
        if (bench) {
            auto now = Clock::now();
            timings << std::chrono::duration<double, std::milli>(now - previous).count() << '\n';
            previous = now;
        }
        g_frameIndex++;
    }

    WaitForPendingOperations();

    // Cleanup
    if (timer)
        CloseHandle(timer);
    stopPresence();
    closeAudio();
    opening.frames->Unmap(0, nullptr);
    opening.frames.Reset();
    opening.pipeline.Reset();
    opening.signature.Reset();
    ImGui_ImplDX12_Shutdown();
    ImGui_ImplWin32_Shutdown();
    ImGui::DestroyContext();

    CleanupDeviceD3D();
    ::DestroyWindow(hwnd);
    ::UnregisterClassW(wc.lpszClassName, wc.hInstance);

    return 0;
}

// Helper functions

bool CreateDeviceD3D(HWND hWnd) {
    // Setup swap chain
    // This is a basic setup. Optimally could handle fullscreen mode differently. See #8979 for
    // suggestions.
    DXGI_SWAP_CHAIN_DESC1 sd;
    {
        ZeroMemory(&sd, sizeof(sd));
        sd.BufferCount = APP_NUM_BACK_BUFFERS;
        sd.Width = 0;
        sd.Height = 0;
        sd.Format = DXGI_FORMAT_R8G8B8A8_UNORM;
        sd.Flags = DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT;
        sd.BufferUsage = DXGI_USAGE_RENDER_TARGET_OUTPUT;
        sd.SampleDesc.Count = 1;
        sd.SampleDesc.Quality = 0;
        sd.SwapEffect = DXGI_SWAP_EFFECT_FLIP_DISCARD;
        sd.AlphaMode = DXGI_ALPHA_MODE_UNSPECIFIED;
        sd.Scaling = DXGI_SCALING_STRETCH;
        sd.Stereo = FALSE;
    }

    // [DEBUG] Enable debug interface
#ifdef DX12_ENABLE_DEBUG_LAYER
    ID3D12Debug* pdx12Debug = nullptr;
    if (SUCCEEDED(D3D12GetDebugInterface(IID_PPV_ARGS(&pdx12Debug))))
        pdx12Debug->EnableDebugLayer();
#endif

    // Create device
    D3D_FEATURE_LEVEL featureLevel = D3D_FEATURE_LEVEL_11_0;
    if (D3D12CreateDevice(nullptr, featureLevel, IID_PPV_ARGS(&g_pd3dDevice)) != S_OK)
        return false;

    // [DEBUG] Setup debug interface to break on any warnings/errors
#ifdef DX12_ENABLE_DEBUG_LAYER
    if (pdx12Debug != nullptr) {
        ID3D12InfoQueue* pInfoQueue = nullptr;
        g_pd3dDevice->QueryInterface(IID_PPV_ARGS(&pInfoQueue));
        pInfoQueue->SetBreakOnSeverity(D3D12_MESSAGE_SEVERITY_ERROR, true);
        pInfoQueue->SetBreakOnSeverity(D3D12_MESSAGE_SEVERITY_CORRUPTION, true);
        pInfoQueue->SetBreakOnSeverity(D3D12_MESSAGE_SEVERITY_WARNING, true);
        pInfoQueue->Release();
        pdx12Debug->Release();
    }
#endif

    {
        D3D12_DESCRIPTOR_HEAP_DESC desc = {};
        desc.Type = D3D12_DESCRIPTOR_HEAP_TYPE_RTV;
        desc.NumDescriptors = APP_NUM_BACK_BUFFERS;
        desc.Flags = D3D12_DESCRIPTOR_HEAP_FLAG_NONE;
        desc.NodeMask = 1;
        if (g_pd3dDevice->CreateDescriptorHeap(&desc, IID_PPV_ARGS(&g_pd3dRtvDescHeap)) != S_OK)
            return false;

        SIZE_T rtvDescriptorSize =
            g_pd3dDevice->GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV);
        D3D12_CPU_DESCRIPTOR_HANDLE rtvHandle =
            g_pd3dRtvDescHeap->GetCPUDescriptorHandleForHeapStart();
        for (UINT i = 0; i < APP_NUM_BACK_BUFFERS; i++) {
            g_mainRenderTargetDescriptor[i] = rtvHandle;
            rtvHandle.ptr += rtvDescriptorSize;
        }
    }

    {
        D3D12_DESCRIPTOR_HEAP_DESC desc = {};
        desc.Type = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        desc.NumDescriptors = APP_SRV_HEAP_SIZE;
        desc.Flags = D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE;
        if (g_pd3dDevice->CreateDescriptorHeap(&desc, IID_PPV_ARGS(&g_pd3dSrvDescHeap)) != S_OK)
            return false;
        g_pd3dSrvDescHeapAlloc.Create(g_pd3dDevice, g_pd3dSrvDescHeap);
    }

    {
        D3D12_COMMAND_QUEUE_DESC desc = {};
        desc.Type = D3D12_COMMAND_LIST_TYPE_DIRECT;
        desc.Flags = D3D12_COMMAND_QUEUE_FLAG_NONE;
        desc.NodeMask = 1;
        if (g_pd3dDevice->CreateCommandQueue(&desc, IID_PPV_ARGS(&g_pd3dCommandQueue)) != S_OK)
            return false;
    }

    for (UINT i = 0; i < APP_NUM_FRAMES_IN_FLIGHT; i++)
        if (g_pd3dDevice->CreateCommandAllocator(
                D3D12_COMMAND_LIST_TYPE_DIRECT,
                IID_PPV_ARGS(&g_frameContext[i].CommandAllocator)) != S_OK)
            return false;

    if (g_pd3dDevice->CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT,
                                        g_frameContext[0].CommandAllocator, nullptr,
                                        IID_PPV_ARGS(&g_pd3dCommandList)) != S_OK ||
        g_pd3dCommandList->Close() != S_OK)
        return false;

    if (g_pd3dDevice->CreateFence(0, D3D12_FENCE_FLAG_NONE, IID_PPV_ARGS(&g_fence)) != S_OK)
        return false;

    g_fenceEvent = CreateEvent(nullptr, FALSE, FALSE, nullptr);
    if (g_fenceEvent == nullptr)
        return false;

    {
        IDXGIFactory5* dxgiFactory = nullptr;
        IDXGISwapChain1* swapChain1 = nullptr;
        if (CreateDXGIFactory1(IID_PPV_ARGS(&dxgiFactory)) != S_OK)
            return false;

        BOOL allow_tearing = FALSE;
        dxgiFactory->CheckFeatureSupport(DXGI_FEATURE_PRESENT_ALLOW_TEARING, &allow_tearing,
                                         sizeof(allow_tearing));
        g_SwapChainTearingSupport = (allow_tearing == TRUE);
        if (g_SwapChainTearingSupport)
            sd.Flags |= DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING;

        if (dxgiFactory->CreateSwapChainForHwnd(g_pd3dCommandQueue, hWnd, &sd, nullptr, nullptr,
                                                &swapChain1) != S_OK)
            return false;
        if (swapChain1->QueryInterface(IID_PPV_ARGS(&g_pSwapChain)) != S_OK)
            return false;
        if (g_SwapChainTearingSupport)
            dxgiFactory->MakeWindowAssociation(hWnd, DXGI_MWA_NO_ALT_ENTER);

        swapChain1->Release();
        dxgiFactory->Release();
        g_pSwapChain->SetMaximumFrameLatency(1);
        g_hSwapChainWaitableObject = g_pSwapChain->GetFrameLatencyWaitableObject();
    }

    CreateRenderTarget();
    return true;
}

void CleanupDeviceD3D() {
    CleanupRenderTarget();
    if (g_pSwapChain) {
        g_pSwapChain->SetFullscreenState(false, nullptr);
        g_pSwapChain->Release();
        g_pSwapChain = nullptr;
    }
    if (g_hSwapChainWaitableObject != nullptr) {
        CloseHandle(g_hSwapChainWaitableObject);
    }
    for (UINT i = 0; i < APP_NUM_FRAMES_IN_FLIGHT; i++)
        if (g_frameContext[i].CommandAllocator) {
            g_frameContext[i].CommandAllocator->Release();
            g_frameContext[i].CommandAllocator = nullptr;
        }
    if (g_pd3dCommandQueue) {
        g_pd3dCommandQueue->Release();
        g_pd3dCommandQueue = nullptr;
    }
    if (g_pd3dCommandList) {
        g_pd3dCommandList->Release();
        g_pd3dCommandList = nullptr;
    }
    if (g_pd3dRtvDescHeap) {
        g_pd3dRtvDescHeap->Release();
        g_pd3dRtvDescHeap = nullptr;
    }
    if (g_pd3dSrvDescHeap) {
        g_pd3dSrvDescHeap->Release();
        g_pd3dSrvDescHeap = nullptr;
    }
    if (g_fence) {
        g_fence->Release();
        g_fence = nullptr;
    }
    if (g_fenceEvent) {
        CloseHandle(g_fenceEvent);
        g_fenceEvent = nullptr;
    }
    if (g_pd3dDevice) {
        g_pd3dDevice->Release();
        g_pd3dDevice = nullptr;
    }

#ifdef DX12_ENABLE_DEBUG_LAYER
    IDXGIDebug1* pDebug = nullptr;
    if (SUCCEEDED(DXGIGetDebugInterface1(0, IID_PPV_ARGS(&pDebug)))) {
        pDebug->ReportLiveObjects(DXGI_DEBUG_ALL, DXGI_DEBUG_RLO_SUMMARY);
        pDebug->Release();
    }
#endif
}

void CreateRenderTarget() {
    for (UINT i = 0; i < APP_NUM_BACK_BUFFERS; i++) {
        ID3D12Resource* pBackBuffer = nullptr;
        g_pSwapChain->GetBuffer(i, IID_PPV_ARGS(&pBackBuffer));
        g_pd3dDevice->CreateRenderTargetView(pBackBuffer, nullptr, g_mainRenderTargetDescriptor[i]);
        g_mainRenderTargetResource[i] = pBackBuffer;
    }
}

void CleanupRenderTarget() {
    WaitForPendingOperations();

    for (UINT i = 0; i < APP_NUM_BACK_BUFFERS; i++)
        if (g_mainRenderTargetResource[i]) {
            g_mainRenderTargetResource[i]->Release();
            g_mainRenderTargetResource[i] = nullptr;
        }
}

void WaitForPendingOperations() {
    g_pd3dCommandQueue->Signal(g_fence, ++g_fenceLastSignaledValue);

    g_fence->SetEventOnCompletion(g_fenceLastSignaledValue, g_fenceEvent);
    ::WaitForSingleObject(g_fenceEvent, INFINITE);
}

FrameContext* WaitForNextFrameContext() {
    FrameContext* frame_context = &g_frameContext[g_frameIndex % APP_NUM_FRAMES_IN_FLIGHT];
    if (g_fence->GetCompletedValue() < frame_context->FenceValue) {
        g_fence->SetEventOnCompletion(frame_context->FenceValue, g_fenceEvent);
        HANDLE waitableObjects[] = {g_hSwapChainWaitableObject, g_fenceEvent};
        ::WaitForMultipleObjects(2, waitableObjects, TRUE, INFINITE);
    } else
        ::WaitForSingleObject(g_hSwapChainWaitableObject, INFINITE);

    return frame_context;
}

// Forward declare message handler from imgui_impl_win32.cpp
extern IMGUI_IMPL_API LRESULT ImGui_ImplWin32_WndProcHandler(HWND hWnd, UINT msg, WPARAM wParam,
                                                             LPARAM lParam);

// Win32 message handler
// You can read the io.WantCaptureMouse, io.WantCaptureKeyboard flags to tell if dear imgui wants to
// use your inputs.
// - When io.WantCaptureMouse is true, do not dispatch mouse input data to your main application, or
// clear/overwrite your copy of the mouse data.
// - When io.WantCaptureKeyboard is true, do not dispatch keyboard input data to your main
// application, or clear/overwrite your copy of the keyboard data. Generally you may always pass all
// inputs to dear imgui, and hide them from your application based on those two flags.
LRESULT WINAPI WndProc(HWND hWnd, UINT msg, WPARAM wParam, LPARAM lParam) {
    if (ImGui_ImplWin32_WndProcHandler(hWnd, msg, wParam, lParam))
        return true;

    switch (msg) {
    case WM_SIZE:
        if (g_pd3dDevice != nullptr && wParam != SIZE_MINIMIZED) {
            CleanupRenderTarget();
            DXGI_SWAP_CHAIN_DESC1 desc = {};
            g_pSwapChain->GetDesc1(&desc);
            HRESULT result = g_pSwapChain->ResizeBuffers(
                0, (UINT)LOWORD(lParam), (UINT)HIWORD(lParam), desc.Format, desc.Flags);
            IM_ASSERT(SUCCEEDED(result) && "Failed to resize swapchain.");
            CreateRenderTarget();
        }
        return 0;
    case WM_SYSCOMMAND:
        if ((wParam & 0xfff0) == SC_KEYMENU) // Disable ALT application menu
            return 0;
        break;
    case WM_DESTROY:
        ::PostQuitMessage(0);
        return 0;
    }
    return ::DefWindowProcW(hWnd, msg, wParam, lParam);
}

int WINAPI wWinMain(HINSTANCE, HINSTANCE, LPWSTR args, int) {
    bool check = !wcscmp(args, L"--self-test");
    CoInitializeEx(nullptr, COINIT_APARTMENTTHREADED);
    SetCurrentProcessExplicitAppUserModelID(L"Xmorvay.Morfin.Desktop");
    int result = 1;
    try {
        result = run(check, !wcscmp(args, L"--play"));
    } catch (const std::exception& e) {
        if (!check)
            MessageBoxA(nullptr, e.what(), "Morfin", MB_ICONERROR);
    }
    CoUninitialize();
    return result;
}
