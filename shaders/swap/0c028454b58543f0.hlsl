// Per 16x16 tile (one group of 256 threads): tables are cleared, each texel takes one of two depths (the second where a
// dithered fade over four boxes lets it through), and the tile's first thread writes one word for the tile: whether any texel
// took the second depth, whether any texel has its bit set, and the greatest second depth taken.
// The original hands out thread numbers and gathers this per quarter of the tile with 64-lane ballots, least and greatest
// through shared memory (the least are never read): 9 group barriers. Here each wave of 32 adds its answer to two shared
// words: 2 group barriers.
cbuffer Frame : register(b0) { uint4 frame[2]; }
cbuffer Boxes : register(b128, space1) { float4 boxes[29]; }
cbuffer Switches : register(b129, space1) { uint4 switches[15]; }
cbuffer Origin : register(b130, space1) { float4 origin[12]; }
cbuffer Sizes : register(b131, space1) { uint4 sizes[1]; }
ByteAddressBuffer view : register(t128, space1);
ByteAddressBuffer camera : register(t129, space1);
ByteAddressBuffer bits : register(t0, space2);
Texture2D<float4> first_depth : register(t1, space2);
Texture2D<uint4> rows : register(t2, space2);
Texture2D<float4> second_depth : register(t3, space2);
RWByteAddressBuffer hundreds : register(u0, space2);
RWByteAddressBuffer eights : register(u1, space2);
RWByteAddressBuffer thirty_twos : register(u2, space2);
RWBuffer<float4> tile_words : register(u3, space2);
RWTexture2D<float4> zeroed : register(u4, space2);
RWTexture2D<float4> flagged : register(u5, space2);
RWTexture2D<float4> depth : register(u6, space2);

groupshared uint any_flags;
groupshared uint greatest;

uint within(uint offset, uint which) {
    uint w = min(which, 0x7fffffc0u);
    return min(offset, 0x7fffffc0u - w) + w;
}

// How far outside a box (0 at its middle, 1 at its faces) a point is.
float outside(float3 q, float3 scale, float3 middle, bool deep) {
    float e = max(abs(mad(scale.x, q.x, middle.x)), abs(mad(scale.y, q.y, middle.y)));
    if (deep) {
        float z = abs(mad(scale.z, q.z, middle.z + -0.5));
        e = max(asfloat(0x40a00001u) * max(0.0, asfloat(0xbecccccdu) + z), e);
    }
    return e;
}

float wrapped(float a) {
    float r = frac(a);
    r = r >= 1.0 ? asfloat(0x3f7fffffu) : r;
    return a >= -a ? r : -r;
}

