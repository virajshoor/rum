use std::{
    fs,
    path::PathBuf,
    process::{Command, Output},
    sync::atomic::{AtomicUsize, Ordering},
};

const RUM: &str = env!("CARGO_BIN_EXE_rum");

struct Project(PathBuf);

impl Project {
    fn new() -> Self {
        static ID: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "rum-kernel10-{}-{}",
            std::process::id(),
            ID.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }

    fn exec(&self, args: &[&str], ok: bool) -> Output {
        let out = Command::new(RUM)
            .args(args)
            .current_dir(&self.0)
            .output()
            .unwrap();
        assert_eq!(out.status.success(), ok, "{args:?}: {out:?}");
        out
    }

    fn put(&self, text: &str) {
        fs::write(self.0.join("x.rum"), text).unwrap();
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn kernel_ergonomics_end_to_end() {
    let p = Project::new();
    p.put(
        r#"
@kernel
@noalloc
fn blend(x: f32, y: f32) -> f32 {
    let scale = 2f32;
    let inv: f32 = -0.5f32;
    let diff = x - y;
    let term = diff * scale + inv * x;
    -(term - 1.25)
}

@kernel
@noalloc
fn short_neg(x: f32, y: f32) -> f32 = -x + 1_000.25_f32 * y;

@kernel
@noalloc
fn neg_zero(x: f32, y: f32) -> f32 {
    let nz = -0.0;
    let r#raw = x * 0.0f32 + y * 0.0f32;
    nz + -(r#raw * 0.0)
}

@kernel
@noalloc
fn neg_only(x: f32, _y: f32) -> f32 = -x;

@kernel
@noalloc
fn extreme_consts(x: f32, y: f32) -> f32 {
    let big = 3.4028235e38f32;
    let tiny = 1.1754944e-38f32;
    let sub = 1.0e-45f32;
    x * 0.0 + y * 0.0 + big * 0.0 + tiny + sub
}

@kernel
@noalloc
fn max_let_reuse(a: f32, b: f32) -> f32 {
    let x1 = a + b;
    let x2 = x1 + x1;
    let x3 = x2 + x2;
    let x4 = x3 + x3;
    let x5 = x4 + x4;
    x5
}

fn main() {
    let a = [0.0f32, -0.0, 1.5, -2.25, f32::from_bits(1), f32::MIN_POSITIVE, 3.0];
    let b = [0.0f32, 0.5, -1.0, 4.0, 0.5, 2.0, -0.25];
    let mut dst = [99.0f32; 7];
    let mut dyn_cpu = [0.0f32; 7];

    assert_eq!(blend::run(&a[..6], &b, &mut dst), Err(compute::Error::Length));
    assert_eq!(dst, [99.0f32; 7]);
    assert_eq!(blend::dispatch(compute::Target::Auto, &a, &b, &mut dst), Ok(compute::Target::Cpu));
    assert_eq!(compute::dispatch(compute::Target::Cpu, blend::EXPR, &a, &b, &mut dyn_cpu), Ok(compute::Target::Cpu));
    for i in 0..a.len() {
        assert_eq!(dst[i].to_bits(), blend(a[i], b[i]).to_bits());
        assert_eq!(dyn_cpu[i].to_bits(), dst[i].to_bits());
    }

    assert_eq!(short_neg::dispatch(compute::Target::Cpu, &a, &b, &mut dst), Ok(compute::Target::Cpu));
    for i in 0..a.len() {
        assert_eq!(dst[i].to_bits(), short_neg(a[i], b[i]).to_bits());
    }

    assert_eq!(neg_zero::dispatch(compute::Target::Cpu, &a, &b, &mut dst), Ok(compute::Target::Cpu));
    assert_eq!(compute::dispatch(compute::Target::Cpu, neg_zero::EXPR, &a, &b, &mut dyn_cpu), Ok(compute::Target::Cpu));
    assert_eq!(neg_zero(a[0], b[0]).to_bits(), 0x8000_0000);
    assert_eq!(dst[0].to_bits(), 0x8000_0000);
    assert_eq!(dyn_cpu[0].to_bits(), 0x8000_0000);

    assert_eq!(neg_only::dispatch(compute::Target::Cpu, &a, &b, &mut dst), Ok(compute::Target::Cpu));
    for i in 0..a.len() {
        assert_eq!(dst[i].to_bits(), a[i].to_bits() ^ 0x8000_0000);
    }

    assert_eq!(extreme_consts::dispatch(compute::Target::Cpu, &a, &b, &mut dst), Ok(compute::Target::Cpu));
    assert_eq!(dst[0].to_bits(), extreme_consts(a[0], b[0]).to_bits());

    assert_eq!(max_let_reuse::dispatch(compute::Target::Cpu, &a, &b, &mut dst), Ok(compute::Target::Cpu));
    assert_eq!(compute::dispatch(compute::Target::Cpu, max_let_reuse::EXPR, &a, &b, &mut dyn_cpu), Ok(compute::Target::Cpu));
    for i in 0..a.len() {
        assert_eq!(dst[i].to_bits(), max_let_reuse(a[i], b[i]).to_bits());
        assert_eq!(dyn_cpu[i].to_bits(), dst[i].to_bits());
    }

    if std::env::var_os("REQUIRE_METAL").is_some() {
        let mut gpu = [77.0f32; 7];
        #[cfg(all(target_os = "macos", not(rum_safe)))]
        {
            assert_eq!(blend::dispatch(compute::Target::Metal, &a, &b, &mut gpu), Ok(compute::Target::Metal));
            assert_eq!(blend::run(&a, &b, &mut dst), Ok(compute::Target::Cpu));
            for i in 0..a.len() {
                assert_eq!(gpu[i].to_bits(), dst[i].to_bits());
            }
            assert_eq!(neg_zero::dispatch(compute::Target::Metal, &a, &b, &mut gpu), Ok(compute::Target::Metal));
            assert_eq!(gpu[0].to_bits(), 0x8000_0000);
            assert_eq!(neg_only::dispatch(compute::Target::Metal, &a, &b, &mut gpu), Ok(compute::Target::Metal));
            for i in 0..a.len() {
                assert_eq!(gpu[i].to_bits(), a[i].to_bits() ^ 0x8000_0000);
            }
            assert_eq!(max_let_reuse::dispatch(compute::Target::Metal, &a, &b, &mut gpu), Ok(compute::Target::Metal));
            assert_eq!(max_let_reuse::run(&a, &b, &mut dst), Ok(compute::Target::Cpu));
            for i in 0..a.len() {
                assert_eq!(gpu[i].to_bits(), dst[i].to_bits());
            }
        }
        #[cfg(not(all(target_os = "macos", not(rum_safe))))]
        {
            assert_eq!(blend::dispatch(compute::Target::Metal, &a, &b, &mut gpu), Err(compute::Error::Unavailable));
            assert_eq!(gpu, [77.0f32; 7]);
        }
    }
}
"#,
    );

    p.exec(&["run", "x.rum"], true);
    p.exec(&["run", "--safe", "x.rum"], true);
    p.exec(&["run", "--profile", "performance", "x.rum"], true);

    let out = p.exec(&["inspect", "kernels", "x.rum"], true);
    let ir: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(ir["max_let_reuse"]["nodes"], 63);
    assert_eq!(ir["neg_only"]["nodes"], 2);
    assert!(ir["neg_only"]["expression"]["Neg"] == "A");
    assert!(ir["blend"]["nodes"].as_u64().unwrap() <= 63);
    assert_eq!(ir["blend"]["type"], "f32");

    p.exec(&["fmt", "x.rum"], true);
    let formatted = fs::read_to_string(p.0.join("x.rum")).unwrap();
    assert!(formatted.contains("@kernel") && formatted.contains("@noalloc"));
    p.exec(&["fmt", "x.rum"], true);
    assert_eq!(formatted, fs::read_to_string(p.0.join("x.rum")).unwrap());
}

#[test]
fn kernel_10_diagnostics() {
    let cases = [
        // R4001: malformed let / binding / statement structure
        ("@kernel fn f(a:f32,b:f32)->f32{let mut x=a; x+b}", "R4001"),
        ("@kernel fn f(a:f32,b:f32)->f32{let (x,y)=(a,b); x}", "R4001"),
        ("@kernel fn f(a:f32,b:f32)->f32{let x:i32=a; x}", "R4001"),
        ("@kernel fn f(a:f32,b:f32)->f32{let x:f64=a; x}", "R4001"),
        ("@kernel fn f(a:f32,b:f32)->f32{let x; a}", "R4001"),
        (
            "@kernel fn f(a:f32,b:f32)->f32{let Some(x)=Some(a) else {return a}; x}",
            "R4001",
        ),
        (
            "@kernel fn f(a:f32,b:f32)->f32{#[allow(unused)] let x=a; x}",
            "R4001",
        ),
        (
            "@kernel fn f(a:f32,b:f32)->f32{let x=a; let x=b; x}",
            "R4001",
        ),
        ("@kernel fn f(a:f32,b:f32)->f32{let a=b; a}", "R4001"),
        ("@kernel fn f(a:f32,b:f32)->f32{let _=a; a}", "R4001"),
        ("@kernel fn f(a:f32,b:f32)->f32{let ref x=a; x}", "R4001"),
        ("@kernel fn f(a:f32,b:f32)->f32{a+b;}", "R4001"),
        ("@kernel fn f(a:f32,b:f32)->f32{}", "R4001"),
        ("@kernel fn f(a:f32,b:f32)->f32{let x=a; b+a; x}", "R4001"),
        // R4002: unsupported literals, unary ops, calls, divisions
        ("@kernel fn f(a:f32,b:f32)->f32{1e40f32}", "R4002"),
        ("@kernel fn f(a:f32,b:f32)->f32{1e40}", "R4002"),
        ("@kernel fn f(a:f32,b:f32)->f32{2}", "R4002"),
        ("@kernel fn f(a:f32,b:f32)->f32{2i32}", "R4002"),
        ("@kernel fn f(a:f32,b:f32)->f32{2f64}", "R4002"),
        ("@kernel fn f(a:f32,b:f32)->f32{0x2f32}", "R4002"),
        ("@kernel fn f(a:f32,b:f32)->f32{1.0f64}", "R4002"),
        ("@kernel fn f(a:f32,b:f32)->f32{a/b}", "R4002"),
        ("@kernel fn f(a:f32,b:f32)->f32{foo(a)}", "R4002"),
        ("@kernel fn f(a:f32,b:f32)->f32{!a}", "R4002"),
        ("@kernel fn f(a:f32,b:f32)->f32{let u=a/b; a}", "R4002"),
        ("@kernel fn f(a:f32,b:f32)->f32{#[cfg(unix)] 1.0}", "R4002"),
        ("@kernel fn f(a:f32,b:f32)->f32{f32::INFINITY}", "R4002"),
        ("@kernel fn f(a:f32,b:f32)->f32{f32::NAN}", "R4002"),
        // R4003: complexity > 63 expanded nodes via let reuse or unused binding
        (
            "@kernel fn f(a:f32,b:f32)->f32{let x1=a+b; let x2=x1+x1; let x3=x2+x2; let x4=x3+x3; let x5=x4+x4; let x6=x5+x5; x6}",
            "R4003",
        ),
        (
            "@kernel fn f(a:f32,b:f32)->f32{let x1=a+b; let x2=x1+x1; let x3=x2+x2; let x4=x3+x3; let x5=x4+x4; let big=x5+x5; a}",
            "R4003",
        ),
    ];
    for (src, code) in cases {
        let errs = rum_compiler::frontend(src).err().unwrap_or_else(|| {
            panic!("expected {code} for {src}");
        });
        assert_eq!(errs[0]["code"], code, "{src}: {errs:?}");
    }

    // 62 unary Neg ops + 1 leaf == 63 nodes (OK, including with @noalloc); 63 unary Neg ops + 1 leaf == 64 (R4003).
    let negs = |n| format!("@kernel fn f(a:f32,b:f32)->f32{{{}a}}", "-".repeat(n));
    let negs_noalloc = |n| {
        format!(
            "@kernel @noalloc fn f(a:f32,b:f32)->f32{{{}a}}",
            "-".repeat(n)
        )
    };
    assert_eq!(
        rum_compiler::frontend(&negs(62)).unwrap().kernels["f"]["nodes"],
        63
    );
    assert_eq!(
        rum_compiler::frontend(&negs_noalloc(62)).unwrap().kernels["f"]["nodes"],
        63
    );
    assert_eq!(
        rum_compiler::frontend(&negs(63)).err().unwrap()[0]["code"],
        "R4003"
    );

    // Unused valid let binding is validated and still allowed.
    let ok = rum_compiler::frontend("@kernel fn f(a:f32,b:f32)->f32{let t=2.0f32*b; -a}").unwrap();
    assert_eq!(ok.kernels["f"]["nodes"], 2);
}

#[test]
fn kernel_shadowed_f32_type_rejected() {
    let p = Project::new();
    p.put(
        r#"
#[allow(non_camel_case_types)]
type f32 = i32;
@kernel
fn bad(x: f32, y: f32) -> f32 = x + y;
fn main() {}
"#,
    );
    p.exec(&["check", "x.rum"], false);
}
