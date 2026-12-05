#!/bin/sh
# Builds public/python.img and public/python.snap: Python 3 from Alpine
# (riscv64) as an image the page fetches in pieces, and Python started
# once over it by OpenCPU and saved at its prompt with json, ssl and
# sqlite3 imported, so the playground's `python` opens in milliseconds.
# The snapshot holds Python's memory and refers to the image's files.
#
#   sh scripts/python-snapshot.sh [python.tar]
#
# Without an argument, fetches the image with the Python test suite's
# script (Alpine packages, about 35 MB). Python and the Alpine packages
# keep their own licenses (PSF, GPL for readline, and others): the image
# and the snapshot contain them, so they are not committed, and publishing
# them means offering their sources as those licenses require.
set -eu
cd "$(dirname "$0")/.."
root=../..
image=${1:-}
if [ -z "$image" ]; then
  dir=$(mktemp -d)
  sh "$root/crates/opencpu-user/tests/python/fetch.sh" "$dir"
  image=$dir/python.tar
fi
cargo build --release -p opencpu-cli --manifest-path "$root/Cargo.toml"
"$root/target/release/opencpu" image -o public/python.img "$image"
# The image has no /root, where Python keeps its history.
"$root/target/release/opencpu" snapshot --image public/python.img -e HOME=/tmp \
  --type 'import json, ssl, sqlite3\n' \
  -o public/python.snap /usr/bin/python3
