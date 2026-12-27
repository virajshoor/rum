mod compute;
use compute::{dispatch, Error, Expr::*, Target};

#[test]
fn mismatched_lengths() {
    let mut out = [42.];
    assert_eq!(
        dispatch(Target::Metal, A, &[], &[1.], &mut out),
        Err(Error::Length)
    );
    assert_eq!(
        dispatch(Target::Auto, B, &[], &[], &mut out),
        Err(Error::Length)
    );
    assert_eq!(out, [42.]);
}

#[test]
fn cpu_pointwise() {
    let mut out = [0.; 3];
    let a = [1., 2., 3.];
    let b = [4., 5., 6.];
    assert_eq!(
        dispatch(Target::Auto, Add(&A, &B), &a, &b, &mut out),
        Ok(Target::Cpu)
    );
    assert_eq!(out, [5., 7., 9.]);
    dispatch(Target::Cpu, Sub(&A, &B), &a, &b, &mut out).unwrap();
    assert_eq!(out, [-3.; 3]);
    dispatch(Target::Cpu, Mul(&A, &B), &a, &b, &mut out).unwrap();
    assert_eq!(out, [4., 10., 18.]);
    dispatch(Target::Cpu, Mul(&Sub(&A, &B), &B), &a, &b, &mut out).unwrap();
    assert_eq!(out, [-12., -15., -18.]);
    assert_eq!(
        dispatch(Target::Auto, A, &[], &[], &mut []),
        Ok(Target::Cpu)
    );
}

#[test]
fn complexity_limit() {
    let one = Add(&A, &B);
    let two = Add(&one, &one);
    let three = Add(&two, &two);
    let four = Add(&three, &three);
    let five = Add(&four, &four);
    let six = Add(&five, &five);
    assert_eq!(
        dispatch(Target::Cpu, five, &[1.], &[2.], &mut [0.]),
        Ok(Target::Cpu)
    );
    assert_eq!(
        dispatch(Target::Cpu, six, &[1.], &[2.], &mut [0.]),
        Err(Error::Complexity)
    );
}

#[test]
fn const_neg_and_error_integrity() {
    let pos_z = Const(0.0);
    let neg_z = Const(-0.0);
    let max_c = Const(f32::MAX);
    let min_pos = Const(f32::MIN_POSITIVE);
    let sub_c = Const(f32::from_bits(1));
    let a = [0.0, -0.0, 1.5, -2.25, f32::from_bits(1), f32::MIN_POSITIVE];
    let b = [0.0, 0.0, -0.5, 4.0, 0.5, 0.5];
    let mut out = [77.0; 6];

    dispatch(Target::Cpu, pos_z, &a, &b, &mut out).unwrap();
    assert!(out.iter().all(|v| v.to_bits() == 0x0000_0000));
    dispatch(Target::Cpu, neg_z, &a, &b, &mut out).unwrap();
    assert!(out.iter().all(|v| v.to_bits() == 0x8000_0000));
    dispatch(Target::Cpu, max_c, &a, &b, &mut out).unwrap();
    assert!(out.iter().all(|v| v.to_bits() == f32::MAX.to_bits()));
    dispatch(Target::Cpu, min_pos, &a, &b, &mut out).unwrap();
    assert!(out
        .iter()
        .all(|v| v.to_bits() == f32::MIN_POSITIVE.to_bits()));
    dispatch(Target::Cpu, Neg(&sub_c), &a, &b, &mut out).unwrap();
    assert!(out.iter().all(|v| v.to_bits() == 0x8000_0001));
    dispatch(Target::Cpu, Neg(&A), &a, &b, &mut out).unwrap();
    for (i, &x) in a.iter().enumerate() {
        assert_eq!(out[i].to_bits(), x.to_bits() ^ 0x8000_0000);
    }

    // Verify dst is completely untouched on every error condition.
    let sentinel = [99.0_f32; 4];
    out[..4].copy_from_slice(&sentinel);
    assert_eq!(
        dispatch(Target::Cpu, A, &a[..3], &b[..4], &mut out[..4]),
        Err(Error::Length)
    );
    assert_eq!(&out[..4], &sentinel);

    let one = Add(&A, &B);
    let two = Add(&one, &one);
    let three = Add(&two, &two);
    let four = Add(&three, &three);
    let five = Add(&four, &four);
    let six = Add(&five, &five);
    assert_eq!(
        dispatch(Target::Cpu, six, &a[..4], &b[..4], &mut out[..4]),
        Err(Error::Complexity)
    );
    assert_eq!(&out[..4], &sentinel);

    let bad_wg = compute::Config {
        allow_flush_to_zero: false,
        max_device_bytes: None,
        workgroup: Some(0),
    };
    assert_eq!(
        compute::dispatch_with(bad_wg, Target::Metal, A, &a[..4], &b[..4], &mut out[..4]),
        Err(Error::Capacity)
    );
    assert_eq!(&out[..4], &sentinel);

    let bad_bytes = compute::Config {
        allow_flush_to_zero: false,
        max_device_bytes: Some(47),
        workgroup: None,
    };
    assert_eq!(
        compute::dispatch_with(bad_bytes, Target::Metal, A, &a[..4], &b[..4], &mut out[..4]),
        Err(Error::Capacity)
    );
    assert_eq!(&out[..4], &sentinel);

    #[cfg(not(all(target_os = "macos", not(rum_safe))))]
    {
        assert_eq!(
            dispatch(Target::Metal, A, &a[..4], &b[..4], &mut out[..4]),
            Err(Error::Unavailable)
        );
        assert_eq!(&out[..4], &sentinel);
    }

    #[cfg(all(target_os = "macos", not(rum_safe)))]
    {
        let huge_wg = compute::Config {
            allow_flush_to_zero: false,
            max_device_bytes: None,
            workgroup: Some(usize::MAX),
        };
        let r = compute::dispatch_with(huge_wg, Target::Metal, A, &a[..4], &b[..4], &mut out[..4]);
        assert!(matches!(r, Err(Error::Capacity) | Err(Error::Unavailable)));
        assert_eq!(&out[..4], &sentinel);
    }
}

