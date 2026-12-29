//! Mesh programs in groups of one host wave: `32 * passes` threads become 32 that go `passes` times round the program. The ready pack of
//! Hustler has nearly all of its mesh programs so. Ported from its converter (`fold_mesh_wave32`; GPL-3.0-or-later, `NOTICE.md`).

use std::collections::HashSet;

use super::super::super::map_operands;
use super::{Attr, Bin, Cast, Effect, Module, Op, Term, Ty, V, for_each_operand, pred, successors};

impl Module {
    /// The thread number in a mesh is often divided by a triangle or vertex count,
    /// encoded as one plus a field of seven bits. Take the middle of the unit
    /// interval, so even an inexact reciprocal still gives the exact integer.
    /// For n <= 1023 and 1 <= d <= 128 the distance to either wrong integer
    /// is at least 0.5 / d. Relative error below 1/4096 costs under 0.25 / d.
    /// Keep every other division, including any possible zero divisor.
    pub(crate) fn lean_mesh_quotients(&mut self) -> usize {
        let mut count = 0;
        for b in 0..self.blocks.len() {
            let body = std::mem::take(&mut self.blocks[b].body);
            self.blocks[b].body.reserve(body.len());
            for i in body {
                if let Op::Bin(Bin::UDiv, n, d) = self.insts[i as usize].op
                    && self.lean_int_bits(self.insts[i as usize].ty) == Some(32)
                    && let Some(&Op::Bin(Bin::Add, a, c)) = self.lean_op_of(d)
                    && ((self.int_value(c) == Some(1) && self.lean_unsigned_max(a, 32, 4) <= 127)
                        || (self.int_value(a) == Some(1) && self.lean_unsigned_max(c, 32, 4) <= 127))
                    && self.lean_unsigned_max(n, 32, 5) <= 1023
                {
                    let f = self.float();
                    let half = self.f32(0.5f32.to_bits());
                    let top = self.cast(b, Cast::UiToFp, n, f);
                    let mid = self.bin(b, Bin::ExactAdd, top, half);
                    let by = self.cast(b, Cast::UiToFp, d, f);
                    let q = self.bin(b, Bin::SDiv, mid, by);
                    self.insts[i as usize].op = Op::Cast(Cast::FpToUi, q);
                    count += 1;
                }
                self.blocks[b].body.push(i);
            }
        }
        count
    }

    /// The thread's number in its group is then its lane's and 32 for each round. Only where no thread can tell: no group memory, barrier,
    /// store or atomic; of the wave operations the read of the first lane alone, which is of 32 lanes either way; one
    /// `setMeshOutputCounts`, in the entry block and with constants; every other write one of the mesh's outputs. Whether it was done;
    /// where not, nothing is changed.
    pub(crate) fn lean_fold_mesh(&mut self, passes: u32, i32t: Ty) -> bool {
        self.lean_fold_mesh_as(passes, 32, i32t)
    }

    /// Width is a multiple of a hardware wave. Thus for every original tid
    /// both the first thread of its wave and its lane in it stay the same.
    /// No lane can observe a change to the order in which waves run.
    pub(crate) fn lean_fold_mesh_as(&mut self, passes: u32, width: u32, i32t: Ty) -> bool {
        static READS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let reads = *READS.get_or_init(|| std::env::var("POLKA_MESH_GROUP_READS").is_ok_and(|v| v.trim() == "1"));
        static REJOIN: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let rejoin = *REJOIN.get_or_init(|| std::env::var("POLKA_MESH_REJOIN_READS").is_ok_and(|v| v.trim() == "1"));
        self.lean_fold_mesh_with_reads(passes, width, i32t, reads || rejoin, rejoin)
    }

