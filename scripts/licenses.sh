#!/bin/sh
# Regenera THIRD_PARTY_LICENSES.md con las licencias de todas las dependencias.
# Ejecutar tras cambiar dependencias. Requiere cargo-about:
#   cargo install --locked cargo-about --features cli
set -eu
cd "$(dirname "$0")/.."
cargo about generate --locked -c about.toml -o THIRD_PARTY_LICENSES.md scripts/licenses.hbs
# Siempre con saltos LF: en Windows la plantilla puede venir con CRLF y algunas
# licencias de crates también; así el archivo no cambia entero de un clon a otro.
tr -d '\r' < THIRD_PARTY_LICENSES.md > THIRD_PARTY_LICENSES.md.tmp
mv THIRD_PARTY_LICENSES.md.tmp THIRD_PARTY_LICENSES.md
echo "THIRD_PARTY_LICENSES.md actualizado"
