#!/usr/bin/env python3
"""Reproducible native numerics benchmark runner for Rum, Rust, and C.

Uses only the Python 3 standard library (Python 3.9+ compatible).
"""

from __future__ import annotations

import argparse
import datetime
import hashlib
import json
import math
import os
import platform
import re
import shutil
import statistics
import subprocess
import sys
import time
from dataclasses import asdict, dataclass, field
from pathlib import Path
from typing import Dict, List, Optional, Tuple


BENCHMARKS_DIR = Path(__file__).resolve().parent
KERNELS_DIR = BENCHMARKS_DIR / "kernels"
BUILD_DIR = BENCHMARKS_DIR / "build"
RESULTS_DIR = BENCHMARKS_DIR / "results"

CHECKSUM_RE = re.compile(r"^\s*checksum:\s*([+-]?(?:\d+(?:\.\d*)?|\.\d+)(?:[eE][+-]?\d+)?)\s*$", re.MULTILINE)


@dataclass(frozen=True)
class KernelSpec:
    name: str
    description: str
    expected_checksum: Optional[float]
    rel_tol: float = 1e-9
    abs_tol: float = 1e-9


KERNELS: Dict[str, KernelSpec] = {
    "dot": KernelSpec(
        name="dot",
        description="Vector dot product (N=2,000,000, 50 reps, f64)",
        expected_checksum=2.450670393506e-02,
    ),
    "matmul": KernelSpec(
        name="matmul",
        description="Dense matrix multiplication i-k-j (576x576, f64)",
        expected_checksum=4.682550576000e+07,
    ),
    "nbody": KernelSpec(
        name="nbody",
        description="Gravitational N-body simulation (N=512, 120 steps, f64)",
        expected_checksum=5.400342891282e+05,
        rel_tol=1e-5,
    ),
    "jacobi2d": KernelSpec(
        name="jacobi2d",
        description="2D 5-point Jacobi stencil (512x512, 600 steps, f64)",
        expected_checksum=4.831586626642e+04,
    ),
}

LANG_EXTENSIONS: Dict[str, str] = {
    "rum": ".rum",
    "rust": ".rs",
    "c": ".c",
}


@dataclass
class RunResult:
    kernel: str
    language: str
    source_path: str
    binary_path: str
    compile_cmd: List[str]
    compile_ok: bool
    compile_ms: float
    compile_stderr: str = ""
    binary_bytes: Optional[int] = None
    binary_sha256: Optional[str] = None
    run_ok: bool = False
    checksum: Optional[float] = None
    expected_checksum: Optional[float] = None
    correctness_ok: bool = False
    correctness_note: str = ""
    samples_ms: List[float] = field(default_factory=list)
    min_ms: Optional[float] = None
    median_ms: Optional[float] = None
    mean_ms: Optional[float] = None
    max_ms: Optional[float] = None
    stdev_ms: Optional[float] = None
    cv_pct: Optional[float] = None
    p95_ms: Optional[float] = None
    iqr_ms: Optional[float] = None


def ensure_cargo_in_path() -> None:
    cargo_bin = Path.home() / ".cargo" / "bin"
    if cargo_bin.is_dir():
        current_path = os.environ.get("PATH", "")
        parts = current_path.split(os.pathsep) if current_path else []
        if str(cargo_bin) not in parts:
            os.environ["PATH"] = str(cargo_bin) + os.pathsep + current_path


def run_cmd_capture(cmd: List[str], timeout: Optional[float] = None) -> Tuple[int, str, str]:
    try:
        proc = subprocess.run(
            cmd,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            timeout=timeout,
            check=False,
        )
        return proc.returncode, proc.stdout, proc.stderr
    except FileNotFoundError as exc:
        return 127, "", str(exc)
    except subprocess.TimeoutExpired as exc:
        return 124, exc.stdout or "", f"Timed out after {timeout}s"


def get_cpu_model() -> str:
    sys_name = platform.system()
    if sys_name == "Darwin":
        rc, out, _ = run_cmd_capture(["sysctl", "-n", "machdep.cpu.brand_string"])
        if rc == 0 and out.strip():
            return out.strip()
    elif sys_name == "Linux":
        cpuinfo = Path("/proc/cpuinfo")
        if cpuinfo.is_file():
            for line in cpuinfo.read_text(errors="ignore").splitlines():
                if line.lower().startswith("model name"):
                    _, _, val = line.partition(":")
                    if val.strip():
                        return val.strip()
    return platform.processor() or "unknown"


