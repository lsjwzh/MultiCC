#!/bin/bash
# mcu.sh — one entry point for screenshots and input, whichever backend exists.
#
#   agent   MultiCC Agent (com.multicc.agent): one app holds Accessibility +
#           Screen Recording, so it works from any CLI, any provider, `-p` mode.
#           Adds element-level control (see / click-el / set / press) and the
#           safety rails: Esc stop, one session at a time, locked-screen and
#           protected-app refusals.
#   legacy  screencapture + cliclick + _cu_scroll: works only if the CALLING
#           process chain (terminal / cliclick) has been granted.
#
# Usage:
#   mcu.sh backend                         print "agent" or "legacy: <reason>"
#   mcu.sh status                          agent grants, lock, Esc stop, lease
#   mcu.sh displays                        list online displays with IDs & bounds (agent only)
#   mcu.sh windows [APP] [--on-screen]     list windows with titles & bounds (agent only)
#   mcu.sh see [APP|pid:N] [--json]        elements of APP's front window (agent only)
#   mcu.sh click-el|rclick-el|dclick-el ID act on an element from the latest see
#   mcu.sh click-text TEXT                 best text match from the latest see
#   mcu.sh set ID VALUE | type-el ID TEXT  write / type into an element
#   mcu.sh press CHORD [N]                 cmd+shift+g, return, escape, cmd+v ...
#   mcu.sh snap OUT.png [W H X Y]          screenshot at LOGICAL resolution, optional crop
#   mcu.sh snap-hires OUT.png W H X Y     native-pixel crop; geometry stays in logical points
#   mcu.sh click|dclick|rclick|move X Y    logical coordinates, same as the snap
#   mcu.sh scroll X Y N                    N<0 down, N>0 up
#   mcu.sh type TEXT                       Unicode text into the focused field
#   mcu.sh batch JSON | --file PATH        run a sequence of steps with lease & takeover yield (agent only)
#   mcu.sh overlay X Y [W H] [LABEL] [MS]  show non-activating click-through intent overlay (agent only)
#   mcu.sh type-secret NAME [--totp] | set-secret ID NAME [--totp]  inject secret or TOTP from MultiCC vault without echoing (agent only)
#   mcu.sh verify [--front-app APP] [--title TEXT] [--element QUERY] [--file PATH]  verify finish state (agent only)
#   mcu.sh vdisplay-create [W H NAME] | vdisplay-list | vdisplay-destroy [ID]       manage virtual display (agent only)
#   mcu.sh unlock                          auto-unlock a locked screen from the keychain password
#   mcu.sh probe-unlock [SECONDS]          ask the keychain once (system sheet allowed) whether the agent may read it
#   mcu.sh resume | release                clear an Esc stop (only when the user says so) / free the lease
# MCU_BACKEND=legacy forces the fallback (useful to compare).
set -euo pipefail

AGENT="${MULTICC_AGENT_BIN:-$HOME/.multicc/bin/multicc-agent}"
AGENT_ONLY=0
case "${MULTICC_MCU_AGENT_ONLY:-}" in
  1|true|TRUE|yes|YES|on|ON) AGENT_ONLY=1 ;;
esac
while [ "${1:-}" = "--agent-only" ]; do
  AGENT_ONLY=1
  shift
done

backend() {
  if [ "$AGENT_ONLY" != 1 ] && [ "${MCU_BACKEND:-}" = legacy ]; then echo "legacy: forced"; return; fi
  [ -x "$AGENT" ] || { echo "legacy: multicc-agent not installed (MultiCC installs it at startup; see [multicc-agent] lines in its log)"; return; }
  local s
  s=$("$AGENT" status 2>/dev/null) || { echo "legacy: multicc-agent not running"; return; }
  case "$s" in
    *'"accessibility":true'*'"screenRecording":true'*|*'"screenRecording":true'*'"accessibility":true'*) echo agent ;;
    *) echo "legacy: multicc-agent lacks Accessibility or Screen Recording grant" ;;
  esac
}
backend_snap() {
  if [ "$AGENT_ONLY" != 1 ] && [ "${MCU_BACKEND:-}" = legacy ]; then echo "legacy: forced"; return; fi
  [ -x "$AGENT" ] || { echo "legacy: multicc-agent not installed"; return; }
  local s
  s=$("$AGENT" status 2>/dev/null) || { echo "legacy: multicc-agent not running"; return; }
  case "$s" in
    *'"screenRecording":true'*) echo agent ;;
    *) echo "legacy: multicc-agent lacks Screen Recording grant" ;;
  esac
}
is_agent() { [ "$(backend)" = agent ]; }
is_agent_snap() { [ "$(backend_snap)" = agent ]; }
refuse_legacy_if_agent_only() {
  if [ "$AGENT_ONLY" = 1 ]; then
    echo "mcu: '$1' blocked in --agent-only mode ($2); do not fall back to screencapture/osascript/cliclick" >&2
    exit 1
  fi
}

