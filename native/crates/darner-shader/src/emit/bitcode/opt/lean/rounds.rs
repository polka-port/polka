//! For a mesh with proven per-group counts, ask for those counts before the
//! folded loop. Its first choice of meshlet may read either of two buffers.
//! Keep that choice and both original paths, including lane-first broadcasts.
//! Each output must belong to its thread. Only then can we stop at the last
//! complete wave that contains a requested vertex or primitive.
use std::collections::HashSet;

use super::super::super::map_operands;
use super::{Bin, Const, Effect, Module, Op, Term, Ty, V, for_each_operand, pred, successors};

struct Prelude {
    join: usize,
    uniform: HashSet<u32>,
    tail: Vec<u32>,
    vertices: V,
    primitives: V,
}

impl Module {
    pub(super) fn mesh_input_load(&self, id: u32) -> bool {
        if self.lean_raw_srv_load(id).is_some() {
            return true;
        }
        let Op::Call(f, a) = &self.insts[id as usize].op else { return false };
        if !self.funcs[*f as usize].name.starts_with("dx.op.bufferLoad.") {
            return false;
        }
        let Some(&V::Inst(handle)) = a.get(1) else { return false };
        let Op::Call(annotate, args) = &self.insts[handle as usize].op else { return false };
        let Some(&V::Const(props)) = args.get(2) else { return false };
        let Const::Aggregate(words) = &self.consts[props as usize].1 else { return false };
        self.funcs[*annotate as usize].name == "dx.op.annotateHandle"
            && words.first().is_some_and(|&word| self.lean_int_k(V::Const(word)) == Some((32, 10)))
    }

    fn mesh_prelude(&self, counts: u32, ids: &HashSet<u32>, effects: &[Effect]) -> Option<Prelude> {
        let Some(Term::CondBr(test, yes, no)) = self.blocks[0].term else { return None };
        let Some(Term::Br(join)) = self.blocks[yes].term else { return None };
        if [0, yes, no, join].into_iter().collect::<HashSet<_>>().len() != 4
            || !matches!(self.blocks[no].term, Some(Term::Br(b)) if b == join)
            || !self.blocks[yes].phis.is_empty() || !self.blocks[no].phis.is_empty()
        {
            return None;
        }
        for (b, block) in self.blocks.iter().enumerate() {
            for &to in successors(block.term).iter() {
                if ((to == yes || to == no) && b != 0) || (to == join && b != yes && b != no) {
                    return None;
                }
            }
            for &i in &block.body {
                if self.lean_class(effects, i) != Effect::Writes || i == counts {
                    continue;
                }
                let Op::Call(_, a) = &self.insts[i as usize].op else { return None };
                let slot = match self.lean_code(i)? {
                    169 => a.get(1)?,
                    171 | 172 => a.last()?,
                    _ => return None,
                };
                if !matches!(slot, V::Inst(n) if ids.contains(n)) {
                    return None;
                }
            }
        }
        let same = |known: &HashSet<u32>, v: V| match v {
            V::Inst(i) => known.contains(&i),
            V::Global(_) | V::Const(_) => true,
            V::Func(_) => false,
        };
        let ready = |i: u32, known: &HashSet<u32>| {
            let mut ok = true;
            for_each_operand(&self.insts[i as usize].op, |v| ok &= same(known, v));
            ok
        };

        let mut uniform = HashSet::new();
        for b in [0, yes, no, join] {
            for &i in &self.blocks[b].phis {
                if !ready(i, &uniform) {
                    return None;
                }
                uniform.insert(i);
            }
            for &i in &self.blocks[b].body {
                let ok = !ids.contains(&i) && match self.lean_class(effects, i) {
                    Effect::Pure => true,
                    Effect::Reads => self.mesh_input_load(i),
                    Effect::Lanes => self.lean_code(i) == Some(118),
                    Effect::Writes => false,
                };
                if ok && ready(i, &uniform) {
                    uniform.insert(i);
                } else if b == yes || b == no || (b == 0 && !ok && !ids.contains(&i)) {
                    return None;
                }
            }
            if b == 0 && !same(&uniform, test) {
                return None;
            }
        }
        // Only plain arithmetic can move from beyond the join. In
        // particular a load never becomes unconditional in this step.
        let Op::Call(_, args) = &self.insts[counts as usize].op else { return None };
        let (vertices, primitives) = (*args.get(1)?, *args.get(2)?);
        let mut work = vec![vertices, primitives];
        let mut tail = Vec::new();
        let mut visits = 0;
        while let Some(v) = work.pop() {
            if same(&uniform, v) {
                continue;
            }
            let V::Inst(i) = v else { return None };
            visits += 1;
            if visits > 192 || ids.contains(&i) {
                return None;
            }
            let op = &self.insts[i as usize].op;
            if !matches!(op, Op::Bin(..) | Op::Cast(..) | Op::Cmp(..) | Op::Select(..)) {
                return None;
            }
            if ready(i, &uniform) {
                tail.push(i);
                uniform.insert(i);
            } else {
                work.push(v);
                for_each_operand(op, |a| if !same(&uniform, a) { work.push(a) });
            }
        }
        Some(Prelude { join, uniform, tail, vertices, primitives })
    }

