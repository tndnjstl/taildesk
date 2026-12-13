#!/bin/bash
# TailDesk 서버(taildesk-server)를 han-ubuntu 에 배포한다 (맥에서 실행).
#   소스 보내기(rsync) → 설치 파일 올리기 → docker 이미지 빌드·재시작(compose) → 상태 확인
#
#   scripts/deploy-server.sh             배포
#   scripts/deploy-server.sh --status    상태만 (컨테이너·/api/info)
#   scripts/deploy-server.sh --logs      최근 로그
#   scripts/deploy-server.sh --restart   다시 시작만 (빌드 없이)
#   scripts/deploy-server.sh --files     설치 파일만 다시 올리기
#
# 환경 변수
#   TAILDESK_DEPLOY_HOST  ssh 이름 (기본 ubuntu — ~/.ssh/config)
#   TAILDESK_SERVER_IP    확인용 테일넷 주소 (기본 100.115.34.104)
#   TAILDESK_DIST         올릴 설치 파일 폴더 (기본 저장소의 dist/ — *.apk *.exe *.msi *.dmg *.zip, *.app 은 zip 으로)
#                         서버에 같은 이름의 더 새 파일이 있으면 그 파일은 건너뛴다 (서버에 직접 올린 새 빌드 보호)
#
# 서버 쪽 배치: ~/taildesk/server/{src/, data/, compose.yaml}
#   data/ 는 배포해도 그대로 남는다 (TURN 비밀키 turn-secret, 접속 기록 history.jsonl, 기기 기록 devices.json, download/)
# 컨테이너: taildesk-server (network_mode host, restart unless-stopped) — 재부팅·죽음 뒤 docker 가 다시 띄운다.
# 포트: 47900/tcp (HTTP·WS), 3478/udp+tcp (TURN), 49160-49200/udp (릴레이) — 테일넷 주소·루프백에만 바인드.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
HOST="${TAILDESK_DEPLOY_HOST:-ubuntu}"
IP="${TAILDESK_SERVER_IP:-100.115.34.104}"
DIST="${TAILDESK_DIST:-$ROOT/dist}"
REMOTE="taildesk/server"   # 원격 홈 기준
URL="http://$IP:47900"

say() { printf '\033[1m▶ %s\033[0m\n' "$*"; }
ok() { printf '\033[32m✓ %s\033[0m\n' "$*"; }
warn() { printf '\033[33m⚠ %s\033[0m\n' "$*" >&2; }
die() { printf '\033[31m✗ %s\033[0m\n' "$*" >&2; exit 1; }

remote() { ssh -o BatchMode=yes -o ConnectTimeout=10 "$HOST" "$@"; }

status() {
  say "컨테이너"
  remote "docker ps -a --filter name=^taildesk-server\$ --format '{{.Names}}  {{.Status}}  ({{.Image}})'; \
          docker inspect -f '재시작 정책 {{.HostConfig.RestartPolicy.Name}}, 재시작 {{.RestartCount}}회, 시작 {{.State.StartedAt}}' taildesk-server 2>/dev/null || true"
  say "$URL/api/info"
  if curl -fsS --max-time 5 "$URL/api/info"; then
    echo
    ok "서버 응답"
  else
    warn "서버가 응답하지 않습니다"
    return 1
  fi
}

wait_healthy() {
  for _ in $(seq 1 60); do
    if curl -fsS --max-time 3 "$URL/api/info" >/dev/null 2>&1; then
      return 0
    fi
    sleep 1
  done
  return 1
}

