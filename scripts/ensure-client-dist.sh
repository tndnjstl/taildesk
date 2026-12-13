#!/bin/bash
# 웹 클라이언트 빌드 결과(client/dist) 준비. 앱 빌드 스크립트들이 source 하거나 직접 실행한다.
#   scripts/ensure-client-dist.sh            → dist 가 없거나 소스보다 오래됐으면 빌드
#   scripts/ensure-client-dist.sh --rebuild  → 무조건 다시 빌드
#   TAILDESK_SKIP_CLIENT_BUILD=1             → 빌드하지 않고 있는 dist 만 사용
#   TAILDESK_ALLOW_NO_DIST=1                 → dist 가 없어도 통과 (앱이 안내 페이지를 보여줌, 시험용)
# client/ 소스는 건드리지 않는다 (node_modules 설치·dist 생성만).
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
CLIENT="$ROOT/client"
DIST="$CLIENT/dist"

need_build=0
if [ ! -f "$DIST/index.html" ]; then
  need_build=1
elif [ "${1:-}" = "--rebuild" ]; then
  need_build=1
elif [ -f "$CLIENT/package.json" ]; then
  # 소스가 dist 보다 새로우면 다시 빌드
  newer="$(find "$CLIENT" -path "$CLIENT/node_modules" -prune -o -path "$DIST" -prune -o \
           -type f -newer "$DIST/index.html" \( -name '*.ts' -o -name '*.tsx' -o -name '*.js' -o -name '*.css' \
           -o -name '*.html' -o -name '*.json' -o -name '*.svg' -o -name '*.png' \) -print 2>/dev/null | head -1)"
  [ -n "$newer" ] && need_build=1
fi

if [ "$need_build" = 1 ] && [ "${TAILDESK_SKIP_CLIENT_BUILD:-0}" != 1 ]; then
  if [ ! -f "$CLIENT/package.json" ]; then
    echo "⚠ client/package.json 이 없습니다 — 웹 클라이언트를 빌드할 수 없습니다" >&2
  else
    echo "▶ 웹 클라이언트 빌드 (client/dist)"
    if [ ! -d "$CLIENT/node_modules" ]; then
      npm --prefix "$CLIENT" ci --no-audit --no-fund
    fi
    if ! npm --prefix "$CLIENT" run build; then
      if [ -f "$DIST/index.html" ]; then
        echo "⚠ 웹 클라이언트 빌드 실패 — 기존 client/dist 를 그대로 씁니다" >&2
      elif [ "${TAILDESK_ALLOW_NO_DIST:-0}" != 1 ]; then
        echo "✗ 웹 클라이언트 빌드 실패" >&2
        exit 1
      fi
    fi
  fi
fi

if [ ! -f "$DIST/index.html" ]; then
  if [ "${TAILDESK_ALLOW_NO_DIST:-0}" = 1 ]; then
    echo "⚠ client/dist 없음 — 웹 클라이언트 없이 빌드합니다 (TAILDESK_ALLOW_NO_DIST=1)" >&2
    exit 0
  fi
  echo "✗ $DIST/index.html 이 없습니다" >&2
  exit 1
fi
echo "✓ client/dist 준비됨 ($(du -sh "$DIST" | cut -f1))"
