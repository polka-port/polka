// The mean of the least and of the greatest value around 64 points of a picture: one group of 64 threads, one texel out.
// The original hands out thread numbers, adds up each wave of 32 through its lanes and passes one half's sums to the other
// through shared memory: 3 group barriers. Here every thread leaves its two values in shared memory and the first adds them
// up, in the original's order: 1 group barrier.
cbuffer User : register(b128, space1) { float4 user[9]; }
Texture2D<float4> source : register(t0, space2);
SamplerState taken : register(s0);
RWTexture2D<float4> means : register(u0, space2);

groupshared float2 each[64];

// The sum of a wave's 32 as its first lane has it: neighbours 1, 2, 8 and 16 away, then 4.
float2 thirty_two(uint from) {
    float2 s3[4];
    for (uint k = 0; k < 4; k++) {
        // (lanes 0, 4, 16, 20: each with those 8 further)
        uint at = from + (k & 1) * 4 + (k >> 1) * 16;
        float2 s2[2];
        for (uint j = 0; j < 2; j++) {
            uint l = at + j * 8;
            s2[j] = (each[l + 1] + each[l]) + (each[l + 3] + each[l + 2]);
        }
        s3[k] = s2[0] + s2[1];
    }
    return (s3[1] + s3[3]) + (s3[0] + s3[2]);
}

[WaveSize(32)]
[numthreads(64, 1, 1)]
void main(uint3 group : SV_GroupID, uint index : SV_GroupIndex) {
    uint2 p = (group.xy << 3) + uint2(index & 7, (index >> 3) & 7);
    uint4 window = asuint(user[8]);
    uint2 q = min(window.xy + ((p << 1) | 1), window.zw - 1);
    float2 uv = user[0].xy * float2(q);
    float4 low = source.GatherRed(taken, uv);
    float4 high = source.GatherGreen(taken, uv);
    each[index] = float2(min(low.x, min(min(low.y, low.z), low.w)), max(high.x, max(max(high.y, high.z), high.w)));
    GroupMemoryBarrierWithGroupSync();
    if (index == 0) {
        float count = 32.0 + 32.0;
        float2 sum = thirty_two(32) + thirty_two(0);
        float per_count = asfloat(0x38d1b717u) < count ? 1.0 / count : asfloat(0x38d1b717u);
        means[group.xy] = float4(sum.x == 0.0 ? 0.0 : per_count * sum.x, sum.y == 0.0 ? 0.0 : per_count * sum.y, count, 0.0);
    }
}
