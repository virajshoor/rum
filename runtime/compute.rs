// Pointwise compute over two equally sized f32 slices.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Auto,
    Cpu,
    Metal,
}

/// The only loads available to a lane are its own inputs and inline constants.
#[derive(Clone, Copy, Debug)]
pub enum Expr<'a> {
    A,
    B,
    Const(f32),
    Neg(&'a Self),
    Add(&'a Self, &'a Self),
    Sub(&'a Self, &'a Self),
    Mul(&'a Self, &'a Self),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Length,
    Complexity,
    Unavailable,
    Capacity,
    Compile,
    Execution,
}

use self::Expr::*;

impl Expr<'_> {
    fn validate(self, remaining: &mut usize) -> Result<usize, Error> {
        *remaining = remaining.checked_sub(1).ok_or(Error::Complexity)?;
        match self {
            A | B | Const(_) => Ok(0),
            Neg(x) => Ok(1 + x.validate(remaining)?),
            Add(l, r) | Sub(l, r) | Mul(l, r) => {
                Ok(1 + l.validate(remaining)? + r.validate(remaining)?)
            }
        }
    }

    fn eval(self, a: f32, b: f32) -> f32 {
        match self {
            A => a,
            B => b,
            Const(v) => v,
            Neg(x) => -x.eval(a, b),
            Add(l, r) => l.eval(a, b) + r.eval(a, b),
            Sub(l, r) => l.eval(a, b) - r.eval(a, b),
            Mul(l, r) => l.eval(a, b) * r.eval(a, b),
        }
    }

    #[cfg(all(target_os = "macos", not(rum_safe)))]
    fn emit(self) -> String {
        match self {
            A => "a[i]".into(),
            B => "b[i]".into(),
            Const(v) => ::std::format!("as_type<float>(0x{:08x}u)", v.to_bits()),
            Neg(x) => ::std::format!("as_type<float>(as_type<uint>({})^0x80000000u)", x.emit()),
            Add(l, r) => ::std::format!("({}+{})", l.emit(), r.emit()),
            Sub(l, r) => ::std::format!("({}-{})", l.emit(), r.emit()),
            Mul(l, r) => ::std::format!("({}*{})", l.emit(), r.emit()),
        }
    }
}

