const N: usize = 576;

fn main() {
    let mut a = vec![0.0_f64; N * N];
    let mut b = vec![0.0_f64; N * N];
    let mut c = vec![0.0_f64; N * N];

    for i in 0..N {
        for j in 0..N {
            a[i * N + j] = (((i * 31 + j * 17) % 100) as f64) * 0.01;
            b[i * N + j] = (((i * 13 + j * 29) % 100) as f64) * 0.01;
        }
    }

    for i in 0..N {
        let row_i = i * N;
        for k in 0..N {
            let aik = a[row_i + k];
            let row_k = k * N;
            for j in 0..N {
                c[row_i + j] += aik * b[row_k + j];
            }
        }
    }

    let mut checksum: f64 = 0.0;
    for v in &c {
        checksum += *v;
    }

    println!("checksum: {:.12e}", checksum);
}
