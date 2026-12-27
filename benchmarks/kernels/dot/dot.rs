const N: usize = 2_000_000;
const REPS: usize = 50;

fn main() {
    let mut a = vec![0.0_f64; N];
    let mut b = vec![0.0_f64; N];

    for i in 0..N {
        a[i] = ((i % 997) as f64) * 0.001 + 0.5;
        b[i] = ((i % 991) as f64) * 0.001 - 0.25;
    }

    let mut total: f64 = 0.0;
    for r in 0..REPS {
        let mut s: f64 = 0.0;
        for i in 0..N {
            s += a[i] * b[i];
        }
        total += s * 1e-9;
        a[r % N] += 1e-6;
    }

    println!("checksum: {:.12e}", total);
}