    // The usual no-side-effect and wave-width checks in lean_fold_mesh apply.
    pub(super) fn lean_counted_rounds(&mut self, passes: u32, ty: Ty, counts: u32, ids: &HashSet<u32>, effects: &[Effect]) -> bool {
        let Some(Prelude { join, uniform, tail, vertices, primitives }) = self.mesh_prelude(counts, ids, effects) else {
            return false;
        };
        let old = self.blocks.len();
        let seen = self.lean_reached();
        let first = self.new_block();
        let head = self.new_block();
        let end = self.new_block();
        let done = self.new_block();
        // Retain the first branch and its phis in place. Move just the
        // thread-dependent work into the first block of the loop.
        for b in [0, join] {
            let body = std::mem::take(&mut self.blocks[b].body);
            for i in body {
                if ids.contains(&i) || i == counts || tail.contains(&i) {
                    continue;
                }
                self.blocks[if uniform.contains(&i) { b } else { first }].body.push(i);
            }
        }
        self.blocks[first].term = self.blocks[join].term.take();
        self.blocks[join].body.extend_from_slice(&tail);
        self.blocks[join].body.push(counts);
        // The original thread index for the first wave is its physical lane.
        let lane = *ids.iter().min().expect("a mesh with thread IDs");
        self.blocks[join].body.push(lane);
        self.terminate(join, Term::Br(head));
        let base = self.phi(head, ty);
        let flat = self.bin(head, Bin::Add, V::Inst(lane), base);
        self.terminate(head, Term::Br(first));
        let width = self.i32(32);
        let next = self.bin(end, Bin::Add, base, width);
        let has_v = self.cmp(end, pred::IULT, next, vertices);
        let has_p = self.cmp(end, pred::IULT, next, primitives);
        let more = self.bin(end, Bin::Or, has_v, has_p);
        let limit = self.i32(32 * passes);
        let below = self.cmp(end, pred::IULT, next, limit);
        let again = self.bin(end, Bin::And, more, below);
        self.terminate(end, Term::CondBr(again, head, done));
        self.terminate(done, Term::Ret);
        let zero = self.i32(0);
        self.set_phi(base, vec![(zero, join), (next, end)]);

        let replace = |v: &mut V| {
            if matches!(v, V::Inst(i) if ids.contains(i)) {
                *v = flat;
            }
        };
        for b in (1..old).chain(std::iter::once(first)) {
            if b == join { continue; }
            if b < old && !seen[b] {
                self.blocks[b].phis.clear();
                self.blocks[b].body.clear();
                self.blocks[b].term = Some(Term::Ret);
                continue;
            }
            let block = &mut self.blocks[b];
            block.body.retain(|i| !ids.contains(i) && *i != counts && !tail.contains(i));
            match &mut block.term {
                Some(Term::Ret) => block.term = Some(Term::Br(end)),
                Some(Term::CondBr(v, _, _)) => replace(v),
                _ => {}
            }
            for &i in block.phis.iter().chain(&block.body) {
                let op = &mut self.insts[i as usize].op;
                if let Op::Phi(inc) = op {
                    for (_, from) in inc {
                        if *from == join { *from = first; }
                    }
                }
                map_operands(op, replace);
            }
        }
        true
    }
}


#[cfg(test)]
mod counted_tests {
    use super::*;
    use super::super::Attr;
    use crate::emit::shader::Shader;

