//! First hard sun lane after larp-more-better and noasden's VIPT (GPL-3.0-or-later).
use super::{Recorder, Made, Pipe, Says, NONE, SYSTEM, TITLE};
use super::super::{card, raw, rays, rr, pt};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

#[path = "mirror.rs"]
pub(in crate::render) mod mirror;

#[path = "gi.rs"]
pub(super) mod gi;

const SOURCE: u64 = 0xa1b2_0bc4_7e3c_9597;
const TARGET: u64 = 0x191e_caed_66ee_a3b1;
const CODE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/sun.dxil"));
static GPU: OnceLock<Result<World,String>> = OnceLock::new();
static READY: AtomicBool = AtomicBool::new(false);
static COVERAGE: AtomicBool = AtomicBool::new(false);
static PROBE: AtomicBool = AtomicBool::new(false);
static BOUNCE: AtomicBool = AtomicBool::new(false);
static PLANNED: AtomicU64 = AtomicU64::new(0);
static SKIPPED: AtomicU64 = AtomicU64::new(0);
static RECORDED: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy)]
pub(super) struct Scene {
    frame: u64,
    token: usize,
    camera: u64,
    va: [u64; 2],
    builds: [rays::Built; 2],
}

fn refuse(reason: &'static str) {
    static SEEN: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if !seen.contains(&reason) {
        seen.push(reason);
        tracing::warn!("PT sun refusal={reason}");
    }
}

/// The radius of the near structure's sphere around the camera, in metres, as the bits of a float (`POLKA_PT_NEAR_RADIUS`, 250 unless said;
/// 0: rays look into the far structure from where they start, as before). The title fills its near scene with 250 or 300.
fn near_radius() -> u32 {
    static BITS: OnceLock<u32> = OnceLock::new();
    *BITS.get_or_init(|| std::env::var("POLKA_PT_NEAR_RADIUS").ok().and_then(|v| v.trim().parse::<f32>().ok()).filter(|r| (0.0..4096.0).contains(r)).unwrap_or(250.0).to_bits())
}

fn options() -> Option<(bool,bool)> {
    static OPTIONS: OnceLock<Option<(bool,bool)>> = OnceLock::new();
    *OPTIONS.get_or_init(|| {
        let lane = std::env::var("POLKA_PT_TRACE").ok()?;
        if !matches!(lane.trim(), "sun" | "sun,gi" | "sun+gi") { refuse("unknown lane"); return None; }
        let on = |key: &str| std::env::var(key).is_ok_and(|v| v.trim() == "1");
        // (`POLKA_PT_VIEW=2`: the view shows what a ray from the eye meets, by its base colour.)
        // (`POLKA_PT_VIEW=3`: the light one bounce brings.)
        PROBE.store(std::env::var("POLKA_PT_VIEW").is_ok_and(|v| v.trim() == "2"), Relaxed);
        BOUNCE.store(std::env::var("POLKA_PT_VIEW").is_ok_and(|v| v.trim() == "3"), Relaxed);
        COVERAGE.store(std::env::var("POLKA_PT_VIEW").is_ok_and(|v| v.trim()=="4"), Relaxed);
        let (cut, view) = (on("POLKA_PT_CUT") && lane.trim() == "sun" && !COVERAGE.load(Relaxed), on("POLKA_PT_VIEW") || PROBE.load(Relaxed) || BOUNCE.load(Relaxed) || COVERAGE.load(Relaxed));
        tracing::info!("PT sun requested cut={cut} view={view}");
        Some((cut,view))
    })
}

pub(in crate::render) fn viewing() -> bool {
    pt::requested() && (options().is_some_and(|o| o.1) || mirror::debug()!=0)
}

const SIZE: u64 = 2560 * 1440 * 4;
const RESERVE: u64 = (768 + 64) << 20;

struct World {
    device: ID3D12Device,
    root: ID3D12RootSignature,
    state: ID3D12PipelineState,
    buffer: ID3D12Resource,
    queue: Option<gi::Queue>,
}

