//! Mesh groups of an instance the game hides. The game hides an instance by putting every vertex of it on one point (`hidden ? k : place`), so
//! its triangles have no area: all the work of the group is done and nothing comes of it. Here the group asks first, as its first thread
//! would, and where the answer holds for every thread of the group it says no counts and writes nothing: no triangle instead of ones
//! without area, which is the same picture.
//!
//! What must hold, and is checked on the program itself (nothing is taken from a hash):
//! - every write of the position is `hidden ? constant : anything` on the one question, or a constant, and the constants are at most two
//!   points (a triangle of two points has no area);
//! - the question is the same in every thread that asks it: nothing it is made of depends on the thread, if need be under one condition
//!   that every thread sees alike (the way of an early branch), and then that condition is asked too;
//! - what is asked beforehand is only read or computed, and is what the first thread reads anyway.

use std::collections::{BTreeMap, HashMap, HashSet};

use super::super::super::map_operands;
use super::{Const, Effect, Module, Op, Term, V, for_each_operand, successors};

/// What is live and what depends on the thread, with one way of a branch taken as never gone.
struct Flow {
    /// Predecessors over the ways that go forward and are live.
    preds: Vec<Vec<usize>>,
    live: Vec<bool>,
    /// By instruction: its value can differ from thread to thread.
    tainted: Vec<bool>,
}

/// What stands for an instruction when the first thread asks.
#[derive(Clone, Copy)]
enum Sub {
    /// The thread's number: the first thread's.
    Zero,
    Is(V),
}

impl Module {
    fn hidden_flow(&self, order: &[usize], back: &HashSet<(usize, usize)>, headers: &[bool], tid: &HashSet<u32>, cut: Option<(usize, usize)>) -> Flow {
        let n = self.blocks.len();
        let goes = |b: usize, s: usize| !back.contains(&(b, s)) && cut != Some((b, s));
        let mut live = vec![false; n];
        live[0] = true;
        let mut preds: Vec<Vec<usize>> = vec![Vec::new(); n];
        for &b in order {
            if !live[b] {
                continue;
            }
            for &s in successors(self.blocks[b].term).iter() {
                if goes(b, s) {
                    live[s] = true;
                    if !preds[s].contains(&b) {
                        preds[s].push(b);
                    }
                }
            }
        }
        let is = |t: &[bool], v: V| matches!(v, V::Inst(i) if t[i as usize]);
        let mut tainted = vec![false; self.insts.len()];
        // Behind a branch on a value of the thread: which way a thread came there is its own.
        let mut after = vec![false; n];
        let mut forks = vec![false; n];
        for &b in order {
            if !live[b] {
                continue;
            }
            after[b] = preds[b].iter().any(|&p| after[p] || forks[p]);
            for &i in &self.blocks[b].phis {
                let Op::Phi(inc) = &self.insts[i as usize].op else { continue };
                tainted[i as usize] = headers[b] || after[b] || inc.iter().any(|&(v, p)| preds[b].contains(&p) && is(&tainted, v));
            }
            for &i in &self.blocks[b].body {
                let mut any = tid.contains(&i);
                for_each_operand(&self.insts[i as usize].op, |v| any |= is(&tainted, v));
                tainted[i as usize] = any;
            }
            if let Some(Term::CondBr(c, t, f)) = self.blocks[b].term {
                forks[b] = t != f && goes(b, t) && goes(b, f) && is(&tainted, c);
            }
        }
        Flow { preds, live, tainted }
    }

