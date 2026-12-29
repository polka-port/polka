//! The pack's own clean-up stage: random programs store what they did, a product's zero rule stays beside what can be infinite, and
//! mesh programs become ones of 32 threads only where no thread can tell.

use super::super::super::{Attr, Bin, Cast, Module, Op, Term, V, pred};
use super::super::more::tests::{Kit, kit, random_program, run};
use crate::emit::shader::{Mesh, Shader};

/// The stage over programs of integers, joins and stores, alone and behind the usual passes, as the interpreter runs them.
#[test]
fn random_programs_store_what_they_did() {
    let mut changed = 0;
    for seed in 1..=600u64 {
        let plain = random_program(seed);
        let inputs: Vec<Vec<u32>> = (0..6u32)
            .map(|n| {
                let of = |i: u32| match n {
                    0 => 0,
                    1 => i,
                    2 => u32::MAX - i,
                    _ => (seed as u32 ^ n).wrapping_mul(0x9E37_79B9).rotate_left(i * 5) ^ (i << 28),
                };
                (0..7).map(of).collect()
            })
            .collect();
        for before in [0, super::super::DEFAULT, super::super::DEFAULT | super::super::MORE | super::super::GUARDS] {
            for (skips, no_helpers) in [(false, false), (true, true)] {
                let mut m = random_program(seed);
                m.set_no_helper_lanes(no_helpers);
                if before != 0 {
                    m.optimise_in(before, true);
                }
                m.single_latches();
                let was = m.write();
                m.optimise_lean(u32::MAX, skips);
                for i in &inputs {
                    assert_eq!(run(&m, i), run(&plain, i), "seed {seed}, behind {before:#x}, skips {skips}");
                }
                m.single_latches();
                changed += usize::from(m.write() != was);
            }
        }
    }
    assert!(changed > 1000, "{changed} programs changed");
}

/// Reads moved up over programs of integers, joins, loops, reads and stores: they read what they read before, and nothing is used before it is there.
#[test]
fn reads_moved_up_read_the_same() {
    let (mut programs, mut reads) = (0, 0);
    for seed in 1..=3000u64 {
        for before in [0, super::super::DEFAULT, super::super::DEFAULT | super::super::MORE | super::super::GUARDS] {
            let mut m = random_program(seed);
            m.set_no_helper_lanes(true);
            if before != 0 {
                m.optimise_in(before, true);
            }
            let moved = m.lean_early_reads();
            programs += usize::from(moved != 0);
            reads += moved;
            let plain = random_program(seed);
            for n in 0..6u32 {
                let of = |i: u32| if n < 3 { [0, i, u32::MAX - i][n as usize] } else { (seed as u32 ^ n).wrapping_mul(0x9E37_79B9).rotate_left(i * 5) ^ (i << 28) };
                let i: Vec<u32> = (0..7).map(of).collect();
                assert_eq!(run(&m, &i), run(&plain, &i), "seed {seed}, behind {before:#x}");
            }
            m.single_latches();
            m.write();
        }
    }
    assert!(programs > 300 && reads > programs, "{reads} reads of {programs} programs moved");
}

/// A loop that reads one place until it is no longer 0: what nobody can write is read once before it, a place other lanes write is asked each time.
#[test]
fn a_loop_that_waits_for_other_lanes_goes_on_reading() {
    for (written, moves) in [(false, 1), (true, 0)] {
        let mut s = Shader::new(false);
        s.threads = Some([64, 1, 1]);
        let (i32t, res_ret) = (s.t.i32, s.t.res_ret);
        let view = if written { s.root_uav_handle(1) } else { s.root_srv_handle(0) };
        let undef = s.m.undef(i32t);
        let (k0, k1, k4, k4096, m1) = (s.m.i32(0), s.m.i32(1), s.m.i32(4), s.m.i32(4096), s.m.i8(1));
        let (entry, head, end) = (s.entry, s.m.new_block(), s.m.new_block());
        s.op(entry, "rawBufferLoad.f32", Attr::ReadOnly, res_ret, 139, &[view, k4, undef, m1, k4]);
        s.m.terminate(entry, Term::Br(head));
        let round = s.m.phi(head, i32t);
        let r = s.op(head, "rawBufferLoad.f32", Attr::ReadOnly, res_ret, 139, &[view, k0, undef, m1, k4]);
        let x = s.m.extract(head, r, 0);
        let x = s.m.cast(head, Cast::Bitcast, x, i32t);
        let there = s.m.cmp(head, pred::NE, x, k0);
        let next = s.m.bin(head, Bin::Add, round, k1);
        let last = s.m.cmp(head, pred::IUGE, next, k4096);
        let out = s.m.bin(head, Bin::Or, there, last);
        s.m.terminate(head, Term::CondBr(out, end, head));
        s.m.set_phi(round, vec![(k0, entry), (next, head)]);
        s.m.terminate(end, Term::Ret);
        assert_eq!(s.m.lean_early_reads(), moves, "written: {written}");
    }
}

/// `a * b` with the legacy rule as the lowering writes it, stored; the module afterwards.
fn product(make: impl Fn(&mut Shader, usize, [V; 2]) -> [V; 2]) -> (Shader, usize) {
    let mut s = Shader::new(false);
    let b = s.entry;
    let (i32t, f32t) = (s.t.i32, s.t.f32);
    let uav = s.root_uav_handle(0);
    let read = [0, 1].map(|n| {
        let n = s.m.i32(n);
        let x = s.op(b, "threadId.i32", Attr::ReadNone, i32t, 93, &[n]);
        s.m.cast(b, Cast::Bitcast, x, f32t)
    });
    let [x, y] = make(&mut s, b, read);
    let zero = s.m.f32(0);
    let p = s.m.bin(b, Bin::Mul, x, y);
    let (xz, yz) = (s.m.cmp(b, pred::OEQ, x, zero), s.m.cmp(b, pred::OEQ, y, zero));
    let z = s.m.bin(b, Bin::Or, xz, yz);
    let r = s.m.select(b, z, zero, p);
    let r = s.m.cast(b, Cast::Bitcast, r, i32t);
    let (at, u, mask, align) = (s.m.i32(0), s.m.undef(i32t), s.m.i8(1), s.m.i32(4));
    let void = s.t.void;
    s.op(b, "rawBufferStore.i32", Attr::NoUnwind, void, 140, &[uav, at, u, r, u, u, u, mask, align]);
    s.m.terminate(b, Term::Ret);
    s.m.set_fast_fp(true);
    (s, b)
}

