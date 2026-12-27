// Per 8x8 tile of a half-size picture: when any of its texels has something in the source, the tile's first thread puts the tile
// on two lists and marks it in two bit pictures; when none has, every texel inside is blanked. Every texel clears its list entry.
// The original spends 2 group barriers handing out thread numbers and 2 on the "any" flag: here the numbers are the group's own
// and only the flag's 2 barriers are left. Inside the first thread's block the original's ballots count one lane: itself.
cbuffer Frame : register(b0) { uint4 frame[3]; }
cbuffer User : register(b128, space1) { float4 user[52]; }
ByteAddressBuffer handles : register(t252, space1);
Texture2D<float4> source : register(t0, space2);
SamplerState point_sampler : register(s0);
RWByteAddressBuffer counts : register(u0, space2);
RWByteAddressBuffer state : register(u1, space2);
RWTexture2D<float4> blank : register(u2, space2);
RWBuffer<float4> entries : register(u3, space2);
RWBuffer<float4> tiles : register(u4, space2);
RWBuffer<float4> wide_tiles : register(u5, space2);

groupshared uint any_here;

[WaveSize(32)]
[numthreads(64, 1, 1)]
void main(uint3 group : SV_GroupID, uint index : SV_GroupIndex) {
    uint2 local = uint2(index & 7, (index >> 3) & 7);
    bool first = index == 0;
    if (first) {
        any_here = 0;
    }
    uint2 p = (group.xy << 3) + local;
    uint2 full = p << 1;
    float4 size = user[5];
    bool inside = uint(size.x) > full.x && uint(size.y) > full.y;
    GroupMemoryBarrierWithGroupSync();
    if (inside) {
        float2 uv = (float2(p) + 0.5) * float2(size.z + size.z, size.w + size.w);
        float4 g = source.Gather(point_sampler, uv);
        if (0.0 < g.x || 0.0 < g.y || 0.0 < g.z || 0.0 < g.w) {
            any_here = 1;
        }
    }
    GroupMemoryBarrierWithGroupSync();
    bool any = any_here != 0;
    if (any && first) {
        uint which = (frame[2].z >> 28) & 12;
        uint old;
        if (!(user[2].x >= size.x)) {
            counts.InterlockedAdd(64 + which, 1, old);
            uint unused;
            counts.InterlockedAdd(96 + which, 2, unused);
            tiles[min(old, 0x7ffffffu)] = asfloat((p.y << 16) | p.x);
        }
        counts.InterlockedAdd(which, 4, old);
        uint unused2;
        counts.InterlockedAdd(32 + which, 8, unused2);
        wide_tiles[min(old >> 2, 0x7ffffffu)] = asfloat((p.y << 17) | full.x);
        RWTexture2D<uint> coarse = ResourceDescriptorHeap[handles.Load(((frame[1].y + 416) >> 5) << 2) & 0x0fffffffu];
        InterlockedOr(coarse[uint2((p.x >> 9) & 4194303, (p.y >> 8) & 8388607)], 1u << (((p.y >> 3) & 24) | ((p.x >> 6) & 7)));
        RWTexture2D<uint> fine = ResourceDescriptorHeap[handles.Load(((frame[1].y + 384) >> 5) << 2) & 0x0fffffffu];
        InterlockedOr(fine[uint2((p.x >> 6) & 33554431, (p.y >> 5) & 67108863)], 1u << (((p.x >> 3) & 7) | (p.y & 24)));
        state.Store(4 + ((frame[2].z >> 26) & 12), 1u);
    } else if (!any && inside) {
        float ones = asfloat(0xffffffffu);
        if (user[2].x < size.x || user[2].x > size.x) {
            blank[p] = ones;
        } else {
            blank[full] = ones;
            blank[uint2(full.x | 1, full.y)] = ones;
            blank[full | 1] = ones;
            blank[uint2(full.x, full.y | 1)] = ones;
        }
    }
    uint entry = (uint(size.x) >> 1) * p.y + p.x;
    if (asuint(user[51].z) > entry) {
        entries[min(entry, 0x7ffffffu)] = 0.0;
    }
}
