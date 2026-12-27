// Round and stretched marks (112-byte records) laid over a picture, 8x8 texels a group of 64 threads: for every 64 marks each
// thread tests one of them against the tile, then every texel takes in the marks that touch the tile.
// The original hands out thread numbers and builds the 64 hits through shared memory with its two waves of 32 passing every
// half and every count to each other: 3 group barriers and 13 more for every 64 marks. Here each wave adds its hits to a shared
// pair of words: 1 group barrier and 1 more for every 64 marks.
// (The marks are taken in with max only, so the order in which a texel goes through them does not matter.)
cbuffer Frame : register(b0) { uint4 frame[2]; }
cbuffer User : register(b128, space1) { float4 user[2]; }
ByteAddressBuffer marks : register(t0, space2);
RWTexture2D<float4> before : register(u0, space2);
RWTexture2D<float4> after : register(u1, space2);

// Three pairs of words, used in turn: the pair for a round is cleared one round ahead, when the round that last read it is
// behind every thread.
groupshared uint hits[6];

uint within(uint offset, uint which) {
    return min(offset, 0x7fffffc0u - which) + which;
}

bool kind_taken(uint kind) {
    return kind == 0 || (kind & ~2u) == 5;
}

[WaveSize(32)]
[numthreads(64, 1, 1)]
void main(uint3 group : SV_GroupID, uint index : SV_GroupIndex) {
    uint2 in_tile = uint2(index & 7, (index >> 3) & 7);
    int2 corner = int2(group.xy << 3);
    uint2 p = uint2(corner) + in_tile;
    float4 sum = before[p];
    uint count = frame[1].y;
    if (count != 0) {
        uint which = min((frame[1].z >> 28) & 12, 0x7fffffc0u);
        float side = user[1].z;
        float reach = user[1].y;
        float per_area = 1.0 / (side * side);
        float shade = asfloat(0x3ea0a0a1u) * user[1].x;
        float2 tile_low = mad(side, -0.5, mad(user[0].w, float2(corner) + 0.5, user[0].xy));
        float2 tile_high = mad(8.0, side, tile_low);
        float2 here = mad(user[0].w, float2(int2(p)) + 0.5, user[0].xy);
        float2 low = mad(-0.5, side, here);
        float2 high = mad(0.5, side, here);
        uint mine = in_tile.x * 8 + in_tile.y;
        if (index == 0) {
            hits[0] = 0;
            hits[1] = 0;
        }
        GroupMemoryBarrierWithGroupSync();
        uint pair = 0;
        uint first = 0;
        for (uint round = 0; round < 4096; round++) {
            uint ahead = pair == 2 ? 0 : pair + 1;
            if (index == 0) {
                hits[ahead * 2] = 0;
                hits[ahead * 2 + 1] = 0;
            }
            bool hit = false;
            uint mark = first + mine;
            if (count > mark) {
                uint at = mark * 112;
                uint flags = marks.Load(within(at + 72, which));
                float3 way = asfloat(marks.Load3(within(at, which)));
                if (((flags >> 1) & 1) == 1) {
                    float weight = asfloat(marks.Load(within(at + 96, which)));
                    bool taken;
                    if (0.0 > weight && way.x == 0.0 && way.y == 0.0 && way.z == 0.0) {
                        taken = false;
                    } else {
                        taken = kind_taken(marks.Load(within(at + 40, which)));
                    }
                    if (taken) {
                        float2 centre = asfloat(marks.Load2(within(at + 16, which)));
                        float radius = asfloat(marks.Load(within(at + 56, which)));
                        float2 end = mad(way.xy, -reach, centre);
                        float2 least = min(centre, end) - radius;
                        float2 most = max(centre, end) + radius;
                        hit = !(least.y > tile_high.y || most.x < tile_low.x || most.y < tile_low.y || least.x > tile_high.x);
                    }
                }
            }
            // (The wave is asked here, where all of its lanes run, by what each lane holds.)
            uint low_bits = WaveActiveBitOr(hit && mine < 32 ? 1u << (mine & 31) : 0u);
            uint high_bits = WaveActiveBitOr(hit && mine >= 32 ? 1u << (mine & 31) : 0u);
            if (WaveIsFirstLane()) {
                if (low_bits != 0) { InterlockedOr(hits[pair * 2], low_bits); }
                if (high_bits != 0) { InterlockedOr(hits[pair * 2 + 1], high_bits); }
            }
            GroupMemoryBarrierWithGroupSync();
            uint2 left = uint2(hits[pair * 2], hits[pair * 2 + 1]);
            while ((left.x | left.y) != 0) {
                uint bit;
                if (left.x != 0) {
                    bit = firstbitlow(left.x);
                    left.x &= left.x - 1;
                } else {
                    bit = 32 + firstbitlow(left.y);
                    left.y &= left.y - 1;
                }
                uint at = (first + bit) * 112;
                float2 centre = asfloat(marks.Load2(within(at + 16, which)));
                float3 way = asfloat(marks.Load3(within(at, which)));
                float radius = asfloat(marks.Load(within(at + 56, which)));
                float2 end = mad(way.xy, -reach, centre);
                float2 least = min(centre, end) - radius;
                float2 most = max(centre, end) + radius;
                if (least.x > high.x || most.x < low.x || least.y > high.y || most.y < low.y) {
                    continue;
                }
                float2 along = reach * way.xy;
                float2 from = here - centre;
                float length_squared = mad(along.y, along.y, along.x * along.x);
                float across = mad(from.x, -along.x, -(along.y * from.y));
                float part = saturate(across == 0.0 ? 0.0 : across * (1.0 / length_squared));
                float2 nearest = mad(-part, along, centre);
                float radius_squared = radius * radius;
                float2 open = max(0.0, min(radius + nearest, high) - max(nearest - radius, low));
                float area = (1.0 / (radius_squared * 4.0)) * (((asfloat(0x40490fdbu) * radius_squared) * open.x) * open.y);
                if (!(0.0 < area || 0.0 > area)) {
                    continue;
                }
                float weight = asfloat(marks.Load(within(at + 96, which)));
                uint kind = marks.Load(within(at + 40, which));
                float strong = weight;
                float soft = 0.0;
                if (!(weight >= 0.0)) {
                    strong = (way.x == 0.0 && way.y == 0.0) ? way.z : sqrt(mad(way.x, way.x, way.y * way.y));
                    soft = strong;
                }
                float cover = saturate(area * per_area);
                strong = cover * strong;
                soft = cover * soft;
                if (kind == 5) {
                    float2 off = here - nearest;
                    float far = sqrt(mad(off.x, off.x, off.y * off.y));
                    float u = saturate(far == 0.0 ? 0.0 : far * (1.0 / radius));
                    float fade = mad(-(u * u), mad(-2.0, u, 3.0), 1.0);
                    strong = (asfloat(0x3f333333u) * strong) * fade;
                    soft = (0.5 * soft) * fade;
                }
                strong = saturate(strong);
                soft = saturate(soft);
                sum.x = max(sum.x, strong);
                sum.z = max(sum.z, soft);
                sum.y = max(sum.y, 0.0 < strong ? shade : 0.0);
                sum.w = max(sum.w, 0.0 < soft ? 1.0 : 0.0);
            }
            pair = ahead;
            first += 64;
            if (first >= count) {
                break;
            }
        }
    }
    after[p] = sum;
}
