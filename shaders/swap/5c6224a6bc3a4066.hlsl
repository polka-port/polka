// The largest value of a 16x16 block of a picture into one texel, one group of 256 threads per block.
// The original pairs its waves through shared memory, then joins the four quarters in four chosen lanes: 10 group barriers.
// A largest value does not depend on the order it is taken in, so here each wave takes its own at once and one thread joins the waves:
// 2 group barriers.
Texture2D<float4> source : register(t0, space2);
RWTexture2D<float4> larger : register(u0, space2);

groupshared uint count;
groupshared float part[64];

[WaveSize(32)]
[numthreads(256, 1, 1)]
void main(uint3 group : SV_GroupID, uint index : SV_GroupIndex) {
    float mine = WaveActiveMax(source.Load(int3(group.xy * 16 + uint2(index & 15, index >> 4), 0)).x);
    count = 0;
    GroupMemoryBarrierWithGroupSync();
    if (WaveIsFirstLane()) {
        uint place;
        InterlockedAdd(count, 1, place);
        part[place] = mine;
    }
    GroupMemoryBarrierWithGroupSync();
    if (index == 0) {
        float all = part[0];
        uint n = count;
        for (uint i = 1; i < n; i++) {
            all = max(all, part[i]);
        }
        larger[group.xy] = all;
    }
}
