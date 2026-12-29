// A continuation of the glass reflection: find the surface at the engine's
// distance, connect it to the sun and integrate its indirect incident light.
// Keep the engine's emission, sky, cut-outs and material effects when the
// second traversal cannot establish a reliable diffuse surface.
#define REFLECTED 1
#include "gi.hlsl"

float3 unpack(uint x) {
    return float3(x&511u,(x>>9)&511u,(x>>18)&511u)*exp2(float(x>>27)-24.0);
}
float3 oct_normal(uint packed) {
    float2 o = float2(packed&4095u,(packed>>12)&4095u) * (2.0/4095.0) - 1.0;
    float z=1.0-abs(o.x)-abs(o.y);
    float t=saturate(-z);
    return normalize(float3(o+select(o>=0,-t,t),z));
}
void plot(uint2 p,float3 c) {
    if (mode!=0u) image.Store(4u*(p.y*2560u+p.x),as_pixel(c));
}
float mean_light(float3 x){return dot(x,float3(0.2126,0.7152,0.0722));}
float measure(float v){return saturate((log2(max(v,0.00024414))+12.0)/24.0);}
float3 tone(float3 c){return pow(saturate(c/(1.0+c)),0.45454545);}
[RootSignature(SUN_RS)]
[numthreads(8,8,1)]
void main(uint3 id:SV_DispatchThreadID) {
    uint2 p=id.xy;
    if(any(p>=uint2(2560,1440)))return;
    uint frame=ud[0].y;
    uint packet=(mode!=0u ? 2560u*1440u*4u : 0u)+((frame&255u)<<8u);
    plot(p,0.055);
    if(any(image.Load2(packet)!=uint2(frame,0x52524d31u)))return;
    // Read only a packet from this frame and the same two structure builds.
    if(any(image.Load4(packet+128u)!=table_lists.Load4(ud[0].x+4u*18u)) ||
       any(image.Load4(packet+144u)!=table_lists.Load4(ud[0].x+4u*22u))){
        plot(p,float3(0.22,0.0,0.02));return;
    }
    Texture2D<uint2> layers = ResourceDescriptorHeap[slot_at(0)];
    Texture2D<float2> distance = ResourceDescriptorHeap[slot_at(1)];
    Texture2D<uint> owners = ResourceDescriptorHeap[slot_at(2)];
    RWTexture2D<uint> target = ResourceDescriptorHeap[slot_at(3)];
    uint2 layer=layers[p];
    float d=asfloat(layer.y);
    if((layer.x&0xffffffu)==0u || !(d>0.0))return;
    uint word=owners[p];
    float t=distance[p].x;
    if(word==0xffffffffu || (word & 0xa0000000u)!=0x80000000u || !(t>0.06 && t<95.0)) {plot(p,float3(0.055,0.05,0.20));return;}
    // The glass pass binds its own camera block. Addresses can differ.
    // Compare the two ray bases in world space, then use the glass lens.
    View camera=direct(4);
    float4 a=f4(camera,8u),b=f4(camera,24u);
    float3 c=f3(camera,40u);
    float4 da=abs(a-asfloat(image.Load4(packet+16u)));
    float4 db=abs(b-asfloat(image.Load4(packet+32u)));
    float3 dc=abs(c-asfloat(image.Load3(packet+48u)));
    if(any(f2(camera,68u)!=float2(2560,1440)) || !all(da<0.003) || !all(db<0.003) || !all(dc<0.003)){
        plot(p,float3(0.05,0.54,0.72));return;
    }
    float z=a.x/((a.y+1.0)-d);
    if(slot_at(6)!=0u) {
        Texture2D<float> linear_depth = ResourceDescriptorHeap[slot_at(6)];
        z=linear_depth[p];
    }
    if(!(z>0.0 && z<65.0)) {plot(p,0.12);return;}
    float2 clip=mad((float2(p)+0.5)/float2(2560,1440),float2(2,-2),float2(-1,1));
    float3 eye_ray=float3(dot(float3(a.zw,b.x),float3(clip,1)),dot(b.yzw,float3(clip,1)),dot(c,float3(clip,1)));
    float3 n=oct_normal(word);
    precise float3 origin=z*eye_ray; origin-=origin*0.0005000000237487257;
    float3 dir=reflect(normalize(eye_ray),n);
    if(!all(isfinite(dir)) || !all(isfinite(origin)))return;
    records=direct(5);
    float tol=0.06+0.004*t;
    Surface hit=surface(origin,dir,t+tol);
    uint show=mode==6u ? ((frame/46u)%5u)+1u : mode;
    float3 original=unpack(target[p]);
    if(show==2u) {plot(p,tone(original));return;}
    if(gi_unknown || hit.why==1u || abs(t-hit.t)>tol){
        plot(p,gi_unknown ? float3(0.94,0.14,0.55) : hit.why==1u ? float3(0.78,0.16,0.05) : float3(0.95,0.7,0.0));
        return;
    }
    if(hit.why!=0u || !all(isfinite(hit.colour))) {
        plot(p,hit.why==2u ? float3(0.5,0.2,0.87) : float3(0.1,0.65,0.94));
        return;
    }
    if(show==3u){plot(p,sqrt(hit.colour));return;}
    float3 sun=-asfloat(image.Load3(packet+64u));
    float3 incoming=asfloat(image.Load3(packet+80u));
    float3 scale=asfloat(image.Load3(packet+96u));
    if(!all(isfinite(sun)) || !all(isfinite(incoming)) || !all(isfinite(scale)) ||
        dot(sun,sun)<0.5 || any(incoming<0.0) || any(scale.xy<=0.0)){plot(p,0.34);return;}
    sun=normalize(sun);
    float3 spot=origin+dir*hit.t;
    float nl=saturate(dot(hit.normal,sun));
    float shadow=nl>0.0 ? visibility(spot,hit.normal,sun,length(spot)) : 0.0;
    if (shadow<0.0 || gi_unknown){plot(p,float3(0.8,0.15,0.4));return;}
    float3 indirect=0;
    bool cached=false;
    uint4 probes=image.Load4(packet+112u);
    // The GPU maintains ordering between gather and glass. These descriptors
    // are the live frame's ring slots, held through the frame fence.
    if (all(probes!=0u) && scale.z>0.0 && scale.z<65504.0) {
        View constants={probes.x,0u};
        View table={probes.y,0u};
        View sh={probes.z,0u};
        cached=cached_light(constants,table,sh,probes.w,
            spot+hit.normal*max(0.05,0.0018*length(spot)),hit.normal,indirect);
    }
    float3 direct_sun=incoming*(nl*shadow*scale.x*scale.y);
    float3 bounce=cached ? indirect*(scale.z*scale.y) : 0.0;
    float3 value=max(0.0,hit.colour*(direct_sun+bounce)*0.318309873);
    if(!all(isfinite(value)))return;
    if(show!=0u) {
        float3 result=cached ? float3(0.1,0.95,0.2) : float3(0.9,0.9,0.9);
        if (show==4u) result=tone(value);
        if (show==5u) result=float3(measure(mean_light(original)),measure(mean_light(value)),shadow);
        plot(p,result);return;
    }
    if (!cached) return;
    // Keep directional and emissive components in the shaded sample. A
    // bounded diffuse update cannot turn a dark sky hit into a light source.
    float Y=mean_light(original);
    float Yd=mean_light(value);
    float3 estimate=value*min(1.0,(4.0*Y+0.15)/max(Yd,1e-6));
    float confidence=saturate(1.0-abs(t-hit.t)/tol)*0.7;
    target[p]=pack_rgb9e5(min(lerp(original,estimate,confidence),65408.0));
}
