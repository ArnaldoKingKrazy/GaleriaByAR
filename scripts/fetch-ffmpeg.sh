#!/usr/bin/env bash
# Descarga ffmpeg y ffprobe estáticos para empaquetarlos en el AppImage.
# Uso: ./scripts/fetch-ffmpeg.sh [--force]
#
# Los binarios se guardan en vendor/ffmpeg/ y build-appimage.sh los incluye
# automáticamente. Son compilaciones estáticas de johnvansickle.com (GPLv3),
# así que no dependen de las bibliotecas multimedia del sistema.
set -euo pipefail

ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

FORCE=0
for arg in "$@"; do
  case "$arg" in
    --force) FORCE=1 ;;
    -h|--help)
      sed -n '2,9p' "$0" | sed 's/^# \{0,1\}//'
      exit 0
      ;;
    *) echo "Opción no reconocida: $arg" >&2; exit 2 ;;
  esac
done

TARGET="$ROOT/vendor/ffmpeg"
if [ "$FORCE" -eq 0 ] && [ -x "$TARGET/ffmpeg" ] && [ -x "$TARGET/ffprobe" ]; then
  echo "ffmpeg y ffprobe ya están en $TARGET (usa --force para volver a descargarlos)."
  exit 0
fi

ARCH="${ARCH:-$(uname -m)}"
case "$ARCH" in
  x86_64) FFARCH=amd64 ;;
  aarch64|arm64) FFARCH=arm64 ;;
  *) echo "Arquitectura no soportada: $ARCH (solo x86_64 y aarch64)" >&2; exit 1 ;;
esac

URL="https://johnvansickle.com/ffmpeg/releases/ffmpeg-release-${FFARCH}-static.tar.xz"
WORK="$(mktemp -d "${TMPDIR:-/tmp}/visor-ffmpeg.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT

echo "==> Descargando $URL"
if command -v curl >/dev/null 2>&1; then
  curl -fL --retry 2 -o "$WORK/ffmpeg.tar.xz" "$URL"
elif command -v wget >/dev/null 2>&1; then
  wget -O "$WORK/ffmpeg.tar.xz" "$URL"
else
  echo "Error: se necesita curl o wget para descargar ffmpeg." >&2
  exit 1
fi

echo "==> Extrayendo binarios"
tar -xJf "$WORK/ffmpeg.tar.xz" -C "$WORK"
SRC="$(find "$WORK" -maxdepth 1 -type d -name 'ffmpeg-*-static' | head -n1)"
if [ -z "$SRC" ] || [ ! -x "$SRC/ffmpeg" ] || [ ! -x "$SRC/ffprobe" ]; then
  echo "Error: el paquete descargado no contiene ffmpeg/ffprobe." >&2
  exit 1
fi

mkdir -p "$TARGET"
install -m 755 "$SRC/ffmpeg" "$SRC/ffprobe" "$TARGET/"
for doc in readme.txt GPLv3.txt; do
  if [ -f "$SRC/$doc" ]; then
    install -m 644 "$SRC/$doc" "$TARGET/"
  fi
done

"$TARGET/ffmpeg" -hide_banner -version | head -n1
"$TARGET/ffprobe" -hide_banner -version | head -n1
echo "Listo: $TARGET"
du -sh "$TARGET"
