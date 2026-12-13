#!/bin/bash
# TailDesk.app (맥 클라이언트) 만들기 — Xcode 없이 Command Line Tools 의 SwiftPM 으로 빌드
#   apps/client-mac/build.sh           → apps/client-mac/build/TailDesk.app (릴리스, 서명)
#   apps/client-mac/build.sh --debug   → 디버그 빌드 (웹 인스펙터 켜짐)
# 웹 클라이언트(client/dist)는 없거나 오래됐으면 scripts/ensure-client-dist.sh 가 빌드한다.
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/../.." && pwd)"
cd "$HERE"

# Xcode 라이선스 동의 없이도 빌드되도록 Command Line Tools 를 쓴다
[ -d /Library/Developer/CommandLineTools ] && export DEVELOPER_DIR=/Library/Developer/CommandLineTools

CONFIG=release
[ "${1:-}" = "--debug" ] && CONFIG=debug
BUNDLE_ID=com.tndnjstl.taildesk.client
VERSION="$(sed -n '/^\[workspace.package\]/,/^\[/{s/^version *= *"\(.*\)"/\1/p;}' "$ROOT/Cargo.toml" | head -1)"
VERSION="${VERSION:-0.1.0}"
BUILD_NUMBER="$(git -C "$ROOT" rev-list --count HEAD 2>/dev/null || echo 1)"
SCRATCH="$HERE/build/.swiftpm"

bash "$ROOT/scripts/ensure-client-dist.sh"

echo "▶ 빌드 ($CONFIG)"
swift build -c "$CONFIG" --arch arm64 --scratch-path "$SCRATCH" 2>&1 | grep -Ev '^\[[0-9]+/[0-9]+\]' || true
BIN="$SCRATCH/arm64-apple-macosx/$CONFIG/TailDesk"
[ -x "$BIN" ] || BIN="$SCRATCH/$CONFIG/TailDesk"
[ -x "$BIN" ] || { echo "✗ 빌드 결과가 없습니다"; exit 1; }

APP="$HERE/build/TailDesk.app"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$BIN" "$APP/Contents/MacOS/TailDesk"
printf 'APPL????' > "$APP/Contents/PkgInfo"

echo "▶ 웹 클라이언트 번들"
if [ -f "$ROOT/client/dist/index.html" ]; then
  mkdir -p "$APP/Contents/Resources/web"
  cp -R "$ROOT/client/dist/." "$APP/Contents/Resources/web/"
else
  echo "⚠ client/dist 없음 — 앱이 안내 페이지만 보여 줍니다"
fi

echo "▶ 아이콘"
ICONSET="$HERE/build/AppIcon.iconset"
ICNS="$HERE/build/AppIcon.icns"
if [ ! -f "$ICNS" ] || [ "$ROOT/scripts/make-client-icons.swift" -nt "$ICNS" ]; then
  rm -rf "$ICONSET"
  swift "$ROOT/scripts/make-client-icons.swift" iconset "$ICONSET" >/dev/null
  iconutil -c icns "$ICONSET" -o "$ICNS"
fi
cp "$ICNS" "$APP/Contents/Resources/AppIcon.icns"

cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleIdentifier</key><string>${BUNDLE_ID}</string>
  <key>CFBundleName</key><string>TailDesk</string>
  <key>CFBundleDisplayName</key><string>TailDesk</string>
  <key>CFBundleExecutable</key><string>TailDesk</string>
  <key>CFBundleIconFile</key><string>AppIcon</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>${VERSION}</string>
  <key>CFBundleVersion</key><string>${BUILD_NUMBER}</string>
  <key>CFBundleDevelopmentRegion</key><string>ko</string>
  <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
  <key>LSMinimumSystemVersion</key><string>13.0</string>
  <key>LSApplicationCategoryType</key><string>public.app-category.utilities</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSSupportsAutomaticGraphicsSwitching</key><true/>
  <key>NSPrincipalClass</key><string>NSApplication</string>
  <key>NSHumanReadableCopyright</key><string>테일넷 안에서만 쓰는 원격 데스크톱</string>
  <key>NSLocalNetworkUsageDescription</key><string>테일넷의 다른 기기(원격 PC)에 접속하려면 네트워크 접근이 필요합니다.</string>
  <!-- 창을 가리거나 다른 앱으로 전환해도 원격 연결이 끊기지 않게 App Nap 끔 -->
  <key>NSAppSleepDisabled</key><true/>
  <!-- 테일넷 에이전트(http/ws). 주의: NSAllowsLocalNetworking 등을 같이 넣으면 NSAllowsArbitraryLoads 가 무시된다 -->
  <key>NSAppTransportSecurity</key>
  <dict>
    <key>NSAllowsArbitraryLoads</key><true/>
  </dict>
</dict>
</plist>
PLIST

# 서명: 개발자 인증서가 있으면 그걸로 (PadTab 과 같은 방식), 없으면 ad-hoc
IDENTITY="${TAILDESK_SIGN_IDENTITY:-$(security find-identity -v -p codesigning 2>/dev/null | awk -F'"' '/Apple Development|Developer ID Application/ {print $2; exit}')}"
if [ -n "$IDENTITY" ]; then
  echo "▶ 서명: $IDENTITY"
  codesign --force --timestamp=none --sign "$IDENTITY" --identifier "$BUNDLE_ID" "$APP"
else
  echo "▶ 서명: ad-hoc (개발자 인증서 없음)"
  codesign --force --sign - --identifier "$BUNDLE_ID" "$APP"
fi
codesign --verify --strict "$APP"
echo "✓ $APP ($CONFIG, v$VERSION)"
