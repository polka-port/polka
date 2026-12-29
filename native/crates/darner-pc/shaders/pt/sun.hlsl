#include "hit.hlsli"
[RootSignature(SUN_RS)]
[numthreads(256,1,1)]
void main(uint3 group : SV_GroupID, uint i : SV_GroupIndex)
{
    if ((mode & 3) == 2) {
        image.Store(4 * (group.x * 256 + i), 0xff402040u);
        return;
    }
    uint xbase = ud[1].x >> 5, ybase = ud[1].y >> 5;
#define X(k) table_lists.Load((xbase + k) * 4)
#define Y(k) table_lists.Load((ybase + k) * 4)
    View camera = constants_at(Y(9));
    records = raw_view(X(8));
    View lens = raw_view(Y(4));
    uint first = (load1(constants_at(Y(6)), 0) & 31u) * 8;
    uint tileWord = rwbuf(X(60))[min(load1(raw_view(Y(1)), first) + group.x + ud[1].w, 134217727u)];
    uint2 pixel = uint2(tileWord & 255, (tileWord >> 8) & 255) * 16
        + uint2((i & 7) | ((i & 32) >> 2), ((i >> 3) & 3) | ((i >> 4) & 12));
    float4 screenSize = f4(lens, 68);
    if (any(pixel >= uint2(2560,1440)) || any(float2(pixel) >= screenSize.xy)) return;
    int3 loc = int3(pixel,0);
    if ((mode & 3) == 3) {
        float4 right3 = f4(camera,0), up3 = f4(camera,16);
        float2 clip3 = mad((float2(pixel)+0.5)*screenSize.zw,float2(2,-2),float2(-1,1));
        float2 scale3 = (clip3 + f2(camera,64)) * float2(right3.w,up3.w);
        image.Store(4 * (pixel.y * 2560 + pixel.x), seen(normalize(mad(up3.xyz,scale3.y,right3.xyz*scale3.x) - f3(camera,32))));
        return;
    }
    float d = abs(tex(X(42)).Load(loc).x);
    float2 ab = f2(lens,8);
    float z = ab.x / ((ab.y + 1.0) - d);
    // Audit direct camera rays against the visible surface. Green means the normal
    // path found it, yellow only the unmasked opaque test, red neither.
    if ((mode & 16) != 0) {
        float4 right = f4(camera,0), up = f4(camera,16);
        float2 clip = mad((float2(pixel)+0.5)*screenSize.zw,float2(2,-2),float2(-1,1));
        float2 scale = (clip + f2(camera,64)) * float2(right.w,up.w);
        float3 r = mad(up.xyz,scale.y,right.xyz*scale.x) - f3(camera,32);
        float target = z * length(r);
        float eps = 0.045 + 0.006 * target;
        uint value = 0xff202020u;
        if (target > 0.1 && target < 30.0) {
            RayDesc ray;
            ray.Origin = 0; ray.Direction = normalize(r);
            ray.TMin = max(0.02, target-eps); ray.TMax = target+eps;
            RayQuery<RAY_FLAG_FORCE_OPAQUE | RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES> q;
            q.TraceRayInline(nearAS, RAY_FLAG_NONE, 0xff, ray);
            while (q.Proceed()) {}
            Met match;
            value = (q.CommittedStatus() != COMMITTED_TRIANGLE_HIT) ? 0xff2020ffu :
                nearest(nearAS,0xe5,ray,match) ? 0xff40e020u : 0xff20ffffu;
        }
        image.Store(4 * (pixel.y * 2560 + pixel.x), value);
        return;
    }
    float3 n = decode_oct_normal(tex(X(52)).Load(loc).yzw);
    float3 sun = -f3(raw_view(Y(0)),272);
    float v = 0;
    uint debugPixel = 0xff302010u;
    // In overlay mode an unevaluated sample cannot make the native shadow
    // black. This matters at double-sided leaves, skin and grazing normals.
    bool receiver = (tex_uint(X(25)).Load(loc).y & 7u) != 7u && z > 0 && z < 4096
        && all(isfinite(n)) && all(isfinite(sun)) && dot(sun,sun) > 0.5 && dot(n,sun) > 0.0;
    if (mode == 4u) {
        if (!receiver) return;
        // min(0, v) stays zero, even on a trace miss.
        if (rwtex(X(63))[pixel].x == 0.0) return;
    }
    if (receiver) {
        float4 right = f4(camera,0), up = f4(camera,16);
        float2 clip = mad((float2(pixel)+0.5)*screenSize.zw,float2(2,-2),float2(-1,1));
        float2 scale = (clip + f2(camera,64)) * float2(right.w,up.w);
        float3 ray = mad(up.xyz,scale.y,right.xyz*scale.x) - f3(camera,32);
        // The sun is a disk, not a point: one ray to a point on it, another point in each pixel and frame (the title's own noise picture
        // and frame number, as its 191ecaed66eea3b1 takes them), and the frames that follow average it as they do the title's samples.
        uint frame_id = load1(raw_view(X(10)), 1520u);
        float turn = frac(0.618034f * float(frame_id & 0x3fu) + tex_array(X(47)).Load(int4(pixel & 63u, 0, 0)).x);
        float reach = frac(0.754878f * float(frame_id & 0x3fu) + tex_array(X(47)).Load(int4((pixel + uint2(23, 41)) & 63u, 0, 0)).x);
        float3 to_sun = normalize(sun);
        float3 side = normalize(cross(abs(to_sun.z) < 0.9f ? float3(0, 0, 1) : float3(1, 0, 0), to_sun));
        float3 over = cross(to_sun, side);
        float2 on_disk = SUN_RADIUS * sqrt(reach) * float2(cos(6.2831853f * turn), sin(6.2831853f * turn));
        v = visibility(z*ray,n,normalize(to_sun + on_disk.x * side + on_disk.y * over),z);
        // (Bit 2 of the mode: the title's pass ran before this one, and its answer stands where the ray met something cut out.)
        if (v < 0) {
            if (mode & 4) {
                if ((mode & 3) == 1) image.Store(4 * (pixel.y * 2560 + pixel.x), 0xff00a000u);
                return;
            }
            v = 1;
        }
        debugPixel = v > 0 ? 0xffffffffu : 0xff000000u;
    }
    // (Bit 3 of the mode, with the view: the light one bounce brings to the pixel, as a picture to judge the tracer by. One ray over the
    // half space, the sun on what it meets, the sky where it meets nothing; no averaging over frames yet.)
    if ((mode & 8) && (tex_uint(X(25)).Load(loc).y & 7u) != 7u && z > 0 && z < 4096) {
        float4 right = f4(camera,0), up = f4(camera,16);
        float2 clip = mad((float2(pixel)+0.5)*screenSize.zw,float2(2,-2),float2(-1,1));
        float2 scale = (clip + f2(camera,64)) * float2(right.w,up.w);
        float3 at = z * (mad(up.xyz,scale.y,right.xyz*scale.x) - f3(camera,32));
        uint frame_id = load1(raw_view(X(10)), 1520u);
        float turn = frac(0.618034f * float(frame_id & 0x3fu) + tex_array(X(47)).Load(int4((pixel + uint2(7, 13)) & 63u, 0, 0)).x);
        float rise = frac(0.754878f * float(frame_id & 0x3fu) + tex_array(X(47)).Load(int4((pixel + uint2(31, 5)) & 63u, 0, 0)).x);
        float3 side = normalize(cross(abs(n.z) < 0.9f ? float3(0, 0, 1) : float3(1, 0, 0), n));
        float3 over = cross(n, side);
        float r = sqrt(rise);
        float3 out_dir = normalize(r * cos(6.2831853f * turn) * side + r * sin(6.2831853f * turn) * over + sqrt(1.0f - rise) * n);
        float3 from = at + n * max(0.02f, z * 0.0015f);
        Surface s = surface(from, out_dir, 300.0f);
        float3 light = float3(0.45f, 0.62f, 0.9f);
        if (s.why == 0u) {
            float3 there = from + out_dir * s.t;
            float3 to_sun = normalize(sun);
            float lit = dot(s.normal, to_sun) > 0 ? max(visibility(there, s.normal, to_sun, z + s.t), 0.0f) * dot(s.normal, to_sun) : 0;
            light = s.colour * (lit * 3.0f + 0.12f);
        } else if (s.why != 1u) {
            light = 0.2f;
        }
        debugPixel = as_pixel(light / (1.0f + light));
    }
    // Hard visibility has no wide-penumbra bit to OR into the tile flags.
    if (mode & 4) {
        // Beside the title's pass: the darker of the two, so nothing it knows of is lost (clouds, its fade, what is cut out) and what only a ray
        // finds is added (contact, small and far things). Its tint stays as it wrote it.
        rwtex(X(63))[pixel] = min(rwtex(X(63))[pixel].x, sqrt(v)).xxxx;
    } else {
        rwtex(X(63))[pixel] = sqrt(v).xxxx;
        rwtex(X(62))[pixel] = 1.0f.xxxx;
    }
    if ((mode & 3) == 1) image.Store(4 * (pixel.y * 2560 + pixel.x), debugPixel);
}
