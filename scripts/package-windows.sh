#!/bin/sh
# Compila y empaqueta para Windows la versión de Cargo.toml:
#
#   dist/Midulive-X.Y.Z-windows-x64-setup.exe          instalador (si está Inno Setup 6)
#   dist/Midulive-X.Y.Z-windows-x64.zip                carpeta Midulive con Midulive.exe y las licencias
#   dist/Midulive-X.Y.Z-windows-x64*.sha256            sus sumas
#
# Se ejecuta en Windows desde Git Bash (viene con Git para Windows y en los runners
# de GitHub). Ni el instalador ni el .exe van firmados: la primera vez SmartScreen
# avisa y hay que pulsar «Más información» → «Ejecutar de todas formas».
#
# El instalador se hace con ISCC.exe de Inno Setup 6 (https://jrsoftware.org), del
# PATH, de su carpeta habitual o de la variable ISCC. Sin él, sólo sale el zip.
set -eu
cd "$(dirname "$0")/.."

VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
NAME="Midulive-$VERSION-windows-x64"
ZIP="dist/$NAME.zip"
SETUP="dist/$NAME-setup.exe"
STAGE="dist/windows/Midulive"

# Sin Client ID de Twitch la app publicada no podría iniciar sesión en Twitch.
if [ -z "${MIDULIVE_TWITCH_CLIENT_ID:-}" ] && ! grep -Eq '^MIDULIVE_TWITCH_CLIENT_ID=.+' .env.local 2>/dev/null; then
	echo "Error: falta MIDULIVE_TWITCH_CLIENT_ID (en el entorno o en .env.local)" >&2
	exit 1
fi

if [ -z "${ISCC:-}" ]; then
	ISCC=$(command -v ISCC.exe || true)
	for dir in "/c/Program Files (x86)" "/c/Program Files" "$(cygpath -u "${LOCALAPPDATA:-C:/}")/Programs"; do
		if [ -z "$ISCC" ] && [ -f "$dir/Inno Setup 6/ISCC.exe" ]; then
			ISCC="$dir/Inno Setup 6/ISCC.exe"
		fi
	done
fi

cargo build --release --locked

rm -rf "$STAGE" "$ZIP" "$ZIP.sha256" "$SETUP" "$SETUP.sha256"
mkdir -p "$STAGE"
cp target/release/midulive.exe "$STAGE/Midulive.exe"
cp LICENSE NOTICE.md TRADEMARKS.md THIRD_PARTY_LICENSES.md "$STAGE/"
# El tar de Windows (bsdtar) hace zips con rutas «/», que abre cualquiera; `zip` no
# siempre está en Git Bash y Compress-Archive de PowerShell 5 las guarda con «\».
(cd dist/windows && "$SYSTEMROOT/System32/tar.exe" -a -c -f "../$NAME.zip" Midulive)
(cd dist && sha256sum "$NAME.zip" > "$NAME.zip.sha256")
if [ -n "$ISCC" ]; then
	# ISCC es de Windows: rutas de Windows, y sin que Git Bash convierta sus «/D…».
	MSYS_NO_PATHCONV=1 MSYS2_ARG_CONV_EXCL='*' "$ISCC" /Q \
		"/DAppVersion=$VERSION" "/DAppFiles=$(cygpath -w "$PWD/$STAGE")" \
		"/O$(cygpath -w "$PWD/dist")" "$(cygpath -w "$PWD/resources/windows/installer.iss")"
	(cd dist && sha256sum "$NAME-setup.exe" > "$NAME-setup.exe.sha256")
	echo "Listo: $SETUP"
else
	echo "Sin Inno Setup 6 (ISCC.exe) no se hace el instalador; sólo el zip." >&2
fi
rm -rf dist/windows
echo "Listo: $ZIP"
