use std::{
    fs,
    path::PathBuf,
    process::{Command, Output},
    sync::atomic::{AtomicUsize, Ordering},
};
const RUM: &str = env!("CARGO_BIN_EXE_rum");
const RUMC: &str = env!("CARGO_BIN_EXE_rumc");
const BARREL: &str = env!("CARGO_BIN_EXE_barrel");
struct Project(PathBuf);
impl Project {
    fn new() -> Self {
        static ID: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "rum-test-{}-{}",
            std::process::id(),
            ID.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }
    fn exec(&self, bin: &str, args: &[&str], ok: bool) -> Output {
        let out = Command::new(bin)
            .args(args)
            .current_dir(&self.0)
            .output()
            .unwrap();
        assert_eq!(out.status.success(), ok, "{bin} {args:?} {out:?}");
        out
    }
    fn put(&self, text: &str) {
        fs::write(self.0.join("x.rum"), text).unwrap()
    }
}
impl Drop for Project {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap()
    }
}
#[test]
fn reject_invalid() {
    let p = Project::new();
    for (src, code) in [
        ("fn main( {", "R0001"),
        ("fn main(){let x = ;}", "R0002"),
        ("fn main(){let x:bool=1;}", "E0308"),
        ("fn main(){let x=1;x=2;}", "E0384"),
        ("fn main(){let x=String::new();drop(x);drop(x);}", "E0382"),
        (
            "fn main(){let x=String::new();let y=&x;drop(x);println!(\"{y}\");}",
            "E0505",
        ),
        (
            "fn main(){let mut x=0;let a=&mut x;let b=&mut x;*a=*b;}",
            "E0499",
        ),
        ("fn main(){let a:i32;println!(\"{a}\");}", "E0381"),
        (
            "fn main(){let x=std::rc::Rc::new(1);std::thread::spawn(move || drop(x));}",
            "E0277",
        ),
        (
            "fn main(){let a=[1];println!(\"{}\",a[1]);}",
            "unconditional_panic",
        ),
        ("fn main(){let p=0 as *const i32;let _=*p;}", "E0133"),
        ("fn main(){match Some(1){Some(_)=>()}}", "E0004"),
        (
            "@budget(heap:0) fn main(){alloc()} fn alloc(){let _v=::std::vec![1u8;1];}",
            "R3003",
        ),
        ("@budget(heap:0) fn main(){main()}", "R3002"),
        ("@budget(stack:42) fn main(){}", "R3001"),
        ("@budget(iterations:2) fn main(){for _ in 0..3{}}", "R3003"),
    ] {
        p.put(src);
        let result = p.exec(RUM, &["check", "x.rum", "--format", "json"], false);
        let d: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
        assert!(
            d.as_array()
                .unwrap()
                .iter()
                .any(|v| v["code"] == code && v["line"] == 1),
            "{src}: {d}"
        );
    }
}
#[test]
fn executable_examples() {
    let p = Project::new();
    for entry in fs::read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/examples")).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|x| x == "rum") {
            p.exec(RUM, &["run", path.to_str().unwrap()], true);
        }
    }
}
#[test]
fn c_abi() {
    let p = Project::new();
    p.exec(
        RUMC,
        &[
            concat!(env!("CARGO_MANIFEST_DIR"), "/examples/ffi.rum"),
            "--crate-type",
            "staticlib",
            "-o",
            "librum.a",
        ],
        true,
    );
    p.exec(
        RUMC,
        &[
            concat!(env!("CARGO_MANIFEST_DIR"), "/examples/ffi.rum"),
            "--emit",
            "header",
            "-o",
            "rum.h",
        ],
        true,
    );
    fs::write(
        p.0.join("caller.c"),
        "#include \"rum.h\"\nint main(void){return rum_twice(21)!=42;}",
    )
    .unwrap();
    p.exec(
        "cc",
        &[
            "caller.c",
            "librum.a",
            "-lpthread",
            "-ldl",
            "-lm",
            "-o",
            "caller",
        ],
        true,
    );
    p.exec("./caller", &[], true);
}
#[test]
fn cache_and_emissions() {
    let p = Project::new();
    p.put("fn main(){println!(\"ok\");}");
    let first = p.exec(RUM, &["run", "x.rum"], true);
    assert_eq!(first.stdout, b"ok\n");
    let entry = fs::read_dir(p.0.join(".rum/build"))
        .unwrap()
        .flatten()
        .map(|e| e.path().join("unit.rs"))
        .find(|f| f.exists())
        .unwrap();
    fs::write(entry, "compile_error!(\"stale\");").unwrap();
    p.exec(RUM, &["run", "x.rum"], true);
    for kind in ["ast", "hir", "mir", "llvm-ir", "obj", "asm"] {
        p.exec(RUMC, &["x.rum", "--emit", kind, "-o", kind], true);
        assert!(p.0.join(kind).metadata().unwrap().len() > 0);
    }
    for profile in ["size", "deterministic", "performance"] {
        p.exec(
            RUM,
            &["run", "x.rum", "--target", "native", "--profile", profile],
            true,
        );
    }
}
#[test]
fn tooling() {
    let p = Project::new();
    p.exec(RUM, &["init"], true);
    p.exec(RUM, &["run"], true);
    p.exec(RUM, &["lint"], true);
    p.exec(RUM, &["doc"], true);
    p.put("fn main(){let mut x=1;assert_eq!(x,1);}");
    p.exec(RUM, &["fix", "--safe", "x.rum"], true);
    assert!(!fs::read_to_string(p.0.join("x.rum"))
        .unwrap()
        .contains("mut"));
    p.put(include_str!("../examples/checksum.rum"));
    for q in [
        "types",
        "resources",
        "dependencies",
        "ownership",
        "callgraph",
    ] {
        let out = p.exec(RUM, &["inspect", q, "x.rum"], true);
        serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap();
    }
    p.exec(RUM, &["fmt", "x.rum"], true);
    p.exec(RUM, &["test", "x.rum"], true);
    p.exec(RUM, &["clean"], true);
    assert!(!p.0.join(".rum/build").exists());
}
#[test]
fn packages() {
    let p = Project::new();
    p.exec(RUM, &["init"], true);
    fs::create_dir_all(p.0.join("math/src")).unwrap();
    fs::write(
        p.0.join("math/Rum.toml"),
        "[package]\nname='math'\nversion='1.0.0'\n",
    )
    .unwrap();
    let lib = p.0.join("math/src/lib.rum");
    fs::write(&lib, "@budget(heap:0) pub fn sum(a:i32,b:i32)->i32{a+b}").unwrap();
    p.exec(BARREL, &["add", "math"], true);
    let main = p.0.join("src/main.rum");
    fs::write(&main, "fn main(){assert_eq!(math::sum(21,21),42);}").unwrap();
    p.exec(RUM, &["run"], true);
    fs::write(&main, "extern crate self as std; fn main(){}").unwrap();
    p.exec(RUM, &["check"], false);
    fs::write(
        &main,
        "#![allow(overflowing_literals)] fn main(){math::count();}",
    )
    .unwrap();
    fs::write(
        &lib,
        "@budget(iterations:0) pub fn count(){for _ in 255i8..10i8{}}",
    )
    .unwrap();
    p.exec(BARREL, &["audit"], false);
    p.exec(BARREL, &["update"], true);
    p.exec(RUM, &["check"], false);
}
#[test]
fn token_stress() {
    let s="// 🥃\n@budget(heap:0 /* π */) fn f(){}\n@budget(heap:0) fn g(){} fn main(){println!(\"@budget(x:2)\");}";
    let u = rum_compiler::frontend(s).unwrap();
    assert!(u.source.contains("@budget(x:2)"));
    syn::parse_file(&u.source).unwrap();
    let mut x = 53u32;
    for _ in 0..5000 {
        let mut src = String::new();
        for _ in 0..(x % 60) + 1 {
            x = x.wrapping_mul(1664525).wrapping_add(1013904223);
            src.push(b"fn a@budget{}[]()+-*;:1234\"#!=/"[x as usize % 30] as char)
        }
        let _ = rum_compiler::frontend(&src);
    }
}

