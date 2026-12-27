// Sun visibility after larp-more-better 0.9.0 and noasden's VIPT (GPL-3.0-or-later).
// Reuse Polka's actual title table, octahedral decode and projection helpers.
// Table helpers from Polka's 191ecaed66eea3b1 (Tequila/Suspect, jstBRA and ly05010419, GPL-3.0).
#include "../../../../shaders/replace/view_heap_layout.hlsli"
cbuffer UserData : register(b0) { uint4 ud[2]; };
ByteAddressBuffer table_lists : register(t252,space1);
ByteAddressBuffer view_shifts : register(t253,space1);
#define P precise
struct View { uint slot; uint base; };

View constants_at(uint e)
{
    View v;
    bool placed = int(e) < 0;
    v.slot = min(placed ? HEAP_VIEW_SLOT : e, NULL_SLOT);
    v.base = placed ? e << 4u : 0u;
    return v;
}
View raw_view(uint e)
{
    View v;
    v.slot = min(e, NULL_SLOT);
    v.base = view_shifts.Load(min(e, 2097151u) << 2u);
    return v;
}
uint   load1(View v, uint at) { ByteAddressBuffer b = ResourceDescriptorHeap[NonUniformResourceIndex(v.slot)]; return b.Load(v.base + at); }
uint2  load2(View v, uint at) { ByteAddressBuffer b = ResourceDescriptorHeap[NonUniformResourceIndex(v.slot)]; return b.Load2(v.base + at); }
uint3  load3(View v, uint at) { ByteAddressBuffer b = ResourceDescriptorHeap[NonUniformResourceIndex(v.slot)]; return b.Load3(v.base + at); }
uint4  load4(View v, uint at) { ByteAddressBuffer b = ResourceDescriptorHeap[NonUniformResourceIndex(v.slot)]; return b.Load4(v.base + at); }
float  f1(View v, uint at) { return asfloat(load1(v, at)); }
float2 f2(View v, uint at) { return asfloat(load2(v, at)); }
float3 f3(View v, uint at) { return asfloat(load3(v, at)); }
float4 f4(View v, uint at) { return asfloat(load4(v, at)); }

Texture2D<float4> tex(uint e) { Texture2D<float4> r = ResourceDescriptorHeap[NonUniformResourceIndex(min(e, NULL_SLOT))]; return r; }
Texture2D<uint4> tex_uint(uint e) { Texture2D<uint4> r = ResourceDescriptorHeap[NonUniformResourceIndex(min(e, NULL_SLOT))]; return r; }
Texture2DArray<float4> tex_array(uint e) { Texture2DArray<float4> r = ResourceDescriptorHeap[NonUniformResourceIndex(min(e, NULL_SLOT))]; return r; }
RWTexture2D<float4> rwtex(uint e) { RWTexture2D<float4> r = ResourceDescriptorHeap[NonUniformResourceIndex(min(e, NULL_SLOT))]; return r; }
Buffer<uint> buf(uint e) { Buffer<uint> r = ResourceDescriptorHeap[NonUniformResourceIndex(min(e, NULL_SLOT))]; return r; }
RWBuffer<uint> rwbuf(uint e) { RWBuffer<uint> r = ResourceDescriptorHeap[NonUniformResourceIndex(min(e, NULL_SLOT))]; return r; }

// ---------------------------------------------------------------------------------------------------
float len2_yxz(float3 v) { P float r = mad(v.z, v.z, mad(v.x, v.x, v.y * v.y)); return r; }
float3 decode_oct_normal(float3 rgb)
{
    P float3 s = 255.0f * rgb;
    uint3 b = uint3(s);
    uint all = (b.z << 16u) | (b.y << 8u) | b.x;
    P float2 o = mad(0.000488400517f, float2(all & 0xfffu, (all >> 12u) & 0xfffu), -1.0f);
    P float oz = 1.0f - abs(o.x) - abs(o.y);
    P float fold = saturate(-oz);
    P float3 n = float3(o + select(0.0f <= o, -fold, fold), oz);
    P float inv = rsqrt(len2_yxz(n));
    P float3 r = n * inv;
    return r;
}

