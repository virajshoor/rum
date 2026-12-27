#[allow(dead_code)]
mod compute;
use compute::{dispatch, Expr::*, Target};
use std::{hint::black_box, time::Instant};
fn main() {
    let product = Mul(&A, &B);
    let sum = Add(&product, &B);
    let pair = Mul(&sum, &sum);
    let full = Sub(&pair, &sum);
    let complex = Add(&Mul(&full, &full), &B);
    for n in [1024, 1048576] {
        let a: Vec<_> = (0..n).map(|i| i as f32 / 300000.).collect();
        let b: Vec<_> = (0..n).map(|i| i as f32 / 700000. - 1.).collect();
        let mut dst = vec![0.; n];
        let mut cpu = vec![0.; n];
        for (label, expr) in [("add", Add(&A, &B)), ("tree", complex)] {
            dispatch(Target::Cpu, expr, &a, &b, &mut cpu).unwrap();
            for target in [Target::Cpu, Target::Metal, Target::Auto] {
                let mut samples = Vec::new();
                let mut selected = Target::Cpu;
                for i in 0..11 {
                    let start = Instant::now();
                    selected = compute::dispatch_with(
                        compute::Config {
                            allow_flush_to_zero: true,
                            ..Default::default()
                        },
                        target,
                        black_box(expr),
                        &a,
                        &b,
                        &mut dst,
                    )
                    .unwrap();
                    let us = start.elapsed().as_secs_f64() * 1e6;
                    assert!(cpu == dst);
                    if i >= 2 {
                        samples.push(us);
                    }
                }
                samples.sort_by(f64::total_cmp);
                println!(
                    "{label} {n} {target:?}->{selected:?} median {:.2} us min {:.2} max {:.2}",
                    samples[4], samples[0], samples[8]
                );
            }
        }
    }
}
