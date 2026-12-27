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

#[allow(dead_code)]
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
    fn emit_into(self, out: &mut String) {
        use ::std::fmt::Write as _;
        match self {
            A => out.push_str("a[i]"),
            B => out.push_str("b[i]"),
            Const(v) => {
                let _ = write!(out, "as_type<float>(0x{:08x}u)", v.to_bits());
            }
            Neg(x) => {
                out.push_str("as_type<float>(as_type<uint>(");
                x.emit_into(out);
                out.push_str(")^0x80000000u)");
            }
            Add(l, r) | Sub(l, r) | Mul(l, r) => {
                out.push('(');
                l.emit_into(out);
                out.push(match self {
                    Add(..) => '+',
                    Sub(..) => '-',
                    _ => '*',
                });
                r.emit_into(out);
                out.push(')');
            }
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
// Measured winner among 64/128/256/512 on Apple M1 Max (benchmarks/compute02.rs):
// avoids LLVM full-unroll code bloat while keeping 0-4 scratch rows (<= 8 KiB)
// hot in L1 and cutting outer tile-dispatch overhead in half vs TILE=256.
const TILE: usize = 512;
// Compact scratch row width for short slices (n <= 64) to avoid zeroing
// unused TILE-lane rows when no full TILE chunk executes.
const SMALL_TILE: usize = 64;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Op {
    Neg,
    Add,
    Sub,
    Mul,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum InstKind {
    Single(Op),
    /// `op2(op1(a, b), c)`
    FusedL(Op, Op),
    /// `op2(c, op1(a, b))`
    FusedR(Op, Op),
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
struct FusedDagNode {
    kind: InstKind,
    a: DagVal,
    b: DagVal,
    c: DagVal,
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
    kind: InstKind,
    dst: u8,
    a: SlotVal,
    b: SlotVal,
    c: SlotVal,
}

struct Plan {
    insts: [Inst; MAX_OPS],
    len: usize,
    // Number of scratch rows needed (excluding slot 0, which aliases `out`).
    scratch_rows: usize,
}

fn is_vec_dag(v: DagVal) -> bool {
    !matches!(v, DagVal::Const(_))
}

fn allocate_slots(ops: &[FusedDagNode]) -> Option<Plan> {
    let len = ops.len();
    let mut last_use = [0usize; MAX_OPS];
    for (i, node) in ops.iter().enumerate() {
        if let DagVal::Node(j) = node.a {
            last_use[j as usize] = i;
        }
        if node.kind != InstKind::Single(Op::Neg) {
            if let DagVal::Node(j) = node.b {
                last_use[j as usize] = i;
            }
        }
        if !matches!(node.kind, InstKind::Single(_)) {
            if let DagVal::Node(j) = node.c {
                last_use[j as usize] = i;
            }
        }
    }

    let mut insts = [Inst {
        kind: InstKind::Single(Op::Add),
        dst: 0,
        a: SlotVal::A,
        b: SlotVal::A,
        c: SlotVal::A,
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
        let node = ops[i];
        let a = map_val(node.a, &val_slot);
        let b = map_val(node.b, &val_slot);
        let c = map_val(node.c, &val_slot);
        let dst = if i + 1 == len {
            0
        } else {
            let dead = |v: DagVal, active: bool| -> Option<u8> {
                if !active {
                    return None;
                }
                match v {
                    DagVal::Node(j) if last_use[j as usize] == i => Some(val_slot[j as usize]),
                    _ => None,
                }
            };
            let d0 = dead(node.a, true);
            let d1 = dead(node.b, node.kind != InstKind::Single(Op::Neg));
            let d2 = dead(node.c, !matches!(node.kind, InstKind::Single(_)));
            let slot = if d0 == Some(0) || d1 == Some(0) || d2 == Some(0) || (in_use & 1) == 0 {
                0
            } else if let Some(s) = d0.or(d1).or(d2) {
                s
            } else {
                (!in_use).trailing_zeros() as u8
            };
            if let Some(s) = d0 {
                in_use &= !(1u32 << s);
            }
            if let Some(s) = d1 {
                in_use &= !(1u32 << s);
            }
            if let Some(s) = d2 {
                in_use &= !(1u32 << s);
            }
            in_use |= 1u32 << slot;
            val_slot[i] = slot;
            max_slots = max_slots.max((slot as usize) + 1);
            slot
        };
        insts[i] = Inst {
            kind: node.kind,
            dst,
            a,
            b,
            c,
        };
    }

    let scratch_rows = max_slots.saturating_sub(1);
    if scratch_rows > MAX_SCRATCH {
        return None;
    }
    Some(Plan {
        insts,
        len,
        scratch_rows,
    })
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

    // Count exact SSA uses so single-use binary producers can fuse into
    // their consumer without duplicating work or breaking IEEE-754 rounding.
    let mut uses = [0u8; MAX_OPS];
    for node in &nodes[..len] {
        if let DagVal::Node(j) = node.lhs {
            uses[j as usize] = uses[j as usize].saturating_add(1);
        }
        if node.op != Op::Neg {
            if let DagVal::Node(j) = node.rhs {
                uses[j as usize] = uses[j as usize].saturating_add(1);
            }
        }
    }
    if len > 0 {
        uses[len - 1] = uses[len - 1].saturating_add(1);
    }

    let mut raw_fused = [FusedDagNode {
        kind: InstKind::Single(Op::Add),
        a: DagVal::A,
        b: DagVal::A,
        c: DagVal::A,
    }; MAX_OPS];
    let mut absorbed = [false; MAX_OPS];
    let mut is_fused = [false; MAX_OPS];

    for i in 0..len {
        let node = nodes[i];
        let mut entry = FusedDagNode {
            kind: InstKind::Single(node.op),
            a: node.lhs,
            b: node.rhs,
            c: DagVal::A,
        };
        if node.op != Op::Neg {
            let can_fuse = |v: DagVal,
                            other: DagVal,
                            nodes: &[DagNode; MAX_OPS],
                            uses: &[u8; MAX_OPS],
                            is_fused: &[bool; MAX_OPS]|
             -> Option<usize> {
                if !is_vec_dag(other) {
                    return None;
                }
                if let DagVal::Node(j) = v {
                    let ji = j as usize;
                    let prod = nodes[ji];
                    if prod.op != Op::Neg
                        && uses[ji] == 1
                        && !is_fused[ji]
                        && is_vec_dag(prod.lhs)
                        && is_vec_dag(prod.rhs)
                    {
                        return Some(ji);
                    }
                }
                None
            };
            if let Some(ji) = can_fuse(node.lhs, node.rhs, &nodes, &uses, &is_fused) {
                let prod = nodes[ji];
                absorbed[ji] = true;
                is_fused[i] = true;
                entry = FusedDagNode {
                    kind: InstKind::FusedL(prod.op, node.op),
                    a: prod.lhs,
                    b: prod.rhs,
                    c: node.rhs,
                };
            } else if let Some(ji) = can_fuse(node.rhs, node.lhs, &nodes, &uses, &is_fused) {
                let prod = nodes[ji];
                absorbed[ji] = true;
                is_fused[i] = true;
                entry = FusedDagNode {
                    kind: InstKind::FusedR(prod.op, node.op),
                    a: prod.lhs,
                    b: prod.rhs,
                    c: node.lhs,
                };
            }
        }
        raw_fused[i] = entry;
    }

    let mut compact = [FusedDagNode {
        kind: InstKind::Single(Op::Add),
        a: DagVal::A,
        b: DagVal::A,
        c: DagVal::A,
    }; MAX_OPS];
    let mut remap = [0u8; MAX_OPS];
    let mut flen = 0usize;
    let remap_val = |v: DagVal, remap: &[u8; MAX_OPS]| match v {
        DagVal::Node(j) => DagVal::Node(remap[j as usize]),
        other => other,
    };
    for i in 0..len {
        if absorbed[i] {
            continue;
        }
        let mut entry = raw_fused[i];
        entry.a = remap_val(entry.a, &remap);
        entry.b = remap_val(entry.b, &remap);
        entry.c = remap_val(entry.c, &remap);
        remap[i] = flen as u8;
        compact[flen] = entry;
        flen += 1;
    }

    if let Some(plan) = allocate_slots(&compact[..flen]) {
        return plan;
    }

    // Fallback to unfused schedule if fusion ever exceeds MAX_SCRATCH.
    let mut unfused = [FusedDagNode {
        kind: InstKind::Single(Op::Add),
        a: DagVal::A,
        b: DagVal::A,
        c: DagVal::A,
    }; MAX_OPS];
    for i in 0..len {
        unfused[i] = FusedDagNode {
            kind: InstKind::Single(nodes[i].op),
            a: nodes[i].lhs,
            b: nodes[i].rhs,
            c: DagVal::A,
        };
    }
    allocate_slots(&unfused[..len]).expect("unfused schedule fits within MAX_SCRATCH")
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

#[inline(never)]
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

#[inline(never)]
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

#[inline(never)]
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

#[inline(never)]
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

#[inline]
fn resolve_tile<'a>(
    v: SlotVal,
    dst: u8,
    x: &'a [f32; TILE],
    y: &'a [f32; TILE],
    out_ro: Option<&'a [f32; TILE]>,
    before: &'a [[f32; TILE]],
    after: &'a [[f32; TILE]],
) -> ValRef<'a, [f32; TILE]> {
    match v {
        SlotVal::A => ValRef::Vec(x),
        SlotVal::B => ValRef::Vec(y),
        SlotVal::Const(bits) => ValRef::Scalar(f32::from_bits(bits)),
        SlotVal::Slot(0) => ValRef::Vec(out_ro.unwrap()),
        SlotVal::Slot(s) if dst == 0 => ValRef::Vec(&after[s as usize - 1]),
        SlotVal::Slot(s) if s < dst => ValRef::Vec(&before[s as usize - 1]),
        SlotVal::Slot(s) => ValRef::Vec(&after[(s - dst - 1) as usize]),
    }
}

macro_rules! for_fused_ops {
    ($op1:expr, $op2:expr, |$f1:ident, $f2:ident| $body:expr) => {
        match ($op1, $op2) {
            (Op::Add, Op::Add) => {
                let $f1 = |x: f32, y: f32| x + y;
                let $f2 = |x: f32, y: f32| x + y;
                $body
            }
            (Op::Add, Op::Sub) => {
                let $f1 = |x: f32, y: f32| x + y;
                let $f2 = |x: f32, y: f32| x - y;
                $body
            }
            (Op::Add, Op::Mul) => {
                let $f1 = |x: f32, y: f32| x + y;
                let $f2 = |x: f32, y: f32| x * y;
                $body
            }
            (Op::Sub, Op::Add) => {
                let $f1 = |x: f32, y: f32| x - y;
                let $f2 = |x: f32, y: f32| x + y;
                $body
            }
            (Op::Sub, Op::Sub) => {
                let $f1 = |x: f32, y: f32| x - y;
                let $f2 = |x: f32, y: f32| x - y;
                $body
            }
            (Op::Sub, Op::Mul) => {
                let $f1 = |x: f32, y: f32| x - y;
                let $f2 = |x: f32, y: f32| x * y;
                $body
            }
            (Op::Mul, Op::Add) => {
                let $f1 = |x: f32, y: f32| x * y;
                let $f2 = |x: f32, y: f32| x + y;
                $body
            }
            (Op::Mul, Op::Sub) => {
                let $f1 = |x: f32, y: f32| x * y;
                let $f2 = |x: f32, y: f32| x - y;
                $body
            }
            (Op::Mul, Op::Mul) => {
                let $f1 = |x: f32, y: f32| x * y;
                let $f2 = |x: f32, y: f32| x * y;
                $body
            }
            _ => unreachable!(),
        }
    };
}

#[inline]
fn resolve_tile_vec<'a>(
    v: SlotVal,
    dst: u8,
    x: &'a [f32; TILE],
    y: &'a [f32; TILE],
    out_ro: Option<&'a [f32; TILE]>,
    before: &'a [[f32; TILE]],
    after: &'a [[f32; TILE]],
    saved: &'a [f32; TILE],
) -> &'a [f32; TILE] {
    match v {
        SlotVal::A => x,
        SlotVal::B => y,
        SlotVal::Slot(s) if s == dst => saved,
        SlotVal::Slot(0) => out_ro.unwrap(),
        SlotVal::Slot(s) if dst == 0 => &after[s as usize - 1],
        SlotVal::Slot(s) if s < dst => &before[s as usize - 1],
        SlotVal::Slot(s) => &after[(s - dst - 1) as usize],
        SlotVal::Const(_) => unreachable!(),
    }
}

#[inline(never)]
fn eval_tile_fused_l_vvv(
    op1: Op,
    op2: Op,
    dst: &mut [f32; TILE],
    a: &[f32; TILE],
    b: &[f32; TILE],
    c: &[f32; TILE],
) {
    for_fused_ops!(op1, op2, |f1, f2| {
        for k in 0..TILE {
            dst[k] = f2(f1(a[k], b[k]), c[k]);
        }
    });
}

#[inline(never)]
fn eval_tile_fused_l_dvv(
    op1: Op,
    op2: Op,
    dst: &mut [f32; TILE],
    b: &[f32; TILE],
    c: &[f32; TILE],
) {
    for_fused_ops!(op1, op2, |f1, f2| {
        for k in 0..TILE {
            dst[k] = f2(f1(dst[k], b[k]), c[k]);
        }
    });
}

#[inline(never)]
fn eval_tile_fused_l_vdv(
    op1: Op,
    op2: Op,
    dst: &mut [f32; TILE],
    a: &[f32; TILE],
    c: &[f32; TILE],
) {
    for_fused_ops!(op1, op2, |f1, f2| {
        for k in 0..TILE {
            dst[k] = f2(f1(a[k], dst[k]), c[k]);
        }
    });
}

#[inline(never)]
fn eval_tile_fused_l_vvd(
    op1: Op,
    op2: Op,
    dst: &mut [f32; TILE],
    a: &[f32; TILE],
    b: &[f32; TILE],
) {
    for_fused_ops!(op1, op2, |f1, f2| {
        for k in 0..TILE {
            dst[k] = f2(f1(a[k], b[k]), dst[k]);
        }
    });
}

#[inline(never)]
fn eval_tile_fused_l_ddv(op1: Op, op2: Op, dst: &mut [f32; TILE], c: &[f32; TILE]) {
    for_fused_ops!(op1, op2, |f1, f2| {
        for k in 0..TILE {
            let x = dst[k];
            dst[k] = f2(f1(x, x), c[k]);
        }
    });
}

#[inline(never)]
fn eval_tile_fused_l_ddd(op1: Op, op2: Op, dst: &mut [f32; TILE]) {
    for_fused_ops!(op1, op2, |f1, f2| {
        for k in 0..TILE {
            let x = dst[k];
            dst[k] = f2(f1(x, x), x);
        }
    });
}

#[inline(never)]
fn eval_tile_fused_r_vvv(
    op1: Op,
    op2: Op,
    dst: &mut [f32; TILE],
    a: &[f32; TILE],
    b: &[f32; TILE],
    c: &[f32; TILE],
) {
    for_fused_ops!(op1, op2, |f1, f2| {
        for k in 0..TILE {
            dst[k] = f2(c[k], f1(a[k], b[k]));
        }
    });
}

#[inline(never)]
fn eval_tile_fused_r_dvv(
    op1: Op,
    op2: Op,
    dst: &mut [f32; TILE],
    b: &[f32; TILE],
    c: &[f32; TILE],
) {
    for_fused_ops!(op1, op2, |f1, f2| {
        for k in 0..TILE {
            dst[k] = f2(c[k], f1(dst[k], b[k]));
        }
    });
}

#[inline(never)]
fn eval_tile_fused_r_vdv(
    op1: Op,
    op2: Op,
    dst: &mut [f32; TILE],
    a: &[f32; TILE],
    c: &[f32; TILE],
) {
    for_fused_ops!(op1, op2, |f1, f2| {
        for k in 0..TILE {
            dst[k] = f2(c[k], f1(a[k], dst[k]));
        }
    });
}

#[inline(never)]
fn eval_tile_fused_r_vvd(
    op1: Op,
    op2: Op,
    dst: &mut [f32; TILE],
    a: &[f32; TILE],
    b: &[f32; TILE],
) {
    for_fused_ops!(op1, op2, |f1, f2| {
        for k in 0..TILE {
            dst[k] = f2(dst[k], f1(a[k], b[k]));
        }
    });
}

fn eval_inst_tile(
    inst: Inst,
    x: &[f32; TILE],
    y: &[f32; TILE],
    out: &mut [f32; TILE],
    rows: &mut [[f32; TILE]],
) {
    let dst = inst.dst;
    let a_is_dst = matches!(inst.a, SlotVal::Slot(s) if s == dst);
    let b_is_dst = matches!(inst.b, SlotVal::Slot(s) if s == dst);
    let (target, before, after, out_ro): (
        &mut [f32; TILE],
        &[[f32; TILE]],
        &[[f32; TILE]],
        Option<&[f32; TILE]>,
    ) = if dst == 0 {
        (out, &[], rows, None)
    } else {
        let idx = dst as usize - 1;
        let (before, mid) = rows.split_at_mut(idx);
        let (target, after) = mid.split_first_mut().unwrap();
        (target, before, after, Some(out))
    };

    match inst.kind {
        InstKind::Single(Op::Neg) => {
            if a_is_dst {
                for v in target.iter_mut() {
                    *v = -*v;
                }
            } else {
                match resolve_tile(inst.a, dst, x, y, out_ro, before, after) {
                    ValRef::Vec(src) => {
                        for k in 0..TILE {
                            target[k] = -src[k];
                        }
                    }
                    ValRef::Scalar(c) => target.fill(-c),
                }
            }
        }
        InstKind::Single(op) => {
            if a_is_dst && b_is_dst {
                eval_tile_bin_self_both(op, target);
            } else if a_is_dst {
                let r = resolve_tile(inst.b, dst, x, y, out_ro, before, after);
                eval_tile_bin_self_l(op, target, r);
            } else if b_is_dst {
                let l = resolve_tile(inst.a, dst, x, y, out_ro, before, after);
                eval_tile_bin_self_r(op, target, l);
            } else {
                let l = resolve_tile(inst.a, dst, x, y, out_ro, before, after);
                let r = resolve_tile(inst.b, dst, x, y, out_ro, before, after);
                eval_tile_bin_disjoint(op, target, l, r);
            }
        }
        InstKind::FusedL(op1, op2) => {
            let c_is_dst = matches!(inst.c, SlotVal::Slot(s) if s == dst);
            match (a_is_dst, b_is_dst, c_is_dst) {
                (false, false, false) => {
                    let av = resolve_tile_vec(inst.a, dst, x, y, out_ro, before, after, x);
                    let bv = resolve_tile_vec(inst.b, dst, x, y, out_ro, before, after, x);
                    let cv = resolve_tile_vec(inst.c, dst, x, y, out_ro, before, after, x);
                    eval_tile_fused_l_vvv(op1, op2, target, av, bv, cv);
                }
                (true, false, false) => {
                    let bv = resolve_tile_vec(inst.b, dst, x, y, out_ro, before, after, x);
                    let cv = resolve_tile_vec(inst.c, dst, x, y, out_ro, before, after, x);
                    eval_tile_fused_l_dvv(op1, op2, target, bv, cv);
                }
                (false, true, false) => {
                    let av = resolve_tile_vec(inst.a, dst, x, y, out_ro, before, after, x);
                    let cv = resolve_tile_vec(inst.c, dst, x, y, out_ro, before, after, x);
                    eval_tile_fused_l_vdv(op1, op2, target, av, cv);
                }
                (false, false, true) => {
                    let av = resolve_tile_vec(inst.a, dst, x, y, out_ro, before, after, x);
                    let bv = resolve_tile_vec(inst.b, dst, x, y, out_ro, before, after, x);
                    eval_tile_fused_l_vvd(op1, op2, target, av, bv);
                }
                (true, true, false) => {
                    let cv = resolve_tile_vec(inst.c, dst, x, y, out_ro, before, after, x);
                    eval_tile_fused_l_ddv(op1, op2, target, cv);
                }
                (true, true, true) => {
                    eval_tile_fused_l_ddd(op1, op2, target);
                }
                _ => {
                    let saved = *target;
                    let av = resolve_tile_vec(inst.a, dst, x, y, out_ro, before, after, &saved);
                    let bv = resolve_tile_vec(inst.b, dst, x, y, out_ro, before, after, &saved);
                    let cv = resolve_tile_vec(inst.c, dst, x, y, out_ro, before, after, &saved);
                    eval_tile_fused_l_vvv(op1, op2, target, av, bv, cv);
                }
            }
        }
        InstKind::FusedR(op1, op2) => {
            let c_is_dst = matches!(inst.c, SlotVal::Slot(s) if s == dst);
            match (a_is_dst, b_is_dst, c_is_dst) {
                (false, false, false) => {
                    let av = resolve_tile_vec(inst.a, dst, x, y, out_ro, before, after, x);
                    let bv = resolve_tile_vec(inst.b, dst, x, y, out_ro, before, after, x);
                    let cv = resolve_tile_vec(inst.c, dst, x, y, out_ro, before, after, x);
                    eval_tile_fused_r_vvv(op1, op2, target, av, bv, cv);
                }
                (true, false, false) => {
                    let bv = resolve_tile_vec(inst.b, dst, x, y, out_ro, before, after, x);
                    let cv = resolve_tile_vec(inst.c, dst, x, y, out_ro, before, after, x);
                    eval_tile_fused_r_dvv(op1, op2, target, bv, cv);
                }
                (false, true, false) => {
                    let av = resolve_tile_vec(inst.a, dst, x, y, out_ro, before, after, x);
                    let cv = resolve_tile_vec(inst.c, dst, x, y, out_ro, before, after, x);
                    eval_tile_fused_r_vdv(op1, op2, target, av, cv);
                }
                (false, false, true) => {
                    let av = resolve_tile_vec(inst.a, dst, x, y, out_ro, before, after, x);
                    let bv = resolve_tile_vec(inst.b, dst, x, y, out_ro, before, after, x);
                    eval_tile_fused_r_vvd(op1, op2, target, av, bv);
                }
                _ => {
                    let saved = *target;
                    let av = resolve_tile_vec(inst.a, dst, x, y, out_ro, before, after, &saved);
                    let bv = resolve_tile_vec(inst.b, dst, x, y, out_ro, before, after, &saved);
                    let cv = resolve_tile_vec(inst.c, dst, x, y, out_ro, before, after, &saved);
                    eval_tile_fused_r_vvv(op1, op2, target, av, bv, cv);
                }
            }
        }
    }
}

fn resolve_slice<'a, const N: usize>(
    v: SlotVal,
    dst: u8,
    n: usize,
    x: &'a [f32],
    y: &'a [f32],
    out_s: &'a [f32],
    before: &'a [[f32; N]],
    after: &'a [[f32; N]],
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

fn resolve_slice_vec<'a, const N: usize>(
    v: SlotVal,
    dst: u8,
    n: usize,
    x: &'a [f32],
    y: &'a [f32],
    out_s: &'a [f32],
    before: &'a [[f32; N]],
    after: &'a [[f32; N]],
    saved: &'a [f32],
) -> &'a [f32] {
    match v {
        SlotVal::A => x,
        SlotVal::B => y,
        SlotVal::Slot(s) if s == dst => saved,
        SlotVal::Slot(0) => out_s,
        SlotVal::Slot(s) if dst == 0 => &after[s as usize - 1][..n],
        SlotVal::Slot(s) if s < dst => &before[s as usize - 1][..n],
        SlotVal::Slot(s) => &after[(s - dst - 1) as usize][..n],
        SlotVal::Const(_) => unreachable!(),
    }
}

