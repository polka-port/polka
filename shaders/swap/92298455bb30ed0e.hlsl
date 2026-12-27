// Sums, a least and a most over a 16x16 tile of three pictures (only the texels inside a window count), and from them a few
// values kept in fixed texels of the output (blended with what was there).
// The original adds the 256 threads' values up by halves through shared memory: 9 group barriers.
// Here 16 threads each take a sixteenth in the very same order, and one thread joins the 16: 2 group barriers.
// (The additions are kept strictly in the original's order: precise. The least and most are of the values' bits, as there.)
cbuffer User : register(b128, space1) { float4 user[15]; }
Texture2D<float4> first : register(t0, space2);
Texture2D<float4> second : register(t1, space2);
Texture2D<float4> third : register(t2, space2);
RWTexture2D<float4> kept : register(u0, space2);

float nonzero(float d, float scaled) {
    return d == 0.0 ? 0.0 : scaled;
}

// The colour's parts over its largest, taken from the mean `q`, and the weight that follows from how far apart they are.
float3 spread(float3 c, float q, float inverse_span, float4 k, float gain, out float weight) {
    float most = max(max(c.x, c.y), c.z);
    float3 d = c - q;
    precise float inverse = 1.0 / (asfloat(0x358637bdu) + most);
    precise float3 scaled = inverse * d;
    float3 n = float3(nonzero(d.x, scaled.x), nonzero(d.y, scaled.y), nonzero(d.z, scaled.z));
    float high = max(max(n.x, n.y), n.z);
    float low = min(min(n.x, n.y), n.z);
    float t = saturate(abs(high) + abs(low)) - k.x;
    precise float u = t * inverse_span;
    weight = mad(mad(saturate(nonzero(t, u)), k.w - k.z, k.z + -1.0), gain, 1.0);
    return n;
}

struct Sums {
    float4 a;   // the first picture's xyz, the second's w
    float4 b;   // the third picture's xyz, the second's x
    uint least; // of the second's y
    uint most;  // of the second's z
};

groupshared Sums each[256];
groupshared Sums part[16];

void halve(inout precise float4 a[16], inout precise float4 b[16], inout uint least[16], inout uint most[16]) {
    for (uint m = 8; m != 0; m >>= 1) {
        for (uint k = 0; k < m; k++) {
            a[k] = a[k] + a[k + m];
            b[k] = b[k] + b[k + m];
            least[k] = min(least[k], least[k + m]);
            most[k] = max(most[k], most[k + m]);
        }
    }
}

[numthreads(16, 16, 1)]
void main(uint3 group : SV_GroupID, uint3 thread : SV_GroupThreadID) {
    uint2 at = group.xy * 16 + thread.xy;
    uint i = thread.y * 16 + thread.x;
    float2 f = float2(at);
    float2 from = user[3].zw * user[2].xy, to = user[3].zw * user[2].zw;
    Sums mine;
    mine.a = 0.0;
    mine.b = 0.0;
    mine.least = 0x7f7fffffu;
    mine.most = 0;
    if (f.x >= from.x && f.y >= from.y && f.x < to.x && f.y < to.y) {
        float4 s = second.Load(int3(at, 0));
        mine.a = float4(first.Load(int3(at, 0)).xyz, s.w);
        mine.b = float4(third.Load(int3(at, 0)).xyz, s.x);
        mine.least = asuint(s.y);
        mine.most = asuint(s.z);
    }
    each[i] = mine;
    GroupMemoryBarrierWithGroupSync();
    precise float4 a[16], b[16];
    uint least[16], most[16];
    uint k;
    if (i < 16) {
        // what the halvings by 128, 64, 32 and 16 leave in place i
        for (k = 0; k < 16; k++) {
            Sums one = each[i + 16 * k];
            a[k] = one.a;
            b[k] = one.b;
            least[k] = one.least;
            most[k] = one.most;
        }
        halve(a, b, least, most);
        Sums sixteenth;
        sixteenth.a = a[0];
        sixteenth.b = b[0];
        sixteenth.least = least[0];
        sixteenth.most = most[0];
        part[i] = sixteenth;
    }
    GroupMemoryBarrierWithGroupSync();
    if (i == 0) {
        // the halvings by 8, 4, 2 and 1
        for (k = 0; k < 16; k++) {
            Sums one = part[k];
            a[k] = one.a;
            b[k] = one.b;
            least[k] = one.least;
            most[k] = one.most;
        }
        halve(a, b, least, most);
        float q = b[0].w, p = a[0].w;
        float n = asfloat(least[0]), m = asfloat(most[0]);
        float k1 = user[12].z, k2 = user[12].w;
        float3 mean = float3(q, n, m);
        if (!(k1 >= 1.0)) {
            float3 old = kept[uint2(4, 0)].xyz;
            mean = float3(mad(k1, q - old.x, old.x), mad(k1, n - old.y, old.y), mad(k1, m - old.z, old.z));
        }
        float4 k = user[13];
        precise float inverse_span = 1.0 / (k.y + (asfloat(0x3089705fu) - k.x));
        float w1, w2;
        float3 n1 = spread(a[0].xyz, q, inverse_span, k, user[14].x, w1);
        float3 r1 = w1 * n1;
        if (!(k2 >= 1.0)) {
            float3 old = kept[uint2(2, 0)].xyz;
            r1 = float3(mad(k2, r1.x - old.x, old.x), mad(k2, r1.y - old.y, old.y), mad(k2, r1.z - old.z, old.z));
        }
        float3 n2 = spread(b[0].xyz, q, inverse_span, k, user[14].x, w2);
        kept[uint2(2, 0)] = float4(r1, w1);
        float3 r2 = w2 * n2;
        if (k2 < 1.0) {
            float3 old = kept[uint2(3, 0)].xyz;
            r2 = float3(mad(k2, r2.x - old.x, old.x), mad(k2, r2.y - old.y, old.y), mad(k2, r2.z - old.z, old.z));
        }
        kept[uint2(3, 0)] = float4(r2, w2);
        kept[uint2(4, 0)] = float4(mean, p);
        kept[group.xy] = float4(q, n, m, p);
    }
}
