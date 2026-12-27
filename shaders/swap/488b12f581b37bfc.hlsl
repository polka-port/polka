// Per 8x8 tile: each texel takes the nearest depth of its 3x3 neighbours, follows that neighbour's motion to the last frame,
// and weighs the four texels there by whether they belong to the same kind of surface and lie near enough.
// The original keeps two 10x10 caches in shared memory and fills them at different times: 4 group barriers.
// Here both caches are filled first: 1 group barrier. The same texels are loaded, the same number of times.
cbuffer Frame : register(b0) { uint4 frame[2]; }
cbuffer User : register(b128, space1) { float4 user[2]; }
ByteAddressBuffer view : register(t128, space1);
Texture2D<float4> depth : register(t0, space2);
Texture2D<uint4> kind : register(t1, space2);
Texture2D<uint4> last_kind : register(t2, space2);
Texture2D<float4> last_depth : register(t3, space2);
Texture2D<float4> motion : register(t4, space2);
RWTexture2D<float4> kinds : register(u0, space2);
RWTexture2D<float4> kept : register(u1, space2);

groupshared float near[100];  // [column * 10 + row]
groupshared uint what[100];   // [row * 10 + column]

float nonzero(float d, float scaled) {
    return d == 0.0 ? 0.0 : scaled;
}

// 1.0 when the last frame's texel is of another kind of surface, or far enough from `best` in depth.
float counts(int2 at, uint kinds_here, float best) {
    if ((last_kind.Load(int3(at, 0)).x & kinds_here) == 0) {
        return 1.0;
    }
    float d = last_depth.Load(int3(at, 0)).x;
    float2 ab = asfloat(view.Load2(8 + ((frame[1].z << 2) & 12)));
    float k = ab.y + 1.0;
    precise float inverse = 1.0 / (k - best);
    precise float a = ab.x * inverse;
    precise float b = 1.0 / (k - d);
    return user[1].y < saturate(mad(-ab.x, b, nonzero(ab.x, a))) ? 1.0 : 0.0;
}

[WaveSize(32)]
[numthreads(64, 1, 1)]
void main(uint3 group : SV_GroupID, uint index : SV_GroupIndex) {
    uint2 local = uint2(index & 7, (index >> 3) & 7);
    int2 corner = int2(group.xy << 3) - 1;
    int2 p = int2((group.xy << 3) + local);
    for (uint i = index; i < 100; i += 64) {
        int2 at = corner + int2(i % 10, i / 10);
        near[(i % 10) * 10 + i / 10] = depth.Load(int3(at, 0)).x;
        uint f = kind.Load(int3(at, 0)).y;
        uint bits = ((f & 3) == 1 ? 1 : 0) | ((f & 7) == 2 ? 4 : 0);
        what[i] = bits == 0 ? 8 : bits;
    }
    GroupMemoryBarrierWithGroupSync();
    float best = asfloat(0xff7fffffu);
    int2 from = 0;
    uint kinds_here = 0;
    for (uint dx = 0; dx < 3; dx++) {
        for (uint dy = 0; dy < 3; dy++) {
            kinds_here |= what[(local.y + dy) * 10 + local.x + dx];
            int2 c = p + int2(dx, dy) - 1;
            if ((c.x | c.y) > -1 && !(user[0].x <= float(c.x) || user[0].y <= float(c.y))) {
                float v = near[(local.x + dx) * 10 + local.y + dy];
                if (v > best) {
                    from = c;
                }
                best = max(v, best);
            }
        }
    }
    float2 m = motion.Load(int3(from, 0)).xy;
    float moved = abs(m.x) > asfloat(0x3c23d70au) || abs(m.y) > asfloat(0x3c23d70au) ? 1.0 : 0.0;
    float2 middle = float2(p) + 0.5;
    float2 q = float2(mad(user[0].z, m.x * moved, user[0].z * middle.x), mad(user[0].w, m.y * moved, user[0].w * middle.y));
    float2 s = float2(mad(q.x, user[0].x, -0.5), mad(q.y, user[0].y, -0.5));
    int2 base = int2(floor(s));
    float2 f = frac(s);
    f = float2(f.x >= 1.0 ? asfloat(0x3f7fffffu) : f.x, f.y >= 1.0 ? asfloat(0x3f7fffffu) : f.y);
    float2 g = 1.0 - f;
    float w00 = g.y * g.x, w10 = g.y * f.x, w01 = g.x * f.y, w11 = f.y * f.x;
    float sum = counts(base, kinds_here, best) * w00;
    sum = mad(counts(base + int2(1, 0), kinds_here, best), w10, sum);
    sum = mad(counts(base + int2(0, 1), kinds_here, best), w01, sum);
    sum = mad(counts(base + int2(1, 1), kinds_here, best), w11, sum);
    precise float inverse = 1.0 / (w11 + (w01 + (w10 + w00)));
    precise float scaled = sum * inverse;
    kinds[p] = asfloat(kinds_here);
    kept[p] = nonzero(sum, scaled);
}
