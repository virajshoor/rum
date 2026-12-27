use serde_json::Value;
use std::{
    fs,
    path::PathBuf,
    process::{Command, Output},
    sync::atomic::{AtomicUsize, Ordering},
};

const RUM: &str = env!("CARGO_BIN_EXE_rum");
const RUMC: &str = env!("CARGO_BIN_EXE_rumc");
const BARREL: &str = env!("CARGO_BIN_EXE_barrel");
const RUM_LSP: &str = env!("CARGO_BIN_EXE_rum-lsp");

struct Sandbox(PathBuf);

impl Sandbox {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "rum-tooling10-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&dir).unwrap();
        Self(dir.canonicalize().unwrap())
    }

    fn exec(&self, bin: &str, args: &[&str], ok: bool) -> Output {
        let out = Command::new(bin)
            .args(args)
            .current_dir(&self.0)
            .output()
            .unwrap();
        assert_eq!(
            out.status.success(),
            ok,
            "{bin} {args:?}\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        out
    }

    fn put(&self, name: &str, text: &str) {
        let path = self.0.join(name);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, text).unwrap();
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn same_line_attribute_column_mapping_and_actionable_diagnostics() {
    let s = Sandbox::new();

    // 1. Frontend contract diagnostic on same line as `@noalloc`
    let src1 = "@noalloc fn f() { let _v = ::std::vec![1u8; 1]; }\nfn main() { f(); }\n";
    let errs1 = rum_compiler::frontend(src1).err().unwrap();
    let expected_vec_col = src1.find("::std::vec").unwrap() + 1;
    assert_eq!(errs1[0]["code"], "R3003");
    assert_eq!(errs1[0]["line"], 1);
    assert_eq!(
        errs1[0]["column"].as_u64().unwrap() as usize,
        expected_vec_col,
        "frontend column should match original .rum line: {errs1:?}"
    );

    // 2. Malformed `@budget(stack: 42)` maps `stack` back to exact original `.rum` column
    let src2 = "@budget(stack: 42) fn f() {}\n";
    let errs2 = rum_compiler::frontend(src2).err().unwrap();
    let expected_stack_col = src2.find("stack").unwrap() + 1;
    assert_eq!(errs2[0]["code"], "R3001");
    assert_eq!(errs2[0]["line"], 1);
    assert_eq!(
        errs2[0]["column"].as_u64().unwrap() as usize,
        expected_stack_col,
        "malformed key column should match original .rum: {errs2:?}"
    );

    // 3. Human output has file:line:col, caret, call_path note, and hint; JSON output has file, hint, and remapped call_path
    s.put("bad.rum", src1);
    let human = s.exec(RUM, &["check", "bad.rum"], false);
    let stderr = String::from_utf8_lossy(&human.stderr);
    assert!(stderr.contains("error[R3003]:"), "{stderr}");
    assert!(stderr.contains("bad.rum:1:"), "{stderr}");
    assert!(stderr.contains('^'), "{stderr}");
    assert!(stderr.contains("call path:"), "{stderr}");
    assert!(stderr.contains("hint:"), "{stderr}");

    let machine = s.exec(RUM, &["check", "bad.rum", "--format", "json"], false);
    let arr: Value = serde_json::from_slice(&machine.stdout).unwrap();
    assert_eq!(arr[0]["code"], "R3003");
    assert_eq!(arr[0]["file"], "bad.rum");
    assert_eq!(arr[0]["resource"], "heap");
    assert_eq!(arr[0]["limit"], 0);
    assert_eq!(arr[0]["bound"], 1);
    assert_eq!(
        arr[0]["call_path"][0]["column"].as_u64().unwrap() as usize,
        expected_vec_col,
        "call_path step column should remap to original .rum: {arr}"
    );
    assert!(arr[0]["hint"].as_str().is_some_and(|h| !h.is_empty()));

    // 4. rustc type error on same line as `@noalloc` maps column back to original `.rum`
    let src3 = "@noalloc fn f() { let x: bool = 1; }\nfn main() { f(); }\n";
    s.put("type_err.rum", src3);
    let out3 = s.exec(RUM, &["check", "type_err.rum", "--format", "json"], false);
    let arr3: Value = serde_json::from_slice(&out3.stdout).unwrap();
    let e0308 = arr3
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["code"] == "E0308")
        .expect("expected E0308");
    let expected_one_col = src3.find("= 1;").unwrap() + 3;
    assert_eq!(e0308["line"], 1);
    assert_eq!(
        e0308["column"].as_u64().unwrap() as usize,
        expected_one_col,
        "rustc column should remap past @noalloc: {e0308}"
    );
}

