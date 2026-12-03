#!/bin/sh
# Builds the benchmark programs: RISC-V (static, musl) and native x86-64
# versions of each C program in src/.
#
# MUSL: an unpacked Alpine riscv64 musl-dev package; COMPILER_RT: Alpine's
# libclang_rt.builtins-riscv64.a (see crates/opencpu-user/tests/programs).
set -eu
cd "$(dirname "$0")"
: "${MUSL:?set MUSL to an unpacked Alpine riscv64 musl-dev package}"
: "${COMPILER_RT:?set COMPILER_RT to libclang_rt.builtins-riscv64.a}"
mkdir -p bin
lib="$MUSL/usr/lib"
for prog in cpu fp syscall; do
    clang --target=riscv64-linux-musl -march=rv64gc -mabi=lp64d -O2 \
        -nostdlib -static -fuse-ld=lld -isystem "$MUSL/usr/include" \
        "$lib/crt1.o" "$lib/crti.o" "src/$prog.c" "$lib/libc.a" "$COMPILER_RT" "$lib/crtn.o" \
        -o "bin/$prog.riscv"
    llvm-strip "bin/$prog.riscv"
    clang -O2 "src/$prog.c" -o "bin/$prog.native" -lm
done
echo "built: $(ls bin | tr '\n' ' ')"
