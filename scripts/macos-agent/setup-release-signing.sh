#!/bin/bash
# CI-only: import the existing release Developer ID into an ephemeral keychain.
# The private key and password never enter the bundle or GITHUB_ENV.
set -euo pipefail

: "${RUNNER_TEMP:?RUNNER_TEMP is required}"
: "${GITHUB_ENV:?GITHUB_ENV is required}"
keychain="$RUNNER_TEMP/multicc-agent-release.keychain-db"
p12="$RUNNER_TEMP/multicc-agent-release.p12"

if [ -z "${MAC_CSC_LINK:-}" ]; then
  if [ "${MULTICC_AGENT_SIGNING_REQUIRED:-0}" = 1 ]; then
    echo '::error::MAC_CSC_LINK is required to sign the release Agent' >&2
    exit 1
  fi
  echo 'Agent release signing skipped for this non-release build'
  exit 0
fi

cleanup_on_error() {
  rm -f "$p12"
  security delete-keychain "$keychain" >/dev/null 2>&1 || true
}
trap cleanup_on_error EXIT
umask 077
printf '%s' "$MAC_CSC_LINK" | /usr/bin/base64 -D > "$p12"
password="$(openssl rand -hex 32)"
security create-keychain -p "$password" "$keychain"
security set-keychain-settings -lut 21600 "$keychain"
security unlock-keychain -p "$password" "$keychain"
security import "$p12" -k "$keychain" -P "${MAC_CSC_KEY_PASSWORD:-}" -T /usr/bin/codesign >/dev/null
rm -f "$p12"
security set-key-partition-list -S apple-tool:,apple: -s -k "$password" "$keychain" >/dev/null
unset password
security list-keychains -d user -s "$keychain"

identities="$(security find-identity -v -p codesigning "$keychain")"
identity="$(printf '%s\n' "$identities" | awk '/"Developer ID Application:.*\(ZLU7927WFP\)"/ { print $2 }')"
if ! printf '%s\n' "$identity" | /usr/bin/grep -Eq '^[A-F0-9]{40}$'; then
  echo '::error::expected exactly one valid Developer ID Application identity for team ZLU7927WFP' >&2
  exit 1
fi
[ "$(printf '%s\n' "$identity" | wc -l | tr -d ' ')" = 1 ] || {
  echo '::error::multiple matching Developer ID identities; configure one release identity' >&2
  exit 1
}
printf 'MULTICC_AGENT_RELEASE_IDENTITY=%s\nMULTICC_AGENT_REQUIRE_RELEASE_SIGNATURE=1\n' "$identity" >> "$GITHUB_ENV"
trap - EXIT
