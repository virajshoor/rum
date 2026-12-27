use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
static NEXT: AtomicUsize = AtomicUsize::new(0);
struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "rum-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        let f = Self(path.canonicalize().unwrap());
        f.package(".", "");
        f.package("math", "");
        f
    }
    fn package(&self, dir: &str, deps: &str) {
        let path = self.0.join(dir);
        fs::create_dir_all(path.join("src")).unwrap();
        fs::write(
            path.join("Rum.toml"),
            format!("[package]\nname='sample'\nversion='1.1.0'\n[dependencies]\n{deps}\n"),
        )
        .unwrap();
        fs::write(path.join("src/lib.rum"), "pub fn value() -> i32 { 42 }").unwrap();
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
#[test]
fn path_roundtrip() {
    let f = Fixture::new();
    edit(&f.0, "add", "math", &["--version".into(), "^1".into()]).unwrap();
    assert_eq!(
        resolve(&f.0).unwrap(),
        vec![("math".into(), f.0.join("math/src/lib.rum"))]
    );
    assert!(edit(&f.0, "add", "math", &[]).is_err());
    edit(&f.0, "remove", "math", &[]).unwrap();
    assert!(resolve(&f.0).unwrap().is_empty());
}
#[test]
fn bad_version_preserves_manifest() {
    let f = Fixture::new();
    let path = f.0.join("Rum.toml");
    let old = read(&path).unwrap();
    assert!(
        edit(&f.0, "add", "math", &["--version".into(), "^2".into()])
            .unwrap_err()
            .contains("does not satisfy")
    );
    assert_eq!(old, read(&path).unwrap());
}
#[test]
fn tampered_transitive_dependency() {
    let f = Fixture::new();
    f.package(".", "math='math'");
    f.package("math", "algebra='../alg'");
    f.package("alg", "");
    assert_eq!(graph(&f.0).unwrap().len(), 3);
    let lock = read(&f.0.join("Rum.lock")).unwrap();
    assert!(lock.contains("math::algebra"));
    assert!(!lock.contains(f.0.to_str().unwrap()));
    fs::write(f.0.join("alg/src/lib.rum"), "fn bad(){}").unwrap();
    assert!(graph(&f.0).unwrap_err().contains("mismatch"));
    assert_eq!(lock, read(&f.0.join("Rum.lock")).unwrap());
}
#[test]
fn cycle() {
    let f = Fixture::new();
    f.package(".", "math='math'");
    f.package("math", "app='..'");
    assert!(resolve(&f.0).unwrap_err().contains("cycle"));
}
#[test]
fn malformed_sources() {
    let f = Fixture::new();
    for dep in [
        "fn='math'",
        "'bad-name'='math'",
        "foo={path='math',git='test'}",
        "foo={git='https://example.com',rev='main'}",
        "foo={path='math',optional=true}",
    ] {
        f.package(".", dep);
        assert!(graph(&f.0).is_err(), "{dep}");
    }
}
#[test]
fn git_pinned_offline_and_cache_verification() {
    let f = Fixture::new();
    let source = f.0.join("math");
    git(&source, &["init", "-q"]).unwrap();
    git(&source, &["add", "Rum.toml", "src/lib.rum"]).unwrap();
    git(
        &source,
        &[
            "-c",
            "user.name=Tester",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "commit.gpgSign=false",
            "commit",
            "-q",
            "-m",
            "fixture",
        ],
    )
    .unwrap();
    let sha = String::from_utf8(git(&source, &["rev-parse", "HEAD"]).unwrap()).unwrap();
    f.package(
        ".",
        &format!("math={{git='{}', rev='{}'}}", source.display(), sha.trim()),
    );
    assert!(resolve(&f.0).unwrap_err().contains("uncached"));
    check(&f.0, true, false).unwrap();
    fs::rename(&source, f.0.join("moved")).unwrap();
    let path = &resolve(&f.0).unwrap()[0].1;
    assert!(read(path).unwrap().contains("42"));
    fs::write(path, "tampered").unwrap();
    assert!(resolve(&f.0).unwrap_err().contains("mismatch"));
}
