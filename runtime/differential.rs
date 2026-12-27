use super::compute::{dispatch, Error, Expr, Expr::*, Target};
const MAX_OPS: usize = 31;
fn reference(expr: Expr<'_>, a: f32, b: f32) -> f32 {
    match expr {
        A => a,
        B => b,
        Add(l, r) => reference(*l, a, b) + reference(*r, a, b),
        Sub(l, r) => reference(*l, a, b) - reference(*r, a, b),
        Mul(l, r) => reference(*l, a, b) * reference(*r, a, b),
    }
}
#[derive(Clone, Copy)]
enum Spec {
    A,
    B,
    Add(usize, usize),
    Sub(usize, usize),
    Mul(usize, usize),
}

fn with_dag<'a, R>(specs: &[Spec], built: &[&'a Expr<'a>], f: &mut impl FnMut(Expr<'_>) -> R) -> R {
    let idx = built.len();
    if idx == specs.len() {
        return f(*built[idx - 1]);
    }
    let node = match specs[idx] {
        Spec::A => A,
        Spec::B => B,
        Spec::Add(l, r) => Add(built[l], built[r]),
        Spec::Sub(l, r) => Sub(built[l], built[r]),
        Spec::Mul(l, r) => Mul(built[l], built[r]),
    };
    let mut next: [&Expr<'_>; 128] = [&A; 128];
    next[..idx].copy_from_slice(built);
    next[idx] = &node;
    with_dag(specs, &next[..=idx], f)
}

struct Rng(u64);

impl Rng {
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn gen_range(&mut self, upper: usize) -> usize {
        (self.next_u64() as usize) % upper
    }

    fn next_f32(&mut self) -> f32 {
        // Mix normal values with occasional zeros, negatives, subnormals, infs, NaNs.
        let r = self.next_u64();
        match r & 0x3f {
            0 => 0.0,
            1 => -0.0,
            2 => f32::from_bits(1),
            3 => f32::from_bits(0x8000_0001),
            4 => f32::INFINITY,
            5 => f32::NEG_INFINITY,
            6 => f32::from_bits(0x7fc0_0001),
            7 => f32::from_bits(0xffc0_1234),
            _ => {
                let bits = ((r >> 16) as u32 & 0x7fff) as f32 / 16384.0 - 1.0;
                if (r & 0x40) != 0 {
                    bits * 17.5
                } else {
                    bits * 0.25
                }
            }
        }
    }
}

fn assert_differential(expr: Expr<'_>, a: &[f32], b: &[f32]) {
    let mut out = vec![f32::from_bits(0x7fc0_dead); a.len()];
    let target = dispatch(Target::Cpu, expr, a, b, &mut out).expect("cpu dispatch failed");
    assert_eq!(target, Target::Cpu);
    for i in 0..a.len() {
        let want = reference(expr, a[i], b[i]);
        // Floating arithmetic can choose different NaN payloads across targets.
        if want.is_nan() && out[i].is_nan() {
            continue;
        }
        assert_eq!(
            out[i].to_bits(),
            want.to_bits(),
            "mismatch at index {i} (len={}): a={:?} (0x{:08x}), b={:?} (0x{:08x}), got={:?} (0x{:08x}), want={:?} (0x{:08x})",
            a.len(),
            a[i],
            a[i].to_bits(),
            b[i],
            b[i].to_bits(),
            out[i],
            out[i].to_bits(),
            want,
            want.to_bits(),
        );
    }
}

fn make_inputs(rng: &mut Rng, n: usize) -> (Vec<f32>, Vec<f32>) {
    let a = (0..n).map(|_| rng.next_f32()).collect();
    let b = (0..n).map(|_| rng.next_f32()).collect();
    (a, b)
}

fn gen_random_tree(rng: &mut Rng, ops: usize) -> Vec<Spec> {
    // Build a random full binary tree with exactly `ops` internal nodes (2*ops + 1 nodes).
    let mut specs = Vec::with_capacity(2 * ops + 1);
    fn build(rng: &mut Rng, ops: usize, specs: &mut Vec<Spec>) -> usize {
        if ops == 0 {
            let leaf = if (rng.next_u64() & 1) == 0 {
                Spec::A
            } else {
                Spec::B
            };
            specs.push(leaf);
            return specs.len() - 1;
        }
        let left_ops = rng.gen_range(ops);
        let right_ops = ops - 1 - left_ops;
        let l = build(rng, left_ops, specs);
        let r = build(rng, right_ops, specs);
        let node = match rng.gen_range(3) {
            0 => Spec::Add(l, r),
            1 => Spec::Sub(l, r),
            _ => Spec::Mul(l, r),
        };
        specs.push(node);
        specs.len() - 1
    }
    build(rng, ops, &mut specs);
    specs
}

fn gen_random_dag(rng: &mut Rng) -> Vec<Spec> {
    // Build a DAG with shared references whose expanded tree size stays <= 63 nodes.
    let mut specs = vec![Spec::A, Spec::B];
    let mut sizes = vec![1usize, 1usize];
    let steps = 2 + rng.gen_range(16);
    for _ in 0..steps {
        let mut candidates = Vec::new();
        for i in 0..specs.len() {
            for j in 0..specs.len() {
                if 1 + sizes[i] + sizes[j] <= 63 {
                    candidates.push((i, j));
                }
            }
        }
        if candidates.is_empty() {
            break;
        }
        let (l, r) = candidates[rng.gen_range(candidates.len())];
        let node = match rng.gen_range(3) {
            0 => Spec::Add(l, r),
            1 => Spec::Sub(l, r),
            _ => Spec::Mul(l, r),
        };
        specs.push(node);
        sizes.push(1 + sizes[l] + sizes[r]);
    }
    specs
}

#[test]
fn leaves_and_single_ops_differential() {
    let mut rng = Rng(0x1234_5678_9abc_def0);
    let exprs: [Expr<'_>; 14] = [
        A,
        B,
        Add(&A, &A),
        Add(&A, &B),
        Add(&B, &A),
        Add(&B, &B),
        Sub(&A, &A),
        Sub(&A, &B),
        Sub(&B, &A),
        Sub(&B, &B),
        Mul(&A, &A),
        Mul(&A, &B),
        Mul(&B, &A),
        Mul(&B, &B),
    ];
    for &n in &[0, 1, 7, 15, 16, 17, 63, 64, 255, 256, 257, 512, 1025] {
        let (a, b) = make_inputs(&mut rng, n);
        for expr in exprs {
            assert_differential(expr, &a, &b);
        }
    }
}

#[test]
fn edge_values_and_nan_payloads_differential() {
    let specials = [
        0.0_f32,
        -0.0_f32,
        1.0,
        -1.0,
        0.5,
        -2.0,
        f32::MIN_POSITIVE,
        -f32::MIN_POSITIVE,
        f32::from_bits(1),
        f32::from_bits(0x8000_0001),
        f32::from_bits(0x007f_ffff),
        f32::MAX,
        f32::MIN,
        f32::INFINITY,
        f32::NEG_INFINITY,
        f32::from_bits(0x7fc0_0000),
        f32::from_bits(0x7fc0_1234),
        f32::from_bits(0xffc0_5678),
    ];
    let mut a = Vec::with_capacity(specials.len() * specials.len());
    let mut b = Vec::with_capacity(specials.len() * specials.len());
    for &x in &specials {
        for &y in &specials {
            a.push(x);
            b.push(y);
        }
    }
    // Also test a longer slice crossing multiple tiles + tail.
    let mut a_long = Vec::with_capacity(1037);
    let mut b_long = Vec::with_capacity(1037);
    for i in 0..1037 {
        a_long.push(a[i % a.len()]);
        b_long.push(b[i % b.len()]);
    }

    let ab_add = Add(&A, &B);
    let ba_add = Add(&B, &A);
    let ab_sub = Sub(&A, &B);
    let ab_mul = Mul(&A, &B);
    let aa_sub = Sub(&A, &A);
    // Exercises FusedL, FusedR, FusedBoth, CSE non-commutativity, and deep nesting.
    let fused_l = Add(&ab_mul, &A);
    let fused_r = Sub(&A, &ab_mul);
    let fused_both = Mul(&ab_add, &ab_sub);
    let non_comm_nan = Sub(&ab_add, &ba_add);
    let deep = Add(&Mul(&fused_both, &fused_l), &Sub(&fused_r, &non_comm_nan));

    for expr in [
        aa_sub,
        ab_add,
        ba_add,
        fused_l,
        fused_r,
        fused_both,
        non_comm_nan,
        deep,
    ] {
        assert_differential(expr, &a, &b);
        assert_differential(expr, &a_long, &b_long);
    }
}

#[test]
fn preserves_rounding_no_contraction_and_subnormals() {
    // 1) No FMA contraction: a = 1 + 2^-23, b = 1 - 2^-24 => round(a*b) = 1.0,
    //    so (a*b) - a = -2^-23, whereas fma(a, b, -a) = -2^-24 - 2^-47.
    let fma_a = f32::from_bits(0x3f80_0001);
    let fma_b = f32::from_bits(0x3f7f_ffff);
    let mul_ab = Mul(&A, &B);
    let no_fma = Sub(&mul_ab, &A);
    for &n in &[1, 16, 37, 1037] {
        let a = vec![fma_a; n];
        let b = vec![fma_b; n];
        let mut out = vec![0.0_f32; n];
        dispatch(Target::Cpu, no_fma, &a, &b, &mut out).unwrap();
        let want = (fma_a * fma_b) - fma_a;
        assert_ne!(want.to_bits(), fma_a.mul_add(fma_b, -fma_a).to_bits());
        for &v in &out {
            assert_eq!(v.to_bits(), want.to_bits());
        }
    }

    // 2) No reassociation: (1e10 + 1.0) - 1e10 == 0.0, not 1.0.
    let add_ab = Add(&A, &B);
    let no_reassoc = Sub(&add_ab, &A);
    for &n in &[1, 16, 37, 1037] {
        let a = vec![1e10_f32; n];
        let b = vec![1.0_f32; n];
        assert_differential(no_reassoc, &a, &b);
    }

    // 3) Subnormals must not flush to zero on CPU.
    let sub_a = f32::from_bits(2);
    let sub_b = 0.5_f32;
    let sub_expr = Add(&Mul(&A, &B), &Mul(&A, &B));
    for &n in &[1, 16, 37, 1037] {
        let a = vec![sub_a; n];
        let b = vec![sub_b; n];
        let mut out = vec![0.0_f32; n];
        dispatch(Target::Cpu, sub_expr, &a, &b, &mut out).unwrap();
        assert_eq!(out[0].to_bits(), 2);
        assert_differential(sub_expr, &a, &b);
    }
}

#[test]
fn random_arbitrary_nested_trees_and_dags_differential() {
    let mut rng = Rng(0xfeed_face_cafe_beef);
    let boundary_lens = [
        0, 1, 2, 15, 16, 17, 31, 32, 33, 63, 255, 256, 257, 511, 512, 513, 1023, 1024, 1025,
    ];
    // Pre-generate one input buffer of max length to slice cheaply.
    let (a_full, b_full) = make_inputs(&mut rng, 1025);

    for case in 0..120 {
        let ops = 1 + (case % MAX_OPS);
        let specs = gen_random_tree(&mut rng, ops);
        let lens: &[usize] = if case < 19 {
            &boundary_lens[case..=case]
        } else {
            &[17, 257, 513, 1025]
        };
        with_dag(&specs, &[], &mut |expr| {
            for &n in lens {
                assert_differential(expr, &a_full[..n], &b_full[..n]);
            }
        });
    }

    for _ in 0..60 {
        let specs = gen_random_dag(&mut rng);
        with_dag(&specs, &[], &mut |expr| {
            for &n in &[0, 17, 257, 513, 1025] {
                assert_differential(expr, &a_full[..n], &b_full[..n]);
            }
        });
    }

    // Verify complexity limit (> 63 nodes => 32 ops) is still rejected.
    let too_big = gen_random_tree(&mut rng, MAX_OPS + 1);
    with_dag(&too_big, &[], &mut |expr| {
        let mut out = vec![0.0_f32; 16];
        assert_eq!(
            dispatch(Target::Cpu, expr, &a_full[..16], &b_full[..16], &mut out),
            Err(Error::Complexity)
        );
    });
}

#[test]
fn adversarial_high_register_pressure_differential() {
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let (a_full, b_full) = make_inputs(&mut rng, 1025);

    // 1) Balanced 31-op (63-node) tree with varied ops so CSE cannot collapse siblings.
    let mut balanced = Vec::with_capacity(63);
    let mut layer = Vec::with_capacity(32);
    for i in 0..32 {
        balanced.push(if (i % 3) == 0 { Spec::A } else { Spec::B });
        layer.push(balanced.len() - 1);
    }
    let mut op_idx = 0usize;
    while layer.len() > 1 {
        let mut next = Vec::with_capacity(layer.len() / 2);
        for pair in layer.chunks_exact(2) {
            let node = match op_idx % 3 {
                0 => Spec::Add(pair[0], pair[1]),
                1 => Spec::Sub(pair[0], pair[1]),
                _ => Spec::Mul(pair[0], pair[1]),
            };
            op_idx += 1;
            balanced.push(node);
            next.push(balanced.len() - 1);
        }
        layer = next;
    }

    // 2) Right-leaning 31-op comb (forces LHS values to stay live while RHS evaluates).
    let mut right_comb = Vec::with_capacity(63);
    right_comb.push(Spec::A);
    let mut acc = 0;
    for i in 0..31 {
        right_comb.push(if (i & 1) == 0 { Spec::B } else { Spec::A });
        let leaf = right_comb.len() - 1;
        let node = match i % 3 {
            0 => Spec::Sub(leaf, acc),
            1 => Spec::Add(leaf, acc),
            _ => Spec::Mul(leaf, acc),
        };
        right_comb.push(node);
        acc = right_comb.len() - 1;
    }

    // 3) Deliberately un-fusable high-live-set 31-op DAG where multiple distinct
    //    intermediates are reused near the root so they remain simultaneously live.
    let mut high_live = vec![Spec::A, Spec::B];
    let mut vars = Vec::new();
    // Build 10 distinct chained intermediates; each used twice in a tree reduction.
    // Keep expanded size <= 63 by using mostly leaf-based + 2-level terms.
    // 16 distinct 1-op / 2-op terms combined into 31 ops total via a balanced tree:
    // Wait: 16 leaf-pairs = 16 ops, plus 15 combining ops = 31 ops (63 nodes)!
    // Let's also build a 31-op tree with distinct 2-op subtrees on the left and right.
    for i in 0..4 {
        let (l, r) = match i {
            0 => (0, 1),
            1 => (1, 0),
            2 => (0, 0),
            _ => (1, 1),
        };
        high_live.push(Spec::Add(l, r));
        vars.push(high_live.len() - 1);
        high_live.push(Spec::Sub(l, r));
        vars.push(high_live.len() - 1);
        high_live.push(Spec::Mul(l, r));
        vars.push(high_live.len() - 1);
    }
    // Reduce 12 vars (some reused) while staying <= 63 expanded nodes:
    // 12 1-op vars (3 nodes each) -> pick 8 vars (24 nodes + 7 ops = 31 nodes),
    // then combine with another 8 vars (24 + 7 = 31) + 1 root = 63 nodes!
    let reduce = |v: &[usize], specs: &mut Vec<Spec>, seed: usize| -> usize {
        let mut cur = v.to_vec();
        let mut k = seed;
        while cur.len() > 1 {
            let mut nxt = Vec::new();
            for p in cur.chunks_exact(2) {
                let node = match k % 3 {
                    0 => Spec::Sub(p[0], p[1]),
                    1 => Spec::Mul(p[0], p[1]),
                    _ => Spec::Add(p[0], p[1]),
                };
                k += 1;
                specs.push(node);
                nxt.push(specs.len() - 1);
            }
            cur = nxt;
        }
        cur[0]
    };
    let left_half = reduce(&vars[0..8], &mut high_live, 0);
    // Reuse all 8 distinct intermediates in reversed order so CSE keeps all 8 live
    // across left_half + right_half (expanded size = 31 + 31 + 1 = 63 nodes, eight live intermediates).
    let right_vars = [
        vars[7], vars[6], vars[5], vars[4], vars[3], vars[2], vars[1], vars[0],
    ];
    let right_half = reduce(&right_vars, &mut high_live, 1);
    high_live.push(Spec::Sub(left_half, right_half));

    for specs in [&balanced, &right_comb, &high_live] {
        with_dag(specs, &[], &mut |expr| {
            for &n in &[0, 1, 15, 16, 17, 255, 256, 257, 513, 1025] {
                assert_differential(expr, &a_full[..n], &b_full[..n]);
            }
        });
    }
}
