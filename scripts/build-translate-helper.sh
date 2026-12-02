#!/usr/bin/env bash
# 编译“系统翻译”小助手 nr-translate（只有 macOS 有）。
# 用法：./scripts/build-translate-helper.sh [输出文件，默认 target/nr-translate] [universal]
# 调试构建会自动从 target/nr-translate 找它；打包脚本会编成通用版放进 .app。
# 需要 Xcode 26（Swift 6.2）才能编进系统翻译，旧编译器只会编出“不支持”的版本。
set -euo pipefail
cd "$(dirname "$0")/.."
OUT="${1:-target/nr-translate}"
SRC=helpers/translate.swift
TMP="$(mktemp -d)"
build() {
  # macOS 12 起系统自带 Swift 并发；系统翻译本身要 macOS 26，运行时判断
  swiftc -O -target "$1-apple-macos12" -Xlinker -weak_framework -Xlinker Translation "$SRC" -o "$TMP/$1"
}
mkdir -p "$(dirname "$OUT")"
if [ "${2:-}" = universal ]; then
  build arm64
  build x86_64
  lipo -create -output "$OUT" "$TMP/arm64" "$TMP/x86_64"
else
  build "$(uname -m)"
  cp "$TMP/$(uname -m)" "$OUT"
fi
rm -rf "$TMP"
if grep -aq NO_SYSTEM_TRANSLATION_BUILD "$OUT"; then
  echo "⚠️  编译器太旧（需要 Xcode 26 / Swift 6.2），这个小助手用不了系统翻译" >&2
  if [ -n "${CI:-}" ]; then exit 1; fi
fi
echo "✅ $OUT"