/// How many factors are compared with 0 when the stage is through.
fn compares(mut of: (Shader, usize)) -> usize {
    of.0.m.optimise_lean(u32::MAX, false);
    let m: &Module = &of.0.m;
    m.blocks[of.1].body.iter().filter(|&&i| matches!(m.insts[i as usize].op, Op::Cmp(pred::OEQ, ..))).count()
}

#[test]
fn the_zero_rule_stays_beside_a_factor_that_can_be_infinite() {
    assert_eq!(compares(product(|_, _, v| v)), 0, "two numbers read");
    let quotient = |s: &mut Shader, b: usize, [x, y]: [V; 2]| {
        let one = s.m.f32(1.0f32.to_bits());
        [x, s.m.bin(b, Bin::SDiv, one, y)]
    };
    assert_eq!(compares(product(quotient)), 1, "a quotient: the other factor alone is asked");
    let two = |s: &mut Shader, b: usize, [x, y]: [V; 2]| {
        let one = s.m.f32(1.0f32.to_bits());
        [s.m.bin(b, Bin::SDiv, one, x), s.m.bin(b, Bin::SDiv, one, y)]
    };
    assert_eq!(compares(product(two)), 2, "two quotients: both are");
}

/// A mesh program of 128 threads that writes a triangle each, with `more` in its block.
fn mesh(more: impl Fn(&mut Shader, usize, V)) -> Shader {
    let mut s = Shader::new(false);
    s.threads = Some([128, 1, 1]);
    s.mesh = Some(Mesh { max_vertices: 128, max_primitives: 128, topology: 2 });
    let b = s.entry;
    let (void, i32t) = (s.t.void, s.t.i32);
    let n = s.m.i32(128);
    s.op(b, "setMeshOutputCounts", Attr::NoUnwind, void, 168, &[n, n]);
    let thread = s.op(b, "flattenedThreadIdInGroup.i32", Attr::ReadNone, i32t, 96, &[]);
    more(&mut s, b, thread);
    let z = s.m.i32(0);
    s.op(b, "emitIndices", Attr::NoUnwind, void, 169, &[thread, z, z, z]);
    s.m.terminate(b, Term::Ret);
    s
}

#[test]
fn a_mesh_program_whose_threads_stand_alone_goes_round_in_groups_of_32() {
    let mut s = mesh(|_, _, _| ());
    assert!(s.m.lean_fold_mesh(4, s.t.i32));
    let calls = |b: usize, code| s.m.blocks[b].body.iter().filter(|&&i| s.m.lean_code(i) == Some(code)).count();
    assert_eq!((calls(0, 168), calls(0, 96)), (1, 1), "said and asked once, before the loop");
    assert_eq!((1..s.m.blocks.len()).map(|b| calls(b, 168) + calls(b, 96)).sum::<usize>(), 0);
    assert_eq!((0..s.m.blocks.len()).map(|b| calls(b, 169)).sum::<usize>(), 1);
}

#[test]
fn two_waves_keep_the_same_lanes_and_output_slots() {
    let mut s = mesh(|_, _, _| ());
    assert!(s.m.lean_fold_mesh_as(2, 64, s.t.i32));
    let calls = |code| s.m.blocks.iter().flat_map(|b| &b.body).filter(|&&i| s.m.lean_code(i) == Some(code)).count();
    assert_eq!((calls(168), calls(96), calls(169)), (1, 1, 1));
    let mut shifts = Vec::new();
    let mut limits = Vec::new();
    for b in &s.m.blocks {
        for &i in &b.body {
            match s.m.insts[i as usize].op {
                Op::Bin(Bin::Shl, _, amount) => shifts.push(s.m.int_value(amount)),
                Op::Cmp(pred::IULT, _, last) => limits.push(s.m.int_value(last)),
                _ => {}
            }
        }
    }
    assert_eq!(shifts, [Some(6)]);
    assert_eq!(limits, [Some(2)]);
    let mut slots = [false; 128];
    for pass in 0..2 {
        for tid in 0..64 {
            let original = (pass << 6) + tid;
            assert_eq!(original % 32, tid % 32);
            assert_eq!(original & !31, (pass << 6) + (tid & !31));
            assert!(!std::mem::replace(&mut slots[original], true));
        }
    }
    assert!(slots.iter().all(|&v| v));
    for (width, passes) in [(16, 4), (48, 2), (64, 3), (64, 1), (32, 5)] {
        let mut s = mesh(|_, _, _| ());
        assert!(!s.m.lean_fold_mesh_as(passes, width, s.t.i32));
    }
}

#[test]
fn a_mesh_program_whose_threads_meet_stays() {
    type More = fn(&mut Shader, usize, V);
    let cases: [(&str, More); 5] = [
        ("a barrier", |s, b, _| {
            let (void, mode) = (s.t.void, s.m.i32(9));
            s.op(b, "barrier", Attr::NoDuplicate, void, 80, &[mode]);
        }),
        ("a store", |s, b, t| {
            let (uav, z, u, mask, align) = (s.root_uav_handle(0), s.m.i32(0), s.m.undef(s.t.i32), s.m.i8(1), s.m.i32(4));
            let void = s.t.void;
            s.op(b, "rawBufferStore.i32", Attr::NoUnwind, void, 140, &[uav, z, u, t, u, u, u, mask, align]);
        }),
        ("another lane's value", |s, b, t| {
            let (i32t, z) = (s.t.i32, s.m.i32(0));
            s.op(b, "waveReadLaneAt.i32", Attr::NoUnwind, i32t, 117, &[t, z]);
        }),
        ("a sum over the wave", |s, b, t| {
            let (i32t, z) = (s.t.i32, s.m.i8(0));
            s.op(b, "waveActiveOp.i32", Attr::NoUnwind, i32t, 119, &[t, z, z]);
        }),
        ("the thread's place in the world", |s, b, _| {
            let (i32t, z) = (s.t.i32, s.m.i32(0));
            s.op(b, "threadId.i32", Attr::ReadNone, i32t, 93, &[z]);
        }),
    ];
    for (what, more) in cases {
        let mut s = mesh(more);
        let was = s.m.write();
        assert!(!s.m.lean_fold_mesh(4, s.t.i32), "{what}");
        assert_eq!(s.m.write(), was, "{what}: nothing changed");
    }
}

