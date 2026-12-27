// Per cell of a grid (one group of 64 threads each): the cell's records (up to 64, 48 bytes each) are copied to the end of two
// tables that share a counter, and to a third table with its own counter; a flag says that something was added.
// The original, a console wave of 64 run as two waves of 32, hands out thread numbers, parks each record in shared memory and
// carries ballots, counts and the tables' bases from one half to the other through it: 20 group barriers. Here each wave of 32
// takes its own run of the tables and keeps its record in registers: no shared memory, no barrier. The records are the same,
// their order in the tables is not (it never was the same from one group to the next).
cbuffer Frame : register(b0) { uint4 frame[2]; }
cbuffer User : register(b128, space1) { uint4 user[4]; }
ByteAddressBuffer handles : register(t252, space1);
RWByteAddressBuffer third : register(u0, space2);
RWByteAddressBuffer records : register(u1, space2);
RWByteAddressBuffer first : register(u2, space2);
RWByteAddressBuffer second : register(u3, space2);
RWByteAddressBuffer third_count : register(u4, space2);
RWByteAddressBuffer cell_counts : register(u5, space2);
RWByteAddressBuffer first_count : register(u6, space2);
RWByteAddressBuffer cell_records : register(u7, space2);

uint within(uint offset, uint which) {
    return min(offset, 0x7fffffc0u - which) + which;
}

uint word(uint offset, uint which) {
    return min(max(offset, offset + which), 0x7fffffc0u);
}

void put(RWByteAddressBuffer table, uint at, uint which, uint2 a, uint2 b, uint4 c, uint4 d) {
    table.Store4(within(at + 32, which), d);
    table.Store4(within(at + 16, which), c);
    table.Store2(within(at + 8, which), b);
    table.Store2(within(at, which), a);
}

[WaveSize(32)]
[numthreads(64, 1, 1)]
void main(uint3 group : SV_GroupID, uint index : SV_GroupIndex) {
    uint z = frame[1].z;
    bool on = false;
    uint2 a = 0, b = 0;
    uint4 c = 0, d = 0;
    if (!(user[3].y <= group.x || user[3].z <= group.y)) {
        uint cell = user[3].y * group.y + group.x;
        if (cell_counts.Load(word(cell << 2, (z >> 18) & 12)) > index) {
            on = true;
            uint from = cell_records.Load(word(((cell << 6) + index) << 2, (z >> 14) & 12)) * 48;
            uint which = (z >> 26) & 12;
            a = records.Load2(within(from, which));
            b = records.Load2(within(from + 8, which));
            c = records.Load4(within(from + 16, which));
            d = records.Load4(within(from + 32, which));
        }
    }
    // (The wave is counted here, where all of its lanes run, by what each lane holds: not by which branch it is in.)
    uint count = WaveActiveCountBits(on);
    uint before = WavePrefixCountBits(on);
    uint each = user[3].w;
    uint base = 0, third_base = 0;
    if (WaveIsFirstLane() && count != 0) {
        first_count.InterlockedAdd(4 + ((z >> 16) & 12), count, base);
        third_count.InterlockedAdd(4 + ((z >> 20) & 12), count * each, third_base);
    }
    base = WaveReadLaneFirst(base);
    third_base = WaveReadLaneFirst(third_base);
    if (on) {
        uint at = (base + before) * 48;
        put(first, at, (z >> 24) & 12, a, b, c, d);
        RWBuffer<float4> added = ResourceDescriptorHeap[handles.Load(((frame[1].y + 160) >> 5) << 2) & 0x0fffffffu];
        added[1] = asfloat(1u);
        put(second, at, (z >> 22) & 12, a, b, c, d);
        // (the place in the third table: the counter's units over the units of one record, as the original works it out)
        float units = float(third_base + before * each);
        precise float per_record = 1.0 / float(each);
        precise float place = units * per_record;
        put(third, uint(units == 0.0 ? 0.0 : place) * 48, (z >> 28) & 12, a, b, c, d);
    }
}