// A validated expression tree with at most 63 nodes has at most 62 operations
// (e.g. a unary Neg chain). Deduplicate identical subexpressions (comparing
// Const by exact IEEE-754 bit pattern so +0.0 and -0.0 stay distinct) and
// assign reusable scratch slots via last-use liveness. Slot 0 aliases `out`
// directly, so chains and single-live-value DAGs need zero stack scratch rows.
// Any live slot corresponds to a disjoint subtree of >= 2 nodes joined by at
// least (live - 1) binary ancestors, so 3 * live - 1 <= 63 => live <= 21.
const MAX_OPS: usize = 62;
const MAX_SCRATCH: usize = 20;
// Measured winner among 64/128/256 on Apple M1 Max (benchmarks/compute02.rs):
// cuts 1M-lane DAG time by ~18-24% vs TILE=64 while keeping typical 0-4 row
// working sets (<= 4 KiB) hot in L1 and worst-case 20 rows at 20 KiB.
const TILE: usize = 256;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Op {
    Neg,
    Add,
    Sub,
    Mul,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DagVal {
    A,
    B,
    Const(u32),
    Node(u8),
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct DagNode {
    op: Op,
    lhs: DagVal,
    rhs: DagVal,
}

#[derive(Clone, Copy)]
enum SlotVal {
    A,
    B,
    Const(u32),
    Slot(u8),
}

#[derive(Clone, Copy)]
struct Inst {
    op: Op,
    dst: u8,
    lhs: SlotVal,
    rhs: SlotVal,
}

struct Plan {
    insts: [Inst; MAX_OPS],
    len: usize,
    // Number of scratch rows needed (excluding slot 0, which aliases `out`).
    scratch_rows: usize,
}

fn schedule(expr: Expr<'_>) -> Plan {
    let mut nodes = [DagNode {
        op: Op::Add,
        lhs: DagVal::A,
        rhs: DagVal::A,
    }; MAX_OPS];
    let mut len = 0usize;

    fn lower(expr: Expr<'_>, nodes: &mut [DagNode; MAX_OPS], len: &mut usize) -> DagVal {
        let node = match expr {
            A => return DagVal::A,
            B => return DagVal::B,
            Const(v) => return DagVal::Const(v.to_bits()),
            Neg(x) => DagNode {
                op: Op::Neg,
                lhs: lower(*x, nodes, len),
                rhs: DagVal::A,
            },
            Add(l, r) => DagNode {
                op: Op::Add,
                lhs: lower(*l, nodes, len),
                rhs: lower(*r, nodes, len),
            },
            Sub(l, r) => DagNode {
                op: Op::Sub,
                lhs: lower(*l, nodes, len),
                rhs: lower(*r, nodes, len),
            },
            Mul(l, r) => DagNode {
                op: Op::Mul,
                lhs: lower(*l, nodes, len),
                rhs: lower(*r, nodes, len),
            },
        };
        for (idx, existing) in nodes[..*len].iter().enumerate() {
            if *existing == node {
                return DagVal::Node(idx as u8);
            }
        }
        let idx = *len;
        nodes[idx] = node;
        *len = idx + 1;
        DagVal::Node(idx as u8)
    }

    lower(expr, &mut nodes, &mut len);

    let mut last_use = [0usize; MAX_OPS];
    for (i, node) in nodes[..len].iter().enumerate() {
        if let DagVal::Node(j) = node.lhs {
            last_use[j as usize] = i;
        }
        if let DagVal::Node(j) = node.rhs {
            last_use[j as usize] = i;
        }
    }

    let mut insts = [Inst {
        op: Op::Add,
        dst: 0,
        lhs: SlotVal::A,
        rhs: SlotVal::A,
    }; MAX_OPS];
    let mut val_slot = [0u8; MAX_OPS];
    let mut in_use = 0u32;
    let mut max_slots = 0usize;

    let map_val = |v: DagVal, val_slot: &[u8; MAX_OPS]| match v {
        DagVal::A => SlotVal::A,
        DagVal::B => SlotVal::B,
        DagVal::Const(bits) => SlotVal::Const(bits),
        DagVal::Node(j) => SlotVal::Slot(val_slot[j as usize]),
    };

    for i in 0..len {
        let node = nodes[i];
        let lhs = map_val(node.lhs, &val_slot);
        let rhs = map_val(node.rhs, &val_slot);
        let dst = if i + 1 == len {
            0
        } else {
            let l_dead = match node.lhs {
                DagVal::Node(j) if last_use[j as usize] == i => Some(val_slot[j as usize]),
                _ => None,
            };
            let r_dead = match node.rhs {
                DagVal::Node(j) if last_use[j as usize] == i => Some(val_slot[j as usize]),
                _ => None,
            };
            let slot = if l_dead == Some(0) || r_dead == Some(0) || (in_use & 1) == 0 {
                0
            } else if let Some(s) = l_dead.or(r_dead) {
                s
            } else {
                (!in_use).trailing_zeros() as u8
            };
            if let Some(s) = l_dead {
                in_use &= !(1u32 << s);
            }
            if let Some(s) = r_dead {
                in_use &= !(1u32 << s);
            }
            in_use |= 1u32 << slot;
            val_slot[i] = slot;
            max_slots = max_slots.max((slot as usize) + 1);
            slot
        };
        insts[i] = Inst {
            op: node.op,
            dst,
            lhs,
            rhs,
        };
    }

    let scratch_rows = max_slots.saturating_sub(1);
    debug_assert!(scratch_rows <= MAX_SCRATCH);
    Plan {
        insts,
        len,
        scratch_rows,
    }
}

#[derive(Clone, Copy)]
enum ValRef<'a, T: ?Sized> {
    Vec(&'a T),
    Scalar(f32),
}

macro_rules! for_bin_op {
    ($op:expr, |$lhs:ident, $rhs:ident| $body:expr) => {
        match $op {
            Op::Add => {
                let $lhs = |x: f32, y: f32| x + y;
                let _ = $lhs;
                $body
            }
            Op::Sub => {
                let $lhs = |x: f32, y: f32| x - y;
                let _ = $lhs;
                $body
            }
            Op::Mul => {
                let $lhs = |x: f32, y: f32| x * y;
                let _ = $lhs;
                $body
            }
            Op::Neg => unreachable!(),
        }
    };
}

#[inline(always)]
fn eval_tile_bin_disjoint(
    op: Op,
    dst: &mut [f32; TILE],
    lhs: ValRef<'_, [f32; TILE]>,
    rhs: ValRef<'_, [f32; TILE]>,
) {
    match (lhs, rhs) {
        (ValRef::Vec(l), ValRef::Vec(r)) => match op {
            Op::Add => {
                for k in 0..TILE {
                    dst[k] = l[k] + r[k];
                }
            }
            Op::Sub => {
                for k in 0..TILE {
                    dst[k] = l[k] - r[k];
                }
            }
            Op::Mul => {
                for k in 0..TILE {
                    dst[k] = l[k] * r[k];
                }
            }
            Op::Neg => unreachable!(),
        },
        (ValRef::Vec(l), ValRef::Scalar(r)) => match op {
            Op::Add => {
                for k in 0..TILE {
                    dst[k] = l[k] + r;
                }
            }
            Op::Sub => {
                for k in 0..TILE {
                    dst[k] = l[k] - r;
                }
            }
            Op::Mul => {
                for k in 0..TILE {
                    dst[k] = l[k] * r;
                }
            }
            Op::Neg => unreachable!(),
        },
        (ValRef::Scalar(l), ValRef::Vec(r)) => match op {
            Op::Add => {
                for k in 0..TILE {
                    dst[k] = l + r[k];
                }
            }
            Op::Sub => {
                for k in 0..TILE {
                    dst[k] = l - r[k];
                }
            }
            Op::Mul => {
                for k in 0..TILE {
                    dst[k] = l * r[k];
                }
            }
            Op::Neg => unreachable!(),
        },
        (ValRef::Scalar(l), ValRef::Scalar(r)) => {
            let v = match op {
                Op::Add => l + r,
                Op::Sub => l - r,
                Op::Mul => l * r,
                Op::Neg => unreachable!(),
            };
            dst.fill(v);
        }
    }
}

#[inline(always)]
fn eval_tile_bin_self_l(op: Op, dst: &mut [f32; TILE], rhs: ValRef<'_, [f32; TILE]>) {
    match rhs {
        ValRef::Vec(r) => match op {
            Op::Add => {
                for k in 0..TILE {
                    dst[k] += r[k];
                }
            }
            Op::Sub => {
                for k in 0..TILE {
                    dst[k] -= r[k];
                }
            }
            Op::Mul => {
                for k in 0..TILE {
                    dst[k] *= r[k];
                }
            }
            Op::Neg => unreachable!(),
        },
        ValRef::Scalar(r) => match op {
            Op::Add => {
                for k in 0..TILE {
                    dst[k] += r;
                }
            }
            Op::Sub => {
                for k in 0..TILE {
                    dst[k] -= r;
                }
            }
            Op::Mul => {
                for k in 0..TILE {
                    dst[k] *= r;
                }
            }
            Op::Neg => unreachable!(),
        },
    }
}

#[inline(always)]
fn eval_tile_bin_self_r(op: Op, dst: &mut [f32; TILE], lhs: ValRef<'_, [f32; TILE]>) {
    match lhs {
        ValRef::Vec(l) => match op {
            Op::Add => {
                for k in 0..TILE {
                    dst[k] = l[k] + dst[k];
                }
            }
            Op::Sub => {
                for k in 0..TILE {
                    dst[k] = l[k] - dst[k];
                }
            }
            Op::Mul => {
                for k in 0..TILE {
                    dst[k] = l[k] * dst[k];
                }
            }
            Op::Neg => unreachable!(),
        },
        ValRef::Scalar(l) => match op {
            Op::Add => {
                for k in 0..TILE {
                    dst[k] = l + dst[k];
                }
            }
            Op::Sub => {
                for k in 0..TILE {
                    dst[k] = l - dst[k];
                }
            }
            Op::Mul => {
                for k in 0..TILE {
                    dst[k] = l * dst[k];
                }
            }
            Op::Neg => unreachable!(),
        },
    }
}

#[inline(always)]
fn eval_tile_bin_self_both(op: Op, dst: &mut [f32; TILE]) {
    match op {
        Op::Add => {
            for k in 0..TILE {
                dst[k] += dst[k];
            }
        }
        Op::Sub => {
            for k in 0..TILE {
                dst[k] -= dst[k];
            }
        }
        Op::Mul => {
            for k in 0..TILE {
                dst[k] *= dst[k];
            }
        }
        Op::Neg => unreachable!(),
    }
}

#[inline(always)]
fn resolve_out_other<'a>(
    v: SlotVal,
    x: &'a [f32; TILE],
    y: &'a [f32; TILE],
    rows: &'a [[f32; TILE]],
) -> ValRef<'a, [f32; TILE]> {
    match v {
        SlotVal::A => ValRef::Vec(x),
        SlotVal::B => ValRef::Vec(y),
        SlotVal::Const(bits) => ValRef::Scalar(f32::from_bits(bits)),
        SlotVal::Slot(0) => unreachable!(),
        SlotVal::Slot(s) => ValRef::Vec(&rows[s as usize - 1]),
    }
}

