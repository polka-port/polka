//! One more lighting step at the solid surface seen through a glass reflection.
//! Only consume a sun sample of this frame, and a ray table with this distance
//! picture, built for the same near and far structures.
use super::*;
use crate::render::{clock, textures::Tex, passes::{turn, Is}};
use std::collections::VecDeque;
use std::sync::Arc;

const DXIL: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/mirror.dxil"));
static PSO: OnceLock<Result<ID3D12PipelineState,String>> = OnceLock::new();
const VBUFFER: u64 = 0x6d7f_e774_5ab9_c6d8;

pub(in crate::render) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("POLKA_PT_MIRROR").is_ok_and(|s|s.trim()=="1") && pt::requested() && gi::enabled())
}

pub(super) fn debug() -> u32 {
    static SHOW: OnceLock<u32> = OnceLock::new();
    *SHOW.get_or_init(|| if on() {
        std::env::var("POLKA_MIRROR_SHOW").ok().and_then(|v|v.parse().ok()).filter(|n| *n<=6).unwrap_or(0)
    } else { 0 })
}

#[derive(Clone,Copy)]
struct Ray {
    frame: u64,
    list: u64,
    context: usize,
    scene: [u64;2],
    builds: [rays::Built;2],
    records: u64,
    lens: u64,
    distance: u64,
    owners: u64,
    origin: Option<(usize,u32,u32)>,
    kind:u32,
}
static TABLES: Mutex<VecDeque<Ray>> = Mutex::new(VecDeque::new());

// Both lists are recorded concurrently. The gather publishes its light on
// the graphics queue. Compare GPU addresses and build keys there as well.
pub(super) fn signature(va:[u64;2], builds:[rays::Built;2]) -> [u32;8] {
    let values = [va[0],va[1],builds[0].sum,builds[1].sum];
    std::array::from_fn(|i| (values[i/2] >> (32*(i%2))) as u32)
}

pub(in crate::render) fn failed(why:&'static str) {
    static SEEN:Mutex<Vec<&'static str>>=Mutex::new(Vec::new());
    let mut seen=SEEN.lock().unwrap_or_else(|e|e.into_inner());
    if !seen.contains(&why) {
        seen.push(why);
        tracing::warn!("PT mirror: original glass kept, {why}");
    }
}

impl Recorder {
    // SAFETY: just after the actual reflection trace on the graphics queue.
    pub(in crate::render) unsafe fn mirror_inputs(&mut self,pipe:Pipe) {
        if self.hashes()[0] != Some(VBUFFER) || pipe!=Pipe::Compute {return;}
        let r=self.shared();
        // SAFETY: slots from 6d7fe7745ab9c6d8.compute.hlsl. Identity only,
        // never read cached CPU pointers to a retired table.
        let input = unsafe {
            (|| {
                let scene=[self.structure_said(pipe,1,4)?,self.structure_said(pipe,1,1)?];
                let built=|at| r.rays.at(at).and_then(|v|v.1);
                if scene[0]==scene[1] || scene.contains(&0) || scene.contains(&r.rays.nothing) { return None; }
                let builds=[built(scene[0])?,built(scene[1])?];
                let (records,n)=self.bytes_said(pipe,0,18)?;
                let (lens,k)=self.bytes_said(pipe,1,6)?;
                if n!=16384*116 || k<84 { return None; }
                let mut texture=|entry| match self.says(pipe,1,entry){
                    Some(Says::Unordered{resource,..}) => r.textures.get(resource.object).map(|t| t.id as u64),
                    _ => None,
                };
                let distance=texture(18)?;
                let owners=texture(20)?;
                let origin=match self.says(pipe,1,10) {
                    Some(Says::Shader{resource,desc:Some(d),..}) if d[1]==4 && d[4]==0 && d[5]!=0 && d[6]==0 && d[7]==0 =>
                        r.textures.get(resource.object).map(|t| (resource.object,t.id,d[0])),
                    _ => None,
                };
                if origin.is_none() {
                    static LOG:AtomicBool=AtomicBool::new(false);
                    if !LOG.swap(true,Relaxed) {
                        tracing::info!("PT mirror: linear depth descriptor {:?}",self.says(pipe,1,10));
                    }
                }
                let kind=self.sets[1].words[0][6];
                Some(Ray{kind,origin,frame:r.space.frames(),list:self.last(),context:self.ctx(),scene,builds,records,lens,distance,owners})
            })()
        };
        let Some(table)=input else { failed("unrecognised ray table"); return; };
        let mut tables=TABLES.lock().unwrap_or_else(|e|e.into_inner());
        while tables.len()>=9 {tables.pop_front();}
        tables.push_back(table);
    }

