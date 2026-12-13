#pragma once
#include <wincodec.h>
#include <cstring>

// Only the light sweep and peripheral droplets are visible after compositing.
struct LightPlate {
    Microsoft::WRL::ComPtr<IWICImagingFactory> factory;
    ImTextureData texture;
    BYTE* frames[112]{};
    DWORD sizes[112]{};
    int current=-1;
    bool init() {
        auto resource=FindResourceW(nullptr,MAKEINTRESOURCEW(102),RT_RCDATA);
        if(!resource) return false;
        auto bytes=(BYTE*)LockResource(LoadResource(nullptr,resource));
        size_t left=SizeofResource(nullptr,resource);
        for(int i=0;i<112;i++){
            if(!bytes || left<4) return false;
            memcpy(sizes+i,bytes,4);
            if(sizes[i]>left-4) return false;
            frames[i]=bytes+4;
            bytes+=4+sizes[i]; left-=4+sizes[i];
        }
        return SUCCEEDED(CoCreateInstance(CLSID_WICImagingFactory,nullptr,CLSCTX_INPROC_SERVER,IID_PPV_ARGS(&factory)));
    }
    void draw(float t,ImDrawList* d) {
        using Microsoft::WRL::ComPtr;
        int i=(std::min)(111,int(t*30));
        if(i!=current){
            ComPtr<IWICStream> stream;
            ComPtr<IWICBitmapDecoder> decoder;
            ComPtr<IWICBitmapFrameDecode> frame;
            ComPtr<IWICFormatConverter> rgba;
            if(!texture.Pixels) texture.Create(ImTextureFormat_RGBA32,1280,720);
            if(FAILED(factory->CreateStream(&stream)) ||
               FAILED(stream->InitializeFromMemory(frames[i],sizes[i])) ||
               FAILED(factory->CreateDecoderFromStream(stream.Get(),nullptr,WICDecodeMetadataCacheOnLoad,&decoder)) ||
               FAILED(decoder->GetFrame(0,&frame)) || FAILED(factory->CreateFormatConverter(&rgba)) ||
               FAILED(rgba->Initialize(frame.Get(),GUID_WICPixelFormat32bppRGBA,WICBitmapDitherTypeNone,nullptr,0,WICBitmapPaletteTypeCustom)) ||
               FAILED(rgba->CopyPixels(nullptr,5120,5120*720,texture.Pixels)))
                throw std::runtime_error("Light frame decode failed");
            // Continue the soft fog through the original caption band.
            if(i>=82){
                for(int y=473;y<=532;y++){
                    auto dst=texture.Pixels+y*5120;
                    for(int x=505*4;x<775*4;x++)
                        dst[x]=ImU8(((533-y)*texture.Pixels[472*5120+x]+(y-472)*texture.Pixels[533*5120+x])/61);
                }
            }
            if(current>=0){
                texture.UpdateRect={0,0,1280,720};
                texture.SetStatus(ImTextureStatus_WantUpdates);
            }
            ImGui_ImplDX12_UpdateTexture(&texture);
            current=i;
        }
        auto size=ImGui::GetIO().DisplaySize;
        float u=(std::max)(0.f,.5f-size.x*9/(32*size.y));
        d->AddImage(texture.GetTexRef(),{0,0},size,{u,0},{1-u,1});
    }
    void close(){
        if(!texture.BackendUserData) return;
        texture.UnusedFrames=APP_NUM_FRAMES_IN_FLIGHT;
        texture.WantDestroyNextFrame=true;
        texture.SetStatus(ImTextureStatus_WantDestroy);
        ImGui_ImplDX12_UpdateTexture(&texture);
    }
};