#[inline(always)]
fn resolve_row_other<'a>(
    v: SlotVal,
    dst: u8,
    x: &'a [f32; TILE],
    y: &'a [f32; TILE],
    out: &'a [f32; TILE],
    before: &'a [[f32; TILE]],
    after: &'a [[f32; TILE]],
) -> ValRef<'a, [f32; TILE]> {
    match v {
        SlotVal::A => ValRef::Vec(x),
        SlotVal::B => ValRef::Vec(y),
        SlotVal::Const(bits) => ValRef::Scalar(f32::from_bits(bits)),
        SlotVal::Slot(0) => ValRef::Vec(out),
        SlotVal::Slot(s) if s < dst => ValRef::Vec(&before[s as usize - 1]),
        SlotVal::Slot(s) => ValRef::Vec(&after[(s - dst - 1) as usize]),
    }
}

#[inline(always)]
fn eval_inst_tile(
    inst: Inst,
    x: &[f32; TILE],
    y: &[f32; TILE],
    out: &mut [f32; TILE],
    rows: &mut [[f32; TILE]],
) {
    let dst = inst.dst;
    let l_is_dst = matches!(inst.lhs, SlotVal::Slot(s) if s == dst);
    let r_is_dst = matches!(inst.rhs, SlotVal::Slot(s) if s == dst);
    if dst == 0 {
        if inst.op == Op::Neg {
            if l_is_dst {
                for v in out.iter_mut() {
                    *v = -*v;
                }
            } else {
                match resolve_out_other(inst.lhs, x, y, rows) {
                    ValRef::Vec(src) => {
                        for k in 0..TILE {
                            out[k] = -src[k];
                        }
                    }
                    ValRef::Scalar(c) => out.fill(-c),
                }
            }
        } else if l_is_dst && r_is_dst {
            eval_tile_bin_self_both(inst.op, out);
        } else if l_is_dst {
            let r = resolve_out_other(inst.rhs, x, y, rows);
            eval_tile_bin_self_l(inst.op, out, r);
        } else if r_is_dst {
            let l = resolve_out_other(inst.lhs, x, y, rows);
            eval_tile_bin_self_r(inst.op, out, l);
        } else {
            let l = resolve_out_other(inst.lhs, x, y, rows);
            let r = resolve_out_other(inst.rhs, x, y, rows);
            eval_tile_bin_disjoint(inst.op, out, l, r);
        }
    } else {
        let idx = dst as usize - 1;
        let (before, mid) = rows.split_at_mut(idx);
        let (target, after) = mid.split_first_mut().unwrap();
        if inst.op == Op::Neg {
            if l_is_dst {
                for v in target.iter_mut() {
                    *v = -*v;
                }
            } else {
                match resolve_row_other(inst.lhs, dst, x, y, out, before, after) {
                    ValRef::Vec(src) => {
                        for k in 0..TILE {
                            target[k] = -src[k];
                        }
                    }
                    ValRef::Scalar(c) => target.fill(-c),
                }
            }
        } else if l_is_dst && r_is_dst {
            eval_tile_bin_self_both(inst.op, target);
        } else if l_is_dst {
            let r = resolve_row_other(inst.rhs, dst, x, y, out, before, after);
            eval_tile_bin_self_l(inst.op, target, r);
        } else if r_is_dst {
            let l = resolve_row_other(inst.lhs, dst, x, y, out, before, after);
            eval_tile_bin_self_r(inst.op, target, l);
        } else {
            let l = resolve_row_other(inst.lhs, dst, x, y, out, before, after);
            let r = resolve_row_other(inst.rhs, dst, x, y, out, before, after);
            eval_tile_bin_disjoint(inst.op, target, l, r);
        }
    }
}

