#!/bin/sh
# Builds the official riscv-tests ISA suites that OpenCPU supports (rv64ui,
# rv64um, rv64ua, rv64uf, rv64ud, rv64uc) as static Linux user-mode executables, using env/riscv_test.h
# instead of the machine-mode environment.
#
# Usage: build.sh [path to a riscv-tests checkout]
# Without a path, the pinned commit is fetched into a temporary directory.
# Needs git, clang and ld.lld with the RISC-V target.
set -eu
COMMIT=9117a35d5a906a1380d50d4d6b87be5e6d29be82
HERE=$(cd "$(dirname "$0")" && pwd)

if [ $# -ge 1 ]; then
    SRC=$(cd "$1" && pwd)
else
    SRC=$(mktemp -d)
    trap 'rm -rf "$SRC"' EXIT
    git -C "$SRC" init -q
    git -C "$SRC" fetch -q --depth 1 https://github.com/riscv-software-src/riscv-tests.git "$COMMIT"
    git -C "$SRC" checkout -q FETCH_HEAD
fi

rm -f "$HERE"/*.elf
build() { # suite, test, march
    obj=$(mktemp)
    clang --target=riscv64-linux-gnu -march="$3" -mabi=lp64 -c \
        -I "$HERE/env" -I "$SRC/isa/macros/scalar" \
        "$SRC/isa/$1/$2.S" -o "$obj"
    # --omagic: one writable, executable segment. rvc writes into .text and
    # fence_i runs code it wrote into .data.
    ld.lld -static -nostdlib --omagic -e _start "$obj" -o "$HERE/$1-$2.elf"
    rm "$obj"
}

tests_of() { # suite
    sed -n '/_sc_tests = /,/^$/p' "$SRC/isa/$1/Makefrag" | tr -d '\\' | tail -n +2
}
for t in $(tests_of rv64ui); do build rv64ui "$t" rv64i_zifencei; done
for t in $(tests_of rv64um); do build rv64um "$t" rv64im; done
for t in $(tests_of rv64ua); do build rv64ua "$t" rv64ia; done
for t in $(tests_of rv64uf); do build rv64uf "$t" rv64if_zicsr; done
for t in $(tests_of rv64ud); do build rv64ud "$t" rv64ifd_zicsr; done
build rv64uc rvc rv64ic_zifencei
echo "built $(ls "$HERE"/*.elf | wc -l) tests from riscv-tests $COMMIT"
