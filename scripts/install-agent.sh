#!/bin/sh
# Install or remove com.multicc.agent, the per-user desktop agent (see
# scripts/macos-agent/MultiCCAgent.swift). It is a LaunchAgent in the
# user's own GUI session, exactly where clicks and screen capture must run.
# Only copying the signed bundle into /Applications may need administrator
# approval; the Agent and its LaunchAgent always run as the logged-in user.
#
#   install-agent.sh install [--chrome-launch /path/launch.sh]
#   install-agent.sh uninstall
#   install-agent.sh status
#
# MultiCC runs "install" via its Rust gateway (native/gateway/src/app/host_system.rs
# & host_ops_routes/agent_install.rs) whenever the agent is missing or its source
# changed, so installing or updating MultiCC installs or updates the agent.
# "uninstall" turns that off (marker file auto-install-disabled); a manual
# "install" turns it back on.
#
# Release packages may carry a complete Developer ID signed Agent.app. Verify
# its publisher and source stamp, then install it without changing its sealed
# contents. Source checkouts instead compile/sign locally as described below.
#
# Layout:
#   /Applications/MultiCC Agent.app        the ONE program that holds the
#                                          Accessibility + Screen Recording grants
#   ~/Library/LaunchAgents/com.multicc.agent.plist
#   ~/.multicc/agent/                      0700: agent.sock, config.json, agent.log
#   ~/.multicc/bin/multicc-agent           client symlink for scripts and skills
#
# macOS stores each grant together with the program's designated requirement.
# Ad-hoc signed, that requirement is the exact code hash: every rebuild revokes
# the grants, and flipping the switch off/on in System Settings does NOT help
# (the stored hash stays stale; the entry must be removed and re-added). So:
#   - sign with a real certificate when the keychain has one (Developer ID
#     Application, then Apple Development, or MULTICC_AGENT_SIGN_IDENTITY);
#     the requirement is then "this identifier + this team" and survives
#     rebuilds. MULTICC_AGENT_SIGN_IDENTITY=- forces ad-hoc.
#   - rebuild ONLY when the Swift source changes (tracked by a stamp), and
#     re-sign without rebuilding when only the chosen identity changed.
#   - keep using the installed real signing identity, even if another identity
#     is now preferred. If it is unavailable (e.g. a wrong system clock), exit
#     75 and keep the Agent instead of silently invalidating its grants.
#     MULTICC_AGENT_SIGN_IDENTITY explicitly overrides this protection.
#
# Every install writes ~/.multicc/agent/install.json (build, source hash, and
# which MultiCC copy installed it). Several copies on one Mac share this Agent;
# native/gateway/src/app/host_system.rs uses the record so that none of them
# replaces a newer build or another copy's same-build Agent.
set -eu

LABEL=com.multicc.agent
HERE="$(cd "$(dirname "$0")" && pwd)"
SRC="$HERE/macos-agent/MultiCCAgent.swift"
PREBUILT="${MULTICC_AGENT_PREBUILT:-$HERE/macos-agent/prebuilt}"
PREBUILT_APP="$PREBUILT/MultiCC Agent.app"
RELEASE_REQUIREMENT='=identifier "com.multicc.agent" and anchor apple generic and certificate 1[field.1.2.840.113635.100.6.2.6] exists and certificate leaf[field.1.2.840.113635.100.6.1.13] exists and certificate leaf[subject.OU] = "ZLU7927WFP"'
APP="${MULTICC_AGENT_APP:-/Applications/MultiCC Agent.app}"
LEGACY_APP="${MULTICC_AGENT_LEGACY_APP:-$HOME/Applications/MultiCC Agent.app}"
# A custom installation is isolated unless its legacy path is explicit too.
MIGRATE_LEGACY=""
if [ -z "${MULTICC_AGENT_APP:-}" ] || [ -n "${MULTICC_AGENT_LEGACY_APP:-}" ]; then MIGRATE_LEGACY=1; fi
BIN="$APP/Contents/MacOS/MultiCCAgent"
PLIST="${MULTICC_AGENT_PLIST:-$HOME/Library/LaunchAgents/$LABEL.plist}"
DIR="${MULTICC_AGENT_DIR:-$HOME/.multicc/agent}"
LINK="${MULTICC_AGENT_LINK:-$HOME/.multicc/bin/multicc-agent}"
NO_LAUNCHCTL="${MULTICC_AGENT_NO_LAUNCHCTL:-}"
DOMAIN="gui/$(id -u)"