/// Two dwords read, and `then` with them; every value it gives is stored.
fn with_two(then: impl Fn(&mut Module, usize, V, V) -> Vec<V>) -> Module {
    let Kit { mut m, b, writes, .. } = kit();
    let i32t = m.int(32);
    let fty = m.func_ty(i32t, vec![i32t, i32t]);
    let input = m.function("dx.op.loadInput.i32", fty, Some(Attr::ReadNone), false);
    let zero = m.i32(0);
    let [x, y] = [0, 1].map(|n| {
        let n = m.i32(n);
        m.call(b, input, vec![n, zero])
    });
    for (n, v) in then(&mut m, b, x, y).into_iter().enumerate() {
        let n = m.i32(n as u32);
        m.call(b, writes, vec![n, v]);
    }
    m.terminate(b, Term::Ret);
    m
}

fn high(m: &mut Module, b: usize, x: V, y: V) -> V {
    let (i32t, i64t) = (m.int(32), m.int(64));
    let [x, y] = [x, y].map(|v| match m.lean_int_k(v) {
        Some((_, k)) => m.int_const(i64t, k as i64),
        None => m.cast(b, Cast::ZExt, v, i64t),
    });
    let p = m.bin(b, Bin::Mul, x, y);
    let by = m.int_const(i64t, 32);
    let h = m.bin(b, Bin::LShr, p, by);
    m.cast(b, Cast::Trunc, h, i32t)
}

/// `a / d` and `a % d` as the console's compiler writes them, with `minus` for `-d`.
fn console_division(m: &mut Module, b: usize, a: V, d: V, minus: V) -> Vec<V> {
    let (i32t, f32t) = (m.int(32), m.float());
    let (one, near, step) = (m.f32(1.0f32.to_bits()), m.f32(0x4F7F_FFFE), m.i32(1));
    let f = m.cast(b, Cast::UiToFp, d, f32t);
    let r = m.bin(b, Bin::SDiv, one, f);
    let r = m.bin(b, Bin::Mul, near, r);
    let n = m.cast(b, Cast::FpToUi, r, i32t);
    let error = m.bin(b, Bin::Mul, minus, n);
    let more = high(m, b, n, error);
    let e = m.bin(b, Bin::Add, n, more);
    let mut q = high(m, b, a, e);
    let p = m.bin(b, Bin::Mul, q, d);
    let mut rest = m.bin(b, Bin::Sub, a, p);
    for _ in 0..2 {
        let above = m.cmp(b, pred::IULE, d, rest);
        let (up, less) = (m.bin(b, Bin::Add, step, q), m.bin(b, Bin::Sub, rest, d));
        q = m.select(b, above, up, q);
        rest = m.select(b, above, less, rest);
    }
    vec![q, rest]
}

fn count(m: &Module, is: impl Fn(&Op) -> bool) -> usize {
    m.blocks.iter().flat_map(|b| &b.body).filter(|&&i| is(&m.insts[i as usize].op)).count()
}

#[test]
fn the_middle_of_the_mesh_interval_preserves_every_quotient() {
    for d in 1..=128u32 {
        let inverse = (1.0 / d as f32).to_bits();
        for n in 0..=1023u32 {
            let top = n as f32 + 0.5;
            assert_eq!((top / d as f32) as u32, n / d);
            for near in [inverse - 4, inverse, inverse + 4] {
                assert_eq!((top * f32::from_bits(near)) as u32, n / d);
            }
        }
    }
}

#[test]
fn only_small_positive_mesh_divisors_change() {
    let mut m = with_two(|m, b, x, y| {
        let [one, seven, ten, many] = [1, 127, 1023, 1024].map(|v| m.i32(v));
        let n = m.bin(b, Bin::And, x, ten);
        let unproven = m.bin(b, Bin::And, x, many);
        let field = m.bin(b, Bin::And, y, seven);
        let wide = m.bin(b, Bin::And, y, ten);
        let d = m.bin(b, Bin::Add, field, one);
        let rev = m.bin(b, Bin::Add, one, field);
        let larger = m.bin(b, Bin::Add, one, wide);
        let wrap = m.bin(b, Bin::Add, one, y);
        [(n, d), (n, rev), (n, field), (n, larger), (n, wrap), (unproven, d), (x, d)]
            .into_iter().map(|(top, by)| m.bin(b, Bin::UDiv, top, by)).collect()
    });
    assert_eq!(m.lean_mesh_quotients(), 2);
    assert_eq!(count(&m, |o| matches!(o, Op::Bin(Bin::UDiv, ..))), 5);
    assert_eq!(count(&m, |o| matches!(o, Op::Cast(Cast::FpToUi, ..))), 2);
    assert_eq!(m.lean_mesh_quotients(), 0);
}

const NUMBERS: [u32; 14] =
    [1, 2, 3, 7, 10, 127, 641, 65535, 65536, 0x7FFF_FFFF, 0x8000_0000, 0x8000_0001, 0xFFFF_FFFE, u32::MAX];

