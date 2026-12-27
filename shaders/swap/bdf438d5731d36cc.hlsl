// The least and the most of an n x n block of a picture (kept as steps of a second scale), and each of its values as a step
// between them.
// The original has every thread lower and raise two shared words once per texel (atomics), between 3 group barriers.
// Here each thread keeps the least and most of its own texels, each wave those of its lanes, and only the wave's first lane touches
// the shared words: 4 atomics, 2 group barriers. (Least and most do not depend on the order they are taken in.)
cbuffer User : register(b128, space1) { uint4 user[2]; }
Texture2D<float4> source : register(t0, space2);
RWTexture2D<float4> steps : register(u0, space2);
RWTexture2D<float4> ends : register(u1, space2);

groupshared uint most;
groupshared uint least;

[WaveSize(32)]
[numthreads(64, 1, 1)]
void main(uint3 group : SV_GroupID, uint3 thread : SV_GroupThreadID) {
    uint n = user[0].z;
    uint all = n * n;
    bool has = all > thread.x;
    uint2 corner = n * group.xy;
    if (thread.x == 0) {
        most = 0x43fa0000u;
        least = 0x44bb8000u;
    }
    // (The values are compared as the bits of value + 1000, which is above zero.)
    uint low = 0xffffffffu, high = 0;
    if (has) {
        uint i = thread.x;
        for (uint k = 0;; k++) {
            // (As the original: it gives up after 4096 rounds.)
            if (k == 4096) {
                return;
            }
            uint row = i / n;
            uint bits = asuint(1000.0 + source.Load(int3(corner.x + (i - row * n), corner.y + row, 0)).x);
            low = min(low, bits);
            high = max(high, bits);
            i += 64;
            if (all <= i) {
                break;
            }
        }
    }
    GroupMemoryBarrierWithGroupSync();
    uint wave_low = WaveActiveMin(low), wave_high = WaveActiveMax(high);
    if (WaveIsFirstLane()) {
        InterlockedMin(least, wave_low);
        InterlockedMax(most, wave_high);
    }
    GroupMemoryBarrierWithGroupSync();
    float from = -1000.0 + asfloat(least);
    float to = -1000.0 + asfloat(most);
    float range = to - from;
    uint base = corner.x * n;
    if (asfloat(0x3727c5acu) >= range) {
        if (has) {
            uint i = thread.x;
            for (uint k = 0;; k++) {
                if (k == 4096) {
                    return;
                }
                steps[uint2(base + i, group.y)] = 0.0;
                i += 64;
                if (all <= i) {
                    break;
                }
            }
        }
    } else if (has) {
        uint levels = user[1].x;
        precise float inverse = 1.0 / range;
        precise float scaled = float(levels) * inverse;
        float scale = float(levels) == 0.0 ? 0.0 : scaled;
        uint i = thread.x;
        for (uint k = 0;; k++) {
            if (k == 4096) {
                return;
            }
            uint row = i / n;
            float v = source.Load(int3(corner.x + (i - row * n), corner.y + row, 0)).x;
            uint step = min(levels, uint(round((v - from) * scale)));
            steps[uint2(base + i, group.y)] = asfloat(step);
            i += 64;
            if (all <= i) {
                break;
            }
        }
    }
    if (thread.x == 0) {
        // the two ends as steps of another scale
        float b = asfloat(user[1].y);
        uint levels = user[0].w;
        precise float inverse = 1.0 / (b + b);
        float x = b + from, y = b + to;
        precise float sx = x * inverse, sy = y * inverse;
        float fx = x == 0.0 ? 0.0 : sx, fy = y == 0.0 ? 0.0 : sy;
        uint qx = min(uint(round(fx * float(levels))), levels);
        uint qy = min(uint(round(fy * float(levels))), levels);
        ends[group.xy] = float4(asfloat(qx), asfloat(qy), asfloat(qx), asfloat(qx));
    }
}
