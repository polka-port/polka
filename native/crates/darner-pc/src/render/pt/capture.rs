//! Records-only W v1. Adapted from VIPT by noasden (GPL-3.0-or-later).
//! A diagnostic snapshot, never a published scene or a source for a later job.
use super::{Kind, Made, NONE, Pipe, Recorder, Says, TITLE, get};
use super::super::{card, frames, raw};
use std::sync::{Mutex, OnceLock};
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

const CODE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/records.dxil"));
const SIZE: u64 = 65536;
const RESERVE: u64 = (768 + 64) << 20;

struct World {
    device: ID3D12Device,
    root: ID3D12RootSignature,
    state: ID3D12PipelineState,
    buffer: ID3D12Resource,
}

// One graphics queue. Keep the owner alive even for delayed or cancelled lists.
// Never recycle this allocation or carry it across devices. No resize dependency.
static OWNER: OnceLock<Result<World, String>> = OnceLock::new();
static STOP: OnceLock<String> = OnceLock::new();
static SERIAL: Mutex<()> = Mutex::new(());

fn budget(extra: u64) -> Result<u64, String> {
    let [used, room] = card::for_detail().ok_or("unknown budget")?;
    let need = RESERVE.checked_add(extra).ok_or("size overflow")?;
    if card::detail_short() || room.checked_sub(used).is_none_or(|free| free < need) {
        return Err(format!("pressure used={used} budget={room} need={need} short={}", card::detail_short()));
    }
    Ok(room - used)
}

fn prepare(device: &ID3D12Device) -> Result<World, String> {
    if card::get().is_none_or(|c| c.device.as_raw() != device.as_raw()) {
        return Err("no matching renderer device".into());
    }
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER, Width: SIZE, Height: 1, DepthOrArraySize: 1, MipLevels: 1,
        SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR, Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    };
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, CreationNodeMask: 1, VisibleNodeMask: 1, ..Default::default() };
    // SAFETY: fixed buffer description, embedded signature, owned COM results.
    unsafe {
        let bytes = device.GetResourceAllocationInfo(0, &[desc]).SizeInBytes;
        if bytes < SIZE || bytes == u64::MAX { return Err(format!("invalid allocation size {bytes}")); }
        let before = budget(bytes)?;
        let root: ID3D12RootSignature = device.CreateRootSignature(0, CODE).map_err(|e| format!("root {e}"))?;
        let state = raw::pipeline(device, &root, CODE)?;
        let mut buffer: Option<ID3D12Resource> = None;
        device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            None, &mut buffer).map_err(|e| format!("world {e}"))?;
        let buffer = buffer.ok_or("no world")?;
        if buffer.GetGPUVirtualAddress() == 0 { return Err("null world VA".into()); }
        buffer.SetName(windows::core::w!("PT records v1 65536")).map_err(|e| format!("name {e}"))?;
        let after = budget(0)?;
        tracing::info!("path tracing: capture admitted records-v1 allocation={bytes} reserve={RESERVE} freeBefore={before} freeAfter={after}");
        Ok(World { device: device.clone(), root, state, buffer })
    }
}

fn order(list: &ID3D12GraphicsCommandList7) {
    let sync = D3D12_BARRIER_SYNC_COMPUTE_SHADING;
    let access = D3D12_BARRIER_ACCESS_UNORDERED_ACCESS;
    let barrier = D3D12_GLOBAL_BARRIER { SyncBefore: sync, SyncAfter: sync, AccessBefore: access, AccessAfter: access };
    let group = D3D12_BARRIER_GROUP { Type: D3D12_BARRIER_TYPE_GLOBAL, NumBarriers: 1,
        Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: &barrier } };
    // SAFETY: both descriptions live through Barrier.
    unsafe { list.Barrier(&[group]) };
}

