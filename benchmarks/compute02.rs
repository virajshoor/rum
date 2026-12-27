#[path = "../runtime/compute.rs"]
#[allow(dead_code)]
mod compute;

use compute::{dispatch, Expr, Expr::*, Target};
use std::{hint::black_box, time::Instant};

fn ref_eval(expr: Expr<'_>, a: f32, b: f32) -> f32 {
    match expr {
        A => a,
        B => b,
        Const(v) => v,
        Neg(x) => -ref_eval(*x, a, b),
        Add(l, r) => ref_eval(*l, a, b) + ref_eval(*r, a, b),
        Sub(l, r) => ref_eval(*l, a, b) - ref_eval(*r, a, b),
        Mul(l, r) => ref_eval(*l, a, b) * ref_eval(*r, a, b),
    }
}

fn bench_case(label: &str, expr: Expr<'_>, a: &[f32], b: &[f32], dst: &mut [f32]) {
    let n = a.len();
    let expected: Vec<u32> = a
        .iter()
        .zip(b)
        .map(|(&x, &y)| ref_eval(expr, x, y).to_bits())
        .collect();

    let warmups = 2;
    let runs = 9;
    let mut samples = Vec::with_capacity(runs);
    for i in 0..(warmups + runs) {
        let start = Instant::now();
        let target = dispatch(
            Target::Cpu,
            black_box(expr),
            black_box(a),
            black_box(b),
            dst,
        )
        .expect("cpu dispatch");
        assert_eq!(target, Target::Cpu);
        let us = start.elapsed().as_secs_f64() * 1e6;
        black_box(&*dst);
        if i == 0 {
            for (idx, (&got, &want)) in dst.iter().zip(&expected).enumerate() {
                assert_eq!(
                    got.to_bits(),
                    want,
                    "bit mismatch for {label} n={n} at lane {idx}"
                );
            }
        }
        if i >= warmups {
            samples.push(us);
        }
    }
    samples.sort_by(f64::total_cmp);
    let median = samples[runs / 2];
    let min = samples[0];
    let max = samples[runs - 1];
    let ns_per_elem = (median * 1000.0) / (n as f64);
    println!(
        "{label:<12} n={n:<7} median={median:>9.2} us [{min:>8.2}, {max:>8.2}]  ({ns_per_elem:>6.3} ns/elem)"
    );
}

