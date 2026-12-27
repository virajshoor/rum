const N: usize = 512;
const STEPS: usize = 600;

fn main() {
    let mut a = vec![0.0_f64; N * N];
    let mut b = vec![0.0_f64; N * N];

    for i in 0..N {
        for j in 0..N {
            let val = if i == 0 || j == 0 {
                1.0
            } else if i == N - 1 || j == N - 1 {
                0.0
            } else {
                0.5 * (((i + j) % 7) as f64) * 0.1
            };
            a[i * N + j] = val;
            b[i * N + j] = val;
        }
    }

    for _ in 0..STEPS {
        for i in 1..(N - 1) {
            let row = i * N;
            let row_up = (i - 1) * N;
            let row_dn = (i + 1) * N;
            for j in 1..(N - 1) {
                b[row + j] = 0.2
                    * (a[row + j]
                        + a[row_up + j]
                        + a[row_dn + j]
                        + a[row + j - 1]
                        + a[row + j + 1]);
            }
        }
        std::mem::swap(&mut a, &mut b);
    }

    let mut checksum: f64 = 0.0;
    for v in &a {
        checksum += *v;
    }

    println!("checksum: {:.12e}", checksum);
}
