#pragma once
#include <d3dcompiler.h>
#include <cstring>

struct IntroPass {
    Microsoft::WRL::ComPtr<ID3D12RootSignature> signature;
    Microsoft::WRL::ComPtr<ID3D12PipelineState> pipeline;

    void setup(ID3D12Device* device) {
#include "intro_source.inc"

        using Microsoft::WRL::ComPtr;
        ComPtr<ID3DBlob> vertex, pixel, blob, errors;
        auto compile = [&](auto entry, auto target, ID3DBlob** out) {
            if (FAILED(D3DCompile(source, sizeof(source) - 1, "morfin-intro", nullptr, nullptr,
                                  entry, target, D3DCOMPILE_OPTIMIZATION_LEVEL3, 0, out, &errors)))
                throw std::runtime_error(errors ? static_cast<char*>(errors->GetBufferPointer())
                                                : "Intro compilation failed");
        };
        compile("vs", "vs_5_0", vertex.GetAddressOf());
        compile("ps", "ps_5_0", pixel.GetAddressOf());
        D3D12_ROOT_PARAMETER constants{};
        constants.ParameterType = D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS;
        constants.Constants = {0, 0, 3};
        D3D12_ROOT_SIGNATURE_DESC desc{1, &constants};
        if (FAILED(
                D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &blob, &errors)) ||
            FAILED(device->CreateRootSignature(0, blob->GetBufferPointer(), blob->GetBufferSize(),
                                               IID_PPV_ARGS(&signature))))
            throw std::runtime_error("Intro root signature failed");
        D3D12_GRAPHICS_PIPELINE_STATE_DESC p{};
        p.pRootSignature = signature.Get();
        p.VS = {vertex->GetBufferPointer(), vertex->GetBufferSize()};
        p.PS = {pixel->GetBufferPointer(), pixel->GetBufferSize()};
        p.RasterizerState.FillMode = D3D12_FILL_MODE_SOLID;
        p.RasterizerState.CullMode = D3D12_CULL_MODE_NONE;
        p.RasterizerState.DepthClipEnable = TRUE;
        p.SampleMask = UINT_MAX;
        p.SampleDesc.Count = 1;
        p.NumRenderTargets = 1;
        p.RTVFormats[0] = DXGI_FORMAT_R8G8B8A8_UNORM;
        p.PrimitiveTopologyType = D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE;
        p.BlendState.RenderTarget[0] = {TRUE,
                                        FALSE,
                                        D3D12_BLEND_SRC_ALPHA,
                                        D3D12_BLEND_INV_SRC_ALPHA,
                                        D3D12_BLEND_OP_ADD,
                                        D3D12_BLEND_ONE,
                                        D3D12_BLEND_INV_SRC_ALPHA,
                                        D3D12_BLEND_OP_ADD,
                                        D3D12_LOGIC_OP_NOOP,
                                        D3D12_COLOR_WRITE_ENABLE_ALL};
        if (FAILED(device->CreateGraphicsPipelineState(&p, IID_PPV_ARGS(&pipeline))))
            throw std::runtime_error("Intro pipeline creation failed");
    }

    void draw(ID3D12GraphicsCommandList* list, float t, float w, float h) {
        D3D12_VIEWPORT view{0, 0, w, h, 0, 1};
        D3D12_RECT clip{0, 0, LONG(w), LONG(h)};
        if (t >= 100) {
            // The home page is black outside the mark.
            float radius = (std::min)(h, w * 700 / 1201);
            clip = {LONG(w * .5f - radius * .32f), LONG(h * .5f - radius * .26f),
                    LONG(w * .5f + radius * .32f) + 1, LONG(h * .5f + radius * .26f) + 1};
        }
        list->RSSetViewports(1, &view);
        list->RSSetScissorRects(1, &clip);
        list->SetPipelineState(pipeline.Get());
        list->SetGraphicsRootSignature(signature.Get());
        float args[] = {t, w, h};
        list->SetGraphicsRoot32BitConstants(0, 3, args, 0);
        list->IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
        list->DrawInstanced(3, 1, 0, 0);
    }
};
