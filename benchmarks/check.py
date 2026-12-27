"""Run against an installed release build. Darwin ru_maxrss is in bytes."""
import resource
import statistics
import subprocess
import time
for args in [['--version'], ['check', 'examples/checksum.rum'], ['check', 'examples/hello.rum']]:
    samples = []
    for _ in range(13):
        start = time.perf_counter()
        subprocess.run(['rum', *args], check=True, stdout=subprocess.DEVNULL)
        samples.append((time.perf_counter() - start) * 1000)
    print(args, statistics.median(samples[2:]), statistics.stdev(samples[2:]),
          resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss)
