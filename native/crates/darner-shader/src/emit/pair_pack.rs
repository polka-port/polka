// Adapted from Xiaohu 3.11.0 (crates/xiaohu-shader/src/emit/pair_pack.rs), GPL-3.0.
// https://github.com/larpxiaohu/xiaohu-launcher/blob/8283b26d745d20b1f63f95af73276611c9134893/crates/xiaohu-shader/src/emit/pair_pack.rs
// Polka uses this at pack creation only. Both stages keep their normal bindings and independent fallback.
//! A mesh program and the pixel program it is drawn with, made as a pair that sends halves
//! two in a number.
//!
//! A core of an NVIDIA card has 48 KB for what its mesh groups give out, a group holds its
//! part (numbers a vertex times DECLARED vertices) for its whole life, and only whole groups
//! fit. The title's own programs send most attributes as two halves in one number; D3D12
//! interpolates no halves of that kind, so the translation sends each as a float of its own,
//! and the groups are far larger than the console's. Here the pair goes back to the title's
//! way where that lets one more group into a core:
//!
//! - H is the list of the floats the pixel program reads, interpolated at the pixel's centre,
//!   that the mesh program provably writes with the exact value of a half
//!   ([`super::bitcode::Module::exact_half`]), by row, then column, of the signature;
//! - word i holds H[2i] in its low and H[2i + 1] in its high half (0 where H ends), in column
//!   i % 4 of the element `HALVES<i / 4>`: unsigned integers, not interpolated;
//! - the pixel program takes the words of the three corners (`attributeAtVertex`), makes the
//!   halves floats again (exactly what the mesh program had) and mixes them with
//!   `SV_Barycentrics`: a + (b - a) y + (c - a) z. Equal corners give their value to the bit;
//!   elsewhere the last bits may differ from the card's own interpolation. Nothing else in the
//!   two programs changes;
//! - all other elements keep their registers. The floats sent as halves stay declared, but are
//!   neither written nor read, which costs no room (the driver leaves out what the pixel
//!   program does not read).
//!
//! The words are taken from the front of H, as few as the next step needs: each costs the
//! pixels a little ([`Form::Step`]).
//!
//! With [`Form::Whole`] a pair with [`WHOLE_HALVES`] halves or more sends all of them so, step or
//! not, as the title does everywhere: the pixels' own store of a triangle's numbers shrinks with
//! it. Only halves written beside each other share a word. An element whose floats are all packed
//! becomes a `HALVES` element in its own register, in both programs, so that nothing more is
//! declared; a register behind all others is taken only where those do not suffice. Pairs with
//! fewer halves go by the step.
//!
//! [`pack`] makes both programs of a pair of translations. [`pack_mesh`] makes the mesh
//! program alone, for a pixel program that is already written so (a replacement's build).

use super::bitcode::{Attr, Bin, Cast, V};
use super::container::{MESH_OUTPUT_LIMIT, SigElement, mesh_output_bytes};
use super::shader::{Shader, flags};
use crate::ShaderError;
use crate::dxbc::{Container, FourCC};
use std::cell::RefCell;

/// The name of the elements that carry two halves a number.
pub const HALVES: &str = "HALVES";

/// The bytes a core of the card has for its groups' vertices.
const CORE_BYTES: u32 = 48 * 1024;
/// What a group takes beside its vertices, and with group memory.
const GROUP_BYTES: u32 = 512;
const SHARED_GROUP_BYTES: u32 = 640;
/// More groups than this are not asked for: four keep a core busy.
const MOST_GROUPS: u32 = 4;
/// The rows a signature may have.
const ROWS: u32 = 32;
/// `linear`, at the pixel's centre.
const LINEAR: u8 = 2;
/// `nointerpolation`.
const CONSTANT: u8 = 1;
const BARYCENTRICS: u8 = 28;
/// So many halves are packed whole ([`Form::Whole`]): four numbers a vertex fewer.
const WHOLE_HALVES: usize = 8;

/// How much of a pair is packed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Form {
    /// As few words as let one more group of vertices into a core.
    Step,
    /// Every half, where there are enough of them.
    Whole,
}

type Why = &'static str;

/// One element of a signature as the other side of the pair must know it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Element {
    name: String,
    index: u32,
    kind: u8,
    interp: u8,
    row: Option<u32>,
    col: u8,
    cols: u8,
    /// The columns the program really reads or writes.
    used: u8,
    /// Mesh: the columns whose one store writes the exact value of a half.
    /// Pixel: the columns only plain loads read.
    fit: u8,
    /// Mesh: where the one store of a fitting column stands, and to which vertex it writes.
    home: [Option<(usize, V)>; 4],
}

/// What a program sends or takes.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct Links {
    elements: Vec<Element>,
    /// Mesh: the declared vertices; 0 where the program is none this pass can take.
    vertices: u32,
    /// Mesh: with group memory.
    shared: bool,
}

/// One float sent as a half: an element by its semantic, and the column in it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Half {
    name: String,
    index: u32,
    col: u8,
}

/// An element that holds words: in a register of its own, or in that of the element it stands for.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Holder {
    row: u32,
    col: u8,
    cols: u8,
    /// The element of floats, all of them packed, whose place it takes in both programs.
    for_element: Option<(String, u32)>,
}

/// What the two programs agree on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Plan {
    halves: Vec<Half>,
    /// Each `HALVES<i>`.
    holders: Vec<Holder>,
}

impl Plan {
    fn words(&self) -> usize {
        self.halves.len().div_ceil(2)
    }

    /// The holder and the column of a word: the holders are filled one behind the other.
    fn place(&self, word: usize) -> Option<(usize, u8)> {
        let mut left = word;
        for (i, h) in self.holders.iter().enumerate() {
            if left < usize::from(h.cols) {
                return Some((i, left as u8));
            }
            left -= usize::from(h.cols);
        }
        None
    }

    /// The first of the rows behind the title's that the words take, and how many.
    fn new_rows(&self) -> (u32, u32) {
        let new = || self.holders.iter().filter(|h| h.for_element.is_none());
        (new().map(|h| h.row).min().unwrap_or(ROWS), new().count() as u32)
    }

    /// Puts the holders into the signature `list`, and gives the element of each.
    fn declare(&self, list: &mut Vec<SigElement>) -> Result<Vec<u32>, Why> {
        let mut ids = Vec::new();
        for (i, h) in self.holders.iter().enumerate() {
            let holder = SigElement {
                name: HALVES.into(),
                index: i as u32,
                kind: 0,
                comp: 5,
                interp: CONSTANT,
                row: Some(h.row),
                col: h.col,
                cols: h.cols,
                usage: 0,
                half: false,
            };
            let Some((name, index)) = &h.for_element else {
                list.push(holder);
                ids.push(list.len() as u32 - 1);
                continue;
            };
            let there = |e: &SigElement| {
                (e.kind, e.row, e.col) == (0, Some(h.row), h.col)
                    && e.cols >= h.cols
                    && e.name == *name
                    && e.index == *index
            };
            let id = list.iter().position(there).ok_or("an element that is not where the plan has it")?;
            list[id] = holder;
            ids.push(id as u32);
        }
        Ok(ids)
    }
}

/// What [`at_finish`] does to the programs this thread translates.
enum Job {
    Look(Option<Result<Links, Why>>),
    Pack(Plan, Option<Result<(), Why>>),
}

