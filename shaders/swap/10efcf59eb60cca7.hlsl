// For every texel of 8x8 tiles (one group of 64 threads): the least x and the greatest y of a picture within a round window
// (441 texels of 25x25, each coordinate held inside the picture's bounds), and the same for each 2x2, 4x4 and whole tile for
// three smaller copies; then the texel's own x and y for 2x2, 4x4 and the whole tile for three more.
// The original reads its 441 texels in every thread (28224 reads a group) and passes the 4x4 results through shared memory
// with 2 group barriers. Here the 32x32 texels a group's windows cover are read once (16 a thread), each thread takes its
// window from shared memory, and each smaller texel is worked out by its one thread: 2 group barriers.
// (Least and greatest do not depend on the order they are taken in.)
cbuffer User : register(b128, space1) { int4 user[1]; }
cbuffer Frame : register(b129, space1) { float4 frame[22]; }
Texture2D<float4> source : register(t0, space2);
RWTexture2D<float4> wide : register(u0, space2);
RWTexture2D<float4> wide_eighth : register(u1, space2);
RWTexture2D<float4> own_quarter : register(u2, space2);
RWTexture2D<float4> own_half : register(u3, space2);
RWTexture2D<float4> own_eighth : register(u4, space2);
RWTexture2D<float4> wide_quarter : register(u5, space2);
RWTexture2D<float4> wide_half : register(u6, space2);

// the texels around the tile, 12 to each side: 32 rows of 32
groupshared float2 around[1024];
// per thread: least x and greatest y of its window, then its own texel's x and y
groupshared float4 found[64];

// how far the window reaches to each side in its rows -12..12
static const int reach[25] = { 0, 4, 6, 7, 8, 9, 10, 10, 11, 11, 11, 11, 12, 11, 11, 11, 11, 10, 10, 9, 8, 7, 6, 4, 0 };

float4 join(float4 a, float4 b) {
    return float4(min(a.x, b.x), max(a.y, b.y), min(a.z, b.z), max(a.w, b.w));
}

float4 four(uint i) {
    return join(join(found[i], found[i + 1]), join(found[i + 8], found[i + 9]));
}

float4 sixteen(uint i) {
    return join(join(four(i), four(i + 2)), join(four(i + 16), four(i + 18)));
}

[WaveSize(32)]
[numthreads(64, 1, 1)]
void main(uint3 group : SV_GroupID, uint thread : SV_GroupIndex) {
    int x = int(thread & 7), y = int(thread >> 3);
    int lowest = user[0].x >> 3, highest = user[0].y >> 3;
    int last = (int(frame[21].x) >> 3) - 1;
    int left = int(group.x << 3), top = lowest + int(group.y << 3);
    int2 at = int2(left + x, top + y);

    for (uint k = 0; k < 16; k++) {
        uint i = k * 64 + thread;
        int column = min(max(left - 12 + int(i & 31), 0), last);
        int row = min(max(top - 12 + int(i >> 5), lowest), highest);
        around[i] = source.Load(int3(column, row, 0)).xy;
    }
    GroupMemoryBarrierWithGroupSync();

    float least = 3.40282347e+38, most = -3.40282347e+38;
    for (int down = 0; down < 25; down++) {
        int far = reach[down];
        int middle = (y + down) * 32 + x + 12;
        for (int i = middle - far; i <= middle + far; i++) {
            float2 texel = around[i];
            least = min(least, texel.x);
            most = max(most, texel.y);
        }
    }
    float2 own = around[(y + 12) * 32 + x + 12];
    wide[at] = float4(least, most, least, least);
    found[thread] = float4(least, most, own.x, own.y);
    GroupMemoryBarrierWithGroupSync();

    if ((thread & 9) == 0) {
        float4 f = four(thread);
        wide_half[at >> 1] = f.xyxx;
        own_half[at >> 1] = f.zwzz;
    }
    if ((thread & 27) == 0) {
        float4 f = sixteen(thread);
        wide_quarter[at >> 2] = f.xyxx;
        own_quarter[at >> 2] = f.zwzz;
    }
    if (thread == 0) {
        float4 f = join(join(sixteen(0), sixteen(4)), join(sixteen(32), sixteen(36)));
        wide_eighth[at >> 3] = f.xyxx;
        own_eighth[at >> 3] = f.zwzz;
    }
}
