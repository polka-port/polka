// A picture taken into 8x8 tiles at half size, and three smaller copies of it, each texel the mean of four.
// One group of 64 threads per tile. The original keeps the tile in shared memory and makes each smaller copy from it in turn,
// its two waves of 32 asking each other at every step whether anyone has work: 11 group barriers. Here the tile goes to shared
// memory once and each texel of a smaller copy is worked out by its one thread from the tile, with the same sums in the same
// order: 1 group barrier.
cbuffer User : register(b128, space1) { uint4 user[16]; }
Texture2D<float4> source : register(t0, space2);
SamplerState taken : register(s0);
RWTexture2D<float4> eighth : register(u0, space2);
RWTexture2D<float4> half_ : register(u1, space2);
RWTexture2D<float4> whole : register(u2, space2);
RWTexture2D<float4> quarter : register(u3, space2);

// (a texel's place in the tile: its column times 8 plus its row)
groupshared float4 tile[64];

float4 half_at(uint j) {
    return 0.25 * (((tile[j + 1] + tile[j]) + tile[j + 8]) + tile[j + 9]);
}

float4 quarter_at(uint j) {
    return 0.25 * (((half_at(j + 2) + half_at(j)) + half_at(j + 16)) + half_at(j + 18));
}

[WaveSize(32)]
[numthreads(64, 1, 1)]
void main(uint3 group : SV_GroupID, uint index : SV_GroupIndex) {
    uint2 in_tile = uint2(index & 7, (index >> 3) & 7);
    uint2 p = (group.xy << 3) + in_tile;
    float per_side = 1.0 / float(user[15].w >> 1);
    float4 v = source.SampleLevel(taken, (float2(p) + 0.5) * per_side, 0.0);
    whole[p] = v;
    uint j = in_tile.x * 8 + in_tile.y;
    tile[j] = v;
    GroupMemoryBarrierWithGroupSync();
    uint both = in_tile.x | in_tile.y;
    if ((both & 1) == 0) {
        half_[p >> 1] = half_at(j);
    }
    if ((both & 3) == 0) {
        quarter[p >> 2] = quarter_at(j);
    }
    if (both == 0) {
        eighth[p >> 3] = 0.25 * (((quarter_at(4) + quarter_at(0)) + quarter_at(32)) + quarter_at(36));
    }
}
