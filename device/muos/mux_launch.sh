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
mkdir -p "$SPOTY_CONFIG_DIR"

chmod +x "$BIN" 2>/dev/null

# Mapeo de botones a teclas (gptokeyb) para navegar la TUI.
GPTOKEYB="/opt/muos/frontend/gptokeyb2"
[ -x "$GPTOKEYB" ] || GPTOKEYB="$(command -v gptokeyb2 || command -v gptokeyb)"
[ -n "$GPTOKEYB" ] && [ -x "$GPTOKEYB" ] || GPTOKEYB=""
[ -n "$GPTOKEYB" ] && "$GPTOKEYB" "spoty-tui" -c "$APP_DIR/spoty-tui.gptk" &

# La TUI corre dentro de muterm, el terminal integrado de muOS.
/opt/muos/frontend/muterm -s 20 "$BIN"

kill -9 $(pidof gptokeyb2) $(pidof gptokeyb) 2>/dev/null
sync
