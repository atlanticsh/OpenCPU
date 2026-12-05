#!/usr/bin/env python3
"""Python start-up: time from launch until Python answers its first line,
with json, ssl and sqlite3 imported, under qemu-riscv64 and OpenCPU (from
scratch, and from a snapshot taken at the prompt after those imports).
OpenCPU reads Python from an image (`opencpu image`), as the browser
does, and the snapshot is made over it.

    PYTHON_TAR=DIR/python.tar bench/python.py

PYTHON_TAR comes from crates/opencpu-user/tests/python/fetch.sh. The
script unpacks it (for qemu's -L) and builds the image and the snapshot
in a temporary directory. Cases alternate, run by run, so a busy machine slows them
alike; it prints the median of RUNS runs (default 5) as Markdown.
"""

import os
import statistics
import subprocess
import sys
import tarfile
import tempfile
import time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
OPENCPU = os.path.join(ROOT, "target", "release", "opencpu")
QEMU = os.environ.get("QEMU", "qemu-riscv64-static")
RUNS = int(os.environ.get("RUNS", "5"))
IMPORTS = "import json, ssl, sqlite3"
LINE = b"print(6*7)\n"


def until_answer(argv, stdin=b""):
    """Seconds from launch until '42' is printed."""
    start = time.monotonic()
    p = subprocess.Popen(
        argv, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL
    )
    p.stdin.write(stdin)
    p.stdin.flush()
    out = b""
    while b"42" not in out:
        chunk = os.read(p.stdout.fileno(), 65536)
        if not chunk:
            raise RuntimeError(f"{argv[0]}: no answer: {out[-200:]!r}")
        out += chunk
    elapsed = time.monotonic() - start
    p.kill()
    p.wait()
    return elapsed


def main():
    tar = os.environ.get("PYTHON_TAR")
    if not tar:
        sys.exit("set PYTHON_TAR (crates/opencpu-user/tests/python/fetch.sh)")
    with tempfile.TemporaryDirectory() as tmp:
        rootfs = os.path.join(tmp, "root")
        with tarfile.open(tar) as t:
            t.extractall(rootfs, filter="tar")
        image = os.path.join(tmp, "python.img")
        subprocess.run(
            [OPENCPU, "image", "-o", image, tar],
            check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        )
        snap = os.path.join(tmp, "python.snap")
        subprocess.run(
            [OPENCPU, "snapshot", "--image", image, "-e", "HOME=/tmp",
             "-e", "PYTHON_BASIC_REPL=1", "--type", IMPORTS + "\\n",
             "-o", snap, "/usr/bin/python3"],
            check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        )
        code = f"{IMPORTS}; print(6*7)"
        cases = {
            "qemu-riscv64": lambda: until_answer(
                # Libraries from the image only: where a path is missing
                # under -L, qemu falls back to this machine's /lib.
                [QEMU, "-L", rootfs, "-E", "LD_LIBRARY_PATH=/usr/lib:/lib",
                 os.path.join(rootfs, "usr/bin/python3"), "-c", code]
            ),
            "OpenCPU, from scratch": lambda: until_answer(
                [OPENCPU, "run", "--image", image, "/usr/bin/python3", "-c", code]
            ),
            "OpenCPU, from a snapshot": lambda: until_answer(
                [OPENCPU, "run", "--image", image, "--snapshot", snap], LINE
            ),
        }
        for run in cases.values():  # warm-up
            run()
        times = {name: [] for name in cases}
        for _ in range(RUNS):
            for name, run in cases.items():
                times[name].append(run())
        qemu = statistics.median(times["qemu-riscv64"])
        print("| Case | Time to first answer | vs. qemu |")
        print("|---|---|---|")
        for name, t in times.items():
            m = statistics.median(t)
            print(f"| {name} | {m:.3f} s | {m / qemu:.2f}× |")
        print(
            f"\nImage: {os.path.getsize(image) / 1e6:.1f} MB "
            f"(the tar: {os.path.getsize(tar) / 1e6:.1f} MB); "
            f"snapshot: {os.path.getsize(snap) / 1e6:.1f} MB"
        )


if __name__ == "__main__":
    main()
