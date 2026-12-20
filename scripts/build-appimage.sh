#!/usr/bin/env bash
# Construye un AppImage de Visor de Fotos.
# Uso: ./scripts/build-appimage.sh
# Variables opcionales:
#   APPIMAGETOOL=/ruta/a/appimagetool   usa una herramienta concreta
#   ARCH=x86_64                        arquitectura objetivo (por defecto la del host)
set -euo pipefail

ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

VERSION="$(sed -n 's/^version = "\([^"]*\)"/\1/p' Cargo.toml | head -n1)"
if [ -z "$VERSION" ]; then
  echo "No se pudo leer la versión de Cargo.toml" >&2
  exit 1
fi

ARCH="${ARCH:-$(uname -m)}"
case "$ARCH" in
  x86_64|aarch64) ;;
  *) echo "Arquitectura no soportada por este script: $ARCH" >&2; exit 1 ;;
esac

BUILD_DIR="$ROOT/build"
APPDIR="$BUILD_DIR/AppDir"
DIST_DIR="$ROOT/dist"
OUTPUT="$DIST_DIR/visor_fotos-${VERSION}-${ARCH}.AppImage"

echo "==> Compilando visor_fotos ${VERSION} en modo release"
cargo build --release

echo "==> Montando AppDir en $APPDIR"
rm -rf "$APPDIR"
mkdir -p \
  "$APPDIR/usr/bin" \
  "$APPDIR/usr/share/visor_fotos/static" \
  "$APPDIR/usr/share/visor_fotos/gstreamer-1.0" \
  "$APPDIR/usr/share/applications" \
  "$APPDIR/usr/share/icons/hicolor/256x256/apps"

install -m 755 "$ROOT/target/release/visor_fotos" "$APPDIR/usr/bin/visor_fotos"
install -m 644 "$ROOT/static/index.html" "$ROOT/static/styles.css" "$ROOT/static/app.js" \
  "$ROOT/static/icon.png" "$APPDIR/usr/share/visor_fotos/static/"

# Modelos ONNX de rostros (detección y reconocimiento). Sin ellos la
# sección Rostros muestra un aviso, pero el resto de la app funciona igual.
if [ -f "$ROOT/vendor/models/yunet.onnx" ] && [ -f "$ROOT/vendor/models/sface.onnx" ]; then
  echo "==> Incluyendo modelos de rostros"
  mkdir -p "$APPDIR/usr/share/visor_fotos/models"
  install -m 644 "$ROOT/vendor/models/yunet.onnx" "$ROOT/vendor/models/sface.onnx" \
    "$APPDIR/usr/share/visor_fotos/models/"
  if [ -f "$ROOT/vendor/models/README.md" ]; then
    install -m 644 "$ROOT/vendor/models/README.md" "$APPDIR/usr/share/visor_fotos/models/"
  fi
else
  echo "Aviso: faltan los modelos de rostros en vendor/models; la sección Rostros no analizará fotos." >&2
fi
if [ -d "$ROOT/vendor/gstreamer-1.0" ] && [ "$ARCH" = "x86_64" ]; then
  install -m 755 "$ROOT"/vendor/gstreamer-1.0/*.so \
    "$APPDIR/usr/share/visor_fotos/gstreamer-1.0/"
  install -m 644 "$ROOT/vendor/gstreamer-1.0/README.md" \
    "$APPDIR/usr/share/visor_fotos/gstreamer-1.0/" 2>/dev/null || true
fi

# ffmpeg/ffprobe estáticos opcionales (scripts/fetch-ffmpeg.sh). Si no están,
# el AppImage usa los del sistema cuando existan.
if [ -x "$ROOT/vendor/ffmpeg/ffmpeg" ] && [ -x "$ROOT/vendor/ffmpeg/ffprobe" ]; then
  echo "==> Incluyendo ffmpeg/ffprobe estáticos"
  mkdir -p "$APPDIR/usr/share/visor_fotos/ffmpeg"
  install -m 755 "$ROOT/vendor/ffmpeg/ffmpeg" "$ROOT/vendor/ffmpeg/ffprobe" \
    "$APPDIR/usr/share/visor_fotos/ffmpeg/"
  for doc in readme.txt GPLv3.txt; do
    if [ -f "$ROOT/vendor/ffmpeg/$doc" ]; then
      install -m 644 "$ROOT/vendor/ffmpeg/$doc" "$APPDIR/usr/share/visor_fotos/ffmpeg/"
    fi
  done
else
  echo "Aviso: no hay ffmpeg estático en vendor/ffmpeg; se usarán los del sistema si existen." >&2
fi

install -m 755 "$ROOT/packaging/AppRun" "$APPDIR/AppRun"
install -m 644 "$ROOT/packaging/visor-fotos.desktop" "$APPDIR/visor-fotos.desktop"
install -m 644 "$ROOT/packaging/visor-fotos.desktop" "$APPDIR/usr/share/applications/visor-fotos.desktop"
if [ -f "$ROOT/packaging/visor-fotos.png" ]; then
  install -m 644 "$ROOT/packaging/visor-fotos.png" "$APPDIR/visor-fotos.png"
  install -m 644 "$ROOT/packaging/visor-fotos.png" "$APPDIR/usr/share/icons/hicolor/256x256/apps/visor-fotos.png"
else
  echo "Aviso: no existe packaging/visor-fotos.png; el AppImage usará el icono por defecto" >&2
fi

TOOL="${APPIMAGETOOL:-}"
if [ -z "$TOOL" ]; then
  if command -v appimagetool >/dev/null 2>&1; then
    TOOL="$(command -v appimagetool)"
  else
    TOOL="$BUILD_DIR/appimagetool-${ARCH}.AppImage"
    if [ ! -x "$TOOL" ]; then
      echo "==> appimagetool no está instalado; descargando AppImage oficial en $TOOL"
      if ! command -v curl >/dev/null 2>&1; then
        echo "Error: instala appimagetool o curl (en CachyOS/Arch: paru -S appimagetool-bin)." >&2
        exit 1
      fi
      curl -fL --retry 2 -o "$TOOL" \
        "https://github.com/AppImage/appimagetool/releases/download/continuous/appimagetool-${ARCH}.AppImage"
      chmod +x "$TOOL"
    fi
  fi
fi

mkdir -p "$DIST_DIR"
echo "==> Generando $OUTPUT"
export ARCH
if [ -x "$TOOL" ] && file "$TOOL" | grep -q "AppImage"; then
  # --appimage-extract-and-run evita depender de FUSE en el entorno de compilación.
  "$TOOL" --appimage-extract-and-run "$APPDIR" "$OUTPUT"
else
  "$TOOL" "$APPDIR" "$OUTPUT"
fi
chmod +x "$OUTPUT"

echo "Listo: $OUTPUT"
ls -lh "$OUTPUT"
