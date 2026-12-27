// The bits set anywhere in an 8x8 tile of two pictures, and a mark in a table for every pair of set bits.
// The original has every thread OR its two words into two shared words, one after the other: 128 atomics between 4 group barriers.
// Here each wave ORs its own lanes and only its first lane touches the shared words: 4 atomics, 2 group barriers.
cbuffer Frame : register(b0) { uint4 frame[2]; }
cbuffer User : register(b128, space1) { uint4 user[2]; }
Texture2D<float4> second : register(t0, space2);
Texture2D<float4> first : register(t1, space2);
RWByteAddressBuffer pairs : register(u0, space2);
RWTexture2D<float4> firsts : register(u1, space2);
RWTexture2D<float4> seconds : register(u2, space2);

groupshared uint bits[2];

static const uint CAP = 0x7fffffc0u;

[WaveSize(32)]
[numthreads(64, 1, 1)]
void main(uint3 group : SV_GroupID, uint index : SV_GroupIndex) {
    uint2 in_tile = uint2(index & 7, (index >> 3) & 7);
    bool head = (in_tile.x | in_tile.y) == 0;
    if (head) {
        bits[0] = 0;
        bits[1] = 0;
    }
    uint2 at = min(user[1].zw - 1, group.xy * 8 + in_tile);
    uint a = asuint(first.Load(int3(at, 0)).x);
    uint b = asuint(second.Load(int3(at, 0)).x);
    GroupMemoryBarrierWithGroupSync();
    uint wave_a = WaveActiveBitOr(a), wave_b = WaveActiveBitOr(b);
    if (WaveIsFirstLane()) {
        InterlockedOr(bits[1], wave_a);
        InterlockedOr(bits[0], wave_b);
    }
    GroupMemoryBarrierWithGroupSync();
    if (!head) {
        return;
    }
    uint all_b = bits[0], all_a = bits[1];
    firsts[group.xy] = asfloat(all_a);
    seconds[group.xy] = asfloat(all_b);
    if (all_a == 0) {
        return;
    }
    uint bias = (frame[1].z >> 28) & 12;
    uint rest = all_a;
    // (As the original: 4096 rounds of each loop at most, then it gives up.)
    for (uint m = 0;; m++) {
        if (m == 4096) {
            return;
        }
        uint i = firstbitlow(rest);
        uint bit = 1u << (i & 31);
        if (all_b != 0) {
            uint r = all_b;
            for (uint n = 0;; n++) {
                if (n == 4096) {
                    return;
                }
                uint j = firstbitlow(r);
                uint one = 1u << (j & 31);
                uint to = ((j * 30 + i) << 4) + 4;
                pairs.Store(min(max(to, to + bias), CAP), 1u);
                if (r == one) {
                    break;
                }
                r ^= one;
            }
        }
        if (rest == bit) {
            break;
        }
        rest ^= bit;
    }
}
