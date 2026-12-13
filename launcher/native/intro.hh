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
    [branch] if(abs(p.x)>.23 || abs(p.y)>.185) return 0;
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
    float2 delta=frac(grid)-pos-.072*float2(sin(lift*5+seed*16),cos(lift*4+seed2*12));
    float size=(.046+.24*pow(seed,4))*(.85+.15*sin(7*dt+seed*12));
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
// Project fixed angular lanes through an expanding logarithmic star field.
// The integer number of lanes makes the seam wrap at the negative X axis.
float dust(float2 p,float travel,float speed,float lanes,float seed,float pixel){
    float r=max(length(p),pixel);
    float angle=frac(atan2(p.y,p.x)/6.2831853+.5);
    float lane=angle*lanes;
    float q=log(r)*5-travel*5+seed;
    q+=hash(float2(floor(lane),seed))*11;
    float2 id=float2(floor(lane),floor(q));
    float k=hash(id+seed);
    float span=min(.22,.012+.039*speed);
    float transverse=abs(frac(lane)-(.24+.52*hash(id+4.7)))*r*6.2831853/lanes;
    float longitudinal=(frac(q)-.5)*r*.2;
    float size=pixel*.62+.00086*k*k+.0028*pow(k,22);
    float len=span*r*.27+size;
    float shape=exp2(-2.2*pow(transverse/size,2)-2.1*pow(abs(longitudinal)/len,2));
    return shape*(.08+.89*pow(k,5))*smoothstep(.045,.27,r);
}
// Accelerate into the stellar cloud, then let the exposure settle.
float sky(float2 p,float t){
    float r=length(p);
    float burst=smoothstep(.12,.48,t)*(1-smoothstep(.5,1.06,t));
    float speed=.04+5.5*(1-smoothstep(.47,1.17,t));
    float x=saturate((t-.47)/.70);
    float travel=.04*t+5.5*(min(t,.47)+.70*(x-x*x*x+.5*x*x*x*x));
    float stars=dust(p,travel,speed,196,2,1/height)
               +dust(p,travel*.71,speed*.71,281,13,1/height)*.65
               +dust(p,travel*.39,speed*.39,377,23,1/height)*.46;
    float2 uv=p*(1+1.34*exp(-t*2.6));
    float2 f=float2(uv.x,uv.y-.88*uv.x);
    float cloud=field(f*float2(3,6)+float2(.12*t,7));
    float wisps=field(f*8+cloud*2-.09*t);
    float band=exp(-abs(f.y+.38*(cloud-.5)-.08*sin(6*f.x))*6);
    float mist=band*(.038+.49*pow(saturate(wisps*cloud*2),3));
    float front=smoothstep(.08,.48,r)*(1-smoothstep(.78,1.27,r));
    float flash=burst*(.026+front*(.17+cloud*wisps*1.65)+.21*wisps);
    float fog=field(uv*6+float2(.4*t,.23*t)+wisps);
    float filaments=pow(saturate(1.65*fog*wisps),2.3);
    float light=.69*mist+stars*(1.26+burst*5.4)+.88*flash+(.064+.48*burst)*filaments;
    // A few nearby stars leave broad trails through the flash.
    light+=burst*dust(p,travel*1.17,speed*1.5,83,31,3/height)*4;
    light+=.16*band*cloud*(1-smoothstep(1.29,1.93,t));
    return (1-exp(-light))*smoothstep(0,.22,t)*(1-smoothstep(1.36,3.67,t));
}
// A moving stream with a soft caustic and a second, sharper reflection.
// Rotate the stream as it contracts and the central droplet enters focus.
float liquid(float2 p,float t){
    float u=smoothstep(1.26,2.48,t);
    float tilt=.71-.53*u;
    float2 q=mul(float2x2(cos(tilt),sin(tilt),-sin(tilt),cos(tilt)),p);
    q.x+=.55*u-.16;
    float n=noise(q*7-t*.93)-.5;
    q.y+=.072*n+.019*sin(q.x*12+t*4);
    float body=length(q/float2(.66-.21*u,.115+.052*n));
    float edge=abs(body-1);
    float focus=exp2(-32*(t-1.82)*(t-1.82));
    float streak=.19*exp2(-edge*4.6)+.105*exp2(-abs(q.y)*58)*saturate(1.6-body);
    float echo=abs(body-.71-.07*sin(q.x*16+t*4));
    streak+=.075*exp2(-echo*7)*smoothstep(.04,.34,q.x);
    streak+=focus*pow(saturate(noise(q*15+t)),3)*exp(-edge*54)*1.75;
    float amount=smoothstep(1.1,1.62,t)*(1-smoothstep(2.03,2.59,t));
    return amount*(streak-.014*saturate(1-body));
}
// Depth layers of out of focus droplets, with a short sharp glint as they pass.
float spray(float2 p,float t,float layer){
    float age=t-1.15-.1*layer;
    float2 grid=p*(3.3+layer*1.8)+float2(.72*age,-.32*age)+17.1*layer;
    float2 cell=floor(grid);
    float k=hash(cell+layer);
    if(k<.65)return 0;
    float2 q=frac(grid)-.5+.23*(float2(hash(cell+17),hash(cell+21))-.5);
    float rad=.024+.241*pow(k,12);
    float2 v=q/rad;
    float d=length(v);
    float glint=pow(saturate(abs(v.y)/max(.001,d)),7);
    float focus=exp2(-14*(age-.53)*(age-.53));
    float rim=exp2(-abs(d-.83)*(3+13*focus));
    float reflection=exp2(-length(v-float2(-.18,.25))*14);
    return (.07+.64*glint)*rim*focus+.57*reflection*focus;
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
    float space=0;
    if(t<3.67) space=sky(p,t);
    if(t>1.09 && t<2.71){
        space+=liquid(p,t);
        space+=smoothstep(1.1,1.6,t)*(1-smoothstep(2.04,2.64,t))
              *(spray(p,t,0)+spray(p,t,1)+spray(p,t,2));
    }
    if(t<1.36)return float4(space.xxx,1);
    if(t>=5.98){
        float glow=smoothstep(6.1,10.62,t)*(1-smoothstep(10.47,11.04,t));
        float2 mark=(p+float2(0,.092))*float2(.95,1.29);
        return float4(ribbon(mark,1.3+.23*t,1.1/height,0,.39*glow),1-smoothstep(10.79,11.22,t));
    }
    if(t>4.22) return float4(ribbon(p*float2(.83,1.08),1.48+1.74*(t-3),1/height,0,.73)*(1-smoothstep(5.32,5.96,t)),1);
    float lift=smoothstep(2.02,2.4,t);
    float wet=1-smoothstep(2.89,3.54,t);
    float sweep=smoothstep(1.36,2.51,t);
    float2 q=float2(p.x,p.y+.28*p.x);
    float offset=q.y+.067*sin(q.x*5+t*3)+.09*(field(q*5-t*.46)-.5);
    float wave=offset-.33*(1-sweep);
    float caustic=(exp(-abs(wave)*87)+.15*exp(-abs(wave)*11))
                   *exp(-abs(q.x+.83-1.32*sweep)*5);
    space+=caustic*.09*sweep*(1-smoothstep(2.05,2.5,t));
    float2 v=float2(p.x+.29,p.y-.17*p.x);
    float cloud=field(v*4-t*.1);
    float haze=exp(-dot(v*float2(1.32,4.9),v*float2(1.32,4.9)));
    float base=(.041+haze*(.142+.22*cloud))*(1-smoothstep(3.02,3.97,t));
    float captionHaze=exp(-dot(float2(p.x*3.5,(p.y-.19)*10),float2(p.x*3.5,(p.y-.19)*10)));
    base+=.071*captionHaze*smoothstep(2.66,3.15,t)*(1-smoothstep(3.31,3.99,t));
    float3 c=space+base*smoothstep(1.36,2.7,t);
    float2 m=p*float2(.83,1.08);
    if(abs(p.x)>.44 || abs(p.y)>.39) return float4(c,1);
    float2 waves=float2(field(p*7+t*1.2),field(p*8-t*1.1))-.5;
    m+=wet*(waves*.029+.008*float2(sin(26*p.y+t*6),cos(28*p.x+t*5)));
    float form=smoothstep(2.45,2.92,t);
    float2 oval=float2(m.x*.74,(m.y+.39*m.x)*1.13);
    float shell=length(oval)-.109-.012*sin(oval.x*36+6*t)*wet;
    float arc=exp(-abs(shell)*330)*(.55+.45*sin(78*m.y+t*6));
    arc+=.21*exp(-abs(shell)*68)+.47*exp(-abs(shell+.009)*410)*saturate(-m.y*9);
    c*=1-.39*lift*(1-smoothstep(2.42,2.85,t))*(1-smoothstep(-.02,.026,shell));
    arc+=.78*exp(-abs(shell+.058+.009*cos(47*m.x+t*5))*320);
    arc+=.59*exp(-abs(shell+.026+.013*sin(44*m.x+t*8))*456);
    c+=arc*(1-form)*lift;
    c+=ribbon(m,1.48+1.74*(t-3),1/height,wet,form*(.73+.025*wet));
    if(t>2.44 && t<3.92){
        float2 trail=p*float2(1.03,.99);
        float b=t-.65;
        float clearText=smoothstep(.017,.055,length(float2(max(abs(p.x)-.15,0),p.y-.193)));
        c+=2.12*clearText*(1-smoothstep(3.13,3.69,t))*(beads(trail,b,0)+beads(trail,b,1)+beads(trail,b,2));
    }
    c*=1-smoothstep(5.32,5.96,t);
    return float4(c,1);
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
        if(t>=100){
            // The home page is black outside the mark.
            float radius=(std::min)(h,w*700/1201);
            clip={LONG(w*.5f-radius*.32f),LONG(h*.5f-radius*.26f),
                  LONG(w*.5f+radius*.32f)+1,LONG(h*.5f+radius*.26f)+1};
        }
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
