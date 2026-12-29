//! Work needed only for a pixel's colours, after the last decision to
//! discard a whole quad. A read with implicit gradients still sees all
//! four lanes, including the helpers. No computation moves up a branch.

use super::{Bin, Cast, Module, Op, Term, V, for_each_operand, pred, successors};

impl Module {
    /// Only these operations take an element of a pixel input signature.
    /// An unexpected kind of evaluation, an index we cannot read or a
    /// second row leaves the original information in place.
    pub(crate) fn pixel_input_reads(&self, elements: usize) -> Option<(Vec<u8>, bool)> {
        let mut used = vec![0u8; elements];
        let mut corners = false;
        for block in &self.blocks {
            for &i in &block.body {
                let Op::Call(f, args) = &self.insts[i as usize].op else { continue };
                let name = self.funcs[*f as usize].name.strip_prefix("dx.op.")?;
                let op = if name.starts_with("loadInput.") {
                    4
                } else if name.starts_with("attributeAtVertex.") {
                    corners = true;
                    137
                } else if name.starts_with("eval") || name.starts_with("loadInput") || name.starts_with("attributeAtVertex") {
                    return None;
                } else {
                    continue;
                };
                let &[code, index, row, col, _] = args.as_slice() else { return None };
                if self.int_value(code) != Some(op) || self.int_value(row) != Some(0) {
                    return None;
                }
                let at = usize::try_from(self.int_value(index)?).ok()?;
                let bit = self.int_value(col)?;
                if !(0..4).contains(&bit) {
                    return None;
                }
                *used.get_mut(at)? |= 1 << bit;
            }
        }
        Some((used, corners))
    }

    /// The vote made by Lower::quad_live. Each of the four lanes contributes
    /// the same value in both the lane's own and the other lanes' tests.
    fn quad_word(&self, vote: V) -> Option<(V, V, u32)> {
        let V::Inst(i) = vote else { return None };
        let Op::Cmp(pred::NE, mut any, zero) = self.insts[i as usize].op else { return None };
        let id = i;
        if self.int_k(zero) != Some((32, 0)) {
            return None;
        }
        let mut from = None;
        for lane in (0..4).rev() {
            let V::Inst(i) = any else { return None };
            let Op::Bin(Bin::Or, rest, V::Inst(read)) = self.insts[i as usize].op else { return None };
            let Op::Call(f, args) = &self.insts[read as usize].op else { return None };
            let &[_, value, index] = args.as_slice() else { return None };
            if self.funcs[*f as usize].name != "dx.op.quadReadLaneAt.i32"
                || self.int_k(index) != Some((32, lane))
                || from.is_some_and(|v| v != value)
            {
                return None;
            }
            from = Some(value);
            any = rest;
        }
        let V::Inst(i) = any else { return None };
        let Op::Cast(Cast::ZExt, own) = self.insts[i as usize].op else { return None };
        (from == Some(any)).then_some((any, own, id))
    }

    fn votes_together(&self, vote: V) -> bool {
        self.quad_word(vote).is_some()
    }

    /// One value for a whole quad by two exchanges. The first makes the
    /// union of each row, then the second joins the rows. Both operations
    /// stay with the original vote, after the test for helper lanes.
    pub(crate) fn compact_quad_votes(&mut self) -> usize {
        use super::super::Attr;

        if !self.func_ids.contains_key("dx.op.quadReadLaneAt.i32") {
            return 0;
        }
        let tree = self.dominator_tree();
        let mut changed = 0;
        for b in tree.order {
            let Some(Term::CondBr(vote, yes, no)) = self.blocks[b].term else { continue };
            let Some((word, own, id)) = self.quad_word(vote) else { continue };
            // Require the lowering's contiguous vote in this very block.
            // A moved part, or a discard within it, stays as is.
            let body = &self.blocks[b].body;
            let Some(at) = body.iter().position(|&i| i == id) else { continue };
            if at < 8 {
                continue;
            }
            let mut p = word;
            let mut whole = true;
            for pair in body[at - 8..at].chunks_exact(2) {
                if !matches!(self.insts[pair[1] as usize].op, Op::Bin(Bin::Or, a, V::Inst(r)) if a == p && r == pair[0]) {
                    whole = false;
                    break;
                }
                p = V::Inst(pair[1]);
            }
            if !whole || !matches!(self.insts[id as usize].op, Op::Cmp(_, a, _) if a == p) {
                continue;
            }
            let leaf = |k: usize| {
                tree.preds[k] == [b] && self.blocks[k].phis.is_empty() && matches!(self.blocks[k].term, Some(Term::Ret))
            };
            if yes != no && leaf(yes) && leaf(no)
                && let Some((_, discards)) = self.last_pixel_discards(own, yes, no)
            {
                // An active survivor always voted for itself. Every other
                // active pixel is killed on either arm, before any store.
                // No derivative or exchange follows the branch on either arm.
                self.blocks[b].term = Some(Term::CondBr(own, yes, no));
                self.blocks[yes].body.retain(|i| !discards.contains(i));
            } else {
                let ty = self.int(32);
                let old_len = self.blocks[b].body.len();
                let mut value = word;
                for dir in [0, 1] {
                    let op = self.i8(dir);
                    let neighbour = self.emit_dx_op(b, "quadOp.i32", Attr::NoUnwind, ty, 123, &[value, op]);
                    value = self.bin(b, Bin::Or, value, neighbour);
                }
                let body = &mut self.blocks[b].body;
                let new = body.split_off(old_len);
                body.splice(at..at, new);
                let Op::Cmp(_, ref mut any, _) = self.insts[id as usize].op else { unreachable!() };
                *any = value;
            }
            changed += 1;
        }
        if changed != 0 {
            self.drop_dead_insts(&self.effects());
            self.drop_unused_functions();
        }
        changed
    }

