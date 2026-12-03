#!/bin/sh
# Downloads Alpine's static BusyBox for riscv64 (GPL-2.0, not committed to
# this repository) into DIR, for the optional BusyBox tests:
#
#   tests/busybox/fetch.sh /tmp/bb
#   OPENCPU_BUSYBOX=/tmp/bb/busybox cargo test -p opencpu-user --test busybox
#
# Source code: https://busybox.net and Alpine's aports (main/busybox).
set -eu
VERSION=1.37.0-r32
URL="https://dl-cdn.alpinelinux.org/alpine/latest-stable/main/riscv64/busybox-static-$VERSION.apk"
DIR=${1:?usage: fetch.sh DIR}
mkdir -p "$DIR"
curl -fsSL -o "$DIR/busybox-static.apk" "$URL"
tar -xzf "$DIR/busybox-static.apk" -C "$DIR" bin/busybox.static 2>/dev/null
mv "$DIR/bin/busybox.static" "$DIR/busybox"
rmdir "$DIR/bin"
echo "$DIR/busybox"