fn main() {
    // 1. Simple 1-op baseline (bandwidth floor)
    let add = Add(&A, &B);

    // 2. Same 18-op (6 unique) tree from runtime/bench.rs
    let product = Mul(&A, &B);
    let sum = Add(&product, &B);
    let pair = Mul(&sum, &sum);
    let full = Sub(&pair, &sum);
    let tree = Add(&Mul(&full, &full), &B);

    // 3. Max-budget 31-op shared tree (5 unique ops, 63 nodes)
    let s1 = Add(&A, &B);
    let s2 = Mul(&s1, &s1);
    let s3 = Sub(&s2, &s2);
    let s4 = Add(&s3, &s3);
    let shared31 = Add(&s4, &s4);

    // 4. 15-op non-shared Horner chain (15 unique ops, 31 nodes)
    let h1 = Mul(&A, &B);
    let h2 = Add(&h1, &A);
    let h3 = Mul(&h2, &B);
    let h4 = Sub(&h3, &A);
    let h5 = Mul(&h4, &B);
    let h6 = Add(&h5, &B);
    let h7 = Mul(&h6, &A);
    let h8 = Sub(&h7, &B);
    let h9 = Mul(&h8, &A);
    let h10 = Add(&h9, &A);
    let h11 = Mul(&h10, &B);
    let h12 = Sub(&h11, &B);
    let h13 = Mul(&h12, &A);
    let h14 = Add(&h13, &B);
    let horner15 = Mul(&h14, &A);

    // 5. 15-op balanced tree with zero repeated subexpressions (15 unique ops, 31 nodes)
    let l1 = Add(&A, &B);
    let l2 = Sub(&A, &B);
    let l3 = Mul(&A, &B);
    let l4 = Sub(&B, &A);
    let l5 = Add(&A, &A);
    let l6 = Mul(&B, &B);
    let l7 = Add(&B, &A);
    let l8 = Mul(&A, &A);
    let m1 = Mul(&l1, &l2);
    let m2 = Add(&l3, &l4);
    let m3 = Sub(&l5, &l6);
    let m4 = Add(&l7, &l8);
    let u1 = Sub(&m1, &m2);
    let u2 = Mul(&m3, &m4);
    let balanced15 = Add(&u1, &u2);

    // 6. 31-op mostly-distinct right-skewed chain (31 ops, 63 nodes)
    let c1 = Mul(&A, &B);
    let c2 = Add(&A, &c1);
    let c3 = Sub(&B, &c2);
    let c4 = Mul(&A, &c3);
    let c5 = Add(&B, &c4);
    let c6 = Sub(&A, &c5);
    let c7 = Mul(&B, &c6);
    let c8 = Add(&A, &c7);
    let c9 = Sub(&B, &c8);
    let c10 = Mul(&A, &c9);
    let c11 = Add(&B, &c10);
    let c12 = Sub(&A, &c11);
    let c13 = Mul(&B, &c12);
    let c14 = Add(&A, &c13);
    let c15 = Sub(&B, &c14);
    let c16 = Mul(&A, &c15);
    let c17 = Add(&B, &c16);
    let c18 = Sub(&A, &c17);
    let c19 = Mul(&B, &c18);
    let c20 = Add(&A, &c19);
    let c21 = Sub(&B, &c20);
    let c22 = Mul(&A, &c21);
    let c23 = Add(&B, &c22);
    let c24 = Sub(&A, &c23);
    let c25 = Mul(&B, &c24);
    let c26 = Add(&A, &c25);
    let c27 = Sub(&B, &c26);
    let c28 = Mul(&A, &c27);
    let c29 = Add(&B, &c28);
    let c30 = Sub(&A, &c29);
    let comb31 = Mul(&B, &c30);

    // 7. 31-op deep balanced tree (31 ops, 63 nodes)
    let d1 = Add(&A, &B);
    let d2 = Sub(&A, &B);
    let d3 = Mul(&A, &B);
    let d4 = Sub(&B, &A);
    let d5 = Add(&A, &A);
    let d6 = Mul(&B, &B);
    let d7 = Add(&B, &A);
    let d8 = Mul(&A, &A);
    let d9 = Sub(&A, &A);
    let d10 = Sub(&B, &B);
    let d11 = Add(&B, &B);
    let d12 = Mul(&B, &A);
    let d13 = Add(&A, &B);
    let d14 = Sub(&B, &A);
    let d15 = Mul(&A, &B);
    let d16 = Add(&A, &A);
    let e1 = Mul(&d1, &d2);
    let e2 = Add(&d3, &d4);
    let e3 = Sub(&d5, &d6);
    let e4 = Mul(&d7, &d8);
    let e5 = Add(&d9, &d10);
    let e6 = Sub(&d11, &d12);
    let e7 = Mul(&d13, &d14);
    let e8 = Add(&d15, &d16);
    let f1 = Sub(&e1, &e2);
    let f2 = Add(&e3, &e4);
    let f3 = Mul(&e5, &e6);
    let f4 = Sub(&e7, &e8);
    let g1 = Mul(&f1, &f2);
    let g2 = Add(&f3, &f4);
    let balanced31 = Sub(&g1, &g2);

    let cases: [(&str, Expr<'_>); 7] = [
        ("add", add),
        ("tree", tree),
        ("shared31", shared31),
        ("horner15", horner15),
        ("balanced15", balanced15),
        ("comb31", comb31),
        ("balanced31", balanced31),
    ];

    for n in [63usize, 1024, 65_536, 1_048_576] {
        let a: Vec<f32> = (0..n).map(|i| (i as f32) * 1e-4 - 0.5).collect();
        let b: Vec<f32> = (0..n).map(|i| (i as f32) * 7e-5 + 0.25).collect();
        let mut dst = vec![0.0f32; n];
        for &(label, expr) in &cases {
            bench_case(label, expr, &a, &b, &mut dst);
        }
        println!();
    }
}