#[cfg(all(target_os = "macos", not(rum_safe)))]
static METAL_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[test]
fn metal_parity() {
    #[cfg(all(target_os = "macos", not(rum_safe)))]
    let _guard = METAL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let neg_z = Const(-0.0);
    let pos_z = Const(0.0);
    let two = Const(2.0);
    let max_c = Const(f32::MAX);
    let min_pos = Const(f32::MIN_POSITIVE);
    for n in [1, 31, 32, 33, 64, 128, 256, 257, 1025, 65537] {
        let a: Vec<_> = (0..n).map(|i| i as f32 / 3.).collect();
        let b: Vec<_> = (0..n).map(|i| i as f32 / 7. - 1.).collect();
        for expr in [
            A,
            B,
            neg_z,
            pos_z,
            max_c,
            min_pos,
            Neg(&A),
            Add(&Mul(&two, &Neg(&B)), &A),
            Add(&A, &B),
            Mul(&A, &B),
            Sub(&Mul(&A, &B), &Add(&B, &A)),
        ] {
            let mut cpu = vec![0.; n];
            let mut gpu = vec![0.; n];
            dispatch(Target::Cpu, expr, &a, &b, &mut cpu).unwrap();
            let result = dispatch(Target::Metal, expr, &a, &b, &mut gpu);
            if cfg!(rum_safe) {
                assert_eq!(result, Err(Error::Unavailable));
                assert!(gpu.iter().all(|&v| v == 0.0));
                return;
            }
            if result == Err(Error::Unavailable) && std::env::var_os("REQUIRE_METAL").is_none() {
                eprintln!("Metal unavailable");
                return;
            }
            assert_eq!(result, Ok(Target::Metal));
            for i in 0..n {
                assert_eq!(
                    cpu[i].to_bits(),
                    gpu[i].to_bits(),
                    "n={n} i={i} expr={expr:?}"
                );
            }
        }
    }
    // Check Neg sign-bit flip on exact zeros and subnormals on Metal too.
    let edge_a = [
        0.0_f32,
        -0.0_f32,
        f32::from_bits(1),
        f32::from_bits(0x8000_0001),
        f32::MIN_POSITIVE,
    ];
    let edge_b = [0.0_f32; 5];
    let mut gpu = [0.0_f32; 5];
    assert_eq!(
        dispatch(Target::Metal, Neg(&A), &edge_a, &edge_b, &mut gpu),
        Ok(Target::Metal)
    );
    for (i, &x) in edge_a.iter().enumerate() {
        assert_eq!(gpu[i].to_bits(), x.to_bits() ^ 0x8000_0000);
    }
}

