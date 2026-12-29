// Ported from larp-more-better 0.9.0 (Moonshot), GPL-3.0-or-later: the local load and
// arithmetic schedules of its certain_loads.rs, and which program gets which from its hot4k.rs.
//! Within one block, a constant-buffer or read-only buffer load (or plain arithmetic) is put
//! off to just before its first use, less a pad. Only programs named here are touched, and
//! only when the pack maker asks (`moon_pack`): nothing is moved across a write or out of
//! its block, so what a program computes stays the same.
use std::sync::atomic::Ordering::Relaxed;

use super::{Const, Effect, Module, Op, Term, Tree, V, dominates, for_each_operand, successors};
use crate::emit::shader::{ROOT_CBV_SPACE, SLOT_MEMORY};

fn pad(table: &[(u64, usize)], hash: u64) -> Option<usize> {
    table.binary_search_by_key(&hash, |p| p.0).ok().map(|i| table[i].1)
}

impl Module {
    pub(crate) fn moon_schedule(&mut self) {
        let mode = crate::emit::moon_pack::MODE.load(Relaxed);
        if mode == 0 {
            return;
        }
        let hash = crate::emit::by_hash::current_hash();
        if mode & 4 != 0 && SINK.binary_search(&hash).is_ok() {
            self.sink_loads();
        }
        if mode & 1 != 0
            && let Some(n) = pad(LOADS, hash)
        {
            self.local_loads(n);
        }
        if mode & 2 != 0
            && let Some(n) = pad(ALU, hash)
        {
            self.local_arithmetic(n);
        }
    }

    pub(super) fn is_ro_handle(&self, h: V) -> bool {
        let V::Inst(id) = h else { return false };
        let Op::Call(f, args) = &self.insts[id as usize].op else {
            return false;
        };
        match self.funcs[*f as usize].name.as_str() {
            "dx.op.annotateHandle" => {
                let Some(&V::Const(props)) = args.get(2) else {
                    return false;
                };
                let Const::Aggregate(fields) = &self.consts[props as usize].1 else {
                    return false;
                };
                let Some(&kind_c) = fields.first() else {
                    return false;
                };
                if !matches!(
                    self.int_k(V::Const(kind_c)),
                    Some((32, k)) if (k & 0x7000) == 0 && (1..=13).contains(&(k & 0xff))
                ) {
                    return false;
                }
                if let Some(&V::Inst(inner)) = args.get(1)
                    && let Op::Call(inner_f, _) = &self.insts[inner as usize].op
                    && self.funcs[*inner_f as usize].name == "dx.op.createHandleFromBinding"
                {
                    return self.is_ro_handle(V::Inst(inner));
                }
                true
            }
            "dx.op.createHandleFromBinding" => {
                let Some(&V::Const(bind)) = args.get(1) else {
                    return false;
                };
                let Const::Aggregate(fields) = &self.consts[bind as usize].1 else {
                    return false;
                };
                let Some(&class_c) = fields.get(3) else {
                    return false;
                };
                if !matches!(self.int_k(V::Const(class_c)), Some((_, 0 | 2))) {
                    return false;
                }
                let is_slot_memory = matches!(
                    (
                        fields.first().and_then(|&c| self.int_k(V::Const(c))),
                        fields.get(1).and_then(|&c| self.int_k(V::Const(c))),
                        fields.get(2).and_then(|&c| self.int_k(V::Const(c))),
                    ),
                    (Some((_, lo)), Some((_, hi)), Some((_, space)))
                        if space == u64::from(ROOT_CBV_SPACE)
                            && lo <= u64::from(SLOT_MEMORY)
                            && u64::from(SLOT_MEMORY) <= hi
                );
                !is_slot_memory
            }
            _ => false,
        }
    }

    fn is_handle_call_inst(&self, id: u32) -> bool {
        matches!(
            &self.insts[id as usize].op,
            Op::Call(f, _)
                if matches!(
                    self.funcs[*f as usize].name.as_str(),
                    "dx.op.createHandle"
                        | "dx.op.createHandleFromBinding"
                        | "dx.op.createHandleFromHeap"
                        | "dx.op.annotateHandle"
                )
        )
    }
}

impl Module {
    fn local_loads(&mut self, pad: usize) {
        self.schedule_local(pad, false);
    }

    fn local_arithmetic(&mut self, pad: usize) {
        self.schedule_local(pad, true);
    }

    // Walk backwards to schedule each movable definition no later than
    // its first rescheduled use or the next write. External uses (including
    // successor PHI edges) need the value at block end. Stable ties retain
    // SSA order. The padding is scheduling slack for memory latency.
    fn schedule_local(&mut self, pad: usize, arithmetic: bool) {
        let effects = self.effects();
        let mut earliest = vec![usize::MAX; self.insts.len()];
        let mut slot = vec![0; self.insts.len()];
        for b in 0..self.blocks.len() {
            let mut body = std::mem::take(&mut self.blocks[b].body);
            if body.len() >= 64 {
                for &id in &body {
                    earliest[id as usize] = body.len();
                }
                let mut fence = body.len();
                let mut changed = false;
                for (pos, &id) in body.iter().enumerate().rev() {
                    let i = id as usize;
                    let op = &self.insts[i].op;
                    let delay = if self.has_effect(&effects, id) {
                        fence = pos;
                        None
                    } else if arithmetic {
                        // Moving only SSA expressions preserves memory and wave operation order.
                        matches!(op, Op::Bin(..) | Op::Cast(..) | Op::Cmp(..) | Op::Select(..) | Op::Extract(..))
                            .then_some(pad)
                    } else if matches!(op, Op::Extract(..)) || self.is_handle_call_inst(id) {
                        Some(0)
                    } else if let Op::Call(f, args) = op
                        && (self.funcs[*f as usize]
                            .name
                            .starts_with("dx.op.cbufferLoadLegacy.")
                            || (self.funcs[*f as usize]
                                .name
                                .starts_with("dx.op.rawBufferLoad.")
                                && args.get(1).is_some_and(|&h| self.is_ro_handle(h))))
                    {
                        Some(pad)
                    } else {
                        None
                    };
                    slot[i] = if let Some(delay) = delay {
                        earliest[i].saturating_sub(delay).min(fence).max(pos)
                    } else {
                        pos
                    };
                    changed |= slot[i] != pos;
                    for_each_operand(op, |v| {
                        if let V::Inst(x) = v {
                            earliest[x as usize] = earliest[x as usize].min(slot[i]);
                        }
                    });
                }
                if changed {
                    body.sort_by_key(|&id| slot[id as usize]);
                    crate::emit::moon_pack::CHANGED[usize::from(arithmetic)].fetch_add(1, Relaxed);
                }
            }
            self.blocks[b].body = body;
        }
    }
}

