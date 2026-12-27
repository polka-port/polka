// Adapted from VIPT by noasden, full_pt/scene.hlsl (GPL-3.0-or-later).
// dxc -T cs_6_6 -E main -HV 2021 -O3 -Qstrip_reflect -Qstrip_debug -Fo records.dxil records.hlsl
// Private records-only layout v1. No full-world magic, scene readiness or consumers.
cbuffer InputWords : register(b0) { uint slot; uint tick; };
ByteAddressBuffer sourceRecords : register(t0);
RWByteAddressBuffer world : register(u247, space1);

[RootSignature("RootConstants(num32BitConstants=2,b0),DescriptorTable(SRV(t0,numDescriptors=1,flags=DESCRIPTORS_VOLATILE|DATA_VOLATILE)),UAV(u247,space=1,flags=DATA_VOLATILE)")]
[numthreads(1, 1, 1)]
void main()
{
    uint size;
    sourceRecords.GetDimensions(size);
    world.Store(0, tick);
    world.Store4(32, uint4(slot, 0, tick, slot));
    world.Store(544, size);
    world.Store(548, size >= 3136u ? 1u : 0u);
    for (uint i = 0; i < 28; ++i)
    {
        uint offset = i * 116u;
        uint value = 0;
        if (offset + 4u <= size)
            value = sourceRecords.Load(offset);
        world.Store(560u + 4u * i, value);
    }
}