def get_git_info() -> Dict[str, Optional[str]]:
    rc, rev, _ = run_cmd_capture(["git", "-C", str(BENCHMARKS_DIR), "rev-parse", "HEAD"])
    commit = rev.strip() if rc == 0 else None
    rc_st, st, _ = run_cmd_capture(["git", "-C", str(BENCHMARKS_DIR), "status", "--porcelain"])
    dirty = bool(st.strip()) if rc_st == 0 else None
    return {"commit": commit, "dirty": dirty}


def get_tool_version(binary: str, args: Optional[List[str]] = None) -> Optional[str]:
    resolved = shutil.which(binary)
    if not resolved:
        return None
    rc, out, err = run_cmd_capture([resolved] + (args or ["--version"]))
    text = (out or err).strip()
    if rc == 0 and text:
        return text.splitlines()[0].strip()
    return None


def file_sha256(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(65536), b""):
            h.update(chunk)
    return h.hexdigest()


def percentile(sorted_vals: List[float], p: float) -> float:
    if not sorted_vals:
        return 0.0
    if len(sorted_vals) == 1:
        return sorted_vals[0]
    k = (len(sorted_vals) - 1) * (p / 100.0)
    f = math.floor(k)
    c = math.ceil(k)
    if f == c:
        return sorted_vals[int(k)]
    return sorted_vals[f] * (c - k) + sorted_vals[c] * (k - f)


def compute_stats(samples: List[float]) -> Dict[str, float]:
    s = sorted(samples)
    mean_v = statistics.fmean(s)
    med_v = statistics.median(s)
    stdev_v = statistics.stdev(s) if len(s) > 1 else 0.0
    cv_v = (stdev_v / mean_v * 100.0) if mean_v > 0.0 else 0.0
    q25 = percentile(s, 25.0)
    q75 = percentile(s, 75.0)
    p95 = percentile(s, 95.0)
    return {
        "min_ms": s[0],
        "median_ms": med_v,
        "mean_ms": mean_v,
        "max_ms": s[-1],
        "stdev_ms": stdev_v,
        "cv_pct": cv_v,
        "p95_ms": p95,
        "iqr_ms": q75 - q25,
    }


def build_compile_cmd(
    lang: str,
    src: Path,
    out: Path,
    rumc_bin: str,
    rustc_bin: str,
    cc_bin: str,
    rum_proxy_rustc: bool,
    native_cpu: bool,
) -> List[str]:
    if lang == "rum":
        if rum_proxy_rustc:
            cmd = [rustc_bin, "--edition", "2021", "-C", "opt-level=3", "-Ccodegen-units=1", "-Clto=thin", "-Coverflow-checks=yes"]
            if native_cpu:
                cmd += ["-C", "target-cpu=native"]
            cmd += ["-o", str(out), str(src)]
            return cmd
        return [rumc_bin, str(src), "--profile", "performance", "--target", "native" if native_cpu else "portable", "-o", str(out)]
    if lang == "rust":
        cmd = [rustc_bin, "--edition", "2021", "-C", "opt-level=3", "-Ccodegen-units=1", "-Clto=thin", "-Coverflow-checks=yes"]
        if native_cpu:
            cmd += ["-C", "target-cpu=native"]
        cmd += ["-o", str(out), str(src)]
        return cmd
    if lang == "c":
        cmd = [cc_bin, "-O3", "-std=c11", "-ffp-contract=off", "-flto=thin"]
        if native_cpu:
            cmd += ["-march=native"]
        cmd += ["-o", str(out), str(src), "-lm"]
        return cmd
    raise ValueError(f"Unsupported language: {lang}")


def parse_checksum(stdout: str) -> Optional[float]:
    m = CHECKSUM_RE.search(stdout)
    if not m:
        return None
    try:
        return float(m.group(1))
    except ValueError:
        return None


def values_close(a: float, b: float, rel_tol: float, abs_tol: float) -> bool:
    return math.isclose(a, b, rel_tol=rel_tol, abs_tol=abs_tol)