impl Module {
    /// Its `sink_loads`, for the loads that are certain to be read (no exit paths, no fixed reads).
    fn sink_loads(&mut self) -> bool {
        let (exit_paths, certain) = (false, true);
        if self.blocks.len() < 2 || self.insts.is_empty() {
            return false;
        }
        let tree = self.dominator_tree();
        if tree.order.len() < 2 {
            return false;
        }
        let n_blocks = self.blocks.len();
        let n_insts = self.insts.len();
        let effects = self.effects();
        let pd = post_dominators(self, &tree);

        let post_dominates = |a: usize, mut b: usize| -> bool {
            let mut steps = 0usize;
            while b < n_blocks && steps <= n_blocks {
                if b == a {
                    return true;
                }
                let next = pd[b];
                if next == b {
                    break;
                }
                b = next;
                steps += 1;
            }
            false
        };

        let mut depth = vec![0u32; n_blocks];
        for &b in &tree.order {
            if b != 0 && tree.idom[b] != usize::MAX {
                depth[b] = depth[tree.idom[b]] + 1;
            }
        }
        let dom_lca = |mut a: usize, mut b: usize| -> usize {
            while depth[a] > depth[b] {
                a = tree.idom[a];
            }
            while depth[b] > depth[a] {
                b = tree.idom[b];
            }
            while a != b {
                a = tree.idom[a];
                b = tree.idom[b];
            }
            a
        };

        let mut block_loops: Vec<Vec<usize>> = vec![Vec::new(); n_blocks];
        let mut stack = Vec::new();
        let mut visited = vec![false; n_blocks];
        for &b in &tree.order {
            for &s in successors(self.blocks[b].term).iter() {
                if !dominates(&tree.idom, s, b) {
                    continue;
                }
                visited.fill(false);
                visited[s] = true;
                block_loops[s].push(s);
                if b != s {
                    visited[b] = true;
                    block_loops[b].push(s);
                    stack.push(b);
                    while let Some(cur) = stack.pop() {
                        for &p in &tree.preds[cur] {
                            if !visited[p] {
                                visited[p] = true;
                                block_loops[p].push(s);
                                stack.push(p);
                            }
                        }
                    }
                }
            }
        }
        for l in &mut block_loops {
            l.sort_unstable();
            l.dedup();
        }

        let is_write_inst = |m: &Self, id: u32| -> bool {
            match &m.insts[id as usize].op {
                Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) => true,
                Op::Call(f, _) => effects[*f as usize] == Effect::Writes,
                _ => false,
            }
        };
        let mut block_has_write = vec![false; n_blocks];
        for &b in &tree.order {
            block_has_write[b] = self.blocks[b].body.iter().any(|&id| is_write_inst(self, id));
        }

        let is_demand_sinkable_load = |m: &Self, id: u32| -> bool {
            let Op::Call(f, args) = &m.insts[id as usize].op else {
                return false;
            };
            if effects[*f as usize] != Effect::Reads {
                return false;
            }
            let name = m.funcs[*f as usize].name.as_str();
            let short = name.strip_prefix("dx.op.").unwrap_or(name);
            let ok_op = short.starts_with("rawBufferLoad")
                || short.starts_with("bufferLoad")
                || short.starts_with("textureLoad")
                || (short.starts_with("sampleLevel")
                    && args.first().and_then(|&a| m.int_value(a)) == Some(62));
            if !ok_op {
                return false;
            }
            args.get(1).is_some_and(|&h| m.is_ro_handle(h))
        };

        // Collect all use sites for every instruction, and track owner block.
        let mut owner = vec![usize::MAX; n_insts];
        let mut use_sites: Vec<Vec<(u32, usize)>> = vec![Vec::new(); n_insts];
        for &b in &tree.order {
            for &id in &self.blocks[b].phis {
                owner[id as usize] = b;
                if let Op::Phi(ref inc) = self.insts[id as usize].op {
                    for &(v, pred_b) in inc {
                        if let V::Inst(op_id) = v && (op_id as usize) < n_insts {
                            use_sites[op_id as usize].push((u32::MAX, pred_b));
                        }
                    }
                }
            }
            for &id in &self.blocks[b].body {
                owner[id as usize] = b;
                for_each_operand(&self.insts[id as usize].op, |v| {
                    if let V::Inst(op_id) = v && (op_id as usize) < n_insts {
                        use_sites[op_id as usize].push((id, b));
                    }
                });
            }
            if let Some(Term::CondBr(V::Inst(c_id), _, _)) = self.blocks[b].term
                && (c_id as usize) < n_insts
            {
                use_sites[c_id as usize].push((u32::MAX, b));
            }
        }

        // Check whether any path strictly between `b` and `lca` crosses a block with writes.
        let path_has_write = |b: usize, lca: usize| -> bool {
            let mut seen = vec![false; n_blocks];
            let mut work: Vec<usize> = tree.preds[lca].clone();
            while let Some(cur) = work.pop() {
                if cur == b || seen[cur] {
                    continue;
                }
                seen[cur] = true;
                if block_has_write[cur] {
                    return true;
                }
                work.extend_from_slice(&tree.preds[cur]);
            }
            false
        };

        let mut moved = vec![false; n_insts];
        let mut prepend: Vec<Vec<u32>> = vec![Vec::new(); n_blocks];
        let mut any_moved = false;