#[test]
fn pinned_checks_invalidate_on_source_and_external_changes() {
    let p = Project::new();
    let resolved = Command::new("rustup")
        .args(["which", "rustc"])
        .output()
        .unwrap();
    assert!(resolved.status.success());
    let compiler = String::from_utf8(resolved.stdout).unwrap();
    let check = || {
        Command::new(RUM)
            .current_dir(&p.0)
            .env("RUM_RUSTC", compiler.trim())
            .args(["check", "x.rum", "--format", "json"])
            .output()
            .unwrap()
    };
    p.put("fn main(){println!(\"ok\");}");
    assert!(check().status.success());
    let receipt = fs::read_dir(p.0.join(".rum/build"))
        .unwrap()
        .flatten()
        .map(|e| e.path().join("checked.sha256"))
        .find(|f| f.exists())
        .unwrap();
    assert_eq!(fs::read_to_string(&receipt).unwrap().len(), 64);
    assert_eq!(check().stdout, b"[]\n");
    p.put("fn main(){let x: i32=false;}");
    assert!(!check().status.success());
    p.put("@budget(heap:0) fn main(){let _=::std::vec![0u8;1];}");
    assert!(!check().status.success());
    let aux = p.0.join("other");
    fs::write(&aux, "ok").unwrap();
    p.put(&format!("fn main(){{let _=include_str!({aux:?});}}"));
    assert!(check().status.success());
    fs::remove_file(aux).unwrap();
    assert!(!check().status.success());
}

