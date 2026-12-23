#!/bin/sh
# 构建插件二进制到 bin/<os>-<arch>/（MultiCC 按 engine.binaryPlatformDir 找它）。
#
#   scripts/build.sh            本机架构
#   scripts/build.sh --all      darwin-arm64 和 darwin-x64 都构建（需要 rustup 装好两个 target）
#
# 装到本机试用：scripts/install-local.sh
# 发布：在插件列表仓库运行 node scripts/release.js <本目录>
set -eu

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

build_one() {
  triple="$1"; key="$2"
  if [ -n "$triple" ]; then
    cargo build --release --target "$triple"
    src="target/$triple/release/gemini-session-keeper"
  else
    cargo build --release
    src="target/release/gemini-session-keeper"
  fi
  mkdir -p "bin/$key"
  cp "$src" "bin/$key/gemini-session-keeper"
  chmod 755 "bin/$key/gemini-session-keeper"
  echo "built bin/$key/gemini-session-keeper"
}

case "$(uname -m)" in
  arm64) host_key=darwin-arm64 ;;
  x86_64) host_key=darwin-x64 ;;
  *) echo "unsupported machine $(uname -m)" >&2; exit 1 ;;
esac

if [ "${1:-}" = "--all" ]; then
  build_one aarch64-apple-darwin darwin-arm64
  build_one x86_64-apple-darwin darwin-x64
else
  build_one "" "$host_key"
fi
