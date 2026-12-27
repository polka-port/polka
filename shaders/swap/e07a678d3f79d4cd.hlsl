// Per 4x4x4 block of a stack of cubes (levels of a grid one above the other): the cells that hold something are put on a list
// with a shade by their distance from the level's middle and by the side they are on; the others are marked.
// The original, a console wave of 64 run as two waves of 32, hands out thread numbers and carries the grid's sizes, its own
// whole-number divisions, ballots, counts and the list's base from one half to the other through shared memory: 16 group
// barriers. Here each wave of 32 takes its own run of the list and divides with the machine's division: no shared memory, no
// barrier. The entries are the same, their order in the list is not (it never was the same from one group to the next).
cbuffer Frame : register(b0) { uint4 frame[2]; }
cbuffer Grid : register(b129, space1) { uint4 grid[2]; }
cbuffer User : register(b128, space1) { float4 user[11]; }
ByteAddressBuffer view : register(t0, space2);
RWByteAddressBuffer counts : register(u0, space2);
RWBuffer<float4> cells : register(u1, space2);
RWBuffer<float4> list : register(u2, space2);
RWBuffer<float4> marks : register(u3, space2);

[WaveSize(32)]
[numthreads(64, 1, 1)]
void main(uint3 group : SV_GroupID, uint index : SV_GroupIndex) {
    uint3 p = (group << 2) + uint3(index & 3, (index >> 2) & 3, index >> 4);
    uint which = (frame[1].z >> 28) & 12;
    uint2 sizes = view.Load2(1420 + which);
    uint side = sizes.x, layers = sizes.y;
    uint level = p.z / layers, layer = p.z % layers;
    uint within = layers * p.y + layer + layers * p.x * side;
    uint at = within + grid[1].y * level;
    bool taken = false;
    if (side > p.x && side > p.y && int(p.y | p.x | layer) > -1) {
        // (a level above the first leaves out its middle, which the level below covers)
        uint quarter = side >> 2, quarter_layers = layers >> 2;
        bool middle = quarter < p.x && quarter < p.y && quarter_layers < layer;
        taken = level == 0 || !middle || quarter_layers * 3 - 1 <= layer || quarter * 3 - 1 <= p.y || quarter * 3 - 1 <= p.x;
    }
    bool on = false;
    if (taken) {
        on = asuint(cells[min(at, 0x7ffffffu)].x) != 0;
    }
    // (The wave is counted here, where all of its lanes run, by what each lane holds: not by which branch it is in.)
    uint count = WaveActiveCountBits(on);
    uint before = WavePrefixCountBits(on);
    uint base = 0;
    if (WaveIsFirstLane() && count != 0) {
        counts.InterlockedAdd(44 + ((frame[1].z >> 26) & 12), count, base);
    }
    base = WaveReadLaneFirst(base);
    if (on) {
        uint row = level << 4;
        float4 m = asfloat(view.Load4(min(1428 + row, 0x7fffffc0u - which) + which));
        float k = asfloat(view.Load(min(1520 + row, 0x7fffffc0u - which) + which));
        precise float per_side = 1.0 / float(side);
        precise float per_layer = 1.0 / float(layers);
        float a = mad(m.w, mad((float(p.y) + 0.5) * per_side, 2.0, -1.0), m.y);
        float b = mad(m.w, mad((float(p.x) + 0.5) * per_side, 2.0, -1.0), m.x);
        float c = mad(k, mad((float(layer) + 0.5) * per_layer, 2.0, -1.0), m.z);
        float square = mad(c, c, mad(b, b, a * a));
        float per_length = rsqrt(max(square, asfloat(0x00800000u)));
        float far = sqrt(square);
        float3 side_of = user[10].xyz;
        bool facing = 0.0 < mad(-(per_length * c), side_of.z, mad(per_length * b, -side_of.x, -(side_of.y * (per_length * a))));
        uint shade = uint((255.0 * saturate(asfloat(0xbb83126fu) * (far + -250.0))) * mad(facing ? 1.0 : 0.0, 0.25, 0.75));
        list[min(base + before, 0x7ffffffu)] = asfloat((shade << 24) | (at & 8388607));
    } else {
        marks[min(at, 0x7ffffffu)] = asfloat(0xffffffffu);
    }
}
