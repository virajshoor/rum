use serde_json::Value;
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
            "rum-contracts-10-{}-{}",
            std::process::id(),
            ID.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }

    fn put(&self, text: &str) {
        fs::write(self.0.join("x.rum"), text).unwrap();
    }

    fn check_json(&self, ok: bool) -> Value {
        let out = Command::new(RUM)
            .args(["check", "x.rum", "--format", "json"])
            .current_dir(&self.0)
            .output()
            .unwrap();
        assert_eq!(out.status.success(), ok, "{}", debug_output(&out));
        serde_json::from_slice(&out.stdout).unwrap()
    }

    fn inspect_resources(&self) -> Value {
        let out = Command::new(RUM)
            .args(["inspect", "resources", "x.rum"])
            .current_dir(&self.0)
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", debug_output(&out));
        serde_json::from_slice(&out.stdout).unwrap()
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn debug_output(out: &Output) -> String {
    format!(
        "status={:?}\nstdout={}\nstderr={}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

#[test]
fn inline_module_composition_pass_and_structured_failures() {
    let p = Project::new();
    p.put(
        r#"
mod math {
    pub const COUNT: usize = 3;
    pub mod sub {
        pub fn alloc_pair() {
            let _v = ::std::vec![1.0f32; 2];
        }
    }
    pub fn step(xs: &[u8; COUNT]) -> u64 {
        let mut acc = 0u64;
        for b in xs {
            sub::alloc_pair();
            acc += *b as u64;
        }
        acc
    }
}

@budget(heap: 24, iterations: 3, calls: 4, io: false, blocking: false, device: 0)
fn run(xs: &[u8; math::COUNT]) -> u64 {
    math::step(xs)
}

fn main() {
    let _ = run(&[1, 2, 3]);
}
"#,
    );
    assert_eq!(p.check_json(true), serde_json::json!([]));
    let report = p.inspect_resources();
    assert_eq!(report["run"]["heap"], 24);
    assert_eq!(report["run"]["iterations"], 3);
    assert_eq!(report["run"]["calls"], 4);
    assert_eq!(report["math::step"]["heap"], 24);
    assert_eq!(report["math::sub::alloc_pair"]["heap"], 8);

    // Budget exceeded by 1 byte reports resource, limit, bound, and full call_path.
    p.put(
        r#"
mod math {
    pub const COUNT: usize = 3;
    pub mod sub {
        pub fn alloc_pair() {
            let _v = ::std::vec![1.0f32; 2];
        }
    }
    pub fn step(xs: &[u8; COUNT]) -> u64 {
        let mut acc = 0u64;
        for b in xs {
            sub::alloc_pair();
            acc += *b as u64;
        }
        acc
    }
}

@budget(heap: 23)
fn run(xs: &[u8; math::COUNT]) -> u64 {
    math::step(xs)
}

fn main() {
    let _ = run(&[1, 2, 3]);
}
"#,
    );
    let diags = p.check_json(false);
    let d = &diags[0];
    assert_eq!(d["code"], "R3003");
    assert_eq!(d["resource"], "heap");
    assert_eq!(d["limit"], 23);
    assert_eq!(d["bound"], 24);
    assert_eq!(d["line"], 6);
    assert!(d["message"]
        .as_str()
        .unwrap()
        .contains("run → math::step → math::sub::alloc_pair"));
    let path = d["call_path"].as_array().unwrap();
    assert_eq!(path.len(), 3);
    assert_eq!(path[0]["function"], "run");
    assert_eq!(path[1]["function"], "math::step");
    assert_eq!(path[2]["function"], "math::sub::alloc_pair");
    assert_eq!(path[2]["line"], 6);
    assert_eq!(path[2]["contribution"], 8);

    // Unknown effect inside an inline module propagates through R3002 call_path.
    p.put(
        r#"
mod math {
    pub fn bad() {
        let _s = String::new();
    }
}

@budget(heap: 0)
fn run() {
    math::bad();
}

fn main() {
    run();
}
"#,
    );
    let diags = p.check_json(false);
    let d = &diags[0];
    assert_eq!(d["code"], "R3002");
    assert_eq!(d["line"], 4);
    assert!(d["message"].as_str().unwrap().contains("run → math::bad"));
    let path = d["call_path"].as_array().unwrap();
    assert_eq!(path.len(), 2);
    assert_eq!(path[0]["function"], "run");
    assert_eq!(path[0]["line"], 10);
    assert_eq!(path[1]["function"], "math::bad");
    assert_eq!(path[1]["line"], 4);
    assert!(path[1]["contribution"].is_null());

    // self:: path inside root and inside inline module works.
    p.put(
        r#"
mod math {
    pub fn leaf() {}
    pub fn call_self() {
        self::leaf();
    }
}
@budget(calls: 2)
fn run() {
    self::math::call_self();
}
fn main() { run(); }
"#,
    );
    assert_eq!(p.check_json(true), serde_json::json!([]));
}

#[test]
fn inline_module_soundness_rejections() {
    let p = Project::new();
    // Create an external file for out-of-line `mod external;` so even if rustc
    // could load it, contracts MUST reject it before codegen.
    fs::write(p.0.join("external.rum"), "pub fn sneaky() {}").unwrap();
    fs::write(p.0.join("external.rs"), "pub fn sneaky() {}").unwrap();

    for src in [
        "mod external;\n@budget(heap: 0)\nfn main() {}",
        "mod m { use std::io; }\n@budget(heap: 0)\nfn main() {}",
        "mod m { extern crate std as s; }\n@budget(heap: 0)\nfn main() {}",
        "mod m { trait T {} }\n@budget(heap: 0)\nfn main() {}",
        "mod m { struct S; impl S {} }\n@budget(heap: 0)\nfn main() {}",
        "mod m { macro_rules! k { () => {} } }\n@budget(heap: 0)\nfn main() {}",
        "#[macro_use]\nmod m {}\n@budget(heap: 0)\nfn main() {}",
        "#[cfg(false)]\nmod m {}\n@budget(heap: 0)\nfn main() {}",
        "mod m { #![cfg(all())] }\n@budget(heap: 0)\nfn main() {}",
        "mod m { pub fn f() {} }\nmod r#m { pub fn g() {} }\n@budget(heap: 0)\nfn main() {}",
        "mod m { pub fn f() {} }\n@budget(heap: 0)\nfn main() { let m = 0u8; let _ = m; m::f(); }",
        "mod m { pub fn f() { super::g(); } }\nfn g() {}\n@budget(heap: 0)\nfn main() { m::f(); }",
        "mod m { pub fn f() { crate::g(); } }\nfn g() {}\n@budget(heap: 0)\nfn main() { m::f(); }",
        "mod u8 {}\n@budget(heap: 0)\nfn main() {}",
        "mod m { pub fn f() {} pub fn r#f() {} }\n@budget(heap: 0)\nfn main() {}",
        "mod m { #[allow(dead_code)] pub fn f() {} }\n@budget(heap: 0)\nfn main() {}",
    ] {
        p.put(src);
        let diags = p.check_json(false);
        assert_eq!(diags[0]["code"], "R3002", "{src}: {diags}");
    }
}

#[test]
fn fixed_size_array_loops_and_slice_non_certification() {
    let p = Project::new();
    p.put(
        r#"
@budget(heap: 0, iterations: 28)
fn fixed_loops(a: &[f32; 8], mut b: [u8; 4]) -> f32 {
    let mut sum = 0.0f32;
    for x in a {
        sum += *x;
    }
    b[0] = 2;
    for x in &b {
        sum += *x as f32;
    }
    let local = [1u8, 2, 3, 4];
    for i in 0..local.len() {
        sum += local[i] as f32;
    }
    let ref_arr: &mut [u8; 4] = &mut b;
    for i in 0..ref_arr.len() {
        ref_arr[i] = ref_arr[i] + 1;
    }
    for _ in 0..a.len() {}
    sum
}
fn main() {
    let _ = fixed_loops(&[0.0; 8], [1; 4]);
}
"#,
    );
    assert_eq!(p.check_json(true), serde_json::json!([]));
    let r = p.inspect_resources();
    assert_eq!(r["fixed_loops"]["iterations"], 28);

    // One iteration below the exact bound fails with R3003.
    p.put(
        r#"
@budget(iterations: 7)
fn f(a: &[f32; 8]) {
    for _ in a {}
}
fn main() { f(&[0.0; 8]); }
"#,
    );
    let diags = p.check_json(false);
    assert_eq!(diags[0]["code"], "R3003");
    assert_eq!(diags[0]["resource"], "iterations");
    assert_eq!(diags[0]["limit"], 7);
    assert_eq!(diags[0]["bound"], 8);

    // Slice `&[u8]` is NEVER assigned a known trip count.
    p.put(
        r#"
@budget(iterations: 8)
fn f(s: &[u8]) {
    for _ in s {}
}
fn main() { f(&[1, 2]); }
"#,
    );
    let diags = p.check_json(false);
    assert_eq!(diags[0]["code"], "R3003");
    assert_eq!(diags[0]["resource"], "iterations");
    assert_eq!(diags[0]["limit"], 8);
    assert!(diags[0]["bound"].is_null());

    // Mutable slice annotation or mutable ref coercion cannot keep a fixed length.
    for src in [
        "@budget(iterations: 4) fn f(s: &[u8]) { let mut a: &[u8] = &[1, 2, 3, 4]; a = s; for _ in a {} } fn main() { f(&[1; 10]); }",
        "@budget(iterations: 4) fn f(s: &[u8]) { let mut a = &[1u8, 2, 3, 4]; a = s; for _ in a {} } fn main() { f(&[1; 10]); }",
    ] {
        p.put(src);
        let diags = p.check_json(false);
        assert_eq!(diags[0]["code"], "R3003", "{src}: {diags}");
        assert!(diags[0]["bound"].is_null(), "{src}: {diags}");
    }
}

#[test]
fn checked_constants_and_rejections() {
    let p = Project::new();
    p.put(
        r#"
const N: usize = 16;
const GAIN: f32 = 0.5;
const FLAG: bool = true;
const CH: char = 'x';
const BYTE: u8 = b'A';
const LO: i8 = -2;

@budget(heap: 16, iterations: 36, calls: 0)
fn run(xs: &[f32; N]) -> f32 {
    let mut buf: [u8; N] = [BYTE; N];
    let _v = ::std::vec![0u8; N];
    let mut acc = if FLAG && CH == 'x' { 0.0f32 } else { 1.0f32 };
    for i in 0..N {
        buf[i] = i as u8;
        acc += xs[i] * GAIN;
    }
    for _ in buf {
        acc += 1.0f32;
    }
    for _ in LO..=1 {
        acc += 1.0f32;
    }
    acc
}

fn main() {
    let _ = run(&[1.0; N]);
}
"#,
    );
    assert_eq!(p.check_json(true), serde_json::json!([]));
    let r = p.inspect_resources();
    assert_eq!(r["run"]["heap"], 16);
    assert_eq!(r["run"]["iterations"], 36);

    // Reject non-literal, overflowing, target-ambiguous, attributed, and shadowed constants.
    for src in [
        "const N: usize = 1 + 1;\n@budget(iterations: 2) fn main() { for _ in 0..N {} }",
        "const N: usize = 65536;\n@budget(heap: 0) fn main() { let _a = [0u8; N]; }",
        "const N: u8 = 256;\n@budget(heap: 0) fn main() { let _ = N; }",
        "const N: u8 = 4;\n@budget(heap: 4) fn main() { let _v = ::std::vec![0u8; N]; }",
        "#[cfg(all())] const N: usize = 4;\n@budget(heap: 0) fn main() { let _ = N; }",
        "const N: usize = 4;\n@budget(iterations: 4) fn f(N: usize) { for _ in 0..N {} }\nfn main() { f(10); }",
        "const N: usize = 4;\n@budget(heap: 4) fn main() { let N = 10usize; let _v = ::std::vec![0u8; N]; }",
    ] {
        p.put(src);
        let diags = p.check_json(false);
        assert!(!diags.as_array().unwrap().is_empty(), "{src}");
        assert!(
            matches!(diags[0]["code"].as_str(), Some("R3002" | "R3003")),
            "{src}: {diags}"
        );
    }
}

#[test]
fn all_six_budget_keys_boundaries_and_overflow() {
    let p = Project::new();
    // All 6 keys at 0.
    p.put(
        r#"
@budget(heap: 0, iterations: 0, calls: 0, io: 0, blocking: 0, device: 0)
fn zero() -> u8 { 1 }
fn main() { let _ = zero(); }
"#,
    );
    assert_eq!(p.check_json(true), serde_json::json!([]));

    // Exact match and limit - 1 for heap, iterations, calls.
    p.put(
        r#"
@budget(heap: 8, iterations: 2, calls: 2)
fn exact() {
    for _ in 0..2 {
        alloc();
    }
}
fn alloc() {
    let _v = ::std::vec![0u16; 2];
}
fn main() { exact(); }
"#,
    );
    assert_eq!(p.check_json(true), serde_json::json!([]));

    for (replace_from, replace_to, expected_res, expected_limit, expected_bound) in [
        ("heap: 8", "heap: 7", "heap", 7u64, 8u64),
        ("iterations: 2", "iterations: 1", "iterations", 1u64, 2u64),
        ("calls: 2", "calls: 1", "calls", 1u64, 2u64),
    ] {
        p.put(
            &r#"
@budget(heap: 8, iterations: 2, calls: 2)
fn exact() {
    for _ in 0..2 {
        alloc();
    }
}
fn alloc() {
    let _v = ::std::vec![0u16; 2];
}
fn main() { exact(); }
"#
            .replace(replace_from, replace_to),
        );
        let diags = p.check_json(false);
        assert_eq!(diags[0]["code"], "R3003");
        assert_eq!(diags[0]["resource"], expected_res);
        assert_eq!(diags[0]["limit"], expected_limit);
        assert_eq!(diags[0]["bound"], expected_bound);
    }

    // io, blocking, device reject real I/O even with positive limit (R3002).
    for key in ["io: 100", "blocking: 100", "device: 100"] {
        p.put(&format!("@budget({key}) fn main() {{ println!(\"hi\"); }}"));
        let diags = p.check_json(false);
        assert_eq!(diags[0]["code"], "R3002", "{key}: {diags}");
    }

    // u64::MAX limit accepted; u64::MAX + 1 rejected as R3001.
    p.put(
        r#"
@budget(heap: 18446744073709551615, iterations: 18446744073709551615, calls: 18446744073709551615, io: 18446744073709551615, blocking: 18446744073709551615, device: 18446744073709551615)
fn main() {}
"#,
    );
    assert_eq!(p.check_json(true), serde_json::json!([]));

    p.put("@budget(heap: 18446744073709551616) fn main() {}");
    assert_eq!(p.check_json(false)[0]["code"], "R3001");

    // Overflowing addition/multiplication yields unknown bound (null) even at u64::MAX limit.
    p.put(
        r#"
@budget(heap: 18446744073709551615)
fn main() {
    let _a = ::std::vec![0u8; 18446744073709551615];
    let _b = ::std::vec![0u8; 1];
}
"#,
    );
    let diags = p.check_json(false);
    assert_eq!(diags[0]["code"], "R3003");
    assert_eq!(diags[0]["resource"], "heap");
    assert_eq!(diags[0]["limit"], u64::MAX);
    assert!(diags[0]["bound"].is_null());

    p.put(
        r#"
@budget(heap: 18446744073709551615)
fn main() {
    let _a = ::std::vec![0u16; 9223372036854775808];
}
"#,
    );
    let diags = p.check_json(false);
    assert_eq!(diags[0]["code"], "R3003");
    assert!(diags[0]["bound"].is_null());
}

#[test]
fn adversarial_attrs_raw_idents_and_deep_ast() {
    let p = Project::new();
    for src in [
        "#[cfg(false)] fn helper() {}\n@budget(heap: 0) fn main() {}",
        "#[cfg_attr(all(), allow(dead_code))] struct S;\n@budget(heap: 0) fn main() {}",
        "#[macro_use] extern crate std as s;\n@budget(heap: 0) fn main() {}",
        "@budget(heap: 0) fn main() { let _ = #[cfg(all())] 1u8; }",
        "#[budget(heap = 0)] fn main() { r#b(); }\nfn b() {}\nfn r#b() { let _ = String::new(); }",
        "#[budget(heap = 0)] fn main() { let r#b = 0; b(); }\nfn b() {}",
        "#[budget(heap = 0)] fn main() { let b = 0; r#b(); }\nfn r#b() {}",
        "#[budget(heap = 0)] fn main() {}\n#[budget(heap = 0)] fn r#main() {}",
    ] {
        p.put(src);
        let diags = p.check_json(false);
        assert!(!diags.as_array().unwrap().is_empty(), "{src}");
    }

    // Deep AST nesting returns a clean R3002 error without stack overflow.
    let deep_parens = format!(
        "@budget(heap: 0) fn main() -> u8 {{ {}1u8{} }}",
        "(".repeat(120),
        ")".repeat(120)
    );
    p.put(&deep_parens);
    let diags = p.check_json(false);
    assert_eq!(diags[0]["code"], "R3002");

    let deep_mods = format!(
        "{}@budget(heap: 0) fn main() {{}}",
        "mod m { ".repeat(90) + &"}".repeat(90)
    );
    p.put(&deep_mods);
    let diags = p.check_json(false);
    assert_eq!(diags[0]["code"], "R3002");
}