impl Recorder {
    /// # Safety
    /// Inside dispatch after title arguments and tracker emission, before indirect execution.
    pub(super) unsafe fn pt_records(&self, list: &ID3D12GraphicsCommandList7, made: &Made) {
        static ON: OnceLock<bool> = OnceLock::new();
        static SKIPS: AtomicU32 = AtomicU32::new(0);
        if !*ON.get_or_init(|| {
            let on = std::env::var("POLKA_PT_CAPTURE").is_ok_and(|v| v.trim() == "1");
            tracing::info!("path tracing: records capture requested={on}");
            on
        }) || STOP.get().is_some() { return; }
        // SAFETY: same live title context, immutable access throughout.
        if let Err(why) = unsafe { self.snapshot_records(list, made) }
            && SKIPS.fetch_add(1, Relaxed) < 3
        {
            tracing::info!("path tracing: records skipped {why}");
        }
    }

    unsafe fn snapshot_records(&self, list: &ID3D12GraphicsCommandList7, made: &Made) -> Result<(), &'static str> {
        if !frames::world_drawn() { return Err("before world"); }
        let state = made.state().ok_or("no state")?;
        let root = made.signature.as_ref().ok_or("no signature")?;
        let set = &self.sets[1];
        if self.state != state.as_raw() as usize || set.signature != root.as_raw() as usize {
            return Err("overridden state");
        }
        let [stage] = &made.plan.stages[..] else { return Err("stage count") };
        let mut kinds = [None; 64];
        let mut mask = 0u64;
        let mut mark = |p: u32, k| -> Result<(), &'static str> {
            let entry = kinds.get_mut(p as usize).ok_or("parameter out of range")?;
            if entry.replace(k).is_some() { return Err("duplicate parameter"); }
            mask |= 1u64 << p;
            Ok(())
        };
        if let Some(p) = made.plan.system { mark(p, Kind::Views)?; }
        for v in &stage.cbvs { mark(v.param, Kind::Constants)?; }
        for v in &stage.raw_srvs { mark(v.param, Kind::Shader)?; }
        for v in &stage.structures {
            mark(v.param, Kind::Shader)?;
            if let Some(p) = v.places { mark(p, Kind::Unordered)?; }
        }
        if let Some(p) = stage.pool { mark(p, Kind::Unordered)?; }
        for v in &stage.root_srvs { mark(v.param, Kind::Shader)?; }
        for v in &stage.root_uavs { mark(v.param, Kind::Unordered)?; }
        for v in &stage.root_cbvs { mark(v.param, Kind::Constants)?; }
        for run in stage.srvs.iter().chain(stage.uavs.iter()) { mark(run.param, Kind::Views)?; }
        for s in &stage.samplers { mark(s.param, Kind::Views)?; }
        let w = stage.words.as_ref().ok_or("missing words")?;
        let super::WordsAt::Constants { param } = w.at else { return Err("unexpected words CBV") };
        if w.count != 20 || mask != set.valid || set.blocks != [(param, 20), (NONE, 0)] || param != 0 || mask & 1 != 0 {
            return Err("incomplete root snapshot");
        }
        let run = stage.srvs.iter().find(|r| matches!(&r.views[..], [(0, v)] if v.slot == 0 && v.entry == 19
            && v.shape == 11 && v.shift_index == 14)).ok_or("no records run")?;
        if run.count != 1 || !stage.halves.is_empty() || (set.words[0][9] >> 28) & 3 != 0 { return Err("unexpected run"); }
        // SAFETY: read only the same live records as the census. Never create a view.
        let roots = unsafe { Pipe::Compute.roots(self.ctx) }.ok_or("roots")?;
        let t = &self.tables[1][roots.table_at(0).ok_or("table zero")?];
        let r = &self.r;
        let (record, slot) = if t.run != NONE {
            let place = t.run.checked_add(19).filter(|&v| v < TITLE).ok_or("record range")?;
            // SAFETY: persistent descriptor base as in cell().
            let base = unsafe { get::<u64>(r.engine.views) };
            if base == 0 { return Err("persistent base"); }
            (base.checked_add(32 * u64::from(place)).ok_or("record overflow")?, r.views.of(place))
        } else {
            let c = t.cells.get(19).filter(|c| c.known).ok_or("unknown cell")?;
            (c.record, c.slot)
        };
        if record == 0 || slot >= TITLE || r.views.shift(slot) != 0 || r.views.va(slot) == 0
            || set.values[run.param as usize] != r.views.card(slot).ptr {
            return Err("records slot, shift or address");
        }
        // SAFETY: live record above. Only accept the observed structured-to-raw translation.
        let Some(Says::Placed { unordered: false, resource, desc }) = (unsafe { r.views.read(record) })
            else { return Err("not a placed SRV") };
        if resource[0] != 1 || desc[0] != 0 || desc[1] != 1 || desc[4] != 0 || desc[5] != 0
            || desc[6] != 16384 || desc[7] != 116 || desc[8] != 0 {
            return Err("records layout");
        }
        // SAFETY: same bound view.
        let (address, bytes) = unsafe { r.views.bytes_shown(record) }.ok_or("records range")?;
        if address == 0 || address & 15 != 0 || r.space.va(address) != r.views.va(slot) || bytes != 16384 * 116 { return Err("records extent"); }
        let _guard = SERIAL.lock().map_err(|_| "capture lock")?;
        if STOP.get().is_some() { return Ok(()); }
        let world = match OWNER.get_or_init(|| prepare(&r.device)) {
            Ok(world) => world,
            Err(why) => {
                tracing::warn!("path tracing: capture declined {why}");
                let _ = STOP.set(why.clone());
                return Ok(());
            }
        };
        if let Err(why) = budget(0) {
            tracing::warn!("path tracing: capture suspended {why}");
            let _ = STOP.set(why);
            return Ok(());
        }
        if world.device.as_raw() != r.device.as_raw() {
            tracing::warn!("path tracing: capture stopped (device changed)");
            let _ = STOP.set("stopped".into());
            return Ok(());
        }
        let tick = r.space.frames() as u32;
        let constants = [slot, tick];
        // SAFETY: same descriptor and lifetime as the immediately following title
        // dispatch. No heap switch, no fallible work until full immutable replay.
        unsafe {
            order(list);
            list.SetComputeRootSignature(&world.root);
            list.SetPipelineState(&world.state);
            list.SetComputeRoot32BitConstants(0, 2, constants.as_ptr().cast(), 0);
            list.SetComputeRootDescriptorTable(1, r.views.card(slot));
            list.SetComputeRootUnorderedAccessView(2, world.buffer.GetGPUVirtualAddress());
            list.Dispatch(1, 1, 1);
            order(list);
            list.SetComputeRootSignature(root);
            list.SetPipelineState(state);
            list.SetComputeRoot32BitConstants(param, 20, set.words[0].as_ptr().cast(), 0);
            for (i, kind) in kinds.into_iter().enumerate() {
                let p = i as u32;
                let value = set.values[i];
                match kind {
                    Some(Kind::Constants) => list.SetComputeRootConstantBufferView(p, value),
                    Some(Kind::Shader) => list.SetComputeRootShaderResourceView(p, value),
                    Some(Kind::Unordered) => list.SetComputeRootUnorderedAccessView(p, value),
                    Some(Kind::Views) => list.SetComputeRootDescriptorTable(p, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: value }),
                    None => {}
                }
            }
        }
        static COUNT: AtomicU32 = AtomicU32::new(0);
        if COUNT.fetch_add(1, Relaxed) < 3 {
            tracing::info!("path tracing: recorded f22a76fcb967ee59 records frame={tick} list={} graphics slot={slot} shift=0 title={address:#x} bytes={bytes} groups=1x1x1 restored", self.last());
        }
        Ok(())
    }
}
