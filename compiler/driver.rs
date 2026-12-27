use crate::{barrel, frontend};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};
type Result<T> = std::result::Result<T, String>;
const HELP: &str = "Rum • Write once. Run at the hardware's limit.
rum new NAME | init | clean | fix --safe | --version
rum build|run|check|lint|test|bench|doc|fmt [FILE.rum] [options] [-- args]
rum inspect symbol NAME | types | callgraph | ownership | dependencies | resources | kernels
rum analyse --resources|--contracts|--memory
rumc FILE.rum [--emit ast|hir|header|mir|llvm-ir|asm|obj|metadata|link] [-o PATH]
  --profile dev|performance|size|deterministic   --target native|portable|TRIPLE
  --safe (forbid unsafe code)   --format json   --crate-type bin|lib|staticlib|cdylib   -L PATH   -l LIB";
fn scaffold(root: &Path) -> Result<()> {
    let name = root
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or("invalid project name")?;
    if !name
        .chars()
        .all(|x| x.is_ascii_alphanumeric() || x == '_' || x == '-')
    {
        return Err("invalid project name".into());
    }
    let main = root.join("src/main.rum");
    let manifest = root.join("Rum.toml");
    if manifest.exists() || main.exists() {
        return Err("project already exists".into());
    }
    fs::create_dir_all(root.join("src")).map_err(err)?;
    fs::write(
        manifest,
        format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\n\n[dependencies]\n"),
    )
    .map_err(err)?;
    fs::write(main, "fn main() {\n    println!(\"Hello from Rum!\");\n}\n").map_err(err)
}
fn err(e: impl ToString) -> String {
    e.to_string()
}
fn modules(root: &Path, g: &barrel::Graph) -> Result<String> {
    let mut s = String::new();
    for (name, path) in g.get(root).ok_or("missing dependency graph")? {
        if syn::parse_str::<syn::Ident>(name).is_err() {
            return Err(format!("invalid module name {name}"));
        }
        let src = fs::read_to_string(path).map_err(err)?;
        let u = frontend(&src).map_err(|e| format!("{}: {e:?}", path.display()))?;
        s.push_str(&format!(
            "\npub mod {name} {{\n{}\n{}\n}}",
            u.source,
            modules(path.parent().unwrap().parent().unwrap(), g)?
        ));
    }
    Ok(s)
}
fn display(errors: &[Value], json: bool) {
    if json {
        println!("{}", json!(errors))
    } else {
        for e in errors {
            if let Some(render) = e["rendered"].as_str() {
                eprint!("{render}")
            } else {
                eprintln!(
                    "{}:{} [{}] {}",
                    e["line"], e["column"], e["code"], e["message"]
                )
            }
        }
    }
}
fn write(path: Option<String>, s: String) -> Result<()> {
    if let Some(p) = path {
        fs::write(p, s).map_err(err)
    } else {
        println!("{s}");
        Ok(())
    }
}
pub fn main_entry(compiler: bool) {
    if let Err(e) = run(compiler) {
        if !e.is_empty() {
            eprintln!("rum: {e}")
        }
        std::process::exit(1)
    }
}
fn run(compiler: bool) -> Result<()> {
    let mut args = env::args().skip(1).peekable();
    let action = if compiler
        && args
            .peek()
            .is_some_and(|s| !matches!(s.as_str(), "-h" | "--help" | "--version"))
    {
        "build".into()
    } else {
        args.next().unwrap_or_default()
    };
    let root = env::current_dir().map_err(err)?;
    let dir = root.join(".rum/build");
    match action.as_str() {
        "" | "-h" | "--help" => {
            println!("{HELP}");
            return Ok(());
        }
        "--version" => {
            println!(
                "{} {}",
                if compiler { "rumc" } else { "rum" },
                env!("CARGO_PKG_VERSION")
            );
            return Ok(());
        }
        "new" => {
            let p = root.join(args.next().ok_or("missing project name")?);
            if p.exists() {
                return Err("directory exists".into());
            }
            return scaffold(&p);
        }
        "init" => return scaffold(&root),
        "clean" => {
            if dir.exists() && dir.join(".rum-build").is_file() {
                fs::remove_dir_all(dir).map_err(err)?
            }
            return Ok(());
        }
        "fix" | "run" | "build" | "check" | "test" | "bench" | "lint" | "inspect" | "analyse"
        | "doc" | "fmt" => (),
        _ => return Err(format!("unknown command {action}\n{HELP}")),
    }
    let mut positional = vec![];
    let mut flags = vec![];
    let (mut profile, mut target, mut emit, mut kind) = (
        "dev".to_owned(),
        "portable".to_owned(),
        "link".to_owned(),
        String::new(),
    );
    let (mut file, mut out, mut machine) = (None, None, false);
    while let Some(a) = args.next() {
        let mut value = || {
            args.next()
                .ok_or_else(|| format!("expected value after {a}"))
        };
        match a.as_str() {
            "--" => break,
            "--safe" if action == "fix" => positional.push(a),
            "--safe" if action != "fmt" => flags.extend([
                "-Funsafe-code".to_owned(),
                "--cfg".to_owned(),
                "rum_safe".to_owned(),
            ]),
            "--profile" => profile = value()?,
            "--target" => target = value()?,
            "--emit" => emit = value()?,
            "--crate-type" => kind = value()?,
            "-o" => out = Some(value()?),
            "--format" => {
                if value()? != "json" {
                    return Err("expected json".into());
                }
                machine = true
            }
            "-l" | "-L" => {
                let v = value()?;
                flags.extend([a, v])
            }
            s if s.ends_with(".rum") => file = Some(PathBuf::from(s)),
            _ if matches!(action.as_str(), "inspect" | "analyse") => positional.push(a),
            _ => return Err(format!("unexpected argument {a}")),
        }
    }
    let project = file.is_none() && root.join("Rum.toml").is_file();
    let path = file.unwrap_or_else(|| {
        if root.join("src/main.rum").exists() {
            "src/main.rum".into()
        } else {
            "src/lib.rum".into()
        }
    });
    if kind.is_empty() {
        kind = if path.ends_with("lib.rum") {
            "lib"
        } else {
            "bin"
        }
        .into()
    }
    let src = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let unit = frontend(&src).map_err(|errors| {
        display(&errors, machine);
        String::new()
    })?;
    if action == "fmt" {
        let mut child = Command::new("rustfmt")
            .args(["--edition", "2021", "--config", "skip_children=true"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .map_err(err)?;
        use std::io::Write;
        child
            .stdin
            .take()
            .unwrap()
            .write_all(crate::normalized(&src).unwrap().as_bytes())
            .map_err(err)?;
        let result = child.wait_with_output().map_err(err)?;
        if !result.status.success() {
            return Err("rustfmt failed".into());
        }
        let formatted = String::from_utf8(result.stdout).map_err(err)?;
        let formatted = crate::short::surface(formatted).map_err(err)?;
        frontend(&formatted).map_err(|e| format!("{e:?}"))?;
        return fs::write(path, formatted).map_err(err);
    }
    let graph = if project {
        barrel::graph(&root)?
    } else {
        Default::default()
    };
    if graph.get(&root).is_some_and(|deps| !deps.is_empty())
        && !crate::contracts::trusted_root(&unit.ast)
    {
        return Err(
            "package roots with dependencies must preserve standard name resolution".into(),
        );
    }
    let mut code = unit.source;
    if project {
        code.push_str(&modules(&root, &graph)?)
    }
    if !unit.ast.attrs.iter().any(|a| a.path().is_ident("no_std")) {
        for (name, runtime) in [
            ("compute", include_str!("../runtime/compute.rs")),
            ("simd", include_str!("../runtime/simd.rs")),
        ] {
            if code
                .split(|c: char| !c.is_alphanumeric() && c != '_')
                .any(|word| word == name)
            {
                code.push_str(&format!(
                    "\n#[allow(dead_code)] pub mod {name} {{\n{runtime}\n}}\n"
                ));
            }
        }
    }
    let query = matches!(action.as_str(), "inspect" | "analyse");
    let header = emit == "header";
    let ast_view = emit == "ast";
    let view = matches!(emit.as_str(), "ast" | "hir" | "header");
    if action == "fix"
        && (positional != ["--safe"]
            || !code.starts_with(&src)
            || crate::normalized(&src).map_err(|_| "invalid input")? != src
            || unit
                .resources
                .as_object()
                .unwrap()
                .values()
                .any(|r| !r["contract"].is_null()))
    {
        return Err("fix requires --safe and a source without budget rewrites".into());
    }
    if query || view || matches!(action.as_str(), "check" | "lint" | "fix") {
        emit = "mir".into()
    }
    if action == "bench" {
        profile = "performance".into()
    }
    let pinned = env::var_os("RUM_RUSTC").map(PathBuf::from);
    let rustc = pinned.as_deref().unwrap_or(Path::new("rustc"));
    let mut cmd = Command::new(if action == "doc" {
        Path::new("rustdoc")
    } else {
        rustc
    });
    cmd.args([
        "--edition=2021",
        "-Foverflowing_literals",
        "-Funsafe-op-in-unsafe-fn",
        "-Funconditional-panic",
        "--crate-name",
        "rum_unit",
        "--error-format=json",
        "--crate-type",
        &kind,
    ]);
    if action == "test" {
        cmd.arg("--test");
    }
    if action == "lint" {
        cmd.args(["-D", "warnings"]);
    }
    match profile.as_str() {
        "dev" => {
            cmd.arg("-Cdebuginfo=2");
        }
        "performance" => {
            cmd.args(["-Copt-level=3", "-Ccodegen-units=1", "-Clto=thin"]);
        }
        "size" => {
            cmd.args([
                "-Copt-level=z",
                "-Ccodegen-units=1",
                "-Clto=fat",
                "-Cstrip=symbols",
                "-Cpanic=abort",
            ]);
        }
        "deterministic" => {
            cmd.args(["-Copt-level=2", "-Ccodegen-units=1"])
                .arg(format!("--remap-path-prefix={}=/rum", root.display()));
        }
        _ => return Err("invalid profile".into()),
    }
    match target.as_str() {
        "portable" => (),
        "native" => {
            cmd.arg("-Ctarget-cpu=native");
        }
        t => {
            cmd.arg("--target").arg(match t {
                "aarch64" => "aarch64-unknown-linux-gnu",
                "wasm" => "wasm32-unknown-unknown",
                "riscv64" => "riscv64gc-unknown-linux-gnu",
                _ => t,
            });
        }
    }
    let cacheable = action == "check"
        && !project
        && target == "portable"
        && profile == "dev"
        && kind == "bin"
        && out.is_none()
        && flags.is_empty()
        && pinned.is_some();
    cmd.args(flags);
    let key = format!(
        "{:x}",
        Sha256::digest(format!("{code}{cmd:?}{emit}{action}"))
    );
    let cache = dir.join(&key);
    let receipt = if cacheable {
        super::check_cache::receipt(&cache, rustc, &code, &path)
    } else {
        None
    };
    if let Some((file, digest)) = &receipt {
        if fs::read_to_string(file).as_ref().ok() == Some(digest) {
            display(&[], machine);
            return Ok(());
        }
    }
    fs::create_dir_all(&cache).map_err(err)?;
    fs::write(dir.join(".rum-build"), "").map_err(err)?;
    let input = cache.join("unit.rs");
    let tmp = cache.join(format!("unit-{}.tmp", std::process::id()));
    use std::io::Write;
    fs::File::create_new(&tmp)
        .and_then(|mut f| f.write_all(code.as_bytes()))
        .map_err(err)?;
    fs::rename(tmp, &input).map_err(err)?;
    let artifact = cache.join(if action == "doc" {
        "docs"
    } else if emit == "link" {
        "program"
    } else {
        &emit
    });
    cmd.arg(&input).arg(format!(
        "--remap-path-prefix={}={}",
        input.display(),
        path.display()
    ));
    if action != "doc" {
        if !matches!(
            emit.as_str(),
            "metadata" | "link" | "mir" | "llvm-ir" | "obj" | "asm"
        ) {
            return Err("invalid emission".into());
        }
        cmd.arg("--emit").arg(&emit).arg("-Coverflow-checks=yes");
        if profile == "dev" {
            cmd.arg(format!(
                "-Cincremental={}",
                dir.join("incremental").display()
            ));
        }
    }
    cmd.arg("-o").arg(if view || query {
        artifact.clone()
    } else {
        out.as_ref()
            .map(PathBuf::from)
            .unwrap_or_else(|| artifact.clone())
    });
    let result = cmd
        .output()
        .map_err(|e| format!("cannot launch Rust toolchain ({e}). Source ~/.cargo/env"))?;
    let mut errors = vec![];
    for line in String::from_utf8_lossy(&result.stderr).lines() {
        if let Ok(d) = serde_json::from_str::<Value>(line) {
            let span = d["spans"]
                .as_array()
                .and_then(|s| s.iter().find(|v| v["is_primary"] == true));
            let p = span.unwrap_or(&Value::Null);
            if span.is_some() || !result.status.success() {
                errors.push(json!({"code":d["code"]["code"].as_str().unwrap_or("R0100"),"message":d["message"],"line":p["line_start"],"column":p["column_start"],"end_line":p["line_end"],"end_column":p["column_end"],"level":d["level"],"rendered":d["rendered"],"detail":d}))
            }
        } else {
            eprintln!("{line}")
        }
    }
    if result.status.success() && result.stderr.is_empty() {
        if let Some((file, digest)) = receipt {
            fs::write(file, digest).map_err(err)?
        }
    }
    if action == "fix" && result.status.success() {
        let mut edits = vec![];
        for d in &errors {
            if d["code"] != "unused_mut" {
                continue;
            }
            for child in d["detail"]["children"].as_array().into_iter().flatten() {
                for span in child["spans"].as_array().into_iter().flatten() {
                    if span["suggestion_applicability"] == "MachineApplicable"
                        && span["suggested_replacement"] == ""
                        && span["file_name"] == path.to_string_lossy().as_ref()
                        && span["expansion"].is_null()
                    {
                        let a = span["byte_start"].as_u64().unwrap() as usize;
                        let b = span["byte_end"].as_u64().unwrap() as usize;
                        if src.get(a..b).is_some_and(|s| s.trim() == "mut") {
                            edits.push((a, b))
                        }
                    }
                }
            }
        }
        edits.sort();
        edits.dedup();
        let mut fixed = src.clone();
        for &(a, b) in edits.iter().rev() {
            fixed.replace_range(a..b, "")
        }
        if !edits.is_empty() {
            if fs::read_to_string(&path).map_err(err)? != src {
                return Err("input changed during analysis".into());
            }
            fs::write(path, fixed).map_err(err)?;
        }
        println!("removed {} unused mut qualifiers", edits.len());
        return Ok(());
    }
    display(&errors, machine);
    if !result.status.success() {
        return Err(String::new());
    }
    if query {
        let mut symbols = unit.symbols;
        let v = match positional
            .first()
            .map(String::as_str)
            .unwrap_or("--resources")
        {
            "symbol" => symbols
                .get(positional.get(1).ok_or("expected symbol")?)
                .ok_or("unknown symbol")?
                .clone(),
            "dependencies" => json!(graph),
            "kernels" => unit.kernels,
            "resources" | "--resources" | "--contracts" => unit.resources,
            k @ ("ownership" | "--memory" | "types" | "callgraph") => {
                let field = match k {
                    "types" => "signature",
                    "callgraph" => "calls",
                    _ => "bindings",
                };
                for v in symbols.as_object_mut().unwrap().values_mut() {
                    *v = v[field].take()
                }
                symbols
            }
            _ => return Err("unknown query".into()),
        };
        return write(out, serde_json::to_string_pretty(&v).unwrap());
    }
    if header {
        return write(out, crate::header::generate(&unit.ast)?);
    }
    if view {
        return write(
            out,
            if ast_view {
                format!("{:#?}", unit.ast)
            } else {
                json!({"kernels":unit.kernels,"symbols":unit.symbols,"resources":unit.resources})
                    .to_string()
            },
        );
    }
    let product = out.map(PathBuf::from).unwrap_or(artifact);
    if matches!(action.as_str(), "run" | "test" | "bench") {
        if emit != "link" {
            return Err("execution requires link".into());
        }
        let start = std::time::Instant::now();
        let status = Command::new(product.canonicalize().map_err(err)?)
            .args(args)
            .status()
            .map_err(err)?;
        if action == "bench" {
            eprintln!("wall time including launch: {:?}", start.elapsed())
        }
        if !status.success() {
            std::process::exit(status.code().unwrap_or(1))
        }
    } else if !machine && !matches!(action.as_str(), "check" | "lint") {
        println!("{}", product.display())
    }
    Ok(())
}
