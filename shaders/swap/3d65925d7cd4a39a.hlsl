// A weighted sum down a column of a table of half floats (four entries to a record): 4 columns by 64 rows of threads, each thread weighs 4 rows,
// the 64 threads of a column are added up and the total joins the record kept for the column.
// The original adds the 64 up by halves through shared memory: 6 group barriers. Here 8 threads of a column each take an
// eighth in the very same order and the first joins the 8: 2 group barriers. Every addition is rounded to half floats, as there.
// (Threads past the table's end hold zeros and add zeros; the original leaves them out, with the same sums.)
cbuffer Frame : register(b0) { uint4 frame[2]; }
cbuffer User : register(b128, space1) { uint4 user[2]; }
ByteAddressBuffer handles : register(t252, space1);

groupshared uint4 each[256];
groupshared uint4 part[32];

uint4 halves(uint4 record) {
    return record & 0xffff;
}

uint4 add_halves(uint4 a, uint4 b) {
    return f32tof16(f16tof32(a) + f16tof32(b));
}

float4 record(RWBuffer<uint4> table, uint a, uint b, uint c, uint d) {
    return f16tof32(halves(uint4(table[min(a, 0x7ffffffu)].x, table[min(b, 0x7ffffffu)].x, table[min(c, 0x7ffffffu)].x, table[min(d, 0x7ffffffu)].x)));
}

uint4 eighth_sum(uint4 sums[8]) {
    for (uint m = 4; m != 0; m >>= 1) {
        for (uint k = 0; k < m; k++) {
            sums[k] = add_halves(sums[k], sums[k + m]);
        }
    }
    return sums[0];
}

[numthreads(4, 64, 1)]
void main(uint3 group : SV_GroupID, uint3 thread : SV_GroupThreadID) {
    uint x = thread.x, y = thread.y;
    uint column = ((group.x + frame[1].y) << 4) + (x << 2);
    uint row = (user[1].w << 8) + (y << 2);
    bool inside = user[1].z > column && user[1].y > row;
    uint4 mine = 0;
    if (inside) {
        RWBuffer<uint4> table = ResourceDescriptorHeap[handles.Load(((frame[1].x + 64) >> 5) << 2) & 0x0fffffffu];
        uint at = row * user[1].z + column;
        uint base = (user[0].z << 3) + at;
        float4 r0 = record(table, base, base | 1, base | 2, base | 3);
        float4 r1 = 0.0, r2 = 0.0, r3 = 0.0;
        if (user[1].y > (row | 1)) {
            uint second = user[1].z + base;
            r1 = record(table, second, second + 1, second + 2, second + 3);
        }
        if (user[1].y > (row | 2)) {
            uint third = (user[0].z << 3) + (user[1].z << 1) + at;
            r2 = record(table, third, third | 1, third + 2, third + 3);
        }
        if (user[1].y > (row | 3)) {
            uint fourth = (user[0].z << 3) + user[1].z * 3 + at;
            r3 = record(table, fourth, fourth + 1, fourth + 2, fourth + 3);
        }
        uint4 weights = 0;
        if (user[1].x != 0) {
            RWBuffer<uint4> weight_table = ResourceDescriptorHeap[handles.Load(((frame[1].x + 32) >> 5) << 2) & 0x0fffffffu];
            uint left = min(4u, user[1].y - row);
            weights = halves(weight_table[min(((user[0].y << 3) + row) >> 2, 0x7ffffffu)]);
            if (left == 1) {
                weights.y = 0;
            }
            if (left == 1 || left == 2) {
                weights.z = 0;
            }
            if (left != 4) {
                weights.w = 0;
            }
        }
        float4 w = f16tof32(weights);
        mine = f32tof16(mad(w.x, r0, w.y * r1) + mad(w.z, r2, w.w * r3));
    }
    each[x + (y << 2)] = mine;
    GroupMemoryBarrierWithGroupSync();
    uint4 sums[8];
    uint k;
    if (y < 8) {
        // what the halvings by 32, 16 and 8 rows leave in row y
        for (k = 0; k < 8; k++) {
            sums[k] = each[x + ((y + 8 * k) << 2)];
        }
        part[x + (y << 2)] = eighth_sum(sums);
    }
    GroupMemoryBarrierWithGroupSync();
    if (inside && y == 0) {
        // the halvings by 4, 2 and 1 rows
        for (k = 0; k < 8; k++) {
            sums[k] = part[x + (k << 2)];
        }
        uint4 total = eighth_sum(sums);
        RWBuffer<uint4> kept = ResourceDescriptorHeap[handles.Load((frame[1].x >> 5) << 2) & 0x0fffffffu];
        uint slot = min(((user[0].x << 3) + column) >> 2, 0x7ffffffu);
        uint4 old = 0;
        if (user[1].w != 0) {
            old = halves(kept[slot]);
        }
        kept[slot] = add_halves(old, total);
    }
}
