#!/usr/bin/env bash
# Construye e instala el Flatpak de GaleriaByAR.
#
# Requisitos del host: flatpak y flatpak-builder
# (en CachyOS/Arch: sudo pacman -S --needed flatpak flatpak-builder).
set -euo pipefail

ROOT="$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)"
APP_ID="io.github.ArnaldoKingKrazy.GaleriaByAR"
FLATPAK_DIR="$ROOT/packaging/flatpak"
BUILD_DIR="$ROOT/build/flatpak"
DIST_DIR="$ROOT/dist"
MANIFEST="$FLATPAK_DIR/$APP_ID.json"
RUNTIME_VERSION="49"
RUST_EXTENSION_VERSION="25.08"

if ! command -v flatpak >/dev/null 2>&1; then
  echo "Falta flatpak. En CachyOS/Arch: sudo pacman -S --needed flatpak flatpak-builder" >&2
  exit 1
fi
if ! command -v flatpak-builder >/dev/null 2>&1; then
  echo "Falta flatpak-builder. En CachyOS/Arch: sudo pacman -S --needed flatpak-builder" >&2
  exit 1
fi

mkdir -p "$BUILD_DIR" "$DIST_DIR"

echo "==> Instalando runtime, SDK y extensión de Rust si faltan"
flatpak --user remote-add --if-not-exists flathub https://flathub.org/repo/flathub.flatpakrepo
flatpak --user install -y --noninteractive flathub \
  "org.gnome.Platform//$RUNTIME_VERSION" \
  "org.gnome.Sdk//$RUNTIME_VERSION" \
  "org.freedesktop.Sdk.Extension.rust-stable//$RUST_EXTENSION_VERSION"

if [ ! -f "$FLATPAK_DIR/cargo-sources.json" ]; then
  echo "==> Generando cargo-sources.json desde Cargo.lock"
  GENERATOR="$BUILD_DIR/flatpak-cargo-generator.py"
  if [ ! -f "$GENERATOR" ]; then
    curl -fsSL -o "$GENERATOR" \
      https://raw.githubusercontent.com/flatpak/flatpak-builder-tools/master/cargo/flatpak-cargo-generator.py
  fi
  if python3 -c "import aiohttp, tomlkit" >/dev/null 2>&1; then
    PYTHON=python3
  else
    python3 -m venv "$BUILD_DIR/venv" >/dev/null 2>&1 || true
    if [ -x "$BUILD_DIR/venv/bin/pip" ]; then
      "$BUILD_DIR/venv/bin/pip" install --quiet aiohttp tomlkit
      PYTHON="$BUILD_DIR/venv/bin/python"
    else
      pip install --quiet --user --break-system-packages aiohttp tomlkit
      PYTHON=python3
    fi
  fi
  "$PYTHON" "$GENERATOR" "$ROOT/Cargo.lock" -o "$FLATPAK_DIR/cargo-sources.json"
fi

echo "==> Compilando e instalando el Flatpak"
flatpak-builder \
  --user \
  --install \
  --force-clean \
  --repo="$BUILD_DIR/repo" \
  "$BUILD_DIR/build" \
  "$MANIFEST"

echo "==> Generando el bundle para distribuirlo"
flatpak build-bundle "$BUILD_DIR/repo" "$DIST_DIR/GaleriaByAR.flatpak" "$APP_ID"
ls -lh "$DIST_DIR/GaleriaByAR.flatpak"

echo "Listo. Ejecuta: flatpak run $APP_ID"
