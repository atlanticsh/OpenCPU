#!/bin/sh
# Rebuilds the opencpu-user test programs and their expected results, which
# come from running them under qemu-riscv64.
#
# args.s and illegal.s: static RV64IC executables without libc (clang, ld.lld).
# hello.c, interact.c, fstest.c, proctest.c, memtest.c, threadtest.c, evtest.c,
# sigtest.c, socktest.c, nettest.c, restest.c, permtest.c, iotest.c and
# jobtest.c: static, linked against musl. Set MUSL to an unpacked Alpine
# riscv64 musl-dev package and COMPILER_RT to libclang_rt.builtins-riscv64.a
# from Alpine's compiler-rt package; without them the C programs are kept as
# they are. interact.elf needs a terminal, so it has no recorded output.
set -eu
cd "$(dirname "$0")"
QEMU=${QEMU:-qemu-riscv64-static}
# memtest crashes children on purpose: no core files.
ulimit -c 0
# proctest expects SIGPIPE's default action, which some shells and tools
# leave ignored for their children.
trap - PIPE

for src in args illegal machtest; do
    clang --target=riscv64-linux-gnu -march=rv64ic -mabi=lp64 -c "$src.s" -o "$src.o"
    ld.lld -static -nostdlib -e _start "$src.o" -o "$src.elf"
    rm "$src.o"
done

if [ -n "${MUSL:-}" ] && [ -n "${COMPILER_RT:-}" ]; then
    lib="$MUSL/usr/lib"
    for c in hello interact fstest proctest memtest threadtest evtest sigtest socktest nettest \
        restest permtest iotest jobtest; do
        clang --target=riscv64-linux-musl -march=rv64gc -mabi=lp64d -O2 \
            -nostdlib -static -fuse-ld=lld -isystem "$MUSL/usr/include" \
            "$lib/crt1.o" "$lib/crti.o" "$c.c" "$lib/libc.a" "$COMPILER_RT" "$lib/crtn.o" \
            -o "$c.elf"
        llvm-strip "$c.elf"
    done
fi

# Expected output: stdout, stderr and exit status under qemu.
record() { # name, args...
    name=$1
    shift
    status=0
    "$QEMU" "./$name.elf" "$@" > "$name.out" 2> "$name.err" || status=$?
    echo "$status" > "$name.status"
}
record args one "two words" three
record hello a b
# fstest works in its current directory: give it an empty one.
work=$(mktemp -d)
status=0
(cd "$work" && "$QEMU" "$OLDPWD/fstest.elf") > fstest.out 2> fstest.err || status=$?
echo "$status" > fstest.status
rmdir "$work"
rm -f fstest.err
# socktest binds socket paths in its current directory: an empty one too.
work=$(mktemp -d)
status=0
(cd "$work" && "$QEMU" "$OLDPWD/socktest.elf") > socktest.out 2> socktest.err || status=$?
echo "$status" > socktest.status
rm -rf "$work"
rm -f socktest.err
rm -f args.err
# proctest runs itself with execve: give qemu its absolute path.
status=0
"$QEMU" "$PWD/proctest.elf" > proctest.out 2> proctest.err || status=$?
echo "$status" > proctest.status
rm -f proctest.err
status=0
"$QEMU" ./memtest.elf > memtest.out 2> memtest.err || status=$?
echo "$status" > memtest.status
rm -f memtest.err
status=0
"$QEMU" ./threadtest.elf > threadtest.out 2> threadtest.err || status=$?
echo "$status" > threadtest.status
rm -f threadtest.err
status=0
"$QEMU" ./evtest.elf > evtest.out 2> evtest.err || status=$?
echo "$status" > evtest.status
rm -f evtest.err
status=0
"$QEMU" ./sigtest.elf > sigtest.out 2> sigtest.err || status=$?
echo "$status" > sigtest.status
rm -f sigtest.err

# nettest talks to an echo server on this machine's loopback (10.0.2.2 in
# OpenCPU's tests); the ports change from run to run, the output does not.
fifo=$(mktemp -u)
mkfifo "$fifo"
python3 echo-server.py > "$fifo" &
server=$!
read -r port closed < "$fifo"
rm "$fifo"
status=0
"$QEMU" ./nettest.elf 127.0.0.1 "$port" "$closed" > nettest.out 2> nettest.err || status=$?
echo "$status" > nettest.status
kill "$server"
rm -f nettest.err

# restest, permtest and iotest run as an ordinary user (root passes the
# permission checks they expect to fail); permtest and iotest work in an
# empty directory.
status=0
"$QEMU" ./restest.elf > restest.out 2> restest.err || status=$?
echo "$status" > restest.status
rm -f restest.err
for name in permtest iotest; do
    work=$(mktemp -d)
    status=0
    (cd "$work" && "$QEMU" "$OLDPWD/$name.elf" one "two words") > "$name.out" 2> "$name.err" || status=$?
    echo "$status" > "$name.status"
    rm -rf "$work"
    rm -f "$name.err"
done
# jobtest makes its own terminals; its input is not one.
status=0
"$QEMU" ./jobtest.elf < /dev/null > jobtest.out 2> jobtest.err || status=$?
echo "$status" > jobtest.status
rm -f jobtest.err
