//! The compute bindings just recorded, for the first few sightings of a PT pass.
//! A child of recorder so this can inspect its caches through &self. In particular
//! never call cell, slot_of, bring or words here: even a lookup can make a view.
use std::collections::BTreeMap;

use super::{NONE, NULL, Pipe, Plan, Recorder, Roots, SYSTEM, Says, Shape, Source, Space, TITLE, What, WordsAt, get, peek};
use super::super::{decode, views::SLOTS};
use windows::core::Interface;

type Entries = BTreeMap<(u8, u32), Vec<String>>;

fn add(entries: &mut Entries, slot: u8, entry: u32, name: String) {
    entries.entry((slot, entry)).or_default().push(name);
}

// Title coordinates, never inferred from a run's offset. Even the same register
// can mean different things in the two gathers. Hints are not binding decisions.
fn role(hash: u64, slot: u8, entry: u32) -> &'static str {
    match (hash, slot, entry) {
        (0xf22a_76fc_b967_ee59, 1, 1) => "scene-far",
        (0xf22a_76fc_b967_ee59, 1, 3) => "scene-near",
        (0xf22a_76fc_b967_ee59, 1, 6) => "volumes",
        (0xf22a_76fc_b967_ee59, 0, 19) => "material-records",
        (0xf22a_76fc_b967_ee59, 1, 0) => "probe-ray-list",
        (0x3273_8648_a576_fea0, 0, 81 | 2 | 83 | 68) => "materials",
        (0x008f_3e09_ac72_b1e0, 1, 7) => "instances",
        (0xa1b2_0bc4_7e3c_9597, 1, 1) => "scene-far",
        (0xa1b2_0bc4_7e3c_9597 | 0x559d_9f01_84e1_5fe3, 1, 3) => "scene-near",
        (0xa1b2_0bc4_7e3c_9597, 0, 8) => "sun-records",
        (0xa1b2_0bc4_7e3c_9597, 0, 1 | 21) => "sun-tree",
        (0x191e_caed_66ee_a3b1, 1, 0) => "sun-light",
        (0x191e_caed_66ee_a3b1, 1, 8) => "sun-position",
        (0x191e_caed_66ee_a3b1, 0, 63) => "sun-mask",
        (0x191e_caed_66ee_a3b1, 0, 62) => "sun-colour",
        (0x191e_caed_66ee_a3b1 | 0x559d_9f01_84e1_5fe3, 1, 4) => "saved-view",
        (0x191e_caed_66ee_a3b1, 0, 42) | (0x559d_9f01_84e1_5fe3, 0, 110) => "saved-depth",
        (0x191e_caed_66ee_a3b1, 0, 52) | (0x559d_9f01_84e1_5fe3, 0, 146) => "saved-normal",
        (0xa53a_7977_fe76_2268, 0, 25) => "lamps",
        (0xa53a_7977_fe76_2268, 0, 27) => "lamp-colours",
        (0xa53a_7977_fe76_2268, 0, 31) => "lamp-grid",
        (0xa53a_7977_fe76_2268, 1, 1) => "sun-buffer",
        (0xa53a_7977_fe76_2268, 0, 17) => "exposure",
        (0xa53a_7977_fe76_2268, 0, 20) => "lamp-frame",
        (0xa53a_7977_fe76_2268, 1, 15) => "lamp-view",
        (0x307e_048e_4cdd_99d4, 1, 1) => "lamp-tiles",
        (0x2cc4_c197_ee29_e291, 1, 4) => "reflection-indirect",
        (0x2cc4_c197_ee29_e291, 1, 2 | 6 | 8 | 11) => "reflection-lists",
        (0x7168_dd78_1ca7_efb9, 1, 18) => "saved-view",
        (0x7168_dd78_1ca7_efb9, 1, 0 | 10..=12) => "reflection-ray-list",
        (0x7168_dd78_1ca7_efb9, 1, 13..=17) => "reflection-rays",
        (0x2dc3_64df_5d32_78b8 | 0x940c_2635_dc13_12f4, s, e) => match (s, e) {
            (0, 86) => "depth",
            (0, 94) => "alternate-depth",
            (0, 100) => "bent",
            (1, 5) => "normal",
            (1, 17) => "view",
            (1, 14 | 15) => "gather-diffuse",
            (1, 12 | 13) => "gather-specular",
            _ => "",
        },
        (0x34fb_51b8_a031_2e82, 1, e) => match e {
            16 => "history-depth",
            18 => "history-normal",
            20 => "transmission-packed",
            21 => "transmission-float",
            22 => "light-float",
            23 => "light-packed",
            19 | 24 | 25 => "specular",
            26 => "half-light",
            27 => "view",
            _ => "",
        },
        (0x7188_3e40_620a_567a | 0x9a33_a94e_2820_9a2f, 1, 16 | 18) => "mirror-output",
        _ => "",
    }
}

