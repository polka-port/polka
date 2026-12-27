// The mean of two channels over a 32x32 block of a picture, one group of 16x16 threads per block (each takes 2x2 texels).
// The original adds the 256 sums up by halves through shared memory: 9 group barriers.
// Here 16 threads each add up a sixteenth in the very same order, and one thread joins the 16: 2 group barriers.
// (The additions are kept strictly in the original's order: precise.)
cbuffer User : register(b128, space1) { uint4 user[5]; }
Texture2D<float4> source : register(t0, space2);
RWTexture2D<float4> mean : register(u0, space2);

groupshared float2 each[256];
groupshared float2 part[16];

[numthreads(16, 16, 1)]
void main(uint3 group : SV_GroupID, uint3 thread : SV_GroupThreadID) {
    uint2 edge = user[4].xy - 1;
    uint2 at = (thread.xy + group.xy * 16) * 2;
    uint2 a = min(edge, at), b = min(edge, at | 1);
    float2 t0 = source.Load(int3(a, 0)).xy;
    float2 t1 = source.Load(int3(b.x, a.y, 0)).xy;
    float2 t2 = source.Load(int3(a.x, b.y, 0)).xy;
    float2 t3 = source.Load(int3(b, 0)).xy;
    precise float2 mine = ((t1 + t0) + t2) + t3;
    uint i = thread.y * 16 + thread.x;
    each[i] = mine;
    GroupMemoryBarrierWithGroupSync();
    if (i < 16) {
        // what the halvings by 128, 64, 32 and 16 leave in place i
        precise float2 sums[16];
        uint k;
        for (k = 0; k < 16; k++) {
            sums[k] = each[i + 16 * k];
        }
        for (uint m = 8; m != 0; m >>= 1) {
            for (k = 0; k < m; k++) {
                sums[k] = sums[k] + sums[k + m];
            }
        }
        part[i] = sums[0];
    }
    GroupMemoryBarrierWithGroupSync();
    if (i == 0) {
        // the halvings by 8, 4, 2 and 1
        precise float2 sums[16];
        uint k;
        for (k = 0; k < 16; k++) {
            sums[k] = part[k];
        }
        for (uint m = 8; m != 0; m >>= 1) {
            for (k = 0; k < m; k++) {
                sums[k] = sums[k] + sums[k + m];
            }
        }
        // (The weights are 4 for each of the 256 threads: 1024, whatever the order.)
        float weight = 1024.0;
        float least = asfloat(0x38d1b717u);
        precise float inverse = 1.0 / weight;
        float scale = least < weight ? inverse : least;
        precise float2 scaled = sums[0] * scale;
        mean[group.xy] = float4(sums[0].x == 0.0 ? 0.0 : scaled.x, sums[0].y == 0.0 ? 0.0 : scaled.y, weight, 0.0);
    }
}
