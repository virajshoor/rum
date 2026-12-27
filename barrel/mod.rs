//! Deterministic resolution of explicit local paths and immutable Git sources.
use semver::{Version, VersionReq};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

pub type Dependencies = Vec<(String, PathBuf)>;
pub type Graph = BTreeMap<PathBuf, Dependencies>;
type Result<T> = std::result::Result<T, String>;

#[derive(Deserialize)]
struct Manifest {
    package: Package,
    #[serde(default)]
    dependencies: BTreeMap<String, Dependency>,
}
#[derive(Deserialize)]
struct Package {
    name: String,
    version: String,
}
#[derive(Deserialize)]
#[serde(untagged)]
enum Dependency {
    Directory(String),
    Spec(Details),
}
#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct Details {
    path: Option<String>,
    git: Option<String>,
    rev: Option<String>,
    version: Option<String>,
}
#[derive(Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(deny_unknown_fields)]
struct Entry {
    name: String,
    version: String,
    source: String,
    sha256: String,
}
#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Lock {
    format: u8,
    dependencies: BTreeMap<String, Entry>,
}
fn read(path: &Path) -> Result<String> {
    fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))
}
fn canonical(path: &Path) -> Result<PathBuf> {
    path.canonicalize()
        .map_err(|e| format!("{}: {e}", path.display()))
}
fn write(path: &Path, bytes: &[u8]) -> Result<()> {
    let pid = std::process::id();
    for _ in 0..64 {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = path.with_extension(format!("tmp-{pid}-{seq}"));
        match fs::File::create_new(&tmp) {
            Ok(mut file) => {
                if let Err(e) = file
                    .write_all(bytes)
                    .and_then(|_| file.sync_all())
                    .and_then(|_| fs::rename(&tmp, path))
                {
                    let _ = fs::remove_file(&tmp);
                    return Err(format!("{}: {e}", path.display()));
                }
                return Ok(());
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("{}: {e}", tmp.display())),
        }
    }
    Err(format!(
        "{}: failed to allocate temporary file",
        path.display()
    ))
}
fn digest(a: &str, b: &str) -> String {
    let mut hash = Sha256::new();
    hash.update((a.len() as u64).to_be_bytes());
    hash.update(a);
    hash.update(b);
    format!("{:x}", hash.finalize())
}
fn git(root: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let output = Command::new("git")
        .current_dir(root)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_OBJECT_DIRECTORY")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ALLOW_PROTOCOL", "https:file")
        .args(["--no-replace-objects", "-c", "core.hooksPath=/dev/null"])
        .args(args)
        .output()
        .map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Err(format!(
            "git {}: {}",
            args[0],
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    Ok(output.stdout)
}
fn git_source(cache: &Path, url: &str, rev: &str, fetch: bool) -> Result<PathBuf> {
    if !(url.starts_with("https://") || Path::new(url).is_absolute())
        || url.contains(char::is_whitespace)
        || url.contains('@')
    {
        return Err(
            "Git sources require an HTTPS URL without credentials or an absolute repository path"
                .into(),
        );
    }
    if rev.len() != 40 || !rev.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("rev must be a full 40-digit Git commit hash".into());
    }
    let tree = cache.join(digest(url, rev));
    if fetch {
        let db = tree.join("objects.git");
        fs::create_dir_all(&db).map_err(|e| e.to_string())?;
        git(&db, &["init", "--bare", "-q", "."])?;
        git(&db, &["fetch", "--no-tags", "--depth=1", "--", url, rev])?;
        for name in ["Rum.toml", "src/lib.rum"] {
            let data = git(
                &db,
                &["cat-file", "blob", &format!("{rev}^{{commit}}:{name}")],
            )?;
            let dest = tree.join(name);
            fs::create_dir_all(dest.parent().unwrap()).map_err(|e| e.to_string())?;
            write(&dest, &data)?;
        }
    }
    if !tree.is_dir() {
        return Err(format!(
            "uncached dependency {url} at {rev}, run barrel fetch"
        ));
    }
    canonical(&tree)
}
struct Resolver {
    graph: Graph,
    lock: Lock,
    active: BTreeSet<PathBuf>,
    cache: PathBuf,
    fetch: bool,
}
impl Resolver {
    fn visit(
        &mut self,
        dir: &Path,
        key: &str,
        source: String,
        requirement: Option<&str>,
        remote: bool,
        manifest: &str,
    ) -> Result<()> {
        if self.active.len() >= 64 || self.lock.dependencies.len() >= 4096 {
            return Err("dependency graph exceeds 64 levels or 4096 paths".into());
        }
        if !self.active.insert(dir.into()) {
            return Err(format!(
                "dependency cycle through {key} at {}",
                dir.display()
            ));
        }
        let parsed: Manifest =
            toml::from_str(manifest).map_err(|e| format!("{}/Rum.toml: {e}", dir.display()))?;
        let package = parsed.package;
        let version =
            Version::parse(&package.version).map_err(|e| format!("{}: {e}", package.name))?;
        if let Some(req) = requirement {
            if !VersionReq::parse(req)
                .map_err(|e| e.to_string())?
                .matches(&version)
            {
                return Err(format!("{key}: {version} does not satisfy {req}"));
            }
        }
        if !key.is_empty() {
            let code = read(&dir.join("src/lib.rum"))?;
            self.lock.dependencies.insert(
                key.to_string(),
                Entry {
                    name: package.name,
                    version: package.version,
                    source,
                    sha256: digest(manifest, &code),
                },
            );
        }
        let mut edges = vec![];
        for (name, dep) in parsed.dependencies {
            if !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                || syn::parse_str::<syn::Ident>(&name).is_err()
            {
                return Err(format!("invalid module name {name:?}"));
            }
            let details = match dep {
                Dependency::Directory(path) => Details {
                    path: Some(path),
                    ..Default::default()
                },
                Dependency::Spec(spec) => spec,
            };
            let (child,source,is_git)=match (details.path,details.git,details.rev){
                (Some(path),None,None) if !remote=> (canonical(&dir.join(&path))?,format!("path:{path}"),false),
                (None,Some(url),Some(rev)) if !remote || url.starts_with("https://")=>(git_source(&self.cache,&url,&rev,self.fetch)?,format!("git:{url}#{rev}"),true),
                _=>return Err(format!("{name}: specify path or git + rev. Git packages may only depend on HTTPS Git sources")),
            };
            let child_key = if key.is_empty() {
                name.clone()
            } else {
                format!("{key}::{name}")
            };
            let text = read(&child.join("Rum.toml"))?;
            self.visit(
                &child,
                &child_key,
                source,
                details.version.as_deref(),
                is_git,
                &text,
            )?;
            edges.push((name, child.join("src/lib.rum")));
        }
        self.active.remove(dir);
        self.graph.insert(dir.to_owned(), edges);
        Ok(())
    }
}
fn scan(root: &Path, manifest: &str, fetch: bool) -> Result<(Graph, Lock)> {
    let mut state = Resolver {
        graph: Graph::new(),
        lock: Lock {
            format: 1,
            dependencies: BTreeMap::new(),
        },
        cache: root.join(".rum/barrel"),
        fetch,
        active: BTreeSet::new(),
    };
    state.visit(root, "", String::new(), None, false, manifest)?;
    Ok((state.graph, state.lock))
}
fn save(path: &Path, lock: &Lock) -> Result<()> {
    write(
        path,
        toml::to_string_pretty(lock)
            .map_err(|e| e.to_string())?
            .as_bytes(),
    )
}
fn check(root: &Path, fetch: bool, require_lock: bool) -> Result<Graph> {
    let (graph, expected) = scan(root, &read(&root.join("Rum.toml"))?, fetch)?;
    let path = root.join("Rum.lock");
    if (require_lock && !expected.dependencies.is_empty())
        || path.try_exists().map_err(|e| e.to_string())?
    {
        let lock: Lock = toml::from_str(&read(&path)?).map_err(|e| e.to_string())?;
        if lock != expected {
            return Err(
                "Rum.lock mismatch. Review dependency changes before running barrel update".into(),
            );
        }
    } else if !expected.dependencies.is_empty() {
        save(&path, &expected)?;
    }
    Ok(graph)
}
/// Checks the entire dependency closure offline, creating a missing lock when needed.
pub fn graph(root: &Path) -> Result<Graph> {
    check(&canonical(root)?, false, false)
}
/// Returns direct aliases and absolute source paths, after integrity checks.
pub fn resolve(root: &Path) -> Result<Dependencies> {
    let root = canonical(root)?;
    graph(&root)?.remove(&root).ok_or("missing root".into())
}
const HELP: &str = "Barrel • Rum dependencies

