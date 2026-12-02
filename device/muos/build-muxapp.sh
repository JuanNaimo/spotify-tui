#!/bin/bash
# Compila spoty-tui para aarch64 (muOS) y arma el .muxapp.
# Requisitos: rustup (target aarch64-unknown-linux-musl), cargo-zigbuild,
# gcc-aarch64-linux-gnu, zip. Uso: ./build-muxapp.sh [version]
set -euo pipefail
cd "$(dirname "$0")/../.."
ROOT="$(pwd)"
VERSION="${1:-0.1.0}"
TARGET="aarch64-unknown-linux-musl"
BUILD="$ROOT/build/muos"

source "$HOME/.cargo/env"
rustup target add "$TARGET" >/dev/null 2>&1 || true
command -v zig >/dev/null 2>&1 || cargo install cargo-zigbuild >/dev/null 2>&1

mkdir -p "$BUILD"

# 1) Binario estático aarch64-musl.
cargo zigbuild --release --target "$TARGET"
BIN="$ROOT/target/$TARGET/release/spoty-tui"
file "$BIN"

# 2) Empaquetado .muxapp: zip sin comprimir con carpeta raíz spoty-tui/.
STAGE="$BUILD/stage/spoty-tui"
rm -rf "$BUILD/stage"
mkdir -p "$STAGE/bin" "$STAGE/glyph"
cp "$BIN" "$STAGE/bin/spoty-tui"
cp "$ROOT/device/muos/mux_launch.sh" "$STAGE/"
[ -f "$ROOT/device/muos/glyph/spoty-tui.png" ] && \
  cp "$ROOT/device/muos/glyph/spoty-tui.png" "$STAGE/glyph/" || true
rm -f "$ROOT/spoty-tui-$VERSION.muxapp"
(cd "$BUILD/stage" && zip -0 -r "$ROOT/spoty-tui-$VERSION.muxapp" spoty-tui) >/dev/null
echo "OK: $ROOT/spoty-tui-$VERSION.muxapp"
