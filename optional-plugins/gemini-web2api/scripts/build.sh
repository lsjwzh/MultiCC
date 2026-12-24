#!/bin/sh
# 构建插件二进制到 bin/<os>-<arch>/（MultiCC 按 engine.binaryPlatformDir 找它），
# 并拉取上游 gemini-web2api 原生二进制并排放入同一目录（sha256 校验，见 bundled-binaries.json）。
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
    src="target/$triple/release/gemini-web2api-plugin"
  else
    cargo build --release
    src="target/release/gemini-web2api-plugin"
  fi
  mkdir -p "bin/$key"
  cp "$src" "bin/$key/gemini-web2api-plugin"
  chmod 755 "bin/$key/gemini-web2api-plugin"
  echo "built bin/$key/gemini-web2api-plugin"
  fetch_server "$key"
}

# 从上游 Release 拉取原生服务二进制并校验 sha256（清单在 bundled-binaries.json）。
fetch_server() {
  key="$1"
  manifest="$ROOT/bundled-binaries.json"
  [ -f "$manifest" ] || { echo "缺少 bundled-binaries.json" >&2; exit 1; }
  url="$(python3 -c "import json,sys; print(json.load(open(sys.argv[1]))['assets'][sys.argv[2]]['url'])" "$manifest" "$key")"
  want="$(python3 -c "import json,sys; print(json.load(open(sys.argv[1]))['assets'][sys.argv[2]]['sha256'])" "$manifest" "$key")"
  dest="$ROOT/bin/$key/gemini-web2api"
  tmp="$(mktemp "${TMPDIR:-/tmp}/gw2api.XXXXXX")"
  echo "fetching $url"
  curl -fsSL --retry 3 -o "$tmp" "$url"
  got="$(shasum -a 256 "$tmp" | awk '{print $1}')"
  if [ "$got" != "$want" ]; then
    rm -f "$tmp"
    echo "sha256 不匹配（期望 $want，实际 $got）" >&2
    exit 1
  fi
  mv "$tmp" "$dest"
  chmod 755 "$dest"
  echo "bundled bin/$key/gemini-web2api (sha256 校验通过)"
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