fn resolve_slice<'a>(
    v: SlotVal,
    dst: u8,
    n: usize,
    x: &'a [f32],
    y: &'a [f32],
    out_s: &'a [f32],
    before: &'a [[f32; TILE]],
    after: &'a [[f32; TILE]],
) -> ValRef<'a, [f32]> {
    match v {
        SlotVal::A => ValRef::Vec(x),
        SlotVal::B => ValRef::Vec(y),
        SlotVal::Const(bits) => ValRef::Scalar(f32::from_bits(bits)),
        SlotVal::Slot(0) => ValRef::Vec(out_s),
        SlotVal::Slot(s) if dst == 0 => ValRef::Vec(&after[s as usize - 1][..n]),
        SlotVal::Slot(s) if s < dst => ValRef::Vec(&before[s as usize - 1][..n]),
        SlotVal::Slot(s) => ValRef::Vec(&after[(s - dst - 1) as usize][..n]),
    }
}

fn eval_inst_slice(inst: Inst, x: &[f32], y: &[f32], out: &mut [f32], rows: &mut [[f32; TILE]]) {
    let n = out.len();
    let dst = inst.dst;
    let l_is_dst = matches!(inst.lhs, SlotVal::Slot(s) if s == dst);
    let r_is_dst = matches!(inst.rhs, SlotVal::Slot(s) if s == dst);
    let exec_slice =
        |target: &mut [f32], before: &[[f32; TILE]], after: &[[f32; TILE]], out_ro: &[f32]| {
            if inst.op == Op::Neg {
                if l_is_dst {
                    for v in target.iter_mut() {
                        *v = -*v;
                    }
                } else {
                    match resolve_slice(inst.lhs, dst, n, x, y, out_ro, before, after) {
                        ValRef::Vec(src) => {
                            for (d, &s) in target.iter_mut().zip(src) {
                                *d = -s;
                            }
                        }
                        ValRef::Scalar(c) => target.fill(-c),
                    }
                }
                return;
            }
            if l_is_dst && r_is_dst {
                for_bin_op!(inst.op, |f, _r| {
                    for v in target.iter_mut() {
                        *v = f(*v, *v);
                    }
                });
            } else if l_is_dst {
                let r = resolve_slice(inst.rhs, dst, n, x, y, out_ro, before, after);
                for_bin_op!(inst.op, |f, _r| match r {
                    ValRef::Vec(rv) => {
                        for (v, &y) in target.iter_mut().zip(rv) {
                            *v = f(*v, y);
                        }
                    }
                    ValRef::Scalar(c) => {
                        for v in target.iter_mut() {
                            *v = f(*v, c);
                        }
                    }
                });
            } else if r_is_dst {
                let l = resolve_slice(inst.lhs, dst, n, x, y, out_ro, before, after);
                for_bin_op!(inst.op, |f, _r| match l {
                    ValRef::Vec(lv) => {
                        for (v, &x) in target.iter_mut().zip(lv) {
                            *v = f(x, *v);
                        }
                    }
                    ValRef::Scalar(c) => {
                        for v in target.iter_mut() {
                            *v = f(c, *v);
                        }
                    }
                });
            } else {
                let l = resolve_slice(inst.lhs, dst, n, x, y, out_ro, before, after);
                let r = resolve_slice(inst.rhs, dst, n, x, y, out_ro, before, after);
                for_bin_op!(inst.op, |f, _r| match (l, r) {
                    (ValRef::Vec(lv), ValRef::Vec(rv)) => {
                        for ((v, &u), &w) in target.iter_mut().zip(lv).zip(rv) {
                            *v = f(u, w);
                        }
                    }
                    (ValRef::Vec(lv), ValRef::Scalar(c)) => {
                        for (v, &u) in target.iter_mut().zip(lv) {
                            *v = f(u, c);
                        }
                    }
                    (ValRef::Scalar(c), ValRef::Vec(rv)) => {
                        for (v, &w) in target.iter_mut().zip(rv) {
                            *v = f(c, w);
                        }
                    }
                    (ValRef::Scalar(u), ValRef::Scalar(w)) => target.fill(f(u, w)),
                });
            }
        };
    if dst == 0 {
        let empty: [[f32; TILE]; 0] = [];
        exec_slice(out, &empty, rows, &[]);
    } else {
        let idx = dst as usize - 1;
        let (before, mid) = rows.split_at_mut(idx);
        let (target, after) = mid.split_first_mut().unwrap();
        exec_slice(&mut target[..n], before, after, out);
    }
}