def format_bytes(num_bytes: Optional[int]) -> str:
    if num_bytes is None:
        return "-"
    if num_bytes < 1024:
        return f"{num_bytes} B"
    if num_bytes < 1024 * 1024:
        return f"{num_bytes / 1024.0:.1f} KiB"
    return f"{num_bytes / (1024.0 * 1024.0):.2f} MiB"


def run_single_benchmark(
    spec: KernelSpec,
    lang: str,
    build_dir: Path,
    warmup: int,
    runs: int,
    rumc_bin: str,
    rustc_bin: str,
    cc_bin: str,
    rum_proxy_rustc: bool,
    native_cpu: bool,
) -> RunResult:
    ext = LANG_EXTENSIONS[lang]
    src = KERNELS_DIR / spec.name / f"{spec.name}{ext}"
    out = build_dir / f"{spec.name}_{lang}"
    if os.name == "nt":
        out = out.with_suffix(".exe")

    cmd = build_compile_cmd(
        lang=lang,
        src=src,
        out=out,
        rumc_bin=rumc_bin,
        rustc_bin=rustc_bin,
        cc_bin=cc_bin,
        rum_proxy_rustc=rum_proxy_rustc,
        native_cpu=native_cpu,
    )

    t0 = time.perf_counter_ns()
    rc, _, stderr = run_cmd_capture(cmd)
    compile_ms = (time.perf_counter_ns() - t0) / 1e6

    res = RunResult(
        kernel=spec.name,
        language=lang,
        source_path=str(src.relative_to(BENCHMARKS_DIR)),
        binary_path=str(out.relative_to(BENCHMARKS_DIR)),
        compile_cmd=cmd,
        compile_ok=(rc == 0 and out.is_file()),
        compile_ms=compile_ms,
        compile_stderr=stderr.strip(),
        expected_checksum=spec.expected_checksum,
    )

    if not res.compile_ok:
        res.correctness_note = f"compile failed (rc={rc})"
        return res

    res.binary_bytes = out.stat().st_size
    res.binary_sha256 = file_sha256(out)

    # Warmup runs
    for _ in range(warmup):
        rc_w, _, err_w = run_cmd_capture([str(out)])
        if rc_w != 0:
            res.correctness_note = f"warmup failed (rc={rc_w}): {err_w.strip()}"
            return res

    # Timed runs
    checksums: List[float] = []
    samples_ms: List[float] = []
    for _ in range(runs):
        t_start = time.perf_counter_ns()
        rc_r, out_r, err_r = run_cmd_capture([str(out)])
        elapsed_ms = (time.perf_counter_ns() - t_start) / 1e6
        if rc_r != 0:
            res.correctness_note = f"runtime failed (rc={rc_r}): {err_r.strip()}"
            return res
        cs = parse_checksum(out_r)
        if cs is None:
            res.correctness_note = f"missing checksum in stdout: {out_r.strip()!r}"
            return res
        checksums.append(cs)
        samples_ms.append(elapsed_ms)

    # Ensure deterministic checksum across runs
    first_cs = checksums[0]
    if any(not values_close(first_cs, c, spec.rel_tol, spec.abs_tol) for c in checksums[1:]):
        res.correctness_note = f"non-deterministic checksum across runs: {checksums}"
        return res

    res.run_ok = True
    res.checksum = first_cs
    res.samples_ms = samples_ms
    stats = compute_stats(samples_ms)
    res.min_ms = stats["min_ms"]
    res.median_ms = stats["median_ms"]
    res.mean_ms = stats["mean_ms"]
    res.max_ms = stats["max_ms"]
    res.stdev_ms = stats["stdev_ms"]
    res.cv_pct = stats["cv_pct"]
    res.p95_ms = stats["p95_ms"]
    res.iqr_ms = stats["iqr_ms"]

    if spec.expected_checksum is not None:
        if values_close(first_cs, spec.expected_checksum, spec.rel_tol, spec.abs_tol):
            res.correctness_ok = True
            res.correctness_note = "matches expected"
        else:
            res.correctness_ok = False
            res.correctness_note = (
                f"checksum mismatch: got {first_cs:.12e}, expected {spec.expected_checksum:.12e}"
            )
    else:
        res.correctness_ok = True
        res.correctness_note = "ok (no static reference)"

    return res


