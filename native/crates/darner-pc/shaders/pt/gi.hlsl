// GPL-3.0-or-later. Tile, camera, oct and RGB9E5 after Polka final_gather (Tequila).
#define GI_LANE 1
#include "hit.hlsli"
struct MainCB { uint4 w[32]; };
struct TileCB { uint4 w[158]; };
uint slot_at(uint i) { return table_lists.Load(ud[0].x + 4u*i); }
View direct(uint i) { View v; v.slot = slot_at(i); v.base = 0; return v; }

// Camera, light and G-buffer views are fixed for all groups in a gather.
// Material textures and vertex/index views still vary per ray in hit.hlsli.
#if (defined(GI_TILE_VIEWS) || defined(GI_CELL_ROWS)) && (!defined(GI_SINGLE_FRAME) || defined(REFLECTED))
#error The shared tile and probe views require the one-frame diffuse gather.
#endif
#ifdef GI_TILE_VIEWS
Texture2D<float4> tile_float(uint e) { Texture2D<float4> r = ResourceDescriptorHeap[min(e, NULL_SLOT)]; return r; }
Texture2D<uint4> tile_uint(uint e) { Texture2D<uint4> r = ResourceDescriptorHeap[min(e, NULL_SLOT)]; return r; }
Buffer<uint> tile_words(uint e) { Buffer<uint> r = ResourceDescriptorHeap[min(e, NULL_SLOT)]; return r; }

float frame_f1(View v, uint at) { return asfloat(shared_view(v).Load(v.base + at)); }
float2 frame_f2(View v, uint at) { return asfloat(shared_view(v).Load2(v.base + at)); }
float3 frame_f3(View v, uint at) { return asfloat(shared_view(v).Load3(v.base + at)); }
float4 frame_f4(View v, uint at) { return asfloat(shared_view(v).Load4(v.base + at)); }
uint frame_load1(View v, uint at) { return shared_view(v).Load(v.base + at); }
uint2 frame_load2(View v, uint at) { return shared_view(v).Load2(v.base + at); }
uint3 frame_load3(View v, uint at) { return shared_view(v).Load3(v.base + at); }
uint4 frame_load4(View v, uint at) { return shared_view(v).Load4(v.base + at); }
#else
#define tile_float tex
#define tile_uint tex_uint
#define tile_words buf
#define frame_f1 f1
#define frame_f2 f2
#define frame_f3 f3
#define frame_f4 f4
#define frame_load1 load1
#define frame_load2 load2
#define frame_load3 load3
#define frame_load4 load4
#endif
float random01(uint x) {
    x ^= x >> 16; x *= 0x7feb352du; x ^= x >> 15; x *= 0x846ca68bu; x ^= x >> 16;
    return float(x >> 8) * (1.0 / 16777216.0);
}
float3 decode_oct24(float3 rgb)
{
    float g = 255.0f * rgb.y;
    float gh = floor(g * 0.0625f);
    float2 e = float2(mad(rgb.x, 255.0f, mad(g, 256.0f, mad(gh, -4096.0f, -2047.5f))), mad(rgb.z, 4080.0f, gh - 2047.5f));
    float nz = 2047.5f - abs(e.x) - abs(e.y);
    float t = max(-nz, 0.0f);
    float2 xy = e + select(e >= 0.0f, -t, t);
    float3 n = float3(xy, nz);
    return n * rsqrt(dot(n, n));
}

uint pack_rgb9e5(float3 c)
{
    float m = max(1.52587891e-05f, max(c.x, max(c.y, c.z)));
    uint e = (asuint(m) + 125845504u) & 2139095040u;
    float bias = asfloat(e);
    return ((e << 4u) + 268435456u) | (asuint(bias + c.z) << 18u) | (asuint(bias + c.y) << 9u) | (asuint(bias + c.x) & 511u);
}