    /// Blocks that every thread visits exactly once before returning.
    /// Stay in the acyclic prefix, even if a loop farther on has one exit.
    /// A branch that returns early makes the later reads conditional.
    fn mesh_always(&self) -> Vec<usize> {
        let tree = self.lean_dominator_tree();
        let ends = tree.order.iter().copied()
            .filter(|&b| matches!(self.blocks[b].term, Some(Term::Ret)))
            .collect::<Vec<_>>();
        if ends.is_empty() {
            return Vec::new();
        }
        let mut prefix = vec![false; self.blocks.len()];
        prefix[0] = true;
        let mut result = Vec::new();
        for &b in tree.order.iter().skip(1) {
            if tree.preds[b].iter().all(|&p| prefix[p]) {
                prefix[b] = true;
                if ends.iter().all(|&end| Self::lean_dominates(&tree.idom, b, end)) {
                    result.push(b);
                }
            }
        }
        result
    }

    pub(crate) fn lean_fold_mesh_with_reads(&mut self, passes: u32, width: u32, i32t: Ty, reads: bool, rejoin: bool) -> bool {
        if !matches!((width, passes), (32, 2..=4) | (64, 2)) || self.blocks.is_empty() {
            return false;
        }
        // Zero LDS / uninitialized globals.
        if self.globals.iter().any(|g| g.init.is_none()) {
            return false;
        }
        if !self.blocks[0].phis.is_empty() {
            return false;
        }
        let old_n = self.blocks.len();
        let reached = self.lean_reached();
        // Entry block 0 must have no predecessors.
        for b in (0..old_n).filter(|&b| reached[b]) {
            if successors(self.blocks[b].term).contains(&0) {
                return false;
            }
        }

        let effects = self.lean_effects();
        let mut counts_inst: Option<u32> = None;
        let mut counted = false;
        let mut tid_insts: HashSet<u32> = HashSet::new();
        let mut ret_count = 0usize;

        for b in (0..old_n).filter(|&b| reached[b]) {
            if matches!(self.blocks[b].term, Some(Term::Ret)) {
                ret_count += 1;
            }
            for &i in self.blocks[b].phis.iter().chain(&self.blocks[b].body) {
                match &self.insts[i as usize].op {
                    Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) => return false,
                    Op::Call(f, args) => {
                        let name = self.funcs[*f as usize].name.as_str();
                        let short = name.strip_prefix("dx.op.").unwrap_or(name);
                        let code = self.lean_code(i);
                        // Disallow barriers, UAV stores/atomics, discard.
                        if code == Some(80)
                            || short == "barrier"
                            || short == "discard"
                            || short.starts_with("bufferStore")
                            || short.starts_with("rawBufferStore")
                            || short.starts_with("textureStore")
                            || short.starts_with("atomic")
                        {
                            return false;
                        }
                        // Disallow all quad ops and any wave op other than waveReadLaneFirst (118).
                        if short.starts_with("quad")
                            || (short.starts_with("wave") && code != Some(118))
                        {
                            return false;
                        }
                        // Strict Effect::Writes whitelist: only standard mesh output intrinsics
                        // (setMeshOutputCounts, emitIndices, storeVertexOutput*, storePrimitiveOutput*)
                        // are permitted; rejects allocateRayQuery (178), rayQuery_* (179/180/182),
                        // UAV stores/atomics, barriers, discard, or any other stateful intrinsic.
                        if self.lean_class(&effects, i) == Effect::Writes {
                            let allowed_mesh_write = code == Some(168)
                                || code == Some(169)
                                || short.starts_with("storeVertexOutput")
                                || short.starts_with("storePrimitiveOutput");
                            if !allowed_mesh_write {
                                return false;
                            }
                        }
                        // Disallow threadId (93) and non-x threadIdInGroup (95).
                        if code == Some(93) {
                            return false;
                        }
                        if code == Some(95) {
                            let comp = args.get(1).and_then(|&a| self.int_value(a));
                            if comp != Some(0) {
                                return false;
                            }
                            tid_insts.insert(i);
                        } else if code == Some(96) {
                            tid_insts.insert(i);
                        } else if code == Some(168) {
                            // The usual fold needs constant counts at entry. A separate
                            // trial can prove the counts before entering the loop.
                            if counts_inst.is_some() {
                                return false;
                            }
                            let v_const = args.get(1).is_some_and(|a| matches!(a, V::Const(_)));
                            let p_const = args.get(2).is_some_and(|a| matches!(a, V::Const(_)));
                            if b != 0 || !v_const || !p_const {
                                static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
                                if width != 32 || !*ON.get_or_init(|| std::env::var("POLKA_MESH_COMPACT_ROUNDS").is_ok_and(|s| s.trim() == "1")) {
                                    return false;
                                }
                                counted = true;
                            }
                            counts_inst = Some(i);
                        }
                    }
                    _ => {}
                }
            }
        }

