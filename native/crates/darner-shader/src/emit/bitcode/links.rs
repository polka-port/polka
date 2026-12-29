// Adapted from Xiaohu 3.11.0 (crates/xiaohu-shader/src/emit/bitcode/links.rs), GPL-3.0.
// https://github.com/larpxiaohu/xiaohu-launcher/blob/8283b26d745d20b1f63f95af73276611c9134893/crates/xiaohu-shader/src/emit/bitcode/links.rs
// Polka uses this at pack creation only. Both stages keep their normal bindings and independent fallback.
//! What a module writes to and reads from its signatures, and the edits
//! [`super::super::pair_pack`] makes there.

use super::{Bin, Cast, Const, Module, Op, TypeDef, V};
type FxSet<T> = std::collections::HashSet<T>;

/// One `dx.op` call that names an element of a signature.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Access {
    pub block: usize,
    pub inst: u32,
    /// 4 `loadInput`, 5 `storeOutput`, 87 to 89 the evaluations elsewhere than at the
    /// element's own place, 137 `attributeAtVertex`, 171 `storeVertexOutput`,
    /// 172 `storePrimitiveOutput`.
    pub code: i64,
    /// The element's place in its signature.
    pub id: u32,
    pub col: u8,
    /// What a mesh program's store writes, and to which vertex.
    pub value: Option<V>,
    pub vertex: Option<V>,
}

/// The values [`Module::exact_half`] looks at before it gives up.
const HALF_STEPS: usize = 256;

/// Whether the 32-bit float `bits` is one a half holds exactly (a NaN stays a NaN).
pub(crate) fn is_exact_half(bits: u32) -> bool {
    let a = bits & 0x7fff_ffff;
    if a == 0 || a >= 0x7f80_0000 {
        return true;
    }
    let exponent = (a >> 23) as i32 - 127;
    let mantissa = a & 0x007f_ffff;
    match exponent {
        -14..=15 => mantissa & 0x1fff == 0,
        // Below 2^-14 a half holds multiples of 2^-24.
        -24..=-15 => (mantissa | 0x0080_0000).trailing_zeros() as i32 >= -1 - exponent,
        _ => false,
    }
}

impl Module {
    /// Every access to a signature that can run, in the order of the blocks; none if one
    /// picks its element, row or column at run time.
    pub(crate) fn signature_accesses(&self) -> Option<Vec<Access>> {
        let reached = self.reached();
        let mut out = Vec::new();
        for (block, body) in self.blocks.iter().map(|b| &b.body).enumerate() {
            if !reached[block] {
                continue;
            }
            for &inst in body {
                let Some(code @ (4 | 5 | 87..=89 | 137 | 171 | 172)) = self.dx_code(inst) else {
                    continue;
                };
                let Op::Call(_, args) = &self.insts[inst as usize].op else {
                    continue;
                };
                let k = |n: usize| args.get(n).and_then(|&a| self.int_k(a)).map(|(_, k)| k);
                if k(2)? != 0 {
                    return None;
                }
                let store = code == 171;
                out.push(Access {
                    block,
                    inst,
                    code,
                    id: u32::try_from(k(1)?).ok()?,
                    col: u8::try_from(k(3)?).ok()?,
                    value: if store { Some(*args.get(4)?) } else { None },
                    vertex: if store { Some(*args.get(5)?) } else { None },
                });
            }
        }
        Some(out)
    }

    /// Whether the 32 bits of `v`, taken as a float, are always the exact value of a half:
    /// a half made wide, a constant that is one, or one of several such values.
    pub(crate) fn exact_half(&self, v: V) -> bool {
        let mut seen = FxSet::default();
        let mut todo = vec![v];
        while let Some(v) = todo.pop() {
            if !seen.insert(v) {
                continue;
            }
            if seen.len() > HALF_STEPS {
                return false;
            }
            let i = match v {
                V::Const(c) => {
                    let half = match &self.consts[c as usize].1 {
                        Const::Float(bits) => is_exact_half(*bits),
                        Const::Int(_) => self.int_k(v).is_some_and(|(w, k)| w == 32 && is_exact_half(k as u32)),
                        Const::Undef => true,
                        _ => false,
                    };
                    if half {
                        continue;
                    }
                    return false;
                }
                V::Inst(i) => i,
                _ => return false,
            };
            let ty = |v: V| &self.types[self.type_of(v).0 as usize];
            match &self.insts[i as usize].op {
                Op::Cast(Cast::Bitcast, x) if matches!(ty(*x), TypeDef::Int(32) | TypeDef::Float) => todo.push(*x),
                // This translator widens halves through LegacyF16ToF32 below.
                Op::Select(_, a, b) => todo.extend([*a, *b]),
                Op::Phi(from) => todo.extend(from.iter().map(|f| f.0)),
                // 0 - x or -0 - x: x with its sign turned (or a zero).
                Op::Bin(Bin::Sub, z, x)
                    if *ty(v) == TypeDef::Float && self.float_k(*z).is_some_and(|z| z == 0.0) =>
                {
                    todo.push(*x);
                }
                Op::Call(_, args) => match (self.dx_code(i), args.as_slice()) {
                    // LegacyF16ToF32.
                    (Some(131), _) => {}
                    // FAbs, Saturate.
                    (Some(6 | 7), [_, x]) if *ty(v) == TypeDef::Float => todo.push(*x),
                    // FMax, FMin: one of the two.
                    (Some(35 | 36), [_, a, b]) if *ty(v) == TypeDef::Float => todo.extend([*a, *b]),
                    _ => return false,
                },
                _ => return false,
            }
        }
        true
    }

