#!/bin/bash
# TailDesk 맥 에이전트 설치: ~/Applications/TailDesk Agent.app + LaunchAgent(로그인 시 시작, 죽으면 다시 시작)
#   scripts/install-mac-agent.sh              빌드 → 설치 → (다시) 시작
#   scripts/install-mac-agent.sh --no-build   dist/ 에 있는 앱으로 설치만
#   scripts/install-mac-agent.sh --status     상태 보기
#   scripts/install-mac-agent.sh --uninstall  LaunchAgent 와 앱 제거 (로그는 남김)
#
# 로그: ~/Library/Logs/TailDesk/agent.log (20MB 넘으면 에이전트가 시작할 때 비움)
# 권한: 처음 실행하면 시스템이 '화면 기록'·'손쉬운 사용' 권한을 묻는다.
#       시스템 설정 > 개인정보 보호 및 보안 > 화면 및 시스템 오디오 기록 / 손쉬운 사용 에서 'TailDesk Agent' 를 켠다.
set -euo pipefail
cd "$(dirname "$0")/.."
ROOT="$(pwd)"

LABEL="com.tndnjstl.taildesk.agent"
APP_NAME="TailDesk Agent"
SRC_APP="$ROOT/dist/$APP_NAME.app"
DEST_DIR="$HOME/Applications"
DEST_APP="$DEST_DIR/$APP_NAME.app"
EXE="$DEST_APP/Contents/MacOS/taildesk-agent"
PLIST="$HOME/Library/LaunchAgents/$LABEL.plist"
LOG_DIR="$HOME/Library/Logs/TailDesk"
LOG="$LOG_DIR/agent.log"
DOMAIN="gui/$(id -u)"
PORT="${TAILDESK_PORT:-47800}"

info_summary() {
  local json
  json="$(curl -s -m 3 "http://127.0.0.1:$PORT/api/info" || true)"
  if [ -z "$json" ]; then
    echo "  /api/info 응답 없음 (포트 $PORT)"
    return 1
  fi
  python3 - "$json" <<'PY'
import json, sys
h = json.loads(sys.argv[1])
st = h.get("state", {})
print(f"  {h.get('name')} ({h.get('osVersion')}) v{h.get('version')} — 테일넷 {', '.join(h.get('tailscaleIps', []))}")
for d in h.get("displays", []):
    print(f"  화면 #{d['id']}: {d['width']}x{d['height']} 배율 {d['scale']}{' (주 화면)' if d.get('primary') else ''}")
print(f"  사용자 {st.get('user')} / 잠김 {st.get('locked')} / 송출 중 {st.get('capturing')} / 세션 {len(h.get('sessions', []))}개")
PY
}

perm_hint() {
  # 마지막 시작 이후 로그에서 권한 상태 줄
  local line
  line="$(grep -a '맥 에이전트 .* 시작' "$LOG" 2>/dev/null | tail -1 || true)"
  [ -n "$line" ] && echo "  ${line#*INFO }"
  if echo "$line" | grep -q '화면 기록 없음'; then
    echo "  → 시스템 설정 > 개인정보 보호 및 보안 > 화면 및 시스템 오디오 기록 에서 '$APP_NAME' 를 켜세요"
  fi
  if echo "$line" | grep -q '손쉬운 사용 없음'; then
    echo "  → 시스템 설정 > 개인정보 보호 및 보안 > 손쉬운 사용 에서 '$APP_NAME' 를 켜세요"
  fi
}

stop_agent() {
  launchctl bootout "$DOMAIN/$LABEL" 2>/dev/null || true
  # bootout 은 비동기 — launchd 에서 서비스가 사라지고 포트가 풀릴 때까지 기다림
  # (곧바로 bootstrap 하면 "Bootstrap failed: 5: Input/output error")
  for _ in $(seq 1 50); do
    launchctl print "$DOMAIN/$LABEL" >/dev/null 2>&1 || break
    sleep 0.2
  done
  for _ in $(seq 1 30); do
    lsof -nP -iTCP:"$PORT" -sTCP:LISTEN >/dev/null 2>&1 || break
    sleep 0.2
  done
}