thread_local! {
    static JOB: RefCell<Option<Job>> = const { RefCell::new(None) };
}

/// Runs `f` with `job`, and gives back what became of it.
fn with_job<R>(job: Job, f: impl FnOnce() -> R) -> (R, Option<Job>) {
    struct Guard(Option<Job>);
    impl Drop for Guard {
        fn drop(&mut self) {
            let before = self.0.take();
            JOB.with(|j| *j.borrow_mut() = before);
        }
    }
    let _guard = Guard(JOB.with(|j| j.borrow_mut().replace(job)));
    let r = f();
    (r, JOB.with(|j| j.borrow_mut().take()))
}

/// Called for every program once its clean-up is done: whether it was changed.
pub(super) fn at_finish(s: &mut Shader) -> bool {
    let Some(mut job) = JOB.with(|j| j.borrow_mut().take()) else {
        return false;
    };
    let changed = match &mut job {
        Job::Look(found) => {
            *found = Some(links(s));
            false
        }
        Job::Pack(plan, done) => {
            // (Each writes only once all of it is known to go.)
            let r = if s.mesh.is_some() { pack_stores(s, plan) } else { pack_loads(s, plan) };
            let ok = r.is_ok();
            *done = Some(r);
            ok
        }
    };
    JOB.with(|j| *j.borrow_mut() = Some(job));
    changed
}

/// What the finished program `s` sends or takes.
fn links(s: &Shader) -> Result<Links, Why> {
    let mesh = s.mesh.is_some();
    if !mesh && !s.pixel {
        return Err("neither a mesh nor a pixel program");
    }
    let accesses = s.m.signature_accesses().ok_or("a signature access at a computed place")?;
    let list = if mesh { &s.outputs } else { &s.inputs };
    let mut elements: Vec<Element> = list
        .iter()
        .map(|e| Element {
            name: e.name.clone(),
            index: e.index,
            kind: e.kind,
            interp: e.interp,
            row: e.row,
            col: e.col,
            cols: e.cols,
            used: 0,
            fit: 0,
            home: [None; 4],
        })
        .collect();
    // The columns with an access that is not the one this pass can change.
    let mut other = vec![0u8; elements.len()];
    for a in &accesses {
        let of_list = if mesh { a.code == 171 } else { matches!(a.code, 4 | 87..=89 | 137) };
        if !of_list {
            continue;
        }
        let e = elements.get_mut(a.id as usize).ok_or("an access to no element")?;
        if a.col >= e.cols {
            return Err("an access to no column");
        }
        let bit = 1u8 << a.col;
        let fit = if mesh {
            // (A second store of the column, on another way through the program: left alone.)
            e.used & bit == 0 && a.value.is_some_and(|v| s.m.exact_half(v))
        } else {
            a.code == 4
        };
        if fit {
            e.fit |= bit;
            if let (Some(home), Some(vertex)) = (e.home.get_mut(usize::from(a.col)), a.vertex) {
                *home = Some((a.block, vertex));
            }
        } else {
            other[a.id as usize] |= bit;
        }
        e.used |= bit;
    }
    for (e, other) in elements.iter_mut().zip(other) {
        e.fit &= !other;
    }
    let vertices = match s.mesh {
        Some(m) if m.topology == 2 && s.prims.is_empty() => m.max_vertices,
        _ => 0,
    };
    Ok(Links { elements, vertices, shared: s.lds_dwords > 0 })
}

/// How many groups of `numbers` a vertex a core holds.
fn groups(numbers: u32, vertices: u32, shared: bool) -> u32 {
    let own = if shared { SHARED_GROUP_BYTES } else { GROUP_BYTES };
    CORE_BYTES / (numbers * 4 * vertices.next_multiple_of(32) + own)
}

fn find<'a>(list: &'a [Element], e: &Element) -> Option<&'a Element> {
    list.iter().find(|o| o.kind == e.kind && o.name == e.name && o.index == e.index)
}

/// H, and the numbers a vertex the pair sends today: system values in full, of the others what
/// the pixel program reads.
fn halves_of(mesh: &Links, pixel: &Links) -> Result<(Vec<Half>, u32), Why> {
    if mesh.vertices == 0 {
        return Err("a mesh program of another kind");
    }
    let mut numbers = 0;
    let mut halves: Vec<(u32, u8, Half)> = Vec::new();
    for e in &mesh.elements {
        if e.name == HALVES {
            return Err("an element of this name");
        }
        if e.kind != 0 {
            numbers += u32::from(e.cols);
            continue;
        }
        let Some(p) = find(&pixel.elements, e) else { continue };
        if (p.row, p.col) != (e.row, e.col) || p.cols > e.cols {
            return Err("an element in two places");
        }
        numbers += p.used.count_ones();
        let Some(row) = e.row else { return Err("an element without a register") };
        let fit = if p.interp == LINEAR { p.used & p.fit & e.fit } else { 0 };
        for col in (0..e.cols).filter(|c| fit >> c & 1 != 0) {
            halves.push((row, e.col + col, Half { name: e.name.clone(), index: e.index, col }));
        }
    }
    halves.sort_by_key(|h| (h.0, h.1));
    Ok((halves.into_iter().map(|h| h.2).collect(), numbers))
}

/// The packing for the translations of a mesh and a pixel program.
fn plan(mesh: &Links, pixel: &Links, form: Form) -> Result<Plan, Why> {
    match form {
        Form::Step => plan_step(mesh, pixel),
        Form::Whole => match plan_whole(mesh, pixel)? {
            Some(plan) => Ok(plan),
            None => plan_step(mesh, pixel),
        },
    }
}

/// All halves that are written beside another one, if they are [`WHOLE_HALVES`] or more.
fn plan_whole(mesh: &Links, pixel: &Links) -> Result<Option<Plan>, Why> {
    let (found, _) = halves_of(mesh, pixel)?;
    // By where they are written, in the order of the signature.
    let mut places: Vec<((usize, V), Vec<Half>)> = Vec::new();
    for h in found {
        let element = mesh.elements.iter().find(|e| e.kind == 0 && e.name == h.name && e.index == h.index);
        let home = element.and_then(|e| e.home.get(usize::from(h.col)).copied().flatten());
        let Some(home) = home else { continue };
        match places.iter_mut().find(|p| p.0 == home) {
            Some(p) => p.1.push(h),
            None => places.push((home, vec![h])),
        }
    }
    let mut halves = Vec::new();
    for (_, mut of) in places {
        of.truncate(of.len() / 2 * 2);
        halves.extend(of);
    }
    if halves.len() < WHOLE_HALVES {
        return Ok(None);
    }
    let mut words = halves.len() / 2;
    // The registers whose floats are all gone, with nothing beside them in either program.
    let alone = |list: &[Element], e: &Element| list.iter().filter(|o| o.row == e.row).count() == 1;
    let mut holders: Vec<Holder> = Vec::new();
    let mut room = 0;
    for e in mesh.elements.iter().filter(|e| e.kind == 0) {
        let (Some(row), Some(p)) = (e.row, find(&pixel.elements, e)) else { continue };
        let packed = halves
            .iter()
            .filter(|h| h.name == e.name && h.index == e.index)
            .fold(0u8, |m, h| m | 1 << h.col);
        let free = packed != 0 && p.used == packed && alone(&mesh.elements, e) && alone(&pixel.elements, p);
        if free && room < words {
            let for_element = Some((e.name.clone(), e.index));
            holders.push(Holder { row, col: e.col, cols: p.cols, for_element });
            room += usize::from(p.cols);
        }
    }
    // The rest in rows behind all others.
    let end = |list: &[Element]| list.iter().filter_map(|e| e.row).max().map_or(0, |r| r + 1);
    let mut row = end(&mesh.elements);
    let free = ROWS.saturating_sub(row.max(end(&pixel.elements))) as usize;
    words = words.min(room + 4 * free);
    while room < words {
        let cols = (words - room).min(4);
        holders.push(Holder { row, col: 0, cols: cols as u8, for_element: None });
        row += 1;
        room += cols;
    }
    // (Cut short for want of rows, a register taken above may have floats left: then not so.)
    let all = halves.len();
    halves.truncate(2 * words);
    let whole = halves.len() == all || holders.iter().all(|h| h.for_element.is_none());
    Ok((whole && halves.len() >= WHOLE_HALVES).then_some(Plan { halves, holders }))
}