// The title's own cache of light at a point (probes in cascades around the camera): what reaches a surface there from all sides. A ray's hit
// gets it beside the sun's light, so that what lies in shadow sends its share on too. After larp-more-better 0.9.0, pt_gi_shared.hlsli
// (PtSampleBindlessIc, PtIcOctahedral, PtIcHalf4), GPL-3.0-or-later. The constants, the table of cells and the probes' records are raw views.
float2 cache_oct(float3 dir)
{
    float3 q = float3(dir.xy, -dir.z);
    float2 a = abs(q.xy);
    float phi = atan2(a.y, max(a.x, 1e-20)) / (0.5 * 3.14159265359);
    float r = sqrt(max(1.0 - abs(q.z), 0.0));
    float2 oct = float2(r - phi * r, phi * r);
    oct = q.z > 0.0 ? 1.0 - oct.yx : oct;
    return select(q.xy < 0.0, -oct, oct);
}
float4 cache_half4(uint2 w)
{
    return float4(f16tof32(w.x), f16tof32(w.x >> 16u), f16tof32(w.y), f16tof32(w.y >> 16u));
}
bool cached_light(View consts, View table, View sh, uint depth_slot, float3 p, float3 n, out float3 irradiance)
{
    irradiance = 0.0;
    if (shared_size(consts) < 1844u) return false;
    uint cells = shared_size(table) >> 2u, sh_len = shared_size(sh);
    uint count = min(shared1(consts, 1840u), 5u);
    uint2 res = shared2(consts, 1420u);
    if (count == 0u || res.x == 0u || res.y == 0u || res.x > 4096u || res.y > 4096u) return false;
    uint cascade = 0u;
    float4 bias4 = asfloat(shared4(consts, 1588u));
    float sz = asfloat(shared1(consts, 1680u));
    float3 clip = float3(bias4.w * p.xy + bias4.xy, sz * p.z + bias4.z);
    while (any(abs(clip) >= 1.0) && cascade + 1u < count) {
        ++cascade;
        bias4 = asfloat(shared4(consts, 1588u + 16u * cascade));
        sz = asfloat(shared1(consts, 1680u + 16u * cascade));
        clip = float3(bias4.w * p.xy + bias4.xy, sz * p.z + bias4.z);
    }
    if (!all(abs(clip) < 1.0)) return false;
    float2 inv_atlas = asfloat(shared2(consts, 1748u));
    float4 centre4 = asfloat(shared4(consts, 1428u + 16u * cascade));
    float half_h = asfloat(shared1(consts, 1520u + 16u * cascade));
#ifdef GI_SINGLE_FRAME
    Texture2D<float4> seen_tex = ResourceDescriptorHeap[min(depth_slot, NULL_SLOT)];
#else
    Texture2D<float4> seen_tex = tex(depth_slot);
#endif
    float3 extent = float3(res.x, res.x, res.y);
    float3 grid = extent * (clip * 0.5 + 0.5) - 0.5;
    int3 base = int3(floor(grid));
    float3 f = min(frac(grid), 0.99999994);
    float3 sum = 0.0;
    float total = 0.0;
#ifdef GI_CELL_ROWS
    // For interior points the eight neighbouring probes form four adjacent
    // pairs in the cell table. Read them together, preserving corner order.
    // Bound the grid for the index arithmetic and prove the last word is in range.
    bool rows = res.x <= 256u && res.y <= 256u && all(base >= 0) && all(base + 1 < int3(extent));
    uint4 front = 0u, back = 0u;
    if (rows) {
        uint first = uint(base.z) + res.y * (uint(base.y) + res.x * (uint(base.x) + res.x * cascade));
        uint next_x = res.x * res.y;
        rows = first + next_x + res.y + 1u < cells;
        [branch] if (rows) {
            front = uint4(shared2(table, first << 2u), shared2(table, (first + res.y) << 2u));
            back = uint4(shared2(table, (first + next_x) << 2u), shared2(table, (first + next_x + res.y) << 2u));
        }
    }
#endif
    for (uint k = 0u; k < 8u; ++k) {
        int3 corner = int3(k >> 2u, (k >> 1u) & 1u, k & 1u);
        int3 cell = base + corner;
#ifndef GI_CELL_ROWS
        if (any(cell < 0) || any(cell >= int3(extent))) continue;
        uint index = uint(cell.z) + res.y * (uint(cell.y) + res.x * (uint(cell.x) + res.x * cascade));
        if (index >= cells) continue;
        uint probe = shared1(table, index << 2u);
#else
        uint probe;
        [branch] if (rows) {
            probe = front.x;
            front = uint4(front.yzw, back.x);
            back = uint4(back.yzw, 0u);
        } else {
            if (any(cell < 0) || any(cell >= int3(extent))) continue;
            uint index = uint(cell.z) + res.y * (uint(cell.y) + res.x * (uint(cell.x) + res.x * cascade));
            if (index >= cells) continue;
            probe = shared1(table, index << 2u);
        }
#endif
        if (probe == 0xffffffffu || (probe & (1u << 29u)) != 0u) continue;
        uint at = (probe & 0x1ffffu) * 56u;
        if (at + 56u > sh_len) continue;
        float3 cell_clip = (float3(cell) + 0.5) / extent * 2.0 - 1.0;
        float3 probe_pos = float3(centre4.w * cell_clip.xy + centre4.xy, half_h * cell_clip.z + centre4.z);
        float3 to_point = p - probe_pos;
        float apart = length(to_point);
        float facing = max(0.0, 0.5 - 0.5 * dot(to_point * rsqrt(max(dot(to_point, to_point), 1e-12)), n));
        facing = facing < 0.2 ? 25.0 * facing * facing * facing : facing;
        float3 near_corner = lerp(1.0 - f, f, float3(corner));
        float weight = facing * near_corner.x * near_corner.y * near_corner.z;
        if (!(weight > 0.0)) continue;
        uint2 tile = uint2(probe & 127u, (probe >> 7u) & 1023u);
        float2 oct = apart > 0.0 ? cache_oct(to_point / apart) : 0.0;
        float2 uv = (4.0 * oct + 5.0 + 10.0 * float2(tile)) * inv_atlas;
        float2 vf = min(frac(4.0 * oct + 3.5), 0.99999994);
        float4 seen = float4(abs(seen_tex.GatherRed(linear_wrap, uv)) >= apart);
        weight *= max(lerp(lerp(seen.w, seen.z, vf.x), lerp(seen.x, seen.y, vf.x), vf.y), 0.001);
#ifdef GI_SINGLE_FRAME
        // One 56-byte probe, checked above. Never fetch the start of the following probe.
        uint4 a01 = shared4(sh, at);
        uint4 a23 = shared4(sh, at + 16u);
        uint4 a45 = shared4(sh, at + 32u);
        float4 s0 = cache_half4(a01.xy), s1 = cache_half4(a01.zw), s2 = cache_half4(a23.xy);
        float4 s3 = cache_half4(a23.zw), s4 = cache_half4(a45.xy), s5 = cache_half4(a45.zw);
#else
        float4 s0 = cache_half4(load2(sh, at)), s1 = cache_half4(load2(sh, at + 8u)), s2 = cache_half4(load2(sh, at + 16u));
        float4 s3 = cache_half4(load2(sh, at + 24u)), s4 = cache_half4(load2(sh, at + 32u)), s5 = cache_half4(load2(sh, at + 40u));
#endif
        float3 s6 = cache_half4(shared2(sh, at + 48u)).xyz;
        float3 e = 0.886227548 * s0.xyz
                 + 1.023327708 * (n.x * float3(s0.w, s1.w, s2.w) + n.y * s1.xyz + n.z * s2.xyz)
                 + 0.858085215 * (n.x * n.z * s3.xyz + n.y * n.z * s4.xyz + n.x * n.y * s5.xyz)
                 + 0.429042608 * (n.x * n.x - n.y * n.y) * float3(s3.w, s4.w, s5.w)
                 + (0.743124902 * n.z * n.z - 0.247708291) * s6;
        sum += weight * sqrt(max(e, 0.0));
        total += weight;
    }
    if (!(total >= 0.01)) return false;
    float3 root = sum / total;
    irradiance = root * root;
    return all(isfinite(irradiance));
}