# Stable legacy scroll binary: Homebrew bin on Apple silicon or Intel.
scroll_bin() {
  local d
  for d in "$(brew --prefix 2>/dev/null)/bin" /opt/homebrew/bin /usr/local/bin; do
    [ -x "$d/_cu_scroll" ] && { echo "$d/_cu_scroll"; return 0; }
  done
  return 1
}

need() { command -v "$1" >/dev/null || { echo "mcu: missing $1 (legacy backend)" >&2; exit 1; }; }

# Prints the agent's reply either way; a refusal exits 1 with the reason in it.
agent_call() { "$AGENT" "$@"; }

agent_only() {
  is_agent || { echo "mcu: '$1' needs MultiCC Agent ($(backend)); fall back to snap + click X Y" >&2; exit 1; }
}

cmd="${1:-}"; shift || true
case "$cmd" in
  backend) backend ;;
  status) agent_call status ;;

  displays|windows|see|click-el|rclick-el|dclick-el|click-text|set|type-el|resume|release|unlock|probe-unlock|overlay|type-secret|set-secret|verify)
    agent_only "$cmd"; agent_call "$cmd" "$@" ;;

  batch)
    agent_only "$cmd"
    if [ $# -eq 0 ]; then
      agent_call batch -
    else
      agent_call batch "$@"
    fi
    ;;

  vdisplay-create)
    agent_only "$cmd"; agent_call virtual-display-create "$@" ;;
  vdisplay-list)
    agent_only "$cmd"; agent_call virtual-display-list "$@" ;;
  vdisplay-destroy)
    agent_only "$cmd"; agent_call virtual-display-destroy "$@" ;;

  press|key)
    if is_agent; then agent_call press "$@"
    else
      refuse_legacy_if_agent_only "$cmd" "$(backend)"
      case "${1:?chord}" in
        *+*) echo "mcu: chords need MultiCC Agent; legacy only has single keys" >&2; exit 1 ;;
      esac
      need cliclick; cliclick "kp:$1"
    fi
    ;;

  snap-hires)
    DISPLAY_ARGS=()
    POS=()
    while [ $# -gt 0 ]; do
      case "$1" in
        --display|--display-index)
          DISPLAY_ARGS+=("$1" "${2:?display value required}")
          shift 2
          ;;
        *)
          POS+=("$1")
          shift
          ;;
      esac
    done
    OUT="${POS[0]:?output path required}"
    case "$OUT" in /*) ;; *) OUT="$PWD/$OUT" ;; esac
    W="${POS[1]:?logical width}"; H="${POS[2]:?logical height}"; X="${POS[3]:-0}"; Y="${POS[4]:-0}"
    # Both backends crop at the capture source, before resampling or JPEG.
    if is_agent_snap; then
      SNAP_JSON=$(agent_call snap "$OUT" "$X" "$Y" "$W" "$H" ${DISPLAY_ARGS[@]+"${DISPLAY_ARGS[@]}"})
      DISP_ORIGIN=$(printf '%s' "$SNAP_JSON" | python3 -c 'import json,sys; d=json.load(sys.stdin); ox=d.get("displayOriginX"); oy=d.get("displayOriginY"); print(f" display_origin={ox},{oy}" if isinstance(ox,int) and isinstance(oy,int) else "")' 2>/dev/null || true)
    else
      refuse_legacy_if_agent_only "$cmd" "$(backend_snap)"
      need screencapture; screencapture -x -R "$X,$Y,$W,$H" "$OUT"
      DISP_ORIGIN=""
    fi
    PW=$(sips -g pixelWidth "$OUT" | awk '/pixelWidth/{print $2}')
    PH=$(sips -g pixelHeight "$OUT" | awk '/pixelHeight/{print $2}')
    echo "snap-hires: logical origin=$X,$Y size=${W}x${H}${DISP_ORIGIN}; pixels=${PW}x${PH} -> $OUT"
    ;;

  snap)
    DISPLAY_ARGS=()
    POS=()
    while [ $# -gt 0 ]; do
      case "$1" in
        --display|--display-index)
          DISPLAY_ARGS+=("$1" "${2:?display value required}")
          shift 2
          ;;
        *)
          POS+=("$1")
          shift
          ;;
      esac
    done
    OUT="${POS[0]:?output path required}"
    case "$OUT" in /*) ;; *) OUT="$PWD/$OUT" ;; esac
    PW=""; PH=""; LW=""; DISP_ORIGIN=""
    if is_agent_snap; then
      SNAP_JSON=$(agent_call snap "$OUT" ${DISPLAY_ARGS[@]+"${DISPLAY_ARGS[@]}"})
      LW=$(printf '%s' "$SNAP_JSON" | python3 -c 'import json,sys; d=json.load(sys.stdin); w=d.get("width") or d.get("logicalWidth"); print(int(w) if isinstance(w,(int,float)) and w>0 else "")' 2>/dev/null || true)
      DISP_ORIGIN=$(printf '%s' "$SNAP_JSON" | python3 -c 'import json,sys; d=json.load(sys.stdin); ox=d.get("displayOriginX"); oy=d.get("displayOriginY"); print(f" display_origin={ox},{oy}" if isinstance(ox,int) and isinstance(oy,int) else "")' 2>/dev/null || true)
      SNAP_BACKEND="agent"
    else
      refuse_legacy_if_agent_only "$cmd" "$(backend_snap)"
      need screencapture; screencapture -x "$OUT"
      LW=$(osascript -e 'tell application "Finder" to get item 3 of (get bounds of window of desktop)' 2>/dev/null || true)
      SNAP_BACKEND="legacy"
    fi
    # Resize pixels -> logical points so the model's coordinates are directly clickable.
    PW=$(sips -g pixelWidth "$OUT" | awk '/pixelWidth/{print $2}')
    PH=$(sips -g pixelHeight "$OUT" | awk '/pixelHeight/{print $2}')
    [ -n "$LW" ] || LW="$PW"
    LH=$(( PH * LW / PW ))
    [ "$LW" = "$PW" ] || sips -z "$LH" "$LW" "$OUT" --out "$OUT" >/dev/null
    if [ -n "${POS[1]:-}" ]; then
      sips "$OUT" --cropToHeightWidth "${POS[2]:?H}" "${POS[1]}" --cropOffset "${POS[4]:-0}" "${POS[3]:-0}" --out "$OUT" >/dev/null
    fi
    echo "snap[$SNAP_BACKEND]: ${LW}x${LH}${DISP_ORIGIN}${POS[1]:+ -> crop ${POS[1]}x${POS[2]} at ${POS[3]:-0},${POS[4]:-0}} -> $OUT"
    ;;

  click|dclick|rclick|move)
    X="${1:?X}"; Y="${2:?Y}"
    if is_agent; then agent_call "$cmd" "$X" "$Y"
    else
      refuse_legacy_if_agent_only "$cmd" "$(backend)"
      need cliclick
      case "$cmd" in click) cliclick "c:$X,$Y" ;; dclick) cliclick "dc:$X,$Y" ;; rclick) cliclick "rc:$X,$Y" ;; move) cliclick "m:$X,$Y" ;; esac
    fi
    ;;

  scroll)
    X="${1:?X}"; Y="${2:?Y}"; N="${3:?N}"
    if is_agent; then agent_call scroll "$X" "$Y" "$N"
    elif S=$(scroll_bin); then "$S" "$X" "$Y" "$N"
    else echo "mcu: no scroll tool; run scripts/init.sh (legacy) or install multicc-agent" >&2; exit 1
    fi
    ;;

  type)
    TEXT="$*"; [ -n "$TEXT" ] || { echo "mcu: text required" >&2; exit 1; }
    if is_agent; then agent_call type "$TEXT"
    else
      # Clipboard + Cmd-V: plain keystroke garbles non-ASCII.
      need cliclick; printf '%s' "$TEXT" | pbcopy; cliclick kd:cmd t:v ku:cmd
    fi
    ;;

  ""|help|-h|--help) sed -n '2,32p' "$0" ;;
  *) echo "mcu: unknown command $cmd" >&2; exit 2 ;;
esac