/// The fewest words that let the most groups (up to [`MOST_GROUPS`]) into a core.
fn plan_step(mesh: &Links, pixel: &Links) -> Result<Plan, Why> {
    let (mut halves, numbers) = halves_of(mesh, pixel)?;
    let of = |n: u32| groups(n, mesh.vertices, mesh.shared).min(MOST_GROUPS);
    // (A word saves a number where it holds two.)
    let pairs = (halves.len() / 2) as u32;
    let most = of(numbers - pairs);
    if most <= of(numbers) {
        return Err("no step in reach");
    }
    let words = (1..=pairs).find(|&w| of(numbers - w) == most).ok_or("no step in reach")?;
    halves.truncate(2 * words as usize);
    // Whole rows behind all that is linked; what the pixel program alone reads goes behind them.
    let first = mesh.elements.iter().filter_map(|e| e.row).max().map_or(0, |r| r + 1);
    let rows = words.div_ceil(4);
    // (Or stands in a free column of a linked row, as the front face often does: it stays there.)
    let last = pixel.elements.iter().filter_map(|e| e.row).max().map_or(0, |r| r + 1);
    if first.max(last) + rows > ROWS {
        return Err("no row left");
    }
    let holders = (0..rows)
        .map(|i| Holder { row: first + i, col: 0, cols: (words - 4 * i).min(4) as u8, for_element: None })
        .collect();
    Ok(Plan { halves, holders })
}

/// Where the plan's halves lie in `list`: element and column of each.
fn places(list: &[SigElement], plan: &Plan) -> Result<Vec<(u32, u8)>, Why> {
    plan.halves
        .iter()
        .map(|h| {
            list.iter()
                .position(|e| e.kind == 0 && e.name == h.name && e.index == h.index && h.col < e.cols)
                .map(|id| (id as u32, h.col))
                .ok_or("a half of no element")
        })
        .collect()
}

/// Makes the mesh program `s` send the plan's halves in words.
fn pack_stores(s: &mut Shader, plan: &Plan) -> Result<(), Why> {
    let now = links(s)?;
    let places = places(&s.outputs, plan)?;
    if s.outputs.iter().any(|e| e.name == HALVES) {
        return Err("an element of this name");
    }
    if places.iter().any(|&(id, col)| now.elements[id as usize].fit >> col & 1 == 0) {
        return Err("a number that is no half");
    }
    let mut mesh = s.outputs.clone();
    let holders = plan.declare(&mut mesh)?;
    let m = s.mesh.ok_or("no mesh program")?;
    if mesh_output_bytes(&mesh, &s.prims, m.max_vertices, m.max_primitives) > MESH_OUTPUT_LIMIT {
        return Err("more than a mesh program may declare");
    }
    let accesses = s.m.signature_accesses().ok_or("a signature access at a computed place")?;
    let stores = places
        .iter()
        .map(|&(id, col)| {
            accesses.iter().find(|a| a.code == 171 && (a.id, a.col) == (id, col)).copied().ok_or("no store")
        })
        .collect::<Result<Vec<_>, Why>>()?;
    let together = |p: &[super::bitcode::links::Access]| {
        p.iter().all(|a| (a.block, a.vertex) == (p[0].block, p[0].vertex) && a.value.is_some())
    };
    if !stores.chunks(2).all(together) {
        return Err("two halves written in two places");
    }
    let slots = (0..stores.len().div_ceil(2))
        .map(|w| plan.place(w).ok_or("a word without a place"))
        .collect::<Result<Vec<_>, Why>>()?;
    // From here on nothing fails.
    // What the program writes to the other columns of a register that holds words now, and the
    // pixel program never reads, goes: a float has no place there.
    let taken: Vec<u32> = (plan.holders.iter().zip(&holders))
        .filter_map(|(h, &id)| h.for_element.is_some().then_some(id))
        .collect();
    for a in accesses.iter().filter(|a| a.code == 171 && taken.contains(&a.id)) {
        if !places.contains(&(a.id, a.col)) {
            s.m.take_out(a.block, &[a.inst]);
        }
    }
    s.outputs = mesh;
    let (i32t, f32t, void) = (s.t.i32, s.t.f32, s.t.void);
    for (word, pair) in stores.chunks(2).enumerate() {
        let block = pair[0].block;
        let last = match pair {
            [a, b] if s.m.comes_before(block, a.inst, b.inst) => b.inst,
            _ => pair[0].inst,
        };
        let tail = s.m.cut_before(block, last);
        let at: Vec<Option<(V, bool)>> =
            pair.iter().map(|a| a.value.and_then(|v| s.m.half_place(v))).collect();
        let whole = match at[..] {
            // The title's own number, with both halves in their places.
            [Some((lo, false)), Some((hi, true))] if lo == hi && s.m.type_of(lo) == i32t => Some(lo),
            _ => None,
        };
        let value = whole.unwrap_or_else(|| {
            let mut value = None;
            for (high, a) in pair.iter().enumerate() {
                let v = a.value.expect("checked above");
                let f = if s.m.type_of(v) == f32t { v } else { s.m.cast(block, Cast::Bitcast, v, f32t) };
                // Exact: `f` is a half's value.
                let mut h = s.op(block, "legacyF32ToF16", Attr::ReadNone, i32t, 130, &[f]);
                if high == 1 {
                    let k = s.m.i32(16);
                    h = s.m.bin(block, Bin::Shl, h, k);
                }
                value = Some(match value {
                    Some(lo) => s.m.bin(block, Bin::Or, lo, h),
                    None => h,
                });
            }
            value.expect("a word of at least one half")
        });
        let (holder, col) = (holders[slots[word].0], slots[word].1);
        let args = [
            s.m.i32(holder),
            s.m.i32(0),
            s.m.i8(col),
            value,
            pair[0].vertex.expect("a store of a vertex"),
        ];
        s.op(block, "storeVertexOutput.i32", Attr::NoUnwind, void, 171, &args);
        s.outputs[holder as usize].usage |= 1 << col;
        s.m.put_back(block, tail);
        let gone: Vec<u32> = pair.iter().map(|a| a.inst).collect();
        s.m.take_out(block, &gone);
    }
    for (id, col) in places.into_iter().filter(|p| !taken.contains(&p.0)) {
        s.outputs[id as usize].usage &= !(1 << col);
    }
    Ok(())
}

