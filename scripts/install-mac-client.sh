#!/bin/bash
# 맥 클라이언트 TailDesk.app 빌드 + 설치
#   scripts/install-mac-client.sh            빌드 → /Applications (쓰기 불가면 ~/Applications) 에 설치
#   scripts/install-mac-client.sh --open     설치 후 실행
#   scripts/install-mac-client.sh --no-build 이미 만든 apps/client-mac/build/TailDesk.app 을 설치만
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
BUNDLE_ID=com.tndnjstl.taildesk.client
OPEN=0
BUILD=1
for a in "$@"; do
  case "$a" in
    --open) OPEN=1 ;;
    --no-build) BUILD=0 ;;
    *) echo "알 수 없는 옵션: $a"; exit 2 ;;
  esac
done

[ "$BUILD" = 1 ] && bash "$ROOT/apps/client-mac/build.sh"
SRC="$ROOT/apps/client-mac/build/TailDesk.app"
[ -d "$SRC" ] || { echo "✗ $SRC 이 없습니다 (먼저 빌드)"; exit 1; }

if [ -w /Applications ]; then
  DEST_DIR=/Applications
else
  DEST_DIR="$HOME/Applications"
  mkdir -p "$DEST_DIR"
fi
DEST="$DEST_DIR/TailDesk.app"

# 실행 중인 TailDesk 클라이언트(이 번들 id 만)를 정상 종료
if pgrep -f "TailDesk.app/Contents/MacOS/TailDesk" >/dev/null 2>&1; then
  osascript -e "tell application id \"$BUNDLE_ID\" to quit" >/dev/null 2>&1 || true
  for _ in 1 2 3 4 5 6 7 8 9 10; do
    pgrep -f "$DEST/Contents/MacOS/TailDesk" >/dev/null 2>&1 || break
    sleep 0.3
  done
fi

echo "▶ 설치: $DEST"
rm -rf "$DEST"
ditto "$SRC" "$DEST"
/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister -f "$DEST" >/dev/null 2>&1 || true
codesign --verify --strict "$DEST"
echo "✓ $DEST"

if [ "$OPEN" = 1 ]; then
  open "$DEST"
  echo "✓ 실행"
fi