die() { echo "multicc-agent: $1" >&2; exit 1; }
lc() { [ -n "$NO_LAUNCHCTL" ] || launchctl "$@"; }

case "${1:-}" in
  uninstall)
    if ! rm -rf "$APP" 2>/dev/null; then
      [ -z "$NO_LAUNCHCTL" ] || die "cannot remove $APP"
      /usr/bin/osascript - "$APP" <<'APPLESCRIPT' \
        || die "removal from Applications was not authorized"
on run argv
  do shell script "/bin/rm -rf " & quoted form of (item 1 of argv) with prompt "MultiCC 需要从全局「应用程序」目录移除桌面助手。" with administrator privileges
end run
APPLESCRIPT
    fi
    lc bootout "$DOMAIN/$LABEL" >/dev/null 2>&1 || true
    rm -f "$PLIST" "$LINK" "$DIR/agent.sock" "$DIR/install.json"
    # config.json and agent.log stay: they hold the user's choices and history.
    # The marker stops MultiCC from reinstalling it at the next start.
    mkdir -p "$DIR" && : > "$DIR/auto-install-disabled"
    echo "multicc-agent: removed $LABEL (grants in System Settings can be deleted by hand)"
    exit 0
    ;;
  status)
    lc print "$DOMAIN/$LABEL" 2>/dev/null | grep -E '^\s*(state|pid|last exit code)' || echo "not loaded"
    [ -x "$BIN" ] && "$BIN" status || true
    exit 0
    ;;
  install) shift ;;
  *) die "usage: $0 install [--chrome-launch PATH] | uninstall | status" ;;
esac

CHROME_LAUNCH=""
while [ $# -gt 0 ]; do
  case "$1" in
    --chrome-launch) CHROME_LAUNCH="${2:-}"; shift 2 ;;
    *) die "unknown option: $1" ;;
  esac
done

# Build/sign as the user in a private staging directory. Never run this
# installer as root: launchctl, sockets and configuration belong to that user.
TARGET_APP="$APP"
WORK="$(mktemp -d "${TMPDIR:-/tmp}/multicc-agent-install.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT
APP="$WORK/MultiCC Agent.app"
if [ -d "$TARGET_APP" ]; then
  /usr/bin/ditto "$TARGET_APP" "$APP"
elif [ -n "$MIGRATE_LEGACY" ] && [ -d "$LEGACY_APP" ] && [ ! -L "$LEGACY_APP" ] \
  && [ "$(/usr/libexec/PlistBuddy -c 'Print :CFBundleIdentifier' "$LEGACY_APP/Contents/Info.plist" 2>/dev/null || true)" = "$LABEL" ]; then
  # Reuse the signed bundle so a path-only migration does not rebuild or re-sign.
  /usr/bin/ditto "$LEGACY_APP" "$APP"
fi
BIN="$APP/Contents/MacOS/MultiCCAgent"

# Prints the SHA-1 of the identity to sign with, or "-" for ad-hoc.
signing_identity() {
  if [ -n "${MULTICC_AGENT_SIGN_IDENTITY:-}" ]; then echo "$MULTICC_AGENT_SIGN_IDENTITY"; return; fi
  ids="$(security find-identity -v -p codesigning 2>/dev/null || true)"
  if [ -n "$INSTALLED_SIGNER" ] && [ "$INSTALLED_SIGNER" != - ]; then
    if printf '%s\n' "$ids" | awk -v signer="$INSTALLED_SIGNER" '$2 == signer || index($0, "\"" signer "\"") { found = 1 } END { exit !found }'; then
      echo "$INSTALLED_SIGNER"
      return
    fi
    echo "multicc-agent: installed signing identity $INSTALLED_SIGNER is not usable right now; keeping the installed Agent and its grants. Set MULTICC_AGENT_SIGN_IDENTITY explicitly to change it." >&2
    return 75
  fi
  for kind in "Developer ID Application" "Apple Development"; do
    hash="$(printf '%s\n' "$ids" | awk -v k="\"$kind:" 'index($0, k) { print $2; exit }')"
    [ -n "$hash" ] && { echo "$hash"; return; }
  done
  echo -
}

