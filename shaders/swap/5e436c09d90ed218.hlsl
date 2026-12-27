// The brightness of a 16x16 tile (only the texels inside a window count): its sum, its sums by thirds of the screen across and down,
// its least and most, and how many texels counted. One group per tile.
// The original adds the 256 threads' values up by halves through shared memory: 9 group barriers.
// Here 16 threads each take a sixteenth in the very same order, and one thread joins the 16: 2 group barriers.
// (The additions are kept strictly in the original's order: precise. The least and most are of the values' bits, as there.)
cbuffer Frame : register(b0) { uint4 frame[2]; }
cbuffer User : register(b128, space1) { float4 user[8]; }
ByteAddressBuffer view : register(t128, space1);
Texture2D<float4> colour : register(t0, space2);
Texture2D<float4> other : register(t1, space2);
RWTexture2D<float4> down : register(u0, space2);
RWTexture2D<float4> whole : register(u1, space2);
RWTexture2D<float4> across : register(u2, space2);

struct Sums {
    float4 a;   // by thirds across, and how many
    float4 b;   // by thirds down, and the sum
    uint least;
    uint most;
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

float nonzero(float d, float scaled) {
    return d == 0.0 ? 0.0 : scaled;
}

[numthreads(16, 16, 1)]
void main(uint3 group : SV_GroupID, uint3 thread : SV_GroupThreadID) {
    uint2 at = group.xy * 16 + thread.xy;
    uint i = thread.y * 16 + thread.x;
    float2 f = float2(at);
    float2 size = user[3].zw;
    float2 from = size * user[2].xy, to = size * user[2].zw;
    float2 span = size * (user[2].zw - user[2].xy);
    precise float inverse = 1.0 / (span.y * span.x);
    Sums mine;
    mine.a = 0.0;
    mine.b = 0.0;
    mine.least = 0x7f7fffffu;
    mine.most = 0;
    if (f.x >= from.x && f.y >= from.y && f.x < to.x && f.y < to.y) {
        float3 c = colour.Load(int3(at, 0)).xyz;
        float exposure = asfloat(view.Load((frame[1].z << 2) & 12));
        float bright = mad(asfloat(0x3d93a92au), exposure * c.z, mad(asfloat(0x3e59999au), exposure * c.x, asfloat(0x3f372474u) * (exposure * c.y)));
        float mix_ = user[7].z;
        if (!(mix_ <= 0.0)) {
            bright = mad(mix_, mad(exposure, other.Load(int3(at, 0)).x, -bright), bright);
        }
        uint magnitude = asuint(bright) & 0x7fffffffu;
        float floor_ = user[4].z;
        // (not a number or without end: the floor; else no lower than it)
        float v = magnitude >= 0x7f800000u ? floor_ : max(floor_, bright);
        float3 by_x = f.x < asfloat(0x3eaaaaabu) * size.x ? float3(v, 0.0, 0.0) : (f.x < asfloat(0x3f2aaaabu) * size.x ? float3(0.0, v, 0.0) : float3(0.0, 0.0, v));
        float3 by_y = f.y < asfloat(0x3eaaaaabu) * size.y ? float3(v, 0.0, 0.0) : (f.y < asfloat(0x3f2aaaabu) * size.y ? float3(0.0, v, 0.0) : float3(0.0, 0.0, v));
        mine.a = float4(by_x, 1.0);
        mine.b = float4(by_y, v);
        mine.least = asuint(v);
        mine.most = asuint(v);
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
        precise float third = 3.0 * inverse;
        precise float sum = b[0].w * inverse, count = a[0].w * inverse;
        down[group.xy] = float4(b[0].xyz * third, 0.0);
        across[group.xy] = float4(a[0].xyz * third, 0.0);
        whole[group.xy] = float4(nonzero(b[0].w, sum), asfloat(least[0]), asfloat(most[0]), nonzero(a[0].w, count));
    }
}
