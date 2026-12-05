#!/bin/sh
# Downloads Alpine's python3 for riscv64 and the libraries it links against
# (not committed to this repository: PSF, OpenSSL, GPL readline and other
# licenses) and packs them into DIR/python.tar, for the optional Python
# test:
#
#   tests/python/fetch.sh /tmp/py
#   OPENCPU_PYTHON=/tmp/py/python.tar cargo test --release -p opencpu-user --test python
#
# Source code: Alpine's aports (main/python3 and the packages below).
set -eu
REPO=https://dl-cdn.alpinelinux.org/alpine/latest-stable/main/riscv64
DIR=${1:?usage: fetch.sh DIR}
mkdir -p "$DIR/apk" "$DIR/root"
for pkg in \
    libbz2-1.0.8-r6 \
    libcrypto3-3.5.10-r0 \
    libexpat-2.11.0-r0 \
    libffi-3.8.2-r1 \
    libgcc-15.2.0-r9 \
    libncursesw-6.6_p20261114-r0 \
    libpanelw-6.6_p20261114-r0 \
    libssl3-3.5.10-r0 \
    libstdc++-15.2.0-r9 \
    mpdecimal-4.0.1-r0 \
    musl-1.2.6-r7 \
    ncurses-terminfo-base-6.6_p20261114-r0 \
    python3-3.14.10-r1 \
    readline-8.3.3-r1 \
    sqlite-libs-3.54.1-r0 \
    xz-libs-5.8.4-r0 \
    zlib-1.4-r0 \
; do
    curl -fsSL -o "$DIR/apk/$pkg.apk" "$REPO/$pkg.apk"
    tar -xzf "$DIR/apk/$pkg.apk" -C "$DIR/root" --exclude='.*' 2>/dev/null
done
tar -cf "$DIR/python.tar" -C "$DIR/root" .
echo "$DIR/python.tar"
