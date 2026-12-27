// Sorts 8x8 tiles into two lists: those whose marked pixels all say the same within each wave, and the others.
// The original counts the marked pixels and the agreeing ones across the two waves in two exchanges: 5 group barriers.
// Here each wave puts both counts down at once and the thread with index 0 adds them: 2 group barriers.
cbuffer Frame : register(b0) { uint4 frame[2]; }
cbuffer User : register(b128, space1) { uint4 user[2]; }
ByteAddressBuffer sets : register(t0, space2);
ByteAddressBuffer objects : register(t1, space2);
Texture2D<uint4> ids : register(t2, space2);
RWByteAddressBuffer kinds : register(u0, space2);
RWByteAddressBuffer list : register(u1, space2);
RWByteAddressBuffer counts : register(u2, space2);
RWByteAddressBuffer others : register(u3, space2);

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
    uint local = index & 63;
    uint2 at = uint2((group.x << 3) | (index & 7), (group.y << 3) + ((index >> 3) & 7));
    uint c = frame[1].z;
    uint word = 0;
    bool marked = false;
    if (user[0].x > at.x && user[0].y > at.y) {
        uint id = ids.Load(int3(at, 0)).y;
        if (id != 0) {
            uint a = objects.Load((id >> 16) * 48 + 32 + ((c >> 26) & 12));
            uint k = ((id & 65535) - 1) * 12 + 8;
            uint b = kinds.Load(min(max(k, k + ((c >> 24) & 12)), CAP));
            uint low = a & 65535;
            uint set = sets.Load(low * 8 + ((c >> 28) & 12));
            uint first = (user[1].x & b) >> (firstbitlow(user[1].x) & 31);
            uint second = (user[1].y & b) >> (firstbitlow(user[1].y) & 31);
            word = (first << 16) | set | (second << 24);
            marked = first < 64 && low != 0 && set != 0xffffffffu;
        }
    }
    bool same = false;
    if (marked) {
        same = WaveReadLaneFirst(word) == word;
    }
    uint all = WaveActiveCountBits(marked), agree = WaveActiveCountBits(same);
    if (lane == 0) {
        found[(index >> 5) & 1] = all;
        found[2 + ((index >> 5) & 1)] = agree;
    }
    GroupMemoryBarrierWithGroupSync();
    uint total = found[0] + found[1];
    if (local == 0 && total != 0) {
        bool alike = total == found[2] + found[3];
        uint off = alike ? 0u : 32u;
        uint place;
        counts.InterlockedAdd(off + ((c >> 20) & 12), 1, place);
        uint unused;
        others.InterlockedAdd(off + ((c >> 18) & 12), 1, unused);
        uint slot = (alike ? place : user[0].w * user[0].z - 1 - place) << 2;
        list.Store(min(max(slot, slot + ((c >> 22) & 12)), CAP), (group.y << 16) | (group.x & 65535));
    }
}