#[test]
fn kernel_diagnostics() {
    for (src, code) in [
        ("@kernel fn f(a:f32,b:f32)->f32{a/b}", "R4002"),
        ("@kernel fn f(a:f32,b:f32)->f32{other(a,b)}", "R4002"),
        ("@kernel fn f(a:f32,b:f32)->f32{a+z}", "R4002"),
        ("@kernel fn f(a:i32,b:f32)->f32{b}", "R4001"),
        ("@kernel fn f(a:f32,b:f32)->f32{let mut z=a; z+b}", "R4001"),
        ("@kernel fn f(a:f32,b:f32)->f32{a+#[cfg(unix)] b}", "R4002"),
        ("@kernel unsafe fn f(a:f32,b:f32)->f32{a+b}", "R4001"),
        ("@kernel @kernel fn f(a:f32,b:f32)->f32{a+b}", "R4001"),
        ("@noalloc fn bad(){let _v=::std::vec![1u8;1];}", "R3003"),
    ] {
        let errors = rum_compiler::frontend(src).err().unwrap();
        assert_eq!(errors[0]["code"], code, "{src}: {errors:?}");
    }
    let make = |n| format!("@kernel fn f(a:f32,b:f32)->f32{{{}b}}", "a+".repeat(n));
    assert_eq!(
        rum_compiler::frontend(&make(31)).unwrap().kernels["f"]["nodes"],
        63
    );
    assert_eq!(
        rum_compiler::frontend(&make(32)).err().unwrap()[0]["code"],
        "R4003"
    );
    let pat = "fn f(){match v { x @ kernel(_) => (), _ => () }}";
    assert_eq!(rum_compiler::normalized(pat).unwrap(), pat);
}

