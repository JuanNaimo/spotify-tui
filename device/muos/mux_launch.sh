#!/bin/sh
# HELP: Spotify TUI
# ICON: spoty-tui
# GRID: spoty-tui

. /opt/muos/script/var/func.sh

SETUP_APP "spoty-tui" ""

APP_DIR="${1:-$(cd "$(dirname "$0")" && pwd)}"
BIN="$APP_DIR/bin/spoty-tui"

export SPOTY_CONFIG_DIR="$APP_DIR/data"
export SPOTY_ALSA_DEVICE="${SPOTY_ALSA_DEVICE:-default}"
export SPOTY_OSK=1  # teclado en pantalla para buscar con el joystick
export SPOTY_ASCII=1
mkdir -p "$SPOTY_CONFIG_DIR"

chmod +x "$BIN" 2>/dev/null

# La TUI corre dentro de muterm, el terminal integrado de muOS.
/opt/muos/frontend/muterm -s 20 "$BIN"

sync
