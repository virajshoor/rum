use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::atomic::{AtomicUsize, Ordering},
};

const RUM: &str = env!("CARGO_BIN_EXE_rum");
const BARREL: &str = env!("CARGO_BIN_EXE_barrel");

struct Sandbox(PathBuf);

impl Sandbox {
    fn from_example() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "rum-imu10-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&dir).unwrap();
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/imu_pipeline");
        copy_tree(&src, &dir);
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
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn copy_tree(src: &Path, dst: &Path) {
    for entry in fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name();
        if name == ".rum" {
            continue;
        }
        let from = entry.path();
        let to = dst.join(&name);
        if from.is_dir() {
            fs::create_dir_all(&to).unwrap();
            copy_tree(&from, &to);
        } else {
            fs::copy(&from, &to).unwrap();
        }
    }
}

#[test]
fn imu_pipeline_audit_run_safe_metal_and_test() {
    let sb = Sandbox::from_example();
    let expected = fs::read_to_string(sb.0.join("data/expected_output.txt")).unwrap();

    // 1. Offline lockfile integrity check
    let audit = sb.exec(BARREL, &["audit"], true);
    assert!(
        String::from_utf8_lossy(&audit.stdout).contains("Verified 1 dependency packages"),
        "unexpected barrel audit output: {}",
        String::from_utf8_lossy(&audit.stdout)
    );

    // 2. Resource inspection on the DSP package
    let inspect = sb.exec(RUM, &["inspect", "resources", "dsp/src/lib.rum"], true);
    let inspect_json: Value = serde_json::from_slice(&inspect.stdout).unwrap();
    assert_eq!(inspect_json["calibrate_and_smooth"]["heap"], 0);
    assert_eq!(inspect_json["calibrate_and_smooth"]["iterations"], 192);
    assert_eq!(inspect_json["calibrate_and_smooth"]["calls"], 33);
    assert_eq!(inspect_json["frame_energy"]["iterations"], 32);
    assert_eq!(inspect_json["frame_energy"]["calls"], 1);

    // 3. Default `rum run` matches exact checked-in expected output
    let run = sb.exec(RUM, &["run"], true);
    assert_eq!(String::from_utf8_lossy(&run.stdout), expected);

    // 4. Safe mode matches exact expected output and falls back cleanly on --metal
    let run_safe = sb.exec(RUM, &["run", "--safe"], true);
    assert_eq!(String::from_utf8_lossy(&run_safe.stdout), expected);

    let run_safe_metal = sb.exec(RUM, &["run", "--safe", "--", "--metal"], true);
    let safe_metal_out = String::from_utf8_lossy(&run_safe_metal.stdout);
    assert!(
        safe_metal_out.contains("executed=Cpu fallback=true"),
        "{safe_metal_out}"
    );
    assert!(
        safe_metal_out.contains("frame_checksum=14696"),
        "{safe_metal_out}"
    );

    // 5. Explicit `--metal` uses Metal when available (required under REQUIRE_METAL=1)
    let run_metal = sb.exec(RUM, &["run", "--", "--metal"], true);
    let metal_out = String::from_utf8_lossy(&run_metal.stdout);
    assert!(metal_out.contains("frame_checksum=14696"), "{metal_out}");
    if std::env::var_os("REQUIRE_METAL").is_some() {
        assert!(metal_out.contains("executed=Metal"), "{metal_out}");
        assert!(!metal_out.contains("fallback=true"), "{metal_out}");
    } else {
        assert!(
            metal_out.contains("executed=Metal")
                || metal_out.contains("executed=Cpu fallback=true"),
            "{metal_out}"
        );
    }

    // 6. Embedded unit tests pass via `rum test`
    let test = sb.exec(RUM, &["test"], true);
    let test_out = String::from_utf8_lossy(&test.stdout);
    assert!(test_out.contains("3 passed"), "{test_out}");
}

#[test]
fn imu_pipeline_rejects_over_budget_regression_with_structured_json() {
    let sb = Sandbox::from_example();
    let lib_path = sb.0.join("dsp/src/lib.rum");
    let src = fs::read_to_string(&lib_path).unwrap();
    let tight = src.replace("iterations: 192", "iterations: 100");
    assert_ne!(src, tight);
    fs::write(&lib_path, tight).unwrap();

    // Modifying a locked dependency without updating Rum.lock is rejected offline
    let tamper = sb.exec(BARREL, &["audit"], false);
    assert!(
        String::from_utf8_lossy(&tamper.stderr).contains("Rum.lock mismatch"),
        "expected Rum.lock mismatch on tampered dependency, got: {}",
        String::from_utf8_lossy(&tamper.stderr)
    );

    // After accepting the edited dependency with `barrel update`, `rum check --format json`
    // rejects the tightened budget with structured R3003 diagnostics
    sb.exec(BARREL, &["update"], true);
    let out = sb.exec(RUM, &["check", "--format", "json"], false);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let arr: Value = serde_json::from_str(&stdout)
        .unwrap_or_else(|e| panic!("invalid JSON diagnostic ({e}): {stdout}"));
    let diags = arr.as_array().expect("diagnostics JSON array");
    let r3003 = diags
        .iter()
        .find(|d| d["code"] == "R3003")
        .unwrap_or_else(|| panic!("expected R3003 diagnostic, got: {stdout}"));
    assert_eq!(r3003["resource"], "iterations");
    assert_eq!(r3003["limit"], 100);
    assert_eq!(r3003["bound"], 192);
    let call_path = r3003["call_path"].as_array().expect("call_path array");
    assert!(
        !call_path.is_empty(),
        "expected non-empty call_path, got: {r3003}"
    );
    let path_text = r3003["call_path"].to_string();
    assert!(
        path_text.contains("calibrate_and_smooth") || path_text.contains("smooth_channel"),
        "expected call chain in call_path, got: {path_text}"
    );
}