    pub(in crate::render) fn mirror_plan(&mut self,layer:&Tex,far:&Tex,owner:&Tex,lit:&Tex,all:&mut Vec<Arc<Tex>>) -> Result<Plan,&'static str> {
        let r=self.shared();
        let frame=r.space.frames();
        let ray = {
            let tables = TABLES.lock().unwrap_or_else(|e|e.into_inner());
            tables.iter().rev().find(|t| t.frame==frame && t.list==self.last() && t.context==self.ctx()
                && t.distance==far.id as u64 && t.owners==owner.id as u64)
                .copied().ok_or("no matching reflection outputs on this list")?
        };
        if self.compute_queue { return Err("reflection on compute queue"); }
        if r.nothing.va==0 {return Err("mirror fallback buffer absent");}
        if budget(0).is_err(){return Err("memory pressure");}
        let gpu=GPU.get().and_then(|v|v.as_ref().ok()).ok_or("no sun world")?;
        if gpu.device.as_raw()!=r.device.as_raw(){return Err("device changed");}
        for (va,built) in ray.scene.into_iter().zip(ray.builds) {
            if r.rays.at(va).and_then(|v| v.1)!=Some(built) { return Err("rebuilt structure"); }
            r.rays.traced(va).map_err(|_| "retired structure")?;
        }
        let pso=PSO.get_or_init(||raw::pipeline(&r.device,&gpu.root,DXIL).inspect_err(|e|tracing::warn!("PT mirror PSO {e}")))
            .as_ref().map_err(|_|"mirror PSO")?;
        let mut slots=[0u32;26];
        slots[4]=self.gi_raw(ray.lens,84)?;
        slots[5]=self.gi_raw(ray.records,16384*116)?;
        slots[18..26].copy_from_slice(&signature(ray.scene,ray.builds));
        for (j,tex,fmt) in [(0,layer,17),(1,far,34),(2,owner,42),(3,lit,42)] {
            let write=j==3;
            if tex.view_format(fmt,write,0)!=Some(fmt) || tex.title.width as u32!=2560 || tex.title.height!=1440 {
                return Err("mirror format or extent");
            }
            let desc=if write {[fmt,4,0,0,0,0,0,0,0,0]} else {[fmt,4,5768,0,0,1,0,0,0,0]};
            let slot=self.ring_slots(1);
            r.views.texture(slot,&tex.resource,Some(&desc),write);
            slots[j]=slot;
        }
        // Linear distance texture used by the game's reflection VBuffer.
        // Only bind it if the same texture is still alive with its exact view.
        if let Some((object,id,fmt))=ray.origin
            && matches!(fmt,41|54) && let Some(depth)=r.textures.get(object)
            && depth.id==id && depth.title.width==2560 && depth.title.height==1440
            && depth.view_format(fmt,false,0)==Some(fmt)
            && ![lit.id,owner.id,far.id,layer.id].contains(&id) {
            let desc=[fmt,4,5768,0,0,1,0,0,0,0];
            let slot=self.ring_slots(1);
            r.views.texture(slot,&depth.resource,Some(&desc),false);
            slots[6]=slot;
            all.push(depth);
        }
        static REPORT:AtomicU64=AtomicU64::new(0);
        if REPORT.fetch_add(1,Relaxed)%600==0 {
            tracing::info!("PT mirror: kind={} origin={:?} bound={}",ray.kind,ray.origin,slots[6]!=0);
        }
        let (at,to)=self.room((slots.len()*4) as u64,16);
        // SAFETY: the recorder reserved the slots and the table just above.
        // Both are retained across the adjacent list for this recorder.
        unsafe{ std::ptr::copy_nonoverlapping(slots.as_ptr(),to,slots.len()); }
        let data=[u32::try_from(at).map_err(|_|"mirror table range")?,frame as u32,ray.kind,0,0,0,0,0];
        Ok(Plan{pso,gpu,data,va:ray.scene})
    }
}

pub(in crate::render) struct Plan {
    gpu: &'static World,
    pso: &'static ID3D12PipelineState,
    data: [u32;8],
    va: [u64;2],
}
impl Plan {
    pub(in crate::render) fn record(&self,r:&crate::render::recorder::Renderer,list:&ID3D12GraphicsCommandList7,lit:&Arc<Tex>) {
        clock::part(list,26,"reflected lighting");
        rays::barrier(list);
        turn(list,&lit.resource,Is::Home,Is::Written);
        let gpu=self.gpu;
        // SAFETY: the private list is bracketed by aside. Its next pass
        // rebinds its own heap, root and pipeline. No title dispatch uses ours.
        unsafe {
            list.SetDescriptorHeaps(&r.views.heaps());
            list.SetComputeRootSignature(&gpu.root);
            list.SetPipelineState(self.pso);
            list.SetComputeRoot32BitConstants(0,8,self.data.as_ptr().cast(),0);
            list.SetComputeRootDescriptorTable(1,r.views.card(SYSTEM));
            list.SetComputeRootShaderResourceView(2,self.va[0]);
            list.SetComputeRootShaderResourceView(3,self.va[1]);
            list.SetComputeRootUnorderedAccessView(4,gpu.buffer.GetGPUVirtualAddress());
            list.SetComputeRoot32BitConstant(5,debug(),0);
            list.SetComputeRoot32BitConstant(5,near_radius(),1);
            list.SetComputeRootShaderResourceView(6,r.nothing.va);
            list.Dispatch(320,180,1);
        }
        turn(list,&lit.resource,Is::Written,Is::Home);
        rays::barrier(list);
        if debug()!=0 {READY.store(true,std::sync::atomic::Ordering::Release);}
        static COUNT:AtomicU64=AtomicU64::new(0);
        if COUNT.fetch_add(1,Relaxed)%600==0 {tracing::info!("PT mirror: lighting recorded frame={} view={}",self.data[1],self::debug());}
    }
}