/// Makes the pixel program `s` take the plan's halves from words.
fn pack_loads(s: &mut Shader, plan: &Plan) -> Result<(), Why> {
    let now = links(s)?;
    let places = places(&s.inputs, plan)?;
    if s.inputs.iter().any(|e| e.name == HALVES) {
        return Err("an element of this name");
    }
    let plain = |&(id, col): &(u32, u8)| {
        let e = &now.elements[id as usize];
        let read = e.used >> col & 1 != 0;
        e.interp == LINEAR && (e.fit >> col & 1 != 0 || !read) && s.inputs[id as usize].comp == 9
    };
    if !places.iter().all(plain) {
        return Err("a number not read as plain interpolation");
    }
    let accesses = s.m.signature_accesses().ok_or("a signature access at a computed place")?;
    // The weights at the pixel's centre: the program's own element, or one more.
    let ours = |e: &SigElement| e.kind == BARYCENTRICS;
    let weights = s.inputs.iter().position(|e| ours(e) && (e.interp == LINEAR || e.usage == 0));
    let known = s.inputs.iter().filter(|e| ours(e)).count();
    match weights {
        Some(id) if s.inputs[id].col != 0 || s.inputs[id].cols < 3 => return Err("weights without all three"),
        None if known >= 2 => return Err("weights of a third mode"),
        _ => {}
    }
    let mut inputs = s.inputs.clone();
    // The rows of this program alone make room for the new ones.
    let (first, rows) = plan.new_rows();
    for e in &mut inputs {
        if let Some(r) = e.row.filter(|&r| r >= first) {
            e.row = Some(r + rows);
        }
    }
    let holders = plan.declare(&mut inputs)?;
    let slots = (0..places.len().div_ceil(2))
        .map(|w| plan.place(w).ok_or("a word without a place"))
        .collect::<Result<Vec<_>, Why>>()?;
    let taken: Vec<u32> = (plan.holders.iter().zip(&holders))
        .filter_map(|(h, &id)| h.for_element.is_some().then_some(id))
        .collect();
    // From here on nothing fails.
    s.inputs = inputs;
    let weights = weights.unwrap_or_else(|| {
        s.inputs.push(SigElement {
            name: "SV_Barycentrics".into(),
            index: known as u32,
            kind: BARYCENTRICS,
            comp: 9,
            interp: LINEAR,
            row: None,
            col: 0,
            cols: 3,
            usage: 0,
            half: false,
        });
        s.inputs.len() - 1
    });
    s.inputs[weights].row = None;
    s.inputs[weights].interp = LINEAR;
    s.inputs[weights].usage |= 0b110;
    s.flags |= flags::BARYCENTRICS;
    let (i32t, f32t) = (s.t.i32, s.t.f32);
    for (n, &(id, col)) in places.iter().enumerate() {
        let (word, high) = (n / 2, n % 2 == 1);
        let (holder, at) = (holders[slots[word].0], slots[word].1);
        if !taken.contains(&id) {
            s.inputs[id as usize].usage &= !(1 << col);
        }
        s.inputs[holder as usize].usage |= 1 << at;
        for a in accesses.iter().filter(|a| a.code == 4 && (a.id, a.col) == (id, col)) {
            let block = a.block;
            let tail = s.m.cut_before(block, a.inst);
            let corner = |s: &mut Shader, k: u8| {
                let args = [s.m.i32(holder), s.m.i32(0), s.m.i8(at), s.m.i8(k)];
                let mut w = s.op(block, "attributeAtVertex.i32", Attr::ReadNone, i32t, 137, &args);
                if high {
                    let k16 = s.m.i32(16);
                    w = s.m.bin(block, Bin::LShr, w, k16);
                }
                s.op(block, "legacyF16ToF32", Attr::ReadNone, f32t, 131, &[w])
            };
            let c = [corner(s, 0), corner(s, 1), corner(s, 2)];
            let mut sum = c[0];
            for k in [1u8, 2] {
                let args = [s.m.i32(weights as u32), s.m.i32(0), s.m.i8(k), s.m.undef(i32t)];
                let w = s.op(block, "loadInput.f32", Attr::ReadNone, f32t, 4, &args);
                let d = s.m.bin(block, Bin::Sub, c[usize::from(k)], c[0]);
                sum = s.op(block, "tertiary.f32", Attr::ReadNone, f32t, 46, &[w, d, sum]);
            }
            s.m.stand_in(block, a.inst, sum);
            s.m.put_back(block, tail);
        }
    }
    Ok(())
}

