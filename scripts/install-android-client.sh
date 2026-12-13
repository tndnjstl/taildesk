#!/bin/bash
# 안드로이드 클라이언트 빌드 + (이미 연결된) 폰에 설치·실행·화면 캡처
#   scripts/install-android-client.sh             빌드 → adb 로 설치 → 실행 → dist/android-screen.png
#   scripts/install-android-client.sh --no-build  dist/TailDesk.apk 를 설치만
#   ANDROID_SERIAL=<기기>                          여러 대가 연결돼 있을 때 고르기
# 폰이 연결돼 있지 않으면 새로 페어링·연결하지 않고 알리기만 한다.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
ADB="${ANDROID_HOME:-$HOME/Library/Android/sdk}/platform-tools/adb"
PKG=com.tndnjstl.taildesk.client
BUILD=1
[ "${1:-}" = "--no-build" ] && BUILD=0

[ "$BUILD" = 1 ] && bash "$ROOT/apps/client-android/build.sh"
APK="$ROOT/dist/TailDesk.apk"
[ -f "$APK" ] || { echo "✗ $APK 이 없습니다"; exit 1; }

if [ -z "${ANDROID_SERIAL:-}" ]; then
  DEVICES="$("$ADB" devices | awk 'NR > 1 && $2 == "device" {print $1}')"
  COUNT="$(printf '%s' "$DEVICES" | grep -c . || true)"
  if [ "$COUNT" -eq 0 ]; then
    echo "⚠ adb 에 연결된 기기가 없습니다 — 설치를 건너뜁니다 (APK: $APK)"
    exit 0
  fi
  if [ "$COUNT" -gt 1 ]; then
    echo "⚠ 기기가 여러 대입니다: $(echo $DEVICES) — ANDROID_SERIAL 로 고르세요"
    exit 1
  fi
  export ANDROID_SERIAL="$DEVICES"
fi
echo "▶ 기기: $ANDROID_SERIAL ($("$ADB" shell getprop ro.product.model | tr -d '\r'), 안드로이드 $("$ADB" shell getprop ro.build.version.release | tr -d '\r'))"

echo "▶ 설치"
"$ADB" install -r "$APK"

echo "▶ 실행"
"$ADB" shell am start -n "$PKG/com.tndnjstl.taildesk.MainActivity" >/dev/null
sleep 5
OUT="$ROOT/dist/android-screen.png"
"$ADB" exec-out screencap -p > "$OUT"
echo "✓ 화면: $OUT"
"$ADB" shell dumpsys window | grep -E "mCurrentFocus" | head -1 || true
