"""Measure end-to-end CPU dispatch with identical numerics and data."""
import ast
import json
import os
import platform
import shutil
import statistics
import subprocess
import tempfile
from pathlib import Path

def output(*args):
    return subprocess.check_output(args, text=True).strip()

here = Path(__file__).resolve().parent
flags = ["--profile", "performance", "--target", "native"]
report = {"os": platform.platform(), "rustc": output("rustc", "--version"),
          "flags": flags, "length": 1048576, "warmups": 3, "samples": 15}
if platform.system() == "Darwin":
    report["cpu"] = output("sysctl", "-n", "machdep.cpu.brand_string")

def measure(compiler, src):
    binary = work / "bench"
    compiler = shutil.which(compiler)
    output(compiler, str(src), *flags, "-o", str(binary))
    result = {"compiler": output(compiler, "--version"), "bytes": binary.stat().st_size}
    for line in output(str(binary)).splitlines():
        key, values = line.split(" ", 1)
        samples = ast.literal_eval(values)
        assert len(samples) == report["samples"]
        result[key] = {"samples": samples, "median": statistics.median(samples),
                       "stdev": statistics.stdev(samples)}
    return result

with tempfile.TemporaryDirectory() as tmp:
    work = Path(tmp)
    src = here / "kernel.rum"
    if "RUMC_01" in os.environ:
        # Use the same harness on 0.1, substituting its expression API for both paths.
        old = work / "old.rum"
        old.write_text(src.read_text().replace("@kernel", "")
                       .replace("energy::run(x,y,dst)", "compute::dispatch(compute::Target::Cpu,black_box(energy::EXPR),x,y,dst)")
                       .replace("energy::EXPR", "{use compute::Expr::*; Add(&Mul(&Sub(&A,&B),&Add(&A,&B)),&Mul(&A,&B))}")
                       .replace('println!("compiled_ns', 'println!("repeat_expression_ns'))
        report["old"] = measure(os.environ["RUMC_01"], old)
    report["current"] = measure(os.environ.get("RUMC", "rumc"), src)
print(json.dumps(report, indent=2))