        let Some(counts_inst) = counts_inst else {
            return false;
        };
        if ret_count == 0 || tid_insts.is_empty() {
            return false;
        }

        if counted {
            return self.lean_counted_rounds(passes, i32t, counts_inst, &tid_insts, &effects);
        }

        // (`POLKA_FOLD_MESH_REPORT=1`, a measurement: how much of the program is the same in every round, and where it stands.)
        if std::env::var("POLKA_FOLD_MESH_REPORT").is_ok_and(|v| v.trim() == "1") {
            let mut same: HashSet<u32> = HashSet::new();
            loop {
                let before = same.len();
                for b in (0..old_n).filter(|&b| reached[b]) {
                    for &i in &self.blocks[b].body {
                        if same.contains(&i) || tid_insts.contains(&i) || i == counts_inst || !matches!(self.lean_class(&effects, i), Effect::Pure | Effect::Reads) {
                            continue;
                        }
                        let mut all = true;
                        for_each_operand(&self.insts[i as usize].op, |v| {
                            if let V::Inst(d) = v {
                                all &= same.contains(&d);
                            }
                        });
                        if all {
                            same.insert(i);
                        }
                    }
                }
                if same.len() == before {
                    break;
                }
            }
            let reads = |i: &u32| self.lean_class(&effects, *i) == Effect::Reads;
            // Blocks every thread comes through in every round: without them no end can be reached.
            let always: Vec<usize> = (0..old_n)
                .filter(|&b| reached[b])
                .filter(|&b| {
                    if b == 0 {
                        return true;
                    }
                    let mut seen = vec![false; old_n];
                    let mut stack = vec![0usize];
                    seen[0] = true;
                    let mut ends = false;
                    while let Some(at) = stack.pop() {
                        if matches!(self.blocks[at].term, Some(Term::Ret)) {
                            ends = true;
                            break;
                        }
                        for &next in successors(self.blocks[at].term).iter() {
                            if next != b && !seen[next] {
                                seen[next] = true;
                                stack.push(next);
                            }
                        }
                    }
                    !ends
                })
                .collect();
            let sure: Vec<u32> = always.iter().flat_map(|&b| self.blocks[b].body.iter().copied()).collect();
            eprintln!(
                "FOLDSURE blocks={} all={} reads={} same={} same_reads={}",
                always.len(),
                sure.len(),
                sure.iter().filter(|i| reads(i)).count(),
                sure.iter().filter(|i| same.contains(i)).count(),
                sure.iter().filter(|i| same.contains(i) && reads(i)).count(),
            );
            let everywhere: Vec<u32> = (0..old_n).filter(|&b| reached[b]).flat_map(|b| self.blocks[b].body.iter().copied()).collect();
            let first = &self.blocks[0].body;
            eprintln!(
                "FOLD rounds={passes} blocks={} all={} reads={} same={} same_reads={} first={} first_reads={} first_same={} first_same_reads={}",
                reached.iter().filter(|r| **r).count(),
                everywhere.len(),
                everywhere.iter().filter(|i| reads(i)).count(),
                everywhere.iter().filter(|i| same.contains(i)).count(),
                everywhere.iter().filter(|i| same.contains(i) && reads(i)).count(),
                first.len(),
                first.iter().filter(|i| reads(i)).count(),
                first.iter().filter(|i| same.contains(i)).count(),
                first.iter().filter(|i| same.contains(i) && reads(i)).count(),
            );
        }

