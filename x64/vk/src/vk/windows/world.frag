#version 460
layout(location=0) in vec3 normal;
layout(location=1) in float linearZ;
layout(location=0) out vec4 color;
layout(set=0,binding=1) uniform sampler samplers[3];
layout(set=0,binding=3) uniform texture2D maps[2];
layout(push_constant) uniform View { vec2 pixel; float textured; } view;

void main(){
    vec3 N=normalize(normal);
    // A daylight approximation until the atmospheric passes are ported.
    vec3 sun=normalize(vec3(.47,-.65,.60));
    vec3 haze=vec3(.91,.90,.88);
    if (linearZ<0.) {
        float height=pow(max(N.z,0.),.52);
        vec3 sky=mix(haze,vec3(.27,.56,.87),height);
        float toward=max(0.,dot(N,sun));
        sky+=vec3(.38,.30,.21)*pow(toward,12.)+vec3(1,.86,.58)*pow(toward,1600.);
        color=vec4(sky,1.);
        return;
    }
    float key=abs(dot(N,sun));
    vec3 lit=vec3(.16,.19,.24)+key*vec3(.68,.63,.57);
    if (view.textured>0.) {
        // Current frame's pre-light sRGB colour. This is a screen-space
        // material input; it contains no finished lighting or UI.
        vec3 base=textureLod(sampler2D(maps[1],samplers[2]),gl_FragCoord.xy*view.pixel,0.).rgb;
        if (max(base.r,max(base.g,base.b))<.008) discard;
        vec3 light=vec3(.53,.59,.68)+vec3(.90,.78,.63)*key;
        lit=pow(pow(base,vec3(2.2))*light,vec3(1./2.2));
    }
    color=vec4(mix(lit,haze,1-exp(-max(linearZ,0)*.002)),1);
}