    /// Vote input = live && !helper. Reject an earlier output, a different
    /// kill on either side, and any memory access or use of another lane.
    fn last_pixel_discards(&self, own: V, yes: usize, no: usize) -> Option<(V, Vec<u32>)> {
        let V::Inst(i) = own else { return None };
        let Op::Bin(Bin::And, a, b) = self.insts[i as usize].op else { return None };
        let negated = |v: V| {
            let V::Inst(i) = v else { return None };
            let Op::Bin(Bin::Xor, x, y) = self.insts[i as usize].op else { return None };
            if self.int_k(y) == Some((1, 1)) {
                Some(x)
            } else if self.int_k(x) == Some((1, 1)) {
                Some(y)
            } else {
                None
            }
        };
        let regular = |v: V| {
            let Some(V::Inst(i)) = negated(v) else { return false };
            matches!(&self.insts[i as usize].op, Op::Call(f, _) if self.funcs[*f as usize].name == "dx.op.isHelperLane.i1")
        };
        let live = if regular(b) { a } else if regular(a) { b } else { return None };
        let mut remove = Vec::new();
        let mut outputs = false;
        for k in [yes, no] {
            let mut discards = false;
            for &i in &self.blocks[k].body {
                match &self.insts[i as usize].op {
                    Op::Bin(..) | Op::Cmp(..) | Op::Cast(..) | Op::Select(..) | Op::Extract(..) => {}
                    Op::Call(f, args) => {
                        let func = self.funcs[*f as usize].name.strip_prefix("dx.op.")?.split('.').next()?;
                        match func {
                            // Some unary instructions take differences between neighbours.
                            // Admit just abs, saturate and multiply-add.
                            "unary" if matches!(self.int_k(*args.first()?), Some((32, 6 | 7))) => {}
                            "tertiary" if self.int_k(*args.first()?) == Some((32, 46)) => {}
                            "discard" if negated(*args.get(1)?) == Some(live) => {
                                discards = true;
                                if k == yes {
                                    remove.push(i);
                                }
                            }
                            "storeOutput" if k == yes && discards => outputs = true,
                            _ => return None,
                        }
                    }
                    _ => return None,
                }
            }
            if !discards {
                return None;
            }
        }
        outputs.then_some((live, remove))
    }

    /// The lowering can repeat a discard in front of each render target,
    /// and keep the old colour where that very test kills the pixel.
    /// In the last lane-private part of a block only one outcome can be
    /// seen. Keep the first discard in place and every original output.
    /// Do not use the observation before the last read, exchange, derivative
    /// or other effect. Other tests in the same suffix keep the whole suffix.
    pub(crate) fn final_pixel_colours(&mut self) -> usize {
        if !self.func_ids.contains_key("dx.op.discard") {
            return 0;
        }
        // Even a dead colour can hold a class test or a depth calculation.
        // Do not change the rounding of a shared operation used by the live one.
        let before = self.fast_fp.then(|| self.strict_fp_insts());
        let mut count = 0;
        for b in 0..self.blocks.len() {
            if !matches!(self.blocks[b].term, Some(Term::Ret)) {
                continue;
            }
            let tail = |i: u32| {
                match &self.insts[i as usize].op {
                    Op::Bin(..) | Op::Cmp(..) | Op::Cast(..) | Op::Extract(..) | Op::Select(..) => true,
                    Op::Call(f, args) => match self.funcs[*f as usize].name.as_str() {
                        "dx.op.unary.f32" => args.first().is_some_and(|&v| matches!(self.int_k(v), Some((32, 6 | 7)))),
                        "dx.op.tertiary.f32" => args.first().is_some_and(|&v| self.int_k(v) == Some((32, 46))),
                        "dx.op.discard" | "dx.op.storeOutput.i32" | "dx.op.storeOutput.f32" => true,
                        _ => false,
                    },
                    _ => false,
                }
            };
            let body = &self.blocks[b].body;
            let start = body.iter().rposition(|&i| !tail(i)).map_or(0, |at| at + 1);
            let mut first = None;
            let mut again = Vec::new();
            let mut output = false;
            let mut fits = true;
            for &i in &body[start..] {
                let Op::Call(f, args) = &self.insts[i as usize].op else { continue };
                match self.funcs[*f as usize].name.as_str() {
                    "dx.op.discard" => {
                        let &[_, kill @ V::Inst(_)] = args.as_slice() else { fits = false; break };
                        match first {
                            None => first = Some(kill),
                            Some(v) if v == kill => again.push(i),
                            _ => { fits = false; break; }
                        }
                    }
                    "dx.op.storeOutput.i32" | "dx.op.storeOutput.f32" => {
                        if first.is_none() {
                            fits = false;
                            break;
                        }
                        output = true;
                    }
                    _ => {}
                }
            }
            let Some(kill @ V::Inst(index)) = first else { continue };
            if !fits || !output {
                continue;
            }
            let live = match self.insts[index as usize].op {
                Op::Bin(Bin::Xor, a, c) if self.int_k(c) == Some((1, 1)) => Some(a),
                Op::Bin(Bin::Xor, c, a) if self.int_k(c) == Some((1, 1)) => Some(a),
                _ => None,
            };
            // Touch only the colour operand. A selected value used for
            // another calculation must keep both arms, even on a dead lane.
            let mut known = std::collections::HashMap::new();
            for &i in &body[start..] {
                match &mut self.insts[i as usize].op {
                    Op::Select(which, yes, no) => {
                        let value = if Some(*which) == live {
                            *yes
                        } else if *which == kill {
                            *no
                        } else {
                            continue;
                        };
                        let value = known.get(&value).copied().unwrap_or(value);
                        known.insert(V::Inst(i), value);
                    }
                    Op::Call(f, args) if matches!(self.funcs[*f as usize].name.as_str(), "dx.op.storeOutput.i32" | "dx.op.storeOutput.f32") => {
                        if let [_, _, _, _, value] = args.as_mut_slice()
                            && let Some(&kept) = known.get(value)
                        {
                            *value = kept;
                            count += 1;
                        }
                    }
                    _ => {}
                }
            }
            count += again.len();
            if !again.is_empty() {
                self.blocks[b].body.retain(|i| !again.contains(i));
            }
        }
        if count != 0 {
            if let Some(before) = before {
                self.strict_before_colours = before;
            }
            self.drop_dead_insts(&self.effects());
            self.drop_unused_functions();
        }
        count
    }

