//! The main ray scene's plant settings as it accepts the instances, before
//! the title runs its normal allocation and insertion checks. Layout after
//! larp-more-better 0.9.0, native/rt_scene.rs (GPL-3.0-or-later).
//! For build 1.0.2.1. No edits to the requested tier or allocation pools.
use darner_loader::callhook::{self, Regs};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::*};

const INSERT: usize = 0x0326_1fd0;
const SITE: usize = 0x016e_fab6;
const MAIN: usize = 0x0852_7dc8;
const LIVE: usize = 0x2b0;
const REQUESTED: usize = 0x140;
const WIND: usize = 0x44;
const REACH: usize = 0x48;
const CELL: usize = 0x4c;
const TIER: usize = 0x128;
const NEAR: usize = 0xe4;

static BASE: AtomicUsize = AtomicUsize::new(0);
static COUNT: AtomicU64 = AtomicU64::new(0);
static MODE: AtomicUsize = AtomicUsize::new(0);

#[derive(Copy, Clone, Debug)]
struct Plants { wind: u8, reach: f32, cell: f32 }

impl Plants {
    unsafe fn read(at: usize) -> Self {
        // SAFETY: the two blocks belong to the live scene passed to Insert.
        unsafe { Self {
            wind: ((at+WIND) as *const u8).read(),
            reach: ((at+REACH) as *const f32).read(),
            cell: ((at+CELL) as *const f32).read(),
        } }
    }
    fn plausible(self) -> bool {
        self.wind<=1 && (0.0..=2048.0).contains(&self.reach) && (0.0..=2048.0).contains(&self.cell)
    }
}

unsafe extern "C" fn before_insert(regs:*mut Regs) {
    let base=BASE.load(Acquire);
    // SAFETY: saved original call arguments. Disregard any other scene
    // (including the scratch scene for a secondary camera).
    let r=unsafe { &*regs };
    let scene=r.rcx as usize;
    if base==0 || r.ret as usize != base+SITE+5 || scene==0 || scene&7!=0
        || scene != unsafe { ((base+MAIN) as *const usize).read_volatile() } {return;}
    // SAFETY: Insert reads these fields from its first argument just below the call.
    unsafe {
        let table=scene+LIVE;
        let current=Plants::read(table);
        let desired=Plants::read(scene+REQUESTED);
        let near=((table+NEAR) as *const f32).read();
        let tier=((table+TIER) as *const u32).read();
        let cap=((scene+0x20) as *const u32).read();
        let used=((scene+0x24) as *const u32).read();
        let active=((base+0x0840_d8ec) as *const u32).read_volatile();
        let large=((base+0x0842_07d8) as *const u8).read_volatile();
        let valid=current.plausible() && desired.plausible() && tier<=4 && near>0.0 && near<=4096.0;
        let n=COUNT.fetch_add(1,Relaxed);
        if n<3 || n%120==0 {
            tracing::info!("ray plants {n}: tier={tier} near={near} current={current:?} requested={desired:?} valid={valid} large={large} dynamic={active} instances={used}/{cap}");
        }
        let reach=MODE.load(Relaxed);
        if !valid || reach==0 {return;}
        // A nonpositive cell selects Insert's ungrouped path at 0x32621be.
        // Keep any greater range already requested by the user's graphics preset.
        ((table+WIND) as *mut u8).write(1);
        ((table+REACH) as *mut f32).write(desired.reach.max(reach as f32));
        ((table+CELL) as *mut f32).write(0.0);
    }
}

/// # Safety
/// Same as super::install. Executed while the title is idle.
pub(super) unsafe fn install(base:usize) -> Result<(),String> {
    let Ok(value)=std::env::var("POLKA_RAY_PLANTS") else {return Ok(())};
    let reach=match value.trim(){
        "0"=>return Ok(()),
        "audit"=>0,
        "1"=>16,
        "48"=>48,
        _=>return Err("POLKA_RAY_PLANTS expects 0, 1, 48 or audit".into()),
    };
    const CHECKS:&[(usize,&[u8])]=&[
        (SITE-3, &[0x48,0x89,0xf9,0xe8,0x15,0x25,0xb7,0x01]),
        (SITE+5, &[0x83,0xbf,0x0c,0x01,0,0,0]),
        (0x326203d,&[0xc5,0x7a,0x10,0x99,0xf8,0x02,0,0]),
        (0x32621ae,&[0xc5,0xfa,0x10,0x86,0xfc,0x02,0,0]),
        (0x3262f65,&[0x8a,0x86,0xf4,0x02,0,0]),
    ];
    for &(at,expected) in CHECKS {
        // SAFETY: the title is mapped and checked, no thread has entered it yet.
        if unsafe {std::slice::from_raw_parts((base+at) as *const u8,expected.len())}!=expected {
            return Err(format!("ray plants: different build at {at:#x}"));
        }
    }
    // SAFETY: the instruction and its block were checked above. The normal
    // call still performs insertion, with the original registers and argument.
    unsafe {callhook::redirect_call(base+SITE,base+INSERT,before_insert)}
        .map_err(|e|format!("ray plants: scene preparation {e}"))?;
    MODE.store(reach,Relaxed);
    BASE.store(base,Release);
    tracing::info!("ray plants: main scene, minimum wind reach={reach} m");
    Ok(())
}