RaytracingAccelerationStructure nearAS : register(t248,space1);
RaytracingAccelerationStructure farAS : register(t249,space1);
RWByteAddressBuffer image : register(u0);
cbuffer Mode : register(b1) { uint mode; float near_radius; }
// The far structure holds the world in coarser shapes, also where the near one has it in fine ones: a ray looks into it only from where it
// leaves the near one's sphere around the camera, or a coarse shape nearby stands in the way of the light (square shadows). After
// larp-more-better 0.9.0, pt_common.hlsli (SphereExit). Positions are counted from the camera; a radius of 0 has the ray start where it is.
float far_from(float3 origin, float3 dir, float least)
{
    if (!(near_radius > 0.0f && near_radius < 4096.0f)) return least;
    float along = dot(origin, dir);
    float inside = near_radius * near_radius - dot(origin, origin);
    return inside > 0.0f ? max(sqrt(along * along + inside) - along, least) : least;
}

#define SUN_RS "RootFlags(CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED)," \
 "RootConstants(num32BitConstants=8,b0)," \
 "DescriptorTable(SRV(t252,space=1,numDescriptors=4,flags=DESCRIPTORS_VOLATILE|DATA_VOLATILE))," \
 "SRV(t248,space=1,flags=DATA_VOLATILE),SRV(t249,space=1,flags=DATA_VOLATILE)," \
 "UAV(u0,flags=DATA_VOLATILE),RootConstants(num32BitConstants=2,b1),SRV(t7,flags=DATA_VOLATILE)," \
 "StaticSampler(s0,filter=FILTER_MIN_MAG_MIP_LINEAR,addressU=TEXTURE_ADDRESS_WRAP,addressV=TEXTURE_ADDRESS_WRAP)"

// ---------------------------------------------------------------------------------------------------
// What a ray met that is cut out by a texture: the title's record of the triangle (116 bytes each, entry 8 of this pass's own table), its
// corners, their texture coordinates and the cut-out picture. After larp-more-better 0.9.0, pt_scene.hlsli and pt_sun_shadow.hlsl
// (PtResolveRecordOffset, PtDecodeIndices, PtDecodeVertexUV0, MeshCandidate), GPL-3.0-or-later. Here a view's number is the card's slot.
SamplerState linear_wrap : register(s0);
// The frames' data from its beginning: a record's table of textures is counted in bytes from there.
ByteAddressBuffer frames_data : register(t7);
static View records;
#define MET_NOTHING 0u
#define MET_SOLID 1u
#define MET_UNKNOWN 2u
#define SLOT_OF 0x07ffffffu

uint bytes_of(View v) { ByteAddressBuffer b = ResourceDescriptorHeap[NonUniformResourceIndex(v.slot)]; uint n; b.GetDimensions(n); return n > v.base ? n - v.base : 0u; }
uint word16(View v, uint at) { return (load1(v, at & ~3u) >> ((at & 2u) * 8u)) & 0xffffu; }

