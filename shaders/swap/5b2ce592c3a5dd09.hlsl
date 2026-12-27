// A picture taken at half its texel step into 8x8 tiles, and three smaller copies of it (three channels).
// One group of 64 threads (two waves of 32) per tile. The original keeps the tile in shared memory and makes each smaller copy from
// it in turn: 14 group barriers. Here a wave makes the first two copies from its own lanes and only the four values of the last one
// cross between the waves: 2 group barriers. Each sum has the same four values.
cbuffer User : register(b128, space1) { float4 user[84]; }
Texture2D<float4> source : register(t0, space2);
SamplerState taken : register(s0);
RWTexture2D<float4> whole : register(u0, space2);
RWTexture2D<float4> quarter : register(u1, space2);
RWTexture2D<float4> eighth : register(u2, space2);
RWTexture2D<float4> half_ : register(u3, space2);

groupshared uint next;
groupshared float3 corner[4];

[WaveSize(32)]
[numthreads(64, 1, 1)]
void main(uint3 group : SV_GroupID) {
    uint lane = WaveGetLaneIndex();
    next = 0;
    GroupMemoryBarrierWithGroupSync();
    uint got;
    InterlockedAdd(next, lane == 0 ? 32u : 0u, got);
    uint index = WaveReadLaneFirst(got) + lane;
    uint local = index & 63;
    uint2 at = group.xy * 8 + uint2(index & 7, (index >> 3) & 7);
    float2 uv = (user[83].w * (float2(at) + 0.5)) * 2.0;
    // (The slopes as the original takes them: from the first three lanes of each four.)
    uint four = lane & ~3u;
    float2 base = WaveReadLaneAt(uv, four);
    float3 v = source.SampleGrad(taken, uv, WaveReadLaneAt(uv, four | 1) - base, WaveReadLaneAt(uv, four | 2) - base).xyz;
    whole[at] = float4(v, 0.0);
    float3 two = 0.25 * (((WaveReadLaneAt(v, lane ^ 8) + v) + WaveReadLaneAt(v, lane ^ 1)) + WaveReadLaneAt(v, lane ^ 9));
    float3 fourth = 0.25 * (((WaveReadLaneAt(two, lane ^ 16) + two) + WaveReadLaneAt(two, lane ^ 2)) + WaveReadLaneAt(two, lane ^ 18));
    if ((local & 27) == 0) {
        corner[((local >> 2) & 1) | ((local >> 4) & 2)] = fourth;
    }
    GroupMemoryBarrierWithGroupSync();
    if ((local & 9) == 0) {
        half_[at >> 1] = float4(two, 0.0);
    }
    if ((local & 27) == 0) {
        quarter[at >> 2] = float4(fourth, 0.0);
    }
    if (local == 0) {
        eighth[at >> 3] = float4(0.25 * (((corner[2] + corner[0]) + corner[1]) + corner[3]), 0.0);
    }
}
