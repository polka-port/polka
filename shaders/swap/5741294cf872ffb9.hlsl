// One flag per 8x8 tile: whether any of its pixels (four texels each) has something in both pictures.
// The original has all 64 threads raise the shared flag one after the other, between 3 group barriers.
// Here each wave finds its own answer and only its first lane touches the flag: 2 group barriers, 2 shared writes in place of 64.
cbuffer Frame : register(b0) { uint4 frame[2]; }
cbuffer User : register(b128, space1) { uint4 user[4]; }
ByteAddressBuffer view : register(t128, space1);
Texture2D<float4> first : register(t0, space2);
Texture2D<float4> second : register(t1, space2);
SamplerState taken : register(s0);
RWTexture2D<float4> flags : register(u0, space2);

groupshared uint raised;

[WaveSize(32)]
[numthreads(64, 1, 1)]
void main(uint3 group : SV_GroupID, uint index : SV_GroupIndex) {
    if (index == 0) {
        raised = 0;
    }
    uint mine = 0;
    if (user[3].x != 0) {
        float2 texel = asfloat(view.Load2(76 + ((frame[1].z << 2) & 12)));
        uint2 at = group.xy * 8 + uint2(index & 7, (index >> 3) & 7);
        float2 uv = (float2(at) + 0.5) * (texel + texel);
        float4 a = first.Gather(taken, uv);
        float4 b = second.Gather(taken, uv);
        bool4 both = and(a * a > 0.0, abs(b) > 0.0);
        mine = any(both) ? 1u : 0u;
    }
    bool any_ = WaveActiveAnyTrue(mine != 0);
    GroupMemoryBarrierWithGroupSync();
    if (any_ && WaveIsFirstLane()) {
        InterlockedOr(raised, 1u);
    }
    GroupMemoryBarrierWithGroupSync();
    if (index == 0) {
        flags[group.xy] = float(raised);
    }
}