#[test]
fn a_division_spelled_out_becomes_the_hosts_and_gives_the_same() {
    let below = |m: &mut Module, b: usize, a: V, d: V| {
        let zero = m.i32(0);
        let minus = m.bin(b, Bin::Sub, zero, d);
        console_division(m, b, a, d, minus)
    };
    // (`d = x + 1`, and `-d` as `x` with all its bits turned)
    let turned = |m: &mut Module, b: usize, a: V, x: V| {
        let (one, all) = (m.i32(1), m.i32(u32::MAX));
        let (d, minus) = (m.bin(b, Bin::Add, x, one), m.bin(b, Bin::Xor, x, all));
        console_division(m, b, a, d, minus)
    };
    type Make<'a> = &'a dyn Fn(&mut Module, usize, V, V) -> Vec<V>;
    for (what, plus, make) in [("-d", 0u32, &below as Make), ("not x", 1, &turned as Make)] {
        let was = with_two(make);
        let mut m = with_two(make);
        m.lean_divide();
        assert_eq!(count(&m, |op| matches!(op, Op::Bin(Bin::UDiv, ..))), 1, "{what}");
        assert_eq!(count(&m, |op| matches!(op, Op::Cmp(..) | Op::Select(..) | Op::Cast(..))), 0, "{what}: nothing of it is left");
        for a in NUMBERS.into_iter().chain([0]) {
            for d in NUMBERS.into_iter().filter(|d| d.checked_add(plus).is_some()) {
                assert_eq!(run(&m, &[a, d]), run(&was, &[a, d]), "{what}: {a} by {d}");
            }
        }
    }
}

#[test]
fn a_rest_nobody_wants_the_quotient_of_is_the_hosts() {
    let make = |m: &mut Module, b: usize, a: V, d: V| {
        let zero = m.i32(0);
        let minus = m.bin(b, Bin::Sub, zero, d);
        vec![console_division(m, b, a, d, minus)[1]]
    };
    let mut m = with_two(make);
    m.lean_divide();
    assert_eq!(count(&m, |op| matches!(op, Op::Bin(..))), 1);
    assert_eq!(count(&m, |op| matches!(op, Op::Bin(Bin::URem, ..))), 1);
    let was = with_two(make);
    for (a, d) in NUMBERS.into_iter().flat_map(|a| NUMBERS.map(|d| (a, d))) {
        assert_eq!(run(&m, &[a, d]), run(&was, &[a, d]), "{a} by {d}");
    }
}

#[test]
fn a_high_half_without_the_steps_stays() {
    // The nearer reciprocal alone, and the quotient taken as it is.
    let make = |m: &mut Module, b: usize, a: V, d: V| {
        let (i32t, f32t) = (m.int(32), m.float());
        let (near, zero) = (m.f32(0x4F7F_FFFE), m.i32(0));
        let f = m.cast(b, Cast::UiToFp, d, f32t);
        let r = m.bin(b, Bin::SDiv, near, f);
        let n = m.cast(b, Cast::FpToUi, r, i32t);
        let minus = m.bin(b, Bin::Sub, zero, d);
        let error = m.bin(b, Bin::Mul, minus, n);
        let more = high(m, b, n, error);
        let e = m.bin(b, Bin::Add, n, more);
        vec![high(m, b, a, e)]
    };
    let mut m = with_two(make);
    m.lean_divide();
    assert_eq!(count(&m, |op| matches!(op, Op::Bin(Bin::UDiv, ..))), 0);
}

#[test]
fn a_division_by_a_constant_is_one_only_where_it_is_exact() {
    let by = |factor: u32, shift: u32| {
        move |m: &mut Module, b: usize, a: V, _: V| {
            let (factor, shift) = (m.i32(factor), m.i32(shift));
            let h = high(m, b, a, factor);
            vec![m.bin(b, Bin::LShr, h, shift)]
        }
    };
    // 3, 5 and 10 as compilers have them; one that is wrong for large numbers; one that divides by nothing whole.
    for (factor, shift, divides) in
        [(0xAAAA_AAABu32, 1u32, true), (0xCCCC_CCCD, 2, true), (0xCCCC_CCCD, 3, true), (0x2492_4925, 1, false), (0x0012_3457, 1, false)]
    {
        let mut m = with_two(by(factor, shift));
        m.lean_divide();
        assert_eq!(count(&m, |op| matches!(op, Op::Bin(Bin::UDiv, ..))) == 1, divides, "{factor:#x} >> {shift}");
        let was = with_two(by(factor, shift));
        for a in NUMBERS {
            assert_eq!(run(&m, &[a, 0]), run(&was, &[a, 0]), "{factor:#x} >> {shift}: {a}");
        }
    }
}

#[test]
fn a_check_whether_a_sum_wrapped_is_the_larger_of_two() {
    let make = |m: &mut Module, b: usize, off: V, by: V| {
        let sum = m.bin(b, Bin::Add, off, by);
        let wrapped = m.cmp(b, pred::IULT, sum, by);
        vec![m.select(b, wrapped, off, sum)]
    };
    let mut m = with_two(make);
    m.lean_wraps_as_max();
    assert_eq!(count(&m, |op| matches!(op, Op::Cmp(..) | Op::Select(..))), 0);
    let was = with_two(make);
    for (off, by) in NUMBERS.into_iter().chain([0]).flat_map(|a| NUMBERS.map(|d| (a, d))) {
        assert_eq!(run(&m, &[off, by]), run(&was, &[off, by]), "{off} and {by}");
    }
}

#[test]
fn a_pixel_program_that_kills_or_stores_does_more_than_its_outputs() {
    let make = |more: &dyn Fn(&mut Shader, usize)| {
        let mut s = Shader::new(true);
        let b = s.entry;
        let (void, z, x) = (s.t.void, s.m.i32(0), s.m.f32(0));
        let col = s.m.i8(0);
        more(&mut s, b);
        s.op(b, "storeOutput.f32", Attr::NoUnwind, void, 5, &[z, z, col, x]);
        s.m.terminate(b, Term::Ret);
        s.m.lean_writes_outputs_alone()
    };
    assert!(make(&|_, _| ()));
    assert!(!make(&|s, b| {
        let (void, yes) = (s.t.void, s.m.bool(true));
        s.op(b, "discard", Attr::NoUnwind, void, 82, &[yes]);
    }));
    assert!(!make(&|s, b| {
        let (uav, z, u, mask, align) = (s.root_uav_handle(0), s.m.i32(0), s.m.undef(s.t.i32), s.m.i8(1), s.m.i32(4));
        let void = s.t.void;
        s.op(b, "rawBufferStore.i32", Attr::NoUnwind, void, 140, &[uav, z, u, z, u, u, u, mask, align]);
    }));
}