def cross_check_results(results: List[RunResult]) -> None:
    """Verify that Rum, Rust, and C produce agreeing checksums for each kernel."""
    by_kernel: Dict[str, List[RunResult]] = {}
    for r in results:
        by_kernel.setdefault(r.kernel, []).append(r)

    for kernel, items in by_kernel.items():
        spec = KERNELS[kernel]
        valid = [r for r in items if r.run_ok and r.checksum is not None]
        if len(valid) < 2:
            continue
        # Use C as baseline if present, else Rust, else first
        baseline = next((r for r in valid if r.language == "c"), None)
        if baseline is None:
            baseline = next((r for r in valid if r.language == "rust"), valid[0])
        assert baseline.checksum is not None
        for r in valid:
            assert r.checksum is not None
            if not values_close(r.checksum, baseline.checksum, spec.rel_tol, spec.abs_tol):
                r.correctness_ok = False
                r.correctness_note = (
                    f"diverges from {baseline.language}: "
                    f"{r.checksum:.12e} vs {baseline.checksum:.12e}"
                )


def render_markdown_table(results: List[RunResult], metadata: Dict[str, object]) -> str:
    lines: List[str] = []
    lines.append("# Native Numerics Benchmark Results")
    lines.append("")
    lines.append(f"- **Timestamp (UTC):** {metadata['timestamp_utc']}")
    lines.append(f"- **Host:** {metadata['platform']} | **CPU:** {metadata['cpu_model']} ({metadata['cpu_count']} cores)")
    lines.append(f"- **Warmup / Runs:** {metadata['warmup']} / {metadata['runs']}")
    if metadata.get("rum_proxy_rustc"):
        lines.append("- **Note:** `rum` compiled using `rustc` proxy mode (`--rum-proxy-rustc`)")
    lines.append("")

    # Build lookup for relative ratios
    med_lookup: Dict[Tuple[str, str], float] = {
        (r.kernel, r.language): r.median_ms
        for r in results
        if r.median_ms is not None and r.median_ms > 0
    }

    headers = [
        "Kernel",
        "Lang",
        "Median (ms)",
        "Mean ± SD (ms)",
        "CV (%)",
        "Min / Max (ms)",
        "vs C",
        "Binary Size",
        "Check",
    ]
    lines.append("| " + " | ".join(headers) + " |")
    lines.append("|" + "|".join(["---", "---", "---:", "---:", "---:", "---:", "---:", "---:", "---"]) + "|")

    for r in results:
        if r.median_ms is not None and r.mean_ms is not None and r.stdev_ms is not None:
            med_s = f"{r.median_ms:.2f}"
            mean_sd_s = f"{r.mean_ms:.2f} ± {r.stdev_ms:.2f}"
            cv_s = f"{r.cv_pct:.2f}%"
            minmax_s = f"{r.min_ms:.2f} / {r.max_ms:.2f}"
            c_med = med_lookup.get((r.kernel, "c"))
            vs_c = f"{r.median_ms / c_med:.2f}x" if c_med else "-"
        else:
            med_s = mean_sd_s = cv_s = minmax_s = vs_c = "-"

        status = "PASS" if (r.compile_ok and r.run_ok and r.correctness_ok) else "FAIL"
        row = [
            r.kernel,
            r.language,
            med_s,
            mean_sd_s,
            cv_s,
            minmax_s,
            vs_c,
            format_bytes(r.binary_bytes),
            status,
        ]
        lines.append("| " + " | ".join(row) + " |")

    lines.append("")
    return "\n".join(lines)


