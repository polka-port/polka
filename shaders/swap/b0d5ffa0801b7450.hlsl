// Whether a 16x16 tile, with one texel more on every side (18x18, taken in two rounds by 256 threads), goes on a list.
// It does if some run of 64 texels has a marked texel and one that moved or changed enough. The original asks each such question of
// the two waves of a run through shared memory, round by round: 13 group barriers. The rounds do not depend on each other, so here
// every wave answers both at once and one thread reads the answers: 2 group barriers. The runs of 64 are the same.
cbuffer Frame : register(b0) { uint4 frame[2]; }
cbuffer User : register(b128, space1) { int4 user[4]; }
Texture2D<uint4> marks : register(t0, space2);
Texture2D<float4> moved : register(t1, space2);
RWByteAddressBuffer list : register(u0, space2);
RWByteAddressBuffer counts : register(u1, space2);

groupshared uint next;
groupshared uint found[16];

static const uint CAP = 0x7fffffc0u;

[WaveSize(32)]
[numthreads(256, 1, 1)]
void main(uint3 group : SV_GroupID) {
    uint lane = WaveGetLaneIndex();
    next = 0;
    GroupMemoryBarrierWithGroupSync();
    uint got;
    InterlockedAdd(next, lane == 0 ? 32u : 0u, got);
    uint index = (WaveReadLaneFirst(got) + lane) & 255;
    float level = asfloat(user[3].y);
    for (uint round = 0; round < 2; round++) {
        int n = int(round * 256 + index);
        bool active = n < 324;
        int row = n / 18;
        int2 at = int2(group.xy * 16) - 1 + int2(n - row * 18, row);
        bool inside = active && user[1].y > at.y && user[1].x > at.x && (at.x | at.y) > -1;
        uint mark = marks.Load(int3(at, 0)).x;
        float3 m = moved.Load(int3(at, 0)).xyz;
        bool marked = inside && (mark & 1) == 1;
        float square = m.x * m.x;
        float inverse = 1.0 / mad(m.x, m.x, max(asfloat(0x3c23d70au), square));
        float twice = m.x + m.x;
        float u = (twice * m.z) * inverse;
        float v = (twice * m.y) * inverse;
        bool changed = inside && (abs(m.x - level) > asfloat(0x3a83126fu) || mad(v, v, u * u) > asfloat(0x3c23d70bu));
        uint mine = (WaveActiveAnyTrue(marked) ? 1u : 0u) | (WaveActiveAnyTrue(changed) ? 2u : 0u);
        if (lane == 0) {
            found[round * 8 + (index >> 5)] = mine;
        }
    }
    GroupMemoryBarrierWithGroupSync();
    if (index == 0) {
        bool any_ = false;
        for (uint run = 0; run < 8; run++) {
            any_ = any_ || (found[run * 2] | found[run * 2 + 1]) == 3;
        }
        if (any_) {
            uint place;
            counts.InterlockedAdd((frame[1].y >> 26) & 12, 1, place);
            uint bias = (frame[1].y >> 28) & 12;
            list.Store2(min(place * 16 + bias, CAP), group.xy);
            list.Store2(min(max(place * 16 + 8, place * 16 + 8 + bias), CAP), uint2(0, 0));
        }
    }
}
