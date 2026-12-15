#!/bin/sh
set -eu
test "$(uname -s)" = Linux
case $# in
    0) cargo build --release --locked
       binary=target/release/vibegress ;;
    1) binary=$1 ;;
    *) echo "Usage: sh scripts/package.sh [path/to/vibegress]" >&2; exit 2 ;;
esac
case "$(LC_ALL=C readelf -h "$binary" | grep 'Machine:')" in
    *AArch64) arch=aarch64 ;;
    *X86-64) arch=x86_64 ;;
    *) echo "Unsupported Linux executable" >&2; exit 1 ;;
esac
name="vibegress-linux-$arch"
dir="target/$name"
mkdir -p "$dir"
install -m 755 "$binary" "$dir/vibegress"
install -m 755 packaging/install.sh "$dir/"
install -m 644 packaging/vibegress.service docs/agent.md README.md "$dir/"
(cd "$dir" && sha256sum vibegress install.sh vibegress.service README.md agent.md > SHA256SUMS)
tar -C target -czf "target/$name.tar.gz" "$name/vibegress" "$name/install.sh" \
    "$name/vibegress.service" "$name/README.md" "$name/agent.md" "$name/SHA256SUMS"
sha256sum "target/$name.tar.gz"
