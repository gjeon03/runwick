#!/bin/sh
# Build the windowless Runwick for Linux devices (the background host and the terminal commands).
#   sh scripts/build-linux-host.sh   → <target>/devices/runwick-linux-{x86_64,aarch64}.gz
# scripts/bundle-macos.sh puts them into the app, which copies the right one to a device.
# Needs: brew install zig && cargo install cargo-zigbuild --locked
#        rustup target add x86_64-unknown-linux-gnu aarch64-unknown-linux-gnu
set -eu

ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT"
TARGET_DIR=${CARGO_TARGET_DIR:-"$ROOT/target"}
OUT="$TARGET_DIR/devices"
# The oldest C library it runs with: 2.28 is Debian 10, Ubuntu 18.10 and RHEL 8.
GLIBC=2.28

for tool in zig cargo-zigbuild; do
  command -v "$tool" >/dev/null || { echo "missing $tool (see the top of $0)" >&2; exit 1; }
done
# Panic messages name source files: without this they carry the home folder of whoever builds.
export RUSTFLAGS="${RUSTFLAGS:-} --remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=/cargo --remap-path-prefix=$ROOT=/runwick"
cargo zigbuild --release --locked -p runwick --no-default-features \
  --target "x86_64-unknown-linux-gnu.$GLIBC" --target "aarch64-unknown-linux-gnu.$GLIBC"

mkdir -p "$OUT"
for arch in x86_64 aarch64; do
  BIN="$TARGET_DIR/$arch-unknown-linux-gnu/release/runwick"
  if grep -a -q -F "$HOME/" "$BIN"; then
    echo "$BIN names your home folder ($HOME), do not publish it" >&2
    exit 1
  fi
  if grep -a -q RUNWICK_TEST_WINDOW_CLIENTS "$BIN"; then
    echo "verification hooks in $BIN" >&2
    exit 1
  fi
  gzip -9 -n -c "$BIN" >"$OUT/runwick-linux-$arch.gz"
  echo "built $OUT/runwick-linux-$arch.gz"
done
