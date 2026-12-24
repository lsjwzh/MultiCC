#!/usr/bin/env bash
# Install dsh from DeepSeek's official macOS Desktop bundle.
#
# There is no standalone official curl installer for dsh. The command shipped
# by Desktop is a launcher that needs the complete .app beside it, so keep the
# whole app and link its runtime/cli/bin/dsh entry point. This uses the fixed
# stable download URL and never invokes the system Node.js, npm or Homebrew.
set -euo pipefail

die() { printf 'dsh-desktop: %s\n' "$*" >&2; exit 1; }
need() { command -v "$1" >/dev/null 2>&1 || die "$1 is required but not installed"; }
for tool in curl ditto hdiutil find mktemp readlink uname; do need "$tool"; done

case "$(uname -s)/$(uname -m)" in
  Darwin/arm64) url='https://download.deepseek.com/desktop/dsh-latest-macos-arm64.dmg' ;;
  Darwin/x86_64) url='https://download.deepseek.com/desktop/dsh-latest-macos-x64.dmg' ;;
  *) die "the official Desktop dsh bundle is currently published for macOS only" ;;
esac

root=${DSH_DESKTOP_ROOT:-$HOME/.local/share/dsh-desktop}
bindir=${DSH_DESKTOP_BIN:-$HOME/.local/bin}
work=$(mktemp -d "${TMPDIR:-/tmp}/dsh-desktop.XXXXXX")
mount="$work/mount"
mkdir -p "$mount"
cleanup() {
  hdiutil detach "$mount" -quiet >/dev/null 2>&1 || true
  rm -rf "$work"
}
trap cleanup EXIT

echo "Downloading the official DeepSeek Desktop bundle"
curl -fL --retry 2 --connect-timeout 20 -o "$work/dsh.dmg" "$url" ||
  die "failed to download $url"
hdiutil attach "$work/dsh.dmg" -nobrowse -readonly -mountpoint "$mount" >/dev/null ||
  die "could not mount the downloaded Desktop image"
app=$(find "$mount" -maxdepth 2 -type d -name '*.app' -print -quit)
[ -n "$app" ] || die "the Desktop image contains no application"
launcher="$app/Contents/Resources/runtime/cli/bin/dsh"
[ -f "$launcher" ] || die "the Desktop image contains no dsh launcher"
version=$("$launcher" --version 2>&1) || die "the bundled dsh did not start: $version"
[ -n "$version" ] || die "the bundled dsh returned an empty version"

dest="$root/$version/DeepSeek Harness.app"
previous=$(readlink "$bindir/dsh" 2>/dev/null || true)
if [ ! -x "$dest/Contents/Resources/runtime/cli/bin/dsh" ]; then
  mkdir -p "$root/$version"
  echo "Installing dsh $version (the complete Desktop app is retained)"
  ditto "$app" "$dest" || die "could not copy the Desktop app"
fi
mkdir -p "$bindir"
if [ -e "$bindir/dsh" ] && [ ! -L "$bindir/dsh" ]; then
  backup="$bindir/dsh.bak-$(date +%Y%m%d%H%M%S)"
  mv "$bindir/dsh" "$backup"
  echo "Moved the existing $bindir/dsh to $backup"
fi
ln -sfn "$dest/Contents/Resources/runtime/cli/bin/dsh" "$bindir/dsh"

# Keep the currently running app and the newly selected one. A session can
# still have helper processes whose executable lives in the old application.
keep=
case "$previous" in "$root"/*) keep=${previous#"$root"/} && keep=${keep%%/*} ;; esac
for dir in "$root"/*/; do
  [ -d "$dir" ] || continue
  name=$(basename "$dir")
  [ "$name" = "$version" ] || [ "$name" = "$keep" ] || rm -rf "$dir"
done

installed=$("$bindir/dsh" --version 2>&1) || die "$bindir/dsh does not start: $installed"
echo "dsh $installed installed: $bindir/dsh -> $dest/Contents/Resources/runtime/cli/bin/dsh"