[ -f "$SRC" ] || die "missing $SRC"
SUM="$(cat "$SRC" "$HERE/macos-agent/LidBrightnessBridge.h" "$HERE/macos-agent/LidBrightnessBridge.m" "$HERE/macos-agent/MultiCCAgentH264.swift" "$HERE/macos-agent/AgentPermissions.swift" "$HERE/macos-agent/MultiCCAgentRemoteInput.swift" "$HERE/macos-agent/MultiCCAgentVision.swift" | /usr/bin/openssl dgst -sha256 | awk '{print $NF}')"
# shasum uses Perl, which can fail in a broken LC_CTYPE environment while a
# shell pipeline still exits successfully. Never install with an empty stamp.
[ "${#SUM}" -eq 64 ] || die "could not hash Agent sources"
case "$SUM" in *[!0-9a-f]*) die "invalid Agent source hash" ;; esac
STAMP="$APP/Contents/Resources/source.sha256"
SIGNER_STAMP="$APP/Contents/Resources/signer"
INSTALLED_SIGNER="$(cat "$SIGNER_STAMP" 2>/dev/null || true)"
BUILD="$(sed -n 's/.*"build"[[:space:]]*:[[:space:]]*\([0-9][0-9]*\).*/\1/p' "$HERE/macos-agent/agent-build.json" 2>/dev/null | head -n 1)"
[ -n "$BUILD" ] || BUILD=0
RELEASE_APP=""
if [ -e "$PREBUILT/release-signature-required" ] && [ ! -e "$PREBUILT_APP" ] && [ -z "${MULTICC_AGENT_SIGN_IDENTITY:-}" ]; then
  die "this package requires a pre-signed Agent, but the bundle is missing"
fi
if [ -e "$PREBUILT_APP" ] && [ -z "${MULTICC_AGENT_SIGN_IDENTITY:-}" ]; then
  [ -d "$PREBUILT_APP" ] && [ ! -L "$PREBUILT_APP" ] || die "invalid pre-signed Agent bundle"
  codesign --verify --strict -R "$RELEASE_REQUIREMENT" "$PREBUILT_APP" 2>/dev/null \
    || die "pre-signed Agent failed publisher or integrity verification"
  [ "$(/usr/libexec/PlistBuddy -c 'Print :CFBundleIdentifier' "$PREBUILT_APP/Contents/Info.plist" 2>/dev/null || true)" = "$LABEL" ] \
    || die "pre-signed Agent has the wrong bundle identifier"
  [ "$(cat "$PREBUILT_APP/Contents/Resources/source.sha256" 2>/dev/null || true)" = "$SUM" ] \
    || die "pre-signed Agent source does not match this package"
  [ -x "$PREBUILT_APP/Contents/MacOS/MultiCCAgent" ] || die "pre-signed Agent is not executable"
  SIGNER="$(cat "$PREBUILT_APP/Contents/Resources/signer" 2>/dev/null || true)"
  [ -n "$SIGNER" ] && [ "$SIGNER" != - ] || die "pre-signed Agent has no signer stamp"
  rm -rf "$APP"
  /usr/bin/ditto "$PREBUILT_APP" "$APP"
  codesign --verify --strict -R "$RELEASE_REQUIREMENT" "$APP" 2>/dev/null \
    || die "staged pre-signed Agent failed verification"
  [ "$(cat "$APP/Contents/Resources/source.sha256" 2>/dev/null || true)" = "$SUM" ] \
    || die "staged pre-signed Agent source does not match this package"
  [ "$(/usr/libexec/PlistBuddy -c 'Print :CFBundleIdentifier' "$APP/Contents/Info.plist" 2>/dev/null || true)" = "$LABEL" ] \
    || die "staged pre-signed Agent has the wrong bundle identifier"
  RELEASE_APP=1
  echo "multicc-agent: using verified pre-signed Agent"
