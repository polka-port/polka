// Compact the readable hits of four groups of 32 into this group. The
// shared queue is private to its 128 lanes. It never occupies the
// mirror buffer or outlives the group. Keep full precision throughout.
#if !defined(GI_SINGLE_FRAME) || !defined(GI_QUEUE_PACKETS) || defined(GI_QUEUE_READ) || defined(GI_QUEUE_WRITE) || defined(GI_QUEUE_MATERIALS)
#error Local shading requires the one-pass packet shader
#endif

groupshared uint local_counts;
groupshared uint4 local_points[128];
groupshared uint4 local_normals[128];
groupshared uint3 local_colours[128];

void light_local(uint2 pix, bool packed, bool delicate, Surface hit, float3 at_hit, float total_distance);

void put_local(uint tag, Surface hit, float3 p, float distance)
{
    // All participants have a readable surface. A wave reserves one
    // span, or two disjoint spans growing inwards from the two ends.
    // There are at most 128 records in total, including both spans.
    uint n = WaveActiveCountBits(true);
    uint start = 0u;
#ifdef GI_LOCAL_SUN
    // This changes the order only. The exact cosine and visibility
    // test are still computed when the record is shaded.
    bool front = dot(hit.normal, -frame_f3(direct(4),272u)) > 0.0;
    uint a = WaveActiveCountBits(front);
    uint before = WavePrefixCountBits(front);
    uint behind = WavePrefixCountBits(true) - before;
    if (WaveIsFirstLane()) InterlockedAdd(local_counts, a | ((n - a) << 16u), start);
    uint base = WaveReadLaneFirst(start);
    uint i = front ? (base & 65535u) + before : 127u - ((base >> 16u) + behind);
#else
    if (WaveIsFirstLane()) InterlockedAdd(local_counts, n, start);
    uint i = WaveReadLaneFirst(start) + WavePrefixCountBits(true);
#endif
    if (i < 128u) {
        local_points[i] = asuint(float4(p, distance));
        local_normals[i] = uint4(asuint(hit.normal), tag);
        local_colours[i] = asuint(hit.colour);
    }
}

void trace_local(uint lane, uint total)
{
    if (lane < total) {
        float4 o = asfloat(starts[lane]);
        uint4 dt = directions[lane];
        float3 dir = asfloat(dt.xyz);
        records = direct(5);
        Surface hit = surface(o.xyz, dir, 300);
        if (!gi_unknown && hit.why == 0u && all(isfinite(hit.colour))) {
            put_local(dt.w, hit, o.xyz + hit.t * dir, o.w + hit.t);
        }
    }
    // Nothing returns before this point. A lane that did not trace a
    // ray, or traced an unknown one, can be shading another lane's hit.
    GroupMemoryBarrierWithGroupSync();
    uint count = local_counts;
    if (lane >= (count & 65535u) && lane + (count >> 16u) < 128u) return;
    uint4 nt = local_normals[lane];
    uint2 pix = uint2(nt.w & 4095u, (nt.w >> 12u) & 4095u);
    if (any(pix >= uint2(2560,1440))) return;
    bool packed = (nt.w & (1u << 24u)) != 0u;
    bool delicate = (nt.w & (1u << 25u)) != 0u;
    float4 p = asfloat(local_points[lane]);
    Surface hit = (Surface)0;
    hit.normal = asfloat(nt.xyz);
    hit.colour = asfloat(local_colours[lane]);
    gi_unknown = false;
    records = direct(5);
    light_local(pix, packed, delicate, hit, p.xyz, p.w);
}