fn shape(words: &[u32; 14]) -> String {
    let s = Shape::of(words);
    format!("dim={} fmt={} size={}x{} depth={} array={} mips={} samples={} flags={:#x}",
        s.dimension, s.format, s.width, s.height, s.depth, s.slices(), s.mips, s.samples, words[12])
}

fn texture(words: &[u32; 14], desc: Option<&[u32; 10]>, unordered: bool) -> String {
    let s = Shape::of(words);
    let Some(d) = desc else { return shape(words) };
    match decode::part(d, unordered, s.mips, s.depth, s.volume()) {
        Some(p) => format!("{} range={p:?}", shape(words)),
        None => format!("{} range=unknown(invalid subresource or view dimension)", shape(words)),
    }
}

fn view(desc: Option<&[u32]>) -> String {
    match desc {
        Some(d) => format!("viewFmt={} viewDim={} desc={d:x?}", d[0], d[1]),
        None => "view=whole".into(),
    }
}

// A root address carries no resource length. Report the containing window
// separately, never as a view size.
fn window(space: &Space, address: u64) -> String {
    if !Space::holds(address, 1) || space.place(address).is_none() {
        return "window=unmapped".into();
    }
    format!("windowRoom={}", space.room(address))
}

impl Recorder {
    fn pt_param(&self, param: u32) -> Option<u64> {
        let set = &self.sets[1];
        (param < 64 && set.valid & (1u64 << param) != 0).then(|| set.values[param as usize])
    }

    fn pt_root(&self, param: u32) -> String {
        match self.pt_param(param) {
            Some(va) if va == self.r.nothing.va => format!("p{param}=dummy({va:#x})"),
            Some(va) => format!("p{param}={va:#x}"),
            None => format!("p{param}=unset"),
        }
    }

    /// # Safety
    /// Called on the recording thread while the dispatch owns its inputs.
    /// Only inspect stable CPU constants or CPU-only indirect arguments.
    unsafe fn pt_first(&self, address: u64, bytes: u64, indirect: bool) -> String {
        let space = &self.r.space;
        let len = bytes.min(if indirect { 12 } else { 16 }) & !3;
        if len == 0 {
            return "unavailable(no whole word)".into();
        }
        if !Space::holds(address, len) || !space.backed(address, len) {
            return "unavailable(no complete mapping)".into();
        }
        let constants = !indirect && space.in_arena(address) && space.in_arena(address + len - 1);
        if !constants && space.only_ours(address, len).is_none() {
            return "unavailable(GPU or unproven CPU ownership)".into();
        }
        let mut data = [0u32; 4];
        // SAFETY: the caller's stable bindings, checked range, at most 16 bytes.
        if !unsafe { space.read(address, data.as_mut_ptr().cast(), len) } {
            return "unavailable(mapping lost)".into();
        }
        let words = &data[..(len / 4) as usize];
        if indirect { format!("{words:?}") } else { format!("{words:08x?}") }
    }

