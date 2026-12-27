// The sum of a list of numbers, by one group of 64 threads (each takes every 64th).
// The original has every thread add its part to one shared word: 64 atomic adds between 3 group barriers.
// Here each wave adds up its own lanes and only its first lane touches the word: 2 atomic adds, 2 group barriers.
cbuffer Frame : register(b0) { uint4 frame[2]; }
cbuffer User : register(b128, space1) { uint4 user[4096]; }
Buffer<float4> numbers : register(t0, space2);
RWBuffer<float4> total : register(u0, space2);

groupshared uint sum;

[WaveSize(32)]
[numthreads(64, 1, 1)]
void main(uint3 thread : SV_GroupThreadID) {
    if (thread.x == 0) {
        sum = 0;
    }
    uint count = user[frame[1].z + 49].z;
    uint mine = 0;
    if (count > thread.x) {
        uint i = thread.x;
        for (uint n = 0;; n++) {
            // (As the original: it gives up after 4096 rounds.)
            if (n == 4096) {
                return;
            }
            mine += asuint(numbers[min(i, 134217727u)].x);
            i += 64;
            if (count <= i) {
                break;
            }
        }
    }
    GroupMemoryBarrierWithGroupSync();
    uint wave = WaveActiveSum(mine);
    if (WaveIsFirstLane()) {
        InterlockedAdd(sum, wave);
    }
    GroupMemoryBarrierWithGroupSync();
    if (thread.x == 0) {
        total[0] = asfloat(sum);
    }
}