    /// Where the half behind the float `v` lies, if a conversion made it: the number, and
    /// whether in its high half.
    pub(crate) fn half_place(&self, mut v: V) -> Option<(V, bool)> {
        for _ in 0..4 {
            let V::Inst(i) = v else { return None };
            match &self.insts[i as usize].op {
                Op::Cast(Cast::Bitcast, x) => v = *x,
                Op::Call(_, args) if self.dx_code(i) == Some(131) => {
                    let x = *args.get(1)?;
                    if let V::Inst(j) = x {
                        match self.insts[j as usize].op {
                            Op::Bin(Bin::LShr, w, s) if self.int_k(s) == Some((32, 16)) => return Some((w, true)),
                            Op::Bin(Bin::And, w, m) if self.int_k(m) == Some((32, 0xffff)) => return Some((w, false)),
                            _ => {}
                        }
                    }
                    return Some((x, false));
                }
                _ => return None,
            }
        }
        None
    }

    /// Makes the signature access `inst` name the element `id`.
    #[cfg(test)]
    pub(crate) fn set_element(&mut self, inst: u32, id: V) {
        if let Op::Call(_, args) = &mut self.insts[inst as usize].op {
            args[1] = id;
        }
    }

    /// Whether instruction `a` comes before `b` in `block`.
    pub(crate) fn comes_before(&self, block: usize, a: u32, b: u32) -> bool {
        let at = |i: u32| self.blocks[block].body.iter().position(|&x| x == i);
        at(a) < at(b)
    }

    /// Takes `inst` and all behind it out of `block`, so that what is made next stands in
    /// front of it. [`Module::put_back`] gives them back.
    pub(crate) fn cut_before(&mut self, block: usize, inst: u32) -> Vec<u32> {
        let body = &mut self.blocks[block].body;
        let at = body.iter().position(|&i| i == inst).unwrap_or(body.len());
        body.split_off(at)
    }

    pub(crate) fn put_back(&mut self, block: usize, tail: Vec<u32>) {
        self.blocks[block].body.extend(tail);
    }

    /// Takes the instructions `gone` (which nothing reads) out of `block`.
    pub(crate) fn take_out(&mut self, block: usize, gone: &[u32]) {
        self.blocks[block].body.retain(|i| !gone.contains(i));
    }

    /// Makes `inst` compute what `last`, the instruction just made at the end of `block`,
    /// computes, in its place: whoever read `inst` reads that now. Both are of one type.
    pub(crate) fn stand_in(&mut self, block: usize, inst: u32, last: V) {
        let popped = self.blocks[block].body.pop();
        let V::Inst(j) = last else {
            unreachable!("a value that is no instruction")
        };
        debug_assert_eq!(popped, Some(j));
        debug_assert_eq!(self.insts[inst as usize].ty, self.insts[j as usize].ty);
        self.insts[inst as usize].op = self.insts[j as usize].op.clone();
    }
}

#[cfg(test)]
mod tests {
    use super::is_exact_half;

    /// Every half, made wide, is one; its neighbours are not.
    #[test]
    fn the_floats_halves_hold() {
        for h in 0..=u16::MAX {
            let (sign, e, m) = (u32::from(h >> 15) << 31, u32::from(h >> 10 & 31), u32::from(h & 0x3ff));
            let wide = match (e, m) {
                (0, _) => sign | (m as f32 * 2f32.powi(-24)).to_bits(),
                (31, _) => sign | 0x7f80_0000 | m << 13,
                _ => sign | (e + 112) << 23 | m << 13,
            };
            assert!(is_exact_half(wide), "{h:#x}");
            if e < 31 && wide & 0x7fff_ffff != 0 {
                assert!(!is_exact_half(wide + 1), "{h:#x}");
                assert!(!is_exact_half(wide - 1), "{h:#x}");
            }
        }
        for x in [65536.0f32, 65505.0, 1.0 / 3.0, 1e-9, 2f32.powi(-25)] {
            assert!(!is_exact_half(x.to_bits()), "{x}");
        }
    }
}
