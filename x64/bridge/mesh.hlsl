// A group consumes one instance. Output is an array of 32-triangle
// meshlets. Keep the original object-to-world transform and local positions.
cbuffer C : register(b0) {
    uint run, arrayOffset, poolBytes, capacity;
    float4 right, up, back, eye, lens;
};
RWByteAddressBuffer instances : register(u0);
RWByteAddressBuffer positions : register(u1);
RWByteAddressBuffer dst : register(u2);
// The TLAS already stores camera-relative translations. Reject a triangle
// only when all three vertices lie beyond the same clip plane.
uint outside(uint3 local, float4 x,float4 y,float4 z) {
    float4 v=float4(asfloat(local),1);
    float3 p=float3(dot(x,v),dot(y,v),dot(z,v));
    float w=-dot(back.xyz,p), u=dot(right.xyz,p)*lens.x, h=dot(up.xyz,p)*lens.y;
    return (u < -w ? 1u:0u) | (u > w ? 2u:0u) | (h < -w ? 4u:0u)
        | (h > w ? 8u:0u) | (w < lens.z ? 16u:0u) | (w > lens.w ? 32u:0u);
}
groupshared uint first,base,tris,live;
[numthreads(128,1,1)]
void main(uint3 gid:SV_GroupID, uint t:SV_GroupIndex) {
    if (!run) {
        if (!t) {
            dst.Store4(0,uint4(0,0,0,0));
            dst.Store4(16,asuint(right)); dst.Store4(32,asuint(up));
            dst.Store4(48,asuint(back)); dst.Store4(64,asuint(eye)); dst.Store4(80,asuint(lens));
        }
        return;
    }
    uint a=gid.x*64;
    if (!t) {
        first=capacity; tris=0; base=0;
        uint p=positions.Load(arrayOffset+gid.x*4);
        uint2 tag0=instances.Load2(a+48);
        if ((tag0.x>>24)!=0 && p<=poolBytes-12 && (p&3)==0) {
            uint n=positions.Load(p);
            if (n>0 && n<=65535 && (n+2)*4<=poolBytes-p) {
                base=p+(n+2)*4;
                tris=positions.Load(base-4);
                if (tris>0 && tris<=(poolBytes-base)/36) {
                    uint prev;
                    dst.InterlockedAdd(4,tris,prev);
                    dst.InterlockedAdd(8,1,prev);
                } else { tris=0; }
            }
        }
    }
    GroupMemoryBarrierWithGroupSync();
    float4 x=asfloat(instances.Load4(a)),y=asfloat(instances.Load4(a+16)),z=asfloat(instances.Load4(a+32));
    uint2 tag=instances.Load2(a+48);
    for (uint it=0;it<tris;it+=128) {
        uint k=it+t;
        uint s=base+k*36;
        uint3 v0=0,v1=0,v2=0;
        bool keep=false;
        if (k<tris) {
            v0=positions.Load3(s); v1=positions.Load3(s+12); v2=positions.Load3(s+24);
            keep=(outside(v0,x,y,z)&outside(v1,x,y,z)&outside(v2,x,y,z))==0;
        }
        if (!t) live=0;
        GroupMemoryBarrierWithGroupSync();
        uint lane=0;
        if (keep) InterlockedAdd(live,1,lane);
        GroupMemoryBarrierWithGroupSync();
        if (!t && live) {
            uint prev;
            dst.InterlockedAdd(0,(live+31)/32,first);
            dst.InterlockedAdd(12,live,prev);
        }
        GroupMemoryBarrierWithGroupSync();
        uint group=first+lane/32;
        if (keep && group<capacity) {
            uint off=2048+group*1216;
            if (!(lane&31)) {
                dst.Store4(off,asuint(x)); dst.Store4(off+16,asuint(y)); dst.Store4(off+32,asuint(z));
                dst.Store4(off+48,uint4(min(live-lane,32),tag,gid.x));
            }
            uint d=off+64+(lane&31)*36;
            dst.Store3(d,v0); dst.Store3(d+12,v1); dst.Store3(d+24,v2);
        }
        GroupMemoryBarrierWithGroupSync();
    }
}