#[test]
fn kernel_lowering() {
    let p = Project::new();
    p.put(r#"
@kernel
@noalloc
fn combine(x:f32, y:f32)->f32 { (x-y)*(x+y) }
fn main(){
    let mut dst=[99.;5];
    let a=[1.,-2.,0.5,-0.,f32::from_bits(1)];
    let b=[3.,0.5,1.,0.,1.];
    assert_eq!(combine::run(&a[..4],&b,&mut dst), Err(compute::Error::Length));
    assert_eq!(dst,[99.;5]);
    assert_eq!(combine::run(&[],&[],&mut []),Ok(compute::Target::Cpu));
    assert_eq!(combine::dispatch(compute::Target::Auto,&a,&b,&mut dst),Ok(compute::Target::Cpu));
    for i in 0..5 {assert_eq!(dst[i].to_bits(),combine(a[i],b[i]).to_bits());}
    let mut compare=[0.;5];
    compute::dispatch(compute::Target::Cpu,combine::EXPR,&a,&b,&mut compare).unwrap();
    assert_eq!(compare,dst);
    if std::env::var_os("REQUIRE_METAL").is_some(){
        assert_eq!(combine::dispatch(compute::Target::Metal,&a,&b,&mut compare),Ok(compute::Target::Metal));
        assert_eq!(compare,dst);
    }
}"#);
    p.exec(RUM, &["run", "x.rum"], true);
    let out = p.exec(RUM, &["inspect", "kernels", "x.rum"], true);
    let ir: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(ir["combine"]["nodes"], 7);
    p.exec(RUM, &["fmt", "x.rum"], true);
    let formatted = fs::read_to_string(p.0.join("x.rum")).unwrap();
    assert!(formatted.contains("@kernel") && formatted.contains("@noalloc"));
    p.exec(RUM, &["fmt", "x.rum"], true);
    assert_eq!(formatted, fs::read_to_string(p.0.join("x.rum")).unwrap());
    p.exec(RUM, &["run", "x.rum", "--profile", "performance"], true);
}

#[test]
fn safety_flags() {
    let p = Project::new();
    p.put("#![allow(unsafe_op_in_unsafe_fn)] unsafe fn read(p:*const u8)->u8{*p} fn main(){}");
    p.exec(RUM, &["check", "x.rum"], false);
    p.put("unsafe fn read(p:*const u8)->u8{unsafe{*p}} fn main(){assert_eq!(unsafe{read(&3)},3)}");
    p.exec(RUM, &["run", "x.rum"], true);
    p.exec(RUM, &["check", "--safe", "x.rum"], false);
    p.put("fn main(){println!(\"safe\");}");
    p.exec(RUM, &["run", "--safe", "x.rum"], true);
    for example in [
        include_str!("../examples/kernel.rum"),
        include_str!("../examples/simd.rum"),
    ] {
        p.put(example);
        p.exec(RUM, &["run", "--safe", "x.rum"], true);
    }
    p.put("#![allow(unconditional_panic)] fn main(){let a=[1];println!(\"{}\",a[3]);}");
    p.exec(RUM, &["check", "x.rum"], false);
}

#[test]
fn expression_bodies() {
    let p = Project::new();
    let src = r#"
// Unicode 🥃 and nested delimiters
@noalloc
fn square(x:i32)->i32 = x * x;
fn id<T>(x:T)->T = x;
fn label()->&'static str = "fn a() = 1;";
fn main(){
    assert_eq!(label(),"fn a() = 1;");
    assert_eq!(id(square(6)),36);
}
"#;
    p.put(src);
    p.exec(RUM, &["run", "x.rum"], true);
    p.exec(RUM, &["fmt", "x.rum"], true);
    p.exec(RUM, &["run", "x.rum"], true);
    for bad in ["fn f() = ;", "fn f() = 1", "fn f() = 1 2;"] {
        assert!(rum_compiler::frontend(bad).is_err());
    }
    p.put("@noalloc fn f()->u8 = ::std::vec![1u8;1][0]; fn main(){}");
    p.exec(RUM, &["check", "x.rum"], false);
}

#[test]
fn kernel_raw_names_and_late_parse_errors() {
    let u = rum_compiler::frontend("@kernel fn energy(r#x:f32,y:f32)->f32 = x+r#y;").unwrap();
    assert_eq!(
        u.kernels["energy"]["expression"]["Add"],
        serde_json::json!(["A", "B"])
    );
    let duplicate = rum_compiler::frontend("@kernel fn f(x:f32,r#x:f32)->f32 = x+x;")
        .err()
        .unwrap();
    assert_eq!(duplicate[0]["code"], "R4001");
    let malformed = rum_compiler::frontend("fn answer()->i32 = 42;\nfn broken(){let a = ;}")
        .err()
        .unwrap();
    assert_eq!(malformed[0]["line"], 2);
}

#[test]
fn exact_resource_bounds() {
    let p = Project::new();
    let src = r#"
@budget(heap: 80, iterations: 5, calls: 5)
fn work() {
    for _ in -2i32..=2 {
        r#alloc();
    }
}
fn alloc() {
    let _v = ::std::vec![1.0f32; 4];
}
fn main() { work(); }
"#;
    p.put(src);
    p.exec(RUM, &["run", "x.rum"], true);
    let out = p.exec(RUM, &["inspect", "resources", "x.rum"], true);
    let r: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(r["work"]["heap"], 80);
    assert_eq!(r["work"]["iterations"], 5);
    assert_eq!(r["work"]["calls"], 5);
    for (from, to) in [
        ("80", "79"),
        ("iterations: 5", "iterations: 4"),
        ("calls: 5", "calls: 4"),
    ] {
        p.put(&src.replace(from, to));
        let fail = p.exec(RUM, &["check", "x.rum", "--format", "json"], false);
        let r: serde_json::Value = serde_json::from_slice(&fail.stdout).unwrap();
        assert_eq!(r[0]["code"], "R3003");
    }
}
