// The greatest of four neighbours of a picture, for 8x8 tiles (one group of 64 threads, in Z order), and the greatest of each
// 2x2, 4x4 and of the whole tile for three smaller copies.
// The original hands out thread numbers, asks across its two waves of 32 whether anyone is inside and passes one half's
// result to the other through shared memory: 4 group barriers. Here the tile goes to shared memory once and each smaller
// texel is worked out by its one thread: 1 group barrier.
// (Where a tile hangs over the picture's edge, the original's lanes outside hold leftovers of their thread number instead of
// a value from 4x4 up; those are taken in here as they are there.)
cbuffer User : register(b128, space1) { uint4 user[1]; }
Texture2D<float4> source : register(t0, space2);
SamplerState taken : register(s0);
RWTexture2D<float4> eighth : register(u0, space2);
RWTexture2D<float4> whole : register(u1, space2);
RWTexture2D<float4> half_ : register(u2, space2);
RWTexture2D<float4> quarter : register(u3, space2);

groupshared float tile[64];

uint2 place(uint i) {
    return uint2((i & 1) | ((i >> 1) & 2) | ((i >> 2) & 4), ((i >> 1) & 1) | ((i >> 2) & 2) | ((i >> 3) & 4));
}

bool is_inside(uint2 corner, uint i) {
    uint2 p = corner + place(i);
    return user[0].w > p.y && user[0].z > p.x;
}

float four(uint i) {
    return max(max(tile[i], tile[i + 1]), max(tile[i + 2], tile[i + 3]));
}

float eight(uint i) {
    return max(four(i), four(i + 4));
}

// (what lane i has after the 4x4 step: its sixteen, or the leftover if it is outside)
float sixteen(uint2 corner, uint i) {
    return max(eight(i), is_inside(corner, i + 8) ? eight(i + 8) : asfloat(i + 8));
}

float thirty_two(uint2 corner, uint i) {
    uint other = i + 16;
    uint spread = ((other << 15) & 0x55550000u) | (other & 21);
    return max(sixteen(corner, i), is_inside(corner, other) ? sixteen(corner, other) : asfloat((spread >> 1) | spread));
}

[WaveSize(32)]
[numthreads(64, 1, 1)]
void main(uint3 group : SV_GroupID, uint index : SV_GroupIndex) {
    uint2 corner = group.xy << 3;
    uint2 p = corner + place(index);
    bool inside = user[0].w > p.y && user[0].z > p.x;
    float v = 0.0;
    if (inside) {
        float2 per_size = float2(1.0 / float(user[0].z), 1.0 / float(user[0].w));
        float4 g = source.GatherRed(taken, per_size * (0.5 + float2(p)));
        v = max(max(max(g.x, g.y), g.z), g.w);
        whole[p] = v;
    }
    tile[index] = v;
    GroupMemoryBarrierWithGroupSync();
    if (inside && (index & 3) == 0) {
        half_[p >> 1] = four(index);
        if ((index & 15) == 0) {
            quarter[p >> 2] = sixteen(corner, index);
            if (index == 0) {
                float other = is_inside(corner, 32) ? thirty_two(corner, 32) : asfloat(32u);
                eighth[p >> 3] = max(other, thirty_two(corner, 0));
            }
        }
    }
}
