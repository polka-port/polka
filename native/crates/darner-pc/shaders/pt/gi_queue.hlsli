// Compact only the rays which have a readable surface. Each block of 64 input
// groups maps to one row of the lighting dispatch. Each block has its own count and
// enough room for all 64 * 32 lanes. One atomic per wave with a hit, no global queue,
// no readback, and no dispatch arguments written by a shader. The first 64 KiB still
// belong to the mirror snapshots. No history and no debug views use this allocation.
static const uint GI_COUNTS = 65536u;
static const uint GI_RAYS = GI_COUNTS + 8192u;
#ifdef GI_QUEUE_PLANES
// Group the position, normal and colour of consecutive rays into three
// adjacent spans. Each block still has 2,048 entries and uses 96 KiB.
static const uint GI_PLANE = 2048u * 16u;
#else
static const uint GI_STRIDE = 48u;
static const uint GI_PLANE = 16u;
#endif

uint count_at(uint group) { return GI_COUNTS + ((group >> 6u) * 4u); }
uint ray_at(uint group, uint i) {
#ifdef GI_QUEUE_PLANES
    return GI_RAYS + (group >> 6u) * (3u * GI_PLANE) + i * 16u;
#else
    return GI_RAYS + (((group >> 6u) << 11u) + i) * GI_STRIDE;
#endif
}

#if defined(GI_QUEUE_CLEAR)
[RootSignature(SUN_RS)]
[numthreads(64,1,1)]
void main(uint j : SV_DispatchThreadID)
{
    if (j < 1800u) image.Store(GI_COUNTS + 4u * j, 0u);
}
#elif defined(GI_QUEUE_WRITE)
void queue_hit(uint group, uint2 pix, bool packed, bool delicate, Surface hit, float3 at_hit, float distance)
{
    uint k = WaveActiveCountBits(true);
    uint start = 0u;
#if defined(GI_QUEUE_LIGHT) || defined(GI_QUEUE_FAR)
#ifdef GI_QUEUE_FAR
    // A near hit goes at the front. An unanswered ray goes at the back.
    // Each lane queues at most one record, even when every near ray misses.
    bool faces = hit.why == 0u;
#else
    // Put likely shadow rays at one end of the same block. This is only
    // ordering. The reader still computes the normalised dot and traces
    // exactly the same rays, including the ones very close to grazing.
    bool faces = dot(hit.normal, -frame_f3(direct(4),272u)) > 0.0;
#endif
    uint front = WaveActiveCountBits(faces);
    uint ahead = WavePrefixCountBits(faces);
    uint behind = WavePrefixCountBits(true) - ahead;
    // At most 2048 hits in all. Neither 16-bit counter can carry.
    if (WaveIsFirstLane()) image.InterlockedAdd(count_at(group), front | ((k - front) << 16u), start);
    uint base = WaveReadLaneFirst(start);
    uint i = faces ? (base & 65535u) + ahead : 2047u - ((base >> 16u) + behind);
#else
    if (WaveIsFirstLane()) image.InterlockedAdd(count_at(group), k, start);
    uint i = WaveReadLaneFirst(start) + WavePrefixCountBits(true);
#endif
    if (i >= 2048u) return;
    uint at = ray_at(group, i);
    uint tag = pix.x | (pix.y << 12u) | (packed ? (1u << 24u) : 0u) | (delicate ? (1u << 25u) : 0u);
    image.Store4(at, uint4(asuint(at_hit), asuint(distance)));
    image.Store4(at + GI_PLANE, uint4(asuint(hit.normal), tag));
#ifdef GI_QUEUE_FAR
    if (faces)
#endif
    image.Store3(at + 2u * GI_PLANE, asuint(hit.colour));
}
#elif defined(GI_QUEUE_READ)
bool take_hit(uint group, uint2 lane, out uint2 pix, out bool packed, out bool delicate,
              out Surface hit, out float3 at_hit, out float distance)
{
    pix = 0u; packed = false; delicate = false;
    hit = (Surface)0; at_hit = 0.0; distance = 0.0;
    uint i = ((group & 63u) << 5u) + (lane.y * 8u + lane.x);
#if defined(GI_QUEUE_LIGHT) || defined(GI_QUEUE_FAR)
    uint counts = image.Load(count_at(group));
    if (i >= (counts & 65535u) && i + (counts >> 16u) < 2048u) return false;
#else
    if (i >= image.Load(count_at(group))) return false;
#endif
    uint at = ray_at(group, i);
    float4 p = asfloat(image.Load4(at));
    uint4 n = image.Load4(at + GI_PLANE);
    hit.normal = asfloat(n.xyz);
#ifdef GI_QUEUE_FAR
    // Reconstruct the record kind from the same counter we used for coverage.
    // A miss carries the original ray in place of a point and normal.
    hit.why = uint(i >= (counts & 65535u));
    if (hit.why == 0u)
#endif
    hit.colour = asfloat(image.Load3(at + 2u * GI_PLANE));
    at_hit = p.xyz; distance = p.w;
    pix = uint2(n.w & 4095u, (n.w >> 12u) & 4095u);
    packed = (n.w & (1u << 24u)) != 0u;
    delicate = (n.w & (1u << 25u)) != 0u;
    return all(pix < uint2(2560,1440));
}
#endif
