#!/bin/sh
# 把插件装到本机 MultiCC 的用户插件目录（默认 ~/.multicc/plugins/gemini-session-keeper/）。
# 只复制运行时需要的文件：plugin.json、README.md、ui/、bin/。数据在
# ~/.multicc/plugins-data/gemini-session-keeper/，重装不动它。
#
#   scripts/install-local.sh [插件目录的上级，默认 ~/.multicc/plugins]
#
# 支持常驻插件的 MultiCC 会在 30 秒内发现新版本并重启常驻进程。
# 注意：这只装插件本身，不会停掉旧的 Node 版 launchd 保活器，也不会迁移资料目录；
# 两边同时跑会抢同一个资料目录。切换步骤见 README.md。
set -eu

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
PARENT="${1:-$HOME/.multicc/plugins}"
DEST="$PARENT/gemini-session-keeper"

[ -x "$ROOT/bin/darwin-arm64/gemini-session-keeper" ] || [ -x "$ROOT/bin/darwin-x64/gemini-session-keeper" ] || {
  echo "先运行 scripts/build.sh" >&2; exit 1;
}

STAGE="$(mktemp -d "${TMPDIR:-/tmp}/gemini-session-keeper.XXXXXX")"
trap 'rm -rf "$STAGE"' EXIT
mkdir -p "$STAGE/gemini-session-keeper"
cp "$ROOT/plugin.json" "$ROOT/README.md" "$STAGE/gemini-session-keeper/"
cp -R "$ROOT/ui" "$ROOT/bin" "$STAGE/gemini-session-keeper/"

mkdir -p "$PARENT"
# 换入：先放到旁边再改名，旧版本整个替换，不留一半新一半旧。
rm -rf "$DEST.new"
mv "$STAGE/gemini-session-keeper" "$DEST.new"
rm -rf "$DEST"
mv "$DEST.new" "$DEST"
echo "installed $DEST ($(sed -n 's/.*"version": *"\([^"]*\)".*/\1/p' "$ROOT/plugin.json" | head -1))"