[WaveSize(32)]
[numthreads(256, 1, 1)]
void main(uint3 group : SV_GroupID, uint index : SV_GroupIndex) {
    uint x = index & 15, y = (index >> 4) & 15;
    uint2 p = (group.xy << 4) + uint2(x, y);
    uint z = frame[1].z;
    if (index == 0) {
        any_flags = 0;
        greatest = 0;
    }
    GroupMemoryBarrierWithGroupSync();
    uint n = ((p.y * sizes[0].z) << 4) + p.x;
    if (25 > n) {
        thirty_twos.Store3(min((n << 5) + ((z >> 22) & 12), 0x7fffffc0u), uint3(0, 1, 1));
        eights.Store(within(n << 3, (z >> 24) & 12), 0u);
        eights.Store(within((n << 3) + 4, (z >> 24) & 12), 0u);
    }
    if (((sizes[0].y + 1023) >> 10) > n) {
        for (uint k = 0; k < 25; k++) {
            hundreds.Store(within(n * 100 + 4 * k, (z >> 26) & 12), 0u);
        }
    }
    float d = first_depth.Load(int3(p, 0)).x;
    uint which = (z << 2) & 12;
    uint state = view.Load(1324 + which);
    zeroed[p] = 0.0;
    flagged[p] = ((sizes[0].x >> 16) & 1) != 0 ? asfloat(0x000000ffu) : 0.0;
    bool bit = false;
    if (state != 0x3f800000u) {
        uint i = uint(asfloat(camera.Load(68 + (z & 12)))) * p.y + p.x;
        bit = ((1u << (i & 31)) & bits.Load(((i >> 5) << 2) + ((z >> 28) & 12))) != 0;
    }
    bool odd = (switches[14].y & 1) == 1;
    float took = d;
    bool second = false;
    float v = 0.0;
    if (odd) {
        v = second_depth.Load(int3(p, 0)).x;
        if (v != 0.0 && v > d) {
            uint2 limit = view.Load2(900 + which);
            uint row_bits = rows.Load(int3(min(limit.x - 1, p.x), min(limit.y - 1, p.y >> 4), 0)).x;
            if ((row_bits & (1u << y)) == 0) {
                uint w0 = z & 12;
                float4 a = asfloat(camera.Load4(8 + w0));
                float4 b = asfloat(camera.Load4(24 + w0));
                float3 c = asfloat(camera.Load3(40 + w0));
                float2 e = asfloat(camera.Load2(76 + w0));
                float sy = mad(mad(float(p.y), -2.0, -0.0), e.y, 1.0);
                float sx = mad(float(p.x) * 2.0, e.x, -1.0);
                float per_depth = 1.0 / ((a.y + 1.0) - v);
                float far = a.x == 0.0 ? 0.0 : a.x * per_depth;
                float3 seen;
                seen.x = mad(far, mad(a.z, sx, mad(a.w, sy, b.x)), origin[11].x);
                seen.y = mad(far, mad(b.y, sx, mad(b.z, sy, b.w)), origin[11].y);
                seen.z = mad(far, mad(c.x, sx, mad(sy, c.y, c.z)), origin[11].z);
                float3 q = mad(boxes[2].xyz, seen.z, mad(boxes[1].xyz, seen.y, boxes[0].xyz * seen.x));
                bool deep = asuint(boxes[28].y) != 0;
                float e0 = outside(q, boxes[9].xyz, boxes[13].xyz, deep);
                float e1 = outside(q, boxes[10].xyz, boxes[14].xyz, deep);
                float e2 = outside(q, boxes[11].xyz, boxes[15].xyz, deep);
                float e3 = outside(q, boxes[12].xyz, boxes[16].xyz, deep);
                float fade = 1.0;
                if (asuint(boxes[8].z) != 0) {
                    float three = min(1.0, min(min(e0, e1), e2));
                    float nearest = int(boxes[8].w) == 3 ? three : min(three, e3);
                    fade = saturate(mad(nearest, asfloat(0x41855556u), -6.0));
                }
                uint2 moved = view.Load2(1532 + which) + p;
                float2 third = asfloat(0x3eaaaaabu) * float2(moved);
                int cell = int(mad(9.0, wrapped(third.y), 3.0 * wrapped(third.x)));
                uint numbered = view.Load(1520 + which) + uint(cell);
                uint left = numbered - (numbered / 9) * 9;
                float bar = left != 0 ? asfloat(0x3dcccccdu) * float((407331666u >> ((left * 4 + 28) & 28)) & 15) : asfloat(0x3f666666u);
                took = fade < bar ? d : v;
                second = fade >= bar;
            }
        }
    }
    depth[p] = took;
    // (The wave is asked here, where all of its lanes run, by what each lane holds.)
    uint wave_flags = WaveActiveBitOr((second ? 2u : 0u) | (bit ? 1u : 0u));
    float wave_greatest = WaveActiveMax(second ? max(0.0, v) : 0.0);
    if (WaveIsFirstLane()) {
        if (wave_flags != 0) { InterlockedOr(any_flags, wave_flags); }
        // (not below zero, so the bits are in the order of the values)
        if (wave_greatest > 0.0) { InterlockedMax(greatest, asuint(wave_greatest)); }
    }
    GroupMemoryBarrierWithGroupSync();
    if (index == 0) {
        float most = odd ? asfloat(greatest) : 0.0;
        uint word = (any_flags << 16) | (uint(ceil(65535.0 * most)) & 65535);
        tile_words[min(sizes[0].z * group.y + group.x + (sizes[0].y << 1), 0x7ffffffu)] = asfloat(word);
    }
}
