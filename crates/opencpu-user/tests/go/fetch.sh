#!/bin/sh
# Downloads Alpine's Go toolchain for riscv64 (not committed to this
# repository), about 54 MB, without the C compiler it depends on for cgo,
# and packs it into DIR/go.tar, for the optional Go test:
#
#   tests/go/fetch.sh /tmp/go
#   OPENCPU_GO=/tmp/go/go.tar cargo test --release -p opencpu-user --test go
#
# Source code: Alpine's aports (community/go).
set -eu
REPO=https://dl-cdn.alpinelinux.org/alpine/latest-stable/community/riscv64
DIR=${1:?usage: fetch.sh DIR}
mkdir -p "$DIR/apk" "$DIR/root"
for pkg in go-1.27.4-r0; do
    curl -fsSL -o "$DIR/apk/$pkg.apk" "$REPO/$pkg.apk"
    tar -xzf "$DIR/apk/$pkg.apk" -C "$DIR/root" --exclude='.*' 2>/dev/null
done
tar -cf "$DIR/go.tar" -C "$DIR/root" .
echo "$DIR/go.tar"