def parse_args(argv: Optional[List[str]] = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Reproducible Rum vs Rust vs C native numerics benchmark suite."
    )
    parser.add_argument(
        "--kernels",
        nargs="+",
        choices=list(KERNELS.keys()),
        default=list(KERNELS.keys()),
        help="Kernels to run (default: all).",
    )
    parser.add_argument(
        "--languages",
        nargs="+",
        choices=["rum", "rust", "c"],
        default=["rum", "rust", "c"],
        help="Languages to benchmark (default: rum rust c).",
    )
    parser.add_argument("--warmup", type=int, default=2, help="Warmup runs per binary (default: 2).")
    parser.add_argument("--runs", type=int, default=7, help="Timed runs per binary (default: 7).")
    parser.add_argument("--rumc", default="rumc", help="Path to rumc compiler (default: rumc).")
    parser.add_argument("--rustc", default="rustc", help="Path to rustc compiler (default: rustc).")
    parser.add_argument("--cc", default="cc", help="Path to C compiler (default: cc).")
    parser.add_argument(
        "--rum-proxy-rustc",
        action="store_true",
        help="Compile .rum files using rustc (Rust 2021, opt-level=3) as a proxy when rumc is unavailable.",
    )
    parser.add_argument(
        "--native-cpu",
        action="store_true",
        help="Enable -C target-cpu=native (Rust/proxy) and -march=native (C).",
    )
    parser.add_argument(
        "--output",
        type=Path,
        default=None,
        help="Path to write JSON results (default: benchmarks/results/<timestamp>.json).",
    )
    parser.add_argument(
        "--markdown",
        type=Path,
        default=None,
        help="Optional path to write Markdown summary table.",
    )
    parser.add_argument(
        "--no-save",
        action="store_true",
        help="Do not write JSON result file to disk.",
    )
    return parser.parse_args(argv)


def main(argv: Optional[List[str]] = None) -> int:
    ensure_cargo_in_path()
    args = parse_args(argv)

    if "rum" in args.languages and not args.rum_proxy_rustc and shutil.which(args.rumc) is None:
        print(
            f"error: '{args.rumc}' not found in PATH. "
            "Install rumc, pass --rumc <path>, or use --rum-proxy-rustc to test via rustc.",
            file=sys.stderr,
        )
        return 2

    BUILD_DIR.mkdir(parents=True, exist_ok=True)
    ts_now = datetime.datetime.now(datetime.timezone.utc)
    ts_iso = ts_now.strftime("%Y-%m-%dT%H:%M:%SZ")
    ts_slug = ts_now.strftime("%Y%m%dT%H%M%SZ")

    metadata: Dict[str, object] = {
        "timestamp_utc": ts_iso,
        "hostname": platform.node(),
        "platform": platform.platform(),
        "system": platform.system(),
        "machine": platform.machine(),
        "cpu_model": get_cpu_model(),
        "cpu_count": os.cpu_count(),
        "python_version": platform.python_version(),
        "git": get_git_info(),
        "compilers": {
            "rumc": None if args.rum_proxy_rustc else get_tool_version(args.rumc),
            "rustc": get_tool_version(args.rustc),
            "cc": get_tool_version(args.cc),
        },
        "rum_proxy_rustc": args.rum_proxy_rustc,
        "native_cpu": args.native_cpu,
        "warmup": args.warmup,
        "runs": args.runs,
        "kernels": args.kernels,
        "languages": args.languages,
    }

    results: List[RunResult] = []
    for kernel_name in args.kernels:
        spec = KERNELS[kernel_name]
        for lang in args.languages:
            res = run_single_benchmark(
                spec=spec,
                lang=lang,
                build_dir=BUILD_DIR,
                warmup=args.warmup,
                runs=args.runs,
                rumc_bin=args.rumc,
                rustc_bin=args.rustc,
                cc_bin=args.cc,
                rum_proxy_rustc=args.rum_proxy_rustc,
                native_cpu=args.native_cpu,
            )
            results.append(res)

    cross_check_results(results)

    md_table = render_markdown_table(results, metadata)
    print(md_table)

    # Print any failure diagnostics
    failures = [r for r in results if not (r.compile_ok and r.run_ok and r.correctness_ok)]
    if failures:
        print("Failures:", file=sys.stderr)
        for f in failures:
            print(f"  - {f.kernel}/{f.language}: {f.correctness_note}", file=sys.stderr)
            if f.compile_stderr:
                print(f"    stderr: {f.compile_stderr}", file=sys.stderr)

    payload = {
        "metadata": metadata,
        "results": [asdict(r) for r in results],
    }

    if not args.no_save:
        out_path = args.output or (RESULTS_DIR / f"bench_{ts_slug}.json")
        out_path.parent.mkdir(parents=True, exist_ok=True)
        out_path.write_text(json.dumps(payload, indent=2) + "\n")
        print(f"JSON results saved to: {out_path}")

    if args.markdown is not None:
        args.markdown.parent.mkdir(parents=True, exist_ok=True)
        args.markdown.write_text(md_table)
        print(f"Markdown summary saved to: {args.markdown}")

    return 1 if failures else 0


if __name__ == "__main__":
    raise SystemExit(main())
