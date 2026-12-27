// Per 8x8 tile of a half-size picture (one group of 64 threads): does any texel hold a marked value, and is any of those of
// one certain kind. A marked tile is entered once, by the group's first thread, in several lists and two bit maps; an unmarked
// one is blanked. Every thread clears its entry of a table at the end.
// The original hands out thread numbers, asks across its two waves of 32 at every step and runs each list entry through the
// 64-lane ballot and count code, though only the one thread ever adds: 28 group barriers. Here the two answers go through
// shared memory once and the first thread adds its entries directly: 2 group barriers.
cbuffer Frame : register(b0) { uint4 frame[3]; }
cbuffer User : register(b128, space1) { float4 user[50]; }
ByteAddressBuffer handles : register(t252, space1);
Texture2D<float4> kinds : register(t0, space2);
Texture2D<float4> values : register(t1, space2);
SamplerState taken : register(s0);
RWByteAddressBuffer counts : register(u0, space2);
RWByteAddressBuffer kind_counts : register(u1, space2);
RWByteAddressBuffer state : register(u2, space2);
RWTexture2D<float4> blanked : register(u3, space2);
RWBuffer<float4> cleared : register(u4, space2);
RWBuffer<float4> tiles : register(u5, space2);
RWBuffer<float4> doubled_tiles : register(u6, space2);

groupshared uint any_marked;
groupshared uint any_of_kind;

bool marked_value(uint v) {
    return v != 0 && (v & 4) == 0;
}

// (The original turns the code into a set of bits by a table and asks for bit 4 without bit 8: codes 2 and 13.)
bool of_kind(float v) {
    uint code = uint(255.0 * v) & 31;
    return code == 2 || code == 13;
}

uint heap_index(uint bits) {
    return handles.Load(((frame[1].y + bits) >> 5) << 2) & 0x0fffffffu;
}

[WaveSize(32)]
[numthreads(64, 1, 1)]
void main(uint3 group : SV_GroupID, uint index : SV_GroupIndex) {
    uint2 p = (group.xy << 3) + uint2(index & 7, (index >> 3) & 7);
    uint2 size = uint2(user[3].xy);
    bool inside = size.y > 2 * p.y && size.x > 2 * p.x;
    if (index == 0) {
        any_marked = 0;
        any_of_kind = 0;
    }
    GroupMemoryBarrierWithGroupSync();
    if (inside) {
        float2 uv = (float2(p) + 0.5) * (user[3].zw + user[3].zw);
        uint4 v = asuint(values.GatherGreen(taken, uv));
        if (marked_value(v.x) || marked_value(v.y) || marked_value(v.z) || marked_value(v.w)) {
            any_marked = 1;
            if (frame[2].y == 0) {
                float4 k = kinds.GatherAlpha(taken, uv);
                if (of_kind(k.z) || of_kind(k.w) || of_kind(k.x) || of_kind(k.y)) {
                    any_of_kind = 1;
                }
            }
        }
    }
    GroupMemoryBarrierWithGroupSync();
    bool marked = any_marked != 0;
    if (marked && index == 0) {
        uint which = (frame[2].z >> 28) & 12;
        uint tile = (p.y << 16) | p.x;
        uint doubled = (p.y << 17) | (p.x << 1);
        uint got;
        if (!(user[0].x >= user[3].x)) {
            uint at;
            counts.InterlockedAdd(64 + which, 1, at);
            counts.InterlockedAdd(96 + which, 2, got);
            tiles[min(at, 0x7ffffffu)] = asfloat(tile);
        }
        uint four;
        counts.InterlockedAdd(which, 4, four);
        counts.InterlockedAdd(32 + which, 8, got);
        doubled_tiles[min(four >> 2, 0x7ffffffu)] = asfloat(doubled);
        RWTexture2D<uint> coarse = ResourceDescriptorHeap[heap_index(416)];
        InterlockedOr(coarse[uint2((p.x >> 9) & 4194303, (p.y >> 8) & 8388607)], 1u << (((p.y >> 3) & 24) | ((p.x >> 6) & 7)));
        RWTexture2D<uint> fine = ResourceDescriptorHeap[heap_index(384)];
        InterlockedOr(fine[uint2((p.x >> 6) & 33554431, (p.y >> 5) & 67108863)], 1u << (((p.x >> 3) & 7) | (p.y & 24)));
        state.Store(4 + ((frame[2].z >> 24) & 12), 1u);
        if (frame[2].y == 0) {
            uint kind = any_of_kind;
            uint of = kind << 5;
            uint kind_which = (frame[2].z >> 26) & 12;
            uint one, fours;
            kind_counts.InterlockedAdd(min(of + kind_which, 0x7fffffc0u), 1, one);
            kind_counts.InterlockedAdd(min(max(64 + of, 64 + of + kind_which), 0x7fffffc0u), 4, fours);
            RWBuffer<float4> kind_doubled = ResourceDescriptorHeap[heap_index(kind == 0 ? 160 : 224)];
            kind_doubled[min(fours >> 2, 0x7ffffffu)] = asfloat(doubled);
            RWBuffer<float4> kind_tiles = ResourceDescriptorHeap[heap_index(kind == 0 ? 288 : 96)];
            kind_tiles[min(one, 0x7ffffffu)] = asfloat(tile);
        }
    } else if (!marked && inside) {
        float4 blank = asfloat(0xffffffffu);
        if (user[0].x < user[3].x || user[0].x > user[3].x) {
            blanked[p] = blank;
        } else {
            uint2 q = p << 1;
            blanked[q] = blank;
            blanked[q | uint2(1, 0)] = blank;
            blanked[q | 1] = blank;
            blanked[q | uint2(0, 1)] = blank;
        }
    }
    uint entry = (size.x >> 1) * p.y + p.x;
    if (asuint(user[49].z) > entry) {
        cleared[min(entry, 0x7ffffffu)] = 0.0;
    }
}
