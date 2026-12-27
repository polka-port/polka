//! GPL-3.0-or-later. Runs immediately after the title gather on its graphics list.
use super::*;

const A: u64 = 0x2dc3_64df_5d32_78b8;
const B: u64 = 0x940c_2635_dc13_12f4;
/// The title's pass that shades by its cache of light: its table names the cache (after larp-more-better 0.9.0, draw.rs capture_live_ic).
const CACHE: u64 = 0xb957_ea3d_2463_8c72;
const GI: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/gi.dxil"));
static PSO: OnceLock<Result<ID3D12PipelineState,String>> = OnceLock::new();

pub(super) fn enabled() -> bool {
    static YES: OnceLock<bool> = OnceLock::new();
    *YES.get_or_init(|| std::env::var("POLKA_PT_TRACE").is_ok_and(|v| matches!(v.trim(), "sun,gi" | "sun+gi")))
}

/// The title's cache of light this frame (`POLKA_PT_GI_CACHE=0`: left out): a ray's hit gets what the cache has there beside the sun's light.
fn cache_wanted() -> bool {
    static YES: OnceLock<bool> = OnceLock::new();
    *YES.get_or_init(|| !std::env::var("POLKA_PT_GI_CACHE").is_ok_and(|v| v.trim() == "0"))
}

/// `POLKA_PT_GI_CACHE=2`: a ray that meets nothing brings the cache's light too, in place of the title's own value for the pixel.
fn cache_far() -> bool {
    static YES: OnceLock<bool> = OnceLock::new();
    *YES.get_or_init(|| std::env::var("POLKA_PT_GI_CACHE").is_ok_and(|v| v.trim() == "2"))
}

/// Where the cache lies: its constants, its table of cells and its probes' records (title addresses, with their lengths), and the slot of
/// the picture of how far each probe sees.
#[derive(Clone,Copy)]
struct Cache {
    consts: u64,
    table: (u64, u32),
    records: (u64, u32),
    seen: u32,
}

#[derive(Clone,Copy)]
pub(crate) struct Ticket {
    scene: Scene,
    list: u64,
    lens: u64,
    light: u64,
    records: u64,
    used: u8,
    cache: Option<Cache>,
}

impl Recorder {
    pub(super) unsafe fn gi_capture(&mut self, scene: Scene) -> Option<Ticket> {
        // SAFETY: still in 191e with its live tables.
        unsafe {
            let (lens, l) = self.bytes_said(Pipe::Compute,1,4)?;
            let (light, b) = self.bytes_said(Pipe::Compute,1,0)?;
            let (records, n) = self.bytes_said(Pipe::Compute,0,8)?;
            if l < 84 || b < 312 || n != 16384*116 { return None; }
            Some(Ticket { scene, list:self.last(), lens, light, records, used:0, cache:None })
        }
    }

