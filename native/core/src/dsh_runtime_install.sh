#!/usr/bin/env bash
# MultiCC installer for DeepSeek Harness (dsh) from the official PyPI runtime wheel.
#
# `npm install -g @deepseek-ai/dsh` needs a system Node.js inside dsh's engines
# range (0.3.0: ^24.22.3 || >=26.13.1). Outside it npm drops the `latest` tag,
# finds no non-prerelease to fall back to (dsh only publishes prereleases) and
# fails with ETARGET. DeepSeek also publishes `deepseek-harness-runtime-bin`, a
# wheel carrying dsh as one self-contained native executable plus its ripgrep
# and PTY helpers. This script installs that executable directly: Node.js,
# Homebrew, Python and pip are not involved.
#
#   ~/.local/share/dsh-runtime/<version>/   unpacked runtime (current + previous kept)
#   ~/.local/bin/dsh                        symlink; MultiCC resolves it before PATH
#
# Channel: the highest rc or final release. Alpha, beta and dev builds are the
# preview channel (npm's `alpha` tag) and are skipped. `pypi_release::latest`
# applies the same rule to the version check; keep the two in step.
#
# Env: DSH_RUNTIME_VERSION pins a release (0.3.0rc2 or 0.3.0-rc.2),
#      DSH_RUNTIME_INDEX overrides the simple index (default https://pypi.org/simple),
#      DSH_RUNTIME_ROOT overrides the install root.
set -euo pipefail

pkg=deepseek-harness-runtime-bin
dist=deepseek_harness_runtime_bin
index=${DSH_RUNTIME_INDEX:-https://pypi.org/simple}
index=${index%/}
root=${DSH_RUNTIME_ROOT:-$HOME/.local/share/dsh-runtime}
bindir=$HOME/.local/bin

die() {
  printf 'dsh-runtime: %s\n' "$*" >&2
  exit 1
}
need() {
  command -v "$1" >/dev/null 2>&1 || die "$1 is required but not installed"
}
for tool in curl unzip uname awk sed grep mktemp readlink; do need "$tool"; done
if command -v shasum >/dev/null 2>&1; then
  sha256() { shasum -a 256 "$1" | awk '{print $1}'; }
elif command -v sha256sum >/dev/null 2>&1; then
  sha256() { sha256sum "$1" | awk '{print $1}'; }
else
  die "shasum or sha256sum is required but not installed"
fi

case "$(uname -s)/$(uname -m)" in
  Darwin/arm64) tag='macosx_[0-9]+_[0-9]+_arm64' ;;
  Darwin/x86_64) tag='macosx_[0-9]+_[0-9]+_x86_64' ;;
  Linux/x86_64) tag='manylinux_[0-9]+_[0-9]+_x86_64' ;;
  Linux/aarch64 | Linux/arm64) tag='manylinux_[0-9]+_[0-9]+_aarch64' ;;
  *) die "no dsh runtime wheel is published for $(uname -s)/$(uname -m)" ;;
esac

# Accept the semver spelling `dsh --version` prints as well as PEP 440.
want=$(printf '%s' "${DSH_RUNTIME_VERSION:-}" | sed -E \
  's/^v//; s/-rc\.?([0-9]+)$/rc\1/; s/-alpha\.?([0-9]+)$/a\1/; s/-beta\.?([0-9]+)$/b\1/')

page=$(curl -fsSL --retry 2 --connect-timeout 20 "$index/$pkg/") ||
  die "Failed to download the package index $index/$pkg/"

