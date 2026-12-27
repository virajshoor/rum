//! Memoize only clean, standalone checks with an explicitly pinned compiler.
//! Never supply artifacts to build/run or suppress a fresh resource pass.
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let file_name = path.file_name().and_then(|s| s.to_str()).unwrap_or("file");
    let pid = std::process::id();
    for _ in 0..64 {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = parent.join(format!(".{file_name}.{pid}.{seq}.tmp"));
        match fs::File::create_new(&tmp) {
            Ok(mut f) => {
                if let Err(e) = f.write_all(bytes).and_then(|_| fs::rename(&tmp, path)) {
                    let _ = fs::remove_file(&tmp);
                    return Err(e);
                }
                return Ok(());
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "failed to allocate unique temporary file",
    ))
}

fn self_contained(code: &str) -> bool {
    // Conservative lexical exclusion, including inside macro bodies. Reject
    // imports, out-of-line files, user macros, attributes and environment reads.
    !code.contains('#')
        && !code
            .split(|c: char| !c.is_alphanumeric() && c != '_')
            .any(|id| {
                matches!(
                    id,
                    "extern"
                        | "use"
                        | "mod"
                        | "include"
                        | "include_bytes"
                        | "include_str"
                        | "env"
                        | "option_env"
                        | "macro_rules"
                        | "macro"
                        | "cfg"
                        | "file"
                        | "line"
                        | "column"
                )
            })
}

fn stamp(hash: &mut Sha256, path: &Path) -> Option<()> {
    let m = path.metadata().ok()?;
    hash.update(path.as_os_str().as_encoded_bytes());
    hash.update(m.len().to_le_bytes());
    hash.update(
        m.modified()
            .ok()?
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_nanos()
            .to_le_bytes(),
    );
    Some(())
}

pub fn receipt(
    dir: &Path,
    compiler: &Path,
    code: &str,
    source: &Path,
) -> Option<(PathBuf, String)> {
    if !self_contained(code) || !compiler.is_absolute() {
        return None;
    }
    let compiler = compiler.canonicalize().ok()?;
    if compiler.file_name()? != "rustc" {
        return None;
    }
    let lib = compiler.parent()?.parent()?.join("lib");
    let mut h = Sha256::new();
    h.update(b"rum-clean-check-v1");
    h.update(code.as_bytes());
    h.update(source.as_os_str().as_encoded_bytes());
    stamp(&mut h, &std::env::current_exe().ok()?)?;
    stamp(&mut h, &compiler)?;
    // Detect replacement of the driver and Rust target libraries. Require
    // an ordinary rustup sysroot layout. Never guess for wrapper scripts.
    let mut dirs = vec![lib.clone()];
    for target in fs::read_dir(lib.join("rustlib")).ok()? {
        let sub = target.ok()?.path().join("lib");
        if sub.is_dir() {
            dirs.push(sub)
        }
    }
    if dirs.len() < 2 {
        return None;
    }
    let mut files = vec![];
    for d in dirs {
        for entry in fs::read_dir(d).ok()? {
            files.push(entry.ok()?.path())
        }
    }
    files.sort();
    for path in files {
        stamp(&mut h, &path)?
    }
    for key in [
        "RUSTC_BOOTSTRAP",
        "RUSTC_FORCE_UNSTABLE",
        "DYLD_LIBRARY_PATH",
        "LD_LIBRARY_PATH",
        "SDKROOT",
        "MACOSX_DEPLOYMENT_TARGET",
    ] {
        h.update(format!("{key}={:?}", std::env::var_os(key)))
    }
    Some((dir.join("checked.sha256"), format!("{:x}", h.finalize())))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exclude_external_inputs() {
        for src in [
            "include!(\"other.rs\")",
            "mod other;",
            "use std::env as e;",
            "println!(\"{}\",option_env!(\"BUILD\"))",
            "#[cfg(foo)] fn main(){}",
            "macro_rules! m {}",
            "extern crate x;",
        ] {
            assert!(!self_contained(src))
        }
        assert!(self_contained("fn main(){println!(\"ok\")}"))
    }
}
