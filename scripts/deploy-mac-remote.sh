#!/bin/bash
# 다른 맥(예: 맥미니)에 TailDesk 에이전트·클라이언트 앱·CLI 를 ssh 로 설치/갱신한다.
#   scripts/deploy-mac-remote.sh macmini              빌드 → 복사 → 설치 → 상태
#   scripts/deploy-mac-remote.sh macmini --no-build   이미 만든 것(dist/, apps/client-mac/build/, target-mac)으로
#   scripts/deploy-mac-remote.sh macmini --status     상태만
#
# 전제: ssh 별칭으로 비밀번호 없이 접속, 상대 맥에 같은 사용자로 로그인(GUI)돼 있음, 같은 CPU(arm64).
# 앱은 같은 개발자 인증서로 서명되므로, 상대 맥에서 한 번 켠 '화면 기록'·'손쉬운 사용' 권한은 갱신해도 유지된다.
set -euo pipefail
cd "$(dirname "$0")/.."
ROOT="$(pwd)"

HOST="${1:-}"
MODE="${2:-}"
[ -n "$HOST" ] || { echo "사용법: $0 <ssh 호스트> [--no-build | --status]"; exit 2; }
case "$MODE" in "" | --no-build | --status) ;; *) echo "알 수 없는 옵션: $MODE"; exit 2 ;; esac

[ -f "$HOME/.cargo/env" ] && source "$HOME/.cargo/env"
[ -d /Library/Developer/CommandLineTools ] && export DEVELOPER_DIR=/Library/Developer/CommandLineTools

REMOTE_DIR="taildesk-install"

remote_status() {
  ssh "$HOST" "bash ~/$REMOTE_DIR/scripts/install-mac-agent.sh --status" || true
}

if [ "$MODE" = "--status" ]; then
  remote_status
  exit 0
fi

ARCH_LOCAL="$(uname -m)"
ARCH_REMOTE="$(ssh -o ConnectTimeout=8 "$HOST" uname -m)"
if [ "$ARCH_LOCAL" != "$ARCH_REMOTE" ]; then
  echo "✗ CPU 가 다릅니다 (여기 $ARCH_LOCAL, $HOST $ARCH_REMOTE) — 그 맥에서 직접 빌드하세요"
  exit 1
fi

AGENT_APP="$ROOT/dist/TailDesk Agent.app"
CLIENT_APP="$ROOT/apps/client-mac/build/TailDesk.app"
CLI_TARGET="${CARGO_TARGET_DIR:-$ROOT/target-mac}"
CLI_BIN="$CLI_TARGET/release/taildesk"

if [ "$MODE" != "--no-build" ]; then
  echo "▶ 웹 클라이언트"
  bash scripts/ensure-client-dist.sh
  echo "▶ 에이전트 앱"
  CARGO_TARGET_DIR="$CLI_TARGET" bash scripts/build-mac-agent.sh
  echo "▶ 클라이언트 앱"
  bash apps/client-mac/build.sh
  echo "▶ CLI"
  CARGO_TARGET_DIR="$CLI_TARGET" cargo build --release -p taildesk-cli
fi

for p in "$AGENT_APP" "$CLIENT_APP" "$CLI_BIN"; do
  [ -e "$p" ] || { echo "✗ 없음: $p (먼저 빌드)"; exit 1; }
done

echo "▶ $HOST 로 복사"
ssh "$HOST" "mkdir -p ~/$REMOTE_DIR/scripts ~/$REMOTE_DIR/dist ~/$REMOTE_DIR/apps/client-mac/build ~/.local/bin"
rsync -a --delete scripts/install-mac-agent.sh scripts/install-mac-client.sh "$HOST:$REMOTE_DIR/scripts/"
rsync -a --delete "$AGENT_APP" "$HOST:$REMOTE_DIR/dist/"
rsync -a --delete "$CLIENT_APP" "$HOST:$REMOTE_DIR/apps/client-mac/build/"
rsync -a "$CLI_BIN" "$HOST:.local/bin/taildesk.new"

echo "▶ $HOST 에 설치"
ssh "$HOST" "mv -f ~/.local/bin/taildesk.new ~/.local/bin/taildesk && cd ~/$REMOTE_DIR && bash scripts/install-mac-agent.sh --no-build && bash scripts/install-mac-client.sh --no-build"

echo "▶ 상태"
remote_status
echo "✓ $HOST 갱신 완료"