fn tiled_with<const S: usize>(plan: &Plan, a: &[f32], b: &[f32], dst: &mut [f32]) {
    let mut rows = [[0.0f32; TILE]; S];
    let insts = &plan.insts[..plan.len];
    let mut xa = a.chunks_exact(TILE);
    let mut yb = b.chunks_exact(TILE);
    let mut zout = dst.chunks_exact_mut(TILE);
    for ((x, y), out) in (&mut xa).zip(&mut yb).zip(&mut zout) {
        let x: &[f32; TILE] = x.try_into().unwrap();
        let y: &[f32; TILE] = y.try_into().unwrap();
        let out: &mut [f32; TILE] = out.try_into().unwrap();
        for &inst in insts {
            eval_inst_tile(inst, x, y, out, &mut rows);
        }
    }
    let out_rem = zout.into_remainder();
    if !out_rem.is_empty() {
        let x_rem = xa.remainder();
        let y_rem = yb.remainder();
        for &inst in insts {
            eval_inst_slice(inst, x_rem, y_rem, out_rem, &mut rows);
        }
    }
}

fn tiled(expr: Expr<'_>, a: &[f32], b: &[f32], dst: &mut [f32]) {
    let plan = schedule(expr);
    match plan.scratch_rows {
        0 => tiled_with::<0>(&plan, a, b, dst),
        1 => tiled_with::<1>(&plan, a, b, dst),
        2..=4 => tiled_with::<4>(&plan, a, b, dst),
        5..=8 => tiled_with::<8>(&plan, a, b, dst),
        _ => tiled_with::<MAX_SCRATCH>(&plan, a, b, dst),
    }
}