start_agent() {
  local i
  for i in 1 2 3 4 5; do
    if launchctl bootstrap "$DOMAIN" "$PLIST" 2>/tmp/taildesk-bootstrap.err; then
      return 0
    fi
    # 이미 올라가 있으면 그대로 쓴다
    launchctl print "$DOMAIN/$LABEL" >/dev/null 2>&1 && return 0
    sleep 1
  done
  cat /tmp/taildesk-bootstrap.err >&2
  return 1
}

case "${1:-}" in
  --status)
    launchctl print "$DOMAIN/$LABEL" 2>/dev/null | grep -E '^\s*(state|pid|last exit code|runs) =' | sed 's/^\s*/  /' || echo "  LaunchAgent 가 등록되어 있지 않음"
    info_summary || true
    perm_hint
    exit 0
    ;;
  --uninstall)
    echo "▶ LaunchAgent 중지·제거"
    stop_agent
    rm -f "$PLIST"
    echo "▶ 앱 제거: $DEST_APP"
    rm -rf "$DEST_APP"
    echo "✓ 제거됨 (로그는 $LOG_DIR 에 남김)"
    exit 0
    ;;
  --no-build) ;;
  "") scripts/build-mac-agent.sh ;;
  *) echo "사용법: $0 [--no-build | --status | --uninstall]"; exit 2 ;;
esac

[ -d "$SRC_APP" ] || { echo "앱이 없습니다: $SRC_APP (scripts/build-mac-agent.sh 먼저)"; exit 1; }

echo "▶ 기존 에이전트 중지"
stop_agent

echo "▶ 설치: $DEST_APP"
mkdir -p "$DEST_DIR" "$LOG_DIR" "$(dirname "$PLIST")"
rm -rf "$DEST_APP"
ditto "$SRC_APP" "$DEST_APP"
codesign --verify --strict "$DEST_APP"

echo "▶ LaunchAgent: $PLIST"
cat > "$PLIST" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>${LABEL}</string>
  <key>ProgramArguments</key>
  <array>
    <string>${EXE}</string>
    <string>run</string>
  </array>
  <key>AssociatedBundleIdentifiers</key><string>${LABEL}</string>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><true/>
  <!-- 꺼지면(정상 종료·비정상 종료·macOS 권한 변경으로 강제 종료 모두) 다시 띄움. 막 뜬 직후 죽기를 반복해도 10초에 한 번까지만
       (코어 오류는 에이전트 안에서 점점 늦게 재시도, 응답이 1분 넘게 멈추면 에이전트가 스스로 끝내 여기서 다시 띄움) -->
  <key>ThrottleInterval</key><integer>10</integer>
  <key>ProcessType</key><string>Interactive</string>
  <key>LimitLoadToSessionType</key><string>Aqua</string>
  <key>StandardOutPath</key><string>${LOG}</string>
  <key>StandardErrorPath</key><string>${LOG}</string>
  <key>EnvironmentVariables</key>
  <dict>
    <key>PATH</key><string>/usr/local/bin:/opt/homebrew/bin:/usr/bin:/bin:/usr/sbin:/sbin</string>
  </dict>
</dict>
</plist>
PLIST
plutil -lint "$PLIST" >/dev/null

echo "▶ 시작"
start_agent || { echo "✗ LaunchAgent 등록 실패" >&2; exit 1; }
launchctl enable "$DOMAIN/$LABEL" 2>/dev/null || true
# RunAtLoad 로 이미 떠 있으면 그대로 둔다(-k 로 다시 죽이지 않음)
launchctl kickstart "$DOMAIN/$LABEL" >/dev/null 2>&1 || true

for _ in $(seq 1 40); do
  curl -s -m 1 -o /dev/null "http://127.0.0.1:$PORT/api/info" && break
  sleep 0.25
done
echo "▶ 상태"
info_summary || { echo "  로그 확인: tail -n 50 \"$LOG\""; exit 1; }
perm_hint
echo "✓ 설치 완료 — 로그: $LOG"
