#!/bin/bash
# TailDesk 맥 에이전트 앱 만들기: 릴리스 빌드 → "TailDesk Agent.app" 번들 → 개발자 인증서 서명
#   scripts/build-mac-agent.sh            → dist/TailDesk Agent.app
#
# 서명: Apple Development(또는 Developer ID) 인증서가 있으면 그걸로 → 다시 빌드해도 서명이 같아
#       화면 기록·손쉬운 사용 권한이 유지된다. 없으면 ad-hoc (다시 빌드하면 권한을 다시 켜야 할 수 있음).
#       다른 인증서를 쓰려면 TAILDESK_SIGN_IDENTITY="이름 또는 SHA-1".
set -euo pipefail
cd "$(dirname "$0")/.."
ROOT="$(pwd)"

[ -f "$HOME/.cargo/env" ] && source "$HOME/.cargo/env"
# Xcode 라이선스 동의 없이도 빌드되도록 Command Line Tools 를 쓴다
if [ -d /Library/Developer/CommandLineTools ]; then
  export DEVELOPER_DIR=/Library/Developer/CommandLineTools
fi
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$ROOT/target-mac}"

BUNDLE_ID="com.tndnjstl.taildesk.agent"
APP_NAME="TailDesk Agent"
EXE="taildesk-agent"
VERSION="$(awk -F'"' '/^\[workspace.package\]/{w=1} w && /^version/{print $2; exit}' Cargo.toml)"
VERSION="${VERSION:-0.1.0}"
BUILD_NUMBER="$(date +%Y%m%d%H%M)"

echo "▶ 빌드 (release, $(uname -m))"
cargo build --release -p taildesk-agent-mac
BIN="$CARGO_TARGET_DIR/release/taildesk-mac-agent"
[ -x "$BIN" ] || { echo "빌드 결과가 없습니다: $BIN"; exit 1; }

OUT="$ROOT/dist"
APP="$OUT/$APP_NAME.app"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$BIN" "$APP/Contents/MacOS/$EXE"

cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleIdentifier</key><string>${BUNDLE_ID}</string>
  <key>CFBundleName</key><string>${APP_NAME}</string>
  <key>CFBundleDisplayName</key><string>${APP_NAME}</string>
  <key>CFBundleExecutable</key><string>${EXE}</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>${VERSION}</string>
  <key>CFBundleVersion</key><string>${BUILD_NUMBER}</string>
  <key>CFBundleDevelopmentRegion</key><string>ko</string>
  <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
  <key>LSMinimumSystemVersion</key><string>14.0</string>
  <key>LSUIElement</key><true/>
  <!-- 창 없는 백그라운드 앱이라 App Nap 대상 → 캡처·인코딩 타이머가 느려지지 않게 끈다 -->
  <key>NSAppSleepDisabled</key><true/>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSScreenCaptureUsageDescription</key><string>TailDesk 로 내 테일넷의 다른 기기에서 이 Mac 화면을 보려면 화면 기록 권한이 필요합니다.</string>
  <key>NSAccessibilityUsageDescription</key><string>원격에서 이 Mac 을 마우스·키보드로 조작하려면 손쉬운 사용 권한이 필요합니다.</string>
  <key>NSHumanReadableCopyright</key><string>개인용 — 테일넷 안에서만 동작</string>
</dict>
</plist>
PLIST

# 인증서: 같은 인증서가 여러 키체인에 있으면 이름이 모호해지므로 SHA-1 로 지정
IDENTITY="${TAILDESK_SIGN_IDENTITY:-$(security find-identity -v -p codesigning 2>/dev/null | awk '/Apple Development|Developer ID Application/ {print $2; exit}')}"
if [ -n "$IDENTITY" ]; then
  NAME="$(security find-identity -v -p codesigning 2>/dev/null | awk -v id="$IDENTITY" '$2==id {sub(/^[^"]*"/,""); sub(/"$/,""); print; exit}')"
  echo "▶ 서명: ${NAME:-$IDENTITY}"
  codesign --force --timestamp=none --sign "$IDENTITY" --identifier "$BUNDLE_ID" "$APP"
else
  echo "▶ 서명: ad-hoc (개발자 인증서 없음 — 다시 빌드하면 권한을 다시 켜야 할 수 있음)"
  codesign --force --sign - --identifier "$BUNDLE_ID" "$APP"
fi
codesign --verify --strict "$APP"
codesign -dv "$APP" 2>&1 | grep -E '^(Identifier|Authority|TeamIdentifier)=' | head -3 | sed 's/^/  /'

echo "✓ $APP ($VERSION, $(du -sh "$APP" | cut -f1))"