        // The dominators belong to the original program, before its entry moves.
        let common = if rejoin { self.mesh_always() } else { Vec::new() };
        // --- All preconditions verified. Perform exact SSA/CFG transform. ---
        // 1. Move original block 0's body/term out and allocate `old_entry`.
        let old_body = std::mem::take(&mut self.blocks[0].body);
        let old_term = self.blocks[0].term.take();
        let old_entry = self.new_block();

        // 2. Rewrite original phis referencing predecessor block 0 to reference `old_entry`
        //    (must happen BEFORE creating `loop_header`'s `iter` phi that references block 0).
        for b in (1..old_n).filter(|&b| reached[b]) {
            for &pid in &self.blocks[b].phis {
                if let Op::Phi(inc) = &mut self.insts[pid as usize].op {
                    for (_, from) in inc.iter_mut() {
                        if *from == 0 {
                            *from = old_entry;
                        }
                    }
                }
            }
        }

        // 3. Populate block 0 (`outer_entry`): `setMeshOutputCounts`, single `lane` read,
        //    and hoisted loop-invariant pure instructions from original block 0.
        self.blocks[0].body.push(counts_inst);
        let fty = self.func_ty(i32t, vec![i32t]);
        self.ptr(fty);
        let flat_fn = self.function(
            "dx.op.flattenedThreadIdInGroup.i32",
            fty,
            Some(Attr::ReadNone),
            false,
        );
        let op96 = self.i32(96);
        let lane = self.call(0, flat_fn, vec![op96]);

        let mut hoisted: HashSet<u32> = HashSet::new();
        let mut old_entry_body: Vec<u32> = Vec::with_capacity(old_body.len());
        for inst_id in old_body {
            if inst_id == counts_inst || tid_insts.contains(&inst_id) {
                continue;
            }
            // A raw SRV load in the original entry was unconditional. Mesh
            // programs accepted above perform no writes to memory and have no
            // barriers. Its address and handle must both already be outside
            // the loop. Leave UAV loads and every conditional read in place.
            let class = self.lean_class(&effects, inst_id);
            let mut deps_ok = class == Effect::Pure
                || (reads && class == Effect::Reads && self.lean_raw_srv_load(inst_id).is_some());
            if deps_ok {
                for_each_operand(&self.insts[inst_id as usize].op, |v| {
                    if let V::Inst(dep) = v
                        && (tid_insts.contains(&dep) || !hoisted.contains(&dep))
                    {
                        deps_ok = false;
                    }
                });
            }
            if deps_ok {
                self.blocks[0].body.push(inst_id);
                hoisted.insert(inst_id);
            } else {
                old_entry_body.push(inst_id);
            }
        }
        self.blocks[old_entry].body = old_entry_body;
        self.blocks[old_entry].term = old_term;

        // A join may read another part of the same meshlet header. Move the
        // read only when all original paths visit the join and both the
        // descriptor and address are already outside the loop. No phis,
        // wave operations, conditional reads or mesh outputs move here.
        // The eligibility checks above exclude stores and barriers.
        for b in common {
            let body = std::mem::take(&mut self.blocks[b].body);
            for id in body {
                let mut fixed = match self.lean_class(&effects, id) {
                    Effect::Pure => !tid_insts.contains(&id) && self.lean_code(id) != Some(118),
                    Effect::Reads => self.mesh_input_load(id),
                    _ => false,
                };
                if fixed {
                    for_each_operand(&self.insts[id as usize].op, |v| {
                        if let V::Inst(dep) = v {
                            fixed &= hoisted.contains(&dep);
                        }
                    });
                }
                if fixed {
                    self.blocks[0].body.push(id);
                    hoisted.insert(id);
                } else {
                    self.blocks[b].body.push(id);
                }
            }
        }

