#!/bin/sh
# Downloads Alpine's ruby for riscv64 and the libraries it links against
# (not committed to this repository: Ruby's license, OpenSSL, GPL readline
# and others), about 9 MB, and packs them into DIR/ruby.tar, for the
# optional Ruby test:
#
#   tests/ruby/fetch.sh /tmp/rb
#   OPENCPU_RUBY=/tmp/rb/ruby.tar cargo test --release -p opencpu-user --test ruby
#
# Source code: Alpine's aports (main/ruby and the packages below).
set -eu
REPO=https://dl-cdn.alpinelinux.org/alpine/latest-stable/main/riscv64
DIR=${1:?usage: fetch.sh DIR}
mkdir -p "$DIR/apk" "$DIR/root"
for pkg in \
    gmp-6.3.0-r4 \
    libcrypto3-3.5.10-r0 \
    libncursesw-6.6_p20261114-r0 \
    libssl3-3.5.10-r0 \
    libucontext-1.5.2-r0 \
    musl-1.2.6-r7 \
    ncurses-terminfo-base-6.6_p20261114-r0 \
    readline-8.3.3-r1 \
    ruby-4.0.10-r0 \
    ruby-libs-4.0.10-r0 \
    yaml-0.2.7-r0 \
    zlib-1.4-r0 \
; do
    curl -fsSL -o "$DIR/apk/$pkg.apk" "$REPO/$pkg.apk"
    tar -xzf "$DIR/apk/$pkg.apk" -C "$DIR/root" --exclude='.*' 2>/dev/null
done
tar -cf "$DIR/ruby.tar" -C "$DIR/root" .
echo "$DIR/ruby.tar"
