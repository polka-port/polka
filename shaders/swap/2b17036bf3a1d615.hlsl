// Per 8x8 tile of a grid: each cell takes the least and most of a picture over its 3x3 neighbours, writes them, and takes
// nine entries of a table (near cells from one counter, far ones from another); cells with something in them take nine more.
// The original, a console wave of 64 run as two waves of 32, hands out thread numbers and carries the counts and the base of
// the second run from one half to the other through shared memory: 10 group barriers. Here each wave of 32 takes its own
// second run: no shared memory, no barrier. The entries are the same, where a group's second run lies is not (it never was
// the same from one group to the next).
cbuffer Frame : register(b0) { uint4 frame[2]; }
cbuffer Grid : register(b129, space1) { float4 grid[3]; }
cbuffer User : register(b128, space1) { float4 user[15]; }
Texture2D<float4> source : register(t0, space2);
SamplerState source_sampler : register(s0);
RWByteAddressBuffer totals : register(u0, space2);
RWByteAddressBuffer counts : register(u1, space2);
RWBuffer<float4> entries : register(u2, space2);
RWTexture2D<float4> bounds : register(u3, space2);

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
    bool inside = !(asuint(grid[2].z) <= p.x || asuint(grid[2].w) <= p.y);
    float4 c = grid[1];
    float2 middle = float2(p) + 0.5;
    float3 u = float3(mad(c.z, middle.x, -c.x), c.z * middle.x, mad(c.z, middle.x, c.x));
    float v1 = c.w * middle.y;
    float3 v = float3(v1 + -c.y, v1, mad(c.w, middle.y, c.y));
    float2 s00 = source.SampleLevel(source_sampler, float2(u.x, v.x), 0.0).xy;
    float2 s10 = source.SampleLevel(source_sampler, float2(u.y, v.x), 0.0).xy;
    float2 s20 = source.SampleLevel(source_sampler, float2(u.z, v.x), 0.0).xy;
    float2 s01 = source.SampleLevel(source_sampler, float2(u.x, v.y), 0.0).xy;
    float2 s11 = source.SampleLevel(source_sampler, float2(u.y, v.y), 0.0).xy;
    float2 s21 = source.SampleLevel(source_sampler, float2(u.z, v.y), 0.0).xy;
    float2 s02 = source.SampleLevel(source_sampler, float2(u.x, v.z), 0.0).xy;
    float2 s12 = source.SampleLevel(source_sampler, float2(u.y, v.z), 0.0).xy;
    float2 s22 = source.SampleLevel(source_sampler, float2(u.z, v.z), 0.0).xy;
    float2 most = max(0.0, s00);
    most = max(max(s20, s10), most);
    most = max(max(s11, s01), most);
    most = max(max(s02, s21), most);
    most = max(max(s22, s12), most);
    float least = min(1.0e8, s00.x);
    least = min(min(s20.x, s10.x), least);
    least = min(min(s11.x, s01.x), least);
    least = min(min(s02.x, s21.x), least);
    least = min(min(s22.x, s12.x), least);
    uint each = asuint(user[8].x);
    uint which = (frame[1].z >> 26) & 12, which_total = (frame[1].z >> 28) & 12;
    uint unused;
    if (inside) {
        bounds[p] = float4(most.x, most.y, least, 0.0);
        bool near = !(user[14].y < most.x);
        uint first;
        counts.InterlockedAdd((near ? 32 : 0) + which, each, first);
        totals.InterlockedAdd((near ? 24 : 4) + which_total, each, unused);
        nine((near ? asuint(user[7].x) : 0) + first, p);
    }
    // (The wave is counted here, where all of its lanes run, by what each lane holds: not by which branch it is in.)
    bool filled = inside && 0.0 < most.y;
    uint all = WaveActiveCountBits(filled) * (each << 2);
    uint before = WavePrefixCountBits(filled) * (each << 2);
    uint base = 0;
    if (WaveIsFirstLane() && all != 0) {
        counts.InterlockedAdd(96 + which, all, base);
        totals.InterlockedAdd(64 + which_total, all, unused);
    }
    base = WaveReadLaneFirst(base);
    if (filled) {
        nine(asuint(user[7].x) * 3 + ((base + before) >> 2), p);
    }
}