#ifndef REFLECTED
#include "temporal.hlsli"
#if defined(GI_QUEUE_CLEAR) || defined(GI_QUEUE_WRITE) || defined(GI_QUEUE_READ)
#include "gi_queue.hlsli"
#endif
#ifndef GI_QUEUE_CLEAR
#ifdef GI_QUEUE_PACKETS
#include "gi_packet.hlsli"
void make_packet(uint3 gid, uint3 gtid, out Packet request) {
    request = (Packet)0;
    request.tag = 0xffffffffu;
#else
#ifdef GI_QUEUE_STRIPS
#if !defined(GI_QUEUE_READ) || !defined(GI_SINGLE_FRAME) || defined(GI_QUEUE_LIGHT) || defined(GI_QUEUE_FAR) || defined(GI_LOCAL_HITS)
#error Strips require one prefix of hits and no history
#endif
void light_group(uint3 gid, uint3 gtid);
[RootSignature(SUN_RS)]
[numthreads(8,4,1)]
void main(uint3 gid : SV_GroupID, uint3 gtid : SV_GroupThreadID) {
    if (gid.x >= 16u || gid.y >= 1800u || gid.z != 0u) return;
    // The trace filled a prefix of at most 2048 hits. Independent
    // groups of 32 keep the same lanes and visit at most four batches.
    // take_hit still checks the last partial batch one lane at a time.
    uint count = min(image.Load(count_at(gid.y << 6u)), 2048u);
    [loop] for (uint j = gid.x; j * 32u < count; j += 16u) {
        gi_unknown = false;
        light_group(uint3(j, gid.y, 0u), gtid);
    }
}
void light_group(uint3 gid, uint3 gtid) {
#else
[RootSignature(SUN_RS)]
[numthreads(8,4,1)]
void main(uint3 gid : SV_GroupID, uint3 gtid : SV_GroupThreadID) {
#endif
#endif
#ifndef GI_QUEUE_READ
    // Undo the four-row dispatch in exactly the same way as final_gather.
    // The queue reader has its own fixed grid and never uses this mapping.
    if (ud[1].w & 16u) {
        if (gid.x >= 28800u || gid.y >= 4u || gid.z != 0u) return;
        gid.x = (gid.x << 2u) + gid.y;
        gid.y = 0u;
    }
#endif
#if defined(GI_QUEUE_WRITE)
    if (gid.x >= 115200u || gid.y != 0u || gid.z != 0u) return;
#elif defined(GI_QUEUE_READ)
    if (gid.x >= 64u || gid.y >= 1800u || gid.z != 0u) return;
#endif
#ifdef GI_QUEUE_READ
    uint2 pix;
    bool packed, delicate;
    Surface hit;
    float3 at_hit;
    float total_distance;
    if (!take_hit(gid.x + 64u * gid.y, gtid.xy, pix, packed, delicate, hit, at_hit, total_distance)) return;
    View lightData = direct(4);
    records = direct(5);
#ifdef GI_QUEUE_FAR
    [branch] if (hit.why == 1u) {
        float3 direction = hit.normal;
        hit = surface(at_hit, direction, 300);
        if (gi_unknown || hit.why != 0u || !all(isfinite(hit.colour))) return;
        at_hit += hit.t * direction;
        total_distance += hit.t;
    }
#endif
    float2 exposure = frame_f2(direct(10),0);
#else
    ConstantBuffer<MainCB> mainData = ResourceDescriptorHeap[slot_at(0)];
    ConstantBuffer<TileCB> tileData = ResourceDescriptorHeap[slot_at(1)];
    if (mainData.w[2].w != 0 ? ud[1].y != 42u : ud[1].x == 42u) return;
    Buffer<uint> tilesIn = tile_words(slot_at(2));
    View lens = direct(3);
    View lightData = direct(4);
    records = direct(5);
    float4 size = frame_f4(lens,68);
    if (any(size.xy != float2(2560,1440)) || any(asfloat(mainData.w[1].xy) != size.xy)) return;
    // A small snapshot keeps the sun, lens and exposure used here together.
    // It goes through GPU memory, with a UAV barrier before glass consumes it.
    if((ud[1].w&9u) && gid.x==0u && all(gtid==0u)) {
        uint offset=((ud[1].w&2u)!=0u ? 2560u*1440u*4u : 0u)+((ud[0].y&255u)<<8u);
        image.Store4(offset+16u,frame_load4(lens,8u));
        image.Store4(offset+32u,frame_load4(lens,24u));
        image.Store3(offset+48u,frame_load3(lens,40u));
        image.Store3(offset+64u,frame_load3(lightData,272u));
        image.Store3(offset+80u,frame_load3(lightData,300u));
        image.Store2(offset+96u,frame_load2(direct(10),0u));
        image.Store(offset+104u,slot_at(13)!=0u ? frame_load1(direct(10),8u) : 0u);
        image.Store4(offset+112u,table_lists.Load4(ud[0].x+4u*13u));
        image.Store4(offset+128u,table_lists.Load4(ud[0].x+4u*18u));
        image.Store4(offset+144u,table_lists.Load4(ud[0].x+4u*22u));
        image.Store3(offset+160u,table_lists.Load3(ud[0].x+104u));
        image.Store(offset+172u,(ud[1].w>>3u)&1u);
        image.Store2(offset,uint2(ud[0].y,0x52524d31u));
    }
    uint group = gid.x + ud[0].w;
    bool checker = mainData.w[31].z != 0;
    uint atTile = (ud[0].z != 0 ? 14400u : 0u) + (group >> (checker ? 2u : 3u));
    uint tileCount; tilesIn.GetDimensions(tileCount);
    if (atTile >= tileCount || group >= (checker ? 57600u : 115200u)) return;
    uint tile = tilesIn[atTile];
    if ((tile & 0x000f000fu) != 0) return;
    uint2 pix;
    pix.x = (tile & 65535u) + ((group << 3u) & 8u) + gtid.x;
    uint ly = ((group & (checker ? 2u : 6u)) << 1u) + gtid.y;
    pix.y = (tile >> 16u) + (checker ? ((pix.x & 1u) + (ly << 1u)) : ly);


    if (any(pix >= uint2(2560,1440))) return;
    // Same branch as final_gather.hlsli. The title binds a 1x1 RGBA
    // placeholder when disabled. It must never be read as a uint mask.
    [branch] if (tileData.w[157].z != 0u && tileData.w[157].w != 0u) {
        uint mask_slot = slot_at(6);
        [branch] if (mask_slot == 0u) return; // missing required mask, keep title's value
        if (tile_uint(mask_slot).Load(int3(pix >> 4,0)).x != 0u) return;
    }
    float depth = tile_float(slot_at(7)).Load(int3(pix,0)).x;
    if (depth == 0) return;
    uint2 full = uint2(size.xy * saturate((float2(pix)+0.5)*asfloat(mainData.w[1].zw)));
    if (any(full >= uint2(2560,1440))) return;
    float full_depth = (mainData.w[20].y & 1u) ? abs(tile_float(slot_at(8)).Load(int3(full,0)).x) : tile_float(slot_at(7)).Load(int3(full,0)).x;
    float4 normal_rough = tile_float(slot_at(9)).Load(int3(pix,0));
    float4 cam8 = frame_f4(lens,8), cam24 = frame_f4(lens,24);
    float3 cam40 = frame_f3(lens,40);
    const float depth_bias = cam8.y + 1.0f;
    const float z = cam8.x / (depth_bias - full_depth);
    const float inv_z = 1.0f / z;
    const float2 step2 = size.zw + size.zw;
    const float2 ndc = float2(mad(step2.x, (float)full.x + 0.5f, -1.0f), mad(-step2.y, (float)full.y + 0.5f, 1.0f));
    const float3 ray = float3(
        mad(cam8.z, ndc.x, mad(cam8.w, ndc.y, cam24.x)),
        mad(cam24.y, ndc.x, mad(cam24.z, ndc.y, cam24.w)),
        mad(cam40.x, ndc.x, mad(cam40.y, ndc.y, cam40.z)));
    const float3 n = decode_oct24(normal_rough.xyz);


    if (!(z > 0 && z < 4096) || !all(isfinite(n)) || !all(isfinite(ray))) return;
    // (Mode 1, a check: every pixel the lane reaches gets a strong magenta, to see that what it writes arrives in the picture.)
    if (mode == 1u) {
        if (mainData.w[2].w != 0) { RWTexture2D<uint> mark = ResourceDescriptorHeap[slot_at(12)]; mark[pix] = pack_rgb9e5(float3(8,0,8)); }
        else { RWTexture2D<float4> mark = ResourceDescriptorHeap[slot_at(11)]; mark[pix] = float4(8,0,8,0); }
        return;
    }
    float2 exposure = frame_f2(direct(10),0);
    if (!all(isfinite(exposure)) || any(exposure <= 0)) return;
    bool packed = mainData.w[2].w != 0u;
#ifdef GI_SINGLE_FRAME
    const bool history = false;
#else
    bool history = (ud[1].w & 8u) != 0u;
#endif
    uint receiver = 0u;
    if ((ud[1].w & 12u) && slot_at(17)!=0u)
        receiver = tile_uint(slot_at(17)).Load(int3(full,0)).y & 7u;
    bool delicate = receiver == 1u || receiver == 5u;
    uint age = 0u, count = 0u;
    float3 prev = 0;
    uint seed = (pix.y * 2560 + pix.x) ^ (ud[0].y * 0x9e3779b9u);
    bool matched = false;
    if (history) {
        matched = previous_light(pix, z*ray,n,z,receiver,exposure,prev,age,count);
        // Refresh moving skin and cars every frame. Stagger refresh on static
        // surfaces. Age also bounds reuse when the pixel moves across phases.
        uint period = delicate || receiver == 2u ? 1u : receiver == 3u ? 2u : 3u;
        uint phase = (pix.x + 2u*pix.y + ud[0].y) % period;
        [branch] if (matched && age+1u < period && phase!=0u) {
            remember(pix,prev,z,normal_rough.xyz,receiver,age+1u,count);
            store_light(packed,pix,prev);
            return;
        }
    }
    float a = random01(seed) * 6.283185307;
    float u = random01(seed ^ 0xabc23417u);
    float3 side = normalize(cross(abs(n.z)<0.9 ? float3(0,0,1) : float3(1,0,0),n));
    float3 dir = sqrt(u)*(cos(a)*side + sin(a)*cross(n,side)) + sqrt(1-u)*n;
    float3 origin = z*ray + n*max(0.02,z*0.0015);
#ifdef GI_QUEUE_PACKETS
    request.origin = origin;
    request.depth = z;
    request.direction = dir;
#ifdef GI_QUEUE_SECTORS
    // Nearby flat surfaces share a tangent frame. Use the same 24 random
    // bits as the azimuth. Multiplication by eight keeps this in [0,8).
    request.sector = uint(random01(seed) * 8.0f);
#endif
    request.tag = pix.x | (pix.y << 12u) | (packed ? (1u << 24u) : 0u) | (delicate ? (1u << 25u) : 0u);
#else
    Surface hit = surface(origin,dir,300);
    // (The fourth word of ours at 2: a ray that meets nothing within its reach brings what the title's cache of light has that way at the
    // pixel, as larp-more-better's full estimator does, in place of the title's own value. Otherwise that one stays.)
#ifndef GI_SINGLE_FRAME
    if (!gi_unknown && hit.why == 1u && ud[1].z == 2u && slot_at(13) != 0u) {
        float3 open_way;
        float cache_scale = frame_f1(direct(10),8);
        if (!all(isfinite(exposure)) || any(exposure <= 0) || !isfinite(cache_scale) || !(cache_scale > 0) || !(cache_scale < 65504.0)
            || !cached_light(direct(13),direct(14),direct(15),slot_at(16),origin,dir,open_way)) return;
        float3 far_light = clamp(open_way * (0.318309873 * cache_scale * exposure.y),0.0,65408.0);
        if (!all(isfinite(far_light))) return;
        if (mainData.w[2].w != 0) { RWTexture2D<uint> dst = ResourceDescriptorHeap[slot_at(12)]; dst[pix] = pack_rgb9e5(far_light); }
        else { RWTexture2D<float4> dst = ResourceDescriptorHeap[slot_at(11)]; dst[pix] = float4(far_light,0); }
        return;
    }
#endif
#ifdef GI_QUEUE_FAR
    // A missing material or an uncertain candidate still leaves the original gather.
    if (gi_unknown || hit.why > 1u || !all(isfinite(hit.colour))) return;
#else
    if (gi_unknown || hit.why != 0 || !all(isfinite(hit.colour))) return; // stock sky on miss
#endif
#endif
#endif
#if defined(GI_QUEUE_WRITE) && !defined(GI_QUEUE_PACKETS)
#ifdef GI_QUEUE_FAR
    bool later = hit.why == 1u;
    if (later) hit.normal = dir;
    queue_hit(gid.x, pix, packed, delicate, hit, later ? origin : origin + hit.t*dir, later ? z : z+hit.t);
#else
    queue_hit(gid.x, pix, packed, delicate, hit, origin + hit.t*dir, z+hit.t);
#endif
#elif !defined(GI_QUEUE_PACKETS) || defined(GI_LOCAL_HITS)
#ifdef GI_LOCAL_HITS
}
void light_local(uint2 pix, bool packed, bool delicate, Surface hit, float3 at_hit, float total_distance)
{
    View lightData = direct(4);
    float2 exposure = frame_f2(direct(10),0);
#endif
    float3 sun = -frame_f3(lightData,272);
    if (!all(isfinite(sun)) || dot(sun,sun)<0.5) return;
    sun = normalize(sun);
    float nl = saturate(dot(hit.normal,sun));
    float vis = 0;
#if defined(GI_QUEUE_READ) || defined(GI_LOCAL_HITS)
    if (nl > 0) vis = visibility(at_hit,hit.normal,sun,total_distance);
#else
    if (nl > 0) vis = visibility(origin + hit.t*dir,hit.normal,sun,z+hit.t);
#endif
    if (vis < 0 || gi_unknown) return;
    // [U] LMB PT_SUN_LIGHT_RGB. Absolute sun scale and cloud attenuation unverified.
    float3 rgb = frame_f3(lightData,300);
    if (!all(isfinite(rgb)) || any(rgb < 0) || !any(rgb > 0) ||
        !all(isfinite(exposure)) || any(exposure <= 0)) return;
    // Cosine PDF cancels the receiver Lambert term. Hit diffuse still has 1/pi.
    float3 value = hit.colour * rgb * (nl * vis * 0.318309873);
    value = (value * exposure.x) * exposure.y;
    // (Entries 13 to 16, if the title's cache of light was there this frame: what the hit gets from all sides goes on like the sun's light.
    // The third word of the exposure brings the cache's light to the shaded picture's, as larp-more-better reads it; the second on to the title's.)
    if (slot_at(13) != 0u) {
        float3 around;
#if !defined(GI_QUEUE_READ) && !defined(GI_LOCAL_HITS)
        float3 at_hit = origin + hit.t*dir;
#endif
        float from_cache = frame_f1(direct(10),8);
        if (isfinite(from_cache) && from_cache > 0 && from_cache < 65504.0
            && cached_light(direct(13),direct(14),direct(15),slot_at(16),at_hit + hit.normal*max(0.05,0.0018*length(at_hit)),hit.normal,around))
            value += hit.colour * around * (0.318309873 * from_cache * exposure.y);
    }
    if (!all(isfinite(value))) return;
    value = clamp(value,0.0,65408.0);
    // The game's gather includes the wrap and transmission term on skin.
    // Retain it where a Lambert estimate alone would crush backlit faces.
    if (delicate && (ud[1].w & 4u)) {
        float3 base = native_light(packed,pix);
        if (all(isfinite(base)) && all(base>=0)) {
            float limit = 2.5 * intensity(base) + 0.02;
            value = lerp(base,value*min(1.0,limit/max(intensity(value),1e-6)),0.40);
        }
    }
#if !defined(GI_QUEUE_READ) && !defined(GI_LOCAL_HITS)
    [branch] if (history) {
        // Restrict history on fast lighting changes. Never accumulate
        // individual specular rays or the native untraced fallback.
        if (matched) {
            float y = intensity(value), y0 = intensity(prev);
            float rel = abs(y-y0) / max(0.02,y+y0);
            float w = min(0.8, float(count)/(count+1.0));
            if (delicate || receiver == 2u) w=min(w,0.4);
            value = lerp(value,prev,w*(1.0-0.75*smoothstep(0.4,0.95,rel)));
        }
        remember(pix,value,z,normal_rough.xyz,receiver,0u,matched ? count+1u : 1u);
    }
#endif
    store_light(packed,pix,value);
#endif
}
#endif
#endif