#[inline(never)]
fn eval_inst_slice<const N: usize>(
    inst: Inst,
    x: &[f32],
    y: &[f32],
    out: &mut [f32],
    rows: &mut [[f32; N]],
) {
    let n = out.len();
    let dst = inst.dst;
    let a_is_dst = matches!(inst.a, SlotVal::Slot(s) if s == dst);
    let b_is_dst = matches!(inst.b, SlotVal::Slot(s) if s == dst);
    let (target, before, after, out_ro): (&mut [f32], &[[f32; N]], &[[f32; N]], &[f32]) =
        if dst == 0 {
            (out, &[], rows, &[])
        } else {
            let idx = dst as usize - 1;
            let (before, mid) = rows.split_at_mut(idx);
            let (target, after) = mid.split_first_mut().unwrap();
            (&mut target[..n], before, after, out)
        };
    match inst.kind {
        InstKind::Single(Op::Neg) => {
            if a_is_dst {
                for v in target.iter_mut() {
                    *v = -*v;
                }
            } else {
                match resolve_slice(inst.a, dst, n, x, y, out_ro, before, after) {
                    ValRef::Vec(src) => {
                        for (d, &s) in target.iter_mut().zip(src) {
                            *d = -s;
                        }
                    }
                    ValRef::Scalar(c) => target.fill(-c),
                }
            }
        }
        InstKind::Single(op) => {
            if a_is_dst && b_is_dst {
                for_bin_op!(op, |f, _r| {
                    for v in target.iter_mut() {
                        *v = f(*v, *v);
                    }
                });
            } else if a_is_dst {
                let r = resolve_slice(inst.b, dst, n, x, y, out_ro, before, after);
                for_bin_op!(op, |f, _r| match r {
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
            } else if b_is_dst {
                let l = resolve_slice(inst.a, dst, n, x, y, out_ro, before, after);
                for_bin_op!(op, |f, _r| match l {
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
                let l = resolve_slice(inst.a, dst, n, x, y, out_ro, before, after);
                let r = resolve_slice(inst.b, dst, n, x, y, out_ro, before, after);
                for_bin_op!(op, |f, _r| match (l, r) {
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
        }
        InstKind::FusedL(op1, op2) => {
            let c_is_dst = matches!(inst.c, SlotVal::Slot(s) if s == dst);
            let mut saved = [0.0f32; N];
            if a_is_dst || b_is_dst || c_is_dst {
                saved[..n].copy_from_slice(target);
            }
            let s = &saved[..n];
            let av = resolve_slice_vec(inst.a, dst, n, x, y, out_ro, before, after, s);
            let bv = resolve_slice_vec(inst.b, dst, n, x, y, out_ro, before, after, s);
            let cv = resolve_slice_vec(inst.c, dst, n, x, y, out_ro, before, after, s);
            for_fused_ops!(op1, op2, |f1, f2| {
                for k in 0..n {
                    target[k] = f2(f1(av[k], bv[k]), cv[k]);
                }
            });
        }
        InstKind::FusedR(op1, op2) => {
            let c_is_dst = matches!(inst.c, SlotVal::Slot(s) if s == dst);
            let mut saved = [0.0f32; N];
            if a_is_dst || b_is_dst || c_is_dst {
                saved[..n].copy_from_slice(target);
            }
            let s = &saved[..n];
            let av = resolve_slice_vec(inst.a, dst, n, x, y, out_ro, before, after, s);
            let bv = resolve_slice_vec(inst.b, dst, n, x, y, out_ro, before, after, s);
            let cv = resolve_slice_vec(inst.c, dst, n, x, y, out_ro, before, after, s);
            for_fused_ops!(op1, op2, |f1, f2| {
                for k in 0..n {
                    target[k] = f2(cv[k], f1(av[k], bv[k]));
                }
            });
        }
    }
}

#[inline(never)]
fn exec_tiled(insts: &[Inst], a: &[f32], b: &[f32], dst: &mut [f32], rows: &mut [[f32; TILE]]) {
    let mut xa = a.chunks_exact(TILE);
    let mut yb = b.chunks_exact(TILE);
    let mut zout = dst.chunks_exact_mut(TILE);
    for ((x, y), out) in (&mut xa).zip(&mut yb).zip(&mut zout) {
        let x: &[f32; TILE] = x.try_into().unwrap();
        let y: &[f32; TILE] = y.try_into().unwrap();
        let out: &mut [f32; TILE] = out.try_into().unwrap();
        for &inst in insts {
            eval_inst_tile(inst, x, y, out, rows);
        }
    }
    let out_rem = zout.into_remainder();
    if !out_rem.is_empty() {
        let x_rem = xa.remainder();
        let y_rem = yb.remainder();
        for &inst in insts {
            eval_inst_slice(inst, x_rem, y_rem, out_rem, rows);
        }
    }
}

#[inline(never)]
fn exec_small(
    insts: &[Inst],
    a: &[f32],
    b: &[f32],
    dst: &mut [f32],
    rows: &mut [[f32; SMALL_TILE]],
) {
    for &inst in insts {
        eval_inst_slice(inst, a, b, dst, rows);
    }
}

#[inline(never)]
fn tiled_with<const S: usize>(plan: &Plan, a: &[f32], b: &[f32], dst: &mut [f32]) {
    let insts = &plan.insts[..plan.len];
    if a.len() <= SMALL_TILE {
        let mut rows = [[0.0f32; SMALL_TILE]; S];
        exec_small(insts, a, b, dst, &mut rows);
    } else {
        let mut rows = [[0.0f32; TILE]; S];
        exec_tiled(insts, a, b, dst, &mut rows);
    }
}

fn tiled_plan(plan: &Plan, a: &[f32], b: &[f32], dst: &mut [f32]) {
    match plan.scratch_rows {
        0 => tiled_with::<0>(plan, a, b, dst),
        1 => tiled_with::<1>(plan, a, b, dst),
        2..=4 => tiled_with::<4>(plan, a, b, dst),
        5..=8 => tiled_with::<8>(plan, a, b, dst),
        _ => tiled_with::<MAX_SCRATCH>(plan, a, b, dst),
    }
}

fn cpu(expr: Expr<'_>, plan: Option<Plan>, a: &[f32], b: &[f32], dst: &mut [f32]) {
    fn map1(src: &[f32], dst: &mut [f32], f: impl Fn(f32) -> f32) {
        let n = dst.len();
        let src = &src[..n];
        for i in 0..n {
            dst[i] = f(src[i]);
        }
    }
    fn map(a: &[f32], b: &[f32], dst: &mut [f32], f: impl Fn(f32, f32) -> f32) {
        let n = dst.len();
        let a = &a[..n];
        let b = &b[..n];
        for i in 0..n {
            dst[i] = f(a[i], b[i]);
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
        _ => {
            let plan = plan.unwrap_or_else(|| schedule(expr));
            tiled_plan(&plan, a, b, dst);
        }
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
    let mut cached_plan: Option<Plan> = None;
    let prefer_device = if target == Target::Auto && config.allow_flush_to_zero && ops > 20 {
        let plan = schedule(expr);
        let work = plan.len.saturating_mul(a.len());
        let cost = 12_000_000usize.saturating_add(a.len().saturating_mul(20));
        cached_plan = Some(plan);
        work > cost
    } else {
        false
    };
    if !a.is_empty() && (target == Target::Metal || prefer_device) {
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
    cpu(expr, cached_plan, a, b, dst);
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
            // Search from the back so MRU repeated-kernel hits finish in O(1)
            // without shifting the Vec.
            let pos = cache.pipelines.iter().rposition(|(k, _)| k == source);
            let (state, exec_width, max_tg) = if let Some(idx) = pos {
                let last = cache.pipelines.len() - 1;
                if idx != last {
                    let entry = cache.pipelines.remove(idx);
                    cache.pipelines.push(entry);
                }
                let entry = &cache.pipelines[last].1;
                let dev_pair = (retain_owned(entry.state.0), entry.exec_width, entry.max_tg);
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
        const HEADER: &str = "\n#include <metal_stdlib>\n#pragma clang fp contract(off)\nusing namespace metal;\nkernel void rum(device const float* a [[buffer(0)]],\n                device const float* b [[buffer(1)]],\n                device float* out [[buffer(2)]],\n                constant uint& n [[buffer(3)]],\n                uint i [[thread_position_in_grid]]) {\n    if(i<n) out[i]=";
        let mut source = String::with_capacity(HEADER.len() + 256);
        source.push_str(HEADER);
        expr.emit_into(&mut source);
        source.push_str(";\n}");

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
