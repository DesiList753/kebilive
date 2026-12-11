#!/usr/bin/env bash
# Genera el icono de KebiLive con Kebi, la mascota (capas en resources/brand/kebi):
#   resources/windows/AppIcon.ico   el del .exe y el instalador (16-40 px la cabeza; 48-256 px con el anillo)
#   docs/icon.png                   el del README (256 px)
# Necesita Node, Microsoft Edge (dibuja el SVG) y PowerShell (reescala).
set -euo pipefail
cd "$(dirname "$0")/.."
EDGE="${EDGE:-/c/Program Files (x86)/Microsoft/Edge/Application/msedge.exe}"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
for kind in ring head; do
  node scripts/icon/kebi-icon.mjs "$kind" 0.55 "$TMP/$kind.html"
  "$EDGE" --headless=new --disable-gpu --hide-scrollbars --default-background-color=00000000 \
    --window-size=1024,1024 --screenshot="$(cygpath -w "$TMP/$kind.png")" "file:///$(cygpath -m "$TMP/$kind.html")" 2>/dev/null
done
powershell -NoProfile -ExecutionPolicy Bypass -File scripts/icon/resize.ps1 -Dir "$(cygpath -w "$TMP")"
node scripts/icon/ico.mjs "$TMP" resources/windows/AppIcon.ico
cp "$TMP/icon-256.png" docs/icon.png
echo "resources/windows/AppIcon.ico y docs/icon.png listos"
