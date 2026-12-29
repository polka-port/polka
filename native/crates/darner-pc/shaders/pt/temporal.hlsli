// The two gathers partition one diffuse image. Each eligible pixel writes
// only its own parity, after the title's gather. A missed update is invalid
// on the next frame, even if there was a previously valid depth there.
static const uint LANES = 2560u * 1440u;
uint history_at(uint frame, uint2 pixel) {
    return 65536u + 16u * ((frame & 1u) * LANES + pixel.y * 2560u + pixel.x);
}

float3 unpack_light(uint word) {
    return float3(word & 511u, (word >> 9u) & 511u, (word >> 18u) & 511u)
         * exp2(float(word >> 27u) - 24.0);
}

float intensity(float3 e) { return dot(e,float3(0.2126,0.7152,0.0722)); }

// Ray bases are in world axes relative to each frame's eye. Invert the
// previous basis with its own jitter, rather than rotating the current one.
bool previous_light(uint2 pix, float3 at, float3 n, float z, uint receiver, float2 exposure,
        out float3 previous, out uint age, out uint count) {
    previous = 0;
    age = count = 0;
    uint frame = ud[0].y;
    if (frame < 2u || !(z > 0.0 && z < 500.0) || receiver == 7u) return false;
    uint packet = ((frame - 1u) & 255u) << 8u;
    if (any(image.Load2(packet) != uint2(frame - 1u, 0x52524d31u)) ||
        image.Load(packet + 172u) != 1u) return false;
    float3 movement = asfloat(table_lists.Load3(ud[0].x + 104u)) - asfloat(image.Load3(packet + 160u));
    if (!(dot(movement, movement) < 4.0)) return false;
    float4 a = asfloat(image.Load4(packet + 16u));
    float4 b = asfloat(image.Load4(packet + 32u));
    float3 c = asfloat(image.Load3(packet + 48u));
    float3 x = float3(a.z, b.y, c.x), y = float3(a.w, b.z, c.y), front = float3(b.x, b.w, c.z);
    float3 plane = cross(x,y);
    float det = dot(plane,front);
    float3 p = at + movement;
    float d = dot(p,plane);
    float old_z = d / det;
    if (!(old_z > 0 && old_z < 504.0)) return false;
    float2 ndc = float2(dot(p,cross(y,front)),dot(p,cross(front,x))) / d;
    if (!all(abs(ndc) < 1.0)) return false;
    float2 uv = (ndc * float2(0.5,-0.5) + 0.5) * float2(2560,1440);
    uint2 old = uint2(uv);
    if (any(old >= uint2(2560,1440)) || any(abs(uv - float2(pix)) > 120.0)) return false;
    uint4 rec = image.Load4(history_at(frame - 1u,old));
    if (rec.w != frame - 1u || (rec.z >> 29u) != receiver) return false;
    // Stop at disocclusions, overlapping character silhouettes and creases.
    float diff = abs(asfloat(rec.y) - old_z);
    if (!(diff < max(0.009,0.0025 * old_z))) return false;
    float3 bytes = float3(rec.z & 255u, (rec.z >> 8u) & 255u, (rec.z >> 16u) & 255u);
    if (!(dot(decode_oct24(bytes * (1.0 / 255.0)), n) > 0.9848)) return false;
    float2 prior = asfloat(image.Load2(packet+96u));
    float3 dir = asfloat(image.Load3(packet+64u));
    float3 light = asfloat(image.Load3(packet+80u));
    float3 sun = f3(direct(4),272u);
    float3 lightNow = f3(direct(4),300u);
    if (!all(abs(sun-dir)<0.002) || !all(abs(light-lightNow) <= 0.025*max(abs(lightNow),0.01))) return false;
    float scale = exposure.y / prior.y;
    if (!(scale > 0.9 && scale < 1.1) || !(abs(exposure.x-prior.x) <= 0.03*prior.x)) return false;
    previous = unpack_light(rec.x) * scale;
    age = (rec.z >> 24u) & 3u;
    count = (rec.z >> 26u) & 7u;
    return all(isfinite(previous)) && count != 0u;
}

void remember(uint2 pix,float3 colour, float z, float3 oct24, uint receiver, uint age, uint count) {
    uint3 bytes = uint3(round(saturate(oct24)*255.0));
    uint normal = bytes.x | (bytes.y << 8u) | (bytes.z << 16u);
    uint meta = normal | (age << 24u) | (min(count,7u) << 26u) | (receiver << 29u);
    image.Store4(history_at(ud[0].y,pix), uint4(pack_rgb9e5(colour),asuint(z),meta,ud[0].y));
}

void store_light(bool packed,uint2 pix,float3 value) {
    if (packed) {
        RWTexture2D<uint> dst = ResourceDescriptorHeap[slot_at(12)];
        dst[pix] = pack_rgb9e5(value);
    } else {
        RWTexture2D<float4> dst = ResourceDescriptorHeap[slot_at(11)];
        dst[pix] = float4(value,0);
    }
}

float3 native_light(bool packed,uint2 pix) {
    if (packed) {
        RWTexture2D<uint> dst = ResourceDescriptorHeap[slot_at(12)];
        return unpack_light(dst[pix]);
    }
    RWTexture2D<float4> dst = ResourceDescriptorHeap[slot_at(11)];
    return dst[pix].xyz;
}
