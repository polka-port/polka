// Sums, a least and a most over a 16x16 tile of three pictures (only the texels inside a window count), one group per tile.
// The original adds the 256 threads' values up by halves through shared memory: 9 group barriers.
// Here 16 threads each take a sixteenth in the very same order, and one thread joins the 16: 2 group barriers.
// (The additions are kept strictly in the original's order: precise. The least and most are of the values' bits, as there.)
cbuffer User : register(b128, space1) { float4 user[4]; }
Texture2D<float4> first : register(t0, space2);
Texture2D<float4> second : register(t1, space2);
Texture2D<float4> third : register(t2, space2);
RWTexture2D<float4> firsts : register(u0, space2);
RWTexture2D<float4> seconds : register(u1, space2);
RWTexture2D<float4> thirds : register(u2, space2);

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
        firsts[group.xy] = float4(a[0].xyz, 0.0);
        thirds[group.xy] = float4(b[0].xyz, 0.0);
        seconds[group.xy] = float4(b[0].w, asfloat(least[0]), asfloat(most[0]), a[0].w);
    }
}
