//! What a context of the engine draws and dispatches, recorded into lists of ours (`docs/PC_RENDER.md`, "The recorder").
//!
//! One recorder for each context of the engine, used by the thread that has the context. At a draw it reads the state passes stored in the
//! context ([`super::engine`]), compares it with what its list has, and sets what differs. The engine's bits say only which of its tables
//! changed; everything else is read again each time, so nothing can be forgotten because a bit was missed.
//!
//! **Lists.** A list of ours is one of the things a list of the engine's has its queue do (its *token*: the engine goes on taking, closing and
//! publishing those; [`super::submit`]). Before the engine puts a wait or a write into its list, ours is ended ([`Recorder::end`]): what is
//! drawn then comes behind it, in the next one.
//!
//! **Tables.** A program's word for a table says where the words of its entries lie ([`super::views`]). A ready table of the engine's is a
//! run of persistent records, whose words are always there. One the engine would put together for the draw becomes a run of words of ours:
//! the slot of each persistent view, the short address of constants and raw bytes in the engine's arena, and a slot of the ring for the few
//! other views made for one draw.
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Acquire, Ordering::Relaxed, Ordering::Release};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

use super::ends::Ends;
use super::engine::{self, Engine, Pipe, Roots, at, block};
use super::fast::{Map, Rows};
use super::given::{self, Given, Moved, Went};
use super::kept::Kept;
use super::clock;
use super::crash;
use super::layouts::{self, Bound, Range, Scope, Tracker};
use super::listing;
use super::pipelines::{Made, Rectangles};
use super::plan::{Plan, Run, Source, StagePlan, WordsAt};
use super::programs::{Program, Programs};
use super::raw;
use super::rays::Rays;
use super::rr;
use super::records::Says;
use super::resources::{self, Name, What};
use super::slow;
use super::space::{Space, Wants};
use super::targets::Targets;
use super::textures::{Shape, Tex, Textures};
use super::tryout;
use super::work;
use super::decode::BufferView;
use super::views::{BLOCK, Blocks, Mapped, NULL, RawView, SYSTEM, TITLE, Views, WORDS, drops, short_word};
use crate::d3d::err;
use crate::title::get;

/// A piece of the tables' buffer a recorder writes words and constants to.
const PIECE: u64 = 64 << 10;
/// Zeros that stand for constants and raw bytes nobody bound.
const NOTHING: u64 = 1 << 20;
/// The quad mask of a draw that leaves nothing out.
const WHOLE: u32 = 0xf;
/// No slot, no place, no value.
const NONE: u32 = u32::MAX;
/// Bytes that are written down of what a program that is looked at reads.
const LOOKED: u64 = 4096;
/// Entries of a table whose layout does not say how many it has.
const UNSAID: u32 = 64;

/// A list of ours that is being recorded.
pub(crate) struct Open {
    pub(crate) list: ID3D12GraphicsCommandList7,
    /// Whatever the lists' keeper wants to know it by.
    pub(crate) number: usize,
    /// Its number in a frame that is written down ([`listing`]).
    pub(crate) name: u64,
    /// The kinds of its work, while the card's time is taken ([`clock`]).
    pub(crate) marks: Vec<u64>,
    /// What its markers stand for, while the runtime keeps its commands ([`crash`]).
    pub(crate) crumbs: Vec<String>,
    /// Its draws by the kinds of their work, while the card's time is taken.
    pub(crate) drawn: clock::Passes,
    /// The card counts what its draws make.
    pub(crate) counted: bool,
    /// It makes the frame's picture (Ray Reconstruction or the upscaler): from it on the frame may run beside the next one.
    pub(crate) tail: bool,
}

/// What the engine says of textures' states and of memory.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Said {
    /// It wants a texture in a state for the first time in its segment (`written`: shaders write it).
    First { object: usize, range: [u16; 3], written: bool },
    /// A barrier: the layouts before and after, the texture, the part; which work waits for which.
    Texture { layouts: [u32; 2], object: usize, sub: [u32; 6], by: Scope },
    /// Buffers, or all memory: what was written must be seen.
    Memory { by: Scope },
}

/// What the engine says outside a draw or dispatch of ours, from inside functions of its own that a recorder calls or that call one: it is
/// written down here, and the recorder reads it before the next thing it records.
#[derive(Default)]
pub(crate) struct Inbox(Mutex<Vec<Said>>, AtomicBool);

impl Inbox {
    pub(crate) fn put(&self, said: impl IntoIterator<Item = Said>) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).extend(said);
        self.1.store(true, Release);
    }
    fn take(&self, said: &mut Vec<Said>) {
        if self.1.swap(false, Acquire) {
            said.append(&mut self.0.lock().unwrap_or_else(|e| e.into_inner()));
        }
    }
}

/// The barriers that wait in the engine's block at `b`: they are taken out of it and come behind what is in `said`.
///
/// # Safety
/// `b` is a block of a context of the engine's, on the thread that records into it.
pub(crate) unsafe fn waiting(b: usize, said: &mut Vec<Said>) {
    // SAFETY: the caller's; groups and records as the engine wrote them ([`block`]).
    unsafe {
        let groups = get::<u32>(b + block::GROUP_COUNT);
        if groups == 0 {
            return;
        }
        for g in 0..groups as usize {
            let group = b + block::GROUPS + 16 * g;
            let (kind, count, records) = (get::<u32>(group), get::<u32>(group + 4), get::<usize>(group + 8));
            // (`D3D12_GLOBAL_BARRIER`, `D3D12_TEXTURE_BARRIER`, `D3D12_BUFFER_BARRIER`: each begins with the kinds of work before and behind it.)
            let size = [16, 64, 40][kind.min(2) as usize];
            said.extend((0..count as usize).map(|i| {
                let record = records + size * i;
                let by = Scope::of_engine(get(record), get(record + 4));
                if kind == 1 { Said::Texture { layouts: get(record + 16), object: get(record + 24), sub: get(record + 32), by } } else { Said::Memory { by } }
            }));
        }
        ((b + block::GROUP_COUNT) as *mut [u64; 2]).write([0; 2]);
        ((b + block::GROUP_ROOM) as *mut u64).write(0);
    }
}

/// Who keeps our lists and runs them in the engine's order ([`super::submit`]).
pub(crate) trait Lists: Send + Sync {
    /// `compute`: for the context of a compute queue.
    fn open(&self, compute: bool) -> Result<Open, String>;
    /// The list is closed and runs in front of the engine's list `token`.
    fn send(&self, open: Open, token: usize);
    /// Nothing in it is worth running.
    fn waste(&self, open: Open);
    /// Runs `f` when there is no list that was begun and that the card is not through with; none is begun meanwhile. An error: it did not come to
    /// that soon; so many were not sent yet, and so many the card had.
    fn still(&self, f: &mut dyn FnMut()) -> Result<(), [usize; 2]>;
    /// Whether the card is through with every list that was begun before `when`, and none of those is still being recorded.
    fn through(&self, when: Instant) -> bool;
}

/// Everything recorders share.
pub(crate) struct Renderer {
    pub(crate) device: ID3D12Device,
    pub(crate) engine: Engine,
    pub(crate) space: Arc<Space>,
    pub(crate) textures: Arc<Textures>,
    pub(crate) views: Arc<Views>,
    /// Pieces of the tables' buffer behind the persistent words.
    pieces: Blocks,
    pub(crate) programs: Programs,
    pub(crate) lists: Arc<dyn Lists>,
    pub(crate) ends: Ends,
    uploads: Uploads,
    queries: Queries,
    /// Indirect arguments: draws, indexed draws, dispatches, mesh draws.
    signatures: [ID3D12CommandSignature; 4],
    nothing: Mapped,
    pub(crate) kept: Kept,
    pub(crate) rays: Rays,
    estimate: Estimate,
    pub(crate) counts: Counts,
    whys: Mutex<HashMap<String, u64>>,
}

