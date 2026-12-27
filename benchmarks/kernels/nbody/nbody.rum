const N: usize = 512;
const STEPS: usize = 120;
const DT: f64 = 0.01;
const EPS2: f64 = 1e-4;

fn main() {
    let mut x = vec![0.0_f64; N];
    let mut y = vec![0.0_f64; N];
    let mut z = vec![0.0_f64; N];
    let mut vx = vec![0.0_f64; N];
    let mut vy = vec![0.0_f64; N];
    let mut vz = vec![0.0_f64; N];
    let mut m = vec![0.0_f64; N];

    for i in 0..N {
        let f = i as f64;
        x[i] = ((i * 73 + 19) % 1000) as f64 * 0.002 - 1.0;
        y[i] = ((i * 41 + 37) % 1000) as f64 * 0.002 - 1.0;
        z[i] = ((i * 59 + 11) % 1000) as f64 * 0.002 - 1.0;
        vx[i] = (f * 0.001) - 0.25;
        vy[i] = ((i % 29) as f64) * 0.01 - 0.14;
        vz[i] = ((i % 31) as f64) * 0.01 - 0.15;
        m[i] = 1.0 + ((i % 17) as f64) * 0.05;
    }

    for _ in 0..STEPS {
        for i in 0..N {
            let mut fx: f64 = 0.0;
            let mut fy: f64 = 0.0;
            let mut fz: f64 = 0.0;
            let xi = x[i];
            let yi = y[i];
            let zi = z[i];

            for j in 0..N {
                let dx = x[j] - xi;
                let dy = y[j] - yi;
                let dz = z[j] - zi;
                let dist2 = dx * dx + dy * dy + dz * dz + EPS2;
                let inv_dist = 1.0 / dist2.sqrt();
                let inv_dist3 = inv_dist * inv_dist * inv_dist;
                let s = m[j] * inv_dist3;
                fx += dx * s;
                fy += dy * s;
                fz += dz * s;
            }

            vx[i] += DT * fx;
            vy[i] += DT * fy;
            vz[i] += DT * fz;
        }

        for i in 0..N {
            x[i] += DT * vx[i];
            y[i] += DT * vy[i];
            z[i] += DT * vz[i];
        }
    }

    let mut checksum: f64 = 0.0;
    for i in 0..N {
        let ke = 0.5 * m[i] * (vx[i] * vx[i] + vy[i] * vy[i] + vz[i] * vz[i]);
        checksum += ke + x[i] + y[i] + z[i];
    }

    println!("checksum: {:.12e}", checksum);
}
