#!/bin/sh
# Compila y empaqueta para Windows la versión de Cargo.toml:
#
#   dist/Midulive-X.Y.Z-windows-x64.zip         carpeta Midulive con Midulive.exe y las licencias
#   dist/Midulive-X.Y.Z-windows-x64.zip.sha256  su suma
#
# Se ejecuta en Windows desde Git Bash (viene con Git para Windows y en los runners
# de GitHub). El .exe no va firmado: la primera vez SmartScreen avisa y hay que
# pulsar «Más información» → «Ejecutar de todas formas».
set -eu
cd "$(dirname "$0")/.."

VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
NAME="Midulive-$VERSION-windows-x64"
ZIP="dist/$NAME.zip"
STAGE="dist/windows/Midulive"

# Sin Client ID de Twitch la app publicada no podría iniciar sesión en Twitch.
if [ -z "${MIDULIVE_TWITCH_CLIENT_ID:-}" ] && ! grep -Eq '^MIDULIVE_TWITCH_CLIENT_ID=.+' .env.local 2>/dev/null; then
	echo "Error: falta MIDULIVE_TWITCH_CLIENT_ID (en el entorno o en .env.local)" >&2
	exit 1
fi

cargo build --release --locked

rm -rf "$STAGE" "$ZIP" "$ZIP.sha256"
mkdir -p "$STAGE"
cp target/release/midulive.exe "$STAGE/Midulive.exe"
cp LICENSE NOTICE.md TRADEMARKS.md THIRD_PARTY_LICENSES.md "$STAGE/"
# El tar de Windows (bsdtar) hace zips con rutas «/», que abre cualquiera; `zip` no
# siempre está en Git Bash y Compress-Archive de PowerShell 5 las guarda con «\».
(cd dist/windows && "$SYSTEMROOT/System32/tar.exe" -a -c -f "../$NAME.zip" Midulive)
(cd dist && sha256sum "$NAME.zip" > "$NAME.zip.sha256")
rm -rf dist/windows
echo "Listo: $ZIP"