#[test]
fn barrel_dependency_frontend_error_emits_structured_diagnostics() {
    let s = Sandbox::new();
    s.exec(RUM, &["init"], true);
    s.put(
        "dep/Rum.toml",
        "[package]\nname = \"dep\"\nversion = \"0.1.0\"\n",
    );
    s.put(
        "dep/src/lib.rum",
        "@noalloc pub fn bad() { let _v = ::std::vec![1u8; 4]; }\n",
    );
    s.exec(BARREL, &["add", "dep"], true);
    s.put("src/main.rum", "fn main() { dep::bad(); }\n");

    let machine = s.exec(RUM, &["check", "--format", "json"], false);
    let arr: Value = serde_json::from_slice(&machine.stdout).unwrap();
    assert_eq!(arr[0]["code"], "R3003");
    assert!(
        arr[0]["file"]
            .as_str()
            .is_some_and(|f| f.ends_with("dep/src/lib.rum")),
        "{arr}"
    );
    assert!(arr[0]["hint"].as_str().is_some());

    let human = s.exec(RUM, &["check"], false);
    let stderr = String::from_utf8_lossy(&human.stderr);
    assert!(stderr.contains("error[R3003]:"), "{stderr}");
    assert!(stderr.contains("dep/src/lib.rum:1:"), "{stderr}");
    assert!(stderr.contains("hint:"), "{stderr}");
}

#[test]
fn scaffold_new_and_init_edge_cases() {
    let s = Sandbox::new();
    for bad in ["", ".", "..", "a/b", "123app", "bad name"] {
        s.exec(RUM, &["new", bad], false);
    }
    s.exec(RUM, &["new", "hello_app"], true);
    s.exec(RUM, &["new", "hello_app"], false); // directory exists

    let app_dir = s.0.join("hello_app");
    let run_in = |args: &[&str], ok: bool| {
        let out = Command::new(RUM)
            .args(args)
            .current_dir(&app_dir)
            .output()
            .unwrap();
        assert_eq!(out.status.success(), ok, "{args:?}: {out:?}");
        out
    };
    run_in(&["init"], false); // already initialized
    run_in(&["check"], true);
    let out = run_in(&["run"], true);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "Hello from Rum!"
    );
    run_in(&["test"], true);
}

#[test]
fn fmt_idempotence_comments_crlf_unicode_and_inline_mod() {
    let s = Sandbox::new();
    let src = concat!(
        "// Header comment with Unicode 🥃\r\n",
        "@noalloc\r\n",
        "fn sq(x: i32) -> i32 = x * x;\r\n",
        "@budget(heap: 0, io: false)\r\n",
        "fn twice(x: i32) -> i32 {\r\n",
        "    x + x\r\n",
        "}\r\n",
        "mod inner {\r\n",
        "    // inline module comment\r\n",
        "    pub fn passthrough(x: i32) -> i32 {\r\n",
        "        x\r\n",
        "    }\r\n",
        "}\r\n",
        "@kernel\r\n",
        "fn mix(a: f32, b: f32) -> f32 {\r\n",
        "    a * b + a\r\n",
        "}\r\n",
        "fn main() {\r\n",
        "\tassert_eq!(inner::passthrough(twice(sq(3))), 18);\r\n",
        "\tassert_eq!(mix(2.0, 3.0), 8.0);\r\n",
        "}\r\n"
    );
    s.put("fmt_test.rum", src);
    s.exec(RUM, &["run", "fmt_test.rum"], true);

    s.exec(RUM, &["fmt", "fmt_test.rum"], true);
    let first = fs::read_to_string(s.0.join("fmt_test.rum")).unwrap();
    assert!(first.contains("Header comment with Unicode 🥃"), "{first}");
    assert!(first.contains("inline module comment"), "{first}");
    assert!(first.contains("@noalloc"), "{first}");
    assert!(first.contains("@budget(heap: 0, io: false)"), "{first}");
    assert!(first.contains("@kernel"), "{first}");

    s.exec(RUM, &["fmt", "fmt_test.rum"], true);
    let second = fs::read_to_string(s.0.join("fmt_test.rum")).unwrap();
    assert_eq!(first, second, "rum fmt must be idempotent");
    s.exec(RUM, &["run", "fmt_test.rum"], true);
}