    /// If a condition known much earlier is required for the last live
    /// test, turn back whole rejected quads before shading them. Do not
    /// remove the final test. All four lanes (including helpers) of a
    /// surviving quad continue through the original control flow.
    pub(crate) fn reject_empty_quads(&mut self) -> usize {
        use super::super::Attr;

        let Some((at, first)) = self.first_pixel_test() else { return 0 };
        let pass = self.new_block();
        let stop = self.new_block();
        // Only the phis stay. The previous branch, its body and its
        // incoming edges at successor phis now belong to the pass block.
        self.blocks[pass].body = std::mem::take(&mut self.blocks[at].body);
        self.blocks[pass].term = self.blocks[at].term;
        for &s in successors(self.blocks[pass].term).iter() {
            for &id in &self.blocks[s].phis {
                if let Op::Phi(ref mut entries) = self.insts[id as usize].op {
                    for (_, origin) in entries {
                        if *origin == at {
                            *origin = pass;
                        }
                    }
                }
            }
        }

        let yes = self.bool(true);
        let no = self.bool(false);
        let i1 = self.int(1);
        let i32t = self.int(32);
        let zero = self.i32(0);
        let void = self.void();
        let helper = self.emit_dx_op(at, "isHelperLane.i1", Attr::ReadOnly, i1, 221, &[]);
        let visible = self.select(at, helper, no, first);
        let mut any = self.cast(at, Cast::ZExt, visible, i32t);
        for dir in [0, 1] {
            let op = self.i8(dir);
            let neighbour = self.emit_dx_op(at, "quadOp.i32", Attr::NoUnwind, i32t, 123, &[any, op]);
            any = self.bin(at, Bin::Or, any, neighbour);
        }
        let test = self.cmp(at, pred::NE, any, zero);
        self.blocks[at].term = Some(Term::CondBr(test, pass, stop));
        self.emit_dx_op(stop, "discard", Attr::NoUnwind, void, 82, &[yes]);
        self.terminate(stop, Term::Ret);
        1
    }

    /// Look for live = first & later, with a single join for first on
    /// every path and a final vote followed only by kills and exports.
    /// No earlier exit, wave exchange between quads, write or effect.
    fn first_pixel_test(&self) -> Option<(usize, V)> {
        if !self.func_ids.contains_key("dx.op.discard") || self.blocks.len() > 2048 {
            return None;
        }
        let tree = self.dominator_tree();
        let mut cut = None;
        let mut leaves = 0;
        for &b in &tree.order {
            match self.blocks[b].term? {
                Term::CondBr(v, yes, no) if yes != no && [yes, no].into_iter().all(|d| {
                    tree.preds[d] == [b] && self.blocks[d].phis.is_empty() && matches!(self.blocks[d].term, Some(Term::Ret))
                }) => {
                    let (_, active, _) = self.quad_word(v)?;
                    let (live, _) = self.last_pixel_discards(active, yes, no)?;
                    cut = Some((b, live, yes, no));
                }
                Term::Ret => leaves += 1,
                _ => {}
            }
        }
        if leaves != 2 {
            return None;
        }
        let (vote, V::Inst(live), yes, no) = cut? else { return None };
        let Op::Bin(Bin::And, x, y) = self.insts[live as usize].op else { return None };
        let first = |v: V| matches!(v, V::Inst(i) if matches!(self.insts[i as usize].op, Op::Phi(_)));
        let early = if first(x) { x } else if first(y) { y } else { return None };
        let V::Inst(flag) = early else { return None };
        let mut b = vote;
        let mut cost = 0;
        // Count only work on the common route to the vote. A short
        // stretch does not warrant the extra vote and branch.
        loop {
            cost += self.blocks[b].body.len();
            if self.blocks[b].phis.contains(&flag) {
                break;
            }
            if b == 0 {
                return None;
            }
            b = tree.idom[b];
        }
        if cost < 96 || b == 0 {
            return None;
        }
        // The first test must be reached exactly once, before any loop.
        // A back edge prevents the header, then all its descendants,
        // from entering the straight prefix.
        let mut prefix = vec![false; self.blocks.len()];
        for &k in &tree.order {
            prefix[k] = tree.preds[k].iter().all(|&p| prefix[p]);
            if k == yes || k == no {
                continue; // both leaves were checked by last_pixel_discards
            }
            for &i in &self.blocks[k].body {
                match &self.insts[i as usize].op {
                    Op::Bin(..) | Op::Cast(..) | Op::Cmp(..) | Op::Select(..) | Op::Extract(..) => {}
                    Op::Call(f, args) => {
                        let name = self.funcs[*f as usize].name.strip_prefix("dx.op.")?.split('.').next()?;
                        match name {
                            "unary" | "binary" | "tertiary" | "dot2" | "dot3" | "dot4" | "loadInput"
                            | "attributeAtVertex" | "quadReadLaneAt" | "quadOp" | "cbufferLoadLegacy"
                            | "sample" | "sampleBias" | "sampleLevel" | "sampleGrad" | "sampleCmp"
                            | "annotateHandle" | "createHandleFromBinding" | "createHandleFromHeap" | "isHelperLane" => {}
                            "rawBufferLoad" | "bufferLoad" | "textureLoad" if self.is_ro_handle(*args.get(1)?) => {}
                            _ => return None,
                        }
                    }
                    _ => return None,
                }
            }
        }
        prefix[b].then_some((b, early))
    }