        // 4. Create outer loop: outer_entry(0) -> loop_header -> old_entry -> ... -> loop_latch -> exit_block.
        let loop_header = self.new_block();
        let loop_latch = self.new_block();
        let exit_block = self.new_block();

        self.terminate(0, Term::Br(loop_header));

        let iter = self.phi(loop_header, i32t);
        let shift = self.i32(width.trailing_zeros());
        let base = self.bin(loop_header, Bin::Shl, iter, shift);
        let flat = self.bin(loop_header, Bin::Add, lane, base);
        self.terminate(loop_header, Term::Br(old_entry));

        let one = self.i32(1);
        let next_iter = self.bin(loop_latch, Bin::Add, iter, one);
        let limit = self.i32(passes);
        let cont = self.cmp(loop_latch, pred::IULT, next_iter, limit);
        self.terminate(loop_latch, Term::CondBr(cont, loop_header, exit_block));

        self.terminate(exit_block, Term::Ret);

        let zero = self.i32(0);
        self.set_phi(iter, vec![(zero, 0), (next_iter, loop_latch)]);

        // 5. Remove original tid calls from body blocks, rewrite all uses to `flat`,
        //    redirect all original `Term::Ret` to `Term::Br(loop_latch)`, and clean
        //    any unreachable legacy blocks.
        for b in 1..old_n {
            if !reached[b] {
                self.blocks[b].phis.clear();
                self.blocks[b].body.clear();
                self.blocks[b].term = Some(Term::Ret);
                continue;
            }
            self.blocks[b].body.retain(|id| !tid_insts.contains(id));
        }
        for b in (1..old_n)
            .filter(|&b| reached[b])
            .chain(std::iter::once(old_entry))
        {
            if matches!(self.blocks[b].term, Some(Term::Ret)) {
                self.blocks[b].term = Some(Term::Br(loop_latch));
            }
            if let Some(Term::CondBr(ref mut c, _, _)) = self.blocks[b].term
                && let V::Inst(id) = *c
                && tid_insts.contains(&id)
            {
                *c = flat;
            }
            let ids: Vec<u32> = self.blocks[b]
                .phis
                .iter()
                .chain(&self.blocks[b].body)
                .copied()
                .collect();
            for id in ids {
                map_operands(&mut self.insts[id as usize].op, |v| {
                    if let V::Inst(orig) = *v
                        && tid_insts.contains(&orig)
                    {
                        *v = flat;
                    }
                });
            }
        }
        if std::env::var("POLKA_SINGLE_INDICES").is_ok_and(|v| v.trim() == "1")
            && self.lean_single_indices(old_entry, loop_latch, flat, i32t)
            && std::env::var_os("POLKA_INDICES_REPORT").is_some()
        {
            eprintln!("single indices: folded {passes} rounds");
        }
        true
    }

    /// The lowering first clears every primitive, then conditionally replaces its indices.
    /// In a folded round no other lane or round can write this slot if every index is
    /// exactly 'flat'. Mesh outputs are write-only. Carry the last triple on each path
    /// to the round's latch and export it once. Never speculate an input read.
    fn lean_single_indices(&mut self, first: usize, latch: usize, flat: V, i32t: Ty) -> bool {
        let n = self.blocks.len();
        let mut preds = vec![Vec::new(); n];
        let mut seen = vec![false; n];
        let mut stack = vec![first];
        let mut writes = Vec::new();
        let mut last = vec![None; n];
        while let Some(b) = stack.pop() {
            if seen[b] { continue; }
            seen[b] = true;
            if b == latch { continue; }
            for &id in &self.blocks[b].body {
                if self.lean_code(id) != Some(169) { continue; }
                let Op::Call(_, args) = &self.insts[id as usize].op else { return false };
                let &[_, slot, x, y, z] = args.as_slice() else { return false };
                if slot != flat { return false; }
                writes.push((b, id));
                last[b] = Some([x, y, z]);
            }
            for &s in successors(self.blocks[b].term).iter() {
                if preds[s].contains(&b) { return false; }
                preds[s].push(b);
                stack.push(s);
            }
        }
        if writes.len() < 2 || writes[0].0 != first || !seen[latch] || !preds[first].is_empty() {
            return false;
        }
        // A loop before the first replacement carries just the initial triple.
        // Mark the region reachable from any replacement, then require this
        // region alone to be acyclic. No IR changes until this check passes.
        let mut changed = vec![false; n];
        stack.extend(writes.iter().map(|&(b, _)| b).filter(|&b| b != first));
        while let Some(b) = stack.pop() {
            if changed[b] { continue; }
            changed[b] = true;
            if b != latch {
                stack.extend(successors(self.blocks[b].term).iter().copied());
            }
        }
        let mut pending = vec![0usize; n];
        for b in 0..n {
            if !changed[b] {
                last[b] = last[first];
            } else {
                pending[b] = preds[b].iter().filter(|&&p| changed[p]).count();
                if pending[b] == 0 {
                    stack.push(b);
                }
            }
        }
        let mut order = Vec::new();
        while let Some(b) = stack.pop() {
            order.push(b);
            if b == latch { continue; }
            for &s in successors(self.blocks[b].term).iter() {
                pending[s] -= 1;
                if pending[s] == 0 { stack.push(s); }
            }
        }
        if order.len() != changed.iter().filter(|&&v| v).count() { return false; }
        for b in order {
            if last[b].is_some() { continue; }
            let mut triple = last[preds[b][0]].expect("the entry writes a triple");
            for (k, value) in triple.iter_mut().enumerate() {
                let at = |p: usize| last[p].expect("predecessor visited")[k];
                if preds[b].iter().any(|&p| at(p) != *value) {
                    let phi = self.phi(b, i32t);
                    self.set_phi(phi, preds[b].iter().map(|&p| (at(p), p)).collect());
                    *value = phi;
                }
            }
            last[b] = Some(triple);
        }
        let emit = writes[0].1;
        for (b, id) in writes {
            self.blocks[b].body.retain(|&i| i != id);
        }
        if let Op::Call(_, args) = &mut self.insts[emit as usize].op {
            args[2..].copy_from_slice(&last[latch].expect("all paths reach the latch"));
        }
        self.blocks[latch].body.push(emit);
        true
    }


    /// The `dx.op` code instruction `i` calls, if it calls one.
    pub(super) fn lean_code(&self, i: u32) -> Option<i64> {
        match &self.insts[i as usize].op {
            Op::Call(f, args) if self.funcs[*f as usize].name.starts_with("dx.op.") => args.first().and_then(|&a| self.int_value(a)),
            _ => None,
        }
    }
}