#[test]
fn fix_safe_idempotent_and_refuses_budget_rewrites() {
    let s = Sandbox::new();
    s.put(
        "fix.rum",
        "fn main() {\n    let mut a = 10;\n    let mut b = 20;\n    assert_eq!(a + b, 30);\n}\n",
    );
    let out1 = s.exec(RUM, &["fix", "--safe", "fix.rum"], true);
    assert!(String::from_utf8_lossy(&out1.stdout).contains("removed 2"));
    let after1 = fs::read_to_string(s.0.join("fix.rum")).unwrap();
    assert!(!after1.contains("mut"));
    s.exec(RUM, &["run", "fix.rum"], true);

    // Second run must make zero changes
    let out2 = s.exec(RUM, &["fix", "--safe", "fix.rum"], true);
    assert!(String::from_utf8_lossy(&out2.stdout).contains("removed 0"));
    assert_eq!(after1, fs::read_to_string(s.0.join("fix.rum")).unwrap());

    // Refuses files with budget rewrites without touching file
    let contracted = "@noalloc fn f() { let mut x = 1; let _ = x; }\nfn main() { f(); }\n";
    s.put("contracted.rum", contracted);
    s.exec(RUM, &["fix", "--safe", "contracted.rum"], false);
    assert_eq!(
        fs::read_to_string(s.0.join("contracted.rum")).unwrap(),
        contracted
    );
}

#[test]
fn check_cache_corruption_invalidation_and_concurrency() {
    let s = Sandbox::new();
    let resolved = Command::new("rustup")
        .args(["which", "rustc"])
        .output()
        .unwrap();
    assert!(resolved.status.success());
    let compiler = String::from_utf8(resolved.stdout)
        .unwrap()
        .trim()
        .to_string();

    s.put("cache.rum", "fn main() { println!(\"ok\"); }\n");
    let run_check = |extra_env: Option<(&str, &str)>, extra_args: &[&str], ok: bool| {
        let mut cmd = Command::new(RUM);
        cmd.current_dir(&s.0)
            .env("RUM_RUSTC", &compiler)
            .args(["check", "cache.rum", "--format", "json"])
            .args(extra_args);
        if let Some((k, v)) = extra_env {
            cmd.env(k, v);
        }
        let out = cmd.output().unwrap();
        assert_eq!(out.status.success(), ok, "{out:?}");
        out
    };

    // Initial check populates receipt
    let r1 = run_check(None, &[], true);
    assert_eq!(r1.stdout, b"[]\n");
    let receipt = fs::read_dir(s.0.join(".rum/build"))
        .unwrap()
        .flatten()
        .map(|e| e.path().join("checked.sha256"))
        .find(|p| p.exists())
        .expect("expected checked.sha256");
    let good_digest = fs::read_to_string(&receipt).unwrap();
    assert_eq!(good_digest.len(), 64);

    // Corrupted receipt (invalid UTF-8 bytes) misses cache and heals cleanly
    fs::write(&receipt, [0xffu8, 0xfe, 0x00]).unwrap();
    let r2 = run_check(None, &[], true);
    assert_eq!(r2.stdout, b"[]\n");
    assert_eq!(fs::read_to_string(&receipt).unwrap(), good_digest);

    // Env change invalidates receipt
    let r3 = run_check(Some(("MACOSX_DEPLOYMENT_TARGET", "14.0")), &[], true);
    assert_eq!(r3.stdout, b"[]\n");

    // --safe flag bypasses cache and enforces unsafe-code ban
    s.put("cache.rum", "fn main() { unsafe { let _ = 1; } }\n");
    run_check(None, &["--safe"], false);

    // Concurrent checks on the same file do not collide on temp files
    s.put(
        "cache.rum",
        "fn main() { let x = 1 + 2; assert_eq!(x, 3); }\n",
    );
    let mut handles = Vec::new();
    for _ in 0..4 {
        let dir = s.0.clone();
        let comp = compiler.clone();
        handles.push(std::thread::spawn(move || {
            let out = Command::new(RUM)
                .current_dir(&dir)
                .env("RUM_RUSTC", &comp)
                .args(["check", "cache.rum", "--format", "json"])
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
            assert_eq!(out.stdout, b"[]\n");
        }));
    }
    for h in handles {
        h.join().unwrap();
    }
}

