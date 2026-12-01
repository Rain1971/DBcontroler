#!/usr/bin/env bash
# Construye el paquete dbcontroler_<versión>_amd64.deb con la aplicación
# dbcontroler, el lanzador, el icono, la página de manual y la documentación.
#
# Uso: empaquetado/construir-deb.sh [carpeta de salida]
#      (por defecto, target/paquetes)
#
# Variables opcionales:
#   MANTENEDOR   valor del campo Maintainer (por defecto, «Rafael Salas»).
#   SIN_SOURCEVIEW=1  compila sin GtkSourceView (editor con GtkTextView).
#
# El binario se compila con --remap-path-prefix y sin símbolos, para que no
# lleve dentro rutas de la máquina en la que se construye. Se usa una carpeta
# de compilación propia (target/deb) para no invalidar la compilación normal.
set -euo pipefail
umask 022

RAIZ="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
SALIDA="${1:-$RAIZ/target/paquetes}"
MANTENEDOR="${MANTENEDOR:-Rafael Salas}"
ARQ="amd64"
APP_ID="es.rafaelsalas.dbcontroler"

cd "$RAIZ"

for orden in cargo dpkg-deb gzip; do
    command -v "$orden" >/dev/null || { echo "Falta «$orden»." >&2; exit 1; }
done
if [ "$(dpkg --print-architecture 2>/dev/null || echo amd64)" != "$ARQ" ]; then
    echo "Este guion construye el paquete para $ARQ." >&2
    exit 1
fi

VERSION="$(sed -n '/^\[workspace.package\]/,/^\[/ s/^version *= *"\(.*\)"/\1/p' Cargo.toml | head -n1)"
[ -n "$VERSION" ] || { echo "No se encuentra la versión en Cargo.toml." >&2; exit 1; }

# --- Compilación ----------------------------------------------------------
CARACTERISTICAS=()
SOURCEVIEW=1
if [ "${SIN_SOURCEVIEW:-0}" = "1" ] || ! pkg-config --exists gtksourceview-5 2>/dev/null; then
    CARACTERISTICAS=(--no-default-features)
    SOURCEVIEW=0
    echo "Sin GtkSourceView: el editor usará GtkTextView con resaltado propio."
fi

CARGO_DIR="${CARGO_HOME:-$HOME/.cargo}"
# Si varias reglas coinciden, rustc aplica la última: primero la más general.
# Se pasan con CARGO_ENCODED_RUSTFLAGS (separadas por 0x1f) para admitir
# rutas con espacios.
SEP=$'\x1f'
REMAP="--remap-path-prefix=$HOME=/home/compilacion"
REMAP+="$SEP--remap-path-prefix=$CARGO_DIR=/cargo"
REMAP+="$SEP--remap-path-prefix=$RAIZ=/dbcontroler"

export CARGO_TARGET_DIR="$RAIZ/target/deb"
unset RUSTFLAGS
echo "Compilando dbcontroler $VERSION…"
CARGO_ENCODED_RUSTFLAGS="$REMAP" cargo build --release --locked \
    --config 'profile.release.strip="symbols"' \
    -p dbcontroler-gui "${CARACTERISTICAS[@]}"

BIN="$CARGO_TARGET_DIR/release/dbcontroler"
[ -x "$BIN" ] || { echo "No se encuentra dbcontroler tras la compilación." >&2; exit 1; }
if grep -a -q -F "$HOME" "$BIN" || grep -a -q -F "$RAIZ" "$BIN"; then
    echo "El binario contiene rutas de esta máquina; no se empaqueta." >&2
    exit 1
fi

# --- Árbol del paquete ----------------------------------------------------
TRABAJO="$(mktemp -d)"
trap 'rm -rf "$TRABAJO"' EXIT
PKG="$TRABAJO/dbcontroler_${VERSION}_${ARQ}"

