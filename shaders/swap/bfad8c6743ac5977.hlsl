// Sorts 8x8 tiles into bins by what their pixels' materials need: one record for the left half of a tile and one for the right.
// The original passes each wave's findings to the other through shared words one at a time, and picks the first live thread to write:
// 11 group barriers. Here each wave puts its two findings down at once and the thread with index 0 writes: 2 group barriers.
// A wave with no live pixel reads nothing, as the group did before. The records and their order within a tile are the same.
cbuffer Frame : register(b0) { uint4 frame[2]; }
cbuffer User : register(b128, space1) { uint2 size; uint pitch; }
ByteAddressBuffer objects : register(t0, space2);
ByteAddressBuffer materials : register(t1, space2);
Texture2D<uint4> ids : register(t2, space2);
RWByteAddressBuffer bins : register(u0, space2);

groupshared uint next;
groupshared uint found[4];

static const uint CAP = 0x7fffffc0u;

[WaveSize(32)]
[numthreads(64, 1, 1)]
void main(uint3 group : SV_GroupID) {
    uint lane = WaveGetLaneIndex();
    next = 0;
    GroupMemoryBarrierWithGroupSync();
    uint got;
    InterlockedAdd(next, lane == 0 ? 32u : 0u, got);
    uint index = WaveReadLaneFirst(got) + lane;
    uint x = index & 7;
    uint2 at = group.xy * 8 + uint2(x, (index >> 3) & 7);
    bool inside = at.x < size.x && at.y < size.y;
    uint left = 0, right = 0;
    if (WaveActiveAnyTrue(inside)) {
        uint2 id = ids.Load(int3(at, 0)).xy;
        bool live = inside && (id.x | id.y) != 0;
        if (WaveActiveAnyTrue(live)) {
            uint m = 0;
            if (live) {
                uint base = (((id.x >> 27) | (id.y << 5)) & 8191) * 336;
                uint bias = (frame[1].z >> 28) & 12;
                uint a = objects.Load(base + 88 + bias);
                uint b = objects.Load(base + 140 + bias);
                uint c = objects.Load(base + 312 + bias);
                uint first = a * 176 + 4;
                uint d = materials.Load(min(max(first, first + ((frame[1].z >> 26) & 12)), CAP));
                m = (((d != 0 ? 2u : 0u) | ((c & 0xffff) != 0 ? 1u : 0u) | (((b >> 8) & 255) != 0 ? 4u : 0u)) << 1) | 1;
            }
            left = WaveActiveBitOr(x < 4 ? m : 0u);
            right = WaveActiveBitOr(x < 4 ? 0u : m);
        }
    }
    if (lane == 0) {
        found[(index >> 5) & 1] = left;
        found[2 + ((index >> 5) & 1)] = right;
    }
    GroupMemoryBarrierWithGroupSync();
    if (index == 0) {
        uint bias = min((frame[1].z >> 24) & 12, CAP);
        uint cap = CAP - bias;
        uint word = (group.y << 19) | (group.x << 3);
        uint halves[2] = { found[0] | found[1], found[2] | found[3] };
        for (uint h = 0; h < 2; h++) {
            if (halves[h] != 0) {
                uint kind = halves[h] >> 1;
                uint n;
                bins.InterlockedAdd(min(kind * 4, cap) + bias, 1, n);
                bins.Store(min((pitch * kind + n + 8) * 4, cap) + bias, word | (h << 2));
            }
        }
    }
}