else
SIGNER="$(signing_identity)" || exit $?
REBUILT=""
RESOURCES_CHANGED=""
if [ -x "$BIN" ] && [ "$(cat "$STAMP" 2>/dev/null)" = "$SUM" ]; then
  echo "multicc-agent: binary up to date"
else
  REBUILT=1
  mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
  TMP="$(mktemp "$APP/Contents/MacOS/.build.XXXXXX")"
  # A prebuilt binary is usable whenever it matches this source — `-x` would
  # send a package whose mode bits got dropped in transit down the build path,
  # which then fails on a Mac without the command line tools.
  PREBIN="$PREBUILT/MultiCCAgent"
  if [ -f "$PREBIN" ] && [ "$(cat "$PREBUILT/source.sha256" 2>/dev/null)" = "$SUM" ]; then
    cp "$PREBIN" "$TMP"
    echo "multicc-agent: using prebuilt binary"
  else
    sh "$HERE/macos-agent/build.sh" "$TMP" \
      || die "swift build failed (need Xcode command line tools: xcode-select --install)"
  fi
  # mktemp creates 0600 and cp keeps an existing destination's mode, so a plain
  # copy would leave the binary non-executable: launchd cannot start it, every
  # request fails, and the app looks "installed but never ready". The mode is
  # not part of the code signature, so it must (and may) be fixed before signing.
  chmod 0755 "$TMP"
  mv -f "$TMP" "$BIN"
  [ -x "$BIN" ] || die "$BIN is not executable"
  cat > "$APP/Contents/Info.plist" <<INFO
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleIdentifier</key><string>$LABEL</string>
  <key>CFBundleName</key><string>MultiCC Agent</string>
  <key>CFBundleExecutable</key><string>MultiCCAgent</string>
  <key>CFBundleIconFile</key><string>AgentIcon.icns</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>1</string>
  <key>LSUIElement</key><true/>
  <key>LSMinimumSystemVersion</key><string>11.0</string>
</dict>
</plist>
INFO
  printf '%s\n' "$SUM" > "$STAMP"
fi

# Repair old bundles even when the executable is current. Never rebuild Swift
# just to update artwork, and never modify sealed resources on a no-op install.
ICON="$HERE/macos-agent/AgentIcon.icns"
[ -f "$ICON" ] || die "missing $ICON"
if ! cmp -s "$ICON" "$APP/Contents/Resources/AgentIcon.icns"; then
  cp "$ICON" "$APP/Contents/Resources/AgentIcon.icns"
  RESOURCES_CHANGED=1
fi
if [ "$(/usr/libexec/PlistBuddy -c 'Print :CFBundleIconFile' "$APP/Contents/Info.plist" 2>/dev/null || true)" != AgentIcon.icns ]; then
  /usr/libexec/PlistBuddy -c 'Delete :CFBundleIconFile' "$APP/Contents/Info.plist" 2>/dev/null || true
  /usr/libexec/PlistBuddy -c 'Add :CFBundleIconFile string AgentIcon.icns' "$APP/Contents/Info.plist"
  RESOURCES_CHANGED=1
fi

if [ -n "$REBUILT" ] || [ -n "$RESOURCES_CHANGED" ] || [ "$(cat "$SIGNER_STAMP" 2>/dev/null)" != "$SIGNER" ]; then
  OLD_SIGNER="$(cat "$SIGNER_STAMP" 2>/dev/null || true)"
  # Installs from before the signer stamp existed were always ad-hoc.
  if [ -z "$OLD_SIGNER" ] && [ -z "$REBUILT" ]; then OLD_SIGNER=-; fi
  # Both stamps live in Resources, which the signature seals: write, then sign.
  printf '%s\n' "$SIGNER" > "$SIGNER_STAMP"
  if ! codesign --force --sign "$SIGNER" --identifier "$LABEL" --timestamp=none "$APP" >/dev/null 2>&1; then
    rm -f "$SIGNER_STAMP"
    die "codesign failed (identity $SIGNER)"
  fi
  codesign --verify --strict "$APP" 2>/dev/null || die "signature does not verify"
  if [ "$SIGNER" = - ]; then
    if [ -f "$PLIST" ]; then
      echo "multicc-agent: ad-hoc signed — grants are tied to this exact build; remove and re-add MultiCC Agent in System Settings"
    fi
  elif [ -n "$OLD_SIGNER" ] && [ "$OLD_SIGNER" != "$SIGNER" ]; then
    echo "multicc-agent: signing identity changed — remove and re-add MultiCC Agent in System Settings once; later rebuilds keep the grants"
  fi