#[cfg(all(target_os = "macos", not(rum_safe)))]
#[test]
fn metal_pipeline_cache_and_concurrent_dispatch() {
    let _guard = METAL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let probe_a = [1.0_f32; 16];
    let probe_b = [2.0_f32; 16];
    let mut probe_out = [0.0_f32; 16];
    let unique_tag = Const(12345.5);
    let expr = Add(&Neg(&Mul(&A, &unique_tag)), &B);
    let res = dispatch(Target::Metal, expr, &probe_a, &probe_b, &mut probe_out);
    if res == Err(Error::Unavailable) && std::env::var_os("REQUIRE_METAL").is_none() {
        eprintln!("Metal unavailable");
        return;
    }
    assert_eq!(res, Ok(Target::Metal));
    let (_, hits_before, misses_before) = compute::metal::cache_stats();
    for _ in 0..5 {
        let mut out = [0.0_f32; 16];
        assert_eq!(
            dispatch(Target::Metal, expr, &probe_a, &probe_b, &mut out),
            Ok(Target::Metal)
        );
        assert_eq!(out, probe_out);
    }
    let (_, hits_after, misses_after) = compute::metal::cache_stats();
    assert!(
        hits_after >= hits_before + 5,
        "expected cache hits: before={hits_before} after={hits_after}"
    );
    assert_eq!(
        misses_after, misses_before,
        "warm repeat should not recompile"
    );

    // Concurrent dispatch_async across both repeated and distinct shaders,
    // exceeding MAX_CACHE_ENTRIES (64) to exercise bounded eviction safely.
    let mut outputs = vec![vec![0.0_f32; 64]; 8];
    let a: Vec<f32> = (0..64).map(|i| i as f32 + 0.25).collect();
    let b: Vec<f32> = (0..64).map(|i| -(i as f32) * 0.5).collect();
    std::thread::scope(|s| {
        let mut handles = Vec::new();
        for (t, dst) in outputs.iter_mut().enumerate() {
            let a = &a;
            let b = &b;
            handles.push(s.spawn(move || {
                for step in 0..10 {
                    let c = Const(20000.0 + (t * 10 + step) as f32);
                    let e = Add(&A, &Mul(&B, &c));
                    let r = dispatch(Target::Metal, e, a, b, dst);
                    assert_eq!(r, Ok(Target::Metal));
                    for i in 0..a.len() {
                        let want = a[i] + (b[i] * (20000.0 + (t * 10 + step) as f32));
                        assert_eq!(dst[i].to_bits(), want.to_bits());
                    }
                }
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
    });
    let (entries, _, _) = compute::metal::cache_stats();
    assert!(entries <= 64, "cache exceeded bound: {entries}");
}

#[test]
fn async_and_device_payload_budget() {
    let mut out = [1.; 3];
    let a = [5.; 3];
    let config = compute::Config {
        allow_flush_to_zero: false,
        max_device_bytes: Some(35),
        workgroup: Some(32),
    };
    assert_eq!(
        compute::dispatch_with(config, Target::Metal, A, &a, &a, &mut out),
        Err(Error::Capacity)
    );
    assert_eq!(out, [1.; 3]);
    std::thread::scope(|s| {
        let job = compute::dispatch_async(s, Target::Cpu, Add(&A, &A), &a, &a, &mut out);
        assert_eq!(job.join().unwrap(), Ok(Target::Cpu));
    });
    assert_eq!(out, [10.; 3]);
}

#[test]
fn auto_preserves_subnormals_by_default() {
    let one = Add(&A, &A);
    let two = Add(&one, &one);
    let three = Add(&two, &two);
    let four = Add(&three, &three);
    let five = Add(&four, &four);
    let a = vec![f32::from_bits(1); 300_000];
    let mut dst = vec![0.; a.len()];
    assert_eq!(
        dispatch(Target::Auto, five, &a, &a, &mut dst),
        Ok(Target::Cpu)
    );
    assert!(dst.iter().all(|x| x.to_bits() == 32));
}

#[test]
fn tiled_limits_and_order() {
    let mut a = vec![0.; 257];
    let mut b = vec![0.; 257];
    for i in 0..257 {
        a[i] = [0., -0., f32::MIN_POSITIVE, f32::from_bits(1), -1.25, 3.5][i % 6];
        b[i] = [0., -0., -2., 0.125, 1.][i % 5];
    }
    let one = Sub(&B, &A);
    let two = Mul(&one, &one);
    let three = Add(&two, &two);
    let four = Sub(&three, &three);
    let five = Mul(&four, &four);
    for n in [0, 1, 15, 16, 17, 63, 64, 65, 127, 128, 129, 257] {
        for expr in [one, two, three, four, five, Sub(&A, &one), Mul(&B, &three)] {
            let mut dst = vec![0.; n];
            dispatch(Target::Cpu, expr, &a[..n], &b[..n], &mut dst).unwrap();
            for i in 0..n {
                let mut reference = [0.];
                dispatch(Target::Cpu, expr, &a[i..=i], &b[i..=i], &mut reference).unwrap();
                assert_eq!(
                    dst[i].to_bits(),
                    reference[0].to_bits(),
                    "{expr:?} n={n} i={i}"
                );
            }
        }
    }
}

#[test]
fn auto_charges_shared_nodes_once() {
    let one = Add(&A, &B);
    let two = Add(&one, &one);
    let three = Add(&two, &two);
    let four = Add(&three, &three);
    let five = Add(&four, &four);
    let a = vec![1.; 1_200_000];
    let mut dst = vec![0.; a.len()];
    let config = compute::Config {
        allow_flush_to_zero: true,
        ..Default::default()
    };
    assert_eq!(
        compute::dispatch_with(config, Target::Auto, five, &a, &a, &mut dst),
        Ok(Target::Cpu)
    );
    assert!(dst.iter().all(|x| *x == 32.));
}
mod differential;
