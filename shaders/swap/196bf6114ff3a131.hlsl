// The sum of the first numbers of a list of records, each thread taking its own stretch.
// The original adds each number to one shared word with two group barriers round every add of the loop.
// Sums do not depend on their order, so here each thread adds up its stretch on its own, each wave its lanes, and only the wave's
// first lane touches the word: 2 group barriers in all.
cbuffer Frame : register(b0) { uint4 frame[3]; }
cbuffer User : register(b128, space1) { uint4 user[1]; }
ByteAddressBuffer records : register(t0, space2);
RWByteAddressBuffer total : register(u0, space2);

groupshared uint sum;

static const uint CAP = 0x7fffffc0u;

[WaveSize(32)]
[numthreads(64, 1, 1)]
void main(uint3 group : SV_GroupID, uint3 thread : SV_GroupThreadID) {
    uint t = ((group.x + frame[1].w) << 6) + thread.x;
    uint c = frame[2].x;
    if (t == 0) {
        sum = 0;
    }
    uint count = user[0].y;
    uint per = (count + 63) >> 6;
    uint mine = 0;
    // (As the original: 4096 rounds at most.)
    for (uint k = 0; k < per && k < 4096; k++) {
        uint i = k + per * t;
        if (count > i) {
            uint at = i << 3;
            mine += records.Load(min(max(at, at + ((c >> 28) & 12)), CAP));
        }
    }
    GroupMemoryBarrierWithGroupSync();
    uint wave = WaveActiveSum(mine);
    if (WaveIsFirstLane()) {
        InterlockedAdd(sum, wave);
    }
    GroupMemoryBarrierWithGroupSync();
    if (t == 0) {
        total.Store((c >> 26) & 12, sum);
    }
}
