// Three smaller copies of an 8x8 tile of a two-channel picture, one group of 64 threads (two waves of 32) per tile.
// The original hands the four quarter-size values to all threads through one shared word, one value at a time: 8 turns, 17 group barriers.
// Here each of the four threads that has one puts it in its own place: 2 group barriers. The sums are taken in the same order.
cbuffer User : register(b128, space1) { float2 scale; float level; }
Texture2D<float4> source : register(t0, space2);
SamplerState taken : register(s0);
RWTexture2D<float4> eighth : register(u0, space2);
RWTexture2D<float4> whole : register(u1, space2);
RWTexture2D<float4> quarter : register(u2, space2);
RWTexture2D<float4> half_ : register(u3, space2);

groupshared uint next;
groupshared float2 corner[4];

[WaveSize(32)]
[numthreads(64, 1, 1)]
void main(uint3 group : SV_GroupID) {
    uint lane = WaveGetLaneIndex();
    next = 0;
    GroupMemoryBarrierWithGroupSync();
    uint got;
    InterlockedAdd(next, lane == 0 ? 32u : 0u, got);
    uint index = WaveReadLaneFirst(got) + lane;
    uint2 at = group.xy * 8 + uint2(index & 7, (index >> 3) & 7);
    float2 v = source.SampleLevel(taken, scale * (float2(at) + 0.5), level).xy;
    float2 two = 0.25 * (WaveReadLaneAt(v, lane ^ 1) + v + WaveReadLaneAt(v, lane ^ 8) + WaveReadLaneAt(v, lane ^ 9));
    float2 four = 0.25 * (two + WaveReadLaneAt(two, lane ^ 2) + WaveReadLaneAt(two, lane ^ 16) + WaveReadLaneAt(two, lane ^ 18));
    uint local = index & 63;
    if ((local & 27) == 0) {
        corner[(local >> 2 & 1) | (local >> 4 & 2)] = four;
    }
    GroupMemoryBarrierWithGroupSync();
    whole[at] = v.xyxx;
    half_[at >> 1] = two.xyxx;
    quarter[at >> 2] = four.xyxx;
    eighth[at >> 3] = (0.25 * (((corner[1] + corner[0]) + corner[2]) + corner[3])).xyxx;
}