barrel add NAME [--path PATH | --git URL --rev SHA] [--version REQUIREMENT]
barrel remove NAME
barrel update    Refresh sources and accept new dependency checksums
barrel fetch     Populate the Git cache, verifying any existing lock
barrel tree      Show resolved module paths
barrel audit     Verify offline source integrity against Rum.lock

NAME defaults to a same-named directory. Git requires a full commit hash.
add and remove rewrite Rum.toml without preserving comments.";
fn edit(root: &Path, action: &str, name: &str, options: &[String]) -> Result<()> {
    let path = root.join("Rum.toml");
    let old = read(&path)?;
    let mut doc = old.parse::<toml::Table>().map_err(|e| e.to_string())?;
    let deps = doc
        .entry("dependencies")
        .or_insert_with(|| toml::Value::Table(toml::Table::new()))
        .as_table_mut()
        .ok_or("dependencies must be a table")?;
    if action == "add" {
        if deps.contains_key(name) {
            return Err(format!("dependency {name} already exists"));
        }
        let mut spec = toml::Table::new();
        for pair in options.chunks(2) {
            match pair {
                [flag, value]
                    if matches!(flag.as_str(), "--path" | "--version" | "--git" | "--rev") =>
                {
                    if spec
                        .insert(flag[2..].into(), value.clone().into())
                        .is_some()
                    {
                        return Err(format!("duplicate {flag}"));
                    }
                }
                _ => return Err(HELP.into()),
            }
        }
        if !spec.contains_key("git") && !spec.contains_key("path") {
            spec.insert("path".into(), name.into());
        }
        deps.insert(name.into(), toml::Value::Table(spec));
    } else if !options.is_empty() {
        return Err(HELP.into());
    } else if deps.remove(name).is_none() {
        return Err(format!("no such dependency {name}"));
    }
    let updated = toml::to_string_pretty(&doc).map_err(|e| e.to_string())?;
    let (_, lock) = scan(
        root,
        &updated,
        action == "add" && options.iter().any(|s| s == "--git"),
    )?;
    let lock_path = root.join("Rum.lock");
    if lock_path.try_exists().map_err(|e| e.to_string())? {
        let original: Lock = toml::from_str(&read(&lock_path)?).map_err(|e| e.to_string())?;
        for (key, value) in &lock.dependencies {
            if key.split("::").next() != Some(name) && original.dependencies.get(key) != Some(value)
            {
                return Err(format!(
                    "unexpected change to {key}, review before running barrel update"
                ));
            }
        }
    }
    write(&path, updated.as_bytes())?;
    if let Err(e) = save(&lock_path, &lock) {
        write(&path, old.as_bytes())?;
        return Err(e);
    }
    Ok(())
}
pub fn cli(args: Vec<String>) -> Result<()> {
    let root = canonical(Path::new("."))?;
    match args.as_slice() {
        [] => println!("{HELP}"),
        [cmd] => match cmd.as_str() {
            "-h" | "--help" | "help" => println!("{HELP}"),
            "--version" | "-V" => println!("barrel {}", env!("CARGO_PKG_VERSION")),
            "fetch" | "audit" | "tree" => {
                let graph = check(&root, cmd == "fetch", cmd == "audit")?;
                if cmd == "tree" {
                    fn print_tree(dir: &Path, graph: &Graph, depth: usize) {
                        for (name, path) in &graph[dir] {
                            println!("{:width$}{name}  {}", "", path.display(), width = depth * 2);
                            print_tree(path.parent().unwrap().parent().unwrap(), graph, depth + 1);
                        }
                    }
                    println!("{}", root.display());
                    print_tree(&root, &graph, 1);
                } else {
                    println!("Verified {} dependency packages", graph.len() - 1);
                }
            }
            "update" => {
                let (_, lock) = scan(&root, &read(&root.join("Rum.toml"))?, true)?;
                save(&root.join("Rum.lock"), &lock)?;
                println!("Locked {} dependency paths", lock.dependencies.len());
            }
            _ => return Err(HELP.into()),
        },
        [cmd, name, options @ ..] if cmd == "add" || cmd == "remove" => {
            edit(&root, cmd, name, options)?
        }
        _ => return Err(HELP.into()),
    }
    Ok(())
}
#[cfg(test)]
mod tests;