    /// # Safety
    /// As for dispatch. Only entries in a bound table may be inspected.
    unsafe fn pt_entry(&self, roots: &Roots, slot: u8, entry: u32) -> String {
        let Some(i) = roots.table_at(slot) else { return "missing(table absent)".into() };
        let table = &self.tables[1][i];
        let r = &self.r;
        let (record, heap, short) = if table.run != NONE {
            let Some(place) = table.run.checked_add(entry).filter(|&p| p < TITLE) else {
                return "missing(outside persistent heap)".into();
            };
            // SAFETY: same stable heap base as Recorder::cell, without resolving a cell.
            let first = unsafe { get::<u64>(r.engine.views) };
            if first == 0 {
                return "missing(no persistent base)".into();
            }
            (first + 32 * u64::from(place), r.views.of(place), 0)
        } else {
            let Some(c) = table.cells.get(entry as usize) else { return "missing(outside transient table)".into() };
            (c.record, if c.known { c.slot } else { NONE }, c.short)
        };
        if record == 0 {
            return "null(no record)".into();
        }
        let mut text = format!("rec={record:#x}");
        if heap < SLOTS {
            text.push_str(&format!(" heap={heap} shiftDW={} plain={:#x} packed={:#x}",
                r.views.shift(heap), r.views.word(heap, false), r.views.word(heap, true)));
            if heap == NULL {
                text.push_str(" null-slot");
            }
        } else {
            text.push_str(&format!(" heap=unresolved short={short:#x}"));
        }
        // SAFETY: the bound record has the same lifetime as in Recorder::says.
        let Some(says) = (unsafe { r.views.read(record) }) else {
            return format!("{text} missing(unwritten or undecodable record)");
        };
        let unordered = matches!(&says, Says::Unordered { .. } | Says::Placed { unordered: true, .. });
        let kind = if unordered { "UAV" } else { "SRV" };
        match says {
            Says::Constant { address, size } => {
                let at = r.space.title_address(address);
                // SAFETY: the caller's bound constant data.
                let first = unsafe { self.pt_first(at, u64::from(size), false) };
                return format!("{text} CBV title={at:#x} bytes={size} first={first}");
            }
            Says::Shader { resource, desc } | Says::Unordered { resource, desc } => {
                text.push_str(&format!(" {kind} obj={:#x}/{} {}", resource.object, resource.turn, view(desc.as_ref().map(|d| &d[..]))));
                if let Some(d) = desc && d[1] == 11 && !unordered {
                    return format!("{text} AS named={:#x}", u64::from(d[4]) | u64::from(d[5]) << 32);
                }
                match resource.what() {
                    Some(What::Buffer { address, bytes }) => text.push_str(&format!(" buffer={address:#x} capacity={bytes}")),
                    Some(What::Texture { desc: words, address }) => text.push_str(&format!(" texture={address:#x} {}", texture(&words, desc.as_ref(), unordered))),
                    None => return format!("{text} missing(null or stale object)"),
                }
            }
            Says::Placed { resource, desc, .. } => {
                let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
                text.push_str(&format!(" {kind} placed={address:#x} {}", view(Some(&desc[..10]))));
                if desc[1] == 11 && !unordered {
                    return format!("{text} AS named={:#x}", u64::from(desc[4]) | u64::from(desc[5]) << 32);
                }
                if resource[0] != 1 {
                    let mut d = [0; 10];
                    d.copy_from_slice(&desc[..10]);
                    text.push_str(&format!(" {}", texture(&resource, Some(&d), unordered)));
                }
            }
        }
        // SAFETY: same record, including the range of a placed buffer.
        if let Some((address, len)) = unsafe { r.views.bytes_shown(record) } {
            return format!("{text} title={address:#x} bytes={len}");
        }
        // SAFETY: same live record. A file can have a resident view with no Tex.
        let title = unsafe { r.texture_of_record(record) };
        let shown = if heap < TITLE { r.views.texture_shown(heap) } else { None };
        if let Some(t) = &title {
            text.push_str(&format!(" tex{}", t.id));
        }
        let resource = match shown {
            Some((t, resource)) => {
                text.push_str(&t.map_or_else(|| " shown=file".to_owned(), |t| format!(" shown=tex{}", t.id)));
                resource
            }
            None => match title {
                Some(t) => t.resource.clone(),
                None => return format!("{text} native=unresolved(no tracked texture or byte range)"),
            },
        };
        // SAFETY: a query of the resource retained above.
        let d = unsafe { resource.GetDesc() };
        format!("{text} native={:p} fmt={} size={}x{} depthOrArray={} mips={} flags={:#x}",
            resource.as_raw(), d.Format.0, d.Width, d.Height, d.DepthOrArraySize, d.MipLevels, d.Flags.0)
    }

