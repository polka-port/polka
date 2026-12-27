// Smallest and largest (x: least, y: most) of two pictures' fourth level into 8x8 tiles, and three smaller copies of each.
// One group of 64 threads (two waves of 32) per tile. The original hands the quarter-size values to all threads through one shared
// word, one at a time: 16 turns, 33 group barriers. Here each of the four threads that has them puts them in its own place:
// 2 group barriers.
cbuffer User : register(b128, space1) { float4 user[22]; }
Texture2D<float4> first : register(t0, space2);
Texture2D<float4> second : register(t1, space2);
SamplerState taken : register(s0);
RWTexture2D<float4> first0 : register(u0, space2);
RWTexture2D<float4> first3 : register(u1, space2);
RWTexture2D<float4> second0 : register(u2, space2);
RWTexture2D<float4> second2 : register(u3, space2);
RWTexture2D<float4> second1 : register(u4, space2);
RWTexture2D<float4> second3 : register(u5, space2);
RWTexture2D<float4> first2 : register(u6, space2);
RWTexture2D<float4> first1 : register(u7, space2);

groupshared uint next;
groupshared float4 corner[4];

float2 both(float2 a, float2 b) {
    return float2(min(a.x, b.x), max(a.y, b.y));
}

float4 both4(float4 a, float4 b) {
    return float4(both(a.xy, b.xy), both(a.zw, b.zw));
}

// Four texels of the fourth level around a place: the least of x and the most of y.
float2 four(Texture2D<float4> t, float2 low, float2 high) {
    uint w, h, levels;
    t.GetDimensions(0, w, h, levels);
    t.GetDimensions(min(3u, levels - 1), w, h, levels);
    precise float2 shift = float2(0.001953125 / float(w), 0.001953125 / float(h));
    precise float2 a = low + shift, b = high + shift;
    float2 s1 = t.SampleLevel(taken, float2(b.x, a.y), 3.0).xy;
    float2 s2 = t.SampleLevel(taken, a, 3.0).xy;
    float2 s3 = t.SampleLevel(taken, float2(a.x, b.y), 3.0).xy;
    float2 s4 = t.SampleLevel(taken, b, 3.0).xy;
    return both(both(both(s2, s1), s3), s4);
}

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
    int2 at = int2(group.xy * 8 + uint2(index & 7, (index >> 3) & 7));
    precise float2 inverse = float2(1.0 / float(int(user[21].x) >> 6), 1.0 / float((int(user[21].y) >> 6) << 2));
    precise float2 here = float2(at << 1), there = here + 1.0;
    precise float2 scaled0 = here * inverse, scaled1 = there * inverse;
    float2 low = float2(here.x == 0.0 ? 0.0 : scaled0.x, here.y == 0.0 ? 0.0 : scaled0.y);
    float2 high = float2(there.x == 0.0 ? 0.0 : scaled1.x, there.y == 0.0 ? 0.0 : scaled1.y);
    float2 f0 = four(first, low, high), s0 = four(second, low, high);
    first0[at] = f0.xyxx;
    second0[at] = s0.xyxx;
    float4 v0 = float4(f0, s0);
    float4 v1 = both4(both4(both4(v0, WaveReadLaneAt(v0, lane ^ 1)), WaveReadLaneAt(v0, lane ^ 8)), WaveReadLaneAt(v0, lane ^ 9));
    float4 v2 = both4(both4(both4(v1, WaveReadLaneAt(v1, lane ^ 2)), WaveReadLaneAt(v1, lane ^ 16)), WaveReadLaneAt(v1, lane ^ 18));
    if ((local & 27) == 0) {
        corner[((local >> 2) & 1) | ((local >> 4) & 2)] = v2;
    }
    GroupMemoryBarrierWithGroupSync();
    if ((local & 9) == 0) {
        first1[at >> 1] = v1.xyxx;
        second1[at >> 1] = v1.zwzz;
    }
    if ((local & 27) == 0) {
        first2[at >> 2] = v2.xyxx;
        second2[at >> 2] = v2.zwzz;
    }
    if (local == 0) {
        float4 v3 = both4(corner[3], both4(both4(corner[0], corner[1]), corner[2]));
        first3[at >> 3] = v3.xyxx;
        second3[at >> 3] = v3.zwzz;
    }
}
