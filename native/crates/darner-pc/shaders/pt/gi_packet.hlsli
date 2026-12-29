// Sort a set of four 8x4 groups locally before traversal. No data is
// shared with another group. The first 64 input groups still own one
// block of 2048 records, and every ray keeps its original pixel and seed.
#if (!defined(GI_QUEUE_WRITE) && !defined(GI_LOCAL_HITS)) || !defined(GI_SINGLE_FRAME) || defined(GI_QUEUE_FAR) || defined(GI_QUEUE_LIGHT)
#error Only the single-frame trace can issue packets
#endif
struct Packet {
    float3 origin;
    float depth;
    float3 direction;
    uint tag;
#ifdef GI_QUEUE_SECTORS
    uint sector;
#endif
};
groupshared uint bins[8];
groupshared uint4 starts[128];
groupshared uint4 directions[128];

#ifdef GI_LOCAL_HITS
#include "gi_local.hlsli"
#endif

#ifdef GI_QUEUE_MATERIALS
#if defined(GI_LAYERED_QUERY)
#error Sorted materials require the same two queries as the direct trace
#endif
// Within this group the surviving rays can be processed in any order.
// Put those that want the same material record in the same bin.
// Keep the three linear rows of the transform exactly, the position
// and direction already in shared memory, and the original pixel tag.
groupshared uint counts[16];
groupshared uint4 keys[128];
groupshared uint4 m0[128];
groupshared uint4 m1[128];
groupshared uint4 m2[128];

bool packet_hit(uint lane, out Met m)
{
    float3 origin = asfloat(starts[lane].xyz);
    float3 dir = asfloat(directions[lane].xyz);
    RayDesc ray;
    ray.Origin = origin; ray.Direction = dir; ray.TMin = 0.05; ray.TMax = 300;
    if (!nearest(nearAS, 0xe5, ray, m)) {
        if (gi_unknown) return false;
        ray.TMin = far_from(origin, dir, ray.TMin);
        if (ray.TMin >= ray.TMax || !nearest(farAS, 0xa0, ray, m)) return false;
    }
    if (gi_unknown) return false;
    uint index = (m.key.x & 0x3fffu) + (m.key.y & 0x00ffffffu);
    return ((m.key.x >> 24u) | (m.key.y >> 24u)) == 0u && index < 16384u;
}

void material_packet(uint lane, uint total, uint group)
{
    // No lane exits this function before both barriers. A lane may be
    // shading a different ray from the one it originally traced.
    Met m = (Met)0;
    bool found = false;
    uint bin = 0u, slot = 0u;
    if (lane < total) {
        records = direct(5);
        found = packet_hit(lane, m);
        if (found) {
            bin = (m.key.x + m.key.y) & 15u;
            InterlockedAdd(counts[bin], 1u, slot);
        }
    }
    GroupMemoryBarrierWithGroupSync();
    uint all_hits = 0u;
    [unroll] for (uint j = 0u; j < 16u; ++j) {
        uint n = counts[j];
        all_hits += n;
        slot += j < bin ? n : 0u;
    }
    if (found && slot < 128u) {
        keys[slot] = uint4(m.key, asuint(m.t));
        m0[slot] = uint4(asuint(m.to_object[0].xyz), asuint(m.bary.x));
        m1[slot] = uint4(asuint(m.to_object[1].xyz), asuint(m.bary.y));
        m2[slot] = uint4(asuint(m.to_object[2].xyz), lane);
    }
    GroupMemoryBarrierWithGroupSync();
    // Each hit has one source, so all_hits <= total. Every shading lane
    // has the same records table as its source, set before traversal.
    if (lane >= all_hits || lane >= total) return;
    uint4 k = keys[lane], a = m0[lane], b = m1[lane], c = m2[lane];
    if (c.w >= total) return;
    Met saved = (Met)0;
    saved.key = k.xyz;
    saved.t = asfloat(k.w);
    saved.bary = asfloat(uint2(a.w,b.w));
    saved.to_object[0].xyz = asfloat(a.xyz);
    saved.to_object[1].xyz = asfloat(b.xyz);
    saved.to_object[2].xyz = asfloat(c.xyz);
    float4 o = asfloat(starts[c.w]);
    uint4 dt = directions[c.w];
    float3 dir = asfloat(dt.xyz);
    uint2 pix = uint2(dt.w & 4095u, (dt.w >> 12u) & 4095u);
    bool packed = (dt.w & (1u << 24u)) != 0u;
    bool delicate = (dt.w & (1u << 25u)) != 0u;
    Surface hit = material_of(saved, dir);
    if (hit.why != 0u || !all(isfinite(hit.colour))) return;
    queue_hit(group, pix, packed, delicate, hit, o.xyz + hit.t*dir, o.w + hit.t);
}
#endif

