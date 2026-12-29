// Optional replacements for depth reads. The fog caller is one complete 8 by 4 wave.
#ifdef POLKA_FOG_ROWS
float CellMaximum(Texture2D<float4> depthMap, uint2 tileAt, uint2 cell)
{
    // Eight columns by four rows touch at most four by two cells of three by three.
    // Lanes 0..7 take the first rows, 8..15 the second and 16..23 the third.
    uint2 first = tileAt / 3u;
    uint lane = WaveGetLaneIndex();
    uint2 pick = first + uint2(lane & 3u, (lane >> 2u) & 1u);
    uint2 start = pick * 3u + uint2(0, lane >> 3u);
    float row = 0;
    [branch] if (lane < 24u)
    {
        float a = depthMap.Load(int3(start, 0)).y;
        float b = depthMap.Load(int3(start + uint2(1,0), 0)).y;
        float c = depthMap.Load(int3(start + uint2(2,0), 0)).y;
        row = max(max(max(0.0f, a), b), c);
    }
    uint2 offset = cell - first;
    uint source = offset.y * 4u + offset.x;
    float r0 = WaveReadLaneAt(row, source);
    float r1 = WaveReadLaneAt(row, source + 8u);
    float r2 = WaveReadLaneAt(row, source + 16u);
    return max(max(r0, r1), r2);
}
#endif

#ifdef POLKA_SHORT_DEPTH
float DepthMinimum(Texture2D<float4> depthMap, int4 x, int4 y, int mip, int2 count)
{
    // The caller repeats the edge coordinate. For a small footprint only the
    // first two rows and columns can be distinct. Keep mixed waves together.
    float result = 1.0f;
    [branch] if (WaveActiveAllTrue(all(count <= 2)))
    {
        [unroll] for (uint j = 0; j < 4; ++j)
            result = min(result, depthMap.Load(int3(x[j & 1], y[j >> 1], mip)).x);
    }
    else
    {
        [unroll] for (uint j = 0; j < 16; ++j)
            result = min(result, depthMap.Load(int3(x[j & 3], y[j >> 2], mip)).x);
    }
    return result;
}
#endif