/// The pack's decode of normalized codes (`lower.rs`, `format_load`): the ends exact, all between at most one ulp from the nearest float,
/// and every code of 8 bits itself again when it is truncated back.
#[test]
fn normalized_codes_by_a_reciprocal_are_one_ulp_off_at_most() {
    for w in 2..=16u32 {
        let top = (1u32 << w) - 1;
        let part = 1.0 / top as f32;
        assert_eq!(top as f32 * part, 1.0);
        let mut lower = 0;
        for a in 0..=top {
            let q = a as f32 * part;
            let nearest = (f64::from(a) / f64::from(top)) as f32;
            assert!(q.to_bits().abs_diff(nearest.to_bits()) <= 1, "{w} bits, {a}");
            lower += u32::from((q * top as f32) as u32 != a);
        }
        match w {
            8 => assert_eq!(lower, 0),
            16 => assert_eq!(lower, 512),
            _ => {}
        }
    }
}

/// A mesh program of 128 threads that write a vertex each: on the point (0, 0, 0, `w`) where `hidden` says so, else on a place of the thread's own.
fn hiding(hidden: impl Fn(&mut Shader, usize, V) -> V, w: impl Fn(u8) -> f32) -> Shader {
    mesh(|s, b, thread| {
        let h = hidden(s, b, thread);
        let (void, f32t) = (s.t.void, s.t.f32);
        let own = s.m.cast(b, Cast::UiToFp, thread, f32t);
        for col in 0..4u8 {
            let k = s.m.f32(if col == 3 { w(col).to_bits() } else { 0 });
            let v = s.m.select(b, h, k, own);
            let (id, row, c) = (s.m.i32(0), s.m.i32(0), s.m.i8(col));
            s.op(b, "storeVertexOutput.f32", Attr::NoUnwind, void, 171, &[id, row, c, v, thread]);
        }
    })
}

/// A dword of the group's own, read from a buffer at `at`.
fn read_at(s: &mut Shader, b: usize, at: V) -> V {
    let view = s.root_srv_handle(0);
    let (i32t, res_ret) = (s.t.i32, s.t.res_ret);
    let (undef, mask, four) = (s.m.undef(i32t), s.m.i8(1), s.m.i32(4));
    let r = s.op(b, "rawBufferLoad.f32", Attr::ReadOnly, res_ret, 139, &[view, at, undef, mask, four]);
    let x = s.m.extract(b, r, 0);
    s.m.cast(b, Cast::Bitcast, x, i32t)
}