void make_packet(uint3 gid, uint3 gtid, out Packet ray);

[RootSignature(SUN_RS)]
[numthreads(8,4,4)]
void main(uint3 gid : SV_GroupID, uint3 gtid : SV_GroupThreadID)
{
    // Four rows of the original indirect dispatch are handled together.
    // The host selects this program only if the whole pack uses four rows.
    // This branch is uniform, even on the last group of a list.
    if (!(ud[1].w & 16u) || gid.x >= 28800u || gid.y != 0u || gid.z != 0u) return;
    uint lane = (gtid.z * 4u + gtid.y) * 8u + gtid.x;
    if (lane < 8u) bins[lane] = 0u;
#ifdef GI_LOCAL_HITS
    if (lane == 0u) local_counts = 0u;
#endif
#ifdef GI_QUEUE_MATERIALS
    if (lane < 16u) counts[lane] = 0u;
#endif
    GroupMemoryBarrierWithGroupSync();

    // All lanes reach the barriers. Only valid rays take a slot.
    Packet ray;
    make_packet(uint3(gid.x, gtid.z, 0u), uint3(gtid.xy, 0u), ray);
#ifdef GI_QUEUE_SECTORS
    uint bucket = ray.sector;
#else
    uint bucket = uint(ray.direction.x < 0) | (uint(ray.direction.y < 0) << 1) | (uint(ray.direction.z < 0) << 2);
#endif
#ifdef GI_PACKET_ADJACENT
    // Consecutive bins differ in one sign, in the order 0, 1, 3, 2,
    // 6, 7, 5, 4. Only the bin changes, never the actual direction.
    bucket ^= (bucket >> 1u) ^ (bucket >> 2u);
#endif
    uint rank = 0u;
    bool active = ray.tag != 0xffffffffu;
#ifdef GI_PACKET_WAVE
    // Reserve a run for all active lanes in the same octant of this wave.
    // No lane leaves the branch between the match and the broadcast.
    // The first matching lane belongs to the mask and is still active.
    if (active) {
        if (WaveGetLaneCount() == 32u) {
            uint mask = WaveMatch(bucket).x;
            uint lane_in_wave = WaveGetLaneIndex();
            uint leader = firstbitlow(mask);
            uint start = 0u;
            if (lane_in_wave == leader)
                InterlockedAdd(bins[bucket], countbits(mask), start);
            uint before = countbits(mask & ((1u << lane_in_wave) - 1u));
            rank = WaveReadLaneAt(start, leader) + before;
        } else {
            InterlockedAdd(bins[bucket], 1u, rank);
        }
    }
#else
    if (active) InterlockedAdd(bins[bucket], 1u, rank);
#endif
    GroupMemoryBarrierWithGroupSync();

    uint total = 0u;
    [unroll] for (uint j = 0u; j < 8u; j++) {
        uint n = bins[j];
        total += n;
        rank += j < bucket ? n : 0u;
    }
    if (active && rank < 128u) {
        starts[rank] = asuint(float4(ray.origin, ray.depth));
        directions[rank] = uint4(asuint(ray.direction), ray.tag);
    }
    GroupMemoryBarrierWithGroupSync();
#ifdef GI_LOCAL_HITS
    trace_local(lane, total);
#elif defined(GI_QUEUE_MATERIALS)
    material_packet(lane, total, gid.x << 2u);
#else
    if (lane >= total) return;

    float4 o = asfloat(starts[lane]);
    uint4 dt = directions[lane];
    float3 dir = asfloat(dt.xyz);
    uint2 pix = uint2(dt.w & 4095u, (dt.w >> 12u) & 4095u);
    bool packed = (dt.w & (1u << 24u)) != 0u;
    bool delicate = (dt.w & (1u << 25u)) != 0u;
    records = direct(5);
    Surface hit = surface(o.xyz, dir, 300);
    if (gi_unknown || hit.why != 0u || !all(isfinite(hit.colour))) return;
    queue_hit(gid.x << 2u, pix, packed, delicate, hit, o.xyz + hit.t*dir, o.w + hit.t);
#endif
}