/// Why a pair keeps its two programs as they are.
#[derive(Debug)]
pub enum Kept {
    /// Nothing to win, or a form this pass does not take: for good.
    No(&'static str),
    /// A translation failed.
    Failed(String),
}

impl From<ShaderError> for Kept {
    fn from(e: ShaderError) -> Self {
        Kept::Failed(e.to_string())
    }
}

/// Both programs of a pair in packed form, as DXIL containers: `mesh` and `pixel` translate
/// the two programs, as they are translated for the pipeline, each time they are called.
/// What the host binds for them does not change (the caller compares it).
pub fn pack<T>(
    mesh: impl Fn() -> Result<T, String>,
    pixel: impl Fn() -> Result<T, String>,
    code: impl Fn(&T) -> &[u8],
    form: Form,
) -> Result<[T; 2], Kept> {
    let plan = plan(&look(&mesh)?, &look(&pixel)?, form).map_err(Kept::No)?;
    let made = [run_plan(&mesh, &plan)?, run_plan(&pixel, &plan)?];
    linked(code(&made[0]), code(&made[1]), &plan)?;
    Ok(made)
}

/// The mesh program of a pair whose pixel program is already written in the packed form:
/// `ordinary` is the build of it that reads plain floats, `packed` the one that reads words.
/// Refused unless `packed` leaves alone exactly the floats its words hold, and reads all else
/// where `ordinary` does.
pub fn pack_mesh<T>(
    mesh: impl Fn() -> Result<T, String>,
    ordinary: &[u8],
    packed: &[u8],
    code: impl Fn(&T) -> &[u8],
) -> Result<T, Kept> {
    let (old, new) = (inputs_of(ordinary)?, inputs_of(packed)?);
    let plan = plan_of(&look(&mesh)?, &old, &new).map_err(Kept::No)?;
    let made = run_plan(&mesh, &plan)?;
    linked(code(&made), packed, &plan)?;
    Ok(made)
}

/// The pixel program of a pair whose mesh program is already written in the packed form:
/// `ordinary` is the build of it that sends plain floats, `packed` the one that sends words. The
/// floats `packed` no longer writes are the halves, by row and then column, two in a word; an
/// element of words stands in the register of one of them, or behind all of them.
pub fn pack_pixel<T>(
    ordinary: &[u8],
    packed: &[u8],
    pixel: impl Fn() -> Result<T, String>,
    code: impl Fn(&T) -> &[u8],
) -> Result<T, Kept> {
    let (old, new) = (outputs_of(ordinary)?, outputs_of(packed)?);
    let plan = plan_behind(&old, &new, &look(&pixel)?).map_err(Kept::No)?;
    let made = run_plan(&pixel, &plan)?;
    linked(packed, code(&made), &plan)?;
    Ok(made)
}

/// Whether a mesh and a pixel program that are both written in the packed form already belong
/// together: `mesh` and `pixel` are each the ordinary build and the packed one.
pub fn fits(mesh: [&[u8]; 2], pixel: [&[u8]; 2]) -> Result<(), Kept> {
    let plan = plan_behind(&outputs_of(mesh[0])?, &outputs_of(mesh[1])?, &inputs_of(pixel[0])?).map_err(Kept::No)?;
    linked(mesh[1], pixel[1], &plan)
}

/// The packing the mesh program with outputs `new` is written in, where its ordinary build has
/// outputs `old`.
fn plan_behind(old: &Links, new: &Links, pixel: &Links) -> Result<Plan, Why> {
    let mut halves: Vec<(u32, u8, Half)> = Vec::new();
    for e in old.elements.iter().filter(|e| e.kind == 0) {
        let sent = match find(&new.elements, e) {
            Some(n) if (n.row, n.col, n.interp) != (e.row, e.col, e.interp) => {
                return Err("a mesh build that sends an element in another place");
            }
            Some(n) => n.used,
            None => 0,
        };
        if sent & !e.used != 0 {
            return Err("a mesh build that sends another float");
        }
        let Some(row) = e.row else { return Err("an element without a register") };
        for col in (0..e.cols).filter(|c| (e.used & !sent) >> c & 1 != 0) {
            halves.push((row, e.col + col, Half { name: e.name.clone(), index: e.index, col }));
        }
    }
    halves.sort_by_key(|h| (h.0, h.1));
    let halves: Vec<Half> = halves.into_iter().map(|h| h.2).collect();
    let mut holders = Vec::new();
    while let Some(h) = new.elements.iter().find(|e| e.name == HALVES && e.index == holders.len() as u32) {
        let row = h.row.ok_or("words without a register")?;
        // (It may declare more columns than it writes: the words are the first of them.)
        let cols = h.used.trailing_ones() as u8;
        if h.interp != CONSTANT || cols == 0 || h.used >> cols != 0 {
            return Err("words in another form");
        }
        let mut here = old.elements.iter().filter(|e| e.row == h.row);
        let for_element = match here.next() {
            None => None,
            Some(e) => {
                if (e.kind, e.col) != (0, h.col) || find(&new.elements, e).is_some() || here.next().is_some() {
                    return Err("words in a register that holds floats still");
                }
                let p = find(&pixel.elements, e).ok_or("a register the pixel program does not have")?;
                let packed = |c: u8| halves.iter().any(|h| (&h.name, h.index, h.col) == (&e.name, e.index, c));
                if p.cols < cols || (0..p.cols).any(|c| p.used >> c & 1 != 0 && !packed(c)) {
                    return Err("words in a register that holds floats still");
                }
                Some((e.name.clone(), e.index))
            }
        };
        holders.push(Holder { row, col: h.col, cols, for_element });
    }
    let room: usize = holders.iter().map(|h| usize::from(h.cols)).sum();
    if halves.is_empty() || room != halves.len().div_ceil(2) {
        return Err("another number of words than halves");
    }
    Ok(Plan { halves, holders })
}

/// The packing the pixel program with inputs `new` is written for, where its ordinary build
/// has inputs `old`.
fn plan_of(mesh: &Links, old: &Links, new: &Links) -> Result<Plan, Why> {
    let (mut halves, _) = halves_of(mesh, old)?;
    // The front of H that `new` no longer reads. (The compiler does not count what a program
    // reads of a corner as read, so the elements of the words do not say how many they hold.)
    let read = |h: &Half| {
        let e = new.elements.iter().find(|e| e.kind == 0 && e.name == h.name && e.index == h.index);
        e.is_some_and(|e| e.used >> h.col & 1 != 0)
    };
    let gone = halves.iter().take_while(|h| !read(h)).count();
    halves.truncate(gone);
    let mut holders = Vec::new();
    while let Some(h) = new.elements.iter().find(|e| e.name == HALVES && e.index == holders.len() as u32) {
        let row = h.row.ok_or("words without a register")?;
        if h.interp != CONSTANT || h.col != 0 {
            return Err("words in another form");
        }
        holders.push(Holder { row, col: h.col, cols: h.cols, for_element: None });
    }
    let words = gone.div_ceil(2);
    let room = |i: usize| holders.get(i / 4).is_some_and(|h: &Holder| i % 4 < usize::from(h.cols));
    if words == 0 || holders.len() != words.div_ceil(4) || !(0..words).all(room) {
        return Err("another number of words than halves");
    }
    let rows_taken = |r: u32| mesh.elements.iter().any(|e| e.row == Some(r));
    if holders.iter().any(|h| rows_taken(h.row)) {
        return Err("words in a row of the mesh program's");
    }
    for e in &mesh.elements {
        let (o, n) = (find(&old.elements, e), find(&new.elements, e));
        let Some(o) = o else {
            if n.is_some() {
                return Err("a pixel build that reads another element");
            }
            continue;
        };
        let packed = halves
            .iter()
            .filter(|h| h.name == e.name && h.index == e.index)
            .fold(0u8, |m, h| m | 1 << h.col);
        let packed = if e.kind == 0 { packed } else { 0 };
        let used = n.map_or(0, |n| n.used);
        let same = n.is_none_or(|n| (n.row, n.col, n.cols, n.interp) == (o.row, o.col, o.cols, o.interp));
        if used != o.used & !packed || !same {
            return Err("a pixel build that reads other floats than this packing leaves");
        }
    }
    Ok(Plan { halves, holders })
}

/// What the program `translate` makes sends or takes.
fn look<T>(translate: &impl Fn() -> Result<T, String>) -> Result<Links, Kept> {
    let (made, job) = with_job(Job::Look(None), translate);
    made.map_err(Kept::Failed)?;
    match job {
        Some(Job::Look(Some(found))) => found.map_err(Kept::No),
        _ => Err(Kept::No("the clean-up is off")),
    }
}

/// The program `translate` makes, packed as `plan` says.
fn run_plan<T>(translate: &impl Fn() -> Result<T, String>, plan: &Plan) -> Result<T, Kept> {
    let (made, job) = with_job(Job::Pack(plan.clone(), None), translate);
    let made = made.map_err(Kept::Failed)?;
    match job {
        Some(Job::Pack(_, Some(done))) => done.map(|()| made).map_err(Kept::No),
        _ => Err(Kept::No("the clean-up is off")),
    }
}

/// The columns of an `ISG1`/`OSG1` part's elements that are read, or may be written.
fn used_columns(part: &[u8], input: bool) -> Vec<u8> {
    let base = 8;
    let count = crate::dxbc::u32_at(part, 0).unwrap_or(0) as usize;
    (0..count)
        .map(|i| {
            let at = base + 32 * i;
            let (mask, rw) = (part.get(at + 24).copied().unwrap_or(0), part.get(at + 25).copied().unwrap_or(0));
            let used = if input { rw } else { !rw & 0xf };
            (used & mask) >> mask.trailing_zeros().min(3)
        })
        .collect()
}

/// The inputs of the finished pixel program `dxil`, as [`Links`]. Every read counts as plain:
/// what its code does with a float is the business of who wrote both its builds.
fn inputs_of(dxil: &[u8]) -> Result<Links, Kept> {
    signature_of(dxil, true)
}

/// The outputs of the finished mesh program `dxil`, as [`Links`].
fn outputs_of(dxil: &[u8]) -> Result<Links, Kept> {
    signature_of(dxil, false)
}

fn signature_of(dxil: &[u8], input: bool) -> Result<Links, Kept> {
    let c = Container::parse(dxil)?;
    let part = if input { FourCC::ISG1 } else { FourCC::OSG1 };
    let part = c.part(part).ok_or(Kept::No("no signature"))?;
    let psv = c.part(FourCC::PSV0).ok_or(Kept::No("no interpolation modes"))?;
    let modes = super::psv_interps(psv.data, input).ok_or(Kept::No("no interpolation modes"))?;
    let elements = super::signature(part.data)?
        .into_iter()
        .zip(used_columns(part.data, input))
        .map(|(e, used)| Element {
            interp: e.row.and_then(|r| modes.get(&(true, r, e.col, 0))).copied().unwrap_or(0),
            name: e.name,
            index: e.index,
            kind: e.kind,
            row: e.row,
            col: e.col,
            cols: e.cols,
            used,
            fit: used,
            home: [None; 4],
        })
        .collect();
    Ok(Links { elements, vertices: 0, shared: false })
}

/// Whether the signatures of two finished programs leave room for a step at all: if every float
/// the pixel program `pixel` interpolates were a half. (Every mesh program of the title declares
/// 128 vertices.) Or, for [`Form::Whole`], if it interpolates enough floats. Cheap, and true for
/// all pairs [`pack`] would make.
pub fn may_gain(mesh: &[u8], pixel: &[u8], form: Form) -> bool {
    let sent = || -> Result<Vec<SigElement>, Kept> {
        let c = Container::parse(mesh)?;
        Ok(super::signature(c.part(FourCC::OSG1).ok_or(Kept::No("no signature"))?.data)?)
    };
    let (Ok(sent), Ok(taken)) = (sent(), inputs_of(pixel)) else {
        return false;
    };
    let (mut numbers, mut floats) = (0, 0);
    for o in &sent {
        if o.kind != 0 {
            numbers += u32::from(o.cols);
        } else if let Some(p) = taken.elements.iter().find(|p| p.kind == 0 && p.name == o.name && p.index == o.index) {
            numbers += p.used.count_ones();
            if p.interp == LINEAR {
                floats += p.used.count_ones();
            }
        }
    }
    let of = |n| groups(n, 128, false).min(MOST_GROUPS);
    of(numbers - floats / 2) > of(numbers) || form == Form::Whole && floats as usize >= WHOLE_HALVES
}

/// Checks the finished pair: each float or integer the pixel program takes is one the mesh
/// program declares in the same place, the words are written and read by both, and the packed
/// floats by neither.
fn linked(mesh: &[u8], pixel: &[u8], plan: &Plan) -> Result<(), Kept> {
    let side = |dxil: &[u8], fourcc, input| -> Result<Vec<(SigElement, u8)>, Kept> {
        let c = Container::parse(dxil)?;
        let part = c.part(fourcc).ok_or(Kept::No("no signature"))?;
        Ok(super::signature(part.data)?.into_iter().zip(used_columns(part.data, input)).collect())
    };
    let (outs, ins) = (side(mesh, FourCC::OSG1, false)?, side(pixel, FourCC::ISG1, true)?);
    let mut words = 0;
    for (e, used) in ins.iter().filter(|(e, _)| e.kind == 0) {
        let Some((o, sent)) = outs.iter().find(|(o, _)| o.kind == 0 && o.name == e.name && o.index == e.index) else {
            return Err(Kept::No("a pixel input nothing sends"));
        };
        if (o.row, o.col) != (e.row, e.col) || o.cols < e.cols {
            return Err(Kept::No("a pixel input in another place"));
        }
        if e.name == HALVES {
            if used & !sent != 0 {
                return Err(Kept::No("a word nothing writes"));
            }
            words += sent.count_ones() as usize;
        }
        let packed = |h: &&Half| h.name == e.name && h.index == e.index;
        if plan.halves.iter().filter(packed).any(|h| (used | sent) >> h.col & 1 != 0) {
            return Err(Kept::No("a packed float still sent or read"));
        }
    }
    if words != plan.words() {
        return Err(Kept::No("words left out"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::bitcode::Term;
    use super::super::shader::Mesh;
    use super::*;

    fn element(name: &str, index: u32, kind: u8, comp: u8, interp: u8, row: u32, cols: u8) -> SigElement {
        SigElement { name: name.into(), index, kind, comp, interp, row: Some(row), col: 0, cols, usage: 0, half: false }
    }

    /// Position, then `n` rows of four floats, the first `half` of their numbers the halves of
    /// words. `twice` writes the first of them again on a second way through the program.
    fn mesh(n: u32, half: usize, twice: bool) -> Shader {
        let mut s = Shader::new(false);
        s.threads = Some([128, 1, 1]);
        s.mesh = Some(Mesh { max_vertices: 128, max_primitives: 128, topology: 2 });
        s.outputs.push(element("SV_Position", 0, 3, 9, 4, 0, 4));
        for i in 0..n {
            s.outputs.push(element("TEXCOORD", i, 0, 9, 2, 1 + i, 4));
        }
        let (b, i32t, f32t, void) = (s.entry, s.t.i32, s.t.f32, s.t.void);
        let k = s.m.i32(128);
        s.op(b, "setMeshOutputCounts", Attr::NoUnwind, void, 168, &[k, k]);
        let lane = s.op(b, "flattenedThreadIdInGroup.i32", Attr::ReadNone, i32t, 96, &[]);
        let store = |s: &mut Shader, b: usize, id: u32, col: u8, v: V| {
            s.outputs[id as usize].usage |= 1 << col;
            let args = [s.m.i32(id), s.m.i32(0), s.m.i8(col), v, lane];
            s.op(b, "storeVertexOutput.f32", Attr::NoUnwind, void, 171, &args);
        };
        for col in 0..4 {
            let v = s.m.cast(b, Cast::UiToFp, lane, f32t);
            store(&mut s, b, 0, col, v);
        }
        let mut first = None;
        for i in 0..4 * n as usize {
            // Two halves of one word, then of the next: what the title packs.
            let k = s.m.i32(0x9e37_79b1u32.wrapping_mul(i as u32 / 2 + 1));
            let word = s.m.bin(b, Bin::Mul, lane, k);
            let v = if i < half {
                let k16 = s.m.i32(16);
                let h = if i % 2 == 1 { s.m.bin(b, Bin::LShr, word, k16) } else { word };
                s.op(b, "legacyF16ToF32", Attr::ReadNone, f32t, 131, &[h])
            } else {
                let k = s.m.i32(i as u32);
                let x = s.m.bin(b, Bin::Add, word, k);
                s.m.cast(b, Cast::UiToFp, x, f32t)
            };
            first.get_or_insert(v);
            store(&mut s, b, 1 + i as u32 / 4, (i % 4) as u8, v);
        }
        let z = s.m.i32(0);
        s.op(b, "emitIndices", Attr::NoUnwind, void, 169, &[lane, z, z, z]);
        if twice {
            let (then, join) = (s.m.new_block(), s.m.new_block());
            let seven = s.m.i32(7);
            let c = s.m.cmp(b, super::super::bitcode::pred::IULT, lane, seven);
            s.m.terminate(b, Term::CondBr(c, then, join));
            store(&mut s, then, 1, 0, first.unwrap());
            s.m.terminate(then, Term::Br(join));
            s.m.terminate(join, Term::Ret);
        } else {
            s.m.terminate(b, Term::Ret);
        }
        s
    }

    /// Reads all of `n` rows and the front face behind them, and writes a sum.
    fn pixel(n: u32, interp: u8) -> Shader {
        let mut s = Shader::new(true);
        s.inputs.push(element("SV_Position", 0, 3, 9, 4, 0, 4));
        for i in 0..n {
            s.inputs.push(element("TEXCOORD", i, 0, 9, interp, 1 + i, 4));
        }
        s.inputs.push(element("SV_IsFrontFace", 0, 13, 5, 1, 1 + n, 1));
        s.outputs.push(element("SV_Target", 0, 16, 9, 0, 0, 4));
        let (b, i32t, f32t, void) = (s.entry, s.t.i32, s.t.f32, s.t.void);
        let load = |s: &mut Shader, id: u32, col: u8, int: bool| {
            s.inputs[id as usize].usage |= 1 << col;
            let args = [s.m.i32(id), s.m.i32(0), s.m.i8(col), s.m.undef(i32t)];
            let (name, ty) = if int { ("loadInput.i32", i32t) } else { ("loadInput.f32", f32t) };
            s.op(b, name, Attr::ReadNone, ty, 4, &args)
        };
        let front = load(&mut s, 1 + n, 0, true);
        let mut sum = s.m.cast(b, Cast::UiToFp, front, f32t);
        for i in 0..4 * n {
            let v = load(&mut s, 1 + i / 4, (i % 4) as u8, false);
            sum = s.m.bin(b, Bin::Add, sum, v);
        }
        for col in 0..4u8 {
            s.outputs[0].usage |= 1 << col;
            let args = [s.m.i32(0), s.m.i32(0), s.m.i8(col), sum];
            s.op(b, "storeOutput.f32", Attr::NoUnwind, void, 5, &args);
        }
        s.m.terminate(b, Term::Ret);
        s
    }

    fn bytes(c: &Vec<u8>) -> &[u8] {
        c
    }

    fn packed(n: u32, half: usize) -> Result<[Vec<u8>; 2], Kept> {
        pack(|| Ok(mesh(n, half, false).finish()), || Ok(pixel(n, 2).finish()), bytes, Form::Step)
    }

    fn whole(n: u32, half: usize, twice: bool) -> Result<[Vec<u8>; 2], Kept> {
        pack(|| Ok(mesh(n, half, twice).finish()), || Ok(pixel(n, 2).finish()), bytes, Form::Whole)
    }

    fn validate(dxil: &mut [u8]) {
        use super::super::validator::Validator;
        match Validator::load(Validator::default_path().as_deref()) {
            Ok(mut v) => v.validate(dxil).expect("dxil.dll accepts the packed program"),
            Err(e) => eprintln!("no dxil.dll ({e}): skipped validation"),
        }
    }

    type Row = (String, u32, Option<u32>, u8, u8);

    fn rows(dxil: &[u8], part: FourCC, input: bool) -> Vec<Row> {
        let c = Container::parse(dxil).unwrap();
        let part = c.part(part).unwrap().data;
        let used = used_columns(part, input);
        let elements = super::super::signature(part).unwrap();
        elements.into_iter().zip(used).map(|(e, used)| (e.name, e.index, e.row, e.cols, used)).collect()
    }

    #[test]
    fn groups_a_core_holds() {
        let of = |n| groups(n, 128, false);
        assert_eq!([18, 19, 23, 24, 31, 32, 47, 48].map(of), [5, 4, 4, 3, 3, 2, 2, 1]);
        assert_eq!([22, 23, 30, 31, 46, 47].map(|n| groups(n, 128, true)), [4, 3, 3, 2, 2, 1]);
    }

    /// 4 + 24 numbers are one group fewer than 4 + 19: five words of the twelve there are.
    #[test]
    fn a_pair_takes_as_few_words_as_the_step_needs() {
        let [mut ms, mut ps] = packed(6, 24).expect("packs");
        let outs = rows(&ms, FourCC::OSG1, false);
        let ins = rows(&ps, FourCC::ISG1, true);
        for sig in [&outs, &ins] {
            let of = |name: &str, i: u32| sig.iter().find(|e| e.0 == name && e.1 == i).cloned().unwrap();
            assert_eq!(of(HALVES, 0), (HALVES.to_owned(), 0, Some(7), 4, 0b1111));
            assert_eq!(of(HALVES, 1), (HALVES.to_owned(), 1, Some(8), 1, 0b1));
            // Ten floats are gone: the first two rows, and two of the third.
            assert_eq!([0, 1, 2, 3].map(|i| of("TEXCOORD", i).4), [0, 0, 0b1100, 0b1111]);
        }
        assert_eq!(ins.iter().find(|e| e.0 == "SV_IsFrontFace").unwrap().2, Some(9));
        validate(&mut ms);
        validate(&mut ps);
    }

    /// A front face in a free column of a linked row stays in it.
    #[test]
    fn a_front_face_beside_a_linked_element_stays() {
        let mesh = || {
            let mut s = mesh(6, 24, false);
            s.outputs.push(element("TEXCOORD", 6, 0, 5, 1, 7, 2));
            Ok(s.finish())
        };
        let pixel = || {
            let mut s = pixel(6, 2);
            let face = s.inputs.iter_mut().find(|e| e.kind == 13).unwrap();
            (face.row, face.col) = (Some(7), 2);
            Ok(s.finish())
        };
        let [_, mut ps] = pack(mesh, pixel, bytes, Form::Step).expect("packs");
        let ins = rows(&ps, FourCC::ISG1, true);
        let at = |name: &str| ins.iter().find(|e| e.0 == name).unwrap().2;
        assert_eq!((at("SV_IsFrontFace"), at(HALVES)), (Some(7), Some(8)));
        validate(&mut ps);
    }

    /// Packing twice gives the same bytes, and a program that is only looked at is what it is
    /// without this pass.
    #[test]
    fn looking_changes_nothing_and_packing_is_the_same_each_time() {
        let plain = mesh(6, 24, false).finish();
        let (looked, job) = with_job(Job::Look(None), || mesh(6, 24, false).finish());
        assert!(matches!(job, Some(Job::Look(Some(Ok(_))))));
        assert!(plain == looked);
        let (a, b) = (packed(6, 24).unwrap(), packed(6, 24).unwrap());
        assert!(a == b && a[0] != plain);
        assert!(plain == mesh(6, 24, false).finish());
    }

    #[test]
    fn pairs_without_a_step_keep_their_programs() {
        let no = |r: Result<[Vec<u8>; 2], Kept>| matches!(r, Err(Kept::No(_)));
        // Four groups already; one half too few; none.
        assert!(no(packed(4, 16)));
        let may = |n, half, form| may_gain(&mesh(n, half, false).finish(), &pixel(n, 2).finish(), form);
        assert!(!may(4, 16, Form::Step) && may(4, 16, Form::Whole));
        assert!(may(6, 24, Form::Step));
        assert!(no(packed(6, 9)));
        assert!(no(packed(6, 0)));
        assert!(packed(6, 10).is_ok());
        // Read flat: not this pass's.
        assert!(no(pack(|| Ok(mesh(6, 24, false).finish()), || Ok(pixel(6, 1).finish()), bytes, Form::Whole)));
    }

    /// The float written on two ways through the program stays; ten others are enough.
    #[test]
    fn a_float_written_twice_is_left_alone() {
        let pair = |half| {
            pack(|| Ok(mesh(6, half, true).finish()), || Ok(pixel(6, 2).finish()), bytes, Form::Step)
        };
        assert!(matches!(pair(10), Err(Kept::No(_))));
        let [ms, _] = pair(11).expect("ten others");
        assert_eq!(rows(&ms, FourCC::OSG1, false)[1].4, 1);
    }

    /// All halves, in the registers they leave: nothing more is declared than before.
    #[test]
    fn the_whole_form_takes_the_registers_of_the_floats() {
        // Sixteen halves: eight words in the first two rows.
        let [mut ms, mut ps] = whole(5, 16, false).expect("packs");
        for (sig, input) in [(rows(&ms, FourCC::OSG1, false), false), (rows(&ps, FourCC::ISG1, true), true)] {
            let of = |name: &str, i: u32| sig.iter().find(|e| e.0 == name && e.1 == i).cloned();
            assert_eq!(of(HALVES, 0), Some((HALVES.to_owned(), 0, Some(1), 4, 0b1111)), "{input}");
            assert_eq!(of(HALVES, 1), Some((HALVES.to_owned(), 1, Some(2), 4, 0b1111)), "{input}");
            assert_eq!((of(HALVES, 2), of("TEXCOORD", 0), of("TEXCOORD", 1)), (None, None, None), "{input}");
            assert_eq!([2, 3, 4].map(|i| of("TEXCOORD", i).unwrap().4), [0, 0, 0b1111], "{input}");
        }
        assert_eq!(rows(&ps, FourCC::ISG1, true).iter().find(|e| e.0 == "SV_IsFrontFace").unwrap().2, Some(6));
        validate(&mut ms);
        validate(&mut ps);
        // Eleven halves: ten go, and the register the last stands in keeps its floats.
        let [mut ms, mut ps] = whole(5, 11, false).expect("packs");
        let outs = rows(&ms, FourCC::OSG1, false);
        let used = |name: &str, i: u32| outs.iter().find(|e| e.0 == name && e.1 == i).map(|e| (e.2, e.4));
        assert_eq!([0, 1].map(|i| used(HALVES, i)), [Some((Some(1), 0b1111)), Some((Some(2), 0b1))]);
        assert_eq!(used("TEXCOORD", 2), Some((Some(3), 0b1100)));
        validate(&mut ms);
        validate(&mut ps);
        // Too few for this form, and four groups already: as they are.
        assert!(matches!(whole(4, 7, false), Err(Kept::No(_))));
        // A float written on two ways is no part of it; its register stays.
        let [mut ms, _] = whole(5, 13, true).expect("packs");
        assert_eq!(rows(&ms, FourCC::OSG1, false)[1], ("TEXCOORD".to_owned(), 0, Some(1), 4, 0b0001));
        validate(&mut ms);
    }

    /// The pixel program made behind a mesh build that is written so already is the one [`pack`]
    /// makes; a build that is not of this form is refused.
    #[test]
    fn a_pixel_program_follows_a_mesh_build_of_the_same_form() {
        let make = || Ok(pixel(5, 2).finish());
        let [ms, ps] = whole(5, 16, false).unwrap();
        let ordinary = mesh(5, 16, false).finish();
        assert!(pack_pixel(&ordinary, &ms, make, bytes).expect("follows") == ps);
        let plain = pixel(5, 2).finish();
        assert!(fits([&ordinary, &ms], [&plain, &ps]).is_ok());
        assert!(fits([&ordinary, &ms], [&plain, &plain]).is_err() && fits([&ordinary, &ordinary], [&plain, &ps]).is_err());
        assert!(pack_pixel(&ordinary, &ordinary, make, bytes).is_err());
        assert!(pack_pixel(&ordinary, &ms, || Ok(pixel(1, 2).finish()), bytes).is_err());
    }

    /// A column of a taken register that the pixel program never reads is written no more.
    #[test]
    fn a_float_nobody_reads_makes_room_for_words() {
        let pixel = || {
            let mut s = pixel(5, 2);
            // The load of the first row's last column reads the next row's.
            let reads = s.m.signature_accesses().unwrap();
            let gone = reads.iter().find(|a| (a.code, a.id, a.col) == (4, 1, 3)).unwrap().inst;
            let next = s.m.i32(2);
            s.m.set_element(gone, next);
            s.inputs[1].usage &= !(1 << 3);
            Ok(s.finish())
        };
        let [mut ms, mut ps] =
            pack(|| Ok(mesh(5, 16, false).finish()), pixel, bytes, Form::Whole).expect("packs");
        // Fifteen halves are read: fourteen go, in seven words.
        let outs = rows(&ms, FourCC::OSG1, false);
        assert_eq!(outs.iter().filter(|e| e.0 == HALVES).map(|e| e.4.count_ones()).sum::<u32>(), 7);
        assert!(!outs.iter().any(|e| e.0 == "TEXCOORD" && e.1 == 0));
        validate(&mut ms);
        validate(&mut ps);
    }

    /// A pixel program behind a mesh build whose words stand behind all floats, as the step's do.
    #[test]
    fn a_pixel_program_follows_words_behind_the_floats() {
        let make = || Ok(pixel(6, 2).finish());
        let [ms, ps] = packed(6, 24).unwrap();
        let ordinary = mesh(6, 24, false).finish();
        assert!(pack_pixel(&ordinary, &ms, make, bytes).expect("follows") == ps);
    }

    /// The mesh program made for a pixel build that is written so already is the one [`pack`]
    /// makes; a build that still reads a packed float, or reads another, is refused.
    #[test]
    fn a_mesh_program_follows_a_pixel_build_of_the_same_form() {
        let make = || Ok(mesh(6, 24, false).finish());
        let [ms, ps] = packed(6, 24).unwrap();
        let ordinary = pixel(6, 2).finish();
        assert!(pack_mesh(make, &ordinary, &ps, bytes).expect("follows") == ms);
        assert!(pack_mesh(make, &ordinary, &ordinary, bytes).is_err());
        // A compiler that does not say which words are read.
        let (ms_links, old, mut new) =
            (look(&make).unwrap(), inputs_of(&ordinary).unwrap(), inputs_of(&ps).unwrap());
        let said = plan_of(&ms_links, &old, &new).unwrap();
        assert_eq!((said.halves.len(), said.holders.len()), (10, 2));
        for e in new.elements.iter_mut().filter(|e| e.name == HALVES) {
            e.used = 0;
        }
        assert_eq!(plan_of(&ms_links, &old, &new), Ok(said));
        // One of the front is read after all.
        new.elements.iter_mut().find(|e| e.name == "TEXCOORD" && e.index == 1).unwrap().used = 1;
        assert!(plan_of(&ms_links, &old, &new).is_err());
        let fewer = pixel(5, 2).finish();
        assert!(pack_mesh(make, &fewer, &ps, bytes).is_err());
    }
}
