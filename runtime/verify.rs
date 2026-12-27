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
fn metal_parity() {
    for n in [1, 31, 32, 33, 1025, 65537] {
        let a: Vec<_> = (0..n).map(|i| i as f32 / 3.).collect();
        let b: Vec<_> = (0..n).map(|i| i as f32 / 7. - 1.).collect();
        for expr in [
            A,
            B,
            Add(&A, &B),
            Mul(&A, &B),
            Sub(&Mul(&A, &B), &Add(&B, &A)),
        ] {
            let mut cpu = vec![0.; n];
            let mut gpu = vec![0.; n];
            dispatch(Target::Cpu, expr, &a, &b, &mut cpu).unwrap();
            let result = dispatch(Target::Metal, expr, &a, &b, &mut gpu);
            if result == Err(Error::Unavailable) && std::env::var_os("REQUIRE_METAL").is_none() {
                eprintln!("Metal unavailable");
                return;
            }
            assert_eq!(result, Ok(Target::Metal));
            assert!(cpu == gpu, "n={n} expr={expr:?}");
        }
    }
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
