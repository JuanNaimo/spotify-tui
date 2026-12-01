#!/bin/bash
# Compila spoty-tui para aarch64 (muOS) y arma el .muxapp.
# Requisitos: rustup (target aarch64-unknown-linux-musl), cargo-zigbuild,
# gcc-aarch64-linux-gnu, curl, zip. Uso: ./build-muxapp.sh [version]
set -euo pipefail
cd "$(dirname "$0")/../.."
ROOT="$(pwd)"
VERSION="${1:-0.1.0}"
TARGET="aarch64-unknown-linux-musl"
BUILD="$ROOT/build/muos"
PREFIX="$BUILD/alsa-aarch64"

source "$HOME/.cargo/env"
rustup target add "$TARGET" >/dev/null 2>&1 || true
command -v zig >/dev/null 2>&1 || cargo install cargo-zigbuild >/dev/null 2>&1

mkdir -p "$BUILD"
pushd "$BUILD" >/dev/null

# 1) alsa-lib cross-compilado para aarch64 (alsa-sys no la incluye).
ALSA_VERSION=1.2.14
ALSA_TARBALL="alsa-lib-$ALSA_VERSION.tar.bz2"
ALSA_URL="https://www.alsa-project.org/files/pub/lib/$ALSA_TARBALL"
[ -f "$ALSA_TARBALL" ] || curl -fLO "$ALSA_URL"
[ -d "alsa-lib-$ALSA_VERSION" ] || tar xjf "$ALSA_TARBALL"
[ -f "$PREFIX/lib/libasound.a" ] || {
  pushd "alsa-lib-$ALSA_VERSION" >/dev/null
  CC="zig cc -target aarch64-linux-musl" \
  ./configure --host=aarch64-linux-gnu --prefix="$PREFIX" \
    --disable-python --disable-debug --enable-static --disable-shared
  make -j"$(nproc)" && make install
  popd >/dev/null
}
export PKG_CONFIG_SYSROOT_DIR="$PREFIX"
export PKG_CONFIG_PATH="$PREFIX/lib/pkgconfig"
export ALSA_DIR="$PREFIX"

# 2) Binario estático aarch64-musl.
popd >/dev/null
cargo zigbuild --release --target "$TARGET"
BIN="$ROOT/target/$TARGET/release/spoty-tui"
file "$BIN"

# 3) Empaquetado .muxapp: zip sin comprimir con carpeta raíz spoty-tui/.
STAGE="$BUILD/stage/spoty-tui"
rm -rf "$BUILD/stage"
mkdir -p "$STAGE/bin" "$STAGE/glyph"
cp "$BIN" "$STAGE/bin/spoty-tui"
cp "$ROOT/device/muos/mux_launch.sh" "$STAGE/"
cp "$ROOT/device/muos/spoty-tui.gptk" "$STAGE/"
[ -f "$ROOT/device/muos/glyph/spoty-tui.png" ] && \
  cp "$ROOT/device/muos/glyph/spoty-tui.png" "$STAGE/glyph/" || true
(cd "$BUILD/stage" && zip -0 -r "$ROOT/spoty-tui-$VERSION.muxapp" spoty-tui) >/dev/null
echo "OK: $ROOT/spoty-tui-$VERSION.muxapp"