/// Makes the numbers since the start ([`Counts`], for all recorders) and those a recorder has counted since it gave its own in ([`Tally`]). A line
/// of the processor's cache that several threads write costs each of them more than the work that is counted there.
macro_rules! counts {
    ($($(#[$doc:meta])* $name:ident,)*) => {
        /// Since the start.
        #[derive(Default)]
        pub(crate) struct Counts {
            $($(#[$doc])* pub(crate) $name: AtomicU64,)*
        }

        #[derive(Default)]
        pub(crate) struct Tally {
            $($name: u64,)*
        }

        impl Counts {
            fn take(&self, tally: &mut Tally) {
                let t = std::mem::take(tally);
                $(if t.$name != 0 {
                    self.$name.fetch_add(t.$name, Relaxed);
                })*
            }
        }
    };
}

counts! {
    /// Calls with barriers, the layouts they change, and of those what a list began with and what copies did.
    barriers,
    /// Of those: everything waits for everything.
    barriers_full,
    changes,
    entered,
    handed,
    draws,
    /// Of those: in the form that leaves out pixels of each four, with every pixel in it though, and by mesh programs.
    quads,
    quads_whole,
    meshes,
    /// Pipelines set for draws and for dispatches, and root signatures. (The card takes 0.2 us for another pipeline, everything else before a draw
    /// is a tenth of that: `draw_cost.rs`.)
    draw_states,
    dispatch_states,
    signatures,
    dispatches,
    indirect,
    clears,
    /// Those of a depth or stencil through a view that only tests it: nothing is cleared.
    kept,
    copies,
    lists,
    wasted,
    /// Left out: no target or no program (those the engine has not made a pipeline for yet: it leaves them out too), a quad mask that
    /// leaves nothing.
    left_out,
    not_made,
    masked,
    /// Tables put together for a draw, their words, and ready ones that needed words of their own.
    tables,
    table_words,
    ready_copied,
    /// Tables the engine has made itself, bound anew.
    ready,
    runs,
    runs_kept,
    /// Those that lie in a row already, and those another draw of the frame had copied.
    runs_in_place,
    runs_again,
    /// Entries of ready tables the engine has written.
    ready_written,
    /// Constants copied for a list, and their bytes.
    beside,
    beside_bytes,
}

impl Renderer {
    #[expect(clippy::too_many_arguments, reason = "the parts it is made of")]
    pub(crate) fn new(
        device: &ID3D12Device,
        engine: Engine,
        space: Arc<Space>,
        textures: Arc<Textures>,
        views: Arc<Views>,
        programs: Programs,
        lists: Arc<dyn Lists>,
    ) -> Result<Renderer, String> {
        let signature = |kind, stride| {
            let argument = D3D12_INDIRECT_ARGUMENT_DESC { Type: kind, ..Default::default() };
            let desc = D3D12_COMMAND_SIGNATURE_DESC { ByteStride: stride, NumArgumentDescs: 1, pArgumentDescs: &argument, NodeMask: 0 };
            let mut s: Option<ID3D12CommandSignature> = None;
            // SAFETY: the description lives for the call.
            unsafe { device.CreateCommandSignature(&desc, None, &mut s) }.map_err(err("an indirect signature"))?;
            s.ok_or_else(|| "no indirect signature".to_owned())
        };
        let of = Arc::downgrade(&views);
        textures.on_birth(Box::new(move |object| {
            if let Some(views) = of.upgrade() {
                views.born(object);
            }
        }));
        let of = Arc::downgrade(&views);
        textures.on_rest(Box::new(move |these| {
            if let Some(views) = of.upgrade() {
                views.rest(these);
            }
        }));
        let of = Arc::downgrade(&space);
        textures.on_leaving(Box::new(move |address, len| {
            if let Some(space) = of.upgrade() {
                space.no_longer(address, len);
            }
        }));
        let (of, all) = (Arc::downgrade(&views), lists.clone());
        textures.on_want_of_room(Box::new(move |these| {
            all.still(&mut || {
                if let Some(views) = of.upgrade() {
                    views.let_go_of(these);
                }
            })
        }));
        Ok(Renderer {
            signatures: [
                signature(D3D12_INDIRECT_ARGUMENT_TYPE_DRAW, 16)?,
                signature(D3D12_INDIRECT_ARGUMENT_TYPE_DRAW_INDEXED, 20)?,
                signature(D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH, 12)?,
                signature(D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH_MESH, 12)?,
            ],
            pieces: Blocks::new((views.tables.bytes - WORDS) / PIECE),
            nothing: Mapped::new(device, NOTHING)?,
            kept: Kept::new(space.clone()),
            rays: Rays::new(device, space.mapper())?,
            estimate: Estimate::default(),
            uploads: Uploads::new(device),
            queries: Queries::default(),
            device: device.clone(),
            engine,
            space,
            textures,
            views,
            programs,
            lists,
            ends: Ends::default(),
            counts: Counts::default(),
            whys: Mutex::default(),
        })
    }

    /// The texture of an object, if something was done with it so far or is now (`written`: shaders are to write it).
    pub(crate) fn texture(&self, object: usize, written: bool) -> Option<Arc<Tex>> {
        let there = self.textures.get(object);
        if let Some(t) = there.as_ref().filter(|_| written) {
            self.textures.is_written(t);
        }
        if there.is_some() || !written {
            return there;
        }
        match resources::what(object) {
            Some(What::Texture { desc, .. }) if Shape::of(&desc).drawn() => self.textures.of(object, &desc),
            _ => None,
        }
    }

    /// The texture of the API object `object` is one the card writes: what is in it is in ours, and not in the title's memory.
    pub(crate) fn draws(&self, object: usize) -> bool {
        let drawn = || matches!(resources::what(object), Some(What::Texture { desc, .. }) if Shape::of(&desc).drawn());
        match self.textures.get(object) {
            Some(t) => !t.depth() && t.title.samples == 1,
            None => drawn(),
        }
    }

    /// Counts why something was not drawn, or not as the engine wants it.
    pub(crate) fn why(&self, why: &str) {
        let mut n = self.whys.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(c) = n.get_mut(why) {
            *c += 1;
        } else if n.len() < 200 {
            tracing::warn!(why, "PC renderer: something is not drawn as the engine wants it (counted from here on)");
            n.insert(why.to_owned(), 1);
        }
    }

    /// The same, and says the first few whole.
    pub(crate) fn why_of(&self, why: &str, what: impl FnOnce() -> String) {
        let first = self.whys.lock().unwrap_or_else(|e| e.into_inner()).get(why).is_none_or(|n| *n < 6);
        if first {
            tracing::info!(what = what(), why, "PC renderer: for example");
        }
        self.why(why);
    }

    /// The bytes at a title address as the card has them now, for people: 16 a line, as words and as numbers.
    fn bytes_at(&self, address: u64, len: u64) -> String {
        let len = len.min(LOOKED) & !3;
        let mut words = vec![0u32; (len / 4) as usize];
        // SAFETY: the room is that large. (Somebody may write the bytes meanwhile: they are for people to look at.)
        if !unsafe { self.space.read(address, words.as_mut_ptr().cast(), len) } {
            return "  no memory\n".into();
        }
        let mut text = String::new();
        for (i, row) in words.chunks(4).enumerate() {
            let hex: Vec<String> = row.iter().map(|w| format!("{w:08x}")).collect();
            let numbers: Vec<String> = row.iter().map(|&w| format!("{:.6e}", f32::from_bits(w))).collect();
            text.push_str(&format!("  {:4x}: {} | {}\n", 16 * i, hex.join(" "), numbers.join(" ")));
        }
        text
    }

    /// What a view's record says, for people.
    ///
    /// # Safety
    /// A record of the engine's, or 0.
    pub(crate) unsafe fn of_record(&self, record: u64) -> String {
        if record == 0 {
            return "-".into();
        }
        let of = |resource: Name| match resource.what() {
            Some(What::Buffer { address, bytes }) => format!("buffer {:#x}+{bytes:#x}", self.space.title_address(address)),
            Some(What::Texture { desc, .. }) => match self.textures.get(resource.object) {
                Some(t) => format!("tex{}", t.id),
                None => format!("file({}x{} format {})", desc[4], desc[6], desc[8]),
            },
            None => format!("nobody's {:#x}", resource.object),
        };
        // SAFETY: the caller's.
        unsafe {
            match self.views.read(record) {
                Some(Says::Constant { address, size }) => format!("{:#x}+{size:#x}", self.space.title_address(address)),
                Some(Says::Shader { resource, desc } | Says::Unordered { resource, desc }) => {
                    let words = desc.filter(|d| d[1] == 1 || self.textures.get(resource.object).is_none());
                    of(resource) + &words.map_or(String::new(), |d| format!("{d:x?}").replace(", ", ","))
                }
                Some(Says::Placed { resource, desc, .. }) => {
                    let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
                    let ours = || {
                        let object = self.textures.target_at(address).or_else(|| self.textures.copied_at(address))?;
                        self.textures.get(object).map(|t| format!("tex{}", t.id))
                    };
                    match ours().filter(|_| resource[0] != D3D12_RESOURCE_DIMENSION_BUFFER.0 as u32) {
                        Some(tex) => format!("{tex}@{address:#x}[{:x},{:x}]", desc[0], desc[1]),
                        None => format!("placed({}x{},f{},{address:#x})", resource[4], resource[6], desc[0]),
                    }
                }
                None => format!("nothing{:x?}", get::<[u32; 8]>(record as usize)).replace(", ", ","),
            }
        }
    }

    /// The texture of ours a record names.
    ///
    /// # Safety
    /// As [`Self::of_record`].
    unsafe fn texture_of_record(&self, record: u64) -> Option<Arc<Tex>> {
        // SAFETY: the caller's.
        match unsafe { self.views.read(record) }? {
            Says::Shader { resource, .. } | Says::Unordered { resource, .. } => self.textures.get(resource.object),
            Says::Placed { desc, .. } => {
                let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
                self.textures.get(self.textures.target_at(address).or_else(|| self.textures.copied_at(address))?)
            }
            Says::Constant { .. } => None,
        }
    }

    /// The engine ended a frame. What is given back by the number of frames goes on if it counts ([`super::ends`]).
    pub(crate) fn frame(&self) {
        super::card::look();
        if !self.ends.frame(Instant::now(), |when| self.lists.through(when)) {
            return;
        }
        self.pieces.frame();
        self.kept.frame();
        self.uploads.frame();
        self.space.frame();
        self.textures.let_rest(super::rest::Left::now());
        self.textures.frame();
        self.views.frame();
        self.rays.frame();
    }

    pub(crate) fn line(&self) -> String {
        let c = &self.counts;
        let n = |v: &AtomicU64| v.load(Relaxed);
        let mut whys: Vec<(String, u64)> = self.whys.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|(k, v)| (k.clone(), *v)).collect();
        whys.sort_by_key(|(_, c)| std::cmp::Reverse(*c));
        whys.truncate(16);
        format!(
            "recorded: {} draws ({} leave out pixels of each four, {} more could but have all; {} by mesh programs; {} changes of pipeline between them), {} dispatches ({} changes of pipeline), {} root signatures set, {} of both with arguments of the card's, {} clears ({} of a depth that is only tested: kept), {} copies in {} lists ({} with nothing in them); left out {} ({} of them because the engine has no pipeline for them yet) and {} by \
             their quad mask; {} tables of {} words, {} ready ones ({} copied); {} runs of views copied, {} kept, {} in place, {} copied before in the frame; {} entries of ready tables written; {} constants copied for a list ({} KiB); pieces: at most {} a frame, {} too \
             many; {whys:?}",
            n(&c.draws),
            n(&c.quads) - n(&c.quads_whole).min(n(&c.quads)),
            n(&c.quads_whole),
            n(&c.meshes),
            n(&c.draw_states),
            n(&c.dispatches),
            n(&c.dispatch_states),
            n(&c.signatures),
            n(&c.indirect),
            n(&c.clears),
            n(&c.kept),
            n(&c.copies),
            n(&c.lists),
            n(&c.wasted),
            n(&c.left_out),
            n(&c.not_made),
            n(&c.masked),
            n(&c.tables),
            n(&c.table_words),
            n(&c.ready),
            n(&c.ready_copied),
            n(&c.runs),
            n(&c.runs_kept),
            n(&c.runs_in_place),
            n(&c.runs_again),
            n(&c.ready_written),
            n(&c.beside),
            n(&c.beside_bytes) >> 10,
            n(&self.pieces.most),
            n(&self.pieces.over),
        ) + &format!(
            "; {} barriers ({} of them for everything: {}) with {} changes of layouts ({} at the beginning of a list, {} by a copy)",
            n(&c.barriers),
            n(&c.barriers_full),
            layouts::full_waits(),
            n(&c.changes),
            n(&c.entered),
            n(&c.handed)
        )
    }
}

/// What a draw draws.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Work {
    Vertices { count: u32, instances: u32, first: u32 },
    Indices { count: u32, instances: u32, first: u32, base: i32 },
    Groups { count: u32 },
    /// Arguments the card reads at a title address: of [`Work::Vertices`], [`Work::Indices`] or [`Work::Groups`] (0, 1, 3).
    Indirect { kind: usize, address: u64 },
}

/// Where a table's entry leads.
#[derive(Clone, Copy, Debug)]
struct Cell {
    /// The engine's record (0: nobody bound anything and the layout does not say what stands for it).
    record: u64,
    /// Its slot in our heap, or [`NONE`]: a view made for one draw that none was made for yet.
    slot: u32,
    /// The word with its short address, 0 where it has none (persistent records: ask their slot).
    short: u32,
    /// The card's address of its bytes (0: no bytes).
    va: u64,
    /// Whether `slot`, `short` and `va` are found out.
    known: bool,
}

const EMPTY: Cell = Cell { record: 0, slot: NULL, short: 0, va: 0, known: true };

/// Which table words a cached entry of a table holds: the plan and stage whose special entries it was built for, the
/// title's slot and whether raw views carry their shift.
#[derive(Clone, Copy, PartialEq, Eq)]
struct WordsKey {
    packed: bool,
    plan: usize,
    stage: u32,
    slot: u8,
}

/// One of the engine's tables as it is bound now.
#[derive(Default)]
struct Table {
    /// What it was made from: the layout and the ready table's address.
    layout: usize,
    ready: u64,
    dirty: bool,
    /// The slot of the first record of a ready table; [`NONE`]: the cells say what is in it.
    run: u32,
    cells: Vec<Cell>,
    /// A number no other content has (0: there is no table).
    stamp: u64,
    /// Words written for it: for whose special entries, and where.
    words: Vec<(WordsKey, u64)>,
}

impl Table {
    /// There is no table here. (Its memory stays for the next one: layouts with a table and without one take turns all the time.)
    fn none(&mut self) {
        self.cells.clear();
        self.words.clear();
        *self = Table { dirty: true, run: NONE, cells: std::mem::take(&mut self.cells), words: std::mem::take(&mut self.words), ..Default::default() };
    }
}

/// What one kind of root arguments is set to in the list.
struct Set {
    signature: usize,
    system: bool,
    values: [u64; 64],
    /// Parameters of `values` that were set for this signature.
    valid: u64,
    /// The root constants: at which parameter and how many ([`NONE`]: none yet), and the words. (A stage has one block of them, and there are two at most.)
    blocks: [(u32, u32); 2],
    words: [[u32; 64]; 2],
}

impl Default for Set {
    fn default() -> Self {
        Set { signature: 0, system: false, values: [0; 64], valid: 0, blocks: [(NONE, 0); 2], words: [[0; 64]; 2] }
    }
}

impl Set {
    /// Another root signature is set: nothing of its arguments is.
    fn anew(&mut self, signature: usize) {
        (self.signature, self.system, self.valid, self.blocks) = (signature, false, 0, [(NONE, 0); 2]);
    }

    /// The constants at a parameter are to be these. Whether they are already.
    fn has(&mut self, param: u32, words: &[u32]) -> bool {
        let Some(n) = self.blocks.iter().position(|b| b.0 == param).or_else(|| self.blocks.iter().position(|b| b.0 == NONE)) else { return false };
        let kept = &mut self.words[n][..words.len()];
        if self.blocks[n] == (param, words.len() as u32) && *kept == *words {
            return true;
        }
        self.blocks[n] = (param, words.len() as u32);
        kept.copy_from_slice(words);
        false
    }
}

/// Mesh draws with one pipeline and tables, each with its own addresses, words and groups: one record each, one order to the card.
/// (larp-more-better packs one view a draw, `mesh_multidraw.rs`; here every address and word of the root signature goes into the record,
/// so a run ends only where a table, the pipeline or the fixed state changes.)
struct Batch {
    shape: Arc<BatchShape>,
    state: usize,
    /// The records: where in the tables' buffer, and for the processor.
    at: u64,
    to: usize,
    room: u32,
    count: u32,
}

/// What a record of a [`Batch`] holds: addresses first, then words, then the groups.
struct BatchShape {
    /// Same key as the signature cache, so the next compatible draw can append directly.
    key: (usize, Vec<(u32, u8, u32)>),
    signature: ID3D12CommandSignature,
    stride: u32,
    /// The parameters it sets.
    mask: u64,
}

static BATCHED: AtomicU64 = AtomicU64::new(0);
static BATCHES: AtomicU64 = AtomicU64::new(0);

/// Whether mesh draws go to the card together (`POLKA_MESH_BATCH=1`).
fn batch_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("POLKA_MESH_BATCH").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!("PC renderer: mesh draws whose numbers the processor has go to the card together (POLKA_MESH_BATCH=1)");
        }
        on
    })
}

/// Mesh draws that went together so far, and in how many orders.
pub(crate) fn batched_so_far() -> (u64, u64) {
    (BATCHED.load(Relaxed), BATCHES.load(Relaxed))
}

impl BatchShape {
    fn new(device: &ID3D12Device, root: &ID3D12RootSignature, key: &(usize, Vec<(u32, u8, u32)>)) -> Option<BatchShape> {
        let touched = &key.1;
        let mut arguments = Vec::with_capacity(touched.len() + 1);
        let (mut bytes, mut mask) = (0u32, 0u64);
        for &(param, kind, count) in touched {
            if kind == 4 {
                arguments.push(D3D12_INDIRECT_ARGUMENT_DESC {
                    Type: D3D12_INDIRECT_ARGUMENT_TYPE_CONSTANT,
                    Anonymous: D3D12_INDIRECT_ARGUMENT_DESC_0 { Constant: D3D12_INDIRECT_ARGUMENT_DESC_0_1 { RootParameterIndex: param, DestOffsetIn32BitValues: 0, Num32BitValuesToSet: count } },
                });
                bytes += 4 * count;
                mask |= 1 << param;
                continue;
            }
            let (of, to) = match kind {
                1 => (D3D12_INDIRECT_ARGUMENT_TYPE_CONSTANT_BUFFER_VIEW, D3D12_INDIRECT_ARGUMENT_DESC_0 { ConstantBufferView: D3D12_INDIRECT_ARGUMENT_DESC_0_2 { RootParameterIndex: param } }),
                2 => (D3D12_INDIRECT_ARGUMENT_TYPE_SHADER_RESOURCE_VIEW, D3D12_INDIRECT_ARGUMENT_DESC_0 { ShaderResourceView: D3D12_INDIRECT_ARGUMENT_DESC_0_3 { RootParameterIndex: param } }),
                _ => (D3D12_INDIRECT_ARGUMENT_TYPE_UNORDERED_ACCESS_VIEW, D3D12_INDIRECT_ARGUMENT_DESC_0 { UnorderedAccessView: D3D12_INDIRECT_ARGUMENT_DESC_0_4 { RootParameterIndex: param } }),
            };
            arguments.push(D3D12_INDIRECT_ARGUMENT_DESC { Type: of, Anonymous: to });
            bytes += 8;
            mask |= 1 << param;
        }
        arguments.push(D3D12_INDIRECT_ARGUMENT_DESC { Type: D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH_MESH, ..Default::default() });
        let stride = (bytes + 12).next_multiple_of(8);
        let desc = D3D12_COMMAND_SIGNATURE_DESC { ByteStride: stride, NumArgumentDescs: arguments.len() as u32, pArgumentDescs: arguments.as_ptr(), NodeMask: 0 };
        let mut signature: Option<ID3D12CommandSignature> = None;
        // SAFETY: a description that lives for the call; the root signature of the pipeline whose draws it is for.
        match unsafe { device.CreateCommandSignature(&desc, if mask == 0 { None } else { Some(root) }, &mut signature) } {
            Ok(()) => signature.map(|signature| BatchShape { key: key.clone(), signature, stride, mask }),
            Err(e) => {
                tracing::warn!("PC renderer: mesh draws of one kind stay apart: the card refuses an order for {} arguments of {stride} bytes ({e}): {touched:?}", arguments.len());
                None
            }
        }
    }
}

#[derive(Clone, Copy)]
enum Kind {
    Constants,
    Shader,
    Unordered,
    Views,
}

/// The fixed state the list has.
#[derive(Default, PartialEq, Clone, Copy)]
struct Fixed {
    viewport: Option<[u32; 6]>,
    scissor: Option<[i32; 4]>,
    blend: Option<[u32; 4]>,
    stencil: Option<u32>,
    bounds: Option<[u32; 2]>,
    topology: Option<i32>,
    index: Option<(u64, u32, bool)>,
}

/// Whether the depth pyramid of the first depth pass is left out: a measurement, never for play (`POLKA_PROBE_OLD_PYRAMID=1`).
fn old_pyramid() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("POLKA_PROBE_OLD_PYRAMID").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::warn!("PC renderer: POLKA_PROBE_OLD_PYRAMID=1: a measurement, not for play: the main pass is culled by the depth pyramid of the frame before");
        }
        on
    })
}

/// See the module.
pub(crate) struct Recorder {
    sun_scene: Option<pt_sun::Scene>,
    gi_scene: Option<pt_sun::gi::Ticket>,
    r: Arc<Renderer>,
    ctx: usize,
    /// The engine's block of the context's queue.
    block: usize,
    compute_queue: bool,
    /// The engine's list `open` was begun for is closed, but its segment goes on: so does ours, which runs in front of the next one.
    loose: bool,
    open: Option<Open>,
    /// The engine's list that has ours run.
    token: usize,
    /// Our list's number and the calls written down of it ([`listing`]).
    number: u64,
    calls: u32,
    inbox: Arc<Inbox>,
    /// Room for what [`Self::barriers`] reads: empty between its calls.
    said: Vec<Said>,
    /// Something was recorded that is worth running.
    worked: bool,
    /// A measurement only (`POLKA_PROBE_OLD_PYRAMID=1`): the first step of the depth pyramid of the first depth pass was left out, so are its next two.
    old_pyramid: bool,
    pub(crate) tracker: Tracker,
    tally: Tally,
    /// Graphics, compute.
    sets: [Set; 2],
    /// Mesh draws that wait to go to the card as one order ([`Batch`]), and what belongs to that.
    batch: std::cell::RefCell<Option<Batch>>,
    /// While the arguments of such a draw are looked at: they are kept, not set in the list.
    deferring: bool,
    /// Graphics parameters whose kept value the list does not have.
    unsent: std::cell::Cell<u64>,
    /// Of what kind each parameter was set last: 1 constants, 2 shader, 3 unordered, 4 words.
    kinds: [u8; 64],
    /// The parameters of the draw that is looked at: which, of what kind, how many words.
    touched: Vec<(u32, u8, u32)>,
    shapes: HashMap<(usize, Vec<(u32, u8, u32)>), Option<Arc<BatchShape>>>,
    /// Room in the tables' buffer that a batch took and did not use: its end, and the end of what it used.
    returned: std::cell::Cell<Option<(u64, u64)>>,
    tables: [[Table; 4]; 2],
    stamps: u64,
    fixed: Fixed,
    vertices: Vec<D3D12_VERTEX_BUFFER_VIEW>,
    state: usize,
    targets: Targets,
    /// The targets bound in the list are the context's (views and depth's sampled byte).
    targets_of: Option<([usize; 9], u32)>,
    bound: Vec<Bound>,
    /// The engine's pipeline record of the last draw, and the program of the API object in use.
    object: usize,
    program: Option<(usize, Arc<Program>)>,
    /// Runs of views put together in this list, with their raw views' shifts: by run, the tables' stamps and the root slots
    /// bound to them (the same tables can be bound to other root slots between draws of one list).
    runs: Map<(usize, [u64; 4], u64), (u32, u32)>,
    /// The runs of views copied in a frame, by the slots they were copied from: most draws with other tables show the same ones.
    copies: Rows,
    /// How often textures went from under the views so far ([`Views::let_go_of`]): copies from before that may show one.
    went: u64,
    /// The frame in which the piece and the block of the ring were taken.
    frame: u64,
    /// Constants copied for this list, by the title's address and size: their places in the tables' buffer.
    beside: Map<(u64, u32), (u64, u64)>,
    /// Queries that have begun in this list.
    asking: Vec<Asking>,
    /// Our piece of the tables' buffer and our block of the ring, and what is used of them.
    piece: (u64, u64),
    ring: (u64, u32),
    /// What builds of structures work in.
    bench: Option<structures::Bench>,
    /// Words gathered for a table before they are copied into the tables' buffer.
    word_scratch: Vec<u32>,
    /// A draw's own buffer view decoded by [`Self::look_up`], for [`Self::slot_of`] to write without decoding the record again.
    last_view: Option<(u64, BufferView)>,
}