    /// # Safety
    /// As for dispatch, before any other call of the engine on this context.
    unsafe fn pt_bindings(&self, hash: u64, pipe: Pipe, plan: &Plan) -> String {
        // SAFETY: the dispatch just set this pipe's arguments.
        let Some(roots) = (unsafe { pipe.roots(self.ctx) }) else { return "missing(no title roots)".into() };
        let set = &self.sets[1];
        let mut text = format!("signature={:#x} dwords={} roots={roots:?} poolVA={:#x}", set.signature, plan.dwords, self.r.rays.pool());
        let mut entries = Entries::new();
        let mut tables = Vec::new();
        if let Some(p) = plan.system {
            text.push_str(&format!(" system(t252..255)={} heap={SYSTEM}", self.pt_root(p)));
        }
        for &(slot, entry) in &plan.slot_entries {
            add(&mut entries, slot, entry, "heap-index".into());
        }
        let (_, _, shader, unordered) = pipe.values();
        for stage in &plan.stages {
            text.push_str(&format!(" stage={:?} halves={:?}", stage.stage, stage.halves));
            if let Some(w) = &stage.words {
                let param = match w.at {
                    WordsAt::Constants { param } | WordsAt::View { param } => param,
                };
                text.push_str(&format!(" b0={:?} sources={:?}", w.at, w.from));
                if matches!(w.at, WordsAt::View { .. }) {
                    text.push_str(&format!(" {}", self.pt_root(param)));
                }
                if let Some(i) = set.blocks.iter().position(|&(p, _)| p == param) {
                    let count = (set.blocks[i].1 as usize).min(set.words[i].len());
                    text.push_str(&format!(" data={:08x?}", &set.words[i][..count]));
                } else {
                    text.push_str(" data=missing(no cached block)");
                }
                for &(_, source) in &w.from {
                    match source {
                        Source::Table { slot, .. } => tables.push(slot),
                        Source::Address { slot, entry, .. } => add(&mut entries, slot, entry, "AS-word".into()),
                        Source::Other(n) => text.push_str(&format!(" unsupported-source={n:#x}")),
                        // Already logged with the final dword, including raw shifts and Reflection.
                        Source::Constant { .. } | Source::Zero | Source::QuadMask | Source::RawShifts
                        | Source::FirstGroupX | Source::Reflection { .. } => {}
                    }
                }
            }
            for v in &stage.cbvs {
                add(&mut entries, v.slot, v.entry, format!("cbv:{}", self.pt_root(v.param)));
            }
            for v in &stage.raw_srvs {
                add(&mut entries, v.slot, v.entry, format!("raw:{} shiftIndex={} maxBytes={}", self.pt_root(v.param), v.shift_index, v.max_bytes));
            }
            for v in &stage.structures {
                let mut label = format!("AS:{}", self.pt_root(v.param));
                if let Some(at) = self.pt_param(v.param) {
                    if at == 0 || at == self.r.rays.nothing {
                        label.push_str(" missing(empty scene)");
                    } else {
                        match self.r.rays.at(at) {
                            Some((bytes, Some(b))) => label.push_str(&format!(" bytes={bytes} built={b:?}")),
                            Some((bytes, None)) => label.push_str(&format!(" bytes={bytes} missing(not built)")),
                            None => label.push_str(" bytes=unknown(no AS allocation)"),
                        }
                        match self.r.rays.beside(at) {
                            Some(offset) => label.push_str(&format!(" offsetsVA={:#x}", self.r.rays.pool() + offset)),
                            None => label.push_str(" offsets=missing(no instance map)"),
                        }
                    }
                }
                if let Some(p) = v.places {
                    label.push_str(&format!(" boundOffsets:{}", self.pt_root(p)));
                }
                add(&mut entries, v.slot, v.entry, label);
            }
            if let Some(p) = stage.pool {
                text.push_str(&format!(" triangles:{}", self.pt_root(p)));
            }
            for v in &stage.root_cbvs {
                text.push_str(&format!(" rootCBV{}:{} unavailable(unsupported title root CBV)", v.slot, self.pt_root(v.param)));
            }
            for (kind, views, (first, count), base) in [
                ("SRV", &stage.root_srvs, roots.shader, shader),
                ("UAV", &stage.root_uavs, roots.unordered, unordered),
            ] {
                for v in views {
                    text.push_str(&format!(" root{kind}{}:{}", v.slot, self.pt_root(v.param)));
                    let index = v.slot.wrapping_sub(first);
                    if index < count {
                        let address = self.r.space.title_address(peek::<u64>(self.ctx + base + 8 * usize::from(index)));
                        text.push_str(&format!(" title={address:#x} bytes=unknown(root address) {}", window(&self.r.space, address)));
                    } else {
                        text.push_str(" missing(outside root range)");
                    }
                }
            }
            for (kind, runs) in [("srv", &stage.srvs), ("uav", &stage.uavs)] {
                for run in runs {
                    let base = self.pt_root(run.param);
                    let first = self.r.views.card(0).ptr;
                    let step = self.r.views.card(1).ptr - first;
                    let start = self.pt_param(run.param).and_then(|p| p.checked_sub(first))
                        .filter(|delta| step != 0 && *delta % step == 0).map(|delta| delta / step);
                    for &(offset, v) in &run.views {
                        let bound = start.and_then(|s| s.checked_add(u64::from(offset))).filter(|&s| s < u64::from(SLOTS))
                            .map_or_else(|| "missing(invalid handle)".to_owned(), |s| s.to_string());
                        add(&mut entries, v.slot, v.entry, format!("{kind}:{base}+{offset}/{} boundHeap={bound} shape={} shiftIndex={}", run.count, v.shape, v.shift_index));
                    }
                }
            }
            for s in &stage.samplers {
                text.push_str(&format!(" sampler(slot={},first={},count={}) {}", s.slot, s.first, s.count, self.pt_root(s.param)));
            }
        }
        tables.sort_unstable();
        tables.dedup();
        for slot in tables {
            let Some(i) = roots.table_at(slot) else {
                text.push_str(&format!(" table{slot}=missing(no layout)"));
                continue;
            };
            let t = &self.tables[1][i];
            let Some(layout) = roots.layout(i) else {
                text.push_str(&format!(" table{slot}=missing(no layout at index {i})"));
                continue;
            };
            // SAFETY: same live layout used by Recorder::table. For an unsized
            // persistent table never speculate past the entries explicitly named.
            let count = unsafe { layout.size() };
            text.push_str(&format!(" table{slot}(count={count},stamp={:#x},ready={:#x})", t.stamp, t.ready));
            if count == 0 {
                text.push_str(" extent=unknown(only declared entries)");
                // SAFETY: the same layout lines the engine binds.
                let (_, lines) = unsafe { layout.lines() };
                for line in lines {
                    entries.entry((slot, line.entry)).or_default();
                }
            } else {
                for entry in 0..count {
                    entries.entry((slot, entry)).or_default();
                }
            }
        }
        for ((slot, entry), uses) in entries {
            let hint = role(hash, slot, entry);
            let name = if uses.is_empty() { "table".to_owned() } else { uses.join(",") };
            // SAFETY: title tables remain live through this dispatch.
            let what = unsafe { self.pt_entry(&roots, slot, entry) };
            text.push_str(&format!(" | {slot}.{entry} {name} {what}"));
            if !hint.is_empty() {
                text.push_str(&format!(" role={hint}(unsure)"));
            }
        }
        text
    }