# One `<a>` per file: href="<url>#sha256=<hex>", yanked files carry data-yanked.
pick=$(printf '%s\n' "$page" | grep -o '<a [^>]*>' | awk -v dist="$dist" -v tag="$tag" -v want="$want" '
  /data-yanked/ { next }
  {
    if (!match($0, /href="[^"]*"/)) next
    href = substr($0, RSTART + 6, RLENGTH - 7)
    hash = href; if (!sub(/^[^#]*#sha256=/, "", hash)) next
    url = href; sub(/#.*/, "", url)
    file = url; sub(/.*\//, "", file)
    if (file !~ ("^" dist "-[^-]+-[^-]+-[^-]+-" tag "\\.whl$")) next
    if (hash !~ /^[0-9a-f]+$/ || length(hash) != 64) next
    split(file, part, "-"); v = part[2]
    if (want != "") {
      if (v == want) { print v, url, hash, file; found = 1; exit }
      next
    }
    if (v ~ /(a|b|dev)[0-9]/) next
    rel = v; pre = 999999
    if (match(v, /rc[0-9]+$/)) { pre = substr(v, RSTART + 2) + 0; rel = substr(v, 1, RSTART - 1) }
    if (rel !~ /^[0-9]+(\.[0-9]+)*$/) next
    n = split(rel, num, ".")
    key = sprintf("%09d.%09d.%09d.%09d", num[1], (n >= 2 ? num[2] : 0), (n >= 3 ? num[3] : 0), pre)
    if (best == "" || key > best) { best = key; line = v " " url " " hash " " file }
  }
  END { if (!found && line != "") print line }')
[ -n "$pick" ] || die "no $pkg wheel for $(uname -s)/$(uname -m) on $index${want:+ matching $want}"
read -r version url hash file <<<"$pick"
semver=$(printf '%s' "$version" | sed -E \
  's/rc([0-9]+)$/-rc.\1/; s/a([0-9]+)$/-alpha.\1/; s/b([0-9]+)$/-beta.\1/; s/\.dev([0-9]+)$/-dev.\1/')
case "$url" in
  http://* | https://*) ;;
  /*) url="$(printf '%s' "$index" | sed -E 's|^([A-Za-z]+://[^/]+).*|\1|')$url" ;;
  *) url="$index/$pkg/$url" ;; # curl folds the ../ segments mirrors emit
esac

case "$file" in
  *macosx_*)
    min=$(printf '%s' "$file" | sed -E 's/.*macosx_([0-9]+)_.*/\1/')
    have=$(sw_vers -productVersion 2>/dev/null || true)
    if [ -n "$have" ] && [ "${have%%.*}" -lt "$min" ]; then
      die "dsh $semver needs macOS $min or later; this Mac runs $have"
    fi
    ;;
esac

# The runtime executable is the wheel's deepseek-harness-sdk-runtime-<os>-<arch>;
# its -rg and -spawn-helper companions must stay beside it.
runtime_exe() {
  local f
  for f in "$1"/deepseek-harness-sdk-runtime-*; do
    case "$f" in *-rg | *-spawn-helper) continue ;; esac
    if [ -f "$f" ] && [ -x "$f" ]; then
      printf '%s\n' "$f"
      return 0
    fi
  done
  return 1
}

dest=$root/$version
previous=$(readlink "$bindir/dsh" 2>/dev/null || true)
exe=$(runtime_exe "$dest" || true)
if [ -n "$exe" ] && "$exe" --version >/dev/null 2>&1; then
  echo "dsh $semver is already unpacked at $dest"
else
  mkdir -p "$root"
  work=$(mktemp -d "$root/.download.XXXXXX")
  trap 'rm -rf "$work"' EXIT
  echo "Downloading $file"
  curl -fsSL --retry 2 --connect-timeout 20 -o "$work/runtime.whl" "$url" ||
    die "Failed to download $url"
  sum=$(sha256 "$work/runtime.whl")
  [ "$sum" = "$hash" ] || die "sha256 mismatch for $file: got $sum, the index lists $hash"
  unzip -q "$work/runtime.whl" 'deepseek_harness_runtime/runtime/*' -d "$work/x" ||
    die "unzip could not extract $file"
  stage=$work/x/deepseek_harness_runtime/runtime
  chmod +x "$stage"/deepseek-harness-sdk-runtime-* 2>/dev/null || true
  exe=$(runtime_exe "$stage") || die "$file carries no dsh runtime executable"
  out=$("$exe" --version 2>&1) || die "the downloaded runtime does not start: $out"
  echo "Unpacked runtime reports $out"
  rm -rf "$dest"
  mv "$stage" "$dest"
  exe=$dest/${exe##*/}
fi

mkdir -p "$bindir"
if [ -e "$bindir/dsh" ] && [ ! -L "$bindir/dsh" ]; then
  backup=$bindir/dsh.bak-$(date +%Y%m%d%H%M%S)
  mv "$bindir/dsh" "$backup"
  echo "Moved the existing $bindir/dsh to $backup"
fi
ln -sfn "$exe" "$bindir/dsh"

# Keep the release just replaced: a running session may still spawn its helpers.
keep=
case "$previous" in "$root"/*) keep=${previous#"$root"/} && keep=${keep%%/*} ;; esac
for dir in "$root"/*/; do
  [ -d "$dir" ] || continue
  name=$(basename "$dir")
  [ "$name" = "$version" ] || [ "$name" = "$keep" ] || rm -rf "$dir"
done

ver=$("$bindir/dsh" --version 2>&1) || die "$bindir/dsh does not start: $ver"
echo "dsh $ver installed: $bindir/dsh -> $exe"
first=$(command -v dsh 2>/dev/null || true)
if [ -n "$first" ] && [ "$first" != "$bindir/dsh" ]; then
  echo "Note: $first comes before $bindir on this PATH. MultiCC runs $bindir/dsh;" \
    "remove the old copy (e.g. npm uninstall -g @deepseek-ai/dsh) if terminals should use it too."
fi
