// Optional same-frame meshlet occlusion check. The second look at a finer mip is inspired by
// Xiaohu 3.11's tight_cull.hlsl (GPL-3.0-or-later, commit 8283b26).
// Keep the original cube and nearest corner depth. Pad its projected footprint, including the
// part straddling a screen edge. We can reject only if every overlapping cell has closer geometry.
// The existing wave count and list append still use the same buffers and layout.
#ifdef POLKA_MESH_DEPTH_HULL
// In NDC each texel spans 2 / size. Include a full base texel on
// each side, as on the two axes, plus a margin for roundoff.
bool BeyondDiagonals(uint2 cell, uint level, float2 inverseSize, float4 diagonal)
{
    float span = float(1u << level);
    float2 middle = mad(float2(2u * cell + 1u) * span, inverseSize, -1.0);
    float2 d = float2(middle.x + middle.y, middle.x - middle.y);
    float radius = (span + 2.0) * (inverseSize.x + inverseSize.y) + 0.0001;
    return any(d + radius < diagonal.xy) || any(d - radius > diagonal.zw);
}
#endif

bool CoveredAtFinerLevel(float2 low, float2 high, float2 screen, float nearest, Square square, float4 diagonal)
{
    if (!(nearest > 0.0 && nearest < 1.0) || !all(isfinite(low)) || !all(isfinite(high))) return false;
    if (any(low > high) || any(low >= 1.0) || any(high <= -1.0)) return false;
    if (!all(screen >= 2.0) || !all(screen <= 16384.0) || square.finer < 1 || square.finer > 12) return false;
    uint w, h, levels;
    farTex.GetDimensions(0, w, h, levels);
    if (any(uint2(w,h) != uint2(square.size)) || square.finer >= int(levels)) return false;
    // The hierarchy's base level has power-of-two dimensions. Pad by an entire base texel
    // on every side for jitter and for rounding near the boundary between two texels.
    float2 first = saturate(float2(low.x, -high.y) * 0.5 + 0.5) * square.size;
    float2 last = saturate(float2(high.x, -low.y) * 0.5 + 0.5) * square.size;
    uint level = uint(square.finer - 1);
    uint2 left = uint2(max(first - 1.0, 0.0)) >> level;
    uint2 right = uint2(min(last + 1.0, square.size - 1.0)) >> level;
    if (any(left > right) || any(right - left >= 8u)) return false;
    float threshold = nearest + max(0.00001, nearest * 0.0001);
#ifdef POLKA_MESH_DEPTH_HULL
    uint2 childLeft = uint2(max(first - 1.0, 0.0)) >> (level == 0 ? 0 : level - 1);
    uint2 childRight = uint2(min(last + 1.0, square.size - 1.0)) >> (level == 0 ? 0 : level - 1);
    float2 inverseSize = rcp(square.size);
    uint visits = 0;
    bool seen = false;
#endif
    // Reverse depth. An equal or uncovered sample must either pass a finer
    // check over the whole intersection or keep the group in the list.
    [loop] for (uint y = left.y; y <= right.y; ++y)
    {
        [loop] for (uint x = left.x; x <= right.x; ++x)
        {
#ifdef POLKA_MESH_DEPTH_HULL
            if (BeyondDiagonals(uint2(x,y), level, inverseSize, diagonal)) continue;
#endif
            float z = farTex.Load(int3(x, y, level)).x;
#ifdef POLKA_MESH_DEPTH_HULL
            if (!(z >= 0.0 && z <= 1.0)) return false;
            seen = true;
            if (z > threshold) continue;
            // Spend at most another 32 reads on coarse cells at the outline.
            if (level == 0 || visits >= 8) return false;
            ++visits;
            [unroll] for (uint k = 0; k < 4; ++k)
            {
                uint2 child = 2u * uint2(x,y) + uint2(k & 1u, k >> 1);
                if (all(child >= childLeft) && all(child <= childRight) &&
                    !BeyondDiagonals(child, level - 1, inverseSize, diagonal))
                {
                    float fine = farTex.Load(int3(child, level - 1)).x;
                    if (!(fine > threshold && fine <= 1.0)) return false;
                }
            }
#else
            if (!(z > threshold && z <= 1.0)) return false;
#endif
        }
    }
#ifdef POLKA_MESH_DEPTH_HULL
    return seen;
#else
    return true;
#endif
}