install -Dm755 "$BIN" "$PKG/usr/bin/dbcontroler"
install -Dm644 empaquetado/dbcontroler.desktop "$PKG/usr/share/applications/$APP_ID.desktop"
install -Dm644 "empaquetado/$APP_ID.svg" "$PKG/usr/share/icons/hicolor/scalable/apps/$APP_ID.svg"
install -Dm644 empaquetado/dbcontroler.1 "$PKG/usr/share/man/man1/dbcontroler.1"
gzip -9n "$PKG/usr/share/man/man1/dbcontroler.1"

# Documentación.
DOC="$PKG/usr/share/doc/dbcontroler"
install -Dm644 README.md "$DOC/README.md"
install -Dm644 docs/DISENO.md "$DOC/DISENO.md"
{
    echo "Format: https://www.debian.org/doc/packaging-manuals/copyright-format/1.0/"
    echo "Upstream-Name: DBcontroler"
    echo "Source: https://github.com/Rain1971/DBcontroler"
    echo
    echo "Files: *"
    echo "Copyright: 2026 Rafael Salas"
    echo "License: MIT"
    sed 's/^$/./; s/^/ /' LICENSE
} > "$DOC/copyright"
chmod 644 "$DOC/copyright"

# --- Metadatos ------------------------------------------------------------
DEPENDE="libc6, libgcc-s1, libgtk-4-1 (>= 4.16), libglib2.0-0t64 | libglib2.0-0, libcairo2, libpango-1.0-0, libgraphene-1.0-0"
if [ "$SOURCEVIEW" = "1" ]; then
    DEPENDE+=", libgtksourceview-5-0 (>= 5.16)"
fi
if command -v dpkg-shlibdeps >/dev/null; then
    # dpkg-shlibdeps necesita un debian/control; se le da uno mínimo.
    mkdir -p "$TRABAJO/debian"
    printf 'Source: dbcontroler\n\nPackage: dbcontroler\nArchitecture: any\n' > "$TRABAJO/debian/control"
    if CALCULADO="$(cd "$TRABAJO" && dpkg-shlibdeps -O "$PKG/usr/bin/dbcontroler" 2>/dev/null)"; then
        DEPENDE="${CALCULADO#shlibs:Depends=}"
        # La interfaz se compila para GTK 4.16 aunque no use todos sus símbolos.
        DEPENDE="$(sed -E 's/libgtk-4-1( \([^)]*\))?/libgtk-4-1 (>= 4.16)/' <<<"$DEPENDE")"
    fi
    rm -rf "$TRABAJO/debian"
fi

TAMANO="$(du -sk --exclude=DEBIAN "$PKG" | cut -f1)"
install -d "$PKG/DEBIAN"
cat > "$PKG/DEBIAN/control" <<FIN
Package: dbcontroler
Version: $VERSION
Section: database
Priority: optional
Architecture: $ARQ
Maintainer: $MANTENEDOR
Installed-Size: $TAMANO
Depends: $DEPENDE
Recommends: gnome-keyring | kwalletmanager | keepassxc
Homepage: https://github.com/Rain1971/DBcontroler
Description: gestor visual de bases de datos con ayuda para escribir consultas
 DBcontroler conecta con MySQL, MariaDB, PostgreSQL, SQLite y SQL Server.
 Incluye un navegador de objetos, un editor SQL con autocompletado según el
 esquema real y avisos en español, resultados en una cuadrícula que aguanta
 millones de filas con edición segura, diagrama de relaciones, constructor
 visual de consultas, un asistente guiado («¿qué quieres consultar?»), plan
 de ejecución visual, gráficos rápidos y un panel del servidor.
 .
 Las contraseñas se guardan en el llavero del sistema. La interfaz es GTK 4,
 con un estilo translúcido que aprovecha el desenfoque de Hyprland y se lee
 bien en GNOME, en tema claro u oscuro.
FIN

find "$PKG" -type d -exec chmod 755 {} +

mkdir -p "$SALIDA"
DEB="$SALIDA/dbcontroler_${VERSION}_${ARQ}.deb"
dpkg-deb --root-owner-group -Zxz --build "$PKG" "$DEB" >/dev/null
echo "Paquete creado: $DEB"
dpkg-deb --info "$DEB" | sed -n '/Package:/,$p'
