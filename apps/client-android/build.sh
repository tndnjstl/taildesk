#!/bin/bash
# TailDesk 안드로이드 클라이언트 APK 빌드 → dist/TailDesk.apk
#   apps/client-android/build.sh            릴리스 APK (개인 키 서명)
#   apps/client-android/build.sh --debug    디버그 APK (웹뷰 원격 디버깅 가능)
#
# 서명 키: ~/.android/taildesk-release.jks + ~/.android/taildesk-release.properties (저장소 밖).
#          없으면 처음 빌드할 때 무작위 비밀번호로 만든다. 다른 위치는 TAILDESK_ANDROID_SIGNING=<속성 파일>.
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/../.." && pwd)"
cd "$HERE"

VARIANT=release
[ "${1:-}" = "--debug" ] && VARIANT=debug

# JDK: Android Studio 에 들어 있는 JBR
if [ -z "${JAVA_HOME:-}" ]; then
  for j in "/Applications/Android Studio.app/Contents/jbr/Contents/Home" \
           "$HOME/Applications/Android Studio.app/Contents/jbr/Contents/Home"; do
    [ -x "$j/bin/java" ] && { export JAVA_HOME="$j"; break; }
  done
fi
[ -n "${JAVA_HOME:-}" ] || { echo "✗ JDK 를 찾지 못했습니다 (JAVA_HOME)"; exit 1; }
export PATH="$JAVA_HOME/bin:$PATH"

# SDK
export ANDROID_HOME="${ANDROID_HOME:-$HOME/Library/Android/sdk}"
[ -d "$ANDROID_HOME/platforms" ] || { echo "✗ 안드로이드 SDK 가 없습니다: $ANDROID_HOME"; exit 1; }
echo "sdk.dir=$ANDROID_HOME" > "$HERE/local.properties"

bash "$ROOT/scripts/ensure-client-dist.sh"

# 서명 키 (저장소 밖)
SIGN_PROPS="${TAILDESK_ANDROID_SIGNING:-$HOME/.android/taildesk-release.properties}"
if [ "$VARIANT" = release ] && [ ! -f "$SIGN_PROPS" ]; then
  echo "▶ 서명 키 만들기: $SIGN_PROPS"
  mkdir -p "$(dirname "$SIGN_PROPS")"
  KS="$(dirname "$SIGN_PROPS")/taildesk-release.jks"
  PW="$(openssl rand -hex 16)"
  keytool -genkeypair -noprompt -keystore "$KS" -storetype PKCS12 -alias taildesk \
    -keyalg RSA -keysize 3072 -validity 36500 -storepass "$PW" -keypass "$PW" \
    -dname "CN=TailDesk, O=tndnjstl" >/dev/null
  ( umask 077
    printf 'storeFile=%s\nstorePassword=%s\nkeyAlias=taildesk\nkeyPassword=%s\n' "$KS" "$PW" "$PW" > "$SIGN_PROPS" )
  chmod 600 "$SIGN_PROPS" "$KS"
fi

# Gradle: 저장소의 wrapper → 로컬에 받아 둔 배포본 → Unity 에 들어 있는 것
GRADLE=""
if [ -x "$HERE/gradlew" ] && [ -f "$HERE/gradle/wrapper/gradle-wrapper.jar" ]; then
  GRADLE="$HERE/gradlew"
else
  for g in "$HOME"/.gradle/wrapper/dists/gradle-8.14*/*/gradle-8.14*/bin/gradle \
           "$HOME"/.gradle/wrapper/dists/gradle-8.13*/*/gradle-8.13*/bin/gradle \
           /Applications/Unity/Hub/Editor/*/PlaybackEngines/AndroidPlayer/Tools/gradle/bin/gradle; do
    [ -x "$g" ] && { GRADLE="$g"; break; }
  done
fi
[ -n "$GRADLE" ] || { echo "✗ Gradle 을 찾지 못했습니다"; exit 1; }

TASK="assemble$(tr '[:lower:]' '[:upper:]' <<< "${VARIANT:0:1}")${VARIANT:1}"
echo "▶ Gradle $TASK ($GRADLE)"
"$GRADLE" -p "$HERE" --no-daemon --console=plain -q "$TASK"

APK="$HERE/app/build/outputs/apk/$VARIANT/app-$VARIANT.apk"
[ -f "$APK" ] || { echo "✗ APK 가 없습니다: $APK"; exit 1; }
"$ANDROID_HOME/build-tools/$(ls "$ANDROID_HOME/build-tools" | sort -V | tail -1)/apksigner" verify "$APK"
mkdir -p "$ROOT/dist"
OUT="$ROOT/dist/TailDesk.apk"
[ "$VARIANT" = debug ] && OUT="$ROOT/dist/TailDesk-debug.apk"
cp "$APK" "$OUT"
echo "✓ $OUT ($(du -h "$OUT" | cut -f1), $VARIANT)"
