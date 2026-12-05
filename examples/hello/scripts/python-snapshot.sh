#!/bin/sh
# Builds public/python.snap: Python 3 from Alpine (riscv64), started once
# by OpenCPU and saved at its prompt with json, ssl and sqlite3 imported,
# so the playground's `python` opens in milliseconds.
#
#   sh scripts/python-snapshot.sh [python.tar]
#
# Without an argument, fetches the image with the Python test suite's
# script (Alpine packages, about 35 MB). Python and the Alpine packages
# keep their own licenses (PSF, GPL for readline, and others): the
# snapshot contains them, so it is not committed, and publishing it means
# offering their sources as those licenses require.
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
# The image has no /root, where Python keeps its history.
"$root/target/release/opencpu" snapshot --image "$image" -e HOME=/tmp \
  --type 'import json, ssl, sqlite3\n' \
  -o public/python.snap /usr/bin/python3
