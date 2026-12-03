#!/usr/bin/env python3
"""Times the benchmarks natively, under qemu-riscv64 and under OpenCPU, and
prints a Markdown table (median wall time of RUNS runs, after one warm-up).

Needs bench/bin (build.sh), a release build of the CLI (cargo build
--release -p opencpu-cli), qemu-riscv64-static and, for the BusyBox rows,
BUSYBOX pointing to Alpine's static riscv64 BusyBox
(crates/opencpu-user/tests/busybox/fetch.sh).

Environment: RUNS (default 3), QEMU, OPENCPU, BUSYBOX, ONLY (comma-separated
case names)."""

import os
import shutil
import statistics
import subprocess
import tarfile
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
RUNS = int(os.environ.get("RUNS", 3))
QEMU = os.environ.get("QEMU", "qemu-riscv64-static")
OPENCPU = os.environ.get("OPENCPU", os.path.join(HERE, "..", "target", "release", "opencpu"))
BUSYBOX = os.environ.get("BUSYBOX")
ONLY = set(filter(None, os.environ.get("ONLY", "").split(",")))


def timed(cmd, cwd):
    """Median seconds of RUNS runs of cmd (after a warm-up), and its output."""
    out = subprocess.run(cmd, cwd=cwd, capture_output=True, check=True).stdout
    times = []
    for _ in range(RUNS):
        start = time.perf_counter()
        subprocess.run(cmd, cwd=cwd, capture_output=True, check=True)
        times.append(time.perf_counter() - start)
    return statistics.median(times), out


def make_workdir():
    """A directory with the benchmark data, and the same tree as a tar image
    (BusyBox at /bin/busybox, data in /work)."""
    work = tempfile.mkdtemp(prefix="opencpu-bench-")
    data = os.path.join(work, "root", "work")
    os.makedirs(data)
    os.makedirs(os.path.join(work, "root", "bin"))
    with open(os.path.join(data, "blob"), "wb") as f:
        f.write(os.urandom(4 << 20))
    with open(os.path.join(data, "lines"), "w") as f:
        import random

        rng = random.Random(1)
        for _ in range(50000):
            f.write(f"{rng.randint(0, 10**9)} {rng.choice(['alpha', 'beta', 'gamma'])}\n")
    if BUSYBOX:
        shutil.copy(BUSYBOX, os.path.join(work, "root", "bin", "busybox"))
    image = os.path.join(work, "image.tar")
    with tarfile.open(image, "w") as tar:
        tar.add(os.path.join(work, "root"), arcname=".")
    return work, data, image


def main():
    work, data, image = make_workdir()
    bins = os.path.join(HERE, "bin")
    cases = []
    for prog in ["cpu", "fp", "syscall"]:
        riscv = os.path.join(bins, f"{prog}.riscv")
        cases.append(
            (
                prog,
                [os.path.join(bins, f"{prog}.native")],
                [QEMU, riscv],
                [OPENCPU, "run", riscv],
            )
        )
    if BUSYBOX:
        bb = os.path.join(work, "root", "bin", "busybox")
        for name, args in [
            ("busybox true", ["true"]),
            ("sha256sum 4 MB", ["sha256sum", "blob"]),
            ("sort 50k lines", ["sort", "lines"]),
            ("awk float loop", ["awk", "BEGIN { s = 0; for (i = 0; i < 200000; i++) s += i * 0.5; print s }"]),
        ]:
            cases.append(
                (
                    name,
                    None,
                    [QEMU, bb, *args],
                    [OPENCPU, "run", "--image", image, "--cwd", "/work", "/bin/busybox", *args],
                )
            )

    print("| Case | Native | qemu-riscv64 | OpenCPU | OpenCPU / qemu |")
    print("|---|---|---|---|---|")
    for name, native, qemu, opencpu in cases:
        if ONLY and name not in ONLY:
            continue
        n = timed(native, data)[0] if native else None
        q, q_out = timed(qemu, data)
        o, o_out = timed(opencpu, data)
        same = "" if q_out == o_out or name == "syscall" else " (output differs!)"
        fmt = lambda t: f"{t:.3f} s" if t is not None else "—"
        print(f"| {name} | {fmt(n)} | {fmt(q)} | {fmt(o)} | {o / q:.1f}×{same} |", flush=True)
    shutil.rmtree(work)


if __name__ == "__main__":
    main()