fn cpu(expr: Expr<'_>, a: &[f32], b: &[f32], dst: &mut [f32]) {
    fn map1(src: &[f32], dst: &mut [f32], f: impl Fn(f32) -> f32) {
        for (&x, out) in src.iter().zip(dst) {
            *out = f(x);
        }
    }
    fn map(a: &[f32], b: &[f32], dst: &mut [f32], f: impl Fn(f32, f32) -> f32) {
        for ((&x, &y), out) in a.iter().zip(b).zip(dst) {
            *out = f(x, y);
        }
    }
    match expr {
        A => dst.copy_from_slice(a),
        B => dst.copy_from_slice(b),
        Const(v) => dst.fill(v),
        Neg(A) => map1(a, dst, |x| -x),
        Neg(B) => map1(b, dst, |x| -x),
        Neg(Const(v)) => dst.fill(-v),
        Add(A, B) => map(a, b, dst, |x, y| x + y),
        Sub(A, B) => map(a, b, dst, |x, y| x - y),
        Mul(A, B) => map(a, b, dst, |x, y| x * y),
        _ if a.len() < 16 => map(a, b, dst, |x, y| expr.eval(x, y)),
        _ => tiled(expr, a, b, dst),
    }
}

/// Device bytes count only the three payload buffers. Queue, pipeline, driver,
/// and allocator overhead are deliberately excluded.
#[derive(Clone, Copy, Debug, Default)]
pub struct Config {
    /// Permit Auto to choose a GPU that may flush subnormal values to zero.
    /// Explicit Metal already opts into device arithmetic.
    pub allow_flush_to_zero: bool,
    pub max_device_bytes: Option<usize>,
    pub workgroup: Option<usize>,
}

/// Run on a scoped worker. Output remains exclusively borrowed until scope exit.
pub fn dispatch_async<'scope, 'env>(
    scope: &'scope ::std::thread::Scope<'scope, 'env>,
    target: Target,
    expr: Expr<'scope>,
    a: &'scope [f32],
    b: &'scope [f32],
    dst: &'scope mut [f32],
) -> ::std::thread::ScopedJoinHandle<'scope, Result<Target, Error>> {
    scope.spawn(move || dispatch(target, expr, a, b, dst))
}

/// Synchronous. Explicit Metal never falls back. Empty operations use Cpu.
pub fn dispatch(
    target: Target,
    expr: Expr<'_>,
    a: &[f32],
    b: &[f32],
    dst: &mut [f32],
) -> Result<Target, Error> {
    dispatch_with(Config::default(), target, expr, a, b, dst)
}

pub fn dispatch_with(
    config: Config,
    target: Target,
    expr: Expr<'_>,
    a: &[f32],
    b: &[f32],
    dst: &mut [f32],
) -> Result<Target, Error> {
    if a.len() != b.len() || a.len() != dst.len() {
        return Err(Error::Length);
    }
    let ops = expr.validate(&mut 63)?;
    // M1 Max measurements: ~0.08 ns per tiled CPU op, ~1 ms setup
    // and ~1.6 ns per lane on Metal. Count shared subexpressions once.
    let prefer_device = || {
        if ops <= 20 {
            return false;
        }
        let unique = schedule(expr).len;
        let work = unique.saturating_mul(a.len());
        let cost = 12_000_000usize.saturating_add(a.len().saturating_mul(20));
        work > cost
    };
    if !a.is_empty()
        && (target == Target::Metal
            || target == Target::Auto && config.allow_flush_to_zero && prefer_device())
    {
        let result = if a
            .len()
            .checked_mul(12)
            .is_none_or(|bytes| bytes > config.max_device_bytes.unwrap_or(usize::MAX))
            || config.workgroup == Some(0)
        {
            Err(Error::Capacity)
        } else {
            #[cfg(all(target_os = "macos", not(rum_safe)))]
            {
                metal::run(config.workgroup, expr, a, b, dst)
            }
            #[cfg(not(all(target_os = "macos", not(rum_safe))))]
            {
                Err(Error::Unavailable)
            }
        };
        match result {
            Ok(()) => return Ok(Target::Metal),
            Err(e) if target == Target::Metal => return Err(e),
            _ => {}
        }
    }
    cpu(expr, a, b, dst);
    Ok(Target::Cpu)
}

