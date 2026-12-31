#!/bin/sh
# Compile MultiCCAgent.swift (+ H264, remote input, permissions) into one
# (optionally universal) binary.
#
#   build.sh OUT [ARCH...]      ARCH = arm64 | x86_64 (default: this Mac's)
#
# Used by install-agent.sh (host arch, on the user's Mac) and by the release
# build (arm64 + x86_64, so the package ships a binary and users need no
# Xcode command line tools).
#
# Deployment target macOS 11 (Big Sur) is the floor; newer systems get newer
# code paths chosen at run time (see "Platform tiers" in the source). Newer
# frameworks are weak-linked so the one binary still launches on 11, and only
# when this SDK has them (an older SDK compiles those blocks out).
set -eu

HERE="$(cd "$(dirname "$0")" && pwd)"
SRC="$HERE/MultiCCAgent.swift"
SRC_H264="$HERE/MultiCCAgentH264.swift"
SRC_REMOTE="$HERE/MultiCCAgentRemoteInput.swift"
SRC_PERMISSIONS="$HERE/AgentPermissions.swift"
SRC_OVERLAY="$HERE/MultiCCAgentOverlay.swift"
SRC_POLICY="$HERE/MultiCCAgentPolicy.swift"
SRC_FAST="$HERE/MultiCCAgentFast.swift"
SRC_VISION="$HERE/MultiCCAgentVision.swift"
BRIDGE="$HERE/LidBrightnessBridge.m"
VDisplay_BRIDGE="$HERE/VirtualDisplayBridge.m"
HEADER="$HERE/LidBrightnessBridge.h"
OUT="${1:?usage: build.sh OUT [ARCH...]}"
shift
[ $# -gt 0 ] || set -- "$(uname -m)"

# `xcrun` on a Mac without the command line tools opens the "install developer
# tools" dialog instead of failing; ask xcode-select first.
xcode-select -p >/dev/null 2>&1 || { echo "build.sh: Xcode command line tools not installed" >&2; exit 3; }

SDK="$(xcrun --show-sdk-path 2>/dev/null || true)"
WEAK=""
for fw in ScreenCaptureKit; do
  [ -d "$SDK/System/Library/Frameworks/$fw.framework" ] && WEAK="$WEAK -Xlinker -weak_framework -Xlinker $fw"
done

WORK="$(mktemp -d "${TMPDIR:-/tmp}/multicc-agent-build.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT
# With more than one source file swiftc only accepts top-level code in a file
# named main.swift; compile a copy under that name.
cp "$SRC" "$WORK/main.swift"
SLICES=""
build_slice() {
  slice_arch="$1"
  xcrun clang -O2 -fobjc-arc -target "$slice_arch-apple-macos11.0" -c "$BRIDGE" -o "$WORK/$slice_arch-bridge.o"
  xcrun clang -O2 -fobjc-arc -target "$slice_arch-apple-macos11.0" -c "$VDisplay_BRIDGE" -o "$WORK/$slice_arch-vdisplay.o"
  # shellcheck disable=SC2086
  xcrun swiftc -O -target "$slice_arch-apple-macos11.0" -import-objc-header "$HEADER" $WEAK \
    -o "$WORK/$slice_arch" "$WORK/main.swift" "$SRC_H264" "$SRC_REMOTE" "$SRC_PERMISSIONS" "$SRC_OVERLAY" "$SRC_POLICY" "$SRC_FAST" "$SRC_VISION" \
    "$WORK/$slice_arch-bridge.o" "$WORK/$slice_arch-vdisplay.o"
}
PIDS=""
for arch in "$@"; do
  case "$arch" in arm64|x86_64) ;; *) echo "build.sh: unsupported arch $arch" >&2; exit 2 ;; esac
  SLICES="$SLICES $WORK/$arch"
  if [ $# -gt 1 ]; then
    build_slice "$arch" &
    PIDS="$PIDS $!"
  else
    build_slice "$arch"
  fi
done
if [ -n "$PIDS" ]; then
  FAILED=0
  for pid in $PIDS; do
    wait "$pid" || FAILED=1
  done
  [ "$FAILED" -eq 0 ] || exit 1
fi
# shellcheck disable=SC2086
if [ $# -eq 1 ]; then cp "$WORK/$1" "$OUT"; else lipo -create $SLICES -output "$OUT"; fi
chmod 0755 "$OUT"