    #[test]
    fn mesh_rounds_preserve_all_active_threads() {
        for passes in 2..=4 {
            let limit = 32 * passes;
            for vertices in 0..=limit {
                for primitives in 0..=limit {
                    let mut base = 0;
                    loop {
                        let next = base + 32;
                        if next >= limit || !(next < vertices || next < primitives) {
                            assert!(next >= vertices && next >= primitives);
                            assert!(next <= limit && next % 32 == 0);
                            assert!(base == 0 || base < vertices || base < primitives);
                            break;
                        }
                        base = next;
                    }
                }
            }
        }
    }

    #[test]
    fn mesh_rounds_require_a_common_choice_and_private_output_slots() {
        for case in ["shared", "varying", "other slot", "later phi", "tid count", "other path", "lane broadcast", "primitive count"] {
            let mut s = Shader::new(false);
            let (entry, ty, void) = (s.entry, s.t.i32, s.t.void);
            let yes = s.m.new_block();
            let no = s.m.new_block();
            let join = s.m.new_block();
            let out = s.m.new_block();
            let (z, a, b) = (s.m.i32(0), s.m.i32(1), s.m.i32(63));
            let tid = s.op(entry, "flattenedThreadIdInGroup.i32", Attr::ReadNone, ty, 96, &[]);
            let group = s.op(entry, "groupId.i32", Attr::ReadNone, ty, 94, &[z]);
            let test = s.m.cmp(entry, pred::IULT, if case == "varying" { tid } else { group }, b);
            let shifted = s.m.bin(entry, Bin::Add, tid, a);
            s.m.terminate(entry, Term::CondBr(test, yes, no));
            let from = if case == "lane broadcast" { tid } else { group };
            let first = s.op(yes, "waveReadLaneFirst.i32", Attr::NoUnwind, ty, 118, &[from]);
            s.m.terminate(yes, Term::Br(join));
            s.m.terminate(no, Term::Br(join));
            if case == "other path" {
                let bad = s.m.new_block();
                s.m.terminate(bad, Term::Br(yes));
            }
            let count = s.m.phi(join, ty);
            s.m.set_phi(count, vec![(a, no), (first, yes)]);
            let same = s.m.bin(join, Bin::And, count, b);
            let offset = s.m.bin(join, Bin::Add, shifted, same);
            s.m.terminate(join, Term::Br(out));
            let other = s.m.phi(out, ty);
            s.m.set_phi(other, vec![(same, join)]);
            let n = match case {
                "tid count" => offset,
                "later phi" => other,
                _ => same,
            };
            let amount = s.m.bin(out, Bin::Add, n, a);
            let pair = if case == "primitive count" { [b, amount] } else { [amount, b] };
            let set = s.op(out, "setMeshOutputCounts", Attr::NoUnwind, void, 168, &pair);
            let slot = if case == "other slot" { other } else { tid };
            s.op(out, "emitIndices", Attr::NoUnwind, void, 169, &[slot, offset, z, z]);
            s.m.terminate(out, Term::Ret);
            let (V::Inst(id), V::Inst(call), V::Inst(follow)) = (tid, set, other) else { panic!() };
            let before = format!("{:?}", s.m.blocks);
            let effects = s.m.lean_effects();
            let moved = s.m.lean_counted_rounds(4, ty, call, &HashSet::from([id]), &effects);
            if !matches!(case, "shared" | "primitive count") {
                assert!(!moved, "{case}");
                assert_eq!(before, format!("{:?}", s.m.blocks));
                continue;
            }
            assert!(moved, "{case}");
            assert_eq!(s.m.blocks.iter().flat_map(|b| &b.body).filter(|&&i| i == call).count(), 1);
            assert!(s.m.blocks[join].body.contains(&call));
            assert!(!s.m.blocks[out].body.contains(&call));
            let Some(Term::Br(head)) = s.m.blocks[join].term else { panic!() };
            let Some(Term::Br(start)) = s.m.blocks[head].term else { panic!() };
            assert!(matches!(s.m.blocks[start].term, Some(Term::Br(b)) if b == out));
            let Op::Phi(inc) = &s.m.insts[follow as usize].op else { panic!() };
            assert_eq!(inc, &[(same, start)]);
            let Some(Term::Br(end)) = s.m.blocks[out].term else { panic!() };
            assert!(matches!(s.m.blocks[end].term, Some(Term::CondBr(_, b, _)) if b == head));
        }
    }
}
