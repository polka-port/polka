// A picture smoothed into 8x8 tiles (13 taps a texel), and up to three smaller copies of it, each texel the mean of four.
// One group of 64 threads per tile. The original keeps the tile in shared memory and makes each smaller copy from it in turn,
// its two waves of 32 asking each other at every step whether anyone has work: 16 group barriers. Here the tile goes to
// shared memory once and each texel of a smaller copy is worked out by its one thread from the tile, with the same sums in the
// same order: 1 group barrier.
// (As there: a texel's own value in every sum is its value in the tile, also in the second and third copy.)
cbuffer User : register(b128, space1) { float4 user[2]; }
Texture2D<float4> source : register(t0, space2);
SamplerState taken : register(s0);
RWTexture2D<float4> quarter : register(u0, space2);
RWTexture2D<float4> eighth : register(u1, space2);
RWTexture2D<float4> half_ : register(u2, space2);
RWTexture2D<float4> whole : register(u3, space2);

groupshared float4 tile[64];

float4 tap(float2 at) {
    return source.SampleLevel(taken, user[0].xy * at, 0.0);
}

// The first smaller copy's texel at thread `t` of the tile.
float4 half_at(uint t) {
    return 0.25 * (((tile[t + 1] + tile[t]) + tile[t + 8]) + tile[t + 9]);
}

// The second smaller copy's texel at thread `t`.
float4 quarter_at(uint t) {
    return 0.25 * (((half_at(t + 2) + tile[t]) + half_at(t + 16)) + half_at(t + 18));
}

[WaveSize(32)]
[numthreads(64, 1, 1)]
void main(uint3 group : SV_GroupID, uint index : SV_GroupIndex) {
    uint2 p = (group.xy << 3) + uint2(index & 7, (index >> 3) & 7);
    bool inside = !(asuint(user[0].z) <= p.x || asuint(user[0].w) <= p.y);
    uint copies = asuint(user[1].x);
    if (inside) {
        float2 f = float2(p);
        float4 near = ((tap(f + float2(0.0, 1.0)) + tap(f)) + tap(f + float2(1.0, 0.0))) + tap(f + float2(1.0, 1.0));
        float4 wide = tap(f + float2(0.5, -0.5)) + tap(f + float2(-0.5, -0.5));
        wide = wide + tap(f + float2(1.5, -0.5));
        wide = wide + tap(f + float2(-0.5, 0.5));
        wide = wide + tap(f + float2(0.5, 0.5));
        wide = wide + tap(f + float2(1.5, 0.5));
        wide = wide + tap(f + float2(-0.5, 1.5));
        wide = wide + tap(f + float2(0.5, 1.5));
        wide = wide + tap(f + float2(1.5, 1.5));
        float4 v = mad(asfloat(0x3d638e39u), wide, 0.125 * near);
        whole[p] = v;
        tile[index] = v;
    }
    GroupMemoryBarrierWithGroupSync();
    if (inside && copies != 1 && (index & 9) == 0) {
        half_[p >> 1] = half_at(index);
        if (copies != 2 && (index & 27) == 0) {
            quarter[p >> 2] = quarter_at(index);
            if (copies != 3 && index == 0) {
                eighth[p >> 3] = 0.25 * (((quarter_at(4) + tile[0]) + quarter_at(32)) + quarter_at(36));
            }
        }
    }
}
