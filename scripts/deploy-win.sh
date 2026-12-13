#!/usr/bin/env bash
# 맥에서 윈도우 에이전트(taildesk-agent.exe) + CLI(taildesk.exe) 를 교차 빌드 → 윈도우 PC 로 복사
# → `taildesk-agent install` (실행 중이면 서비스 정지·헬퍼 종료 후 교체 = 업그레이드) → /api/info 확인.
#
#   scripts/deploy-win.sh                 # 기본: ssh 별칭 windows, 100.126.63.121
#   TAILDESK_WIN_SSH=myhost TAILDESK_WIN_HOST=100.x.y.z scripts/deploy-win.sh
#   scripts/deploy-win.sh --no-build      # 빌드 생략(이미 빌드된 exe 사용)
#
# 필요: ~/.local/toolchains/llvm-mingw (.cargo/config.toml), 대상 PC 의 sshd(기본 셸 PowerShell) + 관리자 계정.
set -euo pipefail

SSH_HOST="${TAILDESK_WIN_SSH:-windows}"
HOST="${TAILDESK_WIN_HOST:-100.126.63.121}"
PORT="${TAILDESK_PORT:-47800}"
TARGET=x86_64-pc-windows-gnullvm
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
BUILD=1
for a in "$@"; do
  case "$a" in
    --no-build) BUILD=0 ;;
    *) echo "알 수 없는 인자: $a" >&2; exit 2 ;;
  esac
done

# shellcheck disable=SC1091
[ -f "$HOME/.cargo/env" ] && source "$HOME/.cargo/env"
export DEVELOPER_DIR="${DEVELOPER_DIR:-/Library/Developer/CommandLineTools}"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$ROOT/target-win}"
OUT="$CARGO_TARGET_DIR/$TARGET/release"

if [ "$BUILD" = 1 ]; then
  echo "==> 교차 빌드 ($TARGET)"
  (cd "$ROOT" && cargo build --release --target "$TARGET" -p taildesk-agent-win -p taildesk-cli)
fi
for f in taildesk-agent.exe taildesk.exe; do
  [ -f "$OUT/$f" ] || { echo "빌드 결과 없음: $OUT/$f" >&2; exit 1; }
done

echo "==> 대상 PC 확인 ($SSH_HOST)"
PROFILE="$(ssh -o ConnectTimeout=10 "$SSH_HOST" 'Write-Output $env:USERPROFILE' | tr -d '\r')"
[ -n "$PROFILE" ] || { echo "ssh $SSH_HOST 실패 (기본 셸이 PowerShell 이어야 함)" >&2; exit 1; }
STAGE_WIN="$PROFILE\\taildesk-dev"
STAGE_SCP="$(printf '%s' "$STAGE_WIN" | tr '\\' '/')"
ssh "$SSH_HOST" "New-Item -ItemType Directory -Force -Path '$STAGE_WIN' | Out-Null"

echo "==> 복사 → $STAGE_WIN"
scp -q "$OUT/taildesk-agent.exe" "$SSH_HOST:$STAGE_SCP/taildesk-agent.exe"
scp -q "$OUT/taildesk.exe" "$SSH_HOST:$STAGE_SCP/taildesk.exe"

echo "==> 설치/업그레이드"
ssh "$SSH_HOST" "[Console]::OutputEncoding=[Text.Encoding]::UTF8; & '$STAGE_WIN\\taildesk-agent.exe' install; exit \$LASTEXITCODE"

echo "==> http://$HOST:$PORT/api/info 확인"
for i in $(seq 1 30); do
  if INFO="$(curl -s -m 3 "http://$HOST:$PORT/api/info")" && [ -n "$INFO" ]; then
    if command -v python3 >/dev/null; then
      printf '%s' "$INFO" | python3 -c '
import json,sys
d=json.load(sys.stdin); s=d.get("state",{})
print("  name=%s os=%s %s version=%s" % (d.get("name"), d.get("os"), d.get("osVersion"), d.get("version")))
print("  state: desktop=%s user=%s session=%s locked=%s capturing=%s" % (s.get("desktop"), s.get("user"), s.get("sessionId"), s.get("locked"), s.get("capturing")))
print("  displays=%d sessions=%d" % (len(d.get("displays",[])), len(d.get("sessions",[]))))'
    else
      echo "$INFO"
    fi
    echo "완료"
    exit 0
  fi
  sleep 1
done
echo "에이전트 응답 없음 — 로그: C:\\ProgramData\\TailDesk\\logs\\agent.log" >&2
exit 1
