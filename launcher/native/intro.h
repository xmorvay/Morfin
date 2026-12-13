#pragma once
#include <d3dcompiler.h>
#include <cstring>

struct IntroPass {
    Microsoft::WRL::ComPtr<ID3D12RootSignature> signature;
    Microsoft::WRL::ComPtr<ID3D12PipelineState> pipeline;
    void setup(ID3D12Device* device){
        static const char source[]=R"shader(
// Full screen procedural title sequence. Distances are measured in viewport heights.
cbuffer Frame : register(b0) { float time; float width; float height; }
float4 vs(uint i:SV_VertexID):SV_Position {
    return float4(float2((i<<1)&2,i&2)*2-1,0,1);
}
float hash(float2 p) {
    float3 q=frac(p.xyx*float3(.1031,.103,.0973));
    q+=dot(q,q.yzx+33.33);
    return frac((q.x+q.y)*q.z);
}
float noise(float2 p) {
    float2 i=floor(p),f=frac(p);
    f=f*f*(3-2*f);
    return lerp(lerp(hash(i),hash(i+float2(1,0)),f.x),
                lerp(hash(i+float2(0,1)),hash(i+1),f.x),f.y);
}
float field(float2 p){
    float sum=0, amp=.54;
    [unroll] for(int i=0;i<5;i++){
        sum+=amp*noise(p);
        p=mul(float2x2(1.72,1.18,-1.18,1.72),p)+7.1;
        amp*=.48;
    }
    return sum;
}
// A single twisted ribbon. Solve for the closest point on each half
// independently so the front strand occludes the return at the crossing.
float3 ribbon(float2 p,float phase,float aa,float wet,float reveal){
    if(abs(p.x)>.23 || abs(p.y)>.185) return 0;
    float tilt=.31;
    p=mul(float2x2(cos(tilt),-sin(tilt),sin(tilt),cos(tilt)),p);
    float3 color=0;
    [unroll] for(int j=0;j<2;j++){
        float side=j==0?-1:1;
        float2 q=p*float2(1,side);
        // Start on the nearer arc then refine its normal projection.
        // A second seed avoids a jump near the inside of each lobe.
        float a=0,best=100;
        [unroll] for(int seed=0;seed<2;seed++){
            float u=seed==0?clamp((q.x+.9*q.y)*3.28,-.88,.88):sign(q.x)*1.28;
            [unroll] for(int k=0;k<6;k++){
                float2 v=float2(.167*sin(u),.076*sin(2*u));
                float2 tangent=float2(.167*cos(u),.152*cos(2*u));
                float curvature=dot(tangent,tangent)-dot(v-q,v*float2(1,4));
                float stepSize=dot(v-q,tangent)/max(curvature,.006);
                u=clamp(u-clamp(stepSize,-.37,.37),-1.570796,1.570796);
            }
            float2 diff=q-float2(.167*sin(u),.076*sin(2*u));
            if(dot(diff,diff)<best){a=u;best=dot(diff,diff);}
        }
        float2 delta=q-float2(.167*sin(a),.076*sin(2*a));
        float2 normal=normalize(float2(-.152*cos(2*a),.167*cos(a)));
        float path=j==0?3.141593-a:a;
        float w=.021+.011*sin(path*2+.55);
        // Join at the vertical tangent without a second rounded cap.
        if(abs(a)>1.57079 && q.x*q.y<0) continue;
        float d=length(delta)-w;
        float h=clamp(dot(normal,delta)/w,-1,1);
        float stripe=h+.47*sin(path*3+phase)+.14*sin(path*6-phase);
        float spec=exp(-abs(stripe)*8)+.52*exp(-abs(stripe+.36)*26);
        float edge=exp(-abs(d)*460);
        float metal=.14+.28*(.5+.5*cos(h*5-path*4+phase))+.88*spec;
        metal+=.47*exp(-abs(h-.79)*22)+.29*exp(-abs(h+.84)*29);
        float water=.055+.52*exp(-abs(stripe)*22)+.43*exp(-abs(abs(h)-.64)*20);
        float shine=.71+.29*cos(phase-4*path);
        float3 silver=.8+.2*shine;
        float shadow=j==0?lerp(.25,1,smoothstep(.01,.077,abs(p.x))):1;
        color=lerp(color,silver*lerp(metal,water,wet)*shine*shadow,1-smoothstep(-aa,aa,d));
        color+=silver*shadow*edge*(.65+.55*wet)*(1-smoothstep(aa,2*aa,d));
    }
    return color*reveal;
}
// Each group is released from a different part of the wet edge.
// An expanding local grid keeps each drop on a continuous trajectory.
float beads(float2 p,float t,float layer){
    float age=t-1.87-.079*layer;
    float dt=max(age,0);
    float outward=1-exp(-dt*(2.6+layer*.46));
    float spread=.128+outward*(.073+.024*layer);
    float side=layer==1?1:-1;
    float2 drift=float2(.033*side*dt,.031*dt*dt-.058*dt);
    float2 world=(p-drift)/spread;
    float2 grid=world*(4.5+1.2*layer)+layer*15.71;
    float2 cell=floor(grid);
    float seed=hash(cell+layer*74);
    float seed2=hash(cell+12.71);
    float2 pos=.5+.39*(float2(seed,seed2)-.5);
    float2 center=(cell+pos-layer*15.71)/(4.5+1.2*layer);
    float radius=length(center);
    if(radius>1.54 || radius<.5 || seed2<.53) return 0;
    float birth=.24*hash(cell+84.7);
    float lift=dt-birth;
    float visible=smoothstep(.0,.145,lift)*(1-smoothstep(.40+.20*seed,.81+.28*seed,lift));
    float2 delta=frac(grid)-pos-.096*float2(sin(lift*5+seed*16),cos(lift*4+seed2*12));
    float size=(.05+.208*pow(seed,3))*(.85+.15*sin(7*dt+seed*12));
    float2 v=delta/size;
    float r=length(v);
    if(r>1.6) return 0;
    float angle=.76*layer+1.17*dt+seed*6;
    float2 l=float2(cos(angle),sin(angle));
    float glint=pow(saturate(dot(v/max(.001,r),l)),5);
    float blur=.13+.18*seed2+.26*smoothstep(.32,.77,lift);
    float rim=exp(-abs(r-.81)/blur);
    float highlight=exp(-length(v-l*.55)*5.8);
    float intensity=(.15+.44*glint)*rim+.08*highlight;
    return intensity*visible*(.32+.68*seed)*(1-smoothstep(.99,1.54,radius));
}
float4 ps(float4 pos:SV_Position):SV_Target {
    float2 p=(pos.xy-.5*float2(width,height))/min(height,width*700/1201);
    if(time>=100){
        float clock=time-100;
        float2 q=p;
        float phase=clock*(6.2831853/4.8);
        float3 mark=ribbon(q*.739,phase,.739/height,0,.91);
        float glint=exp(-abs(q.x+.43*q.y-.42*sin(phase*.5))*32);
        return float4(mark*(1+glint*.58),1);
    }
    if(time<0){
        float phase=(-time-1)*6.2831853;
        return float4(ribbon(p*.5,phase,.5/height,0,1),1);
    }
    float t=time;
    if(t<2.14) return 0;
    if(t>=5.98){
        float glow=smoothstep(6.1,10.62,t)*(1-smoothstep(10.47,11.04,t));
        float2 mark=(p+float2(0,.092))*float2(.95,1.29);
        return float4(ribbon(mark,1.3+.23*t,1.1/height,0,.39*glow),1-smoothstep(10.79,11.22,t));
    }
    float lift=smoothstep(2.14,2.42,t);
    float wet=1-smoothstep(2.65,3.37,t);
    float2 skew=float2(p.x,p.y+.33*p.x);
    float mask=1-smoothstep(.93,1.27,length(skew/float2(.252,.13)));
    mask=max(mask,1-smoothstep(.93,1.17,length(p/float2(.178,.155))));
    mask=max(mask,smoothstep(2.5,2.82,t)*(1-smoothstep(.14,.29,length(p*float2(.72,.91)))));
    mask=max(mask,smoothstep(2.64,2.95,t)*(1-smoothstep(.023,.144,length(float2(max(abs(p.x)-.115,0),p.y-.193)))));
    float alpha=max(mask*lift,smoothstep(3.47,4.07,t));
    float2 v=float2(p.x+.18,p.y-p.x*.21);
    float cloud=field(v*4-t*.1);
    float haze=exp(-dot(v*float2(1.32,4.9),v*float2(1.32,4.9)));
    float base=(.054+haze*(.135+.16*cloud))*(1-smoothstep(3.25,4.22,t));
    float captionHaze=exp(-dot(float2(p.x*3.5,(p.y-.19)*10),float2(p.x*3.5,(p.y-.19)*10)));
    base+=.071*captionHaze*smoothstep(2.66,3.15,t)*(1-smoothstep(3.31,3.99,t));
    float3 c=float3(.95,.98,1)*base;
    float2 m=p*float2(.83,1.08);
    float2 waves=float2(field(p*7+t*1.2),field(p*8-t*1.1))-.5;
    m+=wet*(waves*.047+.012*float2(sin(26*p.y+t*6),cos(28*p.x+t*5)));
    float form=smoothstep(2.29,2.65,t);
    float shell=length(float2(m.x,m.y*1.12))-.119;
    float arc=exp(-abs(shell)*310)*(.48+.48*sin(78*m.y+t*6));
    c*=1-.64*(1-smoothstep(2.42,2.85,t))*(1-smoothstep(-.02,.026,shell));
    c+=arc*(1-form)*lift;
    c+=ribbon(m,1.48+1.74*(t-3),1/height,wet,form*(.73+.025*wet));
    if(t>2.44 && t<3.92){
        float2 trail=p*float2(1.03,.99);
        float b=t-.59;
        float clearText=smoothstep(.017,.055,length(float2(max(abs(p.x)-.15,0),p.y-.193)));
        c+=.68*clearText*(1-smoothstep(3.03,3.51,t))*(beads(trail,b,0)+beads(trail,b,1)+beads(trail,b,2));
    }
    c*=1-smoothstep(5.32,5.96,t);
    return float4(c,alpha);
}
)shader";
        using Microsoft::WRL::ComPtr;
        ComPtr<ID3DBlob> vertex,pixel,blob,errors;
        auto compile=[&](auto entry,auto target,ID3DBlob** out){
            if(FAILED(D3DCompile(source,sizeof(source)-1,"morfin-intro",nullptr,nullptr,entry,target,
                D3DCOMPILE_OPTIMIZATION_LEVEL3,0,out,&errors)))
                throw std::runtime_error(errors?static_cast<char*>(errors->GetBufferPointer()):"Intro compilation failed");
        };
        compile("vs","vs_5_0",vertex.GetAddressOf());
        compile("ps","ps_5_0",pixel.GetAddressOf());
        D3D12_ROOT_PARAMETER constants{};
        constants.ParameterType=D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS;
        constants.Constants={0,0,3};
        D3D12_ROOT_SIGNATURE_DESC desc{1,&constants};
        if(FAILED(D3D12SerializeRootSignature(&desc,D3D_ROOT_SIGNATURE_VERSION_1,&blob,&errors)) ||
           FAILED(device->CreateRootSignature(0,blob->GetBufferPointer(),blob->GetBufferSize(),IID_PPV_ARGS(&signature))))
            throw std::runtime_error("Intro root signature failed");
        D3D12_GRAPHICS_PIPELINE_STATE_DESC p{};
        p.pRootSignature=signature.Get();
        p.VS={vertex->GetBufferPointer(),vertex->GetBufferSize()};
        p.PS={pixel->GetBufferPointer(),pixel->GetBufferSize()};
        p.RasterizerState.FillMode=D3D12_FILL_MODE_SOLID;
        p.RasterizerState.CullMode=D3D12_CULL_MODE_NONE;
        p.RasterizerState.DepthClipEnable=TRUE;
        p.SampleMask=UINT_MAX;
        p.SampleDesc.Count=1;
        p.NumRenderTargets=1;
        p.RTVFormats[0]=DXGI_FORMAT_R8G8B8A8_UNORM;
        p.PrimitiveTopologyType=D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE;
        p.BlendState.RenderTarget[0]={TRUE,FALSE,D3D12_BLEND_SRC_ALPHA,D3D12_BLEND_INV_SRC_ALPHA,
            D3D12_BLEND_OP_ADD,D3D12_BLEND_ONE,D3D12_BLEND_INV_SRC_ALPHA,D3D12_BLEND_OP_ADD,
            D3D12_LOGIC_OP_NOOP,D3D12_COLOR_WRITE_ENABLE_ALL};
        if(FAILED(device->CreateGraphicsPipelineState(&p,IID_PPV_ARGS(&pipeline))))
            throw std::runtime_error("Intro pipeline creation failed");
    }
    void draw(ID3D12GraphicsCommandList* list,float t,float w,float h){
        D3D12_VIEWPORT view{0,0,w,h,0,1};
        D3D12_RECT clip{0,0,LONG(w),LONG(h)};
        list->RSSetViewports(1,&view);
        list->RSSetScissorRects(1,&clip);
        list->SetPipelineState(pipeline.Get());
        list->SetGraphicsRootSignature(signature.Get());
        float args[]={t,w,h};
        list->SetGraphicsRoot32BitConstants(0,3,args,0);
        list->IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
        list->DrawInstanced(3,1,0,0);
    }
};
