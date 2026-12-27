// Smallest and largest of a two-channel picture (x: least, y: most) in 8x8 tiles, twice: once of each texel with its four
// neighbours, once of the texels as they are; and three smaller copies of each. One group of 64 threads (two waves of 32) per tile.
// The original hands the quarter-size values to all threads through one shared word, one at a time: 16 turns, 33 group barriers.
// Here each of the four threads that has them puts them in its own place: 2 group barriers.
cbuffer User : register(b128, space1) { int2 rows; }
cbuffer Other : register(b129, space1) { float4 other[22]; }
Texture2D<float4> source : register(t0, space2);
RWTexture2D<float4> spread0 : register(u0, space2);
RWTexture2D<float4> spread3 : register(u1, space2);
RWTexture2D<float4> plain2 : register(u2, space2);
RWTexture2D<float4> plain1 : register(u3, space2);
RWTexture2D<float4> plain3 : register(u4, space2);
RWTexture2D<float4> spread2 : register(u5, space2);
RWTexture2D<float4> spread1 : register(u6, space2);

groupshared uint next;
groupshared float4 corner[4];

float2 both(float2 a, float2 b) {
    return float2(min(a.x, b.x), max(a.y, b.y));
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
    int first = rows.x >> 3, last = rows.y >> 3;
    int right = (int(other[21].x) >> 3) - 1;
    int2 at = int2(group.x * 8 + (index & 7), first + int(group.y * 8) + int((index >> 3) & 7));
    int x = min(right, max(0, at.x)), xl = min(right, max(0, at.x - 1)), xr = min(right, max(0, at.x + 1));
    int y = min(last, max(first, at.y)), yu = min(last, max(first, at.y - 1)), yd = min(last, max(first, at.y + 1));
    float2 a = both(float2(3.402823466e+38, -3.402823466e+38), source.Load(int3(x, yu, 0)).xy);
    float2 b = source.Load(int3(xl, y, 0)).xy;
    float2 c = source.Load(int3(x, y, 0)).xy;
    float2 d = source.Load(int3(xr, y, 0)).xy;
    float2 e = source.Load(int3(x, yd, 0)).xy;
    float2 s0 = both(both(e, d), both(both(c, b), a));
    spread0[at] = s0.xyxx;
    float2 s1 = both(both(both(s0, WaveReadLaneAt(s0, lane ^ 1)), WaveReadLaneAt(s0, lane ^ 8)), WaveReadLaneAt(s0, lane ^ 9));
    float2 p1 = both(both(both(c, WaveReadLaneAt(c, lane ^ 1)), WaveReadLaneAt(c, lane ^ 8)), WaveReadLaneAt(c, lane ^ 9));
    float2 s2 = both(both(both(s1, WaveReadLaneAt(s1, lane ^ 2)), WaveReadLaneAt(s1, lane ^ 16)), WaveReadLaneAt(s1, lane ^ 18));
    float2 p2 = both(both(both(p1, WaveReadLaneAt(p1, lane ^ 2)), WaveReadLaneAt(p1, lane ^ 16)), WaveReadLaneAt(p1, lane ^ 18));
    if ((local & 27) == 0) {
        corner[((local >> 2) & 1) | ((local >> 4) & 2)] = float4(s2, p2);
    }
    GroupMemoryBarrierWithGroupSync();
    if ((local & 9) == 0) {
        spread1[at >> 1] = s1.xyxx;
        plain1[at >> 1] = p1.xyxx;
    }
    if ((local & 27) == 0) {
        spread2[at >> 2] = s2.xyxx;
        plain2[at >> 2] = p2.xyxx;
    }
    if (local == 0) {
        float2 s3 = both(corner[3].xy, both(both(corner[0].xy, corner[1].xy), corner[2].xy));
        float2 p3 = both(corner[3].zw, both(both(corner[0].zw, corner[1].zw), corner[2].zw));
        spread3[at >> 3] = s3.xyxx;
        plain3[at >> 3] = p3.xyxx;
    }
}
