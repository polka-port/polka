// Our own cleaner for traced reflections, a ray for each point, without Ray Reconstruction and without the engine's filters
// (src/render/rr/clean.rs). Two programs of one file:
//
//   dxc -T cs_6_0 -E gather -DGATHER -O3 -Fo rr_clean_gather.dxil rr_clean.hlsl
//   dxc -T cs_6_0 -E spread -DSPREAD -O3 -Fo rr_clean_spread.dxil rr_clean.hlsl
//   dxc -T cs_6_0 -E gather -DGATHER -DGLASS -O3 -Fo rr_clean_gather_glass.dxil rr_clean.hlsl
//   dxc -T cs_6_0 -E spread -DSPREAD -DGLASS -O3 -Fo rr_clean_spread_glass.dxil rr_clean.hlsl
//
// With GLASS the surface is the pane the rays of glass began at: the engine's layer of two words a point (the way it faces in three bytes with
// how rough it is above them, and its depth) in place of the surfaces' material and the picture's depth.
//
// `gather` takes each point's sample of this picture together with what the pictures before made of it. Where that was is reckoned from the
// camera of the picture before: for a smooth surface the place of what it mirrors (as far behind the surface as the ray went), for a rough one
// the place of the surface itself. What the pictures before say is held within what this picture's samples around the point allow.
// `spread` takes a few neighbours of the same surface in, the fewer pictures there are the wider, and never wider than the surface's roughness
// spreads what it mirrors. What it writes is the next picture's past, and the engine's texture.
cbuffer Constants : register(b0) {
    uint width;
    uint height;
    // The projection's scales.
    float scale_x;
    float scale_y;
    // How far a depth is: depth_scale / (depth + depth_bias).
    float depth_scale;
    float depth_bias;
    // The projection's scales a picture ago.
    float2 old_lens;
    uint flags;
    // How the material's view puts its four numbers.
    uint mapping;
    // How many pictures are taken together at most, and a number that changes with each.
    float most;
    uint turn;
    // From the camera's axes now to those of a picture ago; w: how far it moved.
    float4 old_right;
    float4 old_up;
    float4 old_back;
};
// A camera of the picture before; how far the rays went.
static const uint BEFORE = 1u;
static const uint FAR_THERE = 2u;
// What comes out is shown as it is: 1 how many pictures, 2 how rough, 3 how far the rays went.
static const uint SHOWN_SHIFT = 8u;

static const float FAR = 65504.0;
static const float3 LUMA = float3(0.2125, 0.7154, 0.0721);

float4 material_of(float4 m) {
    float from[6] = { m.x, m.y, m.z, m.w, 0.0, 1.0 };
    return float4(from[min(mapping & 7u, 5u)], from[min((mapping >> 3) & 7u, 5u)], from[min((mapping >> 6) & 7u, 5u)], from[min((mapping >> 9) & 7u, 5u)]);
}

float3 normal_of_bits(uint p) {
    float2 o = float2(p & 0xfffu, (p >> 12) & 0xfffu) * (2.0 / 4095.0) - 1.0;
    float z = 1.0 - abs(o.x) - abs(o.y);
    float t = saturate(-z);
    o.x += (o.x >= 0.0) ? -t : t;
    o.y += (o.y >= 0.0) ? -t : t;
    return normalize(float3(o.x, o.y, z));
}

float3 normal_of(float3 rgb) {
    uint3 b = uint3(saturate(rgb) * 255.0 + 0.5);
    return normal_of_bits(b.r | (b.g << 8) | (b.b << 16));
}

// R9G9B9E5.
float3 unpacked(uint word) {
    float unit = exp2(float(word >> 27) - 24.0);
    return float3(word & 511u, (word >> 9) & 511u, (word >> 18) & 511u) * unit;
}

uint packed(float3 colour) {
    colour = clamp(colour, 0.0, 65408.0);
    float top = max(colour.r, max(colour.g, colour.b));
    int exponent = max(-16, int(floor(log2(max(top, 1e-30))))) + 16;
    float unit = exp2(float(exponent) - 24.0);
    if (floor(top / unit + 0.5) >= 512.0) {
        exponent += 1;
        unit *= 2.0;
    }
    uint3 mantissa = uint3(floor(colour / unit + 0.5));
    return mantissa.r | (mantissa.g << 9) | (mantissa.b << 18) | (uint(exponent) << 27);
}

// Whether a ray of this picture is behind it: there is one, and it is not one the engine left out for its budget (bits 31 and 29).
bool traced(uint word) {
#ifdef GLASS
    return word != 0xffffffffu;
#else
    return word != 0xffffffffu && (word & 0xa0000000u) != 0xa0000000u;
#endif
}

