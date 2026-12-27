// Texels of an 8x8 tile (one group of 64 threads) sorted into 8 lists by the way their mirrored view ray points; the lists'
// counters sit with the cell of the picture that the tile's first row is in.
// The original counts the 8 kinds in shared memory with atomic adds, lets the first 8 threads take the runs and hands the runs
// back through shared memory: 7 group barriers. Here each wave of 32 counts its own lanes and takes its own runs: no shared
// memory, no barrier. The entries are the same, their order in a list is not (it was the order the atomic adds fell in).
cbuffer Frame : register(b0) { uint4 frame[3]; }
cbuffer User : register(b128, space1) { float4 user[64]; }
ByteAddressBuffer view : register(t128, space1);
Buffer<float4> tiles : register(t0, space2);
Buffer<float4> starts : register(t1, space2);
Texture2D<uint4> packed : register(t2, space2);
RWByteAddressBuffer counts : register(u0, space2);
RWBuffer<float4> lists : register(u1, space2);

// 1 / a as the console has it (rounded right), from the host's.
float exact_reciprocal(float a) {
    float r = 1.0 / a;
    uint bits = asuint(a);
    if ((((bits >> 23) & 255) - 1) <= 250) {
        uint ma = (bits & 8388607) | 8388608;
        uint mr = (asuint(r) & 8388607) | 8388608;
        float size = (asfloat(asuint(r) & 0x7fffffffu) * asfloat(bits & 0x7f800000u)) * asfloat(0x34000000u);
        int off = int(round(float(int(ma * mr)) * size));
        uint next = asuint(r) - uint(off);
        int twice = int((ma * ((next & 8388607) | 8388608)) << 1);
        next -= twice > int(ma) ? 1 : 0;
        next += twice < -int(ma) ? 1 : 0;
        r = asfloat(next);
    }
    return r;
}