#[cfg(all(target_os = "macos", not(rum_safe)))]
#[allow(unsafe_code)]
pub(super) mod metal {
    use super::{Error, Expr};
    use ::std::ffi::{c_char, c_void, CString};
    use ::std::ptr::{copy_nonoverlapping, null_mut};
    use ::std::sync::Mutex;
    type Id = *mut c_void;
    const MAX_CACHE_ENTRIES: usize = 64;
    #[link(name = "Metal", kind = "framework")]
    extern "C" {
        fn MTLCreateSystemDefaultDevice() -> Id;
    }
    #[link(name = "Foundation", kind = "framework")]
    extern "C" {}
    #[link(name = "objc")]
    extern "C" {
        fn objc_getClass(name: *const c_char) -> Id;
        fn sel_registerName(name: *const c_char) -> Id;
        fn objc_msgSend();
        fn objc_autoreleasePoolPush() -> Id;
        fn objc_autoreleasePoolPop(token: Id);
    }
    // objc_msgSend must use each selector's exact non-variadic ABI.
    macro_rules! send {
        ($id:expr, $sel:literal, $ret:ty $(, $arg:expr => $ty:ty)*) => {{
            let call=::std::mem::transmute::<unsafe extern "C" fn(),unsafe extern "C" fn(Id,Id,$($ty),*)->$ret>(objc_msgSend);
            call($id,sel_registerName(::std::concat!($sel,"\0").as_ptr().cast()),$($arg),*)
        }}
    }
    struct Pool(Id);
    impl Drop for Pool {
        fn drop(&mut self) {
            unsafe { objc_autoreleasePoolPop(self.0) }
        }
    }
    struct Owned(Id);
    impl Drop for Owned {
        fn drop(&mut self) {
            unsafe {
                send!(self.0, "release", ());
            }
        }
    }
    fn check(id: Id, error: Error) -> Result<Id, Error> {
        if id.is_null() {
            Err(error)
        } else {
            Ok(id)
        }
    }
    struct Pipeline {
        state: Owned,
        exec_width: usize,
        max_tg: usize,
    }
    struct Cache {
        dev: Owned,
        queue: Owned,
        // Bounded LRU cache keyed by exact MSL source string.
        pipelines: Vec<(String, Pipeline)>,
        #[cfg(test)]
        hits: usize,
        #[cfg(test)]
        misses: usize,
    }
    // Metal documents MTLDevice, MTLCommandQueue, and immutable
    // MTLComputePipelineState objects as safe to share across threads.
    unsafe impl Send for Cache {}
    static CACHE: Mutex<Option<Cache>> = Mutex::new(None);