/// Reads a `T` of the context.
macro_rules! ctx {
    ($s:expr, $at:expr) => {
        peek($s.ctx + $at)
    };
    ($s:expr, $at:expr, $t:ty) => {
        peek::<$t>($s.ctx + $at)
    };
}

/// See [`ctx`].
#[inline(always)]
fn peek<T: Copy>(place: usize) -> T {
    // SAFETY: a place in the context, whose thread we are on (every caller's promise).
    unsafe { get(place) }
}

#[path = "transfer.rs"]
mod transfer;
use transfer::{Asking, Queries, Uploads};
#[path = "pt/bindings.rs"]
mod pt_bindings;
#[path = "pt/capture.rs"]
mod pt_capture;
#[path = "pt/sun.rs"]
pub(super) mod pt_sun;
#[path = "structures.rs"]
mod structures;
#[path = "estimate.rs"]
pub(crate) mod estimate;
use estimate::{Estimate, Role};

impl Recorder {
    /// `compute_queue`: the context records for a compute queue.
    pub(crate) fn new(r: Arc<Renderer>, ctx: usize, compute_queue: bool, inbox: Arc<Inbox>) -> Result<Recorder, String> {
        Ok(Recorder {
            targets: Targets::new(&r.device)?,
            r,
            ctx,
            block: ctx + if compute_queue { engine::COMPUTE_BLOCK } else { engine::GRAPHICS_BLOCK },
            compute_queue,
            loose: false,
            open: None,
            token: 0,
            sun_scene: None,
            gi_scene: None,
            number: 0,
            calls: 0,
            inbox,
            said: Vec::new(),
            worked: false,
            old_pyramid: false,
            tracker: Tracker::default(),
            tally: Tally::default(),
            sets: Default::default(),
            batch: Default::default(),
            deferring: false,
            unsent: Default::default(),
            kinds: [0; 64],
            touched: Vec::new(),
            shapes: HashMap::new(),
            returned: Default::default(),
            tables: Default::default(),
            stamps: 0,
            fixed: Fixed::default(),
            vertices: Vec::new(),
            state: 0,
            targets_of: None,
            bound: Vec::new(),
            object: 0,
            program: None,
            runs: Map::default(),
            copies: Rows::default(),
            went: 0,
            frame: 0,
            beside: Map::default(),
            asking: Vec::new(),
            piece: (0, PIECE),
            ring: (0, BLOCK),
            bench: None,
            word_scratch: Vec::new(),
            last_view: None,
        })
    }

    pub(crate) fn renderer(&self) -> Arc<Renderer> {
        self.r.clone()
    }

    /// The same for the time of a call, without another count of it: all threads that record would change that count, in one line of the
    /// processor's cache, dozens of times a draw.
    #[inline(always)]
    pub(super) fn shared<'a>(&self) -> &'a Renderer {
        // SAFETY: `self.r` is there until the recorder is gone and never becomes another; nobody keeps this longer than the call it is asked in.
        unsafe { &*Arc::as_ptr(&self.r) }
    }

    /// The work recorded from here on is of this kind ([`clock`], [`crash`]).
    #[inline]
    pub(super) fn mark(&mut self, kind: u64, name: impl Fn() -> String) {
        self.crumb(&name);
        if self.open.as_ref().is_some_and(|open| open.marks.last() != Some(&kind)) {
            self.flush();
        }
        if let Some(clock) = clock::running()
            && let Some(open) = &mut self.open
        {
            clock.mark(open, kind, name);
        }
    }

    /// Whether what this list gives the card is counted ([`given`]). (In tests always: there the lists' keeper looks at it.)
    #[inline]
    pub(super) fn counts_given(&self) -> bool {
        self.open.is_some() && (cfg!(test) || clock::running().is_some())
    }

    /// Counts something the open list gives the card to do, if that is wanted now.
    #[inline]
    pub(super) fn give(&mut self, f: impl FnOnce(&mut Given)) {
        if self.counts_given()
            && let Some(open) = &mut self.open
        {
            f(&mut open.drawn.given);
        }
    }

    /// Says of what comes next what it is, for when the card stops at it ([`crash`]).
    #[inline]
    pub(super) fn crumb(&mut self, name: impl Fn() -> String) {
        if crash::on()
            && let Some(open) = &mut self.open
        {
            crash::mark(open, name());
        }
    }

    /// Gives in what was counted here.
    pub(super) fn tell(&mut self) {
        let c = std::mem::take(&mut self.tracker.counts);
        self.tally.barriers += c.emitted;
        self.tally.barriers_full += c.full;
        self.tally.changes += c.textures;
        self.tally.entered += c.entered;
        self.tally.handed += c.handed;
        self.r.counts.take(&mut self.tally);
    }

    fn put<T>(&self, at: usize, value: T) {
        // SAFETY: a place in the context, whose thread we are on (every caller's promise).
        unsafe { ((self.ctx + at) as *mut T).write(value) }
    }

    /// Where the arguments of an indirect draw or dispatch lie: `offset` bytes into a buffer of the engine's.
    ///
    /// # Safety
    /// `buffer` is a buffer object of the engine's, alive for the call.
    pub(crate) unsafe fn arguments_in(&self, buffer: usize, offset: u32) -> u64 {
        // SAFETY: the caller's.
        unsafe { (self.r.engine.address_of)(buffer) + transfer::within(buffer) + u64::from(offset) }
    }

    /// The list, as long as one is open.
    fn list(&self) -> ID3D12GraphicsCommandList7 {
        self.flush();
        self.open.as_ref().expect("a list is open").list.clone()
    }

    /// The list, for a draw that may join the mesh draws that wait.
    fn list_kept(&self) -> ID3D12GraphicsCommandList7 {
        self.open.as_ref().expect("a list is open").list.clone()
    }

    /// The mesh draws that wait go to the card, as one order: before anything else is put into the list.
    fn flush(&self) {
        let Some(b) = self.batch.borrow_mut().take() else { return };
        let Some(open) = &self.open else { return };
        // SAFETY: the list that is open; a signature made with the root signature in place; records in the tables' buffer, which the card may read.
        unsafe { open.list.ExecuteIndirect(&b.shape.signature, b.count, &self.r.views.tables.resource, b.at, None, 0) };
        // (What the order set, the list has no more.)
        self.unsent.set(self.unsent.get() | b.shape.mask);
        let stride = u64::from(b.shape.stride);
        self.returned.set(Some((b.at + u64::from(b.room) * stride, b.at + u64::from(b.count) * stride)));
        BATCHES.fetch_add(1, Relaxed);
    }