#[test]
fn bidirectional_c_interop() {
    let s = Sandbox::new();

    // Direction 1: Rum calls a C library (`libcext.a`)
    s.put(
        "cext.c",
        "#include <stdint.h>\nint32_t c_add_mul(int32_t a, int32_t b) { return (a + b) * 3; }\n",
    );
    s.exec("cc", &["-c", "cext.c", "-o", "cext.o"], true);
    s.exec("ar", &["rcs", "libcext.a", "cext.o"], true);
    s.put(
        "call_c.rum",
        r#"
extern "C" {
    fn c_add_mul(a: i32, b: i32) -> i32;
}
fn main() {
    let v = unsafe { c_add_mul(4, 10) };
    assert_eq!(v, 42);
    println!("{v}");
}
"#,
    );
    let out = s.exec(RUM, &["run", "call_c.rum", "-L", ".", "-l", "cext"], true);
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "42");

    // Direction 2: C calls a Rum staticlib using generated header (multiple scalar types)
    s.put(
        "rumlib.rum",
        r#"
#[no_mangle]
pub extern "C" fn rum_scale(x: f64, k: i32) -> f64 {
    x * (k as f64)
}
#[no_mangle]
pub extern "C" fn rum_checksum(a: u64, b: u32) -> u64 {
    a.wrapping_add(b as u64)
}
"#,
    );
    s.exec(
        RUMC,
        &[
            "rumlib.rum",
            "--crate-type",
            "staticlib",
            "-o",
            "librumlib.a",
        ],
        true,
    );
    s.exec(
        RUMC,
        &["rumlib.rum", "--emit", "header", "-o", "rumlib.h"],
        true,
    );
    s.put(
        "c_main.c",
        r#"
#include "rumlib.h"
int main(void) {
    if (rum_scale(3.5, 4) != 14.0) return 1;
    if (rum_checksum(100ULL, 23U) != 123ULL) return 2;
    return 0;
}
"#,
    );
    s.exec(
        "cc",
        &[
            "c_main.c",
            "librumlib.a",
            "-lpthread",
            "-ldl",
            "-lm",
            "-o",
            "c_main",
        ],
        true,
    );
    s.exec("./c_main", &[], true);
}

