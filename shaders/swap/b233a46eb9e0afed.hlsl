// For each column of 16x16 tiles (one group of 256 threads): a mask of the rows whose texel has two different halves
// (low and high 16 bits), written as the bits of a float for the column's texel of the group's row; a second picture gets 0.
// The original has every thread put its row's bit into shared memory (cleared first, read by the column's first thread):
// 2 group barriers and two atomics a thread. Here the column's first thread reads its 16 texels itself: no shared memory,
// no barrier, the same 256 reads a group.
cbuffer User : register(b128, space1) { uint4 user[1]; }
Texture2D<uint4> source : register(t0, space2);
RWTexture2D<float4> nothing : register(u0, space2);
RWTexture2D<float4> masks : register(u1, space2);

[numthreads(16, 16, 1)]
void main(uint3 group : SV_GroupID, uint3 thread : SV_GroupThreadID) {
    if (thread.y != 0)
        return;
    uint2 tile = user[0].xy + group.xy;
    uint column = (tile.x << 4) + thread.x;
    uint mask = 0;
    for (uint row = 0; row < 16; row++) {
        uint texel = source.Load(int3(column, (tile.y << 4) + row, 0)).x;
        mask |= ((texel & 65535) != (texel >> 16) ? 1u : 0u) << row;
    }
    masks[uint2(column, tile.y)] = asfloat(mask).xxxx;
    nothing[uint2(column, tile.y)] = 0.0;
}