    /// # Safety
    /// Only immediately after recording the dispatch, with its arguments still set.
    #[cold]
    pub(super) unsafe fn pt_census(&self, hash: u64, sample: u32, pipe: Pipe, plan: &Plan, groups: [u32; 3], indirect: Option<u64>) {
        let queue = if pipe == Pipe::Async { "compute" } else { "graphics" };
        let size = match indirect {
            None => format!("direct={groups:?}"),
            Some(raw) => {
                let address = self.r.space.title_address(raw);
                // SAFETY: the dispatch's three arguments, only if CPU-owned.
                let values = unsafe { self.pt_first(address, 12, true) };
                format!("indirect={raw:#x} title={address:#x} cpuGroups={values}")
            }
        };
        // SAFETY: same dispatch and context, no intervening engine call.
        let bindings = unsafe { self.pt_bindings(hash, pipe, plan) };
        let state = if self.state == 0 { "override-or-invalidated" } else { "title" };
        tracing::info!("path tracing: bindings {hash:016x} sample={sample} frame={} list={} token={:#x} queue={queue} state={state} {size} {bindings}",
            self.r.space.frames(), self.last(), self.token);
    }
}

#[cfg(test)]
mod tests {
    use super::{Entries, add, role, shape};

    #[test]
    fn a_heap_index_and_a_promoted_view_can_name_the_same_record() {
        let mut e = Entries::new();
        add(&mut e, 1, 22, "heap-index".into());
        add(&mut e, 1, 22, "uav".into());
        assert_eq!(e[&(1, 22)].len(), 2);
        assert_eq!(role(0x34fb_51b8_a031_2e82, 1, 22), "light-float");
        assert_eq!(role(0x34fb_51b8_a031_2e82, 0, 22), "");
        assert_eq!(role(0xf22a_76fc_b967_ee59, 1, 6), "volumes");
    }

    #[test]
    fn array_length_is_not_the_mip_count() {
        let mut d = [0; 14];
        d[0] = 3;
        d[7] = (5 << 16) | 3;
        assert!(shape(&d).contains("array=3 mips=5"));
    }
}