#[cfg(test)]
mod index_tests {
    use super::*;
    use crate::emit::shader::Shader;

    #[test]
    fn a_loop_without_index_writes_carries_the_first_triangle() {
        let mut s = Shader::new(false);
        let entry = s.entry;
        let before = s.m.new_block();
        let choose = s.m.new_block();
        let yes = s.m.new_block();
        let end = s.m.new_block();
        let (void, ty) = (s.t.void, s.t.i32);
        let slot = s.op(entry, "flattenedThreadIdInGroup.i32", Attr::ReadNone, ty, 96, &[]);
        let (a, b, c, z) = (s.m.i32(1), s.m.i32(2), s.m.i32(3), s.m.i32(0));
        s.op(entry, "emitIndices", Attr::NoUnwind, void, 169, &[slot, z, z, z]);
        let p = s.m.cmp(entry, pred::IULT, slot, b);
        s.m.terminate(entry, Term::Br(before));
        let i = s.m.phi(before, ty);
        let next = s.m.bin(before, Bin::Add, i, a);
        s.m.set_phi(i, vec![(z, entry), (next, before)]);
        let more = s.m.cmp(before, pred::IULT, next, c);
        s.m.terminate(before, Term::CondBr(more, before, choose));
        s.m.terminate(choose, Term::CondBr(p, yes, end));
        s.op(yes, "emitIndices", Attr::NoUnwind, void, 169, &[slot, a, b, c]);
        s.m.terminate(yes, Term::Br(end));
        s.m.terminate(end, Term::Ret);
        assert!(s.m.lean_single_indices(entry, end, slot, ty));
        assert_eq!(s.m.blocks[before].phis.len(), 1);
        assert!(s.m.blocks[yes].body.is_empty());
        let [emit] = s.m.blocks[end].body[..] else { panic!() };
        let Op::Call(_, args) = &s.m.insts[emit as usize].op else { panic!() };
        for (&arg, value) in args[2..].iter().zip([a, b, c]) {
            let V::Inst(id) = arg else { panic!() };
            let Op::Phi(inc) = &s.m.insts[id as usize].op else { panic!() };
            assert_eq!(inc.len(), 2);
            assert!(inc.contains(&(z, choose)) && inc.contains(&(value, yes)));
        }
    }