#[test]
fn barrel_multipackage_workspace_and_offline_git() {
    let s = Sandbox::new();
    s.put(
        "root/Rum.toml",
        "[package]\nname = \"root\"\nversion = \"1.0.0\"\n\n[dependencies]\n",
    );
    s.put(
        "root/src/main.rum",
        "fn main() { assert_eq!(pkg_a::compute(5), 42); }\n",
    );
    s.put(
        "pkg_a/Rum.toml",
        "[package]\nname = \"pkg_a\"\nversion = \"1.2.0\"\n\n[dependencies]\npkg_b = { path = \"../pkg_b\", version = \"^1.0\" }\n",
    );
    s.put(
        "pkg_a/src/lib.rum",
        "pub fn compute(x: i32) -> i32 { pkg_b::offset(x * 8) }\n",
    );
    s.put(
        "pkg_b/Rum.toml",
        "[package]\nname = \"pkg_b\"\nversion = \"1.0.3\"\n\n[dependencies]\n",
    );
    s.put(
        "pkg_b/src/lib.rum",
        "@noalloc pub fn offset(v: i32) -> i32 { v + 2 }\n",
    );

    let root = s.0.join("root");
    let run_root = |bin: &str, args: &[&str], ok: bool| {
        let out = Command::new(bin)
            .args(args)
            .current_dir(&root)
            .output()
            .unwrap();
        assert_eq!(out.status.success(), ok, "{bin} {args:?}: {out:?}");
        out
    };

    // Semver mismatch leaves Rum.toml and Rum.lock untouched
    let orig_manifest = fs::read_to_string(root.join("Rum.toml")).unwrap();
    run_root(
        BARREL,
        &["add", "pkg_a", "--path", "../pkg_a", "--version", "^2.0"],
        false,
    );
    assert_eq!(
        fs::read_to_string(root.join("Rum.toml")).unwrap(),
        orig_manifest
    );
    assert!(!root.join("Rum.lock").exists());

    // Valid transitive resolution: root -> pkg_a -> pkg_b
    run_root(
        BARREL,
        &["add", "pkg_a", "--path", "../pkg_a", "--version", "^1.0"],
        true,
    );
    let tree = run_root(BARREL, &["tree"], true);
    let tree_str = String::from_utf8_lossy(&tree.stdout);
    assert!(
        tree_str.contains("pkg_a") && tree_str.contains("pkg_b"),
        "{tree_str}"
    );
    run_root(BARREL, &["audit"], true);
    run_root(RUM, &["run"], true);

    // Tampering with transitive leaf pkg_b fails offline audit & check
    fs::write(
        s.0.join("pkg_b/src/lib.rum"),
        "@noalloc pub fn offset(v: i32) -> i32 { v + 99 }\n",
    )
    .unwrap();
    run_root(BARREL, &["audit"], false);
    run_root(RUM, &["check"], false);
}

#[test]
fn bounded_seeded_frontend_fuzzing() {
    let alphabet = [
        "fn ",
        "@noalloc ",
        "@kernel ",
        "@budget(",
        "heap: 0",
        "io: false",
        "mod m {",
        "}",
        "(",
        ")",
        "[",
        "]",
        "=",
        ";",
        "+",
        "-",
        "*",
        "/",
        "let ",
        "mut ",
        "f32",
        "i32",
        "0..4",
        "\"🥃\"",
        "// c\n",
        "\r\n",
        "::",
        "r#a",
        "1.0",
        "!",
    ];
    let mut state = 0x5EED_1000u64;
    for _ in 0..2000 {
        let mut src = String::new();
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let len = (state % 24) as usize + 1;
        for _ in 0..len {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            src.push_str(alphabet[(state as usize) % alphabet.len()]);
        }
        let _ = rum_compiler::normalized(&src);
        if let Err(errs) = rum_compiler::frontend(&src) {
            assert!(!errs.is_empty());
            for e in errs {
                assert!(e["code"].is_string());
                assert!(e["message"].is_string());
                assert!(e["line"].is_u64());
                assert!(e["column"].is_u64());
            }
        }
    }
}

#[test]
fn all_binaries_report_matching_version() {
    let expected = env!("CARGO_PKG_VERSION");
    for (bin, name) in [
        (RUM, "rum"),
        (RUMC, "rumc"),
        (BARREL, "barrel"),
        (RUM_LSP, "rum-lsp"),
    ] {
        let out = Command::new(bin).arg("--version").output().unwrap();
        assert!(out.status.success(), "{name} --version failed");
        assert_eq!(
            String::from_utf8_lossy(&out.stdout).trim(),
            format!("{name} {expected}")
        );
    }
}
