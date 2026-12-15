#!/bin/sh
# Verify the shipped Agent, including its developer identity, after packaging.
set -eu
app="${1:?usage: verify-release-agent.sh path/to/MultiCC\ Agent.app}"
requirement='identifier "com.multicc.agent" and anchor apple generic and certificate 1[field.1.2.840.113635.100.6.2.6] exists and certificate leaf[field.1.2.840.113635.100.6.1.13] exists and certificate leaf[subject.OU] = "ZLU7927WFP"'
/usr/bin/codesign --verify --strict "-R=$requirement" "$app"
[ -x "$app/Contents/MacOS/MultiCCAgent" ]
[ -s "$app/Contents/Resources/source.sha256" ]
[ -s "$app/Contents/Resources/signer" ]
if [ -n "${MULTICC_AGENT_RELEASE_IDENTITY:-}" ]; then
  [ "$(cat "$app/Contents/Resources/signer")" = "$MULTICC_AGENT_RELEASE_IDENTITY" ]
fi
