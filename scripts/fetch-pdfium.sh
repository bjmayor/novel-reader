#!/usr/bin/env bash
# 下载 PDF 组件 PDFium（bblanchon/pdfium-binaries 预编译版），把动态库放到指定目录。
#   ./scripts/fetch-pdfium.sh mac-univ  pdfium        # 开发时：放到仓库里的 pdfium/（已在 .gitignore）
#   ./scripts/fetch-pdfium.sh win-x64   dist/pkg
#   ./scripts/fetch-pdfium.sh linux-x64 dist/novel-reader
# 版本要和 Cargo.toml 里 pdfium-render 的 pdfium_latest 对应（pdfium-render 0.9.6 → 8125）。
set -euo pipefail

PDFIUM_VERSION=8125
platform="$1"
dest="$2"

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
curl -fsSL --retry 5 --retry-all-errors --retry-delay 3 -o "$tmp/pdfium.tgz" \
  "https://github.com/bblanchon/pdfium-binaries/releases/download/chromium/$PDFIUM_VERSION/pdfium-$platform.tgz"
tar -xzf "$tmp/pdfium.tgz" -C "$tmp"

mkdir -p "$dest"
case "$platform" in
  mac-*) cp "$tmp/lib/libpdfium.dylib" "$dest/" ;;
  win-*) cp "$tmp/bin/pdfium.dll" "$dest/" ;;
  *) cp "$tmp/lib/libpdfium.so" "$dest/" ;;
esac
# 许可证随库一起分发
mkdir -p "$dest/PDFium-licenses"
cp "$tmp/LICENSE" "$dest/PDFium-licenses/PDFium.txt"
cp "$tmp"/licenses/* "$dest/PDFium-licenses/"
echo "✅ PDFium $PDFIUM_VERSION ($platform) → $dest"