    #[test]
    fn last_triangle_on_every_path_or_leave_the_program_alone() {
        for case in ["join", "loop", "other slot", "no default", "always"] {
            let mut s = Shader::new(false);
            let entry = s.entry;
            let yes = s.m.new_block();
            let end = s.m.new_block();
            let (void, ty) = (s.t.void, s.t.i32);
            let slot = s.op(entry, "flattenedThreadIdInGroup.i32", Attr::ReadNone, ty, 96, &[]);
            let (a, b, c, z) = (s.m.i32(1), s.m.i32(2), s.m.i32(3), s.m.i32(0));
            if case != "no default" {
                s.op(entry, "emitIndices", Attr::NoUnwind, void, 169, &[slot, z, z, z]);
            }
            let test = s.m.cmp(entry, pred::IULT, slot, b);
            s.m.terminate(entry, if case == "always" { Term::Br(yes) } else { Term::CondBr(test, yes, end) });
            let index = if case == "other slot" { a } else { slot };
            s.op(yes, "emitIndices", Attr::NoUnwind, void, 169, &[index, c, b, a]);
            s.op(yes, "emitIndices", Attr::NoUnwind, void, 169, &[slot, a, b, c]);
            s.m.terminate(yes, if case == "loop" { Term::CondBr(test, yes, end) } else { Term::Br(end) });
            s.m.terminate(end, Term::Ret);
            let before = format!("{:?}", s.m.blocks);
            if !matches!(case, "join" | "always") {
                assert!(!s.m.lean_single_indices(entry, end, slot, ty));
                assert_eq!(before, format!("{:?}", s.m.blocks));
                continue;
            }
            assert!(s.m.lean_single_indices(entry, end, slot, ty));
            let outputs: Vec<_> = s.m.blocks.iter().flat_map(|b| &b.body).filter(|&&i| s.m.lean_code(i) == Some(169)).collect();
            assert_eq!(outputs.len(), 1);
            assert_eq!(s.m.blocks[end].body, [*outputs[0]]);
            let Op::Call(_, args) = &s.m.insts[*outputs[0] as usize].op else { panic!() };
            assert_eq!(args[1], slot);
            for (&actual, expected) in args[2..].iter().zip([a, b, c]) {
                if case == "always" {
                    assert_eq!(actual, expected);
                } else {
                    let V::Inst(id) = actual else { panic!() };
                    let Op::Phi(incoming) = &s.m.insts[id as usize].op else { panic!() };
                    assert_eq!(incoming.len(), 2);
                    assert!(incoming.contains(&(z, entry)) && incoming.contains(&(expected, yes)));
                }
            }
        }
    }
}
