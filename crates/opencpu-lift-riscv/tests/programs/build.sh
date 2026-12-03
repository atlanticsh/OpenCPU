#!/bin/sh
# Rebuilds the test programs and their expected results.
#
# Each NAME.s becomes NAME.elf, a static RV64IC Linux executable without libc
# (needs clang and ld.lld with the RISC-V target). The expected stdout
# (NAME.out) and exit status (NAME.status) come from running it under
# qemu-riscv64, the reference the OpenCPU tests compare against.
set -eu
cd "$(dirname "$0")"
QEMU=${QEMU:-qemu-riscv64-static}
python3 gen_fpdiff.py
for src in fib factorial sort bits fpdiff; do
    case $src in
        fpdiff) march=rv64gc ;;
        *) march=rv64ic ;;
    esac
    clang --target=riscv64-linux-gnu -march=$march -mabi=lp64 -c "$src.s" -o "$src.o"
    ld.lld -static -nostdlib -e _start "$src.o" -o "$src.elf"
    rm "$src.o"
    status=0
    "$QEMU" "./$src.elf" > "$src.out" || status=$?
    echo "$status" > "$src.status"
done