fi
fi
echo "multicc-agent: requirement $(codesign -dr - "$APP" 2>/dev/null | sed -n 's/^#* *designated => //p')"

# Only this fixed file-copy operation can elevate. Cancellation leaves the old
# LaunchAgent and client link intact; there is no silent per-user fallback.
[ ! -L "$TARGET_APP" ] || die "refusing to replace an App symlink: $TARGET_APP"
if [ ! -d "$TARGET_APP" ] || ! /usr/bin/diff -qr "$APP" "$TARGET_APP" >/dev/null 2>&1; then
  codesign --verify --strict "$APP" 2>/dev/null || die "staged signature does not verify"
  if [ -n "$RELEASE_APP" ]; then
    # ditto merges directories: old sealed files would remain in the new App.
    # Stage alongside the destination, verify, then swap with a rollback copy.
    REPLACE_SCRIPT="$WORK/replace-app.sh"
    cat > "$REPLACE_SCRIPT" <<'REPLACE'
#!/bin/sh
set -eu
source_app="$1"
target_app="$2"
requirement="$3"
expected_source="$4"
parent="$(dirname "$target_app")"
work="$(mktemp -d "$parent/.multicc-agent-replace.XXXXXX")"
old_moved=""
new_moved=""
cleanup() {
  if [ -n "$new_moved" ]; then rm -rf "$target_app"; fi
  if [ -n "$old_moved" ]; then
    /bin/mv "$work/previous.app" "$target_app" || { echo "multicc-agent: restore previous Agent from $work/previous.app" >&2; return; }
  fi
  rm -rf "$work"
}
trap cleanup EXIT
trap 'exit 1' HUP INT TERM
[ ! -L "$target_app" ] || exit 1
/usr/bin/ditto "$source_app" "$work/new.app"
codesign --verify --strict -R "$requirement" "$work/new.app" >/dev/null 2>&1
[ "$(cat "$work/new.app/Contents/Resources/source.sha256" 2>/dev/null || true)" = "$expected_source" ]
if [ -e "$target_app" ]; then
  /bin/mv "$target_app" "$work/previous.app"
  old_moved=1
fi
/bin/mv "$work/new.app" "$target_app"
new_moved=1
codesign --verify --strict -R "$requirement" "$target_app" >/dev/null 2>&1
old_moved=""
new_moved=""
REPLACE
    if [ -w "$(dirname "$TARGET_APP")" ]; then
      /bin/sh "$REPLACE_SCRIPT" "$APP" "$TARGET_APP" "$RELEASE_REQUIREMENT" "$SUM" \
        || die "cannot safely replace $TARGET_APP; previous Agent preserved"
    else
      [ -z "$NO_LAUNCHCTL" ] || die "cannot replace $TARGET_APP"
      /usr/bin/osascript - "$APP" "$TARGET_APP" "$RELEASE_REQUIREMENT" "$SUM" <<'APPLESCRIPT' \
        || die "installation in Applications was not authorized; the previous Agent remains configured"
on run argv
  -- This program is literal, not a user-writable temporary script. All four
  -- arguments are shell-quoted; verify the copied bundle again after elevation.
  set copyCommand to "set -eu