        for &b in tree.order.iter().rev() {
            let body_len = self.blocks[b].body.len();
            // Compute suffix write-presence in block `b` so we know in O(1) if any write follows pos.
            let mut write_after = vec![false; body_len];
            let mut seen_w = false;
            for pos in (0..body_len).rev() {
                write_after[pos] = seen_w;
                if is_write_inst(self, self.blocks[b].body[pos]) {
                    seen_w = true;
                }
            }
            for pos in (0..body_len).rev() {
                let id = self.blocks[b].body[pos];
                if moved[id as usize] || write_after[pos] || !is_demand_sinkable_load(self, id) {
                    continue;
                }
                let direct_sites = &use_sites[id as usize];
                if direct_sites.is_empty() {
                    continue;
                }
                // Gather zero-cost `Op::Extract(id, _)` projections living in `b` alongside `id`,
                // and collect all true consumer blocks.
                let mut extracts_in_b: Vec<u32> = Vec::new();
                let mut consumer_blocks: Vec<usize> = Vec::new();
                let mut abort = false;
                for &(uid, ub) in direct_sites {
                    if ub == b {
                        if uid != u32::MAX
                            && matches!(self.insts[uid as usize].op, Op::Extract(V::Inst(src), _) if src == id)
                        {
                            if !extracts_in_b.contains(&uid) {
                                extracts_in_b.push(uid);
                            }
                            for &(euid, eub) in &use_sites[uid as usize] {
                                if eub == b || (euid != u32::MAX && self.needs_neighbours(euid)) {
                                    abort = true;
                                    break;
                                }
                                consumer_blocks.push(eub);
                            }
                        } else {
                            abort = true;
                        }
                    } else if uid != u32::MAX && self.needs_neighbours(uid) {
                        abort = true;
                    } else {
                        consumer_blocks.push(ub);
                    }
                    if abort {
                        break;
                    }
                }
                if abort || consumer_blocks.is_empty() {
                    continue;
                }
                let mut lca = consumer_blocks[0];
                let mut valid = lca < n_blocks && (lca == 0 || tree.idom[lca] != usize::MAX);
                for &ub in &consumer_blocks[1..] {
                    if ub >= n_blocks || (ub != 0 && tree.idom[ub] == usize::MAX) {
                        valid = false;
                        break;
                    }
                    lca = dom_lca(lca, ub);
                }
                if !valid || lca == b || !dominates(&tree.idom, b, lca) {
                    continue;
                }
                // Rule 2: Never sink into deeper loops (`block_loops[lca] ⊆ block_loops[b]`),
                // AND P2 fix: reject sinks into multi-entry/irreducible cycles where `lca` can
                // repeat without re-executing `b`.
                if !block_loops[lca]
                    .iter()
                    .all(|h| block_loops[b].binary_search(h).is_ok())
                {
                    continue;
                }
                let lca_can_repeat_without_b = {
                    let mut seen = vec![false; n_blocks];
                    let mut stack: Vec<usize> = successors(self.blocks[lca].term).to_vec();
                    let mut repeats = false;
                    while let Some(cur) = stack.pop() {
                        if cur == lca {
                            repeats = true;
                            break;
                        }
                        if cur == b || cur >= n_blocks || seen[cur] {
                            continue;
                        }
                        seen[cur] = true;
                        stack.extend(successors(self.blocks[cur].term).iter().copied());
                    }
                    repeats
                };
                if lca_can_repeat_without_b {
                    continue;
                }
                // Rule 4: Exit-path reduction proof (`!post_dominates(lca, b)`).
                if post_dominates(lca, b) {
                    if !certain || !self.sinking_narrows(id, extracts_in_b.len(), lca, &use_sites, &tree.idom) {
                        continue;
                    }
                } else if !exit_paths {
                    continue;
                }
                // Rule 3: Zero intervening writes on any path `b -> lca`.
                if path_has_write(b, lca) {
                    continue;
                }
                // Preserve relative order of extracts in `b`.
                extracts_in_b.sort_by_key(|eid| {
                    self.blocks[b]
                        .body
                        .iter()
                        .position(|x| x == eid)
                        .unwrap_or(usize::MAX)
                });
                moved[id as usize] = true;
                for &eid in &extracts_in_b {
                    moved[eid as usize] = true;
                }
                // Push in reverse since `prepend[lca]` is reversed at insertion time (or push in forward order
                // into a dedicated list of groups). We store forward order per group and reverse group order:
                let mut group = Vec::with_capacity(1 + extracts_in_b.len());
                group.push(id);
                group.extend(extracts_in_b);
                // Store reversed inside prepend[lca] so reversing prepend[lca] restores `id` before `extracts`!
                for x in group.into_iter().rev() {
                    prepend[lca].push(x);
                }
                any_moved = true;
            }
        }

        if !any_moved {
            return false;
        }
        for b in 0..n_blocks {
            if !self.blocks[b].body.is_empty() {
                self.blocks[b].body.retain(|&id| !moved[id as usize]);
            }
        }
        for (b, mut items) in prepend.into_iter().enumerate() {
            if items.is_empty() {
                continue;
            }
            items.reverse();
            let old = std::mem::take(&mut self.blocks[b].body);
            items.extend(old);
            self.blocks[b].body = items;
        }
        crate::emit::moon_pack::CHANGED[2].fetch_add(1, Relaxed);
        true
    }

    fn sinking_narrows(
        &self,
        load: u32,
        freed: usize,
        target: usize,
        use_sites: &[Vec<(u32, usize)>],
        idom: &[usize],
    ) -> bool {
        let mut stretched: Vec<u32> = Vec::new();
        for_each_operand(&self.insts[load as usize].op, |v| {
            if let V::Inst(source) = v
                && !stretched.contains(&source)
                && !use_sites[source as usize]
                    .iter()
                    .any(|&(user, at)| user != load && dominates(idom, target, at))
            {
                stretched.push(source);
            }
        });
        freed > stretched.len()
    }

    /// Whether call `i` reads what its neighbours in the quad or wave computed.
    fn needs_neighbours(&self, i: u32) -> bool {
        let Op::Call(f, args) = &self.insts[i as usize].op else { return false };
        let name = self.funcs[*f as usize].name.as_str();
        let name = name.strip_prefix("dx.op.").unwrap_or(name);
        let stem = name.split('.').next().unwrap_or(name);
        matches!(stem, "sample" | "sampleBias" | "sampleCmp" | "sampleCmpBias" | "calculateLOD" | "waveReadLaneAt")
            || stem == "unary" && args.first().and_then(|&a| self.int_value(a)).is_some_and(|op| (83..=86).contains(&op))
            || stem.starts_with("deriv")
            || stem.starts_with("quad")
            || stem.starts_with("writeSamplerFeedback")
    }
}

fn post_dominators(m: &Module, tree: &Tree) -> Vec<usize> {
    let exit = m.blocks.len();
    let mut reverse = tree.preds.clone();
    reverse.push(Vec::new());
    for &b in &tree.order {
        if successors(m.blocks[b].term).is_empty() {
            reverse[exit].push(b);
        }
    }
    let mut seen = vec![false; exit + 1];
    let mut order = reverse_postorder(&reverse, exit, &mut seen);
    reverse[exit].extend(tree.order.iter().copied().filter(|&b| !seen[b]));
    if order.len() <= tree.order.len() {
        seen.fill(false);
        order = reverse_postorder(&reverse, exit, &mut seen);
    }
    let mut preds: Vec<Vec<_>> = m
        .blocks
        .iter()
        .map(|b| successors(b.term).iter().copied().collect())
        .collect();
    preds.push(Vec::new());
    for &b in &reverse[exit] {
        preds[b].push(exit);
    }
    immediate_dominators(&order, &preds)
}

fn reverse_postorder(succ: &[Vec<usize>], root: usize, seen: &mut [bool]) -> Vec<usize> {
    let mut stack = vec![(root, 0)];
    let mut order = Vec::new();
    seen[root] = true;
    while let Some((b, next)) = stack.last_mut() {
        if let Some(&s) = succ[*b].get(*next) {
            *next += 1;
            if !std::mem::replace(&mut seen[s], true) {
                stack.push((s, 0));
            }
        } else {
            order.push(*b);
            stack.pop();
        }
    }
    order.reverse();
    order
}

fn immediate_dominators(order: &[usize], preds: &[Vec<usize>]) -> Vec<usize> {
    let mut number = vec![usize::MAX; preds.len()];
    for (rank, &b) in order.iter().enumerate() {
        number[b] = rank;
    }
    let mut idom = vec![usize::MAX; preds.len()];
    idom[order[0]] = order[0];
    loop {
        let mut changed = false;
        for &b in &order[1..] {
            let mut predecessors = preds[b].iter().copied().filter(|&p| idom[p] != usize::MAX);
            let mut common = predecessors.next().unwrap();
            for mut other in predecessors {
                while common != other {
                    if number[common] > number[other] {
                        common = idom[common];
                    } else {
                        other = idom[other];
                    }
                }
            }
            changed |= std::mem::replace(&mut idom[b], common) != common;
        }
        if !changed {
            return idom;
        }
    }
}

