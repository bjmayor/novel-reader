#!/usr/bin/env bash
# 打包 macOS 通用版（Apple 芯片 + Intel）：dist/小说阅读器.app 和 dist/novel-reader-<版本>-macos-universal.dmg
# 本机和 GitHub Actions 都用这个脚本。需要：rustup target add aarch64-apple-darwin x86_64-apple-darwin
#
# 签名：钥匙串里有 “Developer ID Application” 证书就用它签（也可以用 SIGN_IDENTITY 指定），
#       没有就只做 ad-hoc 签名（别人下载后要手动“仍要打开”）。
# 公证：设置了 NOTARY_KEY（App Store Connect API 私钥 .p8 的路径）、NOTARY_KEY_ID、NOTARY_ISSUER
#       就提交苹果公证并把结果钉进 dmg 和 app；NOTARIZE=0 可以跳过。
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

# 系统翻译小助手（双语对照用）
./scripts/build-translate-helper.sh "$APP/Contents/MacOS/nr-translate" universal

# 运行一个命令，超过 $1 秒还没结束就结束它（macOS 没有自带 timeout 命令）
with_timeout() {
  local secs=$1; shift
  "$@" &
  local pid=$!
  ( sleep "$secs" && kill "$pid" 2>/dev/null ) &
  local watcher=$!
  local rc=0
  wait "$pid" || rc=$?
  kill "$watcher" 2>/dev/null || true
  return "$rc"
}

DMG="$DIST/novel-reader-$VERSION-macos-universal.dmg"
IDENTITY="${SIGN_IDENTITY:-$(security find-identity -v -p codesigning | sed -n 's/.*"\(Developer ID Application: [^"]*\)".*/\1/p' | head -1)}"

if [ -n "$IDENTITY" ]; then
  echo "签名：$IDENTITY"
  # 先签里面的库和小助手，再签整个 app；开启强化运行时（公证要求），PDFium 和 app 同一个团队签名，所以能加载
  codesign --force --timestamp --options runtime --sign "$IDENTITY" "$APP/Contents/Frameworks/libpdfium.dylib"
  codesign --force --timestamp --options runtime --sign "$IDENTITY" "$APP/Contents/MacOS/nr-translate"
  codesign --force --timestamp --options runtime --sign "$IDENTITY" "$APP"
  codesign --verify --strict --deep "$APP"
else
  echo "没有 Developer ID 证书：只做 ad-hoc 签名"
  # Apple 芯片要求至少有签名
  codesign --force --deep --sign - "$APP"
fi

# DMG：带一个“应用程序”快捷方式，打开后拖进去即可
STAGE="$(mktemp -d)"
cp -R "$APP" "$STAGE/"
ln -s /Applications "$STAGE/Applications"
hdiutil create -volname "$APP_NAME" -srcfolder "$STAGE" -ov -format UDZO "$DMG" >/dev/null
rm -rf "$STAGE"

if [ -n "$IDENTITY" ]; then
  codesign --force --timestamp --sign "$IDENTITY" "$DMG"
  if [ -n "${NOTARY_KEY:-}" ] && [ "${NOTARIZE:-1}" != 0 ]; then
    # 上传偶尔会卡住不动（GitHub 的 macOS 机器上遇到过 45 分钟没反应）：
    # 不用 S3 加速，超过 20 分钟就结束它重来，最多 3 次
    for attempt in 1 2 3; do
      echo "提交苹果公证（第 $attempt 次，通常几分钟）…"
      rc=0
      with_timeout 1200 xcrun notarytool submit "$DMG" --key "$NOTARY_KEY" --key-id "$NOTARY_KEY_ID" --issuer "$NOTARY_ISSUER" \
        --no-s3-acceleration --wait --timeout 15m > "$DIST/notary.log" 2>&1 || rc=$?
      cat "$DIST/notary.log"
      if grep -q "status: Accepted" "$DIST/notary.log"; then break; fi
      # 苹果明确拒绝（Invalid）就别重试了
      if grep -q "status: Invalid" "$DIST/notary.log"; then break; fi
      echo "（这次没成功，退出码 $rc）"
    done
    grep -q "status: Accepted" "$DIST/notary.log" || { echo "❌ 公证没通过，详情见 $DIST/notary.log"; exit 1; }
    # 公证结果钉进 dmg 和 dist 里的 app（离线也能通过检查）
    xcrun stapler staple "$DMG"
    xcrun stapler staple "$APP"
    spctl --assess --type open --context context:primary-signature -v "$DMG"
    spctl --assess --type execute -v "$APP"
  else
    echo "（没有设置 NOTARY_KEY，跳过公证）"
  fi
fi
echo "✅ $DMG"
