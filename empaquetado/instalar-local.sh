#!/usr/bin/env bash
# Instala DBcontroler para el usuario actual en ~/.local, sin permisos de
# administrador: binario, lanzador, icono y página de manual.
#
# Uso: empaquetado/instalar-local.sh [--desinstalar]
#
# Variables opcionales:
#   PREFIJO         carpeta base de la instalación (por defecto, ~/.local).
#   SIN_COMPILAR=1  usa el binario ya compilado en target/release.
#   SIN_SOURCEVIEW=1  compila sin GtkSourceView (editor con GtkTextView).
set -euo pipefail

RAIZ="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
PREFIJO="${PREFIJO:-$HOME/.local}"
DATOS="${XDG_DATA_HOME:-$PREFIJO/share}"
APP_ID="es.rafaelsalas.dbcontroler"

BIN_DIR="$PREFIJO/bin"
APPS="$DATOS/applications"
ICONOS="$DATOS/icons/hicolor/scalable/apps"
MAN="$DATOS/man/man1"

if [ "$(id -u)" -eq 0 ]; then
    echo "Este guion es para instalar como usuario normal; no lo ejecute como administrador." >&2
    exit 1
fi

actualizar_caches() {
    command -v update-desktop-database >/dev/null && update-desktop-database -q "$APPS" 2>/dev/null || true
    command -v gtk4-update-icon-cache >/dev/null && gtk4-update-icon-cache -q -t "$DATOS/icons/hicolor" 2>/dev/null || true
}

if [ "${1:-}" = "--desinstalar" ]; then
    rm -f "$BIN_DIR/dbcontroler" "$APPS/$APP_ID.desktop" "$ICONOS/$APP_ID.svg" "$MAN/dbcontroler.1"
    actualizar_caches
    echo "DBcontroler desinstalado de $PREFIJO."
    echo "Las conexiones, el historial, los scripts y la caché no se han tocado:"
    echo "  ${XDG_CONFIG_HOME:-$HOME/.config}/dbcontroler, ${XDG_DATA_HOME:-$HOME/.local/share}/dbcontroler, ${XDG_CACHE_HOME:-$HOME/.cache}/dbcontroler"
    echo "Las contraseñas siguen en el llavero del sistema (búsquelas por «dbcontroler»)."
    exit 0
fi

cd "$RAIZ"
if [ "${SIN_COMPILAR:-0}" != "1" ]; then
    command -v cargo >/dev/null || { echo "Falta cargo (instale Rust 1.93 o posterior)." >&2; exit 1; }
    CARACTERISTICAS=()
    if [ "${SIN_SOURCEVIEW:-0}" = "1" ] || ! pkg-config --exists gtksourceview-5 2>/dev/null; then
        CARACTERISTICAS=(--no-default-features)
        echo "Sin GtkSourceView: el editor usará GtkTextView con resaltado propio."
    fi
    echo "Compilando…"
    cargo build --release --locked -p dbcontroler-gui "${CARACTERISTICAS[@]}"
fi
ORIGEN="${CARGO_TARGET_DIR:-$RAIZ/target}/release/dbcontroler"
[ -x "$ORIGEN" ] || { echo "No se encuentra $ORIGEN." >&2; exit 1; }

install -Dm755 "$ORIGEN" "$BIN_DIR/dbcontroler"

# El lanzador apunta a la ruta completa por si ~/.local/bin no está en el PATH
# de la sesión gráfica.
install -d "$APPS"
sed "s|^Exec=dbcontroler|Exec=$BIN_DIR/dbcontroler|" empaquetado/dbcontroler.desktop > "$APPS/$APP_ID.desktop"
chmod 644 "$APPS/$APP_ID.desktop"
install -Dm644 "empaquetado/$APP_ID.svg" "$ICONOS/$APP_ID.svg"
install -Dm644 empaquetado/dbcontroler.1 "$MAN/dbcontroler.1"

actualizar_caches

echo "DBcontroler instalado en $PREFIJO."
case ":$PATH:" in
    *":$BIN_DIR:"*) ;;
    *) echo "Aviso: $BIN_DIR no está en el PATH; añádalo para abrir «dbcontroler» desde la terminal." ;;
esac