    /// In the title's pass that shades by its cache of light: entries 20, 22, 8 and 65 of its first table.
    unsafe fn gi_cache(&mut self) -> Result<Cache,&'static str> {
        // SAFETY: the title's dispatch was just recorded: its tables are live.
        unsafe {
            let (consts, c) = self.bytes_said(Pipe::Compute,0,20).ok_or("GI cache constants")?;
            let (table, t) = self.bytes_said(Pipe::Compute,0,22).ok_or("GI cache table")?;
            let (records, n) = self.bytes_said(Pipe::Compute,0,8).ok_or("GI cache records")?;
            if c < 1844 || t < 4 || n < 56 { return Err("GI cache sizes"); }
            let whole = |bytes: u64| u32::try_from(bytes & !3).map_err(|_| "GI cache too long");
            let i = Pipe::Compute.roots(self.ctx).and_then(|r| r.table_at(0)).ok_or("GI cache tables")?;
            match self.says(Pipe::Compute,0,65) {
                Some(Says::Shader{desc:Some(d),..}) if d[1]==4 => {}
                _ => return Err("GI cache picture"),
            }
            let seen = self.slot_of(1,i,65);
            if seen >= TITLE || seen == 0 { return Err("GI cache transient picture"); }
            Ok(Cache { consts, table:(table,whole(t)?), records:(records,whole(n)?), seen })
        }
    }

    pub(crate) unsafe fn gi_after(&mut self, list: &ID3D12GraphicsCommandList7, made: &Made, args: Option<u64>) {
        let through = match self.hashes()[0] {
            Some(CACHE) => {
                if cache_wanted() && let Some(t) = &mut self.gi_scene {
                    let list = t.list;
                    // SAFETY: as this function's.
                    let found = if list == self.last() { unsafe { self.gi_cache() } } else { Err("GI cache on another list") };
                    match found {
                        Ok(c) => if let Some(t) = &mut self.gi_scene { t.cache = Some(c) },
                        Err(e) => refuse(e),
                    }
                }
                return;
            }
            Some(A) => false,
            Some(B) => true,
            Some(0x34fb_51b8_a031_2e82) => { self.gi_scene = None; return; }
            _ => return,
        };
        let Some(mut t) = self.gi_scene.take() else { return };
        let bit = if through { 2 } else { 1 };
        if t.used & bit != 0 { return; }
        // SAFETY: title dispatch just recorded, same context and live roots.
        match unsafe { self.gi_job(list,made,args,t,through) } {
            Ok(()) => {
                t.used |= bit;
                if t.used != 3 { self.gi_scene = Some(t); }
                static COUNT: AtomicU64 = AtomicU64::new(0);
                let n = COUNT.fetch_add(1, Relaxed);
                if n < 4 || n % 240 == 0 { tracing::info!("PT GI recorded through={through} frame={}",t.scene.frame); }
            }
            Err(e) => refuse(e),
        }
    }

    fn gi_raw(&mut self, address:u64, bytes:u32) -> Result<u32,&'static str> {
        let r = self.shared();
        let len = u64::from(bytes);
        if address == 0 || !r.space.backed(address,len) || r.space.room(address)<len { return Err("GI raw range"); }
        let (resource,off) = r.space.place(address).ok_or("GI raw resource")?;
        if off % 16 != 0 { return Err("GI raw alignment"); }
        let slot = self.ring_slots(1);
        r.views.raw(slot,resource,off/4,bytes/4);
        Ok(slot)
    }

    unsafe fn gi_job(&mut self, list:&ID3D12GraphicsCommandList7, made:&Made,
        args:Option<u64>, t:Ticket, through:bool) -> Result<(),&'static str> {
        let r = self.shared();
        let scene = t.scene;
        // [U] goes_on may retarget the title token inside this same native list.
        if scene.frame != r.space.frames() || t.list != self.last()
            || self.open.as_ref().is_none_or(|o| o.list.as_raw()!=list.as_raw())
            || !rr::on() || super::super::tryout::on() || budget(0).is_err() { return Err("GI stale or unavailable"); }
        let root = made.signature.as_ref().ok_or("GI signature")?;
        let state = made.state().ok_or("GI state")?;
        let set = &self.sets[1];
        if set.signature != root.as_raw() as usize || self.state != state.as_raw() as usize
            || set.blocks[0] != (0,8) || made.plan.stages.len()!=1 { return Err("GI overridden roots"); }
        let first = set.words[0][6];
        let mut formats = [0u32;2];
        let mut outputs = [0usize;2];
        let stage = &made.plan.stages[0];
        if !stage.halves.is_empty() || !stage.structures.is_empty() || stage.pool.is_some()
            || !stage.root_cbvs.is_empty() || !stage.root_srvs.is_empty() || !stage.root_uavs.is_empty()
            || set.blocks[1].0!=NONE { return Err("GI substituted views"); }
        let tables = || stage.srvs.iter().chain(&stage.uavs).map(|v|v.param)
            .chain(stage.samplers.iter().map(|v|v.param)).chain(made.plan.system);
        let mut expected = 0u64;
        for p in tables().chain(stage.cbvs.iter().map(|v|v.param)).chain(stage.raw_srvs.iter().map(|v|v.param)) {
            if p==0 || p>=64 || expected & (1u64<<p)!=0 { return Err("GI root shape"); }
            expected |= 1u64<<p;
        }
        if set.valid!=expected { return Err("GI missing roots"); }
        let addr = r.space.title_address(args.ok_or("GI not indirect")?);
        let (buf,offset) = r.space.place(addr).ok_or("GI arguments")?;
        if offset%4!=0 || !r.space.backed(addr,12) || r.space.room(addr)<12 { return Err("GI argument range"); }
        let mut slots = [0u32;17];
        // SAFETY: read live gather records and use the CBV addresses the title actually bound.
        unsafe {
            let roots = Pipe::Compute.roots(self.ctx).ok_or("GI tables")?;
            for (j,table,entry,size) in [(0,1,18,512u32),(1,0,123,2528)] {
                let v = stage.cbvs.iter().find(|v| v.slot==table && v.entry==entry).ok_or("GI CBV")?;
                if v.param>=64 || self.sets[1].valid & (1u64<<v.param)==0 { return Err("GI CBV unset"); }
                let va = self.sets[1].values[v.param as usize];
                let (a,n) = self.bytes_said(Pipe::Compute,table,entry).ok_or("GI CBV bytes")?;
                if a==0 || n<u64::from(size) || va==0 || va==r.nothing.va || va%256!=0 { return Err("GI CBV range"); }
                slots[j] = self.ring_slots(1);
                r.views.copied(slots[j],va,size);
            }
            let (lens,len) = self.bytes_said(Pipe::Compute,1,3).ok_or("GI lens")?;
            let (exp,n) = self.bytes_said(Pipe::Compute,0,23).ok_or("GI exposure")?;
            if lens!=t.lens || len<84 || n<8 { return Err("GI different view"); }
            slots[3]=self.gi_raw(lens,84)?;
            slots[4]=self.gi_raw(t.light,312)?;
            slots[5]=self.gi_raw(t.records,16384*116)?;
            // (The cache's light needs the exposure's third word. Without it, or if a view of the cache cannot be made, the lane goes on without.)
            let cache = t.cache.filter(|_| n>=12);
            slots[10]=self.gi_raw(exp,if cache.is_some() { 12 } else { 8 })?;
            if let Some(c) = cache {
                let views = self.gi_raw(c.consts,1844)
                    .and_then(|a| Ok((a,self.gi_raw(c.table.0,c.table.1)?,self.gi_raw(c.records.0,c.records.1)?)));
                match views {
                    Ok((a,b,s)) if r.views.texture_shown(c.seen).is_some() => {
                        slots[13..17].copy_from_slice(&[a,b,s,c.seen]);
                        static SAID: AtomicU64 = AtomicU64::new(0);
                        if SAID.fetch_add(1, Relaxed) == 0 { tracing::info!("PT GI: the title's cache of light is read at each hit"); }
                    }
                    Ok(_) => refuse("GI cache picture gone"),
                    Err(e) => refuse(e),
                }
            }
            for (j,table,entry,fmt) in [(2,1,1,42),(6,0,56,62),(7,0,86,21),(8,0,94,41),(9,1,5,28),(11,1,14,0),(12,1,15,42)] {
                let i = roots.table_at(table).ok_or("GI missing table")?;
                let d = match self.says(Pipe::Compute,table,entry) {
                    Some(Says::Shader{desc:Some(d),..}) if j<11 => d,
                    Some(Says::Unordered{desc:Some(d),..}) if j>=11 => d,
                    _ => return Err("GI descriptor type"),
                };
                let runs=if j>=11 { &stage.uavs } else { &stage.srvs };
                if !runs.iter().flat_map(|run| &run.views).any(|(_,v)| v.slot==table && v.entry==entry) {
                    return Err("GI missing plan entry");
                }
                let slot = self.slot_of(1,i,entry);
                if slot>=TITLE || slot==0 { return Err("GI transient view"); }
                if j>=11 {
                    formats[j-11]=d[0];
                    if !matches!(d[0],42|26|10|2) { return Err("GI float format"); }
                } else if d[0]!=fmt { return Err("GI view format"); }
                if j==2 {
                    if d[1]!=1 || d[6]<28800 { return Err("GI tile list"); }
                } else {
                    if d[1]!=4 || d[if j>=11 {2} else {4}]!=0 { return Err("GI mip"); }
                    let (_,res)=r.views.texture_shown(slot).ok_or("GI unresolved texture")?;
                    if j>=11 { outputs[j-11]=res.as_raw() as usize; }
                    let desc=res.GetDesc();
                    let size=if j==6 {(160,90)} else {(2560,1440)};
                    if (desc.Width,desc.Height)!=size || desc.SampleDesc.Count!=1 || desc.DepthOrArraySize!=1 {
                        return Err("GI extent");
                    }
                }
                slots[j]=slot;
            }
        }
        if outputs[0]!=outputs[1] { return Err("GI unexpected diffuse aliases"); }
        let gpu=GPU.get().and_then(|v| v.as_ref().ok()).ok_or("GI sun GPU")?;
        if gpu.device.as_raw()!=r.device.as_raw() { return Err("GI device"); }
        if !r.space.arena_whole() { return Err("GI: the frames' data lies in two windows"); }
        let pso=PSO.get_or_init(|| raw::pipeline(&r.device,&gpu.root,GI)
            .inspect_err(|e| tracing::warn!("GI PSO {e}"))).as_ref().map_err(|_| "GI PSO")?;
        for (a,b) in scene.va.into_iter().zip(scene.builds) {
            if r.rays.at(a).and_then(|v|v.1)!=Some(b) { return Err("GI changed TLAS"); }
            r.rays.traced(a).map_err(|_| "GI retired TLAS")?;
        }
        let (at,to)=self.room(68,16);
        let words=[u32::try_from(at).map_err(|_| "GI table range")?,scene.frame as u32,u32::from(through),first,formats[0],formats[1],if cache_far() { 2 } else { 0 },0];
        // SAFETY: same list, same heaps. All checks precede the first private bind.
        unsafe {
            std::ptr::copy_nonoverlapping(slots.as_ptr(),to,slots.len());
            self.mark(0x4749_0001, || "PT indirect diffuse".into());
            rays::barrier(list);
            list.SetComputeRootSignature(&gpu.root);
            list.SetPipelineState(pso);
            list.SetComputeRoot32BitConstants(0,8,words.as_ptr().cast(),0);
            list.SetComputeRootDescriptorTable(1,r.views.card(SYSTEM));
            list.SetComputeRootShaderResourceView(2,scene.va[0]);
            list.SetComputeRootShaderResourceView(3,scene.va[1]);
            list.SetComputeRootUnorderedAccessView(4,gpu.buffer.GetGPUVirtualAddress());
            list.SetComputeRoot32BitConstant(5,u32::from(std::env::var("POLKA_PT_GI_CHECK").is_ok_and(|v| v.trim() == "1")),0);
            list.SetComputeRoot32BitConstant(5,near_radius(),1);
            list.SetComputeRootShaderResourceView(6,r.space.va(r.space.arena_address()));
            list.ExecuteIndirect(&r.signatures[2],1,buf,offset,None,0);
            rays::barrier(list);
            list.SetComputeRootSignature(root);
            list.SetPipelineState(state);
            let prior=&self.sets[1];
            list.SetComputeRoot32BitConstants(0,8,prior.words[0].as_ptr().cast(),0);
            for p in tables() {
                list.SetComputeRootDescriptorTable(p,D3D12_GPU_DESCRIPTOR_HANDLE { ptr: prior.values[p as usize] });
            }
            for v in &stage.cbvs {
                list.SetComputeRootConstantBufferView(v.param,prior.values[v.param as usize]);
            }
            for v in &stage.raw_srvs {
                list.SetComputeRootShaderResourceView(v.param,prior.values[v.param as usize]);
            }
        }
        Ok(())
    }
}
