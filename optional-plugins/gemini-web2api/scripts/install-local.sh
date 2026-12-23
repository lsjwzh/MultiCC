#!/bin/sh
# 把插件装到本机 MultiCC 的用户插件目录（默认 ~/.multicc/plugins/gemini-web2api/）。
# 只复制运行时需要的文件：plugin.json、README.md、ui/、bin/。数据在
# ~/.multicc/plugins-data/gemini-web2api/，重装不动它。
#
#   scripts/install-local.sh [插件目录的上级，默认 ~/.multicc/plugins]
#
# 支持常驻插件的 MultiCC 会在 30 秒内发现新版本并重启常驻进程。
# 注意：本插件按名认领既有的 gemini-web2api Docker 容器（同名、同卷、同一份 .env），
# 不会新建第二套数据；装上后由 MultiCC 面板确认状态即可。切换与回滚见 README.md。
set -eu

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
PARENT="${1:-$HOME/.multicc/plugins}"
DEST="$PARENT/gemini-web2api"

[ -x "$ROOT/bin/darwin-arm64/gemini-web2api-plugin" ] || [ -x "$ROOT/bin/darwin-x64/gemini-web2api-plugin" ] || {
  echo "先运行 scripts/build.sh" >&2; exit 1;
}

STAGE="$(mktemp -d "${TMPDIR:-/tmp}/gemini-web2api.XXXXXX")"
trap 'rm -rf "$STAGE"' EXIT
mkdir -p "$STAGE/gemini-web2api"
cp "$ROOT/plugin.json" "$ROOT/README.md" "$STAGE/gemini-web2api/"
cp -R "$ROOT/ui" "$ROOT/bin" "$STAGE/gemini-web2api/"

mkdir -p "$PARENT"
# 换入：先放到旁边再改名，旧版本整个替换，不留一半新一半旧。
rm -rf "$DEST.new"
mv "$STAGE/gemini-web2api" "$DEST.new"
rm -rf "$DEST"
mv "$DEST.new" "$DEST"
echo "installed $DEST ($(sed -n 's/.*"version": *"\([^"]*\)".*/\1/p' "$ROOT/plugin.json" | head -1))"
