#!/usr/bin/env bash
# 打包 macOS 通用版（Apple 芯片 + Intel）：dist/小说阅读器.app 和 dist/novel-reader-<版本>-macos-universal.dmg
# 本机和 GitHub Actions 都用这个脚本。需要：rustup target add aarch64-apple-darwin x86_64-apple-darwin
set -euo pipefail
cd "$(dirname "$0")/.."

VERSION=$(grep -m1 '^version' Cargo.toml | cut -d'"' -f2)
APP_NAME="小说阅读器"
# 输出目录（默认 dist/，会先清空）
DIST="${DIST:-dist}"
APP="$DIST/$APP_NAME.app"

for target in aarch64-apple-darwin x86_64-apple-darwin; do
  cargo build --release --target "$target"
done

rm -rf "$DIST"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
lipo -create -output "$APP/Contents/MacOS/novel-reader" \
  target/aarch64-apple-darwin/release/novel-reader \
  target/x86_64-apple-darwin/release/novel-reader

# 图标
ICONSET="$(mktemp -d)/AppIcon.iconset"
mkdir -p "$ICONSET"
for s in 16 32 128 256 512; do
  sips -z "$s" "$s" assets/icon.png --out "$ICONSET/icon_${s}x${s}.png" >/dev/null
  sips -z $((s * 2)) $((s * 2)) assets/icon.png --out "$ICONSET/icon_${s}x${s}@2x.png" >/dev/null
done
iconutil -c icns "$ICONSET" -o "$APP/Contents/Resources/AppIcon.icns"

cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>$APP_NAME</string>
  <key>CFBundleDisplayName</key><string>$APP_NAME</string>
  <key>CFBundleIdentifier</key><string>io.github.bjmayor.novelreader</string>
  <key>CFBundleExecutable</key><string>novel-reader</string>
  <key>CFBundleIconFile</key><string>AppIcon</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$VERSION</string>
  <key>CFBundleVersion</key><string>$VERSION</string>
  <key>CFBundleDevelopmentRegion</key><string>zh_CN</string>
  <key>LSApplicationCategoryType</key><string>public.app-category.books</string>
  <key>LSMinimumSystemVersion</key><string>11.0</string>
  <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
PLIST

# PDF 组件：动态库放 Frameworks（随 app 一起签名），许可证放 Resources
PDFIUM="$(mktemp -d)"
./scripts/fetch-pdfium.sh mac-univ "$PDFIUM"
mkdir -p "$APP/Contents/Frameworks"
cp "$PDFIUM/libpdfium.dylib" "$APP/Contents/Frameworks/"
cp -R "$PDFIUM/PDFium-licenses" "$APP/Contents/Resources/"
rm -rf "$PDFIUM"

# 没有开发者证书：只做 ad-hoc 签名（Apple 芯片要求至少有签名）
codesign --force --deep --sign - "$APP"

# DMG：带一个“应用程序”快捷方式，打开后拖进去即可
STAGE="$(mktemp -d)"
cp -R "$APP" "$STAGE/"
ln -s /Applications "$STAGE/Applications"
hdiutil create -volname "$APP_NAME" -srcfolder "$STAGE" -ov -format UDZO \
  "$DIST/novel-reader-$VERSION-macos-universal.dmg" >/dev/null
echo "✅ $DIST/novel-reader-$VERSION-macos-universal.dmg"
