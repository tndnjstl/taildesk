#!/bin/bash
# 안드로이드 에이전트 공유 라이브러리(libtaildesk_agent.so, arm64-v8a) 빌드.
#   crates/agent-android/build-android.sh [출력 jniLibs 폴더]   (기본: apps/client-android/app/build/generated/rustJniLibs)
#   → <출력>/arm64-v8a/libtaildesk_agent.so
#
# 앱 Gradle 빌드(preBuild)가 부른다. 직접 불러도 된다.
# NDK: $ANDROID_NDK_HOME, 없으면 $ANDROID_HOME/ndk/<가장 높은 버전> (기본 SDK ~/Library/Android/sdk).
# 링커·C 컴파일러는 환경 변수로만 넘긴다 (공용 .cargo/config.toml 은 건드리지 않음). minSdk 26 = aarch64-linux-android26-clang.
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/../.." && pwd)"
OUT="${1:-$ROOT/apps/client-android/app/build/generated/rustJniLibs}"
API=26
TARGET=aarch64-linux-android

[ -f "$HOME/.cargo/env" ] && source "$HOME/.cargo/env"
# Xcode 라이선스 미동의 환경에서 git·cc 가 멈추지 않게
export DEVELOPER_DIR="${DEVELOPER_DIR:-/Library/Developer/CommandLineTools}"
command -v cargo >/dev/null || { echo "✗ cargo 가 없습니다 (rustup)"; exit 1; }

SDK="${ANDROID_HOME:-${ANDROID_SDK_ROOT:-$HOME/Library/Android/sdk}}"
NDK="${ANDROID_NDK_HOME:-}"
if [ -z "$NDK" ]; then
  NDK="$(ls -d "$SDK"/ndk/* 2>/dev/null | sort -V | tail -1 || true)"
fi
[ -n "$NDK" ] && [ -d "$NDK" ] || { echo "✗ 안드로이드 NDK 를 찾지 못했습니다 ($SDK/ndk)"; exit 1; }
BIN="$(ls -d "$NDK"/toolchains/llvm/prebuilt/*/bin | head -1)"
[ -x "$BIN/${TARGET}${API}-clang" ] || { echo "✗ NDK 컴파일러가 없습니다: $BIN/${TARGET}${API}-clang"; exit 1; }

if ! rustup target list --installed 2>/dev/null | grep -qx "$TARGET"; then
  echo "▶ rustup target add $TARGET"
  rustup target add "$TARGET"
fi

# 내장 웹 클라이언트(rust-embed)가 들어가도록 client/dist 준비
if [ -x "$ROOT/scripts/ensure-client-dist.sh" ] || [ -f "$ROOT/scripts/ensure-client-dist.sh" ]; then
  bash "$ROOT/scripts/ensure-client-dist.sh" >/dev/null
fi

export CC_aarch64_linux_android="$BIN/${TARGET}${API}-clang"
export CXX_aarch64_linux_android="$BIN/${TARGET}${API}-clang++"
export AR_aarch64_linux_android="$BIN/llvm-ar"
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$BIN/${TARGET}${API}-clang"
# C++ 런타임(openh264 등 cc 로 빌드되는 C++)은 .so 안에 정적으로 넣는다 → libc++_shared.so 를 APK 에 따로 넣지 않아도 됨
export CXXSTDLIB_aarch64_linux_android=c++_static
export CARGO_TARGET_AARCH64_LINUX_ANDROID_RUSTFLAGS="-C link-arg=-lc++abi"

echo "▶ cargo build (taildesk-agent-android, $TARGET, release) — NDK $(basename "$NDK")"
cd "$ROOT"
cargo build -p taildesk-agent-android --lib --release --target "$TARGET"

SO="$ROOT/target/$TARGET/release/libtaildesk_agent.so"
[ -f "$SO" ] || { echo "✗ $SO 가 없습니다"; exit 1; }
mkdir -p "$OUT/arm64-v8a"
cp "$SO" "$OUT/arm64-v8a/libtaildesk_agent.so"
# 시스템에 없는 라이브러리에 기대지 않는지 확인
if NEEDED="$("$BIN/llvm-readelf" -d "$SO" 2>/dev/null | grep NEEDED | grep -v -E '\[(libc|libm|libdl|liblog)\.so\]' || true)" && [ -n "$NEEDED" ]; then
  echo "✗ 시스템에 없는 공유 라이브러리가 필요합니다:"; echo "$NEEDED"; exit 1
fi
echo "✓ $OUT/arm64-v8a/libtaildesk_agent.so ($(du -h "$SO" | cut -f1))"