source_app=" & quoted form of (item 1 of argv) & "
target_app=" & quoted form of (item 2 of argv) & "
requirement=" & quoted form of (item 3 of argv) & "
expected_source=" & quoted form of (item 4 of argv) & "
parent=\"$(/usr/bin/dirname \"$target_app\")\"
work=\"$(/usr/bin/mktemp -d \"$parent/.multicc-agent-replace.XXXXXX\")\"
old_moved=
new_moved=
cleanup() {
  if [ -n \"$new_moved\" ]; then /bin/rm -rf \"$target_app\"; fi
  if [ -n \"$old_moved\" ]; then
    /bin/mv \"$work/previous.app\" \"$target_app\" || { echo \"multicc-agent: restore previous Agent from $work/previous.app\" >&2; return; }
  fi
  /bin/rm -rf \"$work\"
}
trap cleanup EXIT
trap 'exit 1' HUP INT TERM
[ ! -L \"$target_app\" ] || exit 1
/usr/bin/ditto \"$source_app\" \"$work/new.app\"
/usr/bin/codesign --verify --strict -R \"$requirement\" \"$work/new.app\" >/dev/null 2>&1
[ \"$(/bin/cat \"$work/new.app/Contents/Resources/source.sha256\" 2>/dev/null || true)\" = \"$expected_source\" ]
if [ -e \"$target_app\" ]; then
  /bin/mv \"$target_app\" \"$work/previous.app\"
  old_moved=1
fi
/bin/mv \"$work/new.app\" \"$target_app\"
new_moved=1
/usr/bin/codesign --verify --strict -R \"$requirement\" \"$target_app\" >/dev/null 2>&1
old_moved=
new_moved="
  do shell script "/bin/sh -c " & quoted form of copyCommand with prompt "MultiCC 需要将桌面助手安装到全局「应用程序」目录。" with administrator privileges
end run
APPLESCRIPT
    fi
  elif ! /usr/bin/ditto "$APP" "$TARGET_APP" 2>/dev/null; then
    [ -z "$NO_LAUNCHCTL" ] || die "cannot write $TARGET_APP"
    /usr/bin/osascript - "$APP" "$TARGET_APP" <<'APPLESCRIPT' \
      || die "installation in Applications was not authorized; the previous Agent remains configured"
on run argv
  set copyCommand to "/usr/bin/ditto " & quoted form of (item 1 of argv) & " " & quoted form of (item 2 of argv)
  do shell script copyCommand with prompt "MultiCC 需要将桌面助手安装到全局「应用程序」目录。" with administrator privileges
end run
APPLESCRIPT
  fi
fi
APP="$TARGET_APP"
BIN="$APP/Contents/MacOS/MultiCCAgent"
if [ -n "$RELEASE_APP" ]; then
  codesign --verify --strict -R "$RELEASE_REQUIREMENT" "$APP" 2>/dev/null || die "installed signature does not verify"
else
  codesign --verify --strict "$APP" 2>/dev/null || die "installed signature does not verify"
fi

# Register the finished, signed bundle so System Settings can resolve its
# display name and icon. This registers an app, never grants TCC permissions.
if [ -z "$NO_LAUNCHCTL" ]; then
  /System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister -f "$APP" >/dev/null 2>&1 || true
fi

mkdir -p "$DIR" "$(dirname "$LINK")" "$(dirname "$PLIST")"
chmod 0700 "$DIR"
rm -f "$DIR/auto-install-disabled"
ln -sf "$BIN" "$LINK"

# Config is written once and then belongs to the user; --chrome-launch updates
# only the launch path and turns the watchdog on.
if [ -n "$CHROME_LAUNCH" ]; then
  [ -f "$CHROME_LAUNCH" ] || die "no such launch script: $CHROME_LAUNCH"
  /usr/bin/python3 - "$DIR/config.json" "$CHROME_LAUNCH" <<'PY'
import json, os, sys
path, launch = sys.argv[1], sys.argv[2]
cfg = json.load(open(path)) if os.path.exists(path) else {}
ch = cfg.setdefault("chrome", {})
ch.update({"enabled": True, "launch": launch})
ch.setdefault("port", 9222)
json.dump(cfg, open(path, "w"), indent=2, ensure_ascii=False)
PY
elif [ ! -f "$DIR/config.json" ]; then
  printf '{\n  "chrome": { "enabled": false, "port": 9222, "launch": "" }\n}\n' > "$DIR/config.json"
fi

cat > "$PLIST" <<PLIST_EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>$LABEL</string>
  <key>ProgramArguments</key>
  <array><string>$BIN</string><string>serve</string></array>
  <key>AssociatedBundleIdentifiers</key><array><string>$LABEL</string></array>
  <key>LimitLoadToSessionType</key><array><string>Aqua</string></array>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><true/>
  <key>ThrottleInterval</key><integer>10</integer>
  <key>ProcessType</key><string>Interactive</string>
  <!-- Chrome started by the launch script must outlive an agent restart. -->
  <key>AbandonProcessGroup</key><true/>
  <key>StandardErrorPath</key><string>$DIR/agent.log</string>
  <key>StandardOutPath</key><string>$DIR/agent.log</string>
</dict>
</plist>
PLIST_EOF
plutil -lint "$PLIST" >/dev/null || die "generated plist failed validation"

lc bootout "$DOMAIN/$LABEL" >/dev/null 2>&1 || true
# bootout returns before the old job is fully gone; bootstrap then fails with
# "5: Input/output error". Give it a few seconds.
n=0
until lc bootstrap "$DOMAIN" "$PLIST" 2>/dev/null; do
  n=$((n + 1))
  [ "$n" -lt 10 ] || die "launchctl bootstrap failed"
  sleep 0.5
done
# Retire only our recognized user-level bundle, after the global job started.
# Keep a recoverable copy alongside the existing per-user configuration.
if [ -n "$MIGRATE_LEGACY" ] && [ "$LEGACY_APP" != "$APP" ] && ! [ "$LEGACY_APP" -ef "$APP" ] && [ -d "$LEGACY_APP" ] && [ ! -L "$LEGACY_APP" ] \
  && [ "$(/usr/libexec/PlistBuddy -c 'Print :CFBundleIdentifier' "$LEGACY_APP/Contents/Info.plist" 2>/dev/null || true)" = "$LABEL" ]; then
  if [ -z "$NO_LAUNCHCTL" ]; then
    /System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister -u "$LEGACY_APP" >/dev/null 2>&1 || true
  fi
  BACKUP="$(mktemp -d "$DIR/legacy-app-backup.XXXXXX")"
  mv "$LEGACY_APP" "$BACKUP/MultiCC Agent.app"
  echo "multicc-agent: migrated to $APP (previous App preserved in $BACKUP)"
fi
# Retire the old standalone display watcher only after the replacement starts.
# Keep its files for recovery; no user data is deleted.
if [ -z "$NO_LAUNCHCTL" ]; then
  launchctl bootout "$DOMAIN/com.zhuanz.lid-display-guard" >/dev/null 2>&1 || true
  LEGACY_PLIST="$HOME/Library/LaunchAgents/com.zhuanz.lid-display-guard.plist"
  [ ! -f "$LEGACY_PLIST" ] || mv "$LEGACY_PLIST" "$LEGACY_PLIST.disabled"
fi
# Who installed this build. The installing copy is the tree this script lives
# in: a desktop app's bundled server, a source checkout, or a package.
ROOT="$(cd "$HERE/.." && pwd -P)"
case "$ROOT" in
  *.app/Contents/Resources/app-server) KIND=desktop ;;
  *) if [ -e "$ROOT/.git" ]; then KIND=source; else KIND=package; fi ;;
esac
VERSION="$(sed -n 's/^[[:space:]]*"version"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' "$ROOT/package.json" 2>/dev/null | head -n 1)"
json() { printf '"%s"' "$(printf '%s' "$1" | sed 's/\\/\\\\/g; s/"/\\"/g')"; }
RECORD_TMP="$(mktemp "$DIR/.install.json.XXXXXX")"
{
  printf '{\n  "build": %s,\n' "$BUILD"
  printf '  "sourceSha256": %s,\n' "$(json "$SUM")"
  printf '  "app": %s,\n' "$(json "$APP")"
  printf '  "signer": %s,\n' "$(json "$SIGNER")"
  printf '  "installerKind": %s,\n' "$(json "$KIND")"
  printf '  "installerVersion": %s,\n' "$(json "$VERSION")"
  printf '  "installerRoot": %s,\n' "$(json "$ROOT")"
  printf '  "installedAt": %s\n}\n' "$(json "$(date -u +%Y-%m-%dT%H:%M:%SZ)")"
} > "$RECORD_TMP"
mv -f "$RECORD_TMP" "$DIR/install.json"
echo "multicc-agent: installed $LABEL (build $BUILD)"