    /// Require two leaves, one that discards and one that writes. Both
    /// have only the vote as predecessor. Every quad reaches it together.
    /// Do not cross loops, earlier returns, stores or other discards.
    pub(crate) fn shade_live_pixels(&mut self) -> usize {
        if !self.func_ids.contains_key("dx.op.discard") || self.blocks.len() > 2048 {
            return 0;
        }
        let tree = self.dominator_tree();
        // Every successor must already lead to an exit. The first back
        // edge of a cycle keeps the entire cycle and its predecessors out.
        let mut tail = vec![false; self.blocks.len()];
        for &b in tree.order.iter().rev() {
            tail[b] = successors(self.blocks[b].term).iter().all(|&d| tail[d]);
        }
        let mut cut = None;
        let mut leaves = 0;
        for &b in &tree.order {
            match self.blocks[b].term {
                Some(Term::CondBr(v, yes, no))
                    if self.votes_together(v)
                        && [yes, no].into_iter().all(|d| {
                            tree.preds[d] == [b] && self.blocks[d].phis.is_empty() && matches!(self.blocks[d].term, Some(Term::Ret))
                        }) =>
                {
                    cut = Some((b, yes, no));
                }
                Some(Term::Ret) => leaves += 1,
                None => return 0,
                _ => {}
            }
        }
        let Some((vote, yes, no)) = cut else { return 0 };
        if leaves != 2 {
            return 0;
        }
        // Only values computed on every path to the vote can move. Thus
        // each surviving quad read sees exactly its original participants.
        let mut always = vec![false; self.blocks.len()];
        let mut b = vote;
        loop {
            always[b] = tail[b];
            if b == 0 {
                break;
            }
            b = tree.idom[b];
        }
        let mut writes = false;
        let mut discards = false;
        let mut move_it = vec![false; self.insts.len()];
        let mut keep = Vec::new();
        for &b in &tree.order {
            let block = &self.blocks[b];
            for &i in &block.body {
                let movable = match &self.insts[i as usize].op {
                    Op::Bin(..) | Op::Cast(..) | Op::Cmp(..) | Op::Select(..) | Op::Extract(..) => true,
                    Op::Call(f, args) => {
                        let name = self.funcs[*f as usize].name.as_str();
                        match name.strip_prefix("dx.op.").and_then(|s| s.split('.').next()) {
                            Some(
                                "unary"
                                | "binary"
                                | "tertiary"
                                | "dot2"
                                | "dot3"
                                | "dot4"
                                | "loadInput"
                                | "getAttributeAtVertex"
                                | "quadReadLaneAt"
                                | "quadOp"
                                | "cbufferLoadLegacy"
                                | "sample"
                                | "sampleBias"
                                | "sampleLevel"
                                | "sampleGrad"
                                | "sampleCmp"
                                | "annotateHandle"
                                | "createHandleFromBinding"
                                | "createHandleFromHeap",
                            ) => true,
                            Some("rawBufferLoad" | "bufferLoad" | "textureLoad") => args.get(1).is_some_and(|&h| self.is_ro_handle(h)),
                            Some("isHelperLane") => false,
                            Some("storeOutput") if b == yes => {
                                writes = true;
                                false
                            }
                            Some("discard") if b == no || b == yes => {
                                discards |= b == no;
                                false
                            }
                            _ => return 0,
                        }
                    }
                    _ => return 0,
                };
                if always[b] && movable {
                    move_it[i as usize] = true;
                } else if b != yes {
                    keep.push(i);
                }
            }
            keep.extend(&block.phis);
            if let Some(Term::CondBr(V::Inst(i), ..)) = block.term {
                keep.push(i);
            }
        }
        if !writes || !discards {
            return 0;
        }
        // Everything needed by a branch, join or a value that stays
        // behind it must stay too. Do not move a shared dependency twice.
        while let Some(i) = keep.pop() {
            move_it[i as usize] = false;
            for_each_operand(&self.insts[i as usize].op, |x| {
                if let V::Inst(n) = x
                    && std::mem::take(&mut move_it[n as usize])
                {
                    keep.push(n);
                }
            });
        }
        let mut late = Vec::new();
        for &b in &tree.order {
            if always[b] {
                late.extend(self.blocks[b].body.iter().copied().filter(|&i| move_it[i as usize]));
            }
        }
        let count = late.len();
        if count < 32 {
            return 0;
        }
        for &b in &tree.order {
            if always[b] {
                self.blocks[b].body.retain(|&i| !move_it[i as usize]);
            }
        }
        late.append(&mut self.blocks[yes].body);
        self.blocks[yes].body = late;
        count
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emit::bitcode::Attr;
    use crate::emit::shader::Shader;

    #[derive(PartialEq)]
    enum Case {
        All,
        WrongLane,
        DifferentFlag,
        EarlierDiscard,
        SideEffect,
        Loop,
        AfterLoop,
        Short,
        Join,
    }

    fn example(case: Case) -> (Module, usize, usize, Vec<u32>) {
        let mut s = Shader::new(true);
        let start = s.entry;
        let (vote, success, gone) = (s.m.new_block(), s.m.new_block(), s.m.new_block());
        let (z, one, col, void) = (s.m.i32(0), s.m.i32(1), s.m.i8(0), s.t.void);
        let u = s.m.undef(s.t.i32);
        let input = s.op(start, "loadInput.i32", Attr::ReadNone, s.t.i32, 4, &[z, z, col, u]);
        let flag = s.m.cmp(start, pred::NE, input, z);
        let mask = s.m.cast(start, Cast::ZExt, flag, s.t.i32);
        let mut colour = input;
        let mut moving = Vec::new();
        let n = if case == Case::Short {
            5
        } else if case == Case::AfterLoop {
            80
        } else {
            40
        };
        for j in 0..n {
            let block = if j < n / 2 { start } else { vote };
            colour = s.m.bin(block, Bin::Add, colour, one);
            let V::Inst(i) = colour else { panic!("expected a sum") };
            moving.push(i);
        }
        if case == Case::EarlierDiscard {
            s.op(start, "discard", Attr::NoUnwind, void, 82, &[flag]);
        }
        if case == Case::SideEffect {
            s.op(start, "barrier", Attr::NoDuplicate, void, 80, &[one]);
        }
        if case == Case::Join {
            let (l, r) = (s.m.new_block(), s.m.new_block());
            s.m.terminate(start, Term::CondBr(flag, l, r));
            s.m.terminate(l, Term::Br(vote));
            s.m.terminate(r, Term::Br(vote));
        } else if matches!(case, Case::Loop | Case::AfterLoop) {
            let step = s.m.new_block();
            s.m.terminate(start, Term::Br(step));
            s.m.terminate(step, Term::CondBr(flag, step, vote));
        } else {
            s.m.terminate(start, Term::Br(vote));
        }
        let mut any = mask;
        for j in 0..4 {
            let index = s.m.i32(if j == 2 && case == Case::WrongLane { 0 } else { j });
            let other = if j == 3 && case == Case::DifferentFlag { input } else { mask };
            let x = s.op(vote, "quadReadLaneAt.i32", Attr::NoUnwind, s.t.i32, 122, &[other, index]);
            any = s.m.bin(vote, Bin::Or, any, x);
        }
        let test = s.m.cmp(vote, pred::NE, any, z);
        s.m.terminate(vote, Term::CondBr(test, success, gone));
        s.op(gone, "discard", Attr::NoUnwind, void, 82, &[flag]);
        s.m.terminate(gone, Term::Ret);
        s.op(success, "discard", Attr::NoUnwind, void, 82, &[flag]);
        s.op(success, "storeOutput.i32", Attr::NoUnwind, void, 5, &[z, z, col, colour]);
        s.m.terminate(success, Term::Ret);
        (s.m, start, success, moving)
    }

    #[test]
    fn live_pixels_move_private_sums_only() {
        for case in [Case::All, Case::Join] {
            let (mut m, start, success, sums) = example(case);
            let body = m.blocks[success].body.clone();
            assert_eq!(m.shade_live_pixels(), sums.len());
            assert_eq!(m.blocks[success].body, [sums, body].concat());
            assert_eq!(m.blocks[start].body.len(), 3);
            assert_eq!(m.shade_live_pixels(), 0);
        }
    }

    #[test]
    fn live_pixels_move_only_computations_after_the_loop() {
        let (mut m, start, success, sums) = example(Case::AfterLoop);
        assert_eq!(m.shade_live_pixels(), 40);
        assert!(m.blocks[start].body.ends_with(&sums[..40]));
        assert!(m.blocks[success].body.starts_with(&sums[40..]));
    }

    #[test]
    fn live_pixels_require_the_whole_quad_and_no_other_effect() {
        for case in [Case::DifferentFlag, Case::WrongLane, Case::EarlierDiscard, Case::SideEffect, Case::Loop, Case::Short] {
            let (mut m, ..) = example(case);
            let bodies = |m: &Module| m.blocks.iter().map(|b| b.body.clone()).collect::<Vec<_>>();
            let before = bodies(&m);
            assert_eq!(m.shade_live_pixels(), 0);
            assert_eq!(bodies(&m), before);
        }
    }

    #[test]
    fn pixel_quad_rows_agree_with_the_four_votes() {
        for mask in 0..16u32 {
            for helpers in 0..16u32 {
                let present = |i: u32| (mask & !helpers) >> i & 1;
                let row = |i| present(i) | present(i ^ 1);
                let all = (0..4).fold(0, |x, i| x | present(i));
                for i in 0..4 {
                    assert_eq!(row(i) | row(i ^ 2), all);
                    let live = mask >> i & 1;
                    // A real pixel survives exactly when its own condition holds.
                    if helpers >> i & 1 == 0 {
                        assert_eq!(live & all, present(i));
                    }
                }
            }
        }
    }

    fn number(m: &Module, name: &str) -> usize {
        m.blocks.iter().flat_map(|b| &b.body).filter(|&&i| {
            matches!(&m.insts[i as usize].op, Op::Call(f, _) if m.funcs[*f as usize].name == name)
        }).count()
    }

    #[test]
    fn pixel_quad_needs_votes_for_the_same_word_and_every_lane() {
        for case in [Case::WrongLane, Case::DifferentFlag] {
            let (mut m, ..) = example(case);
            assert_eq!(m.compact_quad_votes(), 0);
            assert_eq!(number(&m, "dx.op.quadReadLaneAt.i32"), 4);
        }
        let (mut m, ..) = example(Case::All);
        assert_eq!(m.compact_quad_votes(), 1);
        assert_eq!(number(&m, "dx.op.quadReadLaneAt.i32"), 0);
        assert_eq!(number(&m, "dx.op.quadOp.i32"), 2);
        assert_eq!(number(&m, "dx.op.discard"), 2);
        assert_eq!(m.compact_quad_votes(), 0);
    }

    #[derive(PartialEq, Debug)]
    enum Tail { One, Different, Before, Derivative, Lane, Mask, NoDiscard }

    fn final_vote(case: Tail) -> Module {
        let mut s = Shader::new(true);
        let b = s.entry;
        let (out, gone) = (s.m.new_block(), s.m.new_block());
        let (z, col, void, yes) = (s.m.i32(0), s.m.i8(0), s.t.void, s.m.bool(true));
        let u = s.m.undef(s.t.i32);
        let input = s.op(b, "loadInput.i32", Attr::ReadNone, s.t.i32, 4, &[z, z, col, u]);
        let live = s.m.cmp(b, pred::NE, input, z);
        let helper = s.op(b, "isHelperLane.i1", Attr::ReadOnly, s.t.i1, 221, &[]);
        let regular = s.m.bin(b, Bin::Xor, helper, yes);
        let active = s.m.bin(b, Bin::And, live, if case == Tail::Mask { helper } else { regular });
        let mask = s.m.cast(b, Cast::ZExt, active, s.t.i32);
        let mut any = mask;
        for lane in 0..4 {
            let i = s.m.i32(lane);
            let x = s.op(b, "quadReadLaneAt.i32", Attr::NoUnwind, s.t.i32, 122, &[mask, i]);
            any = s.m.bin(b, Bin::Or, any, x);
        }
        let test = s.m.cmp(b, pred::NE, any, z);
        s.m.terminate(b, Term::CondBr(test, out, gone));
        let kill = s.m.bin(gone, Bin::Xor, live, yes);
        if case != Tail::NoDiscard {
            s.op(gone, "discard", Attr::NoUnwind, void, 82, &[kill]);
        }
        s.m.terminate(gone, Term::Ret);
        let kill = s.m.bin(out, Bin::Xor, if case == Tail::Different { helper } else { live }, yes);
        if case == Tail::Before {
            s.op(out, "storeOutput.i32", Attr::NoUnwind, void, 5, &[z, z, col, input]);
        }
        if case == Tail::Derivative {
            let x = s.m.f32(0);
            s.op(out, "unary.f32", Attr::ReadNone, s.t.f32, 83, &[x]);
        }
        if case == Tail::Lane {
            s.op(out, "quadReadLaneAt.i32", Attr::NoUnwind, s.t.i32, 122, &[input, z]);
        }
        s.op(out, "discard", Attr::NoUnwind, void, 82, &[kill]);
        s.op(out, "storeOutput.i32", Attr::NoUnwind, void, 5, &[z, z, col, input]);
        s.op(out, "discard", Attr::NoUnwind, void, 82, &[kill]);
        s.m.terminate(out, Term::Ret);
        s.m
    }

    #[derive(Clone, Copy, PartialEq)]
    enum Early { Join, Short, SideEffect, Loop, Wave, Missing, Either }

    fn alpha_test(case: Early) -> (Module, usize, usize, V) {
        let mut s = Shader::new(true);
        let entry = s.entry;
        let (a, b, join, vote, out, gone) = (
            s.m.new_block(), s.m.new_block(), s.m.new_block(),
            s.m.new_block(), s.m.new_block(), s.m.new_block()
        );
        let (z, one, col, void, yes, no) = (s.m.i32(0), s.m.i32(1), s.m.i8(0), s.t.void, s.m.bool(true), s.m.bool(false));
        let u = s.m.undef(s.t.i32);
        let input = s.op(entry, "loadInput.i32", Attr::ReadNone, s.t.i32, 4, &[z, z, col, u]);
        let test = s.m.cmp(entry, pred::NE, input, z);
        s.m.terminate(entry, Term::CondBr(test, a, b));
        s.m.terminate(a, if case == Early::Loop { Term::CondBr(test, a, join) } else { Term::Br(join) });
        s.m.terminate(b, Term::Br(join));
        let alpha = s.m.phi(join, s.t.i1);
        s.m.set_phi(alpha, vec![(yes, a), (no, b)]);
        let mut x = input;
        for _ in 0..if case == Early::Short { 4 } else { 96 } {
            x = s.m.bin(join, Bin::Add, x, one);
        }
        if case == Early::SideEffect {
            s.op(join, "storeOutput.i32", Attr::NoUnwind, void, 5, &[z, z, col, input]);
        }
        if case == Early::Wave {
            s.op(join, "waveReadLaneFirst.i32", Attr::NoUnwind, s.t.i32, 118, &[input]);
        }
        s.m.terminate(join, Term::Br(vote));
        let incoming = s.m.phi(vote, s.t.i32);
        s.m.set_phi(incoming, vec![(x, join)]);
        let second = s.m.cmp(vote, pred::NE, incoming, z);
        let live = s.m.bin(vote, if case == Early::Either { Bin::Or } else { Bin::And }, alpha, second);
        let helper = s.op(vote, "isHelperLane.i1", Attr::ReadOnly, s.t.i1, 221, &[]);
        let regular = s.m.bin(vote, Bin::Xor, helper, yes);
        let active = s.m.bin(vote, Bin::And, live, regular);
        let word = s.m.cast(vote, Cast::ZExt, active, s.t.i32);
        let mut any = word;
        for lane in 0..4 {
            let i = s.m.i32(lane);
            let q = s.op(vote, "quadReadLaneAt.i32", Attr::NoUnwind, s.t.i32, 122, &[word, i]);
            any = s.m.bin(vote, Bin::Or, any, q);
        }
        let test = s.m.cmp(vote, pred::NE, any, z);
        s.m.terminate(vote, Term::CondBr(test, out, gone));
        for leaf in [out, gone] {
            let kill = s.m.bin(leaf, Bin::Xor, live, yes);
            if leaf == out || case != Early::Missing {
                s.op(leaf, "discard", Attr::NoUnwind, void, 82, &[kill]);
            }
            if leaf == out {
                s.op(leaf, "storeOutput.i32", Attr::NoUnwind, void, 5, &[z, z, col, incoming]);
            }
            s.m.terminate(leaf, Term::Ret);
        }
        (s.m, join, vote, alpha)
    }

    #[test]
    fn early_quads_leave_the_original_lanes_and_both_final_tests() {
        let (mut m, join, vote, alpha) = alpha_test(Early::Join);
        assert_eq!(m.first_pixel_test(), Some((join, alpha)));
        let before = m.blocks[join].body.clone();
        let tail = m.blocks[vote].body.clone();
        assert_eq!(m.reject_empty_quads(), 1);
        let Some(Term::CondBr(_, keep, stop)) = m.blocks[join].term else { panic!("expected a vote") };
        assert_eq!(m.blocks[keep].body, before);
        assert!(matches!(m.blocks[keep].term, Some(Term::Br(n)) if n == vote));
        let phi = m.blocks[vote].phis[0];
        assert!(matches!(&m.insts[phi as usize].op, Op::Phi(edges) if edges.len() == 1 && edges[0].1 == keep));
        assert_eq!(m.blocks[vote].body, tail);
        assert!(matches!(m.blocks[stop].term, Some(Term::Ret)));
        assert_eq!(m.blocks[stop].body.len(), 1);
        assert_eq!(number(&m, "dx.op.quadOp.i32"), 2);
        assert_eq!(number(&m, "dx.op.discard"), 3);
        assert_eq!(m.reject_empty_quads(), 0);
    }

    #[test]
    fn early_quads_require_a_join_before_the_work_and_both_kills() {
        for case in [Early::Short, Early::Loop, Early::Either, Early::Missing, Early::Wave, Early::SideEffect] {
            let (mut m, ..) = alpha_test(case);
            let before = (m.insts.len(), m.blocks.len());
            assert_eq!(m.reject_empty_quads(), 0);
            assert_eq!((m.insts.len(), m.blocks.len()), before);
        }
    }

    #[test]
    fn early_quads_cannot_lose_any_live_pixel() {
        for helpers in 0..16u32 {
            for alpha in 0..16u32 {
                for second in 0..16u32 {
                    let kept = |lane| ((alpha & !helpers) >> lane) & 1u32;
                    let row = |i| kept(i) | kept(i ^ 1u32);
                    let final_mask = alpha & second & !helpers;
                    for lane in 0..4u32 {
                        let any = row(lane) | row(lane ^ 2);
                        assert_eq!(any != 0, alpha & !helpers != 0);
                        assert!(any != 0 || final_mask == 0);
                    }
                }
            }
        }
    }

    #[test]
    fn pixel_quad_final_colour_needs_no_exchange() {
        let mut m = final_vote(Tail::One);
        assert_eq!(m.compact_quad_votes(), 1);
        assert_eq!(number(&m, "dx.op.quadReadLaneAt.i32"), 0);
        assert_eq!(number(&m, "dx.op.quadOp.i32"), 0);
        assert_eq!(number(&m, "dx.op.discard"), 1);
        assert_eq!(number(&m, "dx.op.storeOutput.i32"), 1);
        assert_eq!(number(&m, "dx.op.isHelperLane.i1"), 1);
    }

    #[test]
    fn final_pixel_colours_drop_only_repeated_terminal_kills() {
        let mut m = final_vote(Tail::One);
        assert_eq!(number(&m, "dx.op.discard"), 3);
        assert_eq!(m.final_pixel_colours(), 1);
        assert_eq!(number(&m, "dx.op.discard"), 2);
        assert_eq!(number(&m, "dx.op.storeOutput.i32"), 1);
        assert_eq!(number(&m, "dx.op.quadReadLaneAt.i32"), 4);
        assert_eq!(m.final_pixel_colours(), 0);
        assert_eq!(final_vote(Tail::Before).final_pixel_colours(), 0);
    }

    #[test]
    fn final_pixel_colours_keep_shared_arithmetic_strict() {
        let mut s = Shader::new(true);
        s.m.set_fast_fp(true);
        let b = s.entry;
        let (z, col, x, void) = (s.m.i32(0), s.m.i8(0), s.m.f32(0), s.t.void);
        let u = s.m.undef(s.t.i32);
        let input = s.op(b, "loadInput.f32", Attr::ReadNone, s.t.f32, 4, &[z, z, col, u]);
        let product = s.m.bin(b, Bin::Mul, input, input);
        let V::Inst(i) = product else { unreachable!() };
        let class = s.m.cmp(b, pred::ORD, product, x);
        let old = s.m.select(b, class, x, input);
        let kill = s.m.cmp(b, pred::OLT, input, x);
        let mixed = s.m.select(b, kill, old, product);
        s.op(b, "discard", Attr::NoUnwind, void, 82, &[kill]);
        s.op(b, "storeOutput.f32", Attr::NoUnwind, void, 5, &[z, z, col, mixed]);
        s.m.terminate(b, Term::Ret);
        assert!(s.m.strict_fp_insts()[i as usize]);
        assert_eq!(s.m.final_pixel_colours(), 1);
        assert!(s.m.strict_fp_insts()[i as usize]);
        let V::Inst(dead) = class else { unreachable!() };
        assert!(!s.m.blocks[b].body.contains(&dead));
        assert!(s.m.blocks[b].body.contains(&i));
        s.m.strict_before_colours.clear();
        assert!(!s.m.strict_fp_insts()[i as usize]);
    }

    #[test]
    fn final_pixel_colours_change_only_the_written_operand() {
        for variation in 0..5 {
            let mut s = Shader::new(true);
            let b = s.entry;
            let (z, col, void, yes) = (s.m.i32(0), s.m.i8(0), s.t.void, s.m.bool(true));
            let u = s.m.undef(s.t.i32);
            let input = s.op(b, "loadInput.i32", Attr::ReadNone, s.t.i32, 4, &[z, z, col, u]);
            let live = s.m.cmp(b, pred::NE, input, z);
            let kill = s.m.bin(b, Bin::Xor, live, yes);
            let shown = s.m.select(b, live, input, z);
            let kept = s.m.select(b, kill, z, shown);
            let sum = s.m.bin(b, Bin::Add, shown, input);
            if variation == 1 {
                s.op(b, "quadReadLaneAt.i32", Attr::NoUnwind, s.t.i32, 122, &[input, z]);
            }
            s.op(b, "discard", Attr::NoUnwind, void, 82, &[kill]);
            if variation == 2 {
                s.op(b, "discard", Attr::NoUnwind, void, 82, &[live]);
            }
            if variation == 3 {
                let x = s.m.f32(0);
                s.op(b, "unary.f32", Attr::ReadNone, s.t.f32, 83, &[x]);
            }
            let V::Inst(out) = s.op(b, "storeOutput.i32", Attr::NoUnwind, void, 5, &[z, z, col, kept]) else { unreachable!() };
            let next = s.m.i8(1);
            s.op(b, "storeOutput.i32", Attr::NoUnwind, void, 5, &[z, z, next, sum]);
            if variation == 4 {
                let end = s.m.new_block();
                s.m.terminate(b, Term::Br(end));
                s.m.terminate(end, Term::Ret);
            } else {
                s.m.terminate(b, Term::Ret);
            }
            assert_eq!(s.m.final_pixel_colours(), usize::from(variation == 0), "{variation}");
            let Op::Call(_, args) = &s.m.insts[out as usize].op else { unreachable!() };
            assert_eq!(args[4], if variation == 0 { input } else { kept });
            let V::Inst(sum) = sum else { unreachable!() };
            assert!(matches!(s.m.insts[sum as usize].op, Op::Bin(Bin::Add, x, _) if x == shown));
        }
    }

    #[test]
    fn pixel_quad_keep_the_whole_vote_for_other_tails() {
        for case in [Tail::Different, Tail::Derivative, Tail::Lane, Tail::Mask, Tail::NoDiscard, Tail::Before] {
            let mut m = final_vote(case);
            let n = number(&m, "dx.op.discard");
            assert_eq!(m.compact_quad_votes(), 1);
            assert_eq!(number(&m, "dx.op.quadOp.i32"), 2);
            assert_eq!(number(&m, "dx.op.discard"), n);
        }
    }
}
