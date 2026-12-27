// A weighted sum down 16 columns of a table of half floats: 4 by 64 threads, each thread weighs 4 rows of 4 columns (one after
// the other in the original), the 64 threads of a column are added up and the total joins the value kept for the column.
// The original hands out thread numbers, asks across its two waves of 32 before every column who has work and passes each
// half's sum through shared memory: 15 group barriers. Here all 4 columns go at once, every fourth thread adds up its four
// and the first of a column joins the 16: 2 group barriers.
// The additions are the original's, in its order, with its roundings to half floats: a lane adds its neighbour (1 away), then
// what the lanes 2, 4, 8 and 16 away have, each rounded. Of a wave's 32 results (they can differ in the last bit, and the
// original lets any one of them reach shared memory) the first lane's is taken.
cbuffer Frame : register(b0) { uint4 frame[2]; }
cbuffer User : register(b128, space1) { uint4 user[2]; }
ByteAddressBuffer handles : register(t252, space1);

groupshared uint4 each[256];
groupshared float4 four[64];

float4 rounded(float4 v) {
    return f16tof32(f32tof16(v));
}

// The sum of 32 lanes as the first of them has it, from the eight sums of four.
uint4 half_sum(uint from) {
    float4 c0 = four[from] + rounded(four[from + 1]);
    float4 c8 = four[from + 2] + rounded(four[from + 3]);
    float4 c16 = four[from + 4] + rounded(four[from + 5]);
    float4 c24 = four[from + 6] + rounded(four[from + 7]);
    float4 d0 = c0 + rounded(c8);
    float4 d16 = c16 + rounded(c24);
    return f32tof16(d0 + rounded(d16));
}

[WaveSize(32)]
[numthreads(256, 1, 1)]
void main(uint3 group : SV_GroupID, uint index : SV_GroupIndex) {
    uint line_ = index >> 6;
    uint y = index & 63;
    uint row = (user[1].w << 8) + (y << 2);
    uint first_column = ((group.x + frame[1].y) << 4) + line_;
    // (column i is 4 * i further; a column past the table's end ends the rest too)
    bool4 inside;
    inside.x = user[1].y > row && user[1].z > first_column;
    inside.y = inside.x && user[1].z > first_column + 4;
    inside.z = inside.y && user[1].z > first_column + 8;
    inside.w = inside.z && user[1].z > first_column + 12;
    uint4 mine = 0;
    if (inside.x) {
        float4 w = 0.0;
        if (user[1].x != 0) {
            RWBuffer<uint4> weight_table = ResourceDescriptorHeap[handles.Load(((frame[1].x + 32) >> 5) << 2) & 0x0fffffffu];
            uint left = min(4u, user[1].y - row);
            uint4 weights = weight_table[min(((user[0].y << 3) + row) >> 2, 0x7ffffffu)] & 0xffff;
            if (left == 1) {
                weights.y = 0;
            }
            if (left == 1 || left == 2) {
                weights.z = 0;
            }
            if (left != 4) {
                weights.w = 0;
            }
            w = f16tof32(weights);
        }
        RWBuffer<uint4> table = ResourceDescriptorHeap[handles.Load((frame[1].x >> 5) << 2) & 0x0fffffffu];
        uint base = (user[0].z << 3) + (y << 2) + (user[1].w << 8);
        for (uint i = 0; i < 4; i++) {
            if (inside[i]) {
                float4 r = f16tof32(table[min((base + user[1].y * (first_column + 4 * i)) >> 2, 0x7ffffffu)] & 0xffff);
                mine[i] = f32tof16(mad(w.x, r.x, w.y * r.y) + mad(w.z, r.z, w.w * r.w));
            }
        }
    }
    each[index] = mine;
    GroupMemoryBarrierWithGroupSync();
    if ((y & 3) == 0) {
        float4 a0 = f16tof32(each[index]) + f16tof32(each[index + 1]);
        float4 a2 = f16tof32(each[index + 2]) + f16tof32(each[index + 3]);
        four[index >> 2] = a0 + rounded(a2);
    }
    GroupMemoryBarrierWithGroupSync();
    if (y == 0 && inside.x) {
        float4 total = f16tof32(half_sum(index >> 2)) + f16tof32(half_sum((index >> 2) + 8));
        RWBuffer<uint4> kept = ResourceDescriptorHeap[handles.Load(((frame[1].x + 64) >> 5) << 2) & 0x0fffffffu];
        for (uint i = 0; i < 4; i++) {
            if (inside[i]) {
                uint slot = min((user[0].x << 3) + first_column + 4 * i, 0x7ffffffu);
                uint old = 0;
                if (user[1].w != 0) {
                    old = kept[slot].x & 0xffff;
                }
                kept[slot] = f32tof16(total[i] + f16tof32(old));
            }
        }
    }
}
