// Per 8x8 tile of a picture a sixteenth of the view's size: the texels at or above one half are put on a list, and a counter
// (six for each entry) is moved on by as many.
// The original, a console wave of 64 run as two waves of 32, hands out thread numbers and carries ballots, counts and the list's
// base from one half to the other through shared memory: 11 group barriers. Here each wave of 32 takes its own run of the
// list: no shared memory, no barrier. The entries are the same, their order in the list is not (it never was the same from one
// group to the next).
cbuffer Frame : register(b0) { uint4 frame[2]; }
ByteAddressBuffer view : register(t128, space1);
Texture2D<float4> source : register(t0, space2);
RWByteAddressBuffer list : register(u0, space2);
RWByteAddressBuffer counts : register(u1, space2);

[WaveSize(32)]
[numthreads(64, 1, 1)]
void main(uint3 group : SV_GroupID, uint index : SV_GroupIndex) {
    uint2 p = (group.xy << 3) + uint2(index & 7, (index >> 3) & 7);
    int2 size = int2(asfloat(view.Load2(68 + ((frame[1].y << 2) & 12)))) + 15;
    // (a sixteenth, rounded toward zero)
    uint2 tiles = uint2((size + int2(uint2(size >> 31) >> 28)) >> 4);
    bool on = false;
    if (!(tiles.x <= p.x || tiles.y <= p.y)) {
        on = 0.5 <= source.Load(int3(p, 0)).x;
    }
    // (The wave is counted here, where all of its lanes run, by what each lane holds: not by which branch it is in.)
    uint count = WaveActiveCountBits(on);
    uint before = WavePrefixCountBits(on);
    uint base = 0;
    if (WaveIsFirstLane() && count != 0) {
        counts.InterlockedAdd((frame[1].y >> 26) & 12, (count & 16777215) * 6, base);
    }
    base = WaveReadLaneFirst(base);
    if (on) {
        uint slot = (base / 6 + before) << 2;
        list.Store(min(max(slot, slot + ((frame[1].y >> 28) & 12)), 0x7fffffc0u), (p.y << 16) | p.x);
    }
}