const SINK: &[u64] = &[
    0x016f_74d6_6ac8_fed1,
    0x0452_fc2d_2e2f_c4c3,
    0x0679_6b9a_23b4_a7b1,
    0x06bb_6e72_8c7c_99bf,
    0x072f_5fe9_6efd_27e1,
    0x07c9_3bfb_77fe_cebb,
    0x0a2e_a81c_a59d_6510,
    0x0ac6_7171_6428_1c2d,
    0x0b15_0579_54f1_321e,
    0x0d0e_7097_e89f_d890,
    0x0d6e_8ac9_3cce_a91b,
    0x1455_128c_18e8_3c3c,
    0x1512_b6b8_1c40_72ed,
    0x1c3e_d459_9d08_9240,
    0x1e49_47ea_da3d_9ee3,
    0x20ab_5ea4_4cad_8dca,
    0x20b7_8ee1_2ecd_b57d,
    0x2302_56e2_0bfd_61ab,
    0x231d_2daa_6678_9312,
    0x252d_7d19_1838_2b30,
    0x26d1_6674_15d4_754b,
    0x27ce_027e_7188_bed3,
    0x29f4_4ab9_6dc9_5ab7,
    0x29f7_805f_fefc_2e63,
    0x2a3e_e88b_e3ae_34a4,
    0x2c89_a026_6ba4_2781,
    0x2cdb_0c5a_958f_7384,
    0x2d1a_812e_23c2_b70f,
    0x2eae_3bf9_26b7_9044,
    0x3161_3f72_8a8d_1b31,
    0x3212_e1d1_8510_4746,
    0x3800_28da_a270_6e89,
    0x38ad_582f_523f_d7cf,
    0x3a65_9496_1b92_47e7,
    0x3cb9_c0c4_c2b7_4d03,
    0x3d54_7602_bded_b4eb,
    0x3eae_5710_8a7d_5624,
    0x43a9_fcb6_c263_6c61,
    0x44a9_625f_0176_9f33,
    0x4653_9424_133f_9b74,
    0x466e_c41d_3f9d_24c0,
    0x470a_bab5_c440_c9c8,
    0x4c97_c2ac_777e_bc3c,
    0x4c9c_d93d_98b9_347f,
    0x4ca6_0aaf_ca49_0f58,
    0x4fed_4bf6_248d_bea2,
    0x5002_dc85_5d7c_1bdd,
    0x501f_0865_fdf4_5dfd,
    0x503c_f21e_e399_2b39,
    0x5124_16d9_75ac_e48b,
    0x53a2_a19c_f91c_6088,
    0x5429_17a7_b1af_4dcd,
    0x5515_7e53_6826_fe12,
    0x569d_5818_db75_55f3,
    0x57a9_9301_636e_ec5a,
    0x5880_3df7_8a43_9db0,
    0x5af7_70c4_5604_f8ce,
    0x5b91_9f37_8a79_b1a1,
    0x5ee1_6a18_f3bd_e6b6,
    0x5fae_02b7_1150_4eee,
    0x61d7_c333_3b73_892d,
    0x65f7_7591_e75b_781c,
    0x669b_2530_6c10_4ad2,
    0x674e_860f_9713_b8ce,
    0x6841_73d6_c107_fe4f,
    0x68fe_f57d_3d30_ad57,
    0x69d2_6490_01d0_2e9f,
    0x6a19_b6c5_2002_3886,
    0x6a3a_8d3f_e52b_4eab,
    0x7568_b4b3_5f3f_5592,
    0x78ee_31af_6dbb_2154,
    0x7d3d_2b08_c42b_24b4,
    0x7f7b_42a2_1c8e_68e3,
    0x7fb7_50dd_1165_07fe,
    0x82b7_719a_9232_280b,
    0x8678_d3f4_3fd2_b498,
    0x87bf_9e3f_2bf2_f052,
    0x8a06_8d3c_7bcc_cc01,
    0x8a13_d3da_7f64_b8d1,
    0x8c8f_0165_ddd5_199d,
    0x8cb2_7ccf_2d50_c606,
    0x8d08_99ce_5fcf_72a7,
    0x8e6b_11ca_1df8_a4a9,
    0x9197_6f07_0701_5815,
    0x9264_6708_c365_1a59,
    0x92ce_4a77_5f0c_d0d9,
    0x92ef_2381_790a_1276,
    0x9506_d52d_41ab_fd92,
    0x9523_3550_c259_a69e,
    0x953b_edd8_dae9_8a6a,
    0x95a2_80f6_2e6f_eedf,
    0x960a_7c70_6257_ea0b,
    0x962a_7cfc_5520_cf4f,
    0x9717_5c2c_1a21_4a2f,
    0x9dc1_b864_9775_4e73,
    0x9e35_84ab_cc81_9e6c,
    0x9fb1_ebea_2c1a_32d4,
    0xa0ce_4bef_0ae9_7c3f,
    0xa2f6_4824_5d70_a85c,
    0xa416_9662_a354_9d17,
    0xa4df_980a_1c65_fdbe,
    0xa5a6_5da1_ad3c_d81a,
    0xa627_31e9_0739_f195,
    0xa62a_bba7_a1c3_5478,
    0xa887_48f4_d223_a920,
    0xa998_3f75_e1e9_74a1,
    0xaac9_1f96_d755_5409,
    0xab61_9d0b_7b76_84d2,
    0xaf2f_a610_72fa_bb44,
    0xaf6d_42b8_0481_c3a5,
    0xb243_3b5b_9845_e711,
    0xb296_4760_93fc_f4ae,
    0xb56c_b522_7f57_e719,
    0xb7a7_fb5b_a593_4a89,
    0xb7fc_9aa1_61db_dff0,
    0xbb8e_58b3_ddd9_3bfd,
    0xbbd3_01f7_2269_b78b,
    0xbd8c_9aae_0855_b150,
    0xbf1a_5424_e1b2_4d5b,
    0xc2b6_094a_1b33_5d3f,
    0xc2b9_63cd_8c15_4f0a,
    0xc2e7_c989_a53a_f30d,
    0xc381_deae_d1ad_b29e,
    0xc486_b5b0_9986_94d8,
    0xc5c4_a7e3_1b5a_a399,
    0xce9b_ffef_35f1_84db,
    0xcf4c_e294_accd_d428,
    0xd013_0073_bb6f_7a7d,
    0xd03d_2f08_eac2_2af2,
    0xd193_4235_b4c1_a802,
    0xd2c5_2fcd_9369_85b4,
    0xd434_3b9a_6e4f_2717,
    0xd46d_fa0a_9022_64ca,
    0xd84c_0ca9_2452_e526,
    0xd997_8c76_c746_d809,
    0xdafa_edf3_b3cf_3c09,
    0xdbba_7e08_0e26_ec20,
    0xdbbc_6ccc_5696_3935,
    0xdcae_ffba_207f_ac33,
    0xe10b_afd8_8a74_67ad,
    0xe211_ec7b_2591_9742,
    0xe510_f34f_4e2a_badb,
    0xe6f7_b6d9_e22c_d324,
    0xe920_d925_82cb_15f1,
    0xe932_a28b_aa58_153e,
    0xea11_00d0_f856_4245,
    0xea9a_83af_99e2_36cf,
    0xebe4_e53f_031f_5249,
    0xecdc_3a46_f8db_7a5d,
    0xefdb_8133_aabc_37fe,
    0xf133_e35e_fed2_a48a,
    0xf168_7692_9fa6_4f9f,
    0xf525_7487_f294_5fdb,
    0xf698_acc9_d4fa_6bba,
    0xf708_04d0_1fad_61ad,
    0xf7f9_f225_5196_7b84,
    0xfa19_91ba_1e69_93c1,
    0xfb25_1bdc_3c45_0bd3,
    0xfb4e_ce57_6123_f573,
    0xfc0d_cb1f_5312_423f,
    0xfd08_d25a_8c75_5b78,
    0xfee7_90e8_6903_ba4b,
];