// The three corners of triangle `primitive`: packed by the console's tool, without indices, or by plain ones.
bool corners_of(uint ib_slot, uint dw1, uint dw6, uint primitive, out uint3 verts)
{
    verts = 0u;
#ifdef GI_LANE
    if (ib_slot >= TITLE_LIMIT) return false;
#endif
    bool swap = (dw1 & 0x40u) != 0u;
    if (dw6 & 0x80000000u) {
        if (ib_slot == 0u) return false;
        View ib = raw_view(ib_slot);
        uint len = bytes_of(ib);
        if (len < 12u) return false;
        uint2 head = load2(ib, 0);
        uint blocks = head.x & 0x1ffffu, words = head.y;
        uint F = 12u + 16u * blocks;
        if (F > len || primitive >= words || primitive >= (len - F) / 4u || words > (len - F) / 4u) return false;
        uint T = load1(ib, F + 4u * primitive);
        uint blk = T >> 21u;
        if (blk >= blocks) return false;
        uint2 d = load2(ib, 12u + 16u * blk);
        uint base = (((d.x >> 14u) & 1u) << 16u) | (d.y & 0xffffu);
        uint3 c = uint3(T & 0x7fu, (T >> 7u) & 0x7fu, (T >> 14u) & 0x7fu);
        if (swap) c = c.zyx;
        uint first = F + 4u * words;
        uint there = (len - first) / 2u;
        if (any(base + c >= there)) return false;
        verts = uint3(word16(ib, first + 2u * (base + c.x)), word16(ib, first + 2u * (base + c.y)), word16(ib, first + 2u * (base + c.z)));
        return true;
    }
    uint first = dw6 & 0x7fffffffu;
    if (primitive > 0x2aaaaaa9u || first > 0x7ffffffdu - 3u * primitive) return false;
    uint i0 = first + 3u * primitive;
    uint3 at = swap ? uint3(i0 + 2u, i0 + 1u, i0) : uint3(i0, i0 + 1u, i0 + 2u);
    if (ib_slot == 0u) { verts = at; return true; }
    Buffer<uint> typed = buf(ib_slot);
    uint count; typed.GetDimensions(count);
    if (any(at >= count)) return false;
    verts = uint3(typed.Load(at.x), typed.Load(at.y), typed.Load(at.z));
    return true;
}

bool coordinates_of(View vb, uint len, uint vertex, out float2 uv)
{
    uv = 0;
    if (len < 16u) return false;
    uint H = load1(vb, 12u);
    uint from = (H >> 7u) & 0x01fffffcu, stride = (H >> 3u) & 60u;
#ifdef GI_LANE
    if (from > len || len - from < 8u || vertex > (len - from - 8u) / max(stride,1u)) return false;
#endif
    uint at = from + vertex * stride;
    if ((H & 15u) == 2u) {
        if (at + 8u > len) return false;
        uv = f2(vb, at);
        return true;
    }
    if (at + 4u > len || len < 128u) return false;
    uint packed = load1(vb, at);
    int sx = int(packed << 16u) >> 16, sy = int(packed) >> 16;
    uv = clamp(float2(sx, sy) * (1.0f / 32767.0f), -1.0f, 1.0f) * f1(vb, 124u);
    return true;
}

// Whether the triangle a ray is about to pass is there at this point of it.
uint met(uint contribution, uint geometry, uint primitive, float2 bary, float t, bool front)
{
    uint high = (contribution >> 24u) | (geometry >> 24u);
    uint index = (contribution & 0x3fffu) + (geometry & 0x00ffffffu);
    if (high != 0u || index >= 16384u) return MET_UNKNOWN;
    uint at = 116u * index;
    uint surface = load1(records, at);
    uint4 geo = load4(records, at + 4u);
    // (Bit 5: what is placed by a projection of its own, trees seen from afar. Not read here.)
    if (geo.x & 32u) return MET_UNKNOWN;
    bool masked = (surface & 7u) == 3u;
    float threshold = f1(records, at + 84u);
    if ((surface & 0x3c000u) != 0u || !(threshold > 0.0f)) return masked ? MET_SOLID : MET_NOTHING;
    bool left_out = (surface & 0x200u) != 0u || (!front && (surface & 0x100u) == 0u);
    if (!masked && left_out) return MET_NOTHING;
    uint vertex_slot = geo.w & SLOT_OF, picture_slot = load1(records, at + 52u) & SLOT_OF;
#ifdef GI_LANE
    if (vertex_slot >= TITLE_LIMIT || picture_slot >= TITLE_LIMIT) return MET_UNKNOWN;
#endif
    if (vertex_slot == 0u || picture_slot == 0u || picture_slot >= NULL_SLOT) return MET_UNKNOWN;
    uint3 corner;
    if (!corners_of(geo.z & SLOT_OF, geo.x, load1(records, at + 24u), primitive, corner)) return MET_UNKNOWN;
    View vb = raw_view(vertex_slot);
    uint len = bytes_of(vb);
    float2 uv0, uv1, uv2;
    if (!coordinates_of(vb, len, corner.x, uv0) || !coordinates_of(vb, len, corner.y, uv1) || !coordinates_of(vb, len, corner.z, uv2)) return MET_UNKNOWN;
    float4 placed = f4(records, at + 68u);
    float2 uv = (uv0 * (1.0f - bary.x - bary.y) + uv1 * bary.x + uv2 * bary.y) * placed.xy + placed.zw;
    if (!all(isfinite(uv))) return MET_UNKNOWN;
    Texture2D<float4> picture = tex(picture_slot);
    uint w, h; picture.GetDimensions(w, h);
    float coarsest = max(log2(float(min(w, h))) - 6.0f, 0.0f);
    float level = min(max(log2(t * 0.00925f) + 7.0f, 0.0f), coarsest);
    return picture.SampleLevel(linear_wrap, frac(uv), level).a >= threshold ? MET_SOLID : MET_NOTHING;
}