fn budget(extra: u64) -> Result<u64, String> {
    let [used, room] = card::for_detail().ok_or("unknown budget")?;
    let need = RESERVE.checked_add(extra).ok_or("size overflow")?;
    if card::detail_short() || room.checked_sub(used).is_none_or(|free| free < need) {
        return Err(format!("pressure used={used} budget={room} need={need} short={}", card::detail_short()));
    }
    Ok(room - used)
}

fn prepare(device: &ID3D12Device) -> Result<World, String> {
    if gi::queue_wanted() {
        match allocate_world(device, true) {
            Ok(world) => {
                tracing::info!("PT GI: compacting readable hits for lighting, {} bytes", gi::QUEUE_BYTES);
                return Ok(world);
            }
            Err(why) => tracing::warn!("PT GI: cannot queue hits, keeping one pass: {why}"),
        }
    }
    allocate_world(device, false)
}

fn allocate_world(device: &ID3D12Device, queued: bool) -> Result<World, String> {
    if card::get().is_none_or(|c| c.device.as_raw() != device.as_raw()) {
        return Err("no matching renderer device".into());
    }
    let size = if queued { gi::QUEUE_BYTES }
        else if viewing() { SIZE + 65536 }
        else if gi::enabled() && gi::reuse() { 65536 + 2 * 4 * SIZE }
        else { 65536 };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER, Width: size, Height: 1, DepthOrArraySize: 1, MipLevels: 1,
        SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR, Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    };
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, CreationNodeMask: 1, VisibleNodeMask: 1, ..Default::default() };
    // SAFETY: fixed buffer description, embedded signature, owned COM results.
    unsafe {
        let bytes = device.GetResourceAllocationInfo(0, &[desc]).SizeInBytes;
        if bytes < size || bytes == u64::MAX { return Err(format!("invalid allocation size {bytes}")); }
        let before = budget(bytes)?;
        let root: ID3D12RootSignature = device.CreateRootSignature(0, CODE).map_err(|e| format!("root {e}"))?;
        let state = raw::pipeline(device, &root, CODE)?;
        let queue = if queued { Some(gi::Queue::new(device, &root)?) } else { None };
        let mut buffer: Option<ID3D12Resource> = None;
        device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            None, &mut buffer).map_err(|e| format!("world {e}"))?;
        let buffer = buffer.ok_or("no world")?;
        if buffer.GetGPUVirtualAddress() == 0 { return Err("null world VA".into()); }
        buffer.SetName(windows::core::w!("PT sun debug 1440p")).map_err(|e| format!("name {e}"))?;
        let after = budget(0)?;
        tracing::info!("PT sun admitted allocation={bytes} reserve={RESERVE} freeBefore={before} freeAfter={after}");
        Ok(World { device: device.clone(), root, state, buffer, queue })
    }
}



