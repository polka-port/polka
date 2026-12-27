// Per 8x8 tile of a grid: the near cells that have a far cell among their 8 neighbours each take nine entries of a table.
// The original, a console wave of 64 run as two waves of 32, hands out thread numbers and carries the counts and the base of
// the run from one half to the other through shared memory: 11 group barriers. Here each wave of 32 takes its own run: no
// shared memory, no barrier. The entries are the same, where a group's run lies is not (it never was the same from one
// group to the next).
cbuffer Frame : register(b0) { uint4 frame[2]; }
cbuffer Grid : register(b129, space1) { float4 grid[3]; }
cbuffer User : register(b128, space1) { float4 user[15]; }
Texture2D<float4> bounds : register(t0, space2);
SamplerState bounds_sampler : register(s0);
RWByteAddressBuffer totals : register(u0, space2);
RWByteAddressBuffer counts : register(u1, space2);
RWBuffer<float4> entries : register(u2, space2);

void nine(uint at, uint2 p) {
    uint x = p.x * 24, y = (p.y << 20) + (p.y << 19);
    for (uint row = 0; row < 3; row++) {
        for (uint column = 0; column < 3; column++) {
            entries[min(at + row * 3 + column, 0x7ffffffu)] = asfloat((y + row * 524288) | (x + column * 8));
        }
    }
}

[WaveSize(32)]
[numthreads(64, 1, 1)]
void main(uint3 group : SV_GroupID, uint index : SV_GroupIndex) {
    uint2 p = (group.xy << 3) + uint2(index & 7, (index >> 3) & 7);
    bool chosen = false;
    if (!(asuint(grid[2].z) <= p.x || asuint(grid[2].w) <= p.y)) {
        float4 c = grid[1];
        float far = user[14].y;
        float2 uv = c.zw * (float2(p) + 0.5);
        if (far >= bounds.SampleLevel(bounds_sampler, uv, 0.0).x) {
            // (the first neighbour counts when it is not at or below the mark, the others when they are above it)
            chosen = !(far >= bounds.SampleLevel(bounds_sampler, uv - c.xy, 0.0).x);
            static const float2 around[7] = { float2(0.0, -1.0), float2(1.0, -1.0), float2(-1.0, 0.0), float2(1.0, 0.0), float2(-1.0, 1.0), float2(0.0, 1.0), float2(1.0, 1.0) };
            for (uint i = 0; i < 7 && !chosen; i++) {
                chosen = far < bounds.SampleLevel(bounds_sampler, around[i] * c.xy + uv, 0.0).x;
            }
        }
    }
    // (The wave is counted here, where all of its lanes run, by what each lane holds: not by which branch it is in.)
    uint each = asuint(user[8].x);
    uint all = WaveActiveCountBits(chosen) * each;
    uint before = WavePrefixCountBits(chosen) * each;
    uint base = 0;
    if (WaveIsFirstLane() && all != 0) {
        uint unused;
        counts.InterlockedAdd(64 + ((frame[1].z >> 26) & 12), all, base);
        totals.InterlockedAdd(44 + ((frame[1].z >> 28) & 12), all, unused);
    }
    base = WaveReadLaneFirst(base);
    if (chosen) {
        nine((asuint(user[7].x) << 1) + base + before, p);
    }
}