const LOADS: &[(u64, usize)] = &[
    (0x0016_7d58_cc5a_78d7, 24),
    (0x005f_e88e_c1bd_c0c7, 24),
    (0x012a_82c0_89af_d62f, 24),
    (0x0260_409b_066f_fdbe, 24),
    (0x090e_fc0c_ef5e_b988, 0),
    (0x093c_6454_6c55_554e, 8),
    (0x0979_c518_9155_cf3f, 48),
    (0x0c03_80d9_ec64_8626, 24),
    (0x0cbe_6b2e_e9a4_3fc6, 24),
    (0x0d1c_025b_120f_0769, 24),
    (0x0ee4_52e7_9fc5_b98c, 24),
    (0x0f73_a9ae_763e_96e2, 24),
    (0x11d1_53b2_f0b8_07ee, 24),
    (0x11f6_0daa_8507_5500, 24),
    (0x12c1_f0c6_92c4_bd3a, 0),
    (0x13f1_8b27_1bfd_aca6, 24),
    (0x149c_b350_8b98_9d0e, 24),
    (0x1866_7fd5_9883_2386, 24),
    (0x18bb_b989_c875_c8fb, 24),
    (0x191e_caed_66ee_a3b1, 0),
    (0x1921_f28e_f78e_3a4b, 24),
    (0x1ac5_f634_86c4_698b, 24),
    (0x203f_78ef_ece5_bbdf, 24),
    (0x2383_3b14_3a9d_f9a1, 24),
    (0x2862_e80a_e0bf_bd1f, 24),
    (0x2b99_09d1_7b2f_919a, 0),
    (0x2bb2_3624_d292_d127, 24),
    (0x2dc3_64df_5d32_78b8, 24),
    (0x2f12_d0f6_39fb_7ed0, 24),
    (0x31c6_eff3_a81e_08d9, 24),
    (0x32ea_e53e_f249_8b71, 24),
    (0x34fb_51b8_a031_2e82, 24),
    (0x3595_cb5d_0495_7f19, 8),
    (0x35b8_05a0_42cf_5b81, 24),
    (0x369c_be90_6ea7_2764, 24),
    (0x374c_ff5e_94fe_e812, 24),
    (0x3c06_7b19_9b10_fea2, 24),
    (0x3c58_e939_3d9e_4736, 24),
    (0x3ca0_4b54_7dcb_4960, 24),
    (0x3ce1_5f2b_d17b_699c, 24),
    (0x3e69_92c0_64c7_2c10, 24),
    (0x3ec6_2eca_bb36_f1d2, 24),
    (0x40bb_5387_94d4_2890, 24),
    (0x41b1_fbed_3ee9_b8ff, 24),
    (0x43ce_3255_529b_200a, 24),
    (0x481d_8caa_494c_661c, 24),
    (0x4a88_a973_2b2f_30c4, 24),
    (0x4b3d_2c8f_7a15_e7a1, 24),
    (0x4e12_d1e7_c112_dfc2, 24),
    (0x4f9e_4161_d703_f789, 24),
    (0x5515_3ab8_21a6_6fce, 24),
    (0x5611_868d_9668_1884, 0),
    (0x5665_1bed_4bb4_bc8a, 24),
    (0x585e_cfc8_622d_ffca, 24),
    (0x5987_4b28_fd64_363d, 24),
    (0x5bd9_5fde_c765_c0d6, 24),
    (0x5d62_7391_703f_cb4c, 24),
    (0x5db1_99c4_1c57_4f29, 24),
    (0x5e98_acb3_2ee7_2e90, 24),
    (0x60a5_0def_d311_ed8d, 24),
    (0x60aa_3af5_24b8_e3d4, 0),
    (0x6231_d4a8_e88f_458c, 24),
    (0x6498_50fa_d69f_9228, 24),
    (0x65de_113e_23fa_4fdd, 24),
    (0x6697_dff1_5287_e544, 8),
    (0x692c_b535_fafd_8de9, 24),
    (0x6a62_009b_c6a4_146e, 24),
    (0x6a84_008f_d80c_7e59, 8),
    (0x6afa_b03d_484f_dba3, 24),
    (0x6b21_ace6_e559_fae0, 24),
    (0x6b57_e37f_e499_c6e7, 24),
    (0x6bb4_93a3_9685_ddcc, 24),
    (0x6d66_d5fc_e7b0_3ecc, 24),
    (0x6e3d_d0a7_22db_7fbd, 24),
    (0x72da_0ba1_efae_c1e0, 24),
    (0x738c_1f40_89f1_4c47, 24),
    (0x7493_0ddd_74e3_6464, 24),
    (0x756f_a3f4_e4b4_e935, 24),
    (0x7596_a400_7e37_2293, 48),
    (0x75cb_dae3_b2da_61bf, 24),
    (0x764c_a63d_aec9_c616, 24),
    (0x776d_835d_a5ff_a646, 24),
    (0x7855_4d2d_f24d_ebb4, 0),
    (0x7a07_1f90_6f98_311b, 24),
    (0x7b53_bfb9_08e6_00dc, 24),
    (0x7bde_fdfd_e461_f6e3, 24),
    (0x7ce8_3073_9b01_8ff3, 24),
    (0x804b_342c_b4b9_d1e9, 24),
    (0x8080_af82_aaac_33df, 24),
    (0x80e6_426b_cce9_ceb7, 0),
    (0x8258_5ef9_bcdc_4f9f, 48),
    (0x82a2_ad6d_0741_7d36, 24),
    (0x84ea_fa50_504b_c9ef, 24),
    (0x84f2_6a52_a0d1_6172, 24),
    (0x85ea_ffa5_9a3a_6ecf, 48),
    (0x87e1_b24c_2ba5_f304, 24),
    (0x88f6_e5d9_3449_43be, 24),
    (0x89a6_2261_7919_c92a, 0),
    (0x8bbc_bda6_008e_aa37, 24),
    (0x9037_76ba_469c_8bac, 0),
    (0x90a0_692a_f432_0129, 24),
    (0x90f6_6a7c_e8cd_6085, 24),
    (0x93b7_1eca_ee34_1239, 24),
    (0x9417_2d16_747e_d84e, 24),
    (0x945e_be8a_c96f_3b06, 24),
    (0x9662_5151_12a3_f961, 24),
    (0x9701_445d_b7a7_e2f9, 24),
    (0x9716_fb5c_1969_92bd, 24),
    (0x994f_3767_080d_25e7, 48),
    (0x99bd_cd7c_5640_452d, 24),
    (0x9a33_a94e_2820_9a2f, 24),
    (0x9aa6_1fc9_3f91_d095, 24),
    (0x9ad3_5778_22ed_8af2, 24),
    (0x9aff_566c_a0fa_7c98, 8),
    (0x9b33_0a4c_15bc_3e97, 0),
    (0x9bbe_c8ce_692d_7468, 24),
    (0x9c21_ed0b_8e1a_3435, 24),
    (0x9c66_37ef_8c1f_1d96, 24),
    (0xa108_118d_1cfe_4b92, 0),
    (0xa126_6cc7_391a_e0d6, 24),
    (0xa2d8_80ad_5dea_1f45, 24),
    (0xa5dc_db5a_b74b_eaeb, 8),
    (0xa6a6_702e_5c2a_8ba9, 24),
    (0xa764_02b7_1586_13cf, 24),
    (0xa96b_b7e1_9625_fc8d, 24),
    (0xab8b_d5a9_904b_af76, 24),
    (0xada8_ac71_a435_8fc2, 0),
    (0xaf42_85d1_da44_a96e, 24),
    (0xafee_a48b_bb99_13ad, 24),
    (0xb084_beb3_ae6e_27e3, 24),
    (0xb0b6_a262_2d6e_72f0, 24),
    (0xb2b2_4814_c181_f319, 24),
    (0xb307_7d23_eaff_71b8, 24),
    (0xb365_92a0_0a91_1fd2, 8),
    (0xb461_7349_31c9_23ed, 24),
    (0xb48d_48f8_304e_5bd3, 24),
    (0xb493_9788_e50c_1ed7, 24),
    (0xb723_18ff_95f3_61f0, 24),
    (0xb90a_d53e_a8b0_86b0, 24),
    (0xba98_65c7_1b8d_1947, 0),
    (0xc07f_3f55_1c2e_4dbc, 24),
    (0xc0f0_db84_d228_f441, 8),
    (0xc331_4946_6b53_52ed, 24),
    (0xc568_7f9e_c968_48e8, 8),
    (0xc5ff_a556_ab92_6155, 24),
    (0xc60a_8cc2_6834_70c3, 24),
    (0xc7b9_d33d_04ce_489f, 24),
    (0xc7fe_ccae_4e01_e454, 24),
    (0xc82b_7a0b_51f8_f8a9, 24),
    (0xcabb_8759_9722_e59a, 24),
    (0xcaf9_6a32_2914_5fa6, 24),
    (0xcd34_b8dd_52ee_5c0c, 24),
    (0xcdfe_fd6c_8bb5_dddd, 24),
    (0xce30_cb33_0ef3_4306, 24),
    (0xcf7a_9d32_8289_d2a8, 24),
    (0xd2bb_e106_855b_ffb0, 0),
    (0xd6c4_91e1_d17d_60cb, 0),
    (0xd7db_5773_1ada_919b, 24),
    (0xd846_45ae_bf8d_ca8f, 24),
    (0xdb18_772f_ff8e_2c62, 24),
    (0xdb48_35a3_6444_9a45, 0),
    (0xdd24_ff46_af3a_e6ee, 24),
    (0xdd98_419e_b738_db95, 24),
    (0xde63_a341_789d_addc, 24),
    (0xdeec_5fb8_6d9c_c5f3, 24),
    (0xdf3a_ef23_e6df_0b24, 24),
    (0xdf4b_2c77_98c1_4c90, 24),
    (0xe500_8781_a83e_9e6d, 24),
    (0xe59d_263e_a2af_2987, 24),
    (0xe70d_cdec_3cdc_b398, 24),
    (0xe71c_92f2_a86c_8760, 24),
    (0xe74c_876b_d581_859b, 24),
    (0xe9c3_9e7e_fe3c_508d, 24),
    (0xea2e_adde_5509_0b27, 24),
    (0xec6e_4c36_3cf9_ef2b, 24),
    (0xed73_4c95_3c0e_ac78, 24),
    (0xede5_9e0c_382b_d4d9, 24),
    (0xef54_0905_3e14_aa82, 8),
    (0xf38d_99b7_a224_77c9, 24),
    (0xf580_4c93_b00e_a73e, 24),
    (0xf5e4_7a11_3186_781b, 48),
    (0xf6de_be38_acf4_52d0, 24),
    (0xf841_ad74_ec6e_7367, 48),
    (0xfaf3_5727_25cb_7766, 24),
    (0xfe66_0f2d_6d57_de76, 24),
    (0xff2a_fa5e_9a46_0ff0, 0),
];

