#!/bin/sh
# Builds public/busybox.img, the file system the page boots the shell from:
# Alpine's static BusyBox for riscv64 with its applets linked in /bin, the
# files in image/ (/etc/profile, /etc/motd…) and a home directory, as an
# image (`opencpu image`) the page fetches in pieces.
#
# BusyBox is GPL-2.0 and not committed: without an argument it is fetched
# from Alpine (crates/opencpu-user/tests/busybox/fetch.sh, about 1 MB).
#
# Usage: scripts/image.sh [path to a riscv64 busybox]
set -eu
here=$(cd "$(dirname "$0")/.." && pwd)
repo=$(cd "$here/../.." && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

busybox=${1:-}
if [ -z "$busybox" ]; then
    busybox=$("$repo/crates/opencpu-user/tests/busybox/fetch.sh" "$work/fetch")
fi

root="$work/root"
mkdir -p "$root/bin" "$root/root" "$root/home/guest"
cp "$busybox" "$root/bin/busybox"
chmod 755 "$root/bin/busybox"
cp -R "$here/image/." "$root/"

# The applet list comes from BusyBox itself, run by OpenCPU.
cargo run -q --release --manifest-path "$repo/Cargo.toml" -p opencpu-cli -- \
    run "$root/bin/busybox" --list > "$work/applets"
for applet in $(cat "$work/applets"); do
    [ "$applet" = busybox ] || ln -s busybox "$root/bin/$applet"
done

tar="$work/busybox.tar"
tar --numeric-owner --owner=0 --group=0 -C "$root" --exclude=./home/guest -cf "$tar" .
tar --numeric-owner --owner=1000 --group=1000 -C "$root" -rf "$tar" ./home/guest
out="$here/public/busybox.img"
cargo run -q --release --manifest-path "$repo/Cargo.toml" -p opencpu-cli -- \
    image -o "$out" "$tar"
echo "$out: $(wc -c < "$out") bytes, $(wc -l < "$work/applets") applets"