    /// Sets what was kept and not set: for a draw that goes into the list by itself.
    fn materialize(&mut self, list: &ID3D12GraphicsCommandList7) {
        let mut bits = self.unsent.replace(0);
        while bits != 0 {
            let param = bits.trailing_zeros();
            bits &= bits - 1;
            let set = &self.sets[0];
            let value = set.values[param as usize];
            // SAFETY: as [`Self::set`].
            unsafe {
                match self.kinds[param as usize] {
                    1 if set.valid >> param & 1 != 0 => list.SetGraphicsRootConstantBufferView(param, value),
                    2 if set.valid >> param & 1 != 0 => list.SetGraphicsRootShaderResourceView(param, value),
                    3 if set.valid >> param & 1 != 0 => list.SetGraphicsRootUnorderedAccessView(param, value),
                    4 => {
                        if let Some(n) = set.blocks.iter().position(|b| b.0 == param) {
                            list.SetGraphicsRoot32BitConstants(param, set.blocks[n].1, set.words[n].as_ptr().cast(), 0);
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    /// A mesh draw of `groups` joins those that wait. `false`: it cannot, and nothing waits any more.
    fn batched(&mut self, made: &Made, groups: u32) -> bool {
        // An exact match to the current canonical layout is already sorted and unique.
        // Any mismatch (including repeated parameters) still takes the canonical path.
        let direct = self.batch.borrow().as_ref().is_some_and(|b| {
            b.state == self.state && b.count < b.room && b.shape.key.0 == self.sets[0].signature
                && b.shape.key.1 == self.touched
        });
        if direct {
            return self.append_mesh(groups);
        }
        self.touched.sort_unstable();
        self.touched.dedup_by_key(|t| t.0);
        let key = (self.sets[0].signature, std::mem::take(&mut self.touched));
        // Only reuse the layout. Every draw gets its own addresses, constants and group count.
        let append = self.batch.borrow().as_ref().is_some_and(|b| b.state == self.state && b.count < b.room && b.shape.key == key);
        if append {
            self.touched = key.1;
            return self.append_mesh(groups);
        }
        let shape = match self.shapes.get(&key) {
            Some(shape) => shape.clone(),
            None => {
                let shape = made.signature.as_ref().and_then(|root| BatchShape::new(&self.r.device, root, &key)).map(Arc::new);
                self.shapes.insert(key.clone(), shape.clone());
                shape
            }
        };
        self.touched = key.1;
        let Some(shape) = shape else {
            self.flush();
            return false;
        };
        self.flush();
        let room = (4096 / shape.stride).clamp(4, 64);
        let (at, to) = self.room(u64::from(room * shape.stride), 8);
        *self.batch.borrow_mut() = Some(Batch { shape, state: self.state, at, to: to as usize, room, count: 0 });
        self.append_mesh(groups)
    }

    fn append_mesh(&mut self, groups: u32) -> bool {
        let mut waits = self.batch.borrow_mut();
        let b = waits.as_mut().expect("just made");
        let shape = &b.shape;
        let set = &self.sets[0];
        // SAFETY: room of ours in the tables' buffer, a record's worth for each of `room`.
        unsafe {
            let mut to = (b.to as *mut u8).add((b.count * shape.stride) as usize);
            for &(param, kind, count) in &self.touched {
                if kind != 4 {
                    to.cast::<u64>().write_unaligned(set.values[param as usize]);
                    to = to.add(8);
                } else {
                    let words = set.blocks.iter().position(|b| b.0 == param).map_or(&[0u32; 64], |n| &set.words[n]);
                    std::ptr::copy_nonoverlapping(words.as_ptr().cast::<u8>(), to, 4 * count as usize);
                    to = to.add(4 * count as usize);
                }
            }
            to.cast::<[u32; 3]>().write_unaligned([groups, 1, 1]);
        }
        b.count += 1;
        BATCHED.fetch_add(1, Relaxed);
        true
    }

    /// Opens a list of ours: the next thing the engine's list has its queue do ([`super::submit::Order`]). `false`: there is none to be had.
    ///
    /// # Safety
    /// This and every other `unsafe` function here: the recorder's context is one of the engine's, and this is the thread that records
    /// into it.
    pub(crate) unsafe fn begin(&mut self) -> bool {
        let r = self.shared();
        let list = self.block + block::LIST;
        let take = if self.compute_queue { r.engine.take_async } else { r.engine.take };
        // SAFETY: the caller's; the engine's own functions for a block of a context of its.
        unsafe {
            let token = get::<usize>(list);
            if self.open.is_some() {
                if self.loose && token != 0 {
                    (self.loose, self.token) = (false, token);
                }
                if token == self.token || self.loose {
                    return true;
                }
                // (The engine closed its list without telling us: a way out we do not know.)
                r.why("a list of the engine's went before ours was ended");
                self.end();
            }
            if get::<usize>(list) == 0 {
                take(self.block);
            }
            self.token = get::<usize>(list);
        }
        if self.token == 0 {
            r.why("no list of the engine's to run ours in front of");
            return false;
        }
        match r.lists.open(self.compute_queue) {
            Ok(mut open) => {
                self.number = listing::number();
                open.name = self.number;
                // SAFETY: a fresh list of ours; heaps that live as long as we do.
                unsafe { open.list.SetDescriptorHeaps(&r.views.heaps()) };
                work::begins(&open);
                self.open = Some(open);
            }
            Err(why) => {
                r.why(&why);
                return false;
            }
        }
        self.worked = false;
        self.calls = 0;
        self.sets = Default::default();
        self.fixed = Fixed::default();
        self.vertices.clear();
        self.sun_scene = None;
        self.gi_scene = None;
        self.state = 0;
        self.targets_of = None;
        self.runs.clear();
        self.beside.clear();
        // What is left of a piece or a block goes with its frame: some frames on it is another recorder's. (Each of the engine's: a copy shows what a
        // view was then.)
        let frame = r.ends.all();
        if self.frame != frame {
            (self.frame, self.piece.1, self.ring.1) = (frame, PIECE, BLOCK);
            self.copies.clear();
        }
        if std::mem::replace(&mut self.went, r.views.went()) != self.went {
            self.copies.clear();
        }
        self.tables.iter_mut().flatten().for_each(|t| t.dirty = true);
        self.tracker.enter(self.compute_queue);
        true
    }

    /// The engine does something with its own list that ours need not end for; `closes`: it begins another one in the same segment. (The lists of a
    /// segment run one after the other, with nothing of others between.)
    pub(super) fn goes_on(&mut self, closes: bool) {
        self.loose |= closes && self.open.is_some();
    }

    /// Our list ends here, if one is open: it runs in front of the engine's list it was begun for.
    pub(crate) fn end(&mut self) {
        self.loose = false;
        self.flush();
        self.unsent.set(0);
        let Some(mut open) = self.open.take() else { return };
        let r = self.shared();
        self.end_queries(&open.list);
        let read = self.tracker.leave();
        r.views.settle();
        if self.worked {
            if let Some(clock) = clock::running() {
                clock.mark(&mut open, clock::HOME, || "back to the layouts between lists".into());
            }
            self.tracker.emit(&open.list);
            if self.compute_queue {
                // (The frame's end is on the other queue, which this one need not have come to by then.)
                for t in &read {
                    let bytes = self.put_in_place(&open.list, t);
                    if bytes != 0 && clock::running().is_some() {
                        open.drawn.given.moved(Moved::ForProcessor, 0, bytes);
                    }
                }
            } else {
                r.textures.wrote(read);
            }
            if listing::on() {
                // SAFETY: the list's end; everything went home.
                unsafe { listing::left(self.number, &open.list, &r.device, self.tracker.seen()) };
            }
            if let Some(clock) = clock::of(&open.marks) {
                clock.close(&mut open);
            }
            if let Some(ids) = &self.tracker.conflicts {
                tracing::info!("schedule list={} slot={} epoch={} textures={ids:?}", open.name, open.number, self.frame);
            }
            work::ends(&open);
            // SAFETY: a list of ours, recorded on this thread.
            if let Err(e) = unsafe { open.list.Close() } {
                r.why(&format!("a list that does not close: {e}"));
                r.lists.waste(open);
                return;
            }
            self.tally.lists += 1;
            crash::sent(&mut open);
            r.lists.send(open, self.token);
        } else {
            self.tracker.forget();
            self.tally.wasted += 1;
            // SAFETY: as above.
            let _ = unsafe { open.list.Close() };
            r.lists.waste(open);
        }
        self.tell();
    }

    /// Records something of our own in a list by itself, with textures of ours at home for it. `false`: there is no list to be had.
    ///
    /// # Safety
    /// See [`Self::begin`].
    pub(crate) unsafe fn aside(&mut self, textures: &[Arc<Tex>], f: impl FnOnce(&ID3D12GraphicsCommandList7)) -> bool {
        // SAFETY: the caller's.
        unsafe { self.aside_as((clock::ASIDE, "lists of our own"), textures, f) }
    }

    /// The same, with a name for the card's clock.
    ///
    /// # Safety
    /// See [`Self::begin`].
    pub(crate) unsafe fn aside_as(&mut self, (kind, name): (u64, &str), textures: &[Arc<Tex>], f: impl FnOnce(&ID3D12GraphicsCommandList7)) -> bool {
        self.end();
        // SAFETY: the caller's.
        if !unsafe { self.begin() } {
            return false;
        }
        textures.iter().for_each(|t| self.tracker.visit(t, Range::whole(t)));
        if let Some(open) = &mut self.open
            && matches!(kind, clock::RAYS | clock::RR_SETUP | clock::UPSCALER)
        {
            open.tail = true;
        }
        self.mark(kind, || name.into());
        let list = self.list();
        self.tracker.emit(&list);
        if let Some(open) = &mut self.open {
            clock::parts(open);
        }
        f(&list);
        if let Some(open) = &mut self.open {
            clock::whole(open);
        }
        textures.iter().for_each(|t| self.tracker.after_visit(t, Range::whole(t)));
        self.tracker.memory();
        self.worked = true;
        self.end();
        true
    }

    /// The number of the list begun last ([`Open::name`]).
    pub(crate) fn last(&self) -> u64 {
        self.number
    }

    /// The engine's segment ended: what it said of textures is said anew.
    pub(crate) fn segment(&mut self) {
        self.end();
        self.tracker.segment();
        // (Between two segments a recorder keeps no texture alive.)
        self.bound.clear();
        self.program = None;
        self.object = 0;
    }

    /// The bits raised for a draw or dispatch, after the passes that want to be called were; and those before that.
    ///
    /// The graphics context keeps two sets, one for its draws and one for its dispatches: what is raised counts for both, and each takes its
    /// own away. A compute queue's context has the raised bits alone.
    unsafe fn raised(&mut self, pipe: Pipe) -> (u64, u64) {
        const SETS: [(usize, u64); 2] = [(at::DRAW_BITS, engine::DRAW_MASK), (at::DISPATCH_BITS, engine::DISPATCH_MASK)];
        let pending: u64 = ctx!(self, at::PENDING);
        let own = usize::from(pipe == Pipe::Compute);
        let before = if pipe == Pipe::Async {
            pending
        } else {
            SETS.iter().for_each(|&(place, mask)| self.put(place, ctx!(self, place, u64) | pending & mask));
            self.put(at::PENDING, 0u64);
            ctx!(self, SETS[own].0)
        };
        let callback: usize = ctx!(self, at::CALLBACK);
        if before & engine::CALL_BACK != 0 && callback != 0 {
            let status: usize = ctx!(self, at::STATUS);
            // SAFETY: the context's status word, which the engine changes with locked instructions too; its callback, as it calls it.
            unsafe {
                let status = &*(status as *const std::sync::atomic::AtomicU32);
                status.fetch_add(0x400_0000, Relaxed);
                std::mem::transmute::<usize, extern "system" fn(usize, u64, usize)>(callback)(self.ctx, before, ctx!(self, at::CALLBACK_DATA));
                status.fetch_sub(0x400_0000, Relaxed);
            }
        }
        // With what the callback raised.
        let more: u64 = ctx!(self, at::PENDING);
        self.put(at::PENDING, 0u64);
        if pipe == Pipe::Async {
            return (before | more, before);
        }
        let ((mine, _), (others, mask)) = (SETS[own], SETS[1 - own]);
        let bits = ctx!(self, mine, u64) | more;
        self.put(mine, 0u64);
        self.put(others, ctx!(self, others, u64) | more & mask);
        (bits, before)
    }

    /// Notes which tables a pipe's bits say are others now.
    fn note_tables(&mut self, pipe: usize, bits: u64) {
        for (i, t) in self.tables[pipe].iter_mut().enumerate() {
            t.dirty |= bits & engine::table_bits(i) != 0;
        }
    }

    /// The engine's barriers that wait in the context: what they say of our textures.
    ///
    /// # Safety
    /// See [`Self::begin`].
    pub(crate) unsafe fn barriers(&mut self) {
        // (What was written down came before any barrier that waits now.)
        let mut said = std::mem::take(&mut self.said);
        self.inbox.take(&mut said);
        // SAFETY: the caller's.
        unsafe { waiting(self.block, &mut said) };
        for s in said.drain(..) {
            if let Said::Texture { by, .. } | Said::Memory { by } = s {
                layouts::note(by, if let Said::Texture { layouts, .. } = s { layouts } else { [u32::MAX; 2] });
            }
            match s {
                Said::First { object, range, written } => self.first_use(object, range, written),
                Said::Texture { layouts, object, sub, by } => self.texture_barrier(layouts, object, sub, by),
                Said::Memory { by } => self.tracker.waits(by),
            }
        }
        self.said = said;
    }

    /// One texture barrier of the engine's: its layouts before and after, the texture, the part, which work waits for which.
    pub(crate) fn texture_barrier(&mut self, layouts: [u32; 2], object: usize, sub: [u32; 6], by: Scope) {
        const WRITTEN: u32 = 3;
        // (`D3D12_BARRIER_LAYOUT`: those nobody writes in, the queues' own among them, and the console's for a picture on the screen.)
        const READ: u32 = 1 << 1 | 1 << 5 | 1 << 6 | 1 << 7 | 1 << 9 | 1 << 11 | 1 << 19 | 1 << 21 | 1 << 22 | 1 << 25 | 1 << 27 | 1 << 28 | 1 << 31;
        let [before, after] = layouts;
        let read = |layout: u32| layout < 32 && READ >> layout & 1 != 0;
        // What a copy or shaders wrote, without a change of our layout to wait for it. (Reads need not wait for reads.)
        if if self.tracker.exact() { !(read(before) && read(after)) } else { matches!(before, WRITTEN | 8 | 10) } {
            self.tracker.waits(by);
        }
        if let Some(tex) = self.r.texture(object, after == WRITTEN) {
            // (Targets become ones when they are bound.)
            let target = matches!(after, 2 | 4);
            self.tracker.state(&tex, Range::of_barrier(sub, &tex), after == WRITTEN, self.open.is_some() && !target, by);
        }
    }

    /// The engine wants a texture in a state for the first time in its segment (`written`: shaders write it).
    pub(crate) fn first_use(&mut self, object: usize, range: [u16; 3], written: bool) {
        if let Some(tex) = self.r.texture(object, written) {
            self.tracker.state(&tex, Range::of_engine(range, &tex), written, self.open.is_some(), Scope::FIRST);
        }
    }

    /// Records a draw with the state in the context.
    ///
    /// # Safety
    /// See [`Self::begin`].
    pub(crate) unsafe fn draw(&mut self, work: Work) {
        // SAFETY: the caller's, all the way down.
        unsafe {
            if !self.begin() {
                return;
            }
            let (bits, before) = self.raised(Pipe::Graphics);
            if before & engine::SHARED != 0 {
                self.put(at::DISPATCH_BITS, ctx!(self, at::DISPATCH_BITS, u64) | engine::SHARED);
            }
            self.note_tables(0, bits);
            if bits & engine::TARGETS != 0 {
                self.targets_of = None;
            }
            self.put(at::WORKED, 1u8);
            self.barriers();
            let r = self.shared();
            let list = self.list_kept();
            let Some(made) = self.graphics_program(bits) else {
                r.counts.left_out.fetch_add(1, Relaxed);
                self.write_down(Pipe::Graphics, "LEFT OUT (no pipeline)", None, None, None);
                return;
            };
            if let Err(why) = self.bind_targets(&list) {
                r.why(&why);
                r.counts.left_out.fetch_add(1, Relaxed);
                self.write_down(Pipe::Graphics, "LEFT OUT (targets)", None, None, None);
                return;
            }
            let (made, quad) = made;
            let (kind, state) = (self.mark_draw(), self.state);
            let role = self.role();
            let mut fixed = self.fixed_state(&list, made, work);
            if role == Some(Role::MirrorSky) {
                self.flush();
            }
            if role == Some(Role::MirrorSky) && fixed.is_some() && self.light_mirror(&list) {
                fixed = self.bind_targets(&list).ok().and_then(|()| self.fixed_state(&list, made, work));
            }
            let Some(work) = fixed else {
                r.counts.left_out.fetch_add(1, Relaxed);
                self.write_down(Pipe::Graphics, "LEFT OUT (state)", None, None, None);
                return;
            };
            // (Mesh draws whose numbers the processor has may go to the card together, each with its own arguments: `POLKA_MESH_BATCH=1`.)
            let together = matches!(work, Work::Groups { .. }) && batch_on() && !listing::on() && !crash::on();
            self.touched.clear();
            self.deferring = together;
            let with = self.arguments(&list, Pipe::Graphics, made, quad);
            self.deferring = false;
            if !with {
                self.flush();
                r.counts.left_out.fetch_add(1, Relaxed);
                self.write_down(Pipe::Graphics, "LEFT OUT (arguments)", None, None, None);
                return;
            }
            if let Some(clock) = clock::running()
                && let Some(open) = &mut self.open
            {
                clock.counts(open);
            }
            if matches!(work, Work::Indirect { .. }) && self.program.as_ref().is_some_and(|(_, p)| p.windows) {
                self.tracker.memory();
            }
            if !self.tracker.quiet() {
                self.flush();
            }
            self.tracker.emit(&list);
            if !together {
                self.flush();
                self.materialize(&list);
            }
            let counted = if listing::on() { listing::count(&list) } else { None };
            let mut drawn = true;
            let began = slow::begins();
            match work {
                Work::Vertices { count, instances, first } => list.DrawInstanced(count, instances, first, 0),
                Work::Indices { count, instances, first, base } => list.DrawIndexedInstanced(count, instances, first, base, 0),
                Work::Groups { count } => {
                    // A measurement, never for play (`POLKA_PROBE_ONE_GROUP=1`): each mesh draw runs one group, so the clock shows what a draw
                    // costs by itself, apart from its groups. Either way the groups asked for are counted and said now and then.
                    static ONE: std::sync::OnceLock<Option<u32>> = std::sync::OnceLock::new();
                    static DRAWS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                    static GROUPS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                    let one = *ONE.get_or_init(|| std::env::var("POLKA_PROBE_ONE_GROUP").ok().and_then(|v| v.trim().parse().ok()).filter(|n| *n <= 1));
                    let groups = GROUPS.fetch_add(u64::from(count), Relaxed) + u64::from(count);
                    let draws = DRAWS.fetch_add(1, Relaxed) + 1;
                    if draws % 500_000 == 0 {
                        let (together, orders) = batched_so_far();
                        tracing::info!("PC renderer: mesh draws so far {draws}, their groups {groups}, {:.1} a draw; {together} went together in {orders} orders", groups as f64 / draws as f64);
                    }
                    let groups = one.map_or(count, |most| count.min(most));
                    if !together || !self.batched(made, groups) {
                        self.materialize(&list);
                        list.DispatchMesh(groups, 1, 1)
                    }
                }
                Work::Indirect { kind, address } => drawn = self.indirect(&list, kind, address),
            }
            slow::is_over(began, || format!("to draw with {} ({work:?})", made.past()));
            if let Some(n) = counted {
                listing::counted(&list, n);
            }
            if !drawn {
                return;
            }
            if listing::on() {
                let (what, from) = match work {
                    Work::Vertices { count, instances, first } => (format!("draw {count} x {instances} from {first}"), None),
                    Work::Indices { count, instances, first, base } => (format!("indexed {count} x {instances} from {first} base {base}"), None),
                    Work::Groups { count } => (format!("mesh {count}"), None),
                    Work::Indirect { kind, address } => (format!("{} at {address:#x}", ["draw", "indexed", "", "mesh"][kind]), Some((kind, address))),
                };
                self.write_down(Pipe::Graphics, &what, from, Some((made, quad)), counted);
            }
            if listing::watches() {
                self.tell_of_writes(Pipe::Graphics, made, &format!("{work:?}"));
            }
            self.worked = true;
            self.tally.draws += 1;
            let mesh = self.program.as_ref().is_some_and(|(_, p)| p.meshes());
            self.tally.meshes += u64::from(mesh);
            let masked = self.program.as_ref().is_some_and(|(_, p)| !p.is_whole(made));
            self.tally.quads += u64::from(masked);
            self.tally.quads_whole += u64::from(masked && quad == WHOLE);
            if let (Some(kind), Some(open)) = (kind, &mut self.open) {
                let pixel = self.program.as_ref().and_then(|(_, p)| p.hashes()[2]);
                open.drawn.add(kind, clock::Draw { masked, mesh, another: self.state != state, pixel });
            }
            if rr::on() || rr::cleaning() {
                self.tell_of_rays(Pipe::Graphics);
            }
            if role == Some(Role::MirrorColours) {
                self.note_mirror(&made.plan);
            }
        }
    }

    /// What an entry of a table of the last draw or dispatch says, by the table's place among the root's parameters.
    ///
    /// # Safety
    /// See [`Self::begin`]; nothing of the engine's ran since that draw.
    pub(super) unsafe fn says(&mut self, pipe: Pipe, slot: u8, entry: u32) -> Option<Says> {
        // SAFETY: the caller's.
        unsafe {
            let i = pipe.roots(self.ctx)?.table_at(slot)?;
            let record = self.cell(usize::from(pipe != Pipe::Graphics), i, entry).record;
            if record == 0 { None } else { self.r.views.read(record) }
        }
    }

    /// The bytes such an entry shows, whatever its kind: the title's address, and how many.
    ///
    /// # Safety
    /// As [`Self::says`].
    pub(super) unsafe fn bytes_said(&mut self, pipe: Pipe, slot: u8, entry: u32) -> Option<(u64, u64)> {
        // SAFETY: the caller's.
        unsafe {
            let i = pipe.roots(self.ctx)?.table_at(slot)?;
            let record = self.cell(usize::from(pipe != Pipe::Graphics), i, entry).record;
            if record == 0 { None } else { self.r.views.bytes_shown(record) }
        }
    }

    /// The structure for rays such an entry names (the card's address).
    ///
    /// # Safety
    /// As [`Self::says`].
    pub(super) unsafe fn structure_said(&mut self, pipe: Pipe, slot: u8, entry: u32) -> Option<u64> {
        // SAFETY: the caller's.
        unsafe {
            let i = pipe.roots(self.ctx)?.table_at(slot)?;
            self.structure_named(usize::from(pipe != Pipe::Graphics), i, entry)
        }
    }

    /// The programs of the last draw or dispatch: compute, vertex, pixel.
    pub(super) fn hashes(&self) -> [Option<u64>; 3] {
        self.program.as_ref().map_or([None; 3], |(_, p)| p.hashes())
    }

    /// The depth texture that is bound.
    pub(super) fn bound_depth(&self) -> Option<Arc<Tex>> {
        self.bound.iter().map(|b| &b.tex).find(|t| t.depth()).cloned()
    }

    /// The engine's context.
    pub(super) fn ctx(&self) -> usize {
        self.ctx
    }

    /// Records a dispatch with the state in the context; `indirect`: the card reads the numbers of groups at a title address.
    ///
    /// # Safety
    /// See [`Self::begin`].
    pub(crate) unsafe fn dispatch(&mut self, groups: [u32; 3], indirect: Option<u64>) {
        // SAFETY: the caller's, all the way down.
        unsafe {
            if !self.begin() {
                return;
            }
            let pipe = if self.compute_queue { Pipe::Async } else { Pipe::Compute };
            let (bits, before) = self.raised(pipe);
            if pipe == Pipe::Compute && before & engine::SHARED != 0 {
                self.put(at::DRAW_BITS, ctx!(self, at::DRAW_BITS, u64) | engine::SHARED);
            }
            self.note_tables(1, bits);
            self.put(at::WORKED, 1u8);
            self.barriers();
            let r = self.shared();
            let program: usize = ctx!(self, at::PROGRAM);
            // (A program whose pipeline the engine has not made yet has another number there.)
            let object = if program == 0 || get::<u64>(program + 0x50) & 0x300_0000_0000_0000 == 0x200_0000_0000_0000 { 0 } else { get::<usize>(program + 0x120) };
            let made = self.program_of(object).and_then(|p| r.programs.ready(p, false));
            let Some(made) = made else {
                r.counts.left_out.fetch_add(1, Relaxed);
                self.give(|g| g.dispatch(object as u64, Went::NoPipeline, false));
                self.write_down(pipe, "LEFT OUT (no pipeline)", None, None, None);
                return;
            };
            let list = self.list();
            if clock::running().is_some() || crash::on() {
                let program = self.program.as_ref().map(|(_, p)| p.clone());
                self.mark(object as u64, || program.as_ref().map(|p| p.names()).unwrap_or_default());
            }
            if !self.arguments(&list, pipe, made, 0) {
                r.counts.left_out.fetch_add(1, Relaxed);
                self.give(|g| g.dispatch(object as u64, Went::NoArguments, false));
                self.write_down(pipe, "LEFT OUT (arguments)", None, None, None);
                return;
            }
            self.tracker.emit(&list);
            let role = self.role();
            if role == Some(Role::Misses) && self.misses_nothing(pipe) {
                self.reflect_nothing(&list, pipe);
                self.worked = true;
                r.counts.left_out.fetch_add(1, Relaxed);
                self.give(|g| g.dispatch(object as u64, Went::NoRays, false));
                self.write_down(pipe, "LEFT OUT (no rays)", None, None, None);
                return;
            }
            let mut ours = false;
            if rr::on()
                && let Some(hash) = self.program.as_ref().and_then(|(_, p)| p.hashes()[0])
            {
                match raw::instead(&r.device, hash, made.signature.as_ref()) {
                    None => {}
                    Some(raw::Instead::Program(state)) => {
                        list.SetPipelineState(&state);
                        self.state = 0;
                        ours = true;
                    }
                    Some(raw::Instead::Nothing) => {
                        self.worked = true;
                        self.give(|g| g.dispatch(object as u64, Went::Steadied, false));
                        self.write_down(pipe, "LEFT OUT (Ray Reconstruction steadies it)", None, None, None);
                        return;
                    }
                }
            }
            if !ours && super::alternate::leaves_out(self.hashes()[0]) {
                self.worked = true;
                self.give(|g| g.dispatch(object as u64, Went::Rested, false));
                self.write_down(pipe, "LEFT OUT (it runs every other frame)", None, None, None);
                return;
            }
            // A measurement, never for play (`POLKA_PROBE_OLD_PYRAMID=1`): the pyramid of depths the engine makes of its first depth pass is not
            // made, so what it leaves out of the main pass is judged by the pyramid of the whole depth of the frame before, as its first depth pass
            // is already. Things that come into sight are a frame late with it. It says how much a pyramid of all that hides would save.
            if !ours && old_pyramid() {
                let leave = match self.hashes()[0] {
                    Some(0x4268_3eeb_ec08_1520) => {
                        self.old_pyramid = true;
                        true
                    }
                    Some(0x8284_9f7a_6142_08eb) => self.old_pyramid,
                    Some(0x9afd_549c_4f53_0901) => std::mem::take(&mut self.old_pyramid),
                    _ => {
                        self.old_pyramid = false;
                        false
                    }
                };
                if leave {
                    self.worked = true;
                    self.give(|g| g.dispatch(object as u64, Went::Rested, false));
                    self.write_down(pipe, "LEFT OUT (a measurement: the pyramid of the frame before stays)", None, None, None);
                    return;
                }
            }
            if super::pt::requested() && pipe == Pipe::Compute
                && self.hashes()[0] == Some(0xf22a_76fc_b967_ee59)
            {
                self.pt_records(&list, made);
            }
            if tryout::on() && pipe == Pipe::Compute {
                self.try_out(&list, made, groups, indirect);
            }
            let began = slow::begins();
            let trace = super::pt::requested() && matches!(self.hashes()[0], Some(0xa1b2_0bc4_7e3c_9597 | 0x191e_caed_66ee_a3b1));
            let replaced = trace && self.sun_pass(&list, made, pipe, indirect, false);
            if !replaced {
                match indirect {
                    None => list.Dispatch(groups[0], groups[1], groups[2]),
                    Some(address) => {
                        if !self.indirect(&list, 2, address) {
                            self.give(|g| g.dispatch(object as u64, Went::Nowhere, false));
                            return;
                        }
                    }
                }
                // Count a successful dispatch once, before any extra work for lighting.
                if let Some(open) = &mut self.open
                    && open.marks.last() == Some(&(object as u64))
                {
                    open.drawn.sent(groups, indirect.is_some(), ours);
                }
                if trace { self.sun_pass(&list, made, pipe, indirect, true); }
                if self.gi_scene.is_some() && pipe == Pipe::Compute {
                    self.gi_after(&list, made, indirect);
                }
            } else {
                self.tally.indirect += 1;
            }
            self.give(|g| g.dispatch(object as u64, if indirect.is_some() { Went::Indirect } else { Went::Plain }, ours));
            slow::is_over(began, || format!("to dispatch {} ({pipe:?}, {indirect:x?})", made.past()));
            // Count recorded work only: the no-rays and RR paths can omit a dispatch.
            if super::pt::requested() && !replaced
                && let Some(hash) = self.hashes()[0]
                && let Some(sample) = super::pt::observe(hash, pipe == Pipe::Async, groups, indirect)
            {
                self.pt_census(hash, sample, pipe, &made.plan, groups, indirect);
            }
            if listing::on() {
                let what = indirect.map_or_else(|| format!("dispatch {} {} {}", groups[0], groups[1], groups[2]), |a| format!("dispatch at {a:#x}"));
                self.write_down(pipe, &what, indirect.map(|a| (2, a)), Some((made, 0)), None);
            }
            if listing::watches() {
                self.tell_of_writes(pipe, made, &format!("{groups:?} {indirect:x?}"));
            }
            self.worked = true;
            self.tally.dispatches += 1;
            if self.program.as_ref().is_some_and(|(_, p)| p.hair) {
                self.note_hair(pipe);
            }
            if rr::on() || rr::cleaning() {
                self.tell_of_rays(pipe);
            }
            if let Some(role) = role {
                self.follow(&list, pipe, &made.plan, role);
            }
            if rr::on() || rr::cleaning() {
                self.even_out(pipe);
                self.own_rays(pipe);
            }
        }
    }

    /// Has a program tried out in the place of the one that is to be dispatched, if one waits for that ([`tryout`]).
    ///
    /// # Safety
    /// As [`Self::dispatch`]; everything the dispatch needs is set in the list.
    unsafe fn try_out(&mut self, list: &ID3D12GraphicsCommandList7, made: &Made, groups: [u32; 3], indirect: Option<u64>) {
        // SAFETY: the caller's.
        unsafe {
            let Some(hash) = self.program.as_ref().and_then(|(_, p)| p.hashes()[0]) else { return };
            let (Some(due), Some(own)) = (tryout::due(hash, made.signature.as_ref()), made.state()) else { return };
            let (mut things, left_out) = self.things_of(&made.plan, due.looks());
            due.leaves_out(left_out);
            let r = self.shared();
            let args = indirect.map(|a| r.space.title_address(a)).and_then(|a| Some((a, r.space.place(a)?)));
            if let (Some((address, (resource, at))), true) = (args, due.looks()) {
                things.push(tryout::Thing { label: "groups".into(), written: false, what: tryout::What::Bytes { resource: resource.clone(), at, len: 12, address } });
            }
            let of = &self.sets[1];
            let words = of.blocks.iter().zip(&of.words).filter(|(b, _)| b.0 != NONE).map(|(b, w)| format!("{:x?}", &w[..b.1 as usize])).collect::<Vec<_>>().join(" ");
            let dispatch = || match args {
                None => list.Dispatch(groups[0], groups[1], groups[2]),
                Some((_, (buffer, at))) => list.ExecuteIndirect(&r.signatures[2], 1, buffer, at, None, 0),
            };
            due.run(&r.device, list, &own, things, indirect.is_none().then_some(groups), words, dispatch);
        }
    }

    /// What a dispatch's program may write, and with `all` what it reads, as far as its tables and root views say.
    /// Behind them: what it writes that is not among them, and why.
    unsafe fn things_of(&mut self, plan: &Arc<Plan>, all: bool) -> (Vec<tryout::Thing>, Vec<String>) {
        use tryout::{Thing, What};
        // SAFETY: the caller's.
        unsafe {
            let pipe = Pipe::Compute;
            let Some(roots) = pipe.roots(self.ctx) else { return (Vec::new(), vec!["all: no roots".into()]) };
            let (_, _, shader, unordered) = pipe.values();
            let r = self.shared();
            let bytes = |address: u64, len: u64| {
                let (resource, at) = r.space.place(address)?;
                Some(What::Bytes { resource: resource.clone(), at, len: len.min(r.space.room(address)), address })
            };
            let mut views = Vec::new();
            for stage in &plan.stages {
                views.extend(stage.cbvs.iter().map(|v| ("b", v.slot, v.entry)));
                views.extend(stage.raw_srvs.iter().map(|v| ("r", v.slot, v.entry)));
                views.extend(stage.srvs.iter().flat_map(|run| &run.views).map(|(_, v)| ("t", v.slot, v.entry)));
                views.extend(stage.uavs.iter().flat_map(|run| &run.views).map(|(_, v)| ("u", v.slot, v.entry)));
            }
            views.extend(plan.slot_entries.iter().map(|&(slot, entry)| ("n", slot, entry)));
            let mut things: Vec<Thing> = Vec::new();
            let mut left_out: Vec<String> = Vec::new();
            let mut seen = Vec::new();
            for (letter, slot, entry) in views {
                let Some(i) = roots.table_at(slot) else {
                    left_out.push(format!("{letter}{slot}.{entry}: no table"));
                    continue;
                };
                let record = self.cell(1, i, entry).record;
                let mut label = format!("{letter}{slot}.{entry}");
                let mut written = letter == "u" || letter == "n" && matches!(r.views.read(record), Some(Says::Unordered { .. } | Says::Placed { unordered: true, .. }));
                let what = match r.views.bytes_shown(record) {
                    Some((address, len)) => {
                        if len == 0 || seen.contains(&(address, len, written)) {
                            continue;
                        }
                        seen.push((address, len, written));
                        bytes(address, len)
                    }
                    None => {
                        let slot = self.slot_of(1, i, entry);
                        let Some((tex, mut resource)) = r.texture_of_record(record).map(|t| (Some(t.clone()), t.resource.clone())).or_else(|| r.views.texture_shown(slot)) else {
                            if written {
                                left_out.push(format!("{label}: {}", r.of_record(record)));
                            }
                            continue;
                        };
                        let mut now = match &tex {
                            Some(t) => self.tracker.now(t),
                            None => {
                                let d = resource.GetDesc();
                                let layers = if d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D { 1 } else { d.DepthOrArraySize.into() };
                                vec![layouts::Layout::Home; usize::from(d.MipLevels) * layers]
                            }
                        };
                        if let Some(t) = &tex {
                            label.push_str(&format!("=tex{}", t.id));
                            if t.title.samples > 1 {
                                if written {
                                    left_out.push(format!("{label}: {} samples", t.title.samples));
                                }
                                continue;
                            }
                            if letter == "n" && now.contains(&layouts::Layout::Written) {
                                written = true;
                            }
                            // (What shaders write of a depth texture is its twins', one for each plane.)
                            if let (Some(twin), true) = (&t.twins()[0], now.contains(&layouts::Layout::Written)) {
                                let of_mask = now.split_off(now.len() / t.planes as usize);
                                resource = twin.clone();
                                if let Some(mask) = &t.twins()[1]
                                    && (written || all)
                                    && !seen.contains(&(mask.as_raw() as u64, 0, written))
                                {
                                    seen.push((mask.as_raw() as u64, 0, written));
                                    things.push(Thing { label: format!("{label} mask"), written, what: What::Texture { resource: mask.clone(), now: of_mask } });
                                }
                            }
                        }
                        let key = (resource.as_raw() as u64, 0, written);
                        if seen.contains(&key) {
                            if written {
                                left_out.push(format!("{label}: another view of it is compared"));
                            }
                            continue;
                        }
                        seen.push(key);
                        Some(What::Texture { resource, now })
                    }
                };
                match what {
                    Some(what) if written || all => things.push(Thing { label, written, what }),
                    None if written => left_out.push(format!("{label}: no memory")),
                    _ => (),
                }
            }
            for stage in &plan.stages {
                for (letter, views, (first, count), values, written) in [("T", &stage.root_srvs, roots.shader, shader, false), ("U", &stage.root_uavs, roots.unordered, unordered, true)] {
                    for v in views {
                        let i = v.slot.wrapping_sub(first);
                        let address = if i < count { r.space.title_address(ctx!(self, values + 8 * usize::from(i))) } else { 0 };
                        if address != 0
                            && (written || all)
                            && let Some(what) = bytes(address, 1 << 18)
                        {
                            things.push(Thing { label: format!("{letter}{}", v.slot), written, what });
                        }
                    }
                }
            }
            (things, left_out)
        }
    }

    /// The work of a draw begins: into these targets, and by these programs if that is asked for. The kind it is of, while the clock runs.
    fn mark_draw(&mut self) -> Option<u64> {
        if crash::on() {
            let names = self.program.as_ref().map(|(_, p)| p.names()).unwrap_or_default();
            self.crumb(|| format!("draw {names}"));
        }
        if let Some(clock) = clock::running()
            && let Some(open) = &mut self.open
        {
            let mut kind = DefaultHasher::new();
            let by_program = clock::by_program();
            (self.targets_of, by_program.then_some(self.object)).hash(&mut kind);
            let (bound, program) = (&self.bound, &self.program);
            let kind = kind.finish() | 1 << 63;
            clock.mark(open, kind, || {
                let to: Vec<String> = bound.iter().map(|b| b.says()).collect();
                let names = program.as_ref().filter(|_| by_program).map(|(_, p)| p.names()).unwrap_or_default();
                format!("draws {names} to [{}]", to.join(" "))
            });
            return Some(kind);
        }
        None
    }

    unsafe fn indirect(&mut self, list: &ID3D12GraphicsCommandList7, kind: usize, address: u64) -> bool {
        let r = self.shared();
        let address = r.space.title_address(address);
        self.reach("arguments of the card's", address, 20);
        let Some((buffer, at)) = r.space.place(address) else {
            r.why("arguments of the card's outside the space");
            return false;
        };
        r.space.given(2, address, 20);
        // A measurement, never for play (`POLKA_PROBE_NO_INDIRECT=1`): the draws whose numbers the card holds are left out, so the clock
        // shows their share. They are counted either way and said now and then.
        static NONE_OF_THEM: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        static COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let count = COUNT.fetch_add(1, Relaxed) + 1;
        if count % 1_000_000 == 0 {
            tracing::info!("PC renderer: draws with the card's own numbers so far {count} (kind {kind} the last)");
        }
        if *NONE_OF_THEM.get_or_init(|| std::env::var("POLKA_PROBE_NO_INDIRECT").is_ok_and(|v| v.trim() == "1")) {
            return true;
        }
        // A measurement, never for play (`POLKA_PROBE_ONE_GROUP=1`): a mesh draw whose numbers the card holds runs one group, whatever they say, so
        // the clock shows what such a draw costs by itself. The picture is wrong with it.
        // (`POLKA_PROBE_ONE_GROUP=0`: no group at all, so only what is set for the draw is left.)
        static ONE: std::sync::OnceLock<Option<u32>> = std::sync::OnceLock::new();
        let one = *ONE.get_or_init(|| std::env::var("POLKA_PROBE_ONE_GROUP").ok().and_then(|v| v.trim().parse().ok()).filter(|n| *n <= 1));
        if let (3, Some(groups)) = (kind, one) {
            // SAFETY: the caller's list, with a mesh program's pipeline.
            unsafe { list.DispatchMesh(groups, 1, 1) };
            self.tally.indirect += 1;
            return true;
        }
        // SAFETY: a live buffer, a signature of ours; the caller's list.
        unsafe { list.ExecuteIndirect(&r.signatures[kind], 1, buffer, at, None, 0) };
        self.tally.indirect += 1;
        true
    }

    /// Sees to it that memory stands behind bytes named by an address alone.
    fn reach(&self, who: &'static str, address: u64, len: u64) {
        if address != 0 && !self.r.space.backed(address, len) {
            if let Err(why) = self.r.space.show(address, len, Wants::Always(who)) {
                self.r.why_of(&format!("an address without memory: {}", why.split(" at ").next().unwrap_or(&why)), || why.clone());
            }
        }
    }

    /// The program of an API object.
    /// Writes a call down, if the frame is ([`listing`]): just behind the call.
    ///
    /// # Safety
    /// As [`Self::draw`].
    unsafe fn write_down(&mut self, pipe: Pipe, call: &str, from: Option<(usize, u64)>, made: Option<(&Made, u32)>, counted: Option<u32>) {
        if !listing::on() {
            return;
        }
        let r = self.shared();
        let list = self.list();
        let mut what = format!(
            "{} {:x} {} {call}",
            match pipe {
                Pipe::Graphics => "G",
                Pipe::Compute => "C",
                Pipe::Async => "A",
            },
            self.ctx,
            self.program.as_ref().map_or_else(|| "?".to_owned(), |(_, p)| p.names()),
        );
        if pipe == Pipe::Graphics {
            let to: Vec<String> = self.bound.iter().map(|b| b.says()).collect();
            what.push_str(&format!(" TO [{}]", to.join(" ")));
        }
        // SAFETY: the caller's.
        unsafe {
            if let (Some((made, quad)), Some(roots)) = (made, pipe.roots(self.ctx)) {
                if pipe == Pipe::Graphics && quad != 0xf {
                    what.push_str(&format!(" QUAD {quad:x}"));
                }
                let n = usize::from(pipe != Pipe::Graphics);
                let (_, _, shader, unordered) = pipe.values();
                let plan = made.plan.clone();
                let looked = self.program.as_ref().is_some_and(|(_, p)| listing::wanted(&p.names()));
                let mut bytes = String::new();
                if looked {
                    for stage in &plan.stages {
                        let views = [("t", &stage.srvs), ("u", &stage.uavs)];
                        let views = views.iter().flat_map(|(l, runs)| runs.iter().flat_map(|run| &run.views).map(move |(_, v)| (*l, v.slot, v.entry)));
                        let plain = stage.cbvs.iter().map(|v| ("b", v.slot, v.entry)).chain(stage.raw_srvs.iter().map(|v| ("r", v.slot, v.entry)));
                        for (letter, slot, entry) in plain.chain(views) {
                            let Some(i) = roots.table_at(slot) else { continue };
                            let record = self.cell(n, i, entry).record;
                            if let Some((address, len)) = r.views.bytes_shown(record) {
                                bytes.push_str(&format!("{letter}{slot}.{entry} at {address:#x}, {len:#x} bytes\n"));
                                bytes.push_str(&r.bytes_at(address, len));
                            }
                        }
                        for (letter, all, (first, count), values) in [("T", &stage.root_srvs, roots.shader, shader), ("U", &stage.root_uavs, roots.unordered, unordered)] {
                            for v in all {
                                let i = v.slot.wrapping_sub(first);
                                let address = if i < count { r.space.title_address(ctx!(self, values + 8 * usize::from(i))) } else { 0 };
                                bytes.push_str(&format!("{letter}{} at {address:#x}\n", v.slot));
                                bytes.push_str(&r.bytes_at(address, LOOKED));
                            }
                        }
                    }
                }
                for stage in &plan.stages {
                    for v in &stage.cbvs {
                        what.push_str(&format!(" b{}.{}={}", v.slot, v.entry, self.of_entry(n, &roots, v.slot, v.entry)));
                    }
                    for v in &stage.raw_srvs {
                        what.push_str(&format!(" r{}.{}={}", v.slot, v.entry, self.of_entry(n, &roots, v.slot, v.entry)));
                    }
                    for (letter, runs) in [("t", &stage.srvs), ("u", &stage.uavs)] {
                        for (_, v) in runs.iter().flat_map(|run| &run.views) {
                            what.push_str(&format!(" {letter}{}.{}={}", v.slot, v.entry, self.of_entry(n, &roots, v.slot, v.entry)));
                        }
                    }
                    for (letter, all, (first, count), values) in [("T", &stage.root_srvs, roots.shader, shader), ("U", &stage.root_uavs, roots.unordered, unordered)] {
                        for v in all {
                            let i = v.slot.wrapping_sub(first);
                            let address = if i < count { r.space.title_address(ctx!(self, values + 8 * usize::from(i))) } else { 0 };
                            what.push_str(&format!(" {letter}{}={address:#x}", v.slot));
                        }
                    }
                    for s in &stage.structures {
                        let at = roots.table_at(s.slot).and_then(|i| self.structure_named(n, i, s.entry)).unwrap_or(0);
                        what.push_str(&format!(" S{}.{}={at:#x}", s.slot, s.entry));
                    }
                }
                // (What a program takes by its number alone, which hand-written ones do: whether it reads or writes there only it knows.)
                for &(slot, entry) in &plan.slot_entries {
                    what.push_str(&format!(" n{slot}.{entry}={}", self.of_entry(n, &roots, slot, entry)));
                }
                if looked {
                    let from: Vec<String> = super::hooks::base().map(engine::callers).unwrap_or_default().iter().map(|at| format!("+{at:x}")).collect();
                    listing::look(&format!("{}.{} {what}\ncalled from {}", self.number, self.calls, from.join(" < ")), &bytes);
                    // Its buffers whole, as they are behind it.
                    let names: String = self.program.as_ref().map(|(_, p)| p.names()).unwrap_or_default().split_whitespace().collect::<Vec<_>>().join("+");
                    for stage in &plan.stages {
                        for (letter, runs) in [("t", &stage.srvs), ("u", &stage.uavs)] {
                            for (_, v) in runs.iter().flat_map(|run| &run.views) {
                                let Some(i) = roots.table_at(v.slot) else { continue };
                                let record = self.cell(n, i, v.entry).record;
                                if let Some((address, len)) = r.views.bytes_shown(record)
                                    && let Some((buffer, at)) = r.space.place(address)
                                {
                                    listing::keep(&list, &r.device, format!("-{names}-{letter}{}.{}.buf", v.slot, v.entry), buffer, at, len);
                                }
                            }
                        }
                    }
                }
            }
            let place = from.and_then(|(kind, address)| r.space.place(r.space.title_address(address)).map(|(b, at)| (kind, b, at)));
            listing::say(self.number, self.calls, what, &list, place, counted);
        }
        self.calls += 1;
    }

    /// Writes down what is neither a draw nor a dispatch.
    fn note(&mut self, what: impl FnOnce() -> String) {
        if listing::on() {
            let list = self.list();
            // SAFETY: the list that is open.
            unsafe { listing::say(self.number, self.calls, format!("- {:x} {}", self.ctx, what()), &list, None, None) };
            self.calls += 1;
        }
    }

    /// Has it logged when the call just recorded writes a texture somebody watches ([`listing::watches`]), or names one by its number alone.
    ///
    /// # Safety
    /// As [`Self::draw`].
    unsafe fn tell_of_writes(&mut self, pipe: Pipe, made: &Made, call: &str) {
        let mut all: Vec<(u32, String)> = Vec::new();
        if pipe == Pipe::Graphics {
            all.extend(self.bound.iter().map(|b| (b.tex.id, "drawn into".to_owned())));
        }
        // SAFETY: the caller's.
        unsafe {
            let Some(roots) = pipe.roots(self.ctx) else { return };
            let n = usize::from(pipe != Pipe::Graphics);
            let plan = made.plan.clone();
            let views = plan.stages.iter().flat_map(|s| &s.uavs).flat_map(|run| &run.views).map(|(_, v)| (v.slot, v.entry, "u"));
            for (slot, entry, how) in views.chain(plan.slot_entries.iter().map(|&(slot, entry)| (slot, entry, "n"))) {
                let says = self.of_entry(n, &roots, slot, entry);
                let number = says.strip_prefix("tex").and_then(|t| t.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok());
                all.extend(number.map(|id| (id, format!("{how}{slot}.{entry}"))));
            }
        }
        let names = || self.program.as_ref().map_or_else(|| "?".to_owned(), |(_, p)| p.names());
        for (id, how) in all.iter().filter(|(id, _)| listing::watched(*id)) {
            tracing::info!("PC renderer: watched: tex{id} {how} in frame {} by {} {call} (list {})", self.r.space.frames(), names(), self.number);
        }
    }

    /// What an entry of a table shows, for people.
    unsafe fn of_entry(&mut self, n: usize, roots: &Roots, slot: u8, entry: u32) -> String {
        let Some(i) = roots.table_at(slot) else { return "no table".into() };
        // SAFETY: the caller's: the record is the engine's, bound now.
        unsafe {
            let c = self.cell(n, i, entry);
            let mut says = self.r.of_record(c.record);
            // (What our slot really shows, where that is not what the record says.)
            if let Some(shown) = self.r.views.shown(c.slot)
                && !says.starts_with(&shown)
            {
                says.push_str(&format!("~{shown}"));
            }
            says
        }
    }

    /// The program of an object of the engine's API. The recorder holds it until the next one is asked for or the segment ends; nobody keeps what
    /// this gives longer than that (another count of it would be another line the threads fight over, see [`Self::shared`]).
    fn program_of<'a>(&mut self, object: usize) -> Option<&'a Program> {
        // SAFETY: as said: `self.program` holds it meanwhile.
        let of = |p: &Arc<Program>| unsafe { &*Arc::as_ptr(p) };
        if object == 0 {
            self.r.counts.not_made.fetch_add(1, Relaxed);
            return None;
        }
        if let Some((o, p)) = &self.program
            && *o == object
        {
            return Some(of(p));
        }
        match self.r.programs.of(object) {
            Some(p) => {
                let (_, p) = self.program.insert((object, p));
                Some(of(p))
            }
            None => {
                self.r.why("a pipeline object nobody described");
                None
            }
        }
    }

    /// The pipeline of the next draw, and its quad mask. (For how long: see [`Self::program_of`].)
    unsafe fn graphics_program<'a>(&mut self, bits: u64) -> Option<(&'a Made, u32)> {
        // SAFETY: the caller's.
        unsafe {
            let r = self.shared();
            let object = r.engine.graphics_pipeline(self.ctx, bits, self.object);
            self.object = object;
            if object == 0 {
                self.program_of(0)?;
            }
            if ctx!(self, at::PIPELINE_WAIT, u8) == 1 {
                // The engine waits here for its own thread that makes the object.
                while get::<i8>(object + 0x1d) >= 0 && ctx!(self, at::PIPELINE_WAIT, u8) != 0 {
                    std::thread::yield_now();
                }
            }
            let p = self.program_of(get::<usize>(object + 0x38))?;
            let quad = engine::quad_pixels(ctx!(self, at::QUAD_MASK), p.samples, p.sample_mask);
            if quad == Some(0) {
                r.counts.masked.fetch_add(1, Relaxed);
                return None;
            }
            let made = r.programs.ready(p, quad.is_some())?;
            Some((made, quad.unwrap_or(WHOLE)))
        }
    }

    /// Binds the context's targets, in their layouts.
    pub(crate) unsafe fn bind_targets(&mut self, list: &ID3D12GraphicsCommandList7) -> Result<(), String> {
        let r = self.shared();
        let count = ctx!(self, at::TARGET_COUNT, u32).min(8);
        let mut views = [0usize; 9];
        let mut colours = 0;
        for (i, v) in views.iter_mut().enumerate().take(count as usize) {
            *v = ctx!(self, at::TARGETS + 8 * i);
            if *v == 0 {
                break;
            }
            colours += 1;
        }
        views[8] = ctx!(self, at::DEPTH);
        if self.targets_of != Some((views, colours)) {
            self.flush();
            self.targets_of = None;
            self.targets.room();
            self.bound.clear();
            let mut handles = [D3D12_CPU_DESCRIPTOR_HANDLE::default(); 8];
            let mut formats = [0; 8];
            for (i, h) in handles.iter_mut().enumerate().take(colours as usize) {
                // SAFETY: a target view the engine has bound.
                let (tex, t) = unsafe { self.targets.get(&r.textures, views[i], false) }?;
                *h = t.at;
                formats[i] = t.format();
                if colours == 1 {
                    super::laid::drawn_into(&tex.title);
                }
                self.bound.extend(t.with(&tex));
            }
            let depth = match views[8] {
                0 => None,
                v => {
                    // SAFETY: as above.
                    let (tex, t) = unsafe { self.targets.get(&r.textures, v, true) }?;
                    self.bound.extend(t.with(&tex));
                    Some(t.at)
                }
            };
            // SAFETY: descriptors of our own heaps, read during the call.
            unsafe {
                list.OMSetRenderTargets(colours, (colours != 0).then_some(handles.as_ptr()), false, depth.as_ref().map(std::ptr::from_ref));
            }
            self.targets_of = Some((views, colours));
            if rr::on() {
                rr::targets(&formats[..colours as usize], &self.bound, r.space.frames());
            }
        }
        self.tracker.bind(&self.bound);
        Ok(())
    }

    /// The viewport, scissor, factors, vertex and index buffers and the topology of a draw; the draw as the card has to make it.
    unsafe fn fixed_state(&mut self, list: &ID3D12GraphicsCommandList7, made: &Made, work: Work) -> Option<Work> {
        let r = self.shared();
        // SAFETY: the caller's; plain settings on a list of ours, with values on our stack.
        unsafe {
            let viewport: [u32; 6] = ctx!(self, at::VIEWPORT);
            if self.fixed.viewport != Some(viewport) {
                self.flush();
                self.fixed.viewport = Some(viewport);
                let [x, y, w, h, from, to] = viewport.map(f32::from_bits);
                list.RSSetViewports(&[D3D12_VIEWPORT { TopLeftX: x, TopLeftY: y, Width: w, Height: h, MinDepth: from, MaxDepth: to }]);
            }
            let [x, y, w, h, ..] = viewport.map(f32::from_bits);
            let scissor = engine::scissor(ctx!(self, at::SCISSOR), [x, y, w, h]);
            // A measurement, never for play (`POLKA_PROBE_NO_PIXELS=1`): every draw of the title's keeps its geometry and fills one pixel, so
            // the clock shows what the triangles cost apart from what the pixels do. The picture is wrong with it.
            static NO_PIXELS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
            let scissor = if *NO_PIXELS.get_or_init(|| std::env::var("POLKA_PROBE_NO_PIXELS").is_ok_and(|v| v.trim() == "1")) { [0, 0, 1, 1] } else { scissor };
            if self.fixed.scissor != Some(scissor) {
                self.flush();
                self.fixed.scissor = Some(scissor);
                let [left, top, right, bottom] = scissor;
                list.RSSetScissorRects(&[RECT { left, top, right, bottom }]);
            }
            let blend: [u32; 4] = ctx!(self, at::BLEND_FACTOR);
            if self.fixed.blend != Some(blend) {
                self.flush();
                self.fixed.blend = Some(blend);
                list.OMSetBlendFactor(Some(&blend.map(f32::from_bits)));
            }
            let stencil: u32 = ctx!(self, at::STENCIL);
            if self.fixed.stencil != Some(stencil) {
                self.flush();
                self.fixed.stencil = Some(stencil);
                list.OMSetStencilRef(stencil & 0xff);
            }
            let bounds = r.engine.depth_bounds(self.ctx).map(f32::to_bits);
            if self.fixed.bounds != Some(bounds) {
                self.flush();
                self.fixed.bounds = Some(bounds);
                list.OMSetDepthBounds(f32::from_bits(bounds[0]), f32::from_bits(bounds[1]));
            }
            if let Work::Groups { .. } | Work::Indirect { kind: 3, .. } = work {
                return Some(work);
            }
            self.vertex_buffers(list);
            let topology: u8 = ctx!(self, at::TOPOLOGY);
            let (card, work) = match (topology, work) {
                (engine::RECTANGLES, w) => (4, rectangles(made.rectangles, w).or_else(|| why(&r, "rectangles drawn in a way we cannot"))?),
                (engine::FAN | engine::QUADS, Work::Vertices { count, instances, first }) => {
                    let (object, count) =
                        if topology == engine::FAN { (r.engine.fan_indices, (count * 3).saturating_sub(6)) } else { (r.engine.quad_indices, count * 6 / 4) };
                    self.index_buffer(list, get::<usize>(object));
                    (4, Work::Indices { count, instances, first: 0, base: first as i32 })
                }
                (engine::FAN | engine::QUADS, _) => why(&r, "fans or quads with indices of their own")?,
                (1..=5, w) => (i32::from(topology), w),
                _ => why(&r, &format!("topology {topology}"))?,
            };
            if self.fixed.topology != Some(card) {
                self.fixed.topology = Some(card);
                list.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY(card));
            }
            if matches!(work, Work::Indices { .. } | Work::Indirect { kind: 1, .. }) && !matches!(topology, engine::FAN | engine::QUADS) {
                self.index_buffer(list, ctx!(self, at::INDEX));
            }
            Some(work)
        }
    }

    unsafe fn index_buffer(&mut self, list: &ID3D12GraphicsCommandList7, object: usize) {
        // SAFETY: the caller's: an index buffer object of the engine's, or none.
        unsafe {
            let set = if object == 0 {
                (0, 0, false)
            } else {
                let (address, count, stride) = (get::<u64>(object + 0x38), get::<u32>(object + 8), u32::from(get::<u16>(object + 0xc)) & 0xfff);
                let address = self.r.space.title_address(address);
                self.reach("indices", address, u64::from(count) * u64::from(stride));
                (self.r.space.va(address), count * stride, stride == 4)
            };
            if self.fixed.index != Some(set) {
                self.fixed.index = Some(set);
                let view = D3D12_INDEX_BUFFER_VIEW {
                    BufferLocation: set.0,
                    SizeInBytes: set.1,
                    Format: if set.2 { DXGI_FORMAT_R32_UINT } else { DXGI_FORMAT_R16_UINT },
                };
                list.IASetIndexBuffer((set.0 != 0).then_some(&raw const view));
            }
        }
    }

    unsafe fn vertex_buffers(&mut self, list: &ID3D12GraphicsCommandList7) {
        let count = ctx!(self, at::VERTEX_COUNT, u32).min(16) as usize;
        let mut views = [D3D12_VERTEX_BUFFER_VIEW::default(); 16];
        let mut n = 0;
        for i in 0..count {
            let object: usize = ctx!(self, at::VERTEX + 8 * i);
            // (Places with nothing in them are left out and the rest moves up, as the engine does it.)
            if object == 0 {
                continue;
            }
            let place: u64 = ctx!(self, at::VERTEX_PLACE + 8 * i);
            let (offset, step) = (place >> 32, place as u32);
            // SAFETY: the caller's: a vertex buffer object of the engine's.
            let (address, elements, stride) =
                unsafe { (get::<u64>(object + 0x38), get::<u32>(object + 8), u32::from(get::<u16>(object + 0xc)) & 0xfff) };
            let bytes = u64::from(stride) * u64::from(elements);
            let address = self.r.space.title_address(address) + offset;
            self.reach("vertices", address, bytes.saturating_sub(offset).max(1));
            views[n] = D3D12_VERTEX_BUFFER_VIEW {
                BufferLocation: self.r.space.va(address),
                SizeInBytes: bytes.saturating_sub(offset) as u32,
                StrideInBytes: step,
            };
            n += 1;
        }
        if self.vertices != views[..n] {
            self.vertices.clear();
            self.vertices.extend_from_slice(&views[..n]);
            // (What lies in places behind them is not read.)
            if n != 0 {
                // SAFETY: views on our stack.
                unsafe { list.IASetVertexBuffers(0, Some(&views[..n])) };
            }
        }
    }

    /// Sets a pipeline, its root signature and everything its plan names. `false`: it cannot run.
    unsafe fn arguments(&mut self, list: &ID3D12GraphicsCommandList7, pipe: Pipe, made: &Made, quad: u32) -> bool {
        let (Some(state), Some(signature)) = (made.state(), made.signature.as_ref()) else { return false };
        let n = usize::from(pipe != Pipe::Graphics);
        // SAFETY: the caller's.
        let Some(roots) = (unsafe { pipe.roots(self.ctx) }) else {
            self.r.why("a draw or dispatch without the engine's layout");
            return false;
        };
        for i in 0..4 {
            // SAFETY: the caller's.
            unsafe { self.table(pipe, n, i, &roots) };
        }
        // SAFETY: objects that live as long as the pipelines do; a list of ours.
        unsafe {
            if self.state != state.as_raw() as usize {
                self.flush();
                self.state = state.as_raw() as usize;
                made.set(&list);
                if n == 0 { self.tally.draw_states += 1 } else { self.tally.dispatch_states += 1 }
            }
            if self.sets[n].signature != signature.as_raw() as usize {
                self.flush();
                if n == 0 {
                    self.unsent.set(0);
                }
                self.sets[n].anew(signature.as_raw() as usize);
                self.tally.signatures += 1;
                if n == 0 { list.SetGraphicsRootSignature(signature) } else { list.SetComputeRootSignature(signature) }
            }
        }
        let plan = &made.plan;
        if let Some(param) = plan.system
            && !self.sets[n].system
        {
            self.sets[n].system = true;
            let value = self.r.views.card(SYSTEM).ptr;
            self.set(list, n, param, Kind::Views, value);
        }
        for (stage_no, stage) in plan.stages.iter().enumerate() {
            // SAFETY: the caller's.
            unsafe { self.stage(list, pipe, n, &roots, plan, stage_no as u32, stage, quad) };
        }
        true
    }

    #[inline]
    fn set(&mut self, list: &ID3D12GraphicsCommandList7, n: usize, param: u32, kind: Kind, value: u64) {
        let bit = 1u64 << param;
        let code = match kind {
            Kind::Constants => 1,
            Kind::Shader => 2,
            Kind::Unordered => 3,
            Kind::Views => 0,
        };
        if n == 0 && code != 0 {
            self.kinds[param as usize] = code;
            if self.deferring {
                self.touched.push((param, code, 0));
                let set = &mut self.sets[0];
                if set.valid & bit == 0 || set.values[param as usize] != value {
                    set.valid |= bit;
                    set.values[param as usize] = value;
                    self.unsent.set(self.unsent.get() | bit);
                }
                return;
            }
        }
        let set = &mut self.sets[n];
        if set.valid & bit != 0 && set.values[param as usize] == value {
            return;
        }
        set.valid |= bit;
        set.values[param as usize] = value;
        if n == 0 {
            self.flush();
            self.unsent.set(self.unsent.get() & !bit);
        }
        let handle = D3D12_GPU_DESCRIPTOR_HANDLE { ptr: value };
        // SAFETY: a parameter of the root signature in place, of this kind (the plan is made with it), and a value for it.
        unsafe {
            match (n, kind) {
                (0, Kind::Constants) => list.SetGraphicsRootConstantBufferView(param, value),
                (0, Kind::Shader) => list.SetGraphicsRootShaderResourceView(param, value),
                (0, Kind::Unordered) => list.SetGraphicsRootUnorderedAccessView(param, value),
                (0, Kind::Views) => list.SetGraphicsRootDescriptorTable(param, handle),
                (_, Kind::Constants) => list.SetComputeRootConstantBufferView(param, value),
                (_, Kind::Shader) => list.SetComputeRootShaderResourceView(param, value),
                (_, Kind::Unordered) => list.SetComputeRootUnorderedAccessView(param, value),
                (_, Kind::Views) => list.SetComputeRootDescriptorTable(param, handle),
            }
        }
    }

    /// Brings table `i` of a pipe up to date: a ready one of the engine's, or the entries of what is bound to the engine's slots now.
    unsafe fn table(&mut self, pipe: Pipe, n: usize, i: usize, roots: &Roots) {
        let Some(layout) = roots.layout(i) else {
            self.tables[n][i].none();
            return;
        };
        let ready: u64 = ctx!(self, pipe.values().0 + 8 * i);
        let r = self.shared();
        let t = &mut self.tables[n][i];
        if !t.dirty && t.stamp != 0 && t.layout == layout.address() && t.ready == ready {
            return;
        }
        (t.dirty, t.layout, t.ready) = (false, layout.address(), ready);
        t.words.clear();
        t.cells.clear();
        if ready != 0 {
            // SAFETY: variables of the engine's.
            let (first, delta) = unsafe { (get::<u64>(r.engine.views), get::<u64>(r.engine.views_delta)) };
            let slot = ready.wrapping_sub(delta).wrapping_sub(first) / 32;
            if slot < u64::from(TITLE) {
                (t.run, t.stamp) = (slot as u32, 1 << 40 | slot);
                self.tally.ready += 1;
                return;
            }
            r.why("a ready table outside the engine's heap");
        }
        self.stamps += 1;
        (t.run, t.stamp) = (NONE, 2 << 40 | self.stamps);
        // SAFETY: the caller's; a layout of the engine's.
        unsafe {
            let size = layout.size();
            t.cells.resize(size as usize, EMPTY);
            if ready != 0 {
                return;
            }
            let (counts, mut lines) = layout.lines();
            for (kind, count) in counts.into_iter().enumerate() {
                for line in lines.by_ref().take(count) {
                    let record = r.engine.record(self.ctx, pipe, kind, line);
                    if let Some(c) = t.cells.get_mut(line.entry as usize) {
                        *c = Cell { record, known: false, ..EMPTY };
                    }
                }
            }
        }
        self.tally.tables += 1;
    }

    /// The persistent place of a record of the engine's, if it has one.
    fn persistent(&self, record: u64) -> Option<u32> {
        // SAFETY: a variable of the engine's.
        let first = unsafe { get::<u64>(self.r.engine.views) };
        let place = record.wrapping_sub(first) / 32;
        (place < u64::from(TITLE)).then_some(place as u32)
    }

    /// The entry of a table, looked up.
    unsafe fn cell(&mut self, n: usize, i: usize, entry: u32) -> Cell {
        let t = &self.tables[n][i];
        if t.run != NONE {
            let place = t.run + entry;
            if place >= TITLE {
                return EMPTY;
            }
            // SAFETY: a variable of the engine's.
            let record = unsafe { get::<u64>(self.r.engine.views) } + 32 * u64::from(place);
            let slot = self.r.views.of(place);
            return Cell { record, slot, short: 0, va: self.r.views.va(slot), known: true };
        }
        let Some(&c) = t.cells.get(entry as usize) else { return EMPTY };
        if c.known {
            return c;
        }
        // SAFETY: the caller's: a record the engine wrote.
        let c = unsafe { self.look_up(c.record) };
        self.tables[n][i].cells[entry as usize] = c;
        c
    }

    unsafe fn look_up(&mut self, record: u64) -> Cell {
        if record == 0 {
            return EMPTY;
        }
        let r = self.shared();
        if let Some(place) = self.persistent(record) {
            let slot = r.views.of(place);
            return Cell { record, slot, short: 0, va: r.views.va(slot), known: true };
        }
        // Made for this draw. Constants stand whole in their record.
        // SAFETY: the caller's: 32 bytes the engine wrote.
        let constants = unsafe { Views::constants_at(record) };
        let bytes = match constants {
            Some((address, size)) => Some((address, u64::from(size))),
            // SAFETY: as above.
            None => match unsafe { r.views.raw_view(record) } {
                RawView::Buffer(v) => {
                    let raw = (v.form == super::decode::Form::Raw && !v.unordered)
                        .then(|| (v.address + u64::from(v.shift), v.bytes() - u64::from(v.shift)));
                    self.last_view = Some((record, v));
                    raw
                }
                RawView::Other => unsafe { r.views.raw_bytes(record) },
            },
        };
        match bytes {
            Some((address, len)) => {
                let address = r.space.title_address(address);
                self.reach("a view of bytes", address, len);
                let short = if address % 16 == 0 { r.space.short(address, len).map_or(0, short_word) } else { 0 };
                if short == 0 && constants.is_some() {
                    // SAFETY: bytes the card would read.
                    if let Some((va, short)) = unsafe { self.copy_constants(address, len as u32) } {
                        return Cell { record, slot: NONE, short: short_word(short), va, known: true };
                    }
                    r.why_of("constants of a draw the programs cannot name", || format!("{len} bytes at {address:#x}"));
                }
                Cell { record, slot: NONE, short, va: r.space.va(address), known: true }
            }
            None => Cell { record, slot: NONE, short: 0, va: 0, known: true },
        }
    }

    /// The view in the slot is about to be read, by work that may be done only once: a texture that is on its way is waited for ([`Views::bring`]).
    /// (Entries a program names itself, nearly all of them the engine's own. What it looks up by numbers of its material comes when it comes.)
    #[inline]
    fn bring(&self, slot: u32) {
        if self.r.views.is_coming(slot) {
            self.r.views.bring(slot);
        }
    }

    /// The slot with the view of an entry, made now if it is a draw's own.
    unsafe fn slot_of(&mut self, n: usize, i: usize, entry: u32) -> u32 {
        // Ready tables are a run of persistent records: their slot is known without making a Cell
        // (which would also read the record and its card address, neither needed here).
        let run = self.tables[n][i].run;
        if run != NONE {
            let place = run + entry;
            if place >= TITLE {
                return NULL;
            }
            let slot = self.r.views.of(place);
            if slot != NONE {
                return slot;
            }
        }
        // SAFETY: the caller's.
        unsafe {
            let c = self.cell_for_slot(n, i, entry);
            self.slot_of_cell(n, i, entry, c)
        }
    }

    /// [`Self::cell`], for one whose slot may be asked for next ([`Self::slot_of_cell`]): what was decoded to look it up serves for that too.
    #[inline]
    unsafe fn cell_for_slot(&mut self, n: usize, i: usize, entry: u32) -> Cell {
        self.last_view = None;
        // SAFETY: the caller's.
        unsafe { self.cell(n, i, entry) }
    }

    /// [`Self::slot_of`] for a cell that [`Self::cell_for_slot`] has just given, with no other looked up since.
    unsafe fn slot_of_cell(&mut self, n: usize, i: usize, entry: u32, c: Cell) -> u32 {
        if c.slot != NONE {
            return c.slot;
        }
        let slot = self.ring_slots(1);
        // SAFETY: the engine's record of this draw.
        unsafe {
            match if c.record != 0 && c.va != 0 { Views::constants_at(c.record) } else { None } {
                Some((_, size)) => {
                    let va = if c.va % 256 == 0 { c.va } else { self.beside(n, i, entry).map_or(0, |(va, _)| va) };
                    self.r.views.copied(slot, va, size);
                }
                None => {
                    if let Some((record, v)) = self.last_view.take()
                        && record == c.record
                    {
                        self.r.views.buffer_ring(slot, &v);
                    } else {
                        self.r.views.transient(slot, c.record);
                    }
                }
            }
        }
        if let Some(cell) = self.tables[n][i].cells.get_mut(entry as usize) {
            cell.slot = slot;
            if cell.va == 0 {
                cell.va = self.r.views.va(slot);
            }
        }
        slot
    }

    /// The card's address of an entry's bytes (0: it has none).
    unsafe fn bytes_of(&mut self, n: usize, i: usize, entry: u32) -> u64 {
        // Ready tables: only the slot's card address is needed, not a whole Cell.
        let run = self.tables[n][i].run;
        if run != NONE {
            let place = run + entry;
            if place >= TITLE {
                return 0;
            }
            let slot = self.r.views.of(place);
            if slot != NONE {
                return self.r.views.va(slot);
            }
        }
        // SAFETY: the caller's.
        unsafe {
            let c = self.cell_for_slot(n, i, entry);
            if c.va == 0 && c.slot == NONE {
                let slot = self.slot_of_cell(n, i, entry, c);
                return self.r.views.va(slot);
            }
            c.va
        }
    }

    /// The card's address of a copy of an entry's constants that begins on 256 bytes, made once a list, and their size. (Blocks of constants in
    /// the game's files begin on 16 bytes, which a card of a PC does not take as constants.) `None`: they are no constants, or have no memory.
    unsafe fn beside(&mut self, n: usize, i: usize, entry: u32) -> Option<(u64, u32)> {
        // SAFETY: the caller's: a record the engine wrote, and bytes the card would read.
        unsafe {
            let record = self.cell(n, i, entry).record;
            if record == 0 {
                return None;
            }
            let (address, size) = Views::constants_at(record)?;
            let (va, _) = self.copy_constants(self.r.space.title_address(address), size)?;
            Some((va, size.min(65536)))
        }
    }

    /// A copy of constants of the title's on a multiple of 256 bytes: its address on the card, and the short one. It serves until their memory
    /// is written again ([`Kept`]); where nobody sees that it is one of this list's, in the tables' buffer. `None`: they have no memory.
    unsafe fn copy_constants(&mut self, address: u64, size: u32) -> Option<(u64, u64)> {
        let size = size.min(65536);
        if let Some(&found) = self.beside.get(&(address, size)) {
            return Some(found);
        }
        // SAFETY: the caller's: bytes the card would read.
        if let Some(found) = unsafe { self.r.kept.get(address, size) } {
            self.beside.insert((address, size), found);
            return Some(found);
        }
        let (at, to) = self.room(u64::from(size), 256);
        // SAFETY: the caller's: bytes the card would read; the room is this long.
        if !unsafe { self.r.space.read(address, to.cast(), u64::from(size)) } {
            return None;
        }
        self.tally.beside += 1;
        self.tally.beside_bytes += u64::from(size);
        let t = &self.r.views.tables;
        let found = (t.va + at, t.short + at);
        self.beside.insert((address, size), found);
        Some(found)
    }

    /// `count` slots of the ring in a row.
    fn ring_slots(&mut self, count: u32) -> u32 {
        debug_assert!(count <= BLOCK);
        if self.ring.1 + count > BLOCK {
            self.ring = (self.r.views.blocks.take(), 0);
        }
        let slot = Views::ring_slot(self.ring.0, self.ring.1);
        self.ring.1 += count;
        slot
    }

    /// Room in the tables' buffer: its place there and where to write.
    fn room(&mut self, bytes: u64, align: u64) -> (u64, *mut u32) {
        debug_assert!(bytes <= PIECE);
        // (What a batch took and left is free again, if nothing came behind it.)
        if let Some((end, used)) = self.returned.take()
            && self.piece.0 + self.piece.1 == end
        {
            self.piece.1 -= end - used;
        }
        let mut at = self.piece.1.next_multiple_of(align);
        if at + bytes > PIECE {
            self.piece.0 = WORDS + self.r.pieces.take() * PIECE;
            at = 0;
        }
        self.piece.1 = at + bytes;
        let place = self.piece.0 + at;
        (place, (self.r.views.tables.cpu + place as usize) as *mut u32)
    }

    /// Where the words of table `i` lie in the tables' buffer, for a program that wants them so.
    ///
    /// Most programs take a word with a short address as well as a slot's number. `plan` names the entries it takes as a number only, and
    /// `halves` those it wants shown another way: a table with such an entry gets words of its own.
    #[expect(clippy::too_many_arguments, reason = "all of it is the call's")]
    unsafe fn words(&mut self, n: usize, i: usize, title_slot: u8, packed: bool, plan: &Plan, stage_no: u32, halves: &[(u8, u32)]) -> u64 {
        let r = self.shared();
        let of_table = |all: &[(u8, u32)]| -> (usize, usize) {
            let from = all.partition_point(|&(s, _)| s < title_slot);
            (from, all[from..].partition_point(|&(s, _)| s == title_slot) + from)
        };
        let ((s0, s1), (h0, h1)) = (of_table(&plan.slot_entries), of_table(halves));
        let (numbers, halves) = (&plan.slot_entries[s0..s1], &halves[h0..h1]);
        if n == 1 {
            for &(_, e) in numbers {
                // SAFETY: the caller's.
                let slot = unsafe { self.slot_of(n, i, e) };
                self.bring(slot);
            }
        }
        let run = self.tables[n][i].run;
        let special = if run != NONE {
            !halves.is_empty() || numbers.iter().any(|&(_, e)| run + e < TITLE && r.views.is_short(r.views.of(run + e)))
        } else {
            !halves.is_empty() || !numbers.is_empty()
        };
        if run != NONE && !special {
            return Views::table(run, packed);
        }
        let key = WordsKey { packed, plan: std::ptr::from_ref(plan) as usize, stage: stage_no, slot: title_slot };
        if let Some(&(_, at)) = self.tables[n][i].words.iter().find(|w| w.0 == key) {
            return at;
        }
        // SAFETY: the caller's.
        unsafe {
            let last = numbers.last().into_iter().chain(halves.last()).map(|e| e.1 + 1).max().unwrap_or(0);
            let count = if run != NONE {
                self.tally.ready_copied += 1;
                let said = u32::from(get::<u16>(self.tables[n][i].layout + 8));
                if said == 0 { UNSAID.max(last) } else { said.max(last) }
            } else {
                self.tables[n][i].cells.len() as u32
            };
            // (Looked up first: a view made on the way takes room of the ring, not of the words.)
            let mut words = std::mem::take(&mut self.word_scratch);
            words.clear();
            if words.capacity() < count as usize {
                words.reserve(count as usize);
            }
            if halves.is_empty() && numbers.is_empty() {
                for e in 0..count {
                    let c = self.cell_for_slot(n, i, e);
                    let word = if c.short != 0 {
                        c.short
                    } else {
                        let slot = self.slot_of_cell(n, i, e, c);
                        r.views.word(slot, packed)
                    };
                    words.push(word);
                }
            } else {
                // Both lists are sorted: one cursor each replaces a binary search for every entry.
                let (mut ni, mut hi) = (0usize, 0usize);
                for e in 0..count {
                    while ni < numbers.len() && numbers[ni].1 < e {
                        ni += 1;
                    }
                    while hi < halves.len() && halves[hi].1 < e {
                        hi += 1;
                    }
                    let c = self.cell_for_slot(n, i, e);
                    let half = hi < halves.len() && halves[hi].1 == e;
                    let number = ni < numbers.len() && numbers[ni].1 == e;
                    let word = if half {
                        let twin = self.ring_slots(1);
                        if c.record != 0 && r.views.twin(twin, c.record) { r.views.slot_word(twin, packed) } else { r.views.slot_word(self.slot_of_cell(n, i, e, c), packed) }
                    } else if number {
                        let copy = if c.va % 256 != 0 { self.beside(n, i, e) } else { None };
                        if let Some((va, size)) = copy {
                            let slot = self.ring_slots(1);
                            r.views.copied(slot, va, size);
                            slot
                        } else {
                            r.views.slot_word(self.slot_of_cell(n, i, e, c), packed)
                        }
                    } else if c.short != 0 {
                        c.short
                    } else {
                        let slot = self.slot_of_cell(n, i, e, c);
                        r.views.word(slot, packed)
                    };
                    words.push(word);
                }
            }
            let (at, to) = self.room(u64::from(count.max(1)) * 4, 16);
            std::ptr::copy_nonoverlapping(words.as_ptr(), to, words.len());
            self.word_scratch = words;
            self.tally.table_words += u64::from(count);
            self.tables[n][i].words.push((key, at));
            at
        }
    }

    /// Sets what one program of a pipeline wants.
    #[expect(clippy::too_many_arguments, reason = "all of it is the draw's")]
    unsafe fn stage(&mut self, list: &ID3D12GraphicsCommandList7, pipe: Pipe, n: usize, roots: &Roots, plan: &Plan, stage_no: u32, stage: &StagePlan, quad: u32) {
        let r = self.shared();
        let nothing = r.nothing.va;
        let (_, constants, shader, unordered) = pipe.values();
        // SAFETY: the caller's, all the way down.
        unsafe {
            let mut shifts = 0u32;
            for v in &stage.raw_srvs {
                let va = match roots.table_at(v.slot) {
                    Some(i) => self.bytes_of(n, i, v.entry),
                    None => 0,
                };
                shifts |= ((va % 16 / 4) as u32) << (2 * v.shift_index);
                self.set(list, n, v.param, Kind::Shader, if va == 0 { nothing } else { va & !15 });
            }
            for v in &stage.structures {
                let at = roots.table_at(v.slot).map_or(0, |i| self.structure_of(n, i, v.entry));
                self.set(list, n, v.param, Kind::Shader, at);
                if let Some(param) = v.places {
                    let places = r.rays.beside(at).map_or(nothing, |place| r.rays.pool() + place);
                    self.set(list, n, param, Kind::Unordered, places);
                }
            }
            if let Some(param) = stage.pool {
                self.set(list, n, param, Kind::Unordered, r.rays.pool());
            }
            for v in &stage.cbvs {
                let va = match roots.table_at(v.slot) {
                    Some(i) => match self.bytes_of(n, i, v.entry) {
                        va if va % 256 == 0 => va,
                        _ => self.beside(n, i, v.entry).map_or(0, |(va, _)| va),
                    },
                    None => 0,
                };
                if va == 0 {
                    let c = roots.table_at(v.slot).map(|i| self.cell(n, i, v.entry)).filter(|c| c.record != 0);
                    let says = c.and_then(|c| Views::constants_at(c.record));
                    // (The engine has records that say there are none.)
                    if !matches!(says, Some((0, _) | (_, 0))) && !c.is_some_and(|c| r.engine.no_constants(c.record as usize)) {
                        r.why_of("a program's constants that are nowhere", || format!("entry {} of table {}: {:?} says {}", v.entry, v.slot, c.map(|c| (c.slot, c.short)), r.of_record(c.map_or(0, |c| c.record))));
                    }
                }
                self.set(list, n, v.param, Kind::Constants, if va == 0 { nothing } else { va });
            }
            for (all, (first, count), values, kind) in
                [(&stage.root_srvs, roots.shader, shader, Kind::Shader), (&stage.root_uavs, roots.unordered, unordered, Kind::Unordered)]
            {
                for v in all {
                    let i = v.slot.wrapping_sub(first);
                    let mut va = 0;
                    if i < count {
                        let address = r.space.title_address(ctx!(self, values + 8 * usize::from(i)));
                        self.reach("a root address", address, 4);
                        va = r.space.va(address);
                        // (How much from there on, nobody says: a buffer is looked at as a whole, so one byte of it is enough.)
                        if matches!(kind, Kind::Unordered) {
                            r.space.card_writes(address, 1);
                        }
                    }
                    self.set(list, n, v.param, kind, if va == 0 { nothing } else { va });
                }
            }
            if !stage.root_cbvs.is_empty() {
                r.why("a root constant view of the title's");
                stage.root_cbvs.iter().for_each(|v| self.set(list, n, v.param, Kind::Constants, nothing));
            }
            for (run, writes) in stage.srvs.iter().map(|run| (run, false)).chain(stage.uavs.iter().map(|run| (run, true))) {
                let (slot, of_run) = self.run(n, roots, run, writes, &stage.halves);
                shifts |= of_run;
                self.set(list, n, run.param, Kind::Views, r.views.card(slot).ptr);
            }
            for s in &stage.samplers {
                // (All of them name the engine's sampler heap itself, by number.)
                if s.slot != 0xff {
                    r.why("samplers out of a table");
                }
                self.set(list, n, s.param, Kind::Views, r.views.sampler_card(s.first).ptr);
            }
            let Some(w) = &stage.words else { return };
            let mut words = [0u32; 64];
            for &(i, from) in &w.from {
                let word = match from {
                    Source::Constant { dword, .. } => ctx!(self, constants + 4 * dword as usize),
                    Source::Table { slot, packed } => match roots.table_at(slot) {
                        Some(i) => (self.words(n, i, slot, packed, plan, stage_no, &stage.halves) * 8) as u32,
                        None => {
                            r.why("a program wants a table the engine's layout does not have");
                            0
                        }
                    },
                    Source::Zero | Source::FirstGroupX => 0,
                    Source::Address { slot, entry, high } => {
                        let at = roots.table_at(slot).and_then(|i| self.structure_named(n, i, entry)).unwrap_or(0);
                        if high { (at >> 32) as u32 } else { at as u32 }
                    }
                    Source::QuadMask => quad,
                    Source::RawShifts => shifts,
                    Source::Reflection { dword } => if dword == 1 { super::rr::kept_rays() } else { 0 },
                    Source::Other(what) => {
                        r.why(&format!("a program wants a word of kind {what:#x}"));
                        0
                    }
                };
                if let Some(to) = words.get_mut(i as usize) {
                    *to = word;
                }
            }
            let words = &words[..(w.count as usize).min(64)];
            match w.at {
                WordsAt::Constants { param } => {
                    let has = self.sets[n].has(param, words);
                    if n == 0 {
                        self.kinds[param as usize] = 4;
                        if self.deferring {
                            self.touched.push((param, 4, words.len() as u32));
                            if !has {
                                self.unsent.set(self.unsent.get() | 1 << param);
                            }
                            return;
                        }
                    }
                    if has {
                        return;
                    }
                    if n == 0 {
                        self.flush();
                        self.unsent.set(self.unsent.get() & !(1 << param));
                    }
                    if n == 0 {
                        list.SetGraphicsRoot32BitConstants(param, words.len() as u32, words.as_ptr().cast(), 0);
                    } else {
                        list.SetComputeRoot32BitConstants(param, words.len() as u32, words.as_ptr().cast(), 0);
                    }
                }
                WordsAt::View { param } => {
                    if self.sets[n].has(param, words) {
                        if n == 0 && self.deferring {
                            self.touched.push((param, 1, 0));
                        }
                        return;
                    }
                    let (at, to) = self.room(256, 256);
                    std::ptr::copy_nonoverlapping(words.as_ptr(), to, words.len());
                    self.set(list, n, param, Kind::Constants, r.views.tables.va + at);
                }
            }
        }
    }

    /// The first of the slots with a run of views: the view's own where it is one, else copies in the ring. And the bits of
    /// [`Source::RawShifts`] that belong to the raw views among them: their descriptors begin on 16 bytes, the program adds the rest. `writes`: the program
    /// writes them, and finds a view of nothing for that where the engine has none.
    unsafe fn run(&mut self, n: usize, roots: &Roots, run: &Run, writes: bool, halves: &[(u8, u32)]) -> (u32, u32) {
        let r = self.shared();
        let shown = |slot: u32, v: &super::plan::TableView| if writes && slot == NULL { drops(v.shape) } else { slot };
        let shift = |v: &super::plan::TableView, slot: u32| if v.shift_index < 16 { r.views.shift(slot) << (2 * v.shift_index) } else { 0 };
        // SAFETY: the caller's.
        unsafe {
            if let (1, [(0, v)]) = (run.count, &run.views[..])
                && halves.binary_search(&(v.slot, v.entry)).is_err()
            {
                return match roots.table_at(v.slot) {
                    Some(i) => {
                        let slot = shown(self.slot_of(n, i, v.entry), v);
                        self.bring(slot);
                        (slot, shift(v, slot))
                    }
                    None => (shown(NULL, v), 0),
                };
            }
            let stamps = [0, 1, 2, 3].map(|i| self.tables[n][i].stamp);
            let slots = roots.tables.iter().enumerate().fold(0u64, |all, (i, &(layout, slot))| {
                all | (if layout == 0 { 0xff } else { slot } as u64) << (8 * i)
            });
            let key = (std::ptr::from_ref(run) as usize, stamps, slots);
            if let Some(&known) = self.runs.get(&key) {
                self.tally.runs_kept += 1;
                return known;
            }
            /// Nearly all runs are shorter: those take no memory of the heap's.
            const SHORT: usize = 64;
            let (mut few, mut many);
            let from: &mut [u32] = if run.count as usize <= SHORT {
                few = [NULL; SHORT];
                &mut few[..run.count as usize]
            } else {
                many = vec![NULL; run.count as usize];
                &mut many
            };
            let mut shifts = 0;
            for (place, v) in &run.views {
                let mut slot = shown(NULL, v);
                if let Some(i) = roots.table_at(v.slot) {
                    slot = shown(self.slot_of(n, i, v.entry), v);
                    self.bring(slot);
                    if halves.binary_search(&(v.slot, v.entry)).is_ok() {
                        let (twin, record) = (self.ring_slots(1), self.cell(n, i, v.entry).record);
                        if record != 0 && r.views.twin(twin, record) {
                            slot = twin;
                        }
                    }
                }
                if let Some(f) = from.get_mut(*place as usize) {
                    *f = slot;
                }
                shifts |= shift(v, slot);
            }
            if from.windows(2).all(|w| w[1] == w[0] + 1) {
                self.tally.runs_in_place += 1;
                self.runs.insert(key, (from[0], shifts));
                return (from[0], shifts);
            }
            if let Some(first) = self.copies.get(from) {
                self.tally.runs_again += 1;
                self.runs.insert(key, (first, shifts));
                return (first, shifts);
            }
            let first = self.ring_slots(run.count);
            r.views.copy_run(first, &from);
            self.tally.runs += 1;
            self.copies.insert(from, first);
            self.runs.insert(key, (first, shifts));
            (first, shifts)
        }
    }
}

/// Counts why and gives nothing.
fn why<T>(r: &Renderer, why: &str) -> Option<T> {
    r.why(why);
    None
}

/// A list of rectangles as the pipeline draws them.
fn rectangles(how: Rectangles, work: Work) -> Option<Work> {
    match (how, work) {
        (Rectangles::GeometryStage, w) => Some(w),
        (Rectangles::Itself, Work::Vertices { count, instances, first }) => Some(Work::Vertices { count: 2 * count, instances, first: 2 * first }),
        _ => None,
    }
}

#[cfg(test)]
#[path = "recorder_tests.rs"]
mod tests;