const ALU: &[(u64, usize)] = &[
    (0x005f_e88e_c1bd_c0c7, 64),
    (0x017e_20bf_5d2a_2258, 8),
    (0x0296_ce70_9dc0_1870, 0),
    (0x02a1_fac6_9125_ab5e, 0),
    (0x0365_b498_7048_1324, 0),
    (0x043d_bac8_8f8a_b0a8, 40),
    (0x04b9_be37_56e8_f41c, 8),
    (0x04fd_4201_76be_05c1, 8),
    (0x068c_90ba_dc86_f1fd, 0),
    (0x0aab_f997_8d6c_1976, 24),
    (0x0ae8_7df5_7872_cddb, 0),
    (0x0ee1_af2a_410b_17d8, 0),
    (0x0f50_af1b_e363_3c5d, 0),
    (0x11da_bf90_4dba_c60f, 0),
    (0x14c0_0e88_8b4d_f658, 0),
    (0x15a5_b58a_3a22_df2a, 24),
    (0x1645_1b58_7a42_9a6b, 24),
    (0x17b5_286d_402a_7c0c, 8),
    (0x1870_bb96_33c3_0fc4, 0),
    (0x1c0f_661c_9c0e_ea75, 0),
    (0x1cd9_bc63_4417_a981, 16),
    (0x1d15_96be_c433_ed11, 24),
    (0x1da5_c483_6082_6443, 0),
    (0x1dec_828f_0954_b4dd, 24),
    (0x1fa9_3fce_a486_9fa8, 4),
    (0x2005_608c_4d89_4b16, 0),
    (0x21bd_0083_6e1d_fae5, 0),
    (0x21d2_7f78_5da6_d2b1, 0),
    (0x21e7_1a82_55a2_3fba, 8),
    (0x235e_5686_9c1e_a883, 24),
    (0x2374_acfc_10e2_856d, 0),
    (0x2630_8057_e187_c810, 4),
    (0x26d1_6674_15d4_754b, 0),
    (0x2841_6f24_b28f_7fd7, 0),
    (0x2891_d4c7_23a1_1554, 8),
    (0x28c7_0aed_4966_6625, 0),
    (0x29f4_4ab9_6dc9_5ab7, 0),
    (0x2ace_cda8_040b_3e85, 0),
    (0x2b6c_0038_3564_a6e5, 40),
    (0x2c06_2bc4_2807_dc97, 0),
    (0x2cbe_6dcb_808c_eb68, 8),
    (0x2e51_149d_58cc_6777, 0),
    (0x2ee0_26ab_4e20_bbd5, 16),
    (0x2f1e_044d_7a49_d13f, 0),
    (0x2f44_1e74_fcaa_1bcc, 0),
    (0x3002_60ed_d287_4f2d, 0),
    (0x3033_2cf8_7c4e_0eae, 24),
    (0x308f_b94a_cd6b_ff45, 0),
    (0x3161_3f72_8a8d_1b31, 4),
    (0x3186_77e7_a4d2_85a0, 0),
    (0x32b6_25e0_6f10_6d8c, 0),
    (0x3307_6f25_f143_6137, 0),
    (0x3329_8f35_0b29_352f, 40),
    (0x374c_ff5e_94fe_e812, 64),
    (0x3a08_7a87_f2a2_ad3c, 40),
    (0x3b40_8d7e_675f_ddc5, 16),
    (0x3c06_7b19_9b10_fea2, 0),
    (0x3d23_35ab_02ec_2b60, 0),
    (0x3d87_83a4_4ba8_d08e, 24),
    (0x3e7b_4f54_2f8d_f12c, 0),
    (0x3e8a_d598_8701_d3f6, 8),
    (0x3eae_5710_8a7d_5624, 0),
    (0x3fc3_a49c_f529_4684, 0),
    (0x4174_6154_e104_5330, 40),
    (0x41f0_4527_507d_7f25, 0),
    (0x423a_583d_79f5_f21f, 0),
    (0x4577_5836_ae46_23a8, 24),
    (0x45b5_9cf5_905c_e5ea, 0),
    (0x4a06_c1fe_f188_3693, 0),
    (0x4c8d_9b5b_cc24_f746, 24),
    (0x4e12_d1e7_c112_dfc2, 40),
    (0x4ef7_f52b_61ea_7cb6, 8),
    (0x4f09_104d_af5b_a5ca, 8),
    (0x4f23_fd8d_9948_2703, 16),
    (0x509c_6f56_87ee_4a8a, 0),
    (0x5257_b845_b0f2_3ebc, 24),
    (0x53a2_6a5e_e82b_56d8, 64),
    (0x53a2_a19c_f91c_6088, 0),
    (0x5408_a8dd_45df_9e6f, 8),
    (0x5417_e116_be84_e0de, 40),
    (0x55ea_e1d7_aadf_5e8d, 40),
    (0x5681_f3ef_ec02_7bb3, 0),
    (0x5880_3df7_8a43_9db0, 0),
    (0x5a53_c4e2_b914_4bea, 0),
    (0x5a80_1f1f_568c_7abd, 4),
    (0x5af7_70c4_5604_f8ce, 0),
    (0x5bd9_5fde_c765_c0d6, 0),
    (0x5c32_8c66_aebf_35c2, 0),
    (0x5db1_99c4_1c57_4f29, 8),
    (0x5ed7_8af7_7dc3_f3e2, 8),
    (0x5ee1_6a18_f3bd_e6b6, 0),
    (0x5f76_8f03_3823_d36b, 16),
    (0x60a5_0def_d311_ed8d, 0),
    (0x611b_6752_059e_35b4, 8),
    (0x61e4_83a1_5593_e589, 24),
    (0x6318_f669_e4f1_7d65, 24),
    (0x649a_a1b6_4998_a5f2, 0),
    (0x656f_dcac_1e85_f2ea, 0),
    (0x6578_e645_5aa7_bedc, 8),
    (0x657f_de7e_6b7c_5022, 8),
    (0x6580_f48b_beec_508d, 24),
    (0x65f7_7591_e75b_781c, 0),
    (0x6651_6eaa_ae26_1850, 4),
    (0x6663_f768_dce7_7155, 24),
    (0x6714_207e_d48b_0464, 0),
    (0x674b_aed2_c9ef_9873, 8),
    (0x6779_f6d8_f122_374e, 0),
    (0x677e_a27c_05f1_a634, 0),
    (0x6841_73d6_c107_fe4f, 0),
    (0x68fe_f57d_3d30_ad57, 0),
    (0x692c_b535_fafd_8de9, 40),
    (0x6937_838f_6f0a_9992, 0),
    (0x69f8_0c99_0358_862a, 0),
    (0x6b21_ace6_e559_fae0, 64),
    (0x6f6b_8d4b_aad1_8e0c, 0),
    (0x719b_0891_b412_3ed6, 0),
    (0x71fd_4098_91c4_0b7a, 8),
    (0x731a_3917_1b56_8298, 0),
    (0x7343_c650_4167_9e8f, 8),
    (0x736b_337d_48bc_0c57, 64),
    (0x7568_b4b3_5f3f_5592, 0),
    (0x75bd_00da_58a1_615c, 8),
    (0x76c4_1221_2231_2996, 8),
    (0x7923_14ea_e4f7_da77, 4),
    (0x7ae8_56a0_595f_0cbe, 0),
    (0x7b53_bfb9_08e6_00dc, 0),
    (0x7d07_7fd8_137c_7db1, 24),
    (0x7d3d_2b08_c42b_24b4, 24),
    (0x7df9_3cf7_3545_c643, 0),
    (0x7e20_7eb5_be12_cde0, 0),
    (0x7e39_ed4b_9938_3eeb, 0),
    (0x7f7b_42a2_1c8e_68e3, 40),
    (0x7fb7_50dd_1165_07fe, 0),
    (0x8228_bad3_c320_157c, 0),
    (0x8321_0228_2628_1144, 8),
    (0x84f2_6a52_a0d1_6172, 0),
    (0x8528_18c4_4e20_dc70, 24),
    (0x857b_2e13_c9cc_107f, 40),
    (0x8678_d3f4_3fd2_b498, 16),
    (0x88aa_1ffc_c2d1_79f2, 64),
    (0x8973_6274_90ff_e1a2, 0),
    (0x899b_c578_934b_c5be, 0),
    (0x8a62_1a22_0947_67f3, 0),
    (0x8be3_f98f_633e_3561, 0),
    (0x8c0c_0024_c3c5_57dc, 16),
    (0x8ded_0d53_f8c5_1e1f, 0),
    (0x8f69_0b0f_5dbb_ce02, 16),
    (0x8fc7_2d8f_a74c_12f0, 40),
    (0x93b7_1eca_ee34_1239, 0),
    (0x9417_2d16_747e_d84e, 0),
    (0x9426_8e8e_ff4d_c1a2, 8),
    (0x94f4_fdd6_3217_f833, 0),
    (0x9508_8e9d_d852_95fd, 0),
    (0x953b_edd8_dae9_8a6a, 0),
    (0x9630_030a_53ec_d8ce, 0),
    (0x963e_8907_0f3c_fff7, 40),
    (0x9728_0daf_2984_9c04, 0),
    (0x983a_4ff5_b7f5_e8b6, 8),
    (0x98bd_9f9a_e5f9_c7e3, 0),
    (0x98c5_128c_42d1_40fe, 0),
    (0x9ada_5cf0_1caf_fc72, 0),
    (0x9ae1_a9db_f3fb_93b7, 0),
    (0x9b89_a04a_a543_7ac8, 8),
    (0x9bfc_2a16_c35c_b95b, 16),
    (0x9c10_0baa_9420_81c7, 0),
    (0x9c21_ed0b_8e1a_3435, 4),
    (0x9e34_f46b_ca16_1e5f, 0),
    (0x9e35_84ab_cc81_9e6c, 0),
    (0x9f4f_b3cf_c4b1_ade5, 0),
    (0x9fac_e328_4b08_13a6, 0),
    (0xa054_e7d6_0e88_2066, 0),
    (0xa23a_cd1b_8bc1_8558, 16),
    (0xa2f4_056b_2111_5d43, 0),
    (0xa4fc_ba22_59cd_aae0, 0),
    (0xa526_d35f_b055_216b, 24),
    (0xa56a_5849_96af_b040, 0),
    (0xa5a6_5da1_ad3c_d81a, 4),
    (0xa62a_bba7_a1c3_5478, 0),
    (0xa6f7_1be5_fde7_9621, 24),
    (0xa83d_c955_b7fb_a106, 4),
    (0xa851_1d5e_d06d_3d9e, 24),
    (0xa8e5_e4f0_2080_1f78, 0),
    (0xa97a_5ee6_3467_4a04, 8),
    (0xa9a0_b814_cd93_8ec0, 4),
    (0xaad4_5a3a_bf2d_d14e, 0),
    (0xab86_c58d_fc01_72fa, 0),
    (0xab8b_697b_8261_7abf, 0),
    (0xadb3_ace5_98f9_5ee2, 40),
    (0xb108_3054_5a11_3125, 24),
    (0xb3fa_b6a7_f39d_1a6a, 0),
    (0xb4bb_edc8_5902_060e, 24),
    (0xb77c_96c8_aa16_87eb, 0),
    (0xb986_f4ed_d4ed_5e53, 8),
    (0xbb12_6ca8_a9cf_fa15, 8),
    (0xbc42_41ef_52a0_fcea, 8),
    (0xbcf6_1fb3_80f0_b1c1, 24),
    (0xc018_9175_9d6c_4f2f, 0),
    (0xc07f_3f55_1c2e_4dbc, 8),
    (0xc0b5_6ee9_03fc_6dfb, 24),
    (0xc18c_d310_64bf_3032, 0),
    (0xc2b6_094a_1b33_5d3f, 0),
    (0xc2b9_63cd_8c15_4f0a, 0),
    (0xc4c7_0b24_fb9a_9e6f, 0),
    (0xc544_60b5_beb4_c89e, 8),
    (0xc63d_5562_b559_c111, 0),
    (0xc7b9_d33d_04ce_489f, 8),
    (0xc7ed_e3ef_60c9_fa72, 16),
    (0xc82b_7a0b_51f8_f8a9, 16),
    (0xc881_e543_ae1c_b529, 0),
    (0xc894_89af_d89e_e7f0, 0),
    (0xc89f_7bd3_8af4_f529, 24),
    (0xc962_201c_ddbd_d7dd, 40),
    (0xc98d_45f9_c075_7861, 0),
    (0xca09_7b86_9baa_1595, 24),
    (0xcbb0_b60f_b1cb_40a9, 16),
    (0xcfa4_81f1_3ee3_3032, 8),
    (0xd1ba_b293_b985_5d7a, 0),
    (0xd70d_71e1_01ff_8672, 0),
    (0xd84e_50da_d3dc_0a3e, 8),
    (0xd9b6_b034_9db3_f236, 64),
    (0xd9d9_ace5_f3e3_024d, 24),
    (0xda22_b2ad_fd4f_76d3, 16),
    (0xdab5_c088_9d67_030a, 24),
    (0xdbba_add2_8af3_826d, 24),
    (0xdcae_ffba_207f_ac33, 40),
    (0xdef5_ac33_afbb_2d73, 8),
    (0xe3c5_c6e1_a15f_4cd2, 0),
    (0xe4f1_80d7_0ad8_4a74, 64),
    (0xe831_c973_bd33_5f0d, 4),
    (0xe8ac_ddeb_40f1_4cdf, 0),
    (0xea2e_adde_5509_0b27, 0),
    (0xeb85_ee57_dc64_978f, 0),
    (0xef53_53ad_d296_9464, 24),
    (0xf0ae_e31b_12ff_cb28, 24),
    (0xf186_652c_a89d_233f, 4),
    (0xf2b4_1c69_14a3_9f9f, 24),
    (0xf34f_6567_3310_ac88, 0),
    (0xf379_0837_7359_2727, 0),
    (0xf42a_dc42_cef3_4cf9, 0),
    (0xf5e5_0eb2_108c_425b, 8),
    (0xf607_be37_ee4f_ba77, 0),
    (0xf708_04d0_1fad_61ad, 64),
    (0xf9ee_2986_6711_515f, 0),
    (0xfa35_34fe_1e40_6e51, 0),
    (0xfac8_3bab_0f42_512e, 0),
    (0xfd08_d25a_8c75_5b78, 4),
    (0xfdd4_57cb_5a6f_39a8, 0),
    (0xfe66_0f2d_6d57_de76, 0),
    (0xfede_27dd_6690_85cf, 24),
    (0xfee7_90e8_6903_ba4b, 16),
    (0xffd4_0374_0726_aafa, 24),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tables_are_sorted_and_exact() {
        for table in [LOADS, ALU] {
            assert!(table.windows(2).all(|w| w[0].0 < w[1].0));
            for &(hash, n) in table {
                assert_eq!(pad(table, hash), Some(n));
            }
            assert_eq!(pad(table, 0), None);
        }
        assert!(SINK.windows(2).all(|w| w[0] < w[1]));
    }
}
