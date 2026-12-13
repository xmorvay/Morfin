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
    // A raised loop becomes a figure eight as the left side passes
    // through the crossing. Use the same curve for surface and normals.
    float twist=time<0?1:smoothstep(2.72,3.54,time);
    // Balance the wider lower strand around the optical center.
    p+=float2(.0048,.0092)*twist;
    float loop=.072*(1-twist);
    float waist=.076*twist;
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
                float2 v=float2(.167*sin(u),loop*cos(u)+waist*sin(2*u));
                float2 tangent=float2(.167*cos(u),-loop*sin(u)+2*waist*cos(2*u));
                float curvature=dot(tangent,tangent)-dot(v-q,float2(v.x,loop*cos(u)+4*waist*sin(2*u)));
                float stepSize=dot(v-q,tangent)/max(curvature,.006);
                u=clamp(u-clamp(stepSize,-.37,.37),-1.570796,1.570796);
            }
            float2 diff=q-float2(.167*sin(u),loop*cos(u)+waist*sin(2*u));
            if(dot(diff,diff)<best){a=u;best=dot(diff,diff);}
        }
        float2 delta=q-float2(.167*sin(a),loop*cos(a)+waist*sin(2*a));
        float2 tangentNormal=float2(loop*sin(a)-2*waist*cos(2*a),.167*cos(a));
        float2 normal=tangentNormal*rsqrt(max(dot(tangentNormal,tangentNormal),1e-9));
        float path=j==0?3.141593-a:a;
        float w=lerp(.014,.021+.011*sin(path*2+.55),twist);
        // Join at the vertical tangent without a second rounded cap.
        // Round the fold when the two tangents meet on the left.
        float foldRadius=1-smoothstep(.0,.045,abs(loop-2*waist));
        if(a<0) w+=.008*foldRadius*smoothstep(.115,.167,-q.x);
        if(abs(a)>1.57079 && (loop+2*waist*sign(q.x))*q.y<0 &&
           (a>0 || foldRadius<.01)) continue;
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
    float age=t-1.955-.06*layer;
    float dt=max(age,0);
    float outward=1-exp(-dt*(2.6+layer*.46));
    float spread=.092+outward*(.045+.016*layer);
    float side=layer==1?1:-1;
    float2 drift=float2(.055*side*dt,.168*dt*dt-.109*dt);
    float density=3.35+.85*layer;
    float2 grid=(p-drift)*(density/spread)+layer*15.71;
    // Include adjacent cells so a moving reflection never clips at a tile boundary.
    float2 base=floor(grid-.5);
    float light=0;
    [unroll] for(int i=0;i<4;i++){
        float2 cell=base+float2(i%2,i/2);
        float seed=hash(cell+layer*74);
        float seed2=hash(cell+12.71);
        float2 pos=.5+.44*(float2(seed,seed2)-.5);
        float2 center=(cell+pos-layer*15.71)/density;
        float radius=length(center);
        if(radius>1.58 || radius<.38 || seed2<.46) continue;
        float life=dt-.19*hash(cell+84.7);
        float visible=smoothstep(.0,.14,life)*(1-smoothstep(.42+.15*seed,.78+.24*seed,life));
        float2 delta=grid-cell-pos-.05*float2(sin(life*5+seed*16),cos(life*4+seed2*12));
        float liquid=1-smoothstep(.11,.48,life);
        float2 radial=center/radius;
        delta-=radial*dot(delta,radial)*(.15*liquid);
        float size=(.165+.25*seed*seed+.066*liquid)*(1-.48*smoothstep(.34,.76,life));
        float2 v=delta/size;
        float r=length(v);
        if(r>1.22) continue;
        float2 n=v/max(.001,r);
        float angle=-2.2+1.7*life+.59*sin(seed*24);
        float2 l=float2(cos(angle),sin(angle));
        float facing=dot(n,l);
        float distortion=liquid*noise(center*23+v*3+dt*6);
        float edge=r-.81+.16*(distortion-.5*liquid);
        float blur=.045+.03*seed2+.066*liquid;
        float rim=exp(-abs(edge)/blur);
        float spec=pow(abs(facing),7);
        float2 spot=v-l*.48;
        float flash=exp(-dot(spot,spot)*51)*(.5+.5*sin(seed*87+dt*15));
        float intensity=(.32+.55*spec)*rim+1.14*flash+.13*exp(-abs(r-.63)*15)*spec;
        intensity*=lerp(1,distortion*distortion*1.28,liquid);
        intensity+=.075*saturate(1-r);
        light+=intensity*visible*(.33+.61*seed)*(1-smoothstep(1.02,1.58,radius));
    }
    return light;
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
    float span=min(.24,.014+.051*speed)*lerp(.44,1,smoothstep(.22,.65,r));
    float transverse=abs(frac(lane)-(.24+.52*hash(id+4.7)))*r*6.2831853/lanes;
    float longitudinal=(frac(q)-.5)*r*.2;
    float size=pixel*.58+.00072*k*k+.0036*pow(k,68);
    float len=span*r*.29+size;
    // Integrate a radial line with a soft end cap over the shutter interval.
    float tail=max(0,abs(longitudinal)-.45*len)/(.25*len+.5*size);
    float shape=exp2(-1.65*pow(transverse/size,2)-1.6*tail*tail);
    return shape*(.026+.99*pow(k,6))*smoothstep(.045,.27,r);
}
// Elliptical light falloff over a finite interval. Negative weights model
// shadow cast by the near layer of dust on the expanding cloud.
float plume(float2 p,float t,float2 center,float2 width,float peak,float duration){
    float3 q=float3((p-center)/width,(t-peak)/duration);
    return exp(-dot(q,q));
}
// Accelerate into the stellar cloud, then let the exposure settle.
float sky(float2 p,float t){
    float r=length(p);
    // The camera crosses the bright cloud before it coasts to a stop.
    float burst=smoothstep(.09,.5,t)*(1-smoothstep(.52,.607,t));
    float speed=1.38+3.26*(1-smoothstep(.67,1.05,t));
    float x=saturate((t-.67)/.38);
    float travel=1.38*t+3.26*(min(t,.67)+.38*(x-x*x*x+.5*x*x*x*x));
    float coast=smoothstep(.51,.64,t)*(1-smoothstep(.8,1.0,t));
    float roll=.41*t;
    float2 rays=mul(float2x2(cos(roll),-sin(roll),sin(roll),cos(roll)),p);
    float stars=dust(rays,travel,speed,145,2,1/height)
               +dust(rays,travel*.61,speed*.61,173,13,1/height)*.64;
    float angle=1.72-.88*(1-exp(-2.2*t));
    float2 uv=mul(float2x2(cos(angle),sin(angle),-sin(angle),cos(angle)),p);
    uv*=.45+3.05*exp(-t*1.86);
    // Fine dust and the dark ridge share the same camera transform.
    float cloud=field(uv*float2(3,5)+float2(.12*t,7));
    float wisps=field(uv*8+cloud*2-.09*t);
    float crossAxis=uv.y+.33*(cloud-.5)-.065*sin(6*uv.x);
    float band=exp(-abs(crossAxis)*4.5);
    float ridge=exp(-abs(crossAxis+.046*(wisps-.5))*9);
    float veil=exp(-abs(crossAxis-.47)*4.2);
    float core=smoothstep(.065,.49,r+.28*(wisps-.5));
    float fog=field(uv*5+float2(.34*t,.23*t)+wisps);
    float mist=band*(.10+.74*pow(saturate(wisps*cloud*2),2));
    float flash=burst*(.048+core*(.205+cloud*wisps*.85)+.25*fog*fog);
    float wake=exp(-134*(t-.803)*(t-.803));
    float grain=noise(uv*437);
    float coreDust=pow(grain,6)*band*(1-smoothstep(.67,1.12,t));
    flash+=wake*.19*core+.12*band*(1-smoothstep(.7,1.13,t));
    flash+=coreDust*(.48+.65*burst);
    float drift=smoothstep(.0,.31,t)*(1-smoothstep(.51,.65,t));
    float side=smoothstep(.02,.67,abs(p.x));
    flash+=drift*(.13*side*wisps+.19*pow(noise(uv*274),6));
    flash+=drift*(.36*veil+.06*band)*(.42+cloud);
    flash*=1-.58*ridge*drift;
    // Turbulent foreground crossing the view faster than the distant band.
    float2 stream=p*(1.03+3.2*exp(-t*4));
    float turbulence=field(stream*9.6+float2(t*3.7,cloud));
    float contrast=smoothstep(.15,.33,t)*(1-.61*smoothstep(.47,.67,t))*(1-smoothstep(.75,.93,t));
    float clearing=coast*smoothstep(.12,.67,p.x)*(1-smoothstep(.23,.47,abs(p.y)));
    stars*=(1-.24*smoothstep(.3,.73,r))*(1-.62*smoothstep(.61,1.08,t));
    float light=mist*(.48+.22*core)*(1-.68*smoothstep(1.08,1.55,t))
               +stars*(.31+burst*2.25+1.8*wake+1.38*drift+coast*.88+7*clearing)*smoothstep(.11,.29,t)*smoothstep(.11,.44,r)+flash+.069*fog*fog;
    light+=dust(rays,travel*1.19,speed*1.4,41,31,4/height)*(.88+burst*4.7)*(1-.95*smoothstep(.79,1.25,t))*smoothstep(.07,.3,t);
    // Near particles cross the lens in a fraction of a second.
    float nearRadius=.67*exp(5.2*(t-.5));
    float2 ray=float2(.97,.242);
    float2 lens=float2(dot(p,ray),dot(p,float2(-ray.y,ray.x))-.036);
    float2 nearTrail=float2((abs(lens.x)-nearRadius)/(.172*nearRadius+.003),
                            lens.y/(.002+.018*nearRadius));
    light+=smoothstep(.43,.49,t)*burst*3.7*exp(-dot(nearTrail,nearTrail));
    float2 spark=p-float2(.024,-.058)*exp(4.6*(t-.59));
    light+=3.6*exp(-dot(spark,spark)*2720)*exp(-235*(t-.595)*(t-.595));
    // Keep a soft afterimage while the foreground trails fade.
    light+=.115*fog*smoothstep(.49,.61,t)*(1-smoothstep(.74,1.02,t));
    light+=.034*exp(-510*(t-.61)*(t-.61));
    float2 flake=p-float2(-.68,-.29)*exp((t-.607)*5);
    float2 trail=float2(flake.x+.37*flake.y,flake.y-.37*flake.x);
    light+=3*exp(-dot(trail*float2(21,43),trail*float2(21,43)))*smoothstep(.49,.6,t);
    float2 streak=p-float2(.63,.058)*exp(5.3*(t-.71));
    light+=4*exp(-dot(streak,streak)*3600)*smoothstep(.58,.69,t);
    // Scattered light within the plume is strongest close to the optical axis.
    float innerDust=dust(rays,travel*.83,speed*.61,123,53,1/height);
    light+=innerDust*exp(-r*r*8)*(1.4*drift+2.45*burst);
    light+=.115*exp(-9*r*r)*smoothstep(.47,.61,t)*(1-smoothstep(.72,.99,t));
    float exposed=1-exp(-light);
    float edge=smoothstep(.44,.92,r);
    float flank=exp(-18*(p.x+.38)*(p.x+.38));
    exposed+=drift*(.093*flank-.029-.045*edge);
    exposed+=.033*exp(-145*(t-.12)*(t-.12))*(.35+band);
    exposed+=coast*(.017-.035*edge);
    float pivot=.135+.267*burst;
    exposed+=contrast*(.29*(exposed-pivot)+.29*(turbulence-.51)-.022);
    if(t<1.6){
        float lightBand=.16*plume(p,t,float2(.55,-.42),float2(.53,.28),.19,.15)
            -.11*plume(p,t,float2(-.35,.38),float2(.36,.29),.23,.19)
            -.20*plume(p,t,float2(-.18,-.42),float2(.34,.32),.49,.093)
            +.15*plume(p,t,float2(.24,.17),float2(.28,.39),.465,.132)
            +.10*plume(p,t,float2(.83,.24),float2(.26,.57),.48,.12)
            +.11*plume(p,t,float2(-.84,.06),float2(.24,.61),.395,.18)
            -.08*plume(p,t,float2(.025,-.14),float2(.26,.6),.67,.16);
        exposed+=lightBand*(.76+.45*wisps);
        exposed-=.084*plume(p,t,float2(-.30,-.41),float2(.42,.25),1.06,.34);
        exposed+=.066*plume(p,t,float2(.19,.28),float2(.22,.29),1.02,.29);
    }
    return saturate(exposed)*smoothstep(-.035,.20,t)*(1-smoothstep(1.16,2.88,t));
}
// Fine turbulent strands advect along the wind without a closed outline.
float wind(float2 p,float t){
    float a=.92-.47*smoothstep(.79,2.17,t);
    float2 q=mul(float2x2(cos(a),sin(a),-sin(a),cos(a)),p);
    float travel=.87*t-.33*smoothstep(1.25,2.4,t);
    float2 uv=float2(q.x-travel,q.y);
    float warp=field(uv*float2(3.2,8)+t*.31)-.5;
    uv.y+=.10*warp+.024*sin(uv.x*6+t*3);
    float flow=field(uv*float2(4,32));
    float fibers=noise(uv*float2(13,138)+flow*2);
    float plumeWidth=.14+.16*flow;
    float falloff=exp(-pow(abs(uv.y)/plumeWidth,2));
    float dusting=pow(noise(uv*float2(117,310)),10);
    float breaks=.36+.64*noise(uv*float2(7,19)-t*.67);
    float rush=.025+.08*flow*flow+.033*fibers*fibers+.12*dusting;
    rush*=breaks;
    float head=exp(-dot(q-float2(.44,0),q-float2(.44,0))*14);
    float sweep=smoothstep(.76,1.24,t)*(1-smoothstep(1.43,2.45,t));
    // Ripples travel at different speeds along the two edges of the wake.
    float w=.078+.053*smoothstep(1.12,1.85,t);
    float bend=.018*sin(12*q.x-5*t)+.023*warp;
    float edge=abs(uv.y+bend)-w*(.88+.22*flow);
    float outer=exp(-abs(edge)*44);
    float center=exp(-abs(uv.y-.7*bend)*58);
    float lengthMask=smoothstep(-.84,-.26,q.x)*(1-smoothstep(.03,.46,q.x));
    float wake=lengthMask*(.077*outer+.098*center)*(.47+.65*flow);
    float2 grains=float2(uv.x*149,uv.y*352);
    float sparks=pow(noise(grains),13)*(.4+.6*flow);
    wake+=.24*sparks*exp(-abs(uv.y)*2.7);
    return sweep*(rush*falloff+.13*head*flow)+wake*smoothstep(.97,1.37,t)*(1-smoothstep(1.87,2.47,t));
}
// A smooth union forms a liquid bridge only where two surfaces touch.
float mergeDrops(float a,float b,float k){
    float h=saturate(.5+.5*(b-a)/k);
    return lerp(b,a,h)-k*h*(1-h);
}
float pool(float2 p,float t){
    // Two lobes converge across the flow. Their shared seam bends into
    // the middle of the mark as the film pulls away from the tail.
    float gather=smoothstep(1.69,2.48,t);
    float gap=1-gather;
    float a=.68-.49*gather;
    float2 q=mul(float2x2(cos(a),sin(a),-sin(a),cos(a)),p);
    q.x+=.046*gap;
    float ripple=sin(23*q.x-8*t)*sin(15*q.y+5*t);
    q.y+=gap*(.014*ripple+.009*sin(31*q.x+7*t));
    // Inflate two short lenses before the wake stretches them.
    float stretch=smoothstep(1.19,1.91,t)*gap;
    float2 shape=float2(1.08+2.01*stretch,.89-.34*stretch);
    float swell=.72+.28*smoothstep(1.06,1.58,t);
    shape*=swell;
    float2 top=(q-float2(-.088,-.105)*gap)/shape;
    float2 bottom=(q-float2(.052,.105)*gap)/shape;
    float d=mergeDrops(length(top)-.118,length(bottom)-.128,.012+.024*gather);
    return d+.006*ripple+.006*(noise(q*25+t*2)-.5);
}
// Nearby drops pass through the focal plane at different times.
// The bright arc follows the deforming surface normal.
float lensDrop(float2 p,float age,float2 center,float2 velocity,float2 radius,float phase){
    if(abs(age)>.32) return 0;
    float2 q=(p-center-age*velocity)/radius;
    if(dot(q,q)>2.8) return 0;
    float a=atan2(q.y,q.x);
    float d=length(q)-1+.043*sin(3*a+phase+age*7)+.026*sin(5*a-age*17);
    float focus=exp(-age*age*156);
    float rim=exp(-abs(d)*(4+21*focus));
    float arc=pow(saturate(.5+.5*cos(2*a+phase+age*8)),4);
    float shine=exp(-length(q-float2(.22,-.13))*17);
    float innerArc=exp(-abs(d+.16+.09*sin(a*3+age*16))*17);
    shine+=.56*innerArc*pow(saturate(cos(a+phase+age*7)),6);
    // Transmit the scene through the film and gather light on its lower lip.
    float film=1-smoothstep(-.13,.03,d);
    float2 spot=(q-float2(.14*sin(phase+age*5),.55))*float2(3,4);
    float caustic=exp(-dot(spot,spot));
    float lip=exp(-abs(d+.23)*8)*smoothstep(.36,.85,q.y);
    return focus*(rim*(.075+1.22*arc)+.36*shine+
                  film*(.089+.061*length(q)+.42*caustic+.31*lip));
}
float spray(float2 p,float t){
    float s=smoothstep(1.5,1.58,t)*lensDrop(p,t-1.618,float2(-.74,.092),float2(-1.22,.7),float2(.083,.085),.9);
    s+=lensDrop(p,t-1.69,float2(.42,-.22),float2(-1.21,-.77),float2(.079,.085),2.4);
    s+=smoothstep(1.5,1.59,t)*lensDrop(p,t-1.64,float2(.77,-.09),float2(-.63,-.66),float2(.078,.087),1.1);
    float2 passing=p-float2(.54,-.20)-float2(-.95,-.54)*(t-1.98);
    s+=lensDrop(passing,t-1.98,0,0,float2(.068,.054),.4);
    float glint=exp(-abs(passing.y+.87*passing.x)*423);
    s+=.95*glint*exp(-dot(passing,passing)*380-136*(t-1.98)*(t-1.98));
    float2 beam=p-float2(.48,.35);
    float shaft=exp(-dot(beam,beam)*6)*exp(-26*(t-1.455)*(t-1.455));
    s+=.068*plume(p,t,float2(.1,.07),float2(.67,.38),1.615,.107);
    return s+shaft*(.174+.185*field(p*7+t));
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
    // Continue the forward dolly and roll through the liquid transition.
    // Integrate the ease out so the camera stops without a velocity jump.
    float ct=clamp(t-.67,0,1.75);
    float ramp=saturate(ct/.35);
    float flight=ct*ramp*(1-.5*ramp);
    float brake=saturate((ct-1.33)/.42);
    flight-=.21*brake*brake;
    float roll=.27*flight;
    float2 axis=mul(float2x2(cos(roll),-sin(roll),sin(roll),cos(roll)),p);
    float space=0;
    if(t<2.88) space=sky(axis*exp(-.91*flight)+float2(.012,.029)*smoothstep(.05,.82,t),t);
    if(t>.76 && t<2.72){
        space*=1-.58*smoothstep(.87,1.24,t);
        space+=wind(p,t);
        space+=.84*spray(p,t);
    }
    if(t<1.07)return float4(space.xxx,1);
    if(t>=5.98){
        float glow=smoothstep(6.05,10.42,t)*(1-smoothstep(10.47,11.04,t));
        float2 mark=(p+float2(0,.078))*float2(.98,1.38);
        return float4(ribbon(mark,1.3+.23*t,1.1/height,0,.39*glow),1-smoothstep(10.79,11.22,t));
    }
    if(t>4.22) return float4(ribbon(p*float2(.83,1.08),1.48+1.74*(t-3),1/height,0,.93)*(1-smoothstep(5.32,5.96,t)),1);
    float lift=smoothstep(1.07,1.43,t);
    float wet=1-smoothstep(3.21,3.75,t);
    float2 v=float2(p.x+.25,p.y-.17*p.x);
    float cloud=field(v*4-t*.1);
    float haze=exp(-dot(v*float2(1.32,4.9),v*float2(1.32,4.9)));
    float curtain=smoothstep(2.17,2.99,t)*(1-smoothstep(3.47,4.04,t));
    float base=(.037+haze*(.058+.18*cloud)+.05*exp(-length(v)*6))*(1-smoothstep(3.39,4.03,t));
    base+=curtain*(.018+.113*haze*cloud+.044*smoothstep(-.1,.66,-p.x));
    float rimFog=exp(-abs(p.y-.42*p.x)*9);
    base+=rimFog*(.024+.035*cloud)*exp(-17*(t-2.35)*(t-2.35));
    base+=.036*plume(p,t,float2(-.31,0),float2(.52,.25),3.23,.23);
    base+=.028*plume(p,t,float2(.43,.24),float2(.63,.41),3.65,.21);
    float2 halo=p+float2(.1,.03);
    base+=.056*exp(-dot(halo,halo)*14)*smoothstep(2.14,2.55,t)*(1-smoothstep(2.82,3.24,t));
    // A smooth wash keeps the splash in focus as it settles.
    float wash=smoothstep(2.47,3.34,t);
    float softLight=.086+.161*exp(-p.y*p.y*8)*smoothstep(.47,1.98,1-p.x);
    base=lerp(base,softLight*(1-smoothstep(3.47,4.04,t)),wash);
    float2 glimmer=p-float2(.46,-.28)-float2(.12,-.06)*(t-3.2);
    base+=curtain*.66*exp(-dot(glimmer,glimmer)*11700);
    float captionHaze=exp(-dot(float2(p.x*3.5,(p.y-.19)*10),float2(p.x*3.5,(p.y-.19)*10)));
    base+=.071*captionHaze*smoothstep(2.66,3.15,t)*(1-smoothstep(3.31,3.99,t));
    base-=.048*plume(p,t,float2(-.48,.39),float2(.70,.25),2.68,.48)
         +.036*plume(p,t,float2(-.03,-.44),float2(.77,.24),2.7,.46);
    base+=.093*plume(p,t,float2(-.29,-.04),float2(.21,.16),2.63,.35);
    float3 c=space+max(base,0)*smoothstep(1.36,2.7,t);
    // Carry the residual camera drift into the resolving liquid.
    float settle=smoothstep(2.48,3.74,t);
    float2 current=p*(1+.22*(1-settle));
    float2 m=current*float2(.83,1.08);
    if(t>=2.7 && (abs(p.x)>.44 || abs(p.y)>.39)) return float4(c,1);
    float2 waves=float2(field(p*7+t*1.7),field(p*8-t*1.55))-.5;
    m+=wet*(waves*.048+.008*float2(sin(26*p.y+t*6),cos(28*p.x+t*5)));
    // Collapse a liquid lens into two lobes before the metal surface resolves.

    float fold=smoothstep(2.46,2.85,t);
    float pinch=smoothstep(2.77,3.09,t);
    float form=smoothstep(2.66,3.12,t);
    float turn=.31;
    float2 local=mul(float2x2(cos(turn),-sin(turn),sin(turn),cos(turn)),m);
    local.y+=.008*fold*(1-pinch);
    float2 oval=local/float2(.186+.013*fold,.132-.050*fold+.014*fold*(1-pinch));
    // Bend the ridge toward the final crossing while the neck contracts.
    oval.y+=pinch*pinch*.85*sin(oval.x*2.7);
    float polar=atan2(oval.y,oval.x);
    float wobble=.026*sin(5*polar+t*11)+.018*sin(11*polar-t*14)+.017*sin(17*polar+21*t);
    float neck=1.0-pinch*pinch*exp(-oval.x*oval.x*7);
    float d=length(float2(oval.x,oval.y/max(.08,neck)))-1+wobble;
    // Keep the same refractive boundary as the joined sphere flattens.
    float flatten=smoothstep(2.15,2.68,t);
    float liquidDistance=pool(p,t);
    d=lerp(liquidDistance/.131,d,flatten);
    float focus=smoothstep(2.01,2.59,t);
    float arc=atan2(p.y,p.x);
    float causticLight=.5+.5*sin(arc*3+t*5);
    float surface=exp(-abs(d)*(6+focus*19));
    float reflection=exp(-abs(d+.105)*34)*pow(causticLight,3);
    float hazeEdge=exp(-abs(d)*2.4);
    float speckle=noise(p*float2(87,134)+t*3);
    float rim=(.195+.195*focus)*surface+.27*focus*reflection+.024*hazeEdge;
    // Grazing arcs travel over the joined drop while the liquid settles.
    float waveFront=d+.26+.066*sin(arc*3+9*t);
    float glint=pow(saturate(.5+.5*cos(2*arc-7*t)),4);
    rim+=focus*glint*(.41*exp(-abs(waveFront)*22)+.33*surface);
    rim*=.49+.45*causticLight+.57*speckle;
    float split=smoothstep(2.04,2.27,t)*(1-smoothstep(2.37,2.67,t));
    float arcs=smoothstep(.04,.72,cos(arc*2.7-3*t));
    rim*=lerp(1,.12+1.65*arcs,split);
    c+=lift*(1-flatten)*rim;

    float wetEdge=exp(-abs(d)*50)+.83*exp(-abs(d+.091)*42);
    float groove=oval.y+.075*sin(4*oval.x+5*t)-.055+.14*split*sin(oval.x*3.3);
    float inner=length(float2(oval.x*1.28,groove*(3.12-1.03*fold)))-.94;
    float filaments=1.53*exp(-abs(inner)*27)+.88*exp(-abs(inner+.115)*36);
    filaments+=fold*.48*exp(-abs(inner+.26+.08*sin(10*oval.x+t*7))*27);
    filaments*=smoothstep(2.13,2.4,t)*(1-pinch);
    float meniscus=exp(-abs(d+.22+.055*sin(polar*6+7*t))*34);
    meniscus+=.71*exp(-abs(d+.32+.067*sin(4*polar-9*t))*27);
    float sprayLight=.64+.47*noise(local*83+t*4);
    float eddy=abs(d+.18+.09*sin(polar*8+11*t)+.036*sin(polar*19-23*t));
    float foam=exp(-eddy*36)*fold;
    float reflections=exp(-abs(inner+.35+.052*sin(20*polar+7*t))*17);
    float caustics=(wetEdge*lerp(1,arcs,split)+filaments+.68*meniscus*fold+.57*foam)*sprayLight;
    caustics+=.48*reflections*fold*(1-pinch);
    float film=1-smoothstep(-.18,.12,d);
    float transmitted=.042+.065*exp(-abs(d+.26)*4)*(.45+.55*causticLight);
    c+=lift*(1-form)*film*transmitted;
    c+=flatten*(1-form)*(.69*caustics*(.73+.61*noise(local*275+t*4))+.055*exp(-abs(d)*5));
    c+=ribbon(m,1.48+1.74*(t-3),1/height,wet,form*(.93+.025*wet));
    if(t>2.37 && t<3.92){
        float2 trail=current*.82;
        // A larger bead catches the key light just before the mark settles.
        float2 lens=(trail-float2(-.046-.16*(t-2.76),-.175-.03*sin(t*17)))/.017;
        float lr=length(lens);
        float2 glint=lens-float2(.23,-.19);
        c+=smoothstep(2.71,2.94,t)*(1-smoothstep(3.09,3.24,t))*
            (.58*exp(-abs(lr-.89)*12)+.91*exp(-dot(glint,glint)*17)+.12*exp(-lr)+.07*saturate(1-lr));
        trail.x+=.014*sin(p.y*10+t*3)*(1-smoothstep(2.65,3.13,t));
        float b=t-.52;
        float clearText=smoothstep(.017,.055,length(float2(max(abs(p.x)-.15,0),p.y-.193)));
        c+=1.54*clearText*(1-smoothstep(3.24,3.67,t))*(beads(trail,b,0)+beads(trail,b,1)+beads(trail,b,2));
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