impl Recorder {
    // SAFETY: current graphics dispatch, after arguments and tracker emission.
    unsafe fn sun_source(&mut self, made: &Made) -> Result<Scene,&'static str> {
        let mut va = [0;2];
        for (j,entry) in [3u32,1].into_iter().enumerate() {
            let v = made.plan.stages.iter().flat_map(|s| &s.structures)
                .find(|v| v.slot == 1 && v.entry == entry).ok_or("scene plan")?;
            let set = &self.sets[1];
            if v.param >= 64 || set.valid & (1u64 << v.param) == 0 { return Err("scene root"); }
            let at = set.values[v.param as usize];
            if at == 0 || at == self.r.rays.nothing { return Err("empty scene"); }
            if unsafe { self.structure_said(Pipe::Compute,1,entry) } != Some(at) { return Err("scene VA mismatch"); }
            va[j] = at;
        }
        if va[0] == va[1] { return Err("aliased scenes"); }
        let camera = unsafe { self.bytes_said(Pipe::Compute,1,14) }.filter(|v| v.1 == 560).ok_or("source camera")?.0;
        let built = |a| self.r.rays.at(a).and_then(|v| v.1).ok_or("unbuilt scene");
        Ok(Scene { frame: self.r.space.frames(), token: self.token, camera, va, builds: [built(va[0])?,built(va[1])?] })
    }

    pub(super) unsafe fn sun_pass(&mut self, list: &ID3D12GraphicsCommandList7, made: &Made,
        pipe: Pipe, indirect: Option<u64>, after: bool) -> bool {
        let Some((cut,view)) = options() else { return false };
        let hash = self.hashes()[0];
        if matches!(hash, Some(SOURCE) | Some(TARGET)) && !after { self.gi_scene = None; }
        if hash == Some(SOURCE) && after {
            self.sun_scene = None;
            if pipe == Pipe::Compute {
                match unsafe { self.sun_source(made) } {
                    Ok(s) => self.sun_scene = Some(s),
                    Err(e) => refuse(e),
                }
            }
        }
        if hash != Some(TARGET) || after == cut { return false; }
        if view { READY.store(false,Relaxed); }
        let planned = PLANNED.fetch_add(1,Relaxed) + 1;
        let result = if pipe != Pipe::Compute { Err("async queue") }
            else if !rr::on() && !rr::cleaning() { Err("RR inactive") }
            else if super::tryout::on() { Err("shader trial active") }
            else { unsafe { self.sun_job(list,made,indirect,view,cut) } };
        if let Err(reason) = result { refuse(reason); }
        else {
            RECORDED.fetch_add(1,Relaxed);
            if cut { SKIPPED.fetch_add(1,Relaxed); }
            if view { READY.store(true,std::sync::atomic::Ordering::Release); }
        }
        if planned <= 5 || planned % 120 == 0 || RECORDED.load(Relaxed) == 1 {
            tracing::info!("PT sun frame={} list={} planned={planned} skipped={} recorded={} cut={cut} view={view} ok={}",
                self.r.space.frames(),self.last(),SKIPPED.load(Relaxed),RECORDED.load(Relaxed),result.is_ok());
        }
        cut && result.is_ok()
    }

    unsafe fn sun_job(&mut self, list: &ID3D12GraphicsCommandList7, made: &Made,
        indirect: Option<u64>, view: bool, cut: bool) -> Result<(), &'static str> {
        let scene = self.sun_scene.take().ok_or("no same-list sun producer")?;
        let r = self.shared();
        if scene.frame != r.space.frames() || scene.token != self.token { return Err("stale scene"); }
        // Only the optional material views can consult the frame's indirect
        // texture table at t7. Bind a real fallback buffer otherwise. Every
        // live input to ordinary sun visibility is checked separately below.
        let indirect_materials = view && (PROBE.load(Relaxed) || BOUNCE.load(Relaxed));
        let table = if indirect_materials {
            if !r.space.arena_whole() { return Err("PT material view needs a contiguous frame table"); }
            r.space.va(r.space.arena_address())
        } else {
            if !r.space.arena_whole() {
                static REPORTED: AtomicBool = AtomicBool::new(false);
                if !REPORTED.swap(true, Relaxed) {
                    tracing::info!("PT: split frame storage, using individually checked views");
                }
            }
            r.nothing.va
        };
        if table == 0 { return Err("no PT table backing"); }
        let state = made.state().ok_or("title PSO")?;
        let root = made.signature.as_ref().ok_or("title root")?;
        if self.state != state.as_raw() as usize || self.sets[1].signature != root.as_raw() as usize {
            return Err("overridden state");
        }
        let set = &self.sets[1];
        if made.plan.system != Some(1) || made.plan.dwords != 9 || set.valid != 2
            || set.blocks != [(0,8),(NONE,0)] || set.values[1] != r.views.card(SYSTEM).ptr {
            return Err("unexpected shadow signature");
        }
        let words = set.words[0];
        let args = r.space.title_address(indirect.ok_or("not tiled indirect")?);
        self.reach("sun arguments",args,20);
        let (buffer,offset) = r.space.place(args).ok_or("unmapped indirect")?;
        if offset % 4 != 0 || !r.space.backed(args,12) || r.space.room(args) < 12 { return Err("indirect range"); }
        // SAFETY: read the live title entries only during their own dispatch.
        unsafe {
            for (entry,min) in [(0,284),(1,200),(4,84),(6,4),(9,72)] {
                let (a,len) = self.bytes_said(Pipe::Compute,1,entry).ok_or("sun input absent")?;
                if a == 0 || len < min { return Err("short sun input"); }
                if entry == 9 && a != scene.camera { return Err("different view"); }
            }
            if super::super::ntc::observing() {
                match self.bytes_said(Pipe::Compute,0,8) {
                    Some((address,len)) => super::super::ntc::observe(r,address,len),
                    None => refuse("NTC survey missing ray records"),
                }
            }
            static DUMPED: AtomicBool = AtomicBool::new(false);
            if PROBE.load(Relaxed) && r.space.frames() > 600 && !DUMPED.swap(true, Relaxed) {
                // (For reading the format once: what the title's records of triangles and the tables of their materials hold.)
                let (records, bytes) = self.bytes_said(Pipe::Compute,0,8).unwrap_or((0,0));
                let arena = r.space.arena_address();
                tracing::info!("PT materials: records at {records:#x}, {bytes} bytes; the frames' data at {arena:#x}, short {:#x}", r.space.arena_short());
                let mut seen = std::collections::BTreeSet::new();
                for i in 0..(bytes / 116).min(16384) {
                    let mut rec = [0u32; 29];
                    if !r.space.read(records + 116 * i, rec.as_mut_ptr().cast(), 116) { break; }
                    if rec[0] == 0 && rec[16] == 0 { continue; }
                    if !seen.insert((rec[0] >> 22, rec[16])) || seen.len() > 48 { continue; }
                    let mut table = [0u32; 24];
                    let had = rec[16] != 0 && r.space.read(arena + u64::from(rec[16]), table.as_mut_ptr().cast(), 96);
                    tracing::info!("PT materials: record {i} {rec:08x?} table({had}) {table:08x?}");
                }
            }
            let roots = Pipe::Compute.roots(self.ctx).ok_or("missing tables")?;
            let index = roots.table_at(0).ok_or("missing surface table")?;
            let base = self.tables[1][index].run;
            if base >= TITLE - 63 { return Err("nonpersistent surface table"); }
            for (entry,fmt,uav) in [(25,22,false),(42,41,false),(52,28,false),(62,86,true),(63,61,true)] {
                let desc = match self.says(Pipe::Compute,0,entry) {
                    Some(Says::Shader { desc: Some(d), .. }) if !uav => d,
                    Some(Says::Unordered { desc: Some(d), .. }) if uav => d,
                    _ => return Err("surface kind"),
                };
                if desc[0] != fmt || desc[1] != 4 || desc[if uav {2} else {4}] != 0 { return Err("surface view"); }
                let slot = r.views.of(base+entry);
                if slot >= TITLE { return Err("surface slot"); }
                let (_,tex) = r.views.texture_shown(slot).ok_or("unresolved surface")?;
                let d = tex.GetDesc();
                if d.Width != 2560 || d.Height != 1440 || d.SampleDesc.Count != 1 || d.DepthOrArraySize != 1 {
                    return Err("requires 2560x1440 DLAA");
                }
            }
            if !matches!(self.says(Pipe::Compute,0,60),Some(Says::Unordered {desc:Some(d),..}) if d[0]==42 && d[1]==1 && d[4]>=57600) {
                return Err("tile UAV");
            }
        }
        for (a,b) in scene.va.into_iter().zip(scene.builds) {
            if r.rays.at(a).and_then(|v|v.1) != Some(b) { return Err("changed TLAS"); }
            r.rays.traced(a).map_err(|_| "retired TLAS")?;
        }
        let gpu = GPU.get_or_init(|| prepare(&r.device).inspect_err(|e| tracing::warn!("PT sun admission declined {e}")))
            .as_ref().map_err(|_| "GPU setup")?;
        if gpu.device.as_raw() != r.device.as_raw() { return Err("device changed"); }
        // The card short of memory: the title's own light stands in, and the rays come back once it has had room for five seconds on end.
        // (Until 12-27 one such moment took them away until the game was started again, in the middle of a drive, without a word of how short.)
        static SHORT_AT: Mutex<Option<Instant>> = Mutex::new(None);
        let mut short_at = SHORT_AT.lock().unwrap_or_else(|e| e.into_inner());
        if let Err(why) = budget(0) {
            if short_at.is_none() { tracing::warn!("PT sun: no rays while the card is short of memory: {why}"); }
            *short_at = Some(Instant::now());
            return Err("pressure or unknown budget");
        }
        if let Some(at) = *short_at {
            if at.elapsed() < Duration::from_secs(5) { return Err("pressure or unknown budget"); }
            tracing::info!("PT sun: the card has room again: the rays are back");
            *short_at = None;
        }
        drop(short_at);
        self.mark(0x5355_4e01, || "PT sun visibility".into());
        // SAFETY: same graphics list, heaps and indirect signature. No fallible
        // operation between the first private bind and exact title replay.
        unsafe {
            rays::barrier(list);
            list.SetComputeRootSignature(&gpu.root);
            list.SetPipelineState(&gpu.state);
            list.SetComputeRootShaderResourceView(6,table);
            list.SetComputeRoot32BitConstants(0,8,words.as_ptr().cast(),0);
            list.SetComputeRootDescriptorTable(1,r.views.card(SYSTEM));
            list.SetComputeRootShaderResourceView(2,scene.va[0]);
            list.SetComputeRootShaderResourceView(3,scene.va[1]);
            list.SetComputeRootUnorderedAccessView(4,gpu.buffer.GetGPUVirtualAddress());
            if view {
                list.SetComputeRoot32BitConstant(5,2,0);
                list.SetComputeRoot32BitConstant(5,near_radius(),1);
                list.Dispatch(14400,1,1);
                rays::barrier(list);
            }
            // (4: the title's own pass ran first, so its answer is there to keep.)
            list.SetComputeRoot32BitConstant(5,if PROBE.load(Relaxed) { 3 } else { u32::from(view) } | if cut { 0 } else { 4 } | if BOUNCE.load(Relaxed) { 8 } else { 0 } | if COVERAGE.load(Relaxed) { 16 } else { 0 },0);
            list.SetComputeRoot32BitConstant(5,near_radius(),1);
            list.SetComputeRootShaderResourceView(6,table);
            list.ExecuteIndirect(&r.signatures[2],1,buffer,offset,None,0);
            rays::barrier(list);
            list.SetComputeRootSignature(root);
            list.SetPipelineState(state);
            list.SetComputeRoot32BitConstants(0,8,words.as_ptr().cast(),0);
            list.SetComputeRootDescriptorTable(1,r.views.card(SYSTEM));
        }
        if gi::enabled() && !view && !cut {
            self.gi_scene = unsafe { self.gi_capture(scene) };
            if self.gi_scene.is_none() { refuse("GI missing sun inputs"); }
        }
        Ok(())
    }
}