    #[cfg(test)]
    pub(crate) fn cache_stats() -> (usize, usize, usize) {
        let guard = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        match guard.as_ref() {
            Some(c) => (c.pipelines.len(), c.hits, c.misses),
            None => (0, 0, 0),
        }
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Size(usize, usize, usize);

    unsafe fn retain_owned(id: Id) -> Owned {
        unsafe { Owned(send!(id, "retain", Id)) }
    }

    unsafe fn compile_pipeline(dev: Id, source: &str) -> Result<Pipeline, Error> {
        use Error::*;
        let csrc = CString::new(source).map_err(|_| Compile)?;
        unsafe {
            let string = objc_getClass(c"NSString".as_ptr());
            let src = check(
                send!(string,"stringWithUTF8String:",Id,csrc.as_ptr()=>*const c_char),
                Compile,
            )?;
            let name = check(
                send!(string,"stringWithUTF8String:",Id,c"rum".as_ptr()=>*const c_char),
                Compile,
            )?;
            let opts = Owned(check(
                send!(objc_getClass(c"MTLCompileOptions".as_ptr()), "new", Id),
                Compile,
            )?);
            send!(opts.0,"setFastMathEnabled:",(),0=>i8);
            let lib = Owned(check(
                send!(dev,"newLibraryWithSource:options:error:",Id,src=>Id,opts.0=>Id,null_mut()=>*mut Id),
                Compile,
            )?);
            let fun = Owned(check(
                send!(lib.0,"newFunctionWithName:",Id,name=>Id),
                Compile,
            )?);
            let state = Owned(check(
                send!(dev,"newComputePipelineStateWithFunction:error:",Id,fun.0=>Id,null_mut()=>*mut Id),
                Compile,
            )?);
            let exec_width = send!(state.0, "threadExecutionWidth", usize);
            let max_tg = send!(state.0, "maxTotalThreadsPerThreadgroup", usize);
            Ok(Pipeline {
                state,
                exec_width,
                max_tg,
            })
        }
    }

    unsafe fn acquire(
        bytes: usize,
        source: &str,
    ) -> Result<(Owned, Owned, Owned, usize, usize), Error> {
        use Error::*;
        let mut guard = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        unsafe {
            if guard.is_none() {
                let dev = Owned(check(MTLCreateSystemDefaultDevice(), Unavailable)?);
                let queue = Owned(check(send!(dev.0, "newCommandQueue", Id), Execution)?);
                *guard = Some(Cache {
                    dev,
                    queue,
                    pipelines: Vec::new(),
                    #[cfg(test)]
                    hits: 0,
                    #[cfg(test)]
                    misses: 0,
                });
            }
            let cache = guard.as_mut().unwrap();
            let limit = send!(cache.dev.0, "maxBufferLength", usize);
            let free = send!(cache.dev.0, "recommendedMaxWorkingSetSize", u64)
                .saturating_sub(send!(cache.dev.0, "currentAllocatedSize", usize) as u64);
            if bytes > limit || bytes.saturating_mul(3) as u64 > free {
                return Err(Capacity);
            }
            let pos = cache.pipelines.iter().position(|(k, _)| k == source);
            let (state, exec_width, max_tg) = if let Some(idx) = pos {
                let entry = cache.pipelines.remove(idx);
                let dev_pair = (
                    retain_owned(entry.1.state.0),
                    entry.1.exec_width,
                    entry.1.max_tg,
                );
                cache.pipelines.push(entry);
                #[cfg(test)]
                {
                    cache.hits += 1;
                }
                dev_pair
            } else {
                let compiled = compile_pipeline(cache.dev.0, source)?;
                let pair = (
                    retain_owned(compiled.state.0),
                    compiled.exec_width,
                    compiled.max_tg,
                );
                if cache.pipelines.len() >= MAX_CACHE_ENTRIES {
                    // Evicting drops only the cache's reference; in-flight callers
                    // hold their own retained Owned handle.
                    cache.pipelines.remove(0);
                }
                cache.pipelines.push((source.to_owned(), compiled));
                #[cfg(test)]
                {
                    cache.misses += 1;
                }
                pair
            };
            let dev = retain_owned(cache.dev.0);
            let queue = retain_owned(cache.queue.0);
            Ok((dev, queue, state, exec_width, max_tg))
        }
    }

    pub(super) fn run(
        workgroup: Option<usize>,
        expr: Expr<'_>,
        a: &[f32],
        b: &[f32],
        dst: &mut [f32],
    ) -> Result<(), Error> {
        use Error::*;
        let n = u32::try_from(a.len()).map_err(|_| Capacity)?;
        let bytes = ::std::mem::size_of_val(a);
        let source = ::std::format!(
            r#"
#include <metal_stdlib>
#pragma clang fp contract(off)
using namespace metal;
kernel void rum(device const float* a [[buffer(0)]],
                device const float* b [[buffer(1)]],
                device float* out [[buffer(2)]],
                constant uint& n [[buffer(3)]],
                uint i [[thread_position_in_grid]]) {{
    if(i<n) out[i]={};
}}"#,
            expr.emit()
        );

        // Cached handles are retained before releasing the mutex, so all
        // objects outlive completion even if evicted concurrently. The three
        // buffers are distinct, each with exactly n floats. Only write dst
        // after waitUntilCompleted succeeds with status == 4 (Completed).
        unsafe {
            let _pool = Pool(objc_autoreleasePoolPush());
            let (dev, queue, pipeline, exec_width, max_tg) = acquire(bytes, &source)?;
            let width = workgroup.unwrap_or(exec_width);
            if width == 0 || width > max_tg {
                return Err(Capacity);
            }
            let cmd = check(send!(queue.0, "commandBuffer", Id), Execution)?;
            let input = |x: &[f32]| {
                check(send!(dev.0,"newBufferWithBytes:length:options:",Id,x.as_ptr()=>*const f32,bytes=>usize,0=>usize),Capacity).map(Owned)
            };
            let left = input(a)?;
            let right = input(b)?;
            let output = Owned(check(
                send!(dev.0,"newBufferWithLength:options:",Id,bytes=>usize,0=>usize),
                Capacity,
            )?);
            let enc = check(send!(cmd, "computeCommandEncoder", Id), Execution)?;
            send!(enc,"setComputePipelineState:",(),pipeline.0=>Id);
            for (i, buffer) in [left.0, right.0, output.0].into_iter().enumerate() {
                send!(enc,"setBuffer:offset:atIndex:",(),buffer=>Id,0=>usize,i=>usize);
            }
            send!(enc,"setBytes:length:atIndex:",(),&n=>*const u32,4=>usize,3=>usize);
            send!(enc,"dispatchThreadgroups:threadsPerThreadgroup:",(),Size(a.len().div_ceil(width),1,1)=>Size,Size(width,1,1)=>Size);
            send!(enc, "endEncoding", ());
            send!(cmd, "commit", ());
            send!(cmd, "waitUntilCompleted", ());
            if send!(cmd, "status", usize) != 4 {
                return Err(Execution);
            }
            let data = check(send!(output.0, "contents", Id), Execution)?;
            copy_nonoverlapping(data.cast::<f32>(), dst.as_mut_ptr(), dst.len());
        }
        Ok(())
    }
}