[WaveSize(32)]
[numthreads(64, 1, 1)]
void main(uint3 group : SV_GroupID, uint index : SV_GroupIndex) {
    uint x = index & 7, y = (index >> 3) & 7;
    uint level = frame[1].z;
    float a = user[level == 0 ? 0 : (level == 1 ? 1 : 2)].x;
    float b = user[level == 0 ? 3 : (level == 1 ? 4 : 5)].x;
    uint side = a < b ? 1 : 2;
    uint shift = a >= b ? 1 : 0;
    uint tile = group.x + frame[2].z;
    uint whole = tile / (side * side);
    uint part = tile - whole * (side * side);
    uint corner = asuint(tiles[min(whole, 0x7ffffffu)].x);
    uint2 first = uint2(((part & (side - 1)) << 3) + (corner & 65535), (corner >> 16) + ((part >> shift) << 3));
    uint2 p = first + uint2(x, y);
    uint cell_side = asuint(user[11].y);
    uint cells_across = asuint(user[(level + 49) & 0x0fffffffu].x);
    float2 size = user[level & 0x0fffffffu].xy;
    uint cell = cells_across * (p.y / cell_side) + (p.x / cell_side);
    bool counted = false;
    uint kind = 0;
    if (size.y > float(p.y) && size.x > float(p.x)) {
        uint v = packed.Load(int3(p, 0)).x;
        if (v != 0xffffffffu) {
            float per_size = exact_reciprocal(size.x);
            uint which = (frame[2].w << 2) & 12;
            float2 d = asfloat(view.Load2(76 + which));
            float3 row_b = asfloat(view.Load3(28 + which));
            float3 row_a = asfloat(view.Load3(16 + which));
            float3 row_c = asfloat(view.Load3(40 + which));
            float ex = mad(asfloat(0x3a000801u), float(v & 4095), -1.0);
            float ey = mad(asfloat(0x3a000801u), float((v >> 12) & 4095), -1.0);
            uint scale = uint(ceil(user[(level + 3) & 0x0fffffffu].x * per_size));
            float fy = 0.5 + float(scale * p.y + ((v >> 25) & 1));
            float fx = 0.5 + float(scale * p.x + ((v >> 24) & 1));
            float ez = (1.0 - abs(ex)) - abs(ey);
            float fold = saturate(-ez);
            float sy = mad(-(d.y + d.y), fy, 1.0);
            float sx = mad(d.x + d.x, fx, -1.0);
            float ny = (0.0 <= ey ? -fold : fold) + ey;
            float nx = (0.0 <= ex ? -fold : fold) + ex;
            float rb = mad(row_b.x, sx, mad(sy, row_b.y, row_b.z));
            float ra = mad(row_a.x, sx, mad(sy, row_a.y, row_a.z));
            float rc = mad(row_c.x, sx, mad(sy, row_c.y, row_c.z));
            float per_normal = rsqrt(max(mad(ez, ez, mad(nx, nx, ny * ny)), asfloat(0x00800000u)));
            float per_ray = rsqrt(mad(rc, rc, mad(ra, ra, rb * rb)));
            float normal_y = ny * per_normal, normal_x = nx * per_normal, normal_z = per_normal * ez;
            float db = rb == 0.0 ? 0.0 : per_ray * rb;
            float da = ra == 0.0 ? 0.0 : per_ray * ra;
            float dc = rc == 0.0 ? 0.0 : per_ray * rc;
            float twice = mad(dc, normal_z, mad(da, normal_x, db * normal_y)) * 2.0;
            float ma = mad(per_ray, ra, -(twice * normal_x));
            float mb = mad(per_ray, rb, -(twice * normal_y));
            float mc = mad(per_ray, rc, -(twice * normal_z));
            float per_sum = 1.0 / ((abs(mb) + abs(ma)) + abs(mc));
            float oa = ma == 0.0 ? 0.0 : ma * per_sum;
            float oc = saturate(mc == 0.0 ? 0.0 : mc * -per_sum);
            float ob = mb == 0.0 ? 0.0 : mb * per_sum;
            float ua = mad(ma, per_sum, 0.0 <= oa ? oc : -oc);
            float ub = mad(mb, per_sum, 0.0 <= ob ? oc : -oc);
            float ha = mad(ua, 0.5, 0.5);
            float hb = mad(ub, 0.5, 0.5);
            kind = (0.5 < hb && 0.5 < ha) ? 1 : 0;
            kind = (0.5 < hb && 0.5 > ha) ? 2 : kind;
            kind = (0.5 > hb && 0.5 < ha) ? 3 : kind;
            if (0.0 < mad(0.5, abs(ua) + -0.5, (abs(ub) + -0.5) * 0.5)) {
                kind |= 4;
            }
            counted = (v & 0xa0000000u) == 0x80000000u;
        }
    }
    // (The wave is counted here, where all of its lanes run, by what each lane holds.)
    uint place = 0;
    for (uint k = 0; k < 8; k++) {
        bool mine = counted && kind == k;
        uint count = WaveActiveCountBits(mine);
        uint before = WavePrefixCountBits(mine);
        uint base = 0;
        if (WaveIsFirstLane() && count != 0) {
            // (the counter of thread k's cell, as in the original)
            uint its_cell = cells_across * (first.y / cell_side) + ((first.x + k) / cell_side);
            uint offset = ((its_cell << 3) + k) << 2;
            counts.InterlockedAdd(min(max(offset, offset + ((frame[2].w >> 28) & 12)), 0x7fffffc0u), count, base);
        }
        base = WaveReadLaneFirst(base);
        if (mine) {
            place = base + before;
        }
    }
    if (counted) {
        uint start = asuint(starts[min((cell << 3) | kind, 0x7ffffffu)].x);
        lists[min(place + start + (cell_side * cell) * cell_side, 0x7ffffffu)] = asfloat((p.y << 16) | p.x);
    }
}