    /// Whether it was done; where not, nothing is changed. `position` is the output the position is.
    pub(crate) fn lean_mesh_hidden(&mut self, position: u32) -> bool {
        let n = self.blocks.len();
        if n == 0 || !self.blocks[0].phis.is_empty() {
            return false;
        }
        let Some(Term::Br(first)) = self.blocks[0].term else { return false };
        let reached = self.lean_reached();
        let effects = self.lean_effects();
        let mut home = vec![usize::MAX; self.insts.len()];
        for b in (0..n).filter(|&b| reached[b]) {
            for &i in self.blocks[b].phis.iter().chain(&self.blocks[b].body) {
                home[i as usize] = b;
            }
        }

        // The program: threads that stand alone and write the mesh's outputs only (as `lean_fold_mesh` asks), one saying of the counts.
        let mut tid: HashSet<u32> = HashSet::new();
        let mut counts: Option<u32> = None;
        let mut stores: Vec<(usize, i64, V)> = Vec::new();
        for b in (0..n).filter(|&b| reached[b]) {
            for &i in &self.blocks[b].body {
                match &self.insts[i as usize].op {
                    Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) => return false,
                    Op::Call(f, args) => {
                        let name = self.funcs[*f as usize].name.as_str();
                        let short = name.strip_prefix("dx.op.").unwrap_or(name);
                        let code = self.lean_code(i);
                        if code == Some(80)
                            || short == "barrier"
                            || short == "discard"
                            || short.starts_with("bufferStore")
                            || short.starts_with("rawBufferStore")
                            || short.starts_with("textureStore")
                            || short.starts_with("atomic")
                            || short.starts_with("quad")
                            || (short.starts_with("wave") && code != Some(118))
                        {
                            return false;
                        }
                        let vertex = short.starts_with("storeVertexOutput");
                        if self.lean_class(&effects, i) == Effect::Writes
                            && !(code == Some(168) || code == Some(169) || vertex || short.starts_with("storePrimitiveOutput"))
                        {
                            return false;
                        }
                        let at = |k: usize| args.get(k).and_then(|&a| self.int_value(a));
                        match code {
                            Some(93) => return false,
                            Some(95) => {
                                if at(1) != Some(0) {
                                    return false;
                                }
                                tid.insert(i);
                            }
                            Some(96) => {
                                tid.insert(i);
                            }
                            Some(168) => {
                                if b != 0 || counts.is_some() {
                                    return false;
                                }
                                counts = Some(i);
                            }
                            _ => {}
                        }
                        if vertex {
                            let Some(id) = at(1) else { return false };
                            if id == i64::from(position) {
                                let (Some(0), Some(col), Some(&value)) = (at(2), at(3), args.get(4)) else { return false };
                                stores.push((b, col, value));
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        let Some(counts) = counts else { return false };

        // The ways back (loops), and the blocks in an order in which every way forward goes on.
        let mut back: HashSet<(usize, usize)> = HashSet::new();
        let mut order: Vec<usize> = Vec::new();
        {
            let mut colour = vec![0u8; n];
            let mut stack: Vec<(usize, usize)> = vec![(0, 0)];
            colour[0] = 1;
            while let Some(&(b, at)) = stack.last() {
                let succ = successors(self.blocks[b].term);
                if at < succ.len() {
                    stack.last_mut().expect("just seen").1 += 1;
                    let s = succ[at];
                    match colour[s] {
                        0 => {
                            colour[s] = 1;
                            stack.push((s, 0));
                        }
                        1 => {
                            back.insert((b, s));
                        }
                        _ => {}
                    }
                } else {
                    colour[b] = 2;
                    order.push(b);
                    stack.pop();
                }
            }
            order.reverse();
        }
        let mut headers = vec![false; n];
        for &(_, s) in &back {
            headers[s] = true;
        }
        if headers[0] {
            return false;
        }

        // Every write of the position: the one question, and the points a hidden vertex can be on.
        let known = |m: &Self, v: V| matches!(v, V::Const(c) if !matches!(m.consts[c as usize].1, Const::Undef));
        let hides = |m: &Self, v: V| match v {
            V::Inst(i) => match m.insts[i as usize].op {
                Op::Select(c, k, _) if known(m, k) => Some((c, k)),
                _ => None,
            },
            _ => None,
        };
        let mut sites: BTreeMap<usize, [Option<V>; 4]> = BTreeMap::new();
        for (b, col, v) in stores {
            let Some(c) = usize::try_from(col).ok().filter(|c| *c < 4) else { return false };
            let site = sites.entry(b).or_insert([None; 4]);
            if site[c].is_some() {
                return false;
            }
            site[c] = Some(v);
        }
        let mut asks: Vec<V> = Vec::new();
        let mut points: Vec<[V; 4]> = Vec::new();
        let mut hidden_point = |asks: &mut Vec<V>, of: [(V, V); 4]| {
            for (c, _) in of {
                if !asks.contains(&c) {
                    asks.push(c);
                }
            }
            let p = of.map(|x| x.1);
            if !points.contains(&p) {
                points.push(p);
            }
        };
        let mut plain: Vec<[V; 4]> = Vec::new();
        for vals in sites.values() {
            let [Some(x), Some(y), Some(z), Some(w)] = *vals else { return false };
            let vals = [x, y, z, w];
            if let [Some(a), Some(b), Some(c), Some(d)] = vals.map(|v| hides(self, v)) {
                hidden_point(&mut asks, [a, b, c, d]);
                continue;
            }
            // Four joins of one block: by the way come.
            let [V::Inst(p0), V::Inst(p1), V::Inst(p2), V::Inst(p3)] = vals else { return false };
            let joins = [p0, p1, p2, p3];
            let at = home[p0 as usize];
            if at == usize::MAX || joins.iter().any(|&p| home[p as usize] != at || !self.blocks[at].phis.contains(&p)) {
                return false;
            }
            let Op::Phi(lead) = &self.insts[p0 as usize].op else { return false };
            for &(_, from) in lead {
                if !reached[from] {
                    continue;
                }
                let mut tuple = [V::Const(0); 4];
                for (k, &p) in joins.iter().enumerate() {
                    let Op::Phi(inc) = &self.insts[p as usize].op else { return false };
                    let Some(&(v, _)) = inc.iter().find(|x| x.1 == from) else { return false };
                    tuple[k] = v;
                }
                if let [Some(a), Some(b), Some(c), Some(d)] = tuple.map(|v| hides(self, v)) {
                    hidden_point(&mut asks, [a, b, c, d]);
                } else if tuple.iter().all(|&v| known(self, v)) {
                    if !plain.contains(&tuple) {
                        plain.push(tuple);
                    }
                } else {
                    return false;
                }
            }
        }
        for p in plain {
            if !points.contains(&p) {
                points.push(p);
            }
        }
        let &[V::Inst(h)] = asks.as_slice() else { return false };
        if points.len() > 2 {
            return false;
        }
        let hb = home[h as usize];
        if hb == usize::MAX {
            return false;
        }

        // The question is every thread's alike: as the program stands, or with one way of a branch before it never gone.
        let base = self.hidden_flow(&order, &back, &headers, &tid, None);
        let mut cut: Option<(usize, usize)> = None;
        let mut fl = base;
        if fl.tainted[h as usize] {
            let avoidable = |x: usize| {
                // Whether the question's block is reached without `x`.
                let mut seen = vec![false; n];
                let mut stack = vec![0usize];
                seen[0] = true;
                while let Some(b) = stack.pop() {
                    if b == hb {
                        return true;
                    }
                    for &s in successors(self.blocks[b].term).iter() {
                        if s != x && !back.contains(&(b, s)) && !seen[s] {
                            seen[s] = true;
                            stack.push(s);
                        }
                    }
                }
                false
            };
            let mut found = None;
            let mut tried = 0;
            'find: for &x in &order {
                let Some(Term::CondBr(c, t, f)) = self.blocks[x].term else { continue };
                if !fl.live[x] || x == 0 || x == hb || t == f || back.contains(&(x, t)) || back.contains(&(x, f)) {
                    continue;
                }
                if matches!(c, V::Inst(i) if fl.tainted[i as usize]) || avoidable(x) {
                    continue;
                }
                tried += 1;
                if tried > 32 {
                    break;
                }
                for way in [(x, t), (x, f)] {
                    let with = self.hidden_flow(&order, &back, &headers, &tid, Some(way));
                    if with.live[hb] && !with.tainted[h as usize] {
                        found = Some((way, with));
                        break 'find;
                    }
                }
            }
            let Some((way, with)) = found else { return false };
            cut = Some(way);
            fl = with;
        }
        let goes = |b: usize, s: usize| !back.contains(&(b, s)) && cut != Some((b, s));

        // The blocks the question is reached through.
        let mut region = vec![false; n];
        region[hb] = true;
        let mut stack = vec![hb];
        while let Some(b) = stack.pop() {
            for &p in &fl.preds[b] {
                if !region[p] {
                    region[p] = true;
                    stack.push(p);
                }
            }
        }
        if !region[0] || (hb != 0 && !region[first]) {
            return false;
        }

        // What must be asked beforehand: `need` is made again for the first thread, `subst` says what stands for the rest.
        let mut need: HashSet<u32> = HashSet::new();
        let mut subst: HashMap<u32, Sub> = HashMap::new();
        let gather = |m: &Self, start: V, need: &mut HashSet<u32>, subst: &mut HashMap<u32, Sub>| -> bool {
            let mut work = vec![start];
            while let Some(v) = work.pop() {
                let V::Inst(i) = v else { continue };
                if need.contains(&i) || subst.contains_key(&i) {
                    continue;
                }
                if tid.contains(&i) {
                    subst.insert(i, Sub::Zero);
                    continue;
                }
                let b = home[i as usize];
                if b == usize::MAX {
                    return false;
                }
                match &m.insts[i as usize].op {
                    Op::Phi(inc) => {
                        if headers[b] {
                            // The first round's.
                            let mut on = inc.iter().filter(|x| fl.preds[b].contains(&x.1));
                            let (Some(&(v, _)), None) = (on.next(), on.next()) else { return false };
                            subst.insert(i, Sub::Is(v));
                            work.push(v);
                            continue;
                        }
                        if !region[b] {
                            return false;
                        }
                        need.insert(i);
                        for &(v, p) in inc {
                            if fl.preds[b].contains(&p) {
                                work.push(v);
                            }
                        }
                    }
                    op => {
                        if b == 0 {
                            // There before the question, and the thread's own: only where every thread has the same.
                            if fl.tainted[i as usize] {
                                return false;
                            }
                            continue;
                        }
                        if m.lean_code(i) == Some(118) {
                            let Op::Call(_, args) = op else { return false };
                            let Some(&arg) = args.get(1) else { return false };
                            if matches!(arg, V::Inst(a) if fl.tainted[a as usize]) {
                                return false;
                            }
                            subst.insert(i, Sub::Is(arg));
                            work.push(arg);
                            continue;
                        }
                        if !region[b] || !matches!(m.lean_class(&effects, i), Effect::Pure | Effect::Reads) {
                            return false;
                        }
                        need.insert(i);
                        for_each_operand(op, |v| work.push(v));
                    }
                }
            }
            true
        };
        if !gather(self, V::Inst(h), &mut need, &mut subst) {
            return false;
        }

        // A block from which the question cannot be missed, with nothing of the question made on the way there, goes straight to it.
        let mut sure = vec![false; n];
        sure[hb] = true;
        for &b in order.iter().rev() {
            if b == hb || !region[b] {
                continue;
            }
            let succ = successors(self.blocks[b].term);
            sure[b] = !succ.is_empty() && succ.iter().all(|&s| region[s] && goes(b, s) && sure[s]);
        }
        let asked_in: HashSet<usize> = need.iter().map(|&i| home[i as usize]).collect();
        let joins_at_question = need.iter().any(|&i| home[i as usize] == hb && matches!(self.insts[i as usize].op, Op::Phi(_)));
        let mut straight = vec![false; n];
        for b in (0..n).filter(|&b| region[b] && b != 0 && b != hb && sure[b]) {
            if joins_at_question {
                break;
            }
            let mut seen = vec![false; n];
            let mut stack: Vec<usize> = successors(self.blocks[b].term).iter().copied().filter(|&s| s != hb).collect();
            let mut clear = true;
            while let Some(x) = stack.pop() {
                if seen[x] {
                    continue;
                }
                seen[x] = true;
                if asked_in.contains(&x) {
                    clear = false;
                    break;
                }
                stack.extend(successors(self.blocks[x].term).iter().copied().filter(|&s| s != hb));
            }
            straight[b] = clear;
        }

        // The blocks made again, and from which of them each is come to.
        let mut again = vec![false; n];
        let mut from: Vec<Vec<usize>> = vec![Vec::new(); n];
        if hb != 0 {
            again[first] = true;
            from[first].push(0);
            let mut stack = vec![first];
            while let Some(b) = stack.pop() {
                if b == hb {
                    continue;
                }
                let next: Vec<usize> = if straight[b] {
                    vec![hb]
                } else {
                    successors(self.blocks[b].term).iter().copied().filter(|&s| region[s] && s != 0 && goes(b, s)).collect()
                };
                for s in next {
                    if !from[s].contains(&b) {
                        from[s].push(b);
                    }
                    if !again[s] {
                        again[s] = true;
                        stack.push(s);
                    }
                }
            }
            if !again[hb] {
                return false;
            }
        }
        // Where a block made again goes: `None` is out of the question (the group is drawn as ever).
        let to = |b: usize, s: usize| (region[s] && s != 0 && goes(b, s)).then_some(s);
        for b in (0..n).filter(|&b| again[b] && b != hb && !straight[b]) {
            if let Some(Term::CondBr(c, t, f)) = self.blocks[b].term
                && to(b, t) != to(b, f)
                && !gather(self, c, &mut need, &mut subst)
            {
                return false;
            }
        }
        // Nothing asked lies where the first thread does not come by, and every join has a value for every way into it.
        for &i in &need {
            let b = home[i as usize];
            if !again[b] {
                return false;
            }
            if let Op::Phi(inc) = &self.insts[i as usize].op
                && from[b].iter().any(|p| !inc.iter().any(|x| x.1 == *p))
            {
                return false;
            }
        }
        if std::env::var("POLKA_MESH_HIDDEN_REPORT").is_ok_and(|v| v.trim() == "1") {
            let reads = need.iter().filter(|&&i| self.lean_class(&effects, i) == Effect::Reads).count();
            eprintln!(
                "HIDDEN {:016x} asked={} reads={} blocks={} under={}",
                crate::emit::by_hash::current_hash(),
                need.len(),
                reads,
                again.iter().filter(|a| **a).count(),
                cut.is_some(),
            );
        }

        // --- All of it holds. ---
        let zero = self.i32(0);
        let out = self.new_block();
        self.terminate(out, Term::Ret);
        let go = self.new_block();
        let miss = self.new_block();
        self.terminate(miss, Term::Br(go));
        let hit = self.new_block();
        let mut twin = vec![usize::MAX; n];
        for &b in &order {
            if again[b] {
                twin[b] = self.new_block();
            }
        }
        let mut made: HashMap<u32, V> = HashMap::new();
        let stands = |made: &HashMap<u32, V>, mut v: V| loop {
            let V::Inst(i) = v else { return v };
            match subst.get(&i) {
                Some(Sub::Zero) => return zero,
                Some(Sub::Is(x)) => v = *x,
                None => return made.get(&i).copied().unwrap_or(v),
            }
        };
        for &b in &order {
            if !again[b] {
                continue;
            }
            let c = twin[b];
            if !headers[b] {
                for i in self.blocks[b].phis.clone() {
                    if !need.contains(&i) {
                        continue;
                    }
                    let Op::Phi(inc) = self.insts[i as usize].op.clone() else { continue };
                    let incoming: Vec<(V, usize)> = from[b]
                        .iter()
                        .map(|&p| {
                            let v = inc.iter().find(|x| x.1 == p).expect("checked above").0;
                            (stands(&made, v), if p == 0 { 0 } else { twin[p] })
                        })
                        .collect();
                    let ty = self.insts[i as usize].ty;
                    let phi = self.phi(c, ty);
                    self.set_phi(phi, incoming);
                    made.insert(i, phi);
                }
            }
            for i in self.blocks[b].body.clone() {
                if !need.contains(&i) {
                    continue;
                }
                let mut op = self.insts[i as usize].op.clone();
                map_operands(&mut op, |v| *v = stands(&made, *v));
                let ty = self.insts[i as usize].ty;
                let new = self.push(c, ty, op);
                made.insert(i, new);
            }
            let twin_of = |s: Option<usize>| s.map_or(miss, |s| twin[s]);
            let term = if b == hb {
                Term::Br(hit)
            } else if straight[b] {
                Term::Br(twin[hb])
            } else {
                match self.blocks[b].term {
                    Some(Term::Br(s)) => Term::Br(twin_of(to(b, s))),
                    Some(Term::CondBr(cond, t, f)) => {
                        let (t, f) = (twin_of(to(b, t)), twin_of(to(b, f)));
                        if t == f { Term::Br(t) } else { Term::CondBr(stands(&made, cond), t, f) }
                    }
                    _ => Term::Br(miss),
                }
            };
            self.terminate(c, term);
        }
        if hb == 0 {
            self.terminate(hit, Term::Br(go));
            self.terminate(0, Term::CondBr(V::Inst(h), out, go));
        } else {
            let hidden = stands(&made, V::Inst(h));
            self.terminate(hit, Term::CondBr(hidden, out, go));
            self.terminate(0, Term::Br(twin[first]));
        }
        // The counts are said, and the program begun, only where something is drawn.
        self.blocks[0].body.retain(|&i| i != counts);
        self.blocks[go].body.push(counts);
        self.terminate(go, Term::Br(first));
        for pid in self.blocks[first].phis.clone() {
            if let Op::Phi(inc) = &mut self.insts[pid as usize].op {
                for (_, at) in inc.iter_mut() {
                    if *at == 0 {
                        *at = go;
                    }
                }
            }
        }
        true
    }
}
