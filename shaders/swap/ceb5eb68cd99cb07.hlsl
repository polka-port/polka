// The smallest value of a 32x32 block of a picture into one texel, one group of 16x16 threads per block (each takes 2x2).
// The original keeps four values per thread and halves the group nine times through shared memory: 9 group barriers and 1024 shared words.
// A smallest value does not depend on the order it is taken in, so here each wave takes its own at once and one thread joins the waves:
// 2 group barriers.
cbuffer Frame : register(b0) { uint4 frame[2]; }
ByteAddressBuffer table : register(t252, space1);

groupshared uint count;
groupshared float part[256];

[numthreads(16, 16, 1)]
void main(uint3 group : SV_GroupID, uint3 thread : SV_GroupThreadID) {
    uint c = frame[1].x;
    uint e = table.Load((c >> 5) << 2);
    bool other = (e >> 31) != 0;
    ByteAddressBuffer list = ResourceDescriptorHeap[other ? 606783u : (e & 0x0fffffffu)];
    uint length;
    list.GetDimensions(length);
    uint bias = other ? (e << 4) : ((e >> 26) & 12);
    if (((max(length, bias) - bias) >> 4) == 0) {
        return;
    }
    Texture2D<float4> source = ResourceDescriptorHeap[table.Load(((c + 32) >> 5) << 2) & 0x0fffffffu];
    uint w, h, levels;
    source.GetDimensions(0, w, h, levels);
    // (As the original has them: sizes up to 65536.)
    w = ((w - 1) & 65535) + 1;
    h = ((h - 1) & 65535) + 1;
    uint2 at = (thread.xy + group.xy * 16) * 2;
    float least = 1000000.0;
    if (at.x < w && at.y < h) {
        float a = source.Load(int3(at, 0)).x;
        float b = source.Load(int3(at | uint2(1, 0), 0)).x;
        float d = source.Load(int3(at | uint2(0, 1), 0)).x;
        float f = source.Load(int3(at | 1, 0)).x;
        least = min(min(a, b), min(d, f));
    }
    count = 0;
    GroupMemoryBarrierWithGroupSync();
    float mine = WaveActiveMin(least);
    if (WaveIsFirstLane()) {
        uint place;
        InterlockedAdd(count, 1, place);
        part[place] = mine;
    }
    GroupMemoryBarrierWithGroupSync();
    if (thread.x == 0 && thread.y == 0) {
        float all = part[0];
        uint n = count;
        for (uint i = 1; i < n; i++) {
            all = min(all, part[i]);
        }
        RWTexture2D<float4> smaller = ResourceDescriptorHeap[table.Load(((c + 64) >> 5) << 2) & 0x0fffffffu];
        smaller[group.xy] = all;
    }
}