// The surface a point's ray began at: the way it faces, how rough it is (w), and its depth as the engine has it (0: none).
#ifdef GLASS
Texture2D<uint2> surface_in : register(t2);
float4 surface_of(int2 at, out float depth) {
    uint2 layer = surface_in[at];
    depth = (layer.x & 0xffffffu) == 0u ? 0.0 : asfloat(layer.y);
    return float4(normal_of_bits(layer.x & 0xffffffu), float((layer.x >> 24) & 31u) / 31.0);
}
#else
Texture2D<float4> surface_in : register(t2);
Texture2D<float> depth_in : register(t3);
float4 surface_of(int2 at, out float depth) {
    float4 m = material_of(surface_in[at]);
    depth = depth_in[at];
    return float4(normal_of(m.rgb), 1.0 - m.a);
}
#endif

float far_of(float d) {
    if (!isfinite(d)) {
        return 0.0;
    }
    return d < 0.0 || d >= FAR ? FAR : d;
}

uint hash_u32(uint x) {
    x ^= x >> 16;
    x *= 0x7feb352du;
    x ^= x >> 15;
    x *= 0x846ca68bu;
    x ^= x >> 16;
    return x;
}

// How much of a rough surface's spread the place of the surface stands for, against the place of what is mirrored.
float as_surface(float rough) {
    return smoothstep(0.08, 0.5, rough);
}

#ifdef GATHER
Texture2D<uint> lit_in : register(t0);
Texture2D<uint> rays : register(t1);
Texture2D<float2> far_in : register(t4);
Texture2D<float4> past_in : register(t5);
Texture2D<float> past_z : register(t6);
RWTexture2D<float4> now_out : register(u0);
RWTexture2D<float> z_out : register(u1);

// Where a point of the camera's axes now was in the picture before, and how far from that camera.
bool was_at(float3 point_now, out float2 at, out float z) {
    float4 v = float4(point_now, 1.0);
    float3 then = float3(dot(old_right, v), dot(old_up, v), dot(old_back, v));
    at = 0.0;
    z = -then.z;
    if (!(then.z < -0.0001)) {
        return false;
    }
    float2 ndc = then.xy * old_lens / -then.z;
    at = (ndc * float2(0.5, -0.5) + 0.5) * float2(width, height);
    return all(isfinite(at)) && all(at >= 0.0) && all(at < float2(width, height));
}

[numthreads(8, 8, 1)]
void gather(uint3 id : SV_DispatchThreadID) {
    if (id.x >= width || id.y >= height) {
        return;
    }
    int2 p = int2(id.xy);
    int2 last = int2(width, height) - 1;
    float depth;
    float rough = surface_of(p, depth).w;
    float z = depth_scale / (depth + depth_bias);
    if (!traced(rays[p]) || !(depth > 0.0) || !isfinite(z) || !(z > 0.0)) {
        now_out[p] = 0.0;
        z_out[p] = 0.0;
        return;
    }
    float3 own = unpacked(lit_in[p]);

    // What this picture's samples around the point are: their mean and how far they lie from it.
    float3 sum = own;
    float3 squares = own * own;
    float count = 1.0;
    static const int2 AROUND[12] = {
        int2(-1, -1), int2(0, -1), int2(1, -1), int2(-1, 0), int2(1, 0), int2(-1, 1), int2(0, 1), int2(1, 1),
        int2(-3, -1), int2(1, -3), int2(3, 1), int2(-1, 3),
    };
    for (uint i = 0u; i < 12u; ++i) {
        int2 q = clamp(p + AROUND[i], 0, last);
        if (!traced(rays[q])) {
            continue;
        }
        float3 c = unpacked(lit_in[q]);
        sum += c;
        squares += c * c;
        count += 1.0;
    }
    float3 mean = sum / count;
    float3 wide = sqrt(max(squares / count - mean * mean, 0.0));
    // (One sample far brighter than its neighbours is a spark, on metal above all: it is held to what they allow, and keeps its colour.)
    if (count >= 6.0) {
        float bright = dot(own, LUMA);
        float most_bright = dot(mean + wide * 3.0, LUMA);
        if (bright > most_bright && bright > 0.0) {
            own *= most_bright / bright;
        }
    }

    // The pictures before.
    float3 before = 0.0;
    float pictures = 0.0;
    if ((flags & BEFORE) != 0u) {
        float2 ndc = float2((float(p.x) + 0.5) / float(width) * 2.0 - 1.0, 1.0 - (float(p.y) + 0.5) / float(height) * 2.0);
        float3 surface = float3(ndc.x / scale_x, ndc.y / scale_y, -1.0) * z;
        float far = (flags & FAR_THERE) != 0u ? min(far_of(far_in[p].x), 4096.0) : 0.0;
        float3 mirrored = surface + normalize(surface) * far * (1.0 - as_surface(rough));
        float2 at_surface, at_mirrored;
        float z_surface, z_mirrored;
        if (was_at(surface, at_surface, z_surface) && was_at(mirrored, at_mirrored, z_mirrored)) {
            // The surface was seen there: something as far away as it is now.
            float z_then = past_z[int2(at_surface)];
            if (z_then > 0.0 && abs(z_then - z_surface) < 0.03 * z_surface) {
                float2 corner = at_mirrored - 0.5;
                int2 first = int2(floor(corner));
                float2 part = corner - float2(first);
                float weights = 0.0;
                for (uint k = 0u; k < 4u; ++k) {
                    int2 step = int2(k & 1u, k >> 1);
                    float4 texel = past_in[clamp(first + step, 0, last)];
                    float w = (step.x == 1 ? part.x : 1.0 - part.x) * (step.y == 1 ? part.y : 1.0 - part.y) * (texel.a > 0.0 ? 1.0 : 0.0);
                    before += texel.rgb * w;
                    pictures += texel.a * w;
                    weights += w;
                }
                if (weights > 0.01) {
                    before /= weights;
                    pictures /= weights;
                } else {
                    pictures = 0.0;
                }
            }
        }
    }
    // (A mirror has no grain to take out, and what moves in it would leave a trail: it takes no picture before. The rougher, the more of them.)
    float needs = smoothstep(0.03, 0.4, rough);
    pictures = min(pictures, most * needs);
    float reach = lerp(1.0, 2.5, needs);
    before = clamp(before, mean - wide * reach, mean + wide * reach);
    float3 made = pictures > 0.0 ? lerp(before, own, 1.0 / (pictures + 1.0)) : own;
    now_out[p] = float4(max(made, 0.0), pictures + 1.0);
    z_out[p] = z;
}
#endif

