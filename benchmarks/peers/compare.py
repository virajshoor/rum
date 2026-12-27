"""Apple Silicon peer comparison. Requires blood, zero, rum, rumc and clang."""
import json
import math
import os
import platform
import shutil
import statistics
import subprocess
import tempfile
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
if (platform.system(), platform.machine()) != ("Darwin", "arm64"):
    raise SystemExit("This comparison requires macOS ARM64")

def tool(name):
    value = shutil.which(os.environ.get(name.upper(), name))
    if not value:
        raise SystemExit("Missing " + name)
    return str(Path(value).absolute())

blood, zero, rum, rumc, cc = map(tool, ["blood", "zero", "rum", "rumc", "clang"])

def run(argv, cwd):
    start = time.perf_counter_ns()
    result = subprocess.run(argv, cwd=cwd, capture_output=True, text=True)
    elapsed = (time.perf_counter_ns() - start) / 1e6
    if result.returncode:
        raise SystemExit(result.stdout + result.stderr)
    return elapsed, result.stdout.strip()

def samples(commands, verify):
    times = {name: [] for name in commands}
    keys = list(commands)
    for r in range(15):
        for k in keys:
            elapsed, stdout = run(*commands[k])
            verify(stdout)
            if r >= 3:
                times[k].append(elapsed)
        keys = keys[1:] + keys[:1]
    return {k: dict(median_ms=statistics.median(v), sd_ms=statistics.stdev(v),
                    observations_ms=v) for k, v in times.items()}

def assemble_verified_leaf(root):
    # AArch64 add x0,x0,x0,lsl #1 / eor x0,x0,x1 / add x1,x1,#1 / ret.
    # No memory or platform services. Both ABIs use x0 and x1 as arguments.
    code = bytes.fromhex("0004008b 000001ca 21040091 " * 16 + "c0035fd6")
    _, receipt = run([zero, "verify-leaf", "--target", "linux-aarch64",
                      "--hex", code.hex()], root)
    proof = json.loads(receipt)
    if not proof["ok"] or proof["bytes"] != len(code):
        raise SystemExit(receipt)
    (root / "leaf.s").write_text(".text\n.globl _step\n_step:\n.byte " +
                                  ",".join(map(str, code)) + "\n")
    (root / "host.c").write_text(r'''
#include <inttypes.h>
#include <stdio.h>
extern uint64_t step(uint64_t x, uint64_t i);
int main(void) {
    uint64_t x = 42;
    for (uint64_t i = 0; i < 50000000; i += 16) x = step(x, i);
    printf("%" PRIu64 "\n", x);
}
''')
    run([cc, "-O3", "-flto=thin", "host.c", "leaf.s", "-o", "leaf"], root)
    return proof

def compare(name, root):
    d = root / name
    (d / "src").mkdir(parents=True)
    (d / "package.blood").write_text('Package { name: "' + name + '", entry: "' + name + '.main" }\n')
    shutil.copy(HERE / (name + ".blood"), d / "src")
    src = HERE / "series.rum" if name == "series" else HERE.parent / "kernels/dot/dot.rum"
    shutil.copy(src, d / "main.rum")
    run([blood, "build", "--release", "--opt", "3", "--lto", "thin", "-o", "blood-app"], d)
    run([rumc, "main.rum", "--profile", "performance", "-o", "rum-app"], d)
    apps = {"Blood": "blood-app", "Rum": "rum-app"}
    stats = {}
    if name == "series":
        stats["zero_verification"] = assemble_verified_leaf(d)
        apps["Zero leaf + C"] = "leaf"

    def verify(text):
        if name == "series":
            if text != "17309281624788420650":
                raise SystemExit("invalid recurrence: " + text)
        elif not math.isclose(float(text.split(":")[1]), 0.02450670393506321, rel_tol=1e-10):
            raise SystemExit("invalid dot product: " + text)

    stats["executable_bytes"] = {k: (d / v).stat().st_size for k, v in apps.items()}
    stats["execution"] = samples({k: (["./" + v], d) for k, v in apps.items()}, verify)
    stats["check"] = samples({"Rum": ([rum, "check", "main.rum"], d),
                              "Blood": ([blood, "check"], d)}, lambda _: None)
    return stats

with tempfile.TemporaryDirectory() as tmp:
    root = Path(tmp)
    metadata = {name: run([path, "--version"], root)[1].splitlines()[0]
                for name, path in [("blood", blood), ("rum", rum), ("clang", cc),
                                   ("rustc", tool("rustc"))]}
    metadata["zero"] = run([zero, "--help"], root)[1].splitlines()[0]
    metadata["system"] = platform.platform()
    metadata["cpu"] = run(["sysctl", "-n", "machdep.cpu.brand_string"], root)[1]
    print(json.dumps({"metadata": metadata, "series": compare("series", root),
                      "dot": compare("dot", root)}, indent=2))