// SAFETY: screen_generated::make, on graphics before FG and handoff to the
// window. Only the screen's own real copy is touched. No title history changes.
pub(in crate::render) unsafe fn display(list: &ID3D12GraphicsCommandList7, target: &ID3D12Resource) {
    use super::super::generate::{turn, Lie};
    if !READY.swap(false,std::sync::atomic::Ordering::AcqRel) { return; }
    let Some(Ok(gpu)) = GPU.get() else { return };
    unsafe {
        let d = target.GetDesc();
        if !matches!(d.Format.0,27..=29 | 87 | 90 | 91) || d.Width != 2560 || d.Height != 1440 || d.SampleDesc.Count != 1 {
            refuse("view requires 1440p SDR eight-bit copy");
            return;
        }
        let from = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(&gpu.buffer),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                Offset: 0, Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                    Format:d.Format, Width:2560, Height:1440, Depth:1, RowPitch:10240,
                }
            } },
        };
        let to = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(target),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex:0 },
        };
        rays::barrier(list);
        turn(list,&[target],Lie::Home,Lie::CopiedInto);
        list.CopyTextureRegion(&to,0,0,0,&from,None);
        turn(list,&[target],Lie::CopiedInto,Lie::Home);
        rays::barrier(list);
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true,Relaxed) { tracing::info!("PT sun raw view copied 2560x1440"); }
    }
}
