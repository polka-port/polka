// The largest whole number of an 8x8 tile of a picture, one group of 64 threads per tile.
// The original has every thread raise one shared word: 64 atomic maxima between 3 group barriers.
// Here each wave takes the largest of its own lanes and only its first lane touches the word: 2 atomics, 2 group barriers.
cbuffer User : register(b128, space1) { uint4 user[2]; }
Texture2D<float4> source : register(t0, space2);
RWTexture2D<float4> largest : register(u0, space2);

groupshared uint most;

[WaveSize(32)]
[numthreads(64, 1, 1)]
void main(uint3 group : SV_GroupID, uint index : SV_GroupIndex) {
    uint2 in_tile = uint2(index & 7, (index >> 3) & 7);
    bool first = (in_tile.x | in_tile.y) == 0;
    if (first) {
        most = 0;
    }
    uint2 at = min(user[1].zw - 1, group.xy * 8 + in_tile);
    uint mine = uint(source.Load(int3(at, 0)).x);
    GroupMemoryBarrierWithGroupSync();
    uint wave = WaveActiveMax(mine);
    if (WaveIsFirstLane()) {
        InterlockedMax(most, wave);
    }
    GroupMemoryBarrierWithGroupSync();
    if (first) {
        largest[group.xy] = float(most);
    }
}