// What a ray meets first, and the surface there: its base colour from the first of the material's table of textures and its normal from
// the corners' (after larp-more-better's LoadTriangle and PtDecodeVertexNormal). `why`: 0 read, 1 nothing met, 2 the corners could not
// be read, 3 no table of textures.
struct Met { uint3 key; float2 bary; float t; float3x4 to_object; };

#ifdef GI_LANE
static bool gi_unknown = false;
#endif
bool nearest(RaytracingAccelerationStructure scene, uint mask, RayDesc ray, out Met m)
{
    RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES> q;
    q.TraceRayInline(scene, RAY_FLAG_NONE, mask, ray);
#ifdef GI_LANE
    for (uint n = 0u; q.Proceed(); ++n) {
        if (n >= 64u) { gi_unknown = true; q.Abort(); break; }
#else
    for (uint n = 0u; n < 64u && q.Proceed(); ++n) {
#endif
        if (q.CandidateType() != CANDIDATE_NON_OPAQUE_TRIANGLE) continue;
        uint decision = met(q.CandidateInstanceContributionToHitGroupIndex(), q.CandidateGeometryIndex(), q.CandidatePrimitiveIndex(),
            q.CandidateTriangleBarycentrics(), q.CandidateTriangleRayT(), q.CandidateTriangleFrontFace());
#ifdef GI_LANE
        if (decision == MET_UNKNOWN) gi_unknown = true;
#endif
        if (decision != MET_NOTHING) q.CommitNonOpaqueTriangleHit();
    }
    m = (Met)0;
    if (q.CommittedStatus() != COMMITTED_TRIANGLE_HIT) return false;
    m.key = uint3(q.CommittedInstanceContributionToHitGroupIndex(), q.CommittedGeometryIndex(), q.CommittedPrimitiveIndex());
    m.bary = q.CommittedTriangleBarycentrics();
    m.t = q.CommittedRayT();
    m.to_object = q.CommittedWorldToObject3x4();
    return true;
}

float3 oct10(uint w)
{
    float2 o = float2(w & 0x3ffu, (w >> 10u) & 0x3ffu) * (2.0f / 1023.0f) - 1.0f;
    float3 n = float3(o, 1.0f - abs(o.x) - abs(o.y));
    float t = saturate(-n.z);
    n.xy += select(n.xy >= 0.0f, -t, t);
    return n;
}
float3 oct8(uint w)
{
    float2 o = float2(w & 0xffu, (w >> 8u) & 0xffu) * (2.0f / 255.0f) - 1.0f;
    float3 n = float3(o, 1.0f - abs(o.x) - abs(o.y));
    float t = saturate(-n.z);
    n.xy += select(n.xy >= 0.0f, -t, t);
    return n;
}
float3 tagged(uint w) { return (w & 0x80000000u) ? oct10(w) : oct8(w); }

// A corner's normal, by the words 5 and 7 to 12 of the record.
bool normal_of(View vb, uint len, uint at, uint vertex, out float3 n)
{
    n = float3(0, 0, 1);
    uint dw5 = load1(records, at + 20u) & SLOT_OF;
    uint4 w = load4(records, at + 28u);            // 7, 8, 9, 10
    uint2 last = load2(records, at + 44u);         // 11, 12
#ifdef GI_LANE
    if (last.y || (!dw5 && last.x != 1u)) {
        if (len < 4u || w.z > len - 4u || vertex > (len - 4u - w.z) / max(w.w,1u)) return false;
    } else if (dw5 && (vertex > 0xffffffffu - w.x || w.x + vertex > 0xffffffffu / max(w.y,1u))) return false;
#endif
    if (last.y != 0u || (dw5 == 0u && last.x == 0u)) {
        uint off = w.z + vertex * w.w;
        if (off + 4u > len) return false;
        uint word = load1(vb, off);
        n = float3(word & 0x3ffu, (word >> 10u) & 0x3ffu, (word >> 20u) & 0x3ffu) * (2.0f / 1023.0f) - 1.0f;
        return true;
    }
#ifdef GI_LANE
    if (dw5 >= TITLE_LIMIT) return false;
#endif
    if (dw5 != 0u) {
        Buffer<uint> typed = buf(dw5);
        uint count; typed.GetDimensions(count);
        uint element = (w.x + vertex) * w.y;
        if (element >= count) return false;
        uint word = typed.Load(element);
        n = last.x == 2u ? tagged(word) : oct10(word);
        return true;
    }
    if (last.x == 1u) return true;
    uint off = w.z + vertex * w.w;
    if (off + 4u > len) return false;
    n = tagged(load1(vb, off));
    return true;
}

struct Surface { uint why; float t; float3 colour; float3 normal; };

Surface surface(float3 origin, float3 direction, float reach)
{
    Surface s = (Surface)0;
    RayDesc ray;
    ray.Origin = origin; ray.Direction = direction; ray.TMin = 0.05; ray.TMax = reach;
    Met m;
    if (!nearest(nearAS, 0xe5, ray, m)) {
        ray.TMin = far_from(origin, direction, ray.TMin);
        if (ray.TMin >= ray.TMax || !nearest(farAS, 0xa0, ray, m)) { s.why = 1u; return s; }
    }
    s.t = m.t;
    s.why = 2u;
    uint index = (m.key.x & 0x3fffu) + (m.key.y & 0x00ffffffu);
    if (((m.key.x >> 24u) | (m.key.y >> 24u)) != 0u || index >= 16384u) return s;
    uint at = 116u * index;
    uint4 geo = load4(records, at + 4u);
#ifdef GI_LANE
    if ((geo.x & 32u) || (geo.w & SLOT_OF) >= TITLE_LIMIT) return s;
#endif
    uint3 corner;
    uint vertex_slot = geo.w & SLOT_OF;
    if (vertex_slot == 0u || !corners_of(geo.z & SLOT_OF, geo.x, load1(records, at + 24u), m.key.z, corner)) return s;
    View vb = raw_view(vertex_slot);
    uint len = bytes_of(vb);
    float2 uv0, uv1, uv2;
    if (!coordinates_of(vb, len, corner.x, uv0) || !coordinates_of(vb, len, corner.y, uv1) || !coordinates_of(vb, len, corner.z, uv2)) return s;
    float3 n0, n1, n2;
    if (!normal_of(vb, len, at, corner.x, n0) || !normal_of(vb, len, at, corner.y, n1) || !normal_of(vb, len, at, corner.z, n2)) return s;
    float w0 = 1.0f - m.bary.x - m.bary.y;
    float2 uv = uv0 * w0 + uv1 * m.bary.x + uv2 * m.bary.y;
    float3 n = mul(n0 * w0 + n1 * m.bary.x + n2 * m.bary.y, (float3x3)m.to_object);
    float size = length(n);
    if (!(size > 1e-12f) || !all(isfinite(n))) return s;
    s.normal = n / size;
    if (dot(s.normal, direction) > 0) s.normal = -s.normal;
    s.why = 3u;
    uint table = load1(records, at + 64u);
    if (table == 0u) return s;
    // The record's own picture (word 13, the one its cut-out is read from) where it names one of the material's; else the table's first.
    uint own = load1(records, at + 52u) & SLOT_OF;
#ifdef GI_LANE
    // Refuse unverified table offsets. Only use a direct record picture.
    if (own <= 0x200u || own >= TITLE_LIMIT || !all(isfinite(uv))) return s;
    uint picture = own;
#else
    uint picture = frames_data.Load(table) & SLOT_OF;
#endif
    if (own > 0x200u && own < TITLE_LIMIT) picture = own;
    if (picture == 0u || picture >= TITLE_LIMIT) return s;
    s.colour = saturate(tex(picture).SampleLevel(linear_wrap, uv, clamp(log2(max(m.t * 0.05f, 1.0f)), 0.0f, 6.0f)).rgb);
    s.why = 0u;
    return s;
}

uint as_pixel(float3 c) { uint3 b = uint3(saturate(c) * 255.0f); return 0xff000000u | (b.z << 16u) | (b.y << 8u) | b.x; }

uint seen(float3 direction)
{
    Surface s = surface(0, direction, 4096.0);
    if (s.why == 1u) return 0xffc08040u;
    if (s.why == 2u) return 0xff0000ffu;
    if (s.why == 3u) return 0xffff00ffu;
    return as_pixel(s.colour);
}

// One structure's answer: 0 in the way, 1 clear, -1 clear but for something that could not be read.
float through(RaytracingAccelerationStructure scene, uint flags, uint mask, RayDesc ray)
{
    RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES | RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH> q;
    q.TraceRayInline(scene, flags, mask, ray);
    bool unread = false;
    uint n = 0u;
    for (; q.Proceed(); ++n) {
        // (More candidates than are looked at: what lies behind them is not known.)
        if (n >= 64u) { unread = true; q.Abort(); break; }
        if (q.CandidateType() != CANDIDATE_NON_OPAQUE_TRIANGLE) continue;
        uint it = met(q.CandidateInstanceContributionToHitGroupIndex(), q.CandidateGeometryIndex(), q.CandidatePrimitiveIndex(),
            q.CandidateTriangleBarycentrics(), q.CandidateTriangleRayT(), q.CandidateTriangleFrontFace());
        if (it == MET_SOLID) q.CommitNonOpaqueTriangleHit();
        else if (it == MET_UNKNOWN) unread = true;
    }
#ifdef GI_LANE
    if (unread) gi_unknown = true;
#endif
    if (q.CommittedStatus() == COMMITTED_TRIANGLE_HIT) return 0;
    return unread ? -1 : 1;
}

// The sun's disk as the rays see it, in radians (the real one is 0.0047; the title's shadows are a little softer than that).
#define SUN_RADIUS 0.008f

float visibility(float3 receiver, float3 normal, float3 dir, float z)
{
    RayDesc ray;
    ray.Origin = receiver * 0.9995 + normal * max(0.015, 0.0025 * z);
    ray.Direction = dir;
    ray.TMin = max(0.001, 0.001 * z);
    ray.TMax = 4096.0;
    // Solid triangles decide, and so does what is cut out by a texture where its record can be read. Where one could not (-1), the pixel
    // keeps what the title's own pass made of it, when that ran.
    float near = through(nearAS, RAY_FLAG_NONE, 0xe5, ray);
    if (near == 0) return 0;
    ray.TMin = far_from(ray.Origin, dir, ray.TMin);
    float far = through(farAS, RAY_FLAG_CULL_FRONT_FACING_TRIANGLES, 0xa0, ray);
    if (far == 0) return 0;
    return min(near, far);
}