upload_files() {
  remote "mkdir -p ~/$REMOTE/data/download"
  if [ ! -d "$DIST" ]; then
    warn "설치 파일 폴더가 없습니다: $DIST (건너뜀)"
    return 0
  fi
  local tmp files=()
  tmp="$(mktemp -d)"
  shopt -s nullglob
  for f in "$DIST"/*.apk "$DIST"/*.exe "$DIST"/*.msi "$DIST"/*.dmg "$DIST"/*.pkg "$DIST"/*.zip; do
    files+=("$f")
  done
  # 맥 앱은 zip 으로 (ditto: 서명·확장 속성 유지)
  for app in "$DIST"/*.app; do
    local base name
    base="$(basename "$app" .app)"
    name="${base// /-}-mac.zip"
    ditto -c -k --sequesterRsrc --keepParent "$app" "$tmp/$name"
    touch -r "$app" "$tmp/$name"   # 새것 비교는 앱의 수정 시각으로
    files+=("$tmp/$name")
  done
  shopt -u nullglob
  # 서버에 같은 이름의 더 새(같은) 파일이 있으면 건너뜀 — 서버에 직접 올린 새 빌드를 예전 파일로 덮어쓰지 않게
  # (맥 기본 rsync(openrsync)에는 --update 가 없어 수정 시각을 직접 비교)
  local remote_list send=() f b lm rm_t
  remote_list="$(remote "cd ~/$REMOTE/data/download 2>/dev/null && stat -c '%Y %n' -- * 2>/dev/null" || true)"
  for f in ${files[@]+"${files[@]}"}; do
    b="$(basename "$f")"
    lm="$(stat -f %m "$f")"
    rm_t="$(awk -v n="$b" '{t=$1; $1=""; sub(/^ /, ""); if ($0 == n) print t}' <<<"$remote_list")"
    if [ -n "$rm_t" ] && [ "$rm_t" -ge "$lm" ]; then
      warn "서버의 $b 이(가) 같거나 더 새것이라 건너뜀"
    else
      send+=("$f")
    fi
  done
  if [ ${#send[@]} -eq 0 ]; then
    warn "올릴 설치 파일이 없습니다 ($DIST)"
  else
    say "설치 파일 올리기: $(for f in "${send[@]}"; do printf '%s ' "$(basename "$f")"; done)"
    # (맥 기본 rsync 는 --chmod 가 없어 권한은 따로)
    rsync -t "${send[@]}" "$HOST:$REMOTE/data/download/"
    remote "chmod 644 ~/$REMOTE/data/download/* 2>/dev/null || true"
  fi
  rm -rf "$tmp"
}

case "${1:-}" in
  --status) status; exit $? ;;
  --logs) remote "docker logs --tail ${2:-100} taildesk-server"; exit 0 ;;
  --restart)
    remote "cd ~/$REMOTE && docker compose restart"
    wait_healthy && ok "다시 시작됨" || die "다시 시작 뒤 응답 없음 (scripts/deploy-server.sh --logs)"
    exit 0
    ;;
  --files) upload_files; exit 0 ;;
  "") ;;
  *) die "알 수 없는 옵션: $1 (--status | --logs | --restart | --files)" ;;
esac

remote true || die "ssh $HOST 에 접속할 수 없습니다"

# 1. 웹 대시보드 (서버 바이너리에 내장)
"$ROOT/scripts/ensure-client-dist.sh"

# 2. 소스 보내기
say "소스 보내기 → $HOST:~/$REMOTE/src"
remote "mkdir -p ~/$REMOTE/src ~/$REMOTE/data/download"
rsync -az --delete \
  --exclude '/.git' --exclude '/target/' --exclude '/target-*/' --exclude 'node_modules/' --exclude '/dist/' \
  --exclude '/apps/client-android/.gradle/' --exclude '/apps/client-android/build/' --exclude '/apps/client-android/app/build/' \
  --exclude '/apps/client-mac/build/' --exclude '.DS_Store' --exclude '*.log' --exclude '.env' \
  "$ROOT/" "$HOST:$REMOTE/src/"
remote "cp ~/$REMOTE/src/deploy/server/compose.yaml ~/$REMOTE/compose.yaml"

# 3. 설치 파일
upload_files

# 4. 빌드·재시작 (처음엔 rust 이미지·크레이트를 받느라 몇 분 걸림, 이후엔 캐시)
say "이미지 빌드·재시작 (docker compose up -d --build)"
remote "cd ~/$REMOTE && docker compose up -d --build 2>&1 | tail -25"

say "응답 기다리는 중…"
wait_healthy || { remote "docker logs --tail 40 taildesk-server" || true; die "서버가 응답하지 않습니다"; }
ok "서버 응답: $URL"

# 5. 예전 임시 APK 서버(taildesk-apk-temp, :47990)를 내리고 APK 를 서버 download/ 로 옮긴다 (한 번만 해당)
if curl -fsS --max-time 5 "$URL/download/" >/dev/null; then
  remote "set -e
    if systemctl --user is-active --quiet taildesk-apk-temp 2>/dev/null; then
      systemctl --user stop taildesk-apk-temp && echo '임시 APK 서버(taildesk-apk-temp) 내림'
    fi
    if [ -f ~/taildesk/download/TailDesk.apk ]; then
      if [ -f ~/$REMOTE/data/download/TailDesk.apk ] && cmp -s ~/taildesk/download/TailDesk.apk ~/$REMOTE/data/download/TailDesk.apk; then
        rm ~/taildesk/download/TailDesk.apk && echo '예전 위치의 같은 APK 정리'
      elif [ ! -e ~/$REMOTE/data/download/TailDesk.apk ]; then
        mv ~/taildesk/download/TailDesk.apk ~/$REMOTE/data/download/ && echo 'APK 를 서버 download/ 로 옮김'
      else
        echo '서버 download/ 에 더 새 TailDesk.apk 가 있어 예전 파일(~/taildesk/download)은 그대로 둠'
      fi
      rmdir ~/taildesk/download 2>/dev/null || true
    fi"
fi

status
echo
ok "배포 끝 — 대시보드 $URL/ · 설치 파일 $URL/download/"