#[test]
fn mesh_group_reads_take_only_fixed_addresses_of_read_only_buffers() {
    for trial in [false, true] {
        let mut s = mesh(|s, b, tid| {
            let z = s.m.i32(0);
            let group = s.op(b, "groupId.i32", Attr::ReadNone, s.t.i32, 94, &[z]);
            let from = read_at(s, b, group);
            let _fixed = read_at(s, b, from);
            let _different = read_at(s, b, tid);
            let where_ = s.m.bin(b, Bin::Add, from, tid);
            let _different_again = read_at(s, b, where_);
            let uav = s.root_uav_handle(2);
            let (undef, mask, four) = (s.m.undef(s.t.i32), s.m.i8(1), s.m.i32(4));
            s.op(b, "rawBufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 139, &[uav, group, undef, mask, four]);
        });
        assert!(s.m.lean_fold_mesh_with_reads(4, 32, s.t.i32, trial, false));
        let count = |b: usize| s.m.blocks[b].body.iter().filter(|&&i| s.m.lean_code(i) == Some(139)).count();
        assert_eq!(count(0), if trial { 2 } else { 0 });
        assert_eq!((0..s.m.blocks.len()).map(count).sum::<usize>(), 5);
    }
}

#[test]
fn mesh_rejoin_reads_stay_after_early_exits_and_loops() {
    for (case, moved) in [("before", false), ("both", true), ("exit", false), ("loop", false)] {
        let mut s = mesh(|_, _, _| ());
        let b = s.entry;
        s.m.blocks[b].term = None;
        let (l, r, join) = (s.m.new_block(), s.m.new_block(), s.m.new_block());
        let z = s.m.i32(0);
        let tid = s.op(b, "flattenedThreadIdInGroup.i32", Attr::ReadNone, s.t.i32, 96, &[]);
        let group = s.op(b, "groupId.i32", Attr::ReadNone, s.t.i32, 94, &[z]);
        let test = s.m.cmp(b, pred::NE, tid, z);
        let a = read_at(&mut s, b, group);
        s.m.terminate(b, Term::CondBr(test, l, r));
        let _conditional = read_at(&mut s, l, a);
        if case == "loop" {
            let n = s.m.phi(l, s.t.i32);
            let one = s.m.i32(1);
            let next = s.m.bin(l, Bin::Add, n, one);
            let again = s.m.cmp(l, pred::NE, next, tid);
            s.m.set_phi(n, vec![(z, b), (next, l)]);
            s.m.terminate(l, Term::CondBr(again, l, join));
        } else {
            s.m.terminate(l, Term::Br(join));
        }
        s.m.terminate(r, if case == "exit" { Term::Ret } else { Term::Br(join) });
        let x = read_at(&mut s, join, a);
        let _same = read_at(&mut s, join, x);
        let wave = s.op(join, "waveReadLaneFirst.i32", Attr::ReadNone, s.t.i32, 118, &[a]);
        let _lanes = read_at(&mut s, join, wave);
        let _varying = read_at(&mut s, join, tid);
        let uav = s.root_uav_handle(2);
        let (u, mask, align) = (s.m.undef(s.t.i32), s.m.i8(1), s.m.i32(4));
        s.op(join, "rawBufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 139, &[uav, a, u, mask, align]);
        s.m.terminate(join, Term::Ret);
        assert!(s.m.lean_fold_mesh_with_reads(4, 32, s.t.i32, true, case != "before"));
        let count = |i: usize| s.m.blocks[i].body.iter().filter(|&&j| s.m.lean_code(j) == Some(139)).count();
        assert_eq!(count(0), if moved { 3 } else { 1 }, "{case}");
        assert_eq!(count(l), 1, "{case}");
        assert_eq!(count(join), if moved { 3 } else { 5 }, "{case}");
        assert_eq!((0..s.m.blocks.len()).map(count).sum::<usize>(), 7);
        assert!(s.m.blocks[join].body.iter().any(|&i| s.m.lean_code(i) == Some(118)));
    }
}

/// Whether the bit of the group in a buffer is set: the same in every thread.
fn of_the_group(s: &mut Shader, b: usize, _: V) -> V {
    let (i32t, z) = (s.t.i32, s.m.i32(0));
    let g = s.op(b, "groupId.i32", Attr::ReadNone, i32t, 94, &[z]);
    let word = read_at(s, b, g);
    let one = s.m.i32(1);
    let bit = s.m.bin(b, Bin::And, word, one);
    s.m.cmp(b, pred::NE, bit, z)
}

/// The blocks reached from the entry without the one that says the counts, and that block.
fn before_the_counts(m: &Module) -> (Vec<usize>, usize) {
    let says = (0..m.blocks.len()).find(|&b| m.blocks[b].body.iter().any(|&i| m.lean_code(i) == Some(168))).expect("the counts are said");
    let (mut seen, mut stack) = (vec![0usize], vec![0usize]);
    while let Some(b) = stack.pop() {
        let next = match m.blocks[b].term {
            Some(Term::Br(s)) => vec![s],
            Some(Term::CondBr(_, t, f)) => vec![t, f],
            _ => Vec::new(),
        };
        for s in next {
            if s != says && !seen.contains(&s) {
                seen.push(s);
                stack.push(s);
            }
        }
    }
    (seen, says)
}

#[test]
fn a_group_of_a_hidden_instance_says_no_counts_and_writes_nothing() {
    let mut s = hiding(of_the_group, |_| 1.0);
    assert!(s.m.lean_fold_mesh(4, s.t.i32));
    assert!(s.m.lean_mesh_hidden(0));
    let m = &s.m;
    let (before, says) = before_the_counts(m);
    assert_ne!(says, 0, "the counts are said behind the question");
    assert!(before.iter().any(|&b| matches!(m.blocks[b].term, Some(Term::Ret))), "a hidden group ends there");
    for &b in &before {
        for &i in &m.blocks[b].body {
            assert!(!matches!(m.lean_code(i), Some(168 | 169 | 171)), "nothing is written before the counts are said");
            assert!(!matches!(m.lean_code(i), Some(96)) || b == 0, "the thread is not asked for its number again");
        }
    }
    // The question is asked once beforehand: one more read than the program had.
    let reads = |m: &Module| m.blocks.iter().flat_map(|b| &b.body).filter(|&&i| m.lean_code(i) == Some(139)).count();
    assert_eq!(reads(m), 2);
    let mut plain = hiding(of_the_group, |_| 1.0);
    assert!(plain.m.lean_fold_mesh(4, plain.t.i32));
    assert_eq!(reads(&plain.m), 1);
}

#[test]
fn a_group_whose_threads_could_answer_differently_stays() {
    type Hidden = fn(&mut Shader, usize, V) -> V;
    let cases: [(&str, Hidden, fn(u8) -> f32); 3] = [
        ("the thread's own bit", |s, b, t| {
            let (z, one) = (s.m.i32(0), s.m.i32(1));
            let bit = s.m.bin(b, Bin::And, t, one);
            s.m.cmp(b, pred::NE, bit, z)
        }, |_| 1.0),
        ("a read at the thread's place", |s, b, t| {
            let (z, word) = (s.m.i32(0), read_at(s, b, t));
            s.m.cmp(b, pred::NE, word, z)
        }, |_| 1.0),
        ("no question at all", |s, _, _| s.m.bool(false), |_| 1.0),
    ];
    for (what, hidden, w) in cases {
        let mut s = hiding(hidden, w);
        assert!(s.m.lean_fold_mesh(4, s.t.i32), "{what}");
        let was = s.m.write();
        assert!(!s.m.lean_mesh_hidden(0), "{what}");
        assert_eq!(s.m.write(), was, "{what}: nothing changed");
    }
    // Another output than the position: nothing is known of it.
    let mut s = hiding(of_the_group, |_| 1.0);
    assert!(s.m.lean_fold_mesh(4, s.t.i32));
    let was = s.m.write();
    assert!(!s.m.lean_mesh_hidden(1));
    assert_eq!(s.m.write(), was);
}

/// The question's word is the group's on one way and the thread's on the other (as the game's programs have it: one cluster a group, or
/// several): asked beforehand only on the group's way.
#[test]
fn a_question_that_is_the_groups_on_one_way_is_asked_on_that_way() {
    let mut s = Shader::new(false);
    s.threads = Some([128, 1, 1]);
    s.mesh = Some(Mesh { max_vertices: 128, max_primitives: 128, topology: 2 });
    let b = s.entry;
    let (void, i32t, f32t) = (s.t.void, s.t.i32, s.t.f32);
    let n = s.m.i32(128);
    s.op(b, "setMeshOutputCounts", Attr::NoUnwind, void, 168, &[n, n]);
    let thread = s.op(b, "flattenedThreadIdInGroup.i32", Attr::ReadNone, i32t, 96, &[]);
    let z = s.m.i32(0);
    let g = s.op(b, "groupId.i32", Attr::ReadNone, i32t, 94, &[z]);
    let several = read_at(&mut s, b, z);
    let several = s.m.cmp(b, pred::NE, several, z);
    let (many, one, join) = (s.m.new_block(), s.m.new_block(), s.m.new_block());
    s.m.terminate(b, Term::CondBr(several, many, one));
    let own = s.m.bin(many, Bin::Add, g, thread);
    s.m.terminate(many, Term::Br(join));
    s.m.terminate(one, Term::Br(join));
    let at = s.m.phi(join, i32t);
    s.m.set_phi(at, vec![(own, many), (g, one)]);
    let word = read_at(&mut s, join, at);
    let h = s.m.cmp(join, pred::NE, word, z);
    let place = s.m.cast(join, Cast::UiToFp, thread, f32t);
    for col in 0..4u8 {
        let k = s.m.f32(if col == 3 { 1.0f32.to_bits() } else { 0 });
        let v = s.m.select(join, h, k, place);
        let (id, row, c) = (s.m.i32(0), s.m.i32(0), s.m.i8(col));
        s.op(join, "storeVertexOutput.f32", Attr::NoUnwind, void, 171, &[id, row, c, v, thread]);
    }
    s.op(join, "emitIndices", Attr::NoUnwind, void, 169, &[thread, z, z, z]);
    s.m.terminate(join, Term::Ret);
    assert!(s.m.lean_fold_mesh(4, s.t.i32));
    assert!(s.m.lean_mesh_hidden(0));
    let m = &s.m;
    let (before, says) = before_the_counts(m);
    // On the way of several, the group is drawn as ever: the counts are said without the question's read.
    let asks: Vec<usize> = before.iter().copied().filter(|&b| b != 0 && m.blocks[b].body.iter().any(|&i| m.lean_code(i) == Some(139))).collect();
    assert_eq!(asks.len(), 2, "which way and the question: a read each beforehand");
    let ways = before.iter().filter(|&&b| matches!(m.blocks[b].term, Some(Term::CondBr(..)))).count();
    assert_eq!(ways, 2, "which way, and hidden or not");
    assert!(before.iter().any(|&b| matches!(m.blocks[b].term, Some(Term::Br(s)) if s == says) && !asks.contains(&b) && b != 0));
}

#[test]
fn hidden_vertices_on_three_points_stay() {
    // (The point differs with the column asked: here the fourth constant is the same, so two programs that differ in one more point.)
    let mut s = Shader::new(false);
    s.threads = Some([128, 1, 1]);
    s.mesh = Some(Mesh { max_vertices: 128, max_primitives: 128, topology: 2 });
    let b = s.entry;
    let (void, i32t, f32t) = (s.t.void, s.t.i32, s.t.f32);
    let n = s.m.i32(128);
    s.op(b, "setMeshOutputCounts", Attr::NoUnwind, void, 168, &[n, n]);
    let thread = s.op(b, "flattenedThreadIdInGroup.i32", Attr::ReadNone, i32t, 96, &[]);
    let h = of_the_group(&mut s, b, thread);
    let z = s.m.i32(0);
    let odd = s.m.cmp(b, pred::NE, thread, z);
    let (first, second, third, join) = (s.m.new_block(), s.m.new_block(), s.m.new_block(), s.m.new_block());
    let fork = s.m.new_block();
    s.m.terminate(b, Term::CondBr(odd, first, fork));
    let two = s.m.i32(2);
    let even = s.m.cmp(fork, pred::EQ, thread, two);
    s.m.terminate(fork, Term::CondBr(even, second, third));
    let place = s.m.cast(first, Cast::UiToFp, thread, f32t);
    let hid: Vec<V> = (0..4u8).map(|col| { let k = s.m.f32(if col == 3 { 1.0f32.to_bits() } else { 0 }); s.m.select(first, h, k, place) }).collect();
    for at in [first, second, third] {
        s.m.terminate(at, Term::Br(join));
    }
    for col in 0..4u8 {
        let (a, c) = (s.m.f32(0), s.m.f32(if col == 0 { 2.0f32.to_bits() } else { 0 }));
        let v = s.m.phi(join, f32t);
        s.m.set_phi(v, vec![(hid[col as usize], first), (a, second), (c, third)]);
        let (id, row, cc) = (s.m.i32(0), s.m.i32(0), s.m.i8(col));
        s.op(join, "storeVertexOutput.f32", Attr::NoUnwind, void, 171, &[id, row, cc, v, thread]);
    }
    s.op(join, "emitIndices", Attr::NoUnwind, void, 169, &[thread, z, z, z]);
    s.m.terminate(join, Term::Ret);
    assert!(s.m.lean_fold_mesh(4, s.t.i32));
    let was = s.m.write();
    assert!(!s.m.lean_mesh_hidden(0));
    assert_eq!(s.m.write(), was);
}

#[test]
fn masks_drop_only_changes_that_cannot_reach_the_result() {
    with_two(|m, b, x, _| {
        let high = m.i32(0xffff0000);
        let low = m.i32(0xffff);
        let packed = m.bin(b, Bin::Or, high, x);
        assert_eq!(m.lean_mask_chain(Bin::And, low, packed), Some((x, Bin::And, 0xffff)));
        let flipped = m.bin(b, Bin::Xor, x, high);
        assert_eq!(m.lean_mask_chain(Bin::Or, flipped, high), Some((x, Bin::Or, 0xffff0000)));
        let overlap = m.i32(0x1ffff);
        assert_eq!(m.lean_mask_chain(Bin::And, packed, overlap), None);
        assert_eq!(m.lean_mask_chain(Bin::And, flipped, overlap), None);
        vec![packed, flipped]
    });
}

#[test]
fn rejoin_fields_only_from_the_same_register() {
    with_two(|m, b, x, y| {
        let high = m.i32(0xffff0000);
        let low = m.i32(0xffff);
        let hi = m.bin(b, Bin::And, high, x);
        let lo = m.bin(b, Bin::And, x, low);
        let other = m.bin(b, Bin::And, y, low);
        assert_eq!(m.lean_mask_chain(Bin::Or, lo, hi), Some((x, Bin::And, u32::MAX)));
        assert_eq!(m.lean_mask_chain(Bin::Xor, hi, lo), Some((x, Bin::And, u32::MAX)));
        assert_eq!(m.lean_mask_chain(Bin::And, lo, hi), Some((x, Bin::And, 0)));
        assert_eq!(m.lean_mask_chain(Bin::Or, hi, other), None);
        let amount = m.i32(5);
        let shifted = m.bin(b, Bin::Shl, x, amount);
        assert_eq!(m.lean_mask_chain(Bin::Or, shifted, hi), None);
        vec![lo, hi, other]
    });
}

#[test]
fn shifts_keep_the_sign_and_never_shift_by_the_width() {
    with_two(|m, b, x, _| {
        let n = m.i32(16);
        let signed = m.bin(b, Bin::AShr, x, n);
        let unsigned = m.bin(b, Bin::LShr, x, n);
        assert_eq!(m.lean_short_shift(Bin::AShr, signed, 16), Some((Bin::AShr, x, 31)));
        assert_eq!(m.lean_short_shift(Bin::LShr, unsigned, 16), Some((Bin::And, x, 0)));
        assert_eq!(m.lean_short_shift(Bin::Shl, signed, 16), Some((Bin::And, x, 0xffff0000)));
        assert_eq!(m.lean_short_shift(Bin::LShr, signed, 16), None);
        let flags = m.i32(0xff);
        let tagged = m.bin(b, Bin::Or, x, flags);
        assert_eq!(m.lean_short_shift(Bin::AShr, tagged, 8), Some((Bin::AShr, x, 8)));
        assert_eq!(m.lean_short_shift(Bin::AShr, tagged, 7), None);
        vec![signed, unsigned, tagged]
    });
}

#[test]
fn every_pair_of_shift_counts_keeps_each_input_bit() {
    let shifts = [Bin::Shl, Bin::LShr, Bin::AShr];
    let apply = |op, x: u32, k: u32| match op {
        Bin::Shl => x << k,
        Bin::LShr => x >> k,
        Bin::AShr => ((x as i32) >> k) as u32,
        Bin::And => x & k,
        _ => unreachable!(),
    };
    with_two(|m, b, x, _| {
        for first in shifts {
            for n in 1..32 {
                let amount = m.i32(n);
                let inner = m.bin(b, first, x, amount);
                for last in shifts {
                    for k in 1..32 {
                        let Some((kind, base, value)) = m.lean_short_shift(last, inner, k) else {
                            assert_ne!(first, last);
                            continue;
                        };
                        assert_eq!(base, x);
                        assert!(kind == Bin::And || value < 32);
                        for bit in 0..32 {
                            let input = 1u32 << bit;
                            assert_eq!(apply(last, apply(first, input, n), k), apply(kind, input, value));
                        }
                    }
                }
            }
        }
        vec![x]
    });
}

#[test]
fn folded_masks_agree_on_every_bit_for_zero_and_one() {
    let kinds = [Bin::And, Bin::Or, Bin::Xor];
    let apply = |op, x: u32, k: u32| match op {
        Bin::And => x & k,
        Bin::Or => x | k,
        Bin::Xor => x ^ k,
        _ => unreachable!(),
    };
    let fields = [0xff, 0xffffff00, 0xaaaa5555, 0x80000001, 0x7fffffff];
    with_two(|m, b, x, _| {
        for left in kinds {
            for a in fields {
                let k = m.i32(a);
                let l = m.bin(b, left, x, k);
                for right in kinds {
                    for c in fields {
                        let v = m.i32(c);
                        let r = m.bin(b, right, v, x);
                        for op in kinds {
                            for rhs in [r, v] {
                                let Some((base, kind, value)) = m.lean_mask_chain(op, l, rhs) else { continue };
                                assert_eq!(base, x);
                                for input in [0, u32::MAX] {
                                    let other = if rhs == r { apply(right, input, c) } else { c };
                                    assert_eq!(apply(kind, input, value), apply(op, apply(left, input, a), other));
                                }
                            }
                        }
                    }
                }
            }
        }
        vec![x]
    });
}

#[test]
#[ignore = "sets pack switches for the process, run alone"]
fn pack_masks_and_shifts_keep_the_stores() {
    use crate::emit::moon_pack;
    let make = |m: &mut Module, b: usize, x: V, y: V| {
        let high = m.i32(0xffff0000);
        let low = m.i32(0xffff);
        let five = m.i32(5);
        let marked = m.bin(b, Bin::Or, x, high);
        let field = m.bin(b, Bin::And, marked, low);
        let upper = m.bin(b, Bin::And, y, high);
        let lower = m.bin(b, Bin::And, y, low);
        let joined = m.bin(b, Bin::Or, upper, lower);
        let shifted = m.bin(b, Bin::LShr, x, five);
        let result = m.bin(b, Bin::LShr, shifted, five);
        vec![field, joined, result]
    };
    let plain = with_two(make);
    let mut baseline = with_two(make);
    baseline.optimise_lean(u32::MAX, true);
    moon_pack::mask_chains(true);
    moon_pack::short_shifts(true);
    let mut trial = with_two(make);
    trial.optimise_lean(u32::MAX, true);
    let bins = |m: &Module| count(m, |op| matches!(op, Op::Bin(..)));
    println!("binary operations {} -> {}", bins(&baseline), bins(&trial));
    assert!(bins(&trial) < bins(&baseline));
    assert!(moon_pack::folded_masks().iter().all(|&n| n > 0));
    assert!(moon_pack::shortened_shifts() > 0);
    for x in NUMBERS.into_iter().chain([0]) {
        for y in NUMBERS.into_iter().chain([0]) {
            assert_eq!(run(&trial, &[x, y]), run(&plain, &[x, y]));
        }
    }
    random_programs_store_what_they_did();
}