#ifdef SPREAD
Texture2D<float4> now_in : register(t0);
Texture2D<float> z_in : register(t1);
Texture2D<float2> far_in : register(t4);
// now_in is already the next history. Only the displayed reflection is spread.
RWTexture2D<uint> lit : register(u0);

// A spiral of sixteen: the first eight are a spiral of their own.
static const float2 DISC[16] = {
    float2(0.2500, 0.0000), float2(-0.3186, 0.2937), float2(0.0478, -0.5570), float2(0.4035, 0.5177),
    float2(-0.7388, -0.1174), float2(0.6246, -0.4999), float2(-0.1757, 0.8839), float2(-0.5480, -0.8017),
    float2(0.1250, 0.1250), float2(-0.4600, -0.1500), float2(0.3300, -0.2900), float2(-0.0900, 0.6400),
    float2(0.7300, 0.1700), float2(-0.6900, 0.5000), float2(0.2600, -0.8400), float2(0.8900, -0.3500),
};

[numthreads(8, 8, 1)]
void spread(uint3 id : SV_DispatchThreadID) {
    if (id.x >= width || id.y >= height) {
        return;
    }
    int2 p = int2(id.xy);
    int2 last = int2(width, height) - 1;
    float4 own = now_in[p];
    if (!(own.a > 0.0)) {
        return;
    }
    float z = z_in[p];
    float unused;
    float4 m = surface_of(p, unused);
    float rough = m.w;
    float3 n = m.xyz;
    float far = (flags & FAR_THERE) != 0u ? far_of(far_in[p].x) : FAR;

    // How many pixels the surface's roughness spreads what it mirrors over, and how much of that is taken now.
    float lens = 0.5 * float(height) * scale_y;
    float lobe = rough * rough * lens * far / (far + z);
    float fresh = 1.0 / (1.0 + own.a * 0.25);
    float radius = min(lobe * lerp(0.35, 1.0, fresh), 28.0 * lerp(0.25, 1.0, fresh));

    float3 sum = own.rgb;
    float weights = 1.0;
    if (radius > 0.6) {
        uint h = hash_u32(uint(p.x) * 1973u ^ uint(p.y) * 9277u ^ turn * 26699u);
        float angle = float(h & 0xffffu) * (6.2831853 / 65536.0);
        float2 turned = float2(cos(angle), sin(angle));
        float facing = 1.0 / max(rough * rough * 0.5, 0.004);
        // (A point with little past has only its neighbours: twice as many of them, so that what comes into view does not come in as grain.)
        uint taps = own.a < 6.0 ? 16u : 8u;
        for (uint i = 0u; i < taps; ++i) {
            float2 d = DISC[i] * radius;
            int2 q = int2(floor(float2(p) + 0.5 + float2(d.x * turned.x - d.y * turned.y, d.x * turned.y + d.y * turned.x)));
            if (any(q < 0) || any(q > last)) {
                continue;
            }
            float4 c = now_in[q];
            if (!(c.a > 0.0)) {
                continue;
            }
            float zq = z_in[q];
            float4 mq = surface_of(q, unused);
            float w = exp(-abs(zq - z) / (z * 0.02 + 1e-4) * 0.5);
            w *= pow(saturate(dot(n, mq.xyz)), facing);
            w *= saturate(1.0 - abs(mq.w - m.w) * 10.0);
            // (One that has seen more pictures knows more.)
            w *= min(c.a, 8.0) / min(own.a, 8.0);
            sum += c.rgb * w;
            weights += w;
        }
    }
    float3 made = sum / weights;
    uint shown = (flags >> SHOWN_SHIFT) & 3u;
    if (shown == 1u) {
        made = own.a / most;
    } else if (shown == 2u) {
        made = rough;
    } else if (shown == 3u) {
        made = saturate(far / 64.0);
    }
    lit[p] = packed(made);
}
#endif
