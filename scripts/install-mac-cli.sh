#!/usr/bin/env bash
# taildesk CLI 를 맥에 설치 (~/.local/bin/taildesk). AI·사람이 터미널에서 원격 PC 화면 보기·조작.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
[ -f "$HOME/.cargo/env" ] && source "$HOME/.cargo/env"
export DEVELOPER_DIR="${DEVELOPER_DIR:-/Library/Developer/CommandLineTools}"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$ROOT/target}"
(cd "$ROOT" && cargo build --release -p taildesk-cli)
mkdir -p "$HOME/.local/bin"
install -m 755 "$CARGO_TARGET_DIR/release/taildesk" "$HOME/.local/bin/taildesk"
echo "✓ $HOME/.local/bin/taildesk"
"$HOME/.local/bin/taildesk" --version 2>/dev/null || true
