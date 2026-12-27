// Per 8x8 tile of a layer: the texels that hold something are put on a list (512 entries at most, a count ahead of them).
// The original, a console wave of 64 run as two waves of 32, hands out thread numbers and carries ballots, counts and the list's
// base from one half to the other through shared memory: 9 group barriers (17 before the translator's last change).
// Here each wave of 32 takes its own run of the list: no shared memory, no barrier. The entries are the same, their order in
// the list is not (it never was the same from one group to the next).
cbuffer Frame : register(b0) { uint4 frame[2]; }
RWByteAddressBuffer list : register(u0, space2);
RWBuffer<float4> filled : register(u1, space2);

[WaveSize(32)]
[numthreads(64, 1, 1)]
void main(uint3 group : SV_GroupID, uint index : SV_GroupIndex) {
    uint2 p = (group.xy << 3) + uint2(index & 7, (index >> 3) & 7);
    uint side = frame[1].y;
    bool on = false;
    if (side > p.x && side > p.y && frame[1].z > group.z) {
        on = asuint(filled[min((side * group.z + p.y) * side + p.x, 0x7ffffffu)].x) != 0;
    }
    // (The wave is counted here, where all of its lanes run, by what each lane holds: not by which branch it is in.)
    uint which = (frame[1].w >> 28) & 12;
    uint count = WaveActiveCountBits(on);
    uint before = WavePrefixCountBits(on);
    uint base = 0;
    if (WaveIsFirstLane() && count != 0) {
        list.InterlockedAdd(2044 + which, count, base);
    }
    base = WaveReadLaneFirst(base);
    if (on) {
        uint slot = min(base + before, 509u) << 2;
        list.Store(min(max(slot, slot + which), 0x7fffffc0u), ((p.y << 8) & 1048320) | (p.x << 20) | (group.z & 255));
    }
}
