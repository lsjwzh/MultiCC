#!/bin/bash
# mcu.sh — one entry point for screenshots and input, whichever backend exists.
#
#   agent   MultiCC Agent (com.multicc.agent): one app holds Accessibility +
#           Screen Recording, so it works from any CLI, any provider, `-p` mode.
#           Adds element-level control (see / click-el / set / press / activate /
#           wait-stable) and the safety rails: Esc stop, mouse-takeover yield,
#           one session at a time, locked-screen and protected-app refusals.
#   legacy  screencapture + cliclick + _cu_scroll: works only if the CALLING
#           process chain (terminal / cliclick) has been granted.
#
# Usage:
#   mcu.sh backend                         print "agent" or "legacy: <reason>"
#   mcu.sh status                          agent grants, lock, Esc stop, lease
#   mcu.sh displays                        list online displays with IDs & bounds (agent only)
#   mcu.sh windows [APP] [--on-screen]     list windows with titles & bounds (agent only)
#   mcu.sh activate APP [--launch]         focus (or launch) APP natively without osascript (agent only)
#   mcu.sh wait-stable [TIMEOUT] [SETTLE]  adaptive UI settle wait in ms (agent only)
#   mcu.sh see [APP|pid:N] [--json]        elements of APP's front window (agent only)
#   mcu.sh click-el|rclick-el|dclick-el ID act on an element from the latest see
#   mcu.sh click-text TEXT                 best text match from the latest see
#   mcu.sh set ID VALUE | type-el ID TEXT  write / type into an element
#   mcu.sh press CHORD [N]                 cmd+shift+g, return, escape, cmd+v ...
#   mcu.sh snap OUT [W H X Y] [--display ID | --display-index N] [--jpeg] [--quality Q]
#                                          screenshot at LOGICAL resolution, optional crop & JPEG
#   mcu.sh snap-hires OUT.png W H X Y     native-pixel crop; geometry stays in logical points
#   mcu.sh click|dclick|rclick|move X Y    logical coordinates, same as the snap
#   mcu.sh scroll X Y N                    N<0 down, N>0 up
#   mcu.sh type TEXT                       Unicode text into the focused field
#   mcu.sh batch JSON | --file PATH        run a sequence of steps with lease & takeover yield (agent only)
#   mcu.sh overlay X Y [W H] [LABEL] [MS]  show non-activating click-through intent overlay (agent only)
#   mcu.sh type-secret NAME [--totp] | set-secret ID NAME [--totp]  inject secret or TOTP from MultiCC vault without echoing (agent only)
#   mcu.sh verify [--front-app APP] [--title TEXT] [--element QUERY] [--file PATH] [--timeout-ms MS]  verify finish state (agent only)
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
can_try_agent() {
  { [ "$AGENT_ONLY" = 1 ] || [ "${MCU_BACKEND:-}" != legacy ]; } && [ -x "$AGENT" ]
}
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

# Zero-subprocess fast check for agent-only commands: skips preflight `status` RPC
# and lets `$AGENT <cmd>` connect once and report any error JSON directly.
require_agent_bin() {
  if { [ "$AGENT_ONLY" != 1 ] && [ "${MCU_BACKEND:-}" = legacy ]; } || [ ! -x "$AGENT" ]; then
    echo "mcu: '$1' needs MultiCC Agent ($(backend)); fall back to snap + click X Y" >&2
    exit 1
  fi
}

# Single-process direct dispatch for dual-backend input commands:
# - rc == 0: prints reply and exits 0 (1 process total).
# - rc != 0: falls back to legacy ONLY on agent-not-running or accessibility-not-granted;
#   any policy/safety refusal (user-stopped, user-takeover, stale, protected-app,
#   policy-blocked, screen-locked, busy, etc.) exits non-zero immediately without
#   bypassing Agent safety rails via legacy cliclick.
AGENT_FALLBACK_REASON=""
try_agent_input() {
  AGENT_FALLBACK_REASON=""
  if can_try_agent; then
    local out rc=0
    out=$("$AGENT" "$@") || rc=$?
    if [ "$rc" -eq 0 ]; then
      [ -z "$out" ] || printf '%s\n' "$out"
      exit 0
    fi
    case "$out" in
      *'"agent-not-running"'*|*agent-not-running*)
        AGENT_FALLBACK_REASON="legacy: multicc-agent not running"
        return 1
        ;;
      *'"accessibility-not-granted"'*|*accessibility-not-granted*)
        AGENT_FALLBACK_REASON="legacy: multicc-agent lacks Accessibility or Screen Recording grant"
        return 1
        ;;
      *)
        [ -z "$out" ] || printf '%s\n' "$out"
        exit "$rc"
        ;;
    esac
  fi
  return 1
}

# Pure-shell flat JSON extractors so snap / snap-hires avoid spawning python3.
REPLY=""
json_get_int() {
  local re="\"$2\"[[:space:]]*:[[:space:]]*(-?[0-9]+)"
  if [[ "$1" =~ $re ]]; then
    REPLY="${BASH_REMATCH[1]}"
    return 0
  fi
  REPLY=""
  return 1
}
json_has_true() {
  local re="\"$2\"[[:space:]]*:[[:space:]]*true"
  [[ "$1" =~ $re ]]
}
DISP_ORIGIN=""
set_display_origin() {
  DISP_ORIGIN=""
  local ox oy
  if json_get_int "$1" displayOriginX; then
    ox="$REPLY"
    if json_get_int "$1" displayOriginY; then
      oy="$REPLY"
      DISP_ORIGIN=" display_origin=${ox},${oy}"
    fi
  fi
}

cmd="${1:-}"; shift || true
case "$cmd" in
  backend) backend ;;
  status) agent_call status ;;

  displays|windows|see|click-el|rclick-el|dclick-el|click-text|set|type-el|resume|release|unlock|probe-unlock|overlay|type-secret|set-secret|verify|activate|wait-stable)
    require_agent_bin "$cmd"; agent_call "$cmd" "$@" ;;

  batch)
    require_agent_bin "$cmd"
    if [ $# -eq 0 ]; then
      agent_call batch -
    else
      agent_call batch "$@"
    fi
    ;;

  vdisplay-create)
    require_agent_bin "$cmd"; agent_call virtual-display-create "$@" ;;
  vdisplay-list)
    require_agent_bin "$cmd"; agent_call virtual-display-list "$@" ;;
  vdisplay-destroy)
    require_agent_bin "$cmd"; agent_call virtual-display-destroy "$@" ;;

  press|key)
    CHORD="${1:?chord}"
    if ! try_agent_input press "$@"; then
      refuse_legacy_if_agent_only "$cmd" "${AGENT_FALLBACK_REASON:-$(backend)}"
      case "$CHORD" in
        *+*) echo "mcu: chords need MultiCC Agent; legacy only has single keys" >&2; exit 1 ;;
      esac
      need cliclick; cliclick "kp:$CHORD"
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
    SNAP_JSON=""
    SNAP_USED_AGENT=0
    AGENT_FALLBACK_REASON=""
    if can_try_agent; then
      rc=0
      SNAP_JSON=$(agent_call snap "$OUT" "$X" "$Y" "$W" "$H" ${DISPLAY_ARGS[@]+"${DISPLAY_ARGS[@]}"}) || rc=$?
      if [ "$rc" -eq 0 ]; then
        SNAP_USED_AGENT=1
      else
        case "$SNAP_JSON" in
          *agent-not-running*)
            AGENT_FALLBACK_REASON="legacy: multicc-agent not running"
            ;;
          *screen-recording-not-granted*)
            AGENT_FALLBACK_REASON="legacy: multicc-agent lacks Screen Recording grant"
            ;;
          *)
            [ -z "$SNAP_JSON" ] || printf '%s\n' "$SNAP_JSON"
            exit "$rc"
            ;;
        esac
      fi
    fi
    if [ "$SNAP_USED_AGENT" = 1 ]; then
      set_display_origin "$SNAP_JSON"
    else
      refuse_legacy_if_agent_only "$cmd" "${AGENT_FALLBACK_REASON:-$(backend_snap)}"
      need screencapture; screencapture -x -R "$X,$Y,$W,$H" "$OUT"
      DISP_ORIGIN=""
    fi
    PW=""; PH=""
    if [ "$SNAP_USED_AGENT" = 1 ] && json_get_int "$SNAP_JSON" pixelWidth; then
      PW="$REPLY"
      if json_get_int "$SNAP_JSON" pixelHeight; then PH="$REPLY"; fi
    fi
    if [ -z "$PW" ] || [ -z "$PH" ]; then
      PW=$(sips -g pixelWidth "$OUT" | awk '/pixelWidth/{print $2}')
      PH=$(sips -g pixelHeight "$OUT" | awk '/pixelHeight/{print $2}')
    fi
    echo "snap-hires: logical origin=$X,$Y size=${W}x${H}${DISP_ORIGIN}; pixels=${PW}x${PH} -> $OUT"
    ;;

  snap)
    DISPLAY_ARGS=()
    SNAP_FORMAT_ARGS=()
    AGENT_CROP_ARGS=()
    POS=()
    WANT_JPEG=0
    QUALITY=""
    while [ $# -gt 0 ]; do
      case "$1" in
        --display|--display-index)
          DISPLAY_ARGS+=("$1" "${2:?display value required}")
          shift 2
          ;;
        --jpeg)
          WANT_JPEG=1
          shift
          ;;
        --quality)
          QUALITY="${2:?quality value required}"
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
    case "$OUT" in
      *.jpg|*.JPG|*.jpeg|*.JPEG) WANT_JPEG=1 ;;
    esac
    if [ "$WANT_JPEG" = 1 ]; then
      SNAP_FORMAT_ARGS+=("--jpeg")
    fi
    if [ -n "$QUALITY" ]; then
      SNAP_FORMAT_ARGS+=("--quality" "$QUALITY")
    fi
    CROP_W=""; CROP_H=""; CROP_X=0; CROP_Y=0
    if [ -n "${POS[1]:-}" ]; then
      CROP_W="${POS[1]}"
      CROP_H="${POS[2]:?H}"
      CROP_X="${POS[3]:-0}"
      CROP_Y="${POS[4]:-0}"
      AGENT_CROP_ARGS=("$CROP_X" "$CROP_Y" "$CROP_W" "$CROP_H")
    fi

    PW=""; PH=""; LW=""; LH=""; DISP_ORIGIN=""
    SNAP_JSON=""
    SNAP_BACKEND=""
    AGENT_FALLBACK_REASON=""
    CAPTURE_OUT="$OUT"
    TMP_SNAP_PNG=""
    trap '[ -z "${TMP_SNAP_PNG:-}" ] || rm -f "$TMP_SNAP_PNG"' EXIT

    if can_try_agent; then
      rc=0
      SNAP_JSON=$(agent_call snap "$OUT" \
        ${AGENT_CROP_ARGS[@]+"${AGENT_CROP_ARGS[@]}"} \
        --logical \
        ${SNAP_FORMAT_ARGS[@]+"${SNAP_FORMAT_ARGS[@]}"} \
        ${DISPLAY_ARGS[@]+"${DISPLAY_ARGS[@]}"}) || rc=$?
      if [ "$rc" -eq 0 ]; then
        SNAP_BACKEND="agent"
      else
        case "$SNAP_JSON" in
          *agent-not-running*)
            AGENT_FALLBACK_REASON="legacy: multicc-agent not running"
            ;;
          *screen-recording-not-granted*)
            AGENT_FALLBACK_REASON="legacy: multicc-agent lacks Screen Recording grant"
            ;;
          *".png"*|*"rect must be"*|*"unknown"*|*"usage:"*)
            # Backward-compat retry for Build 14 agent (requires .png and predates --logical/--jpeg/--quality).
            case "$OUT" in
              *.png|*.PNG) CAPTURE_OUT="$OUT" ;;
              *) TMP_SNAP_PNG="${OUT}.mcu_tmp_$$.png"; CAPTURE_OUT="$TMP_SNAP_PNG" ;;
            esac
            rc=0
            SNAP_JSON=$(agent_call snap "$CAPTURE_OUT" \
              ${AGENT_CROP_ARGS[@]+"${AGENT_CROP_ARGS[@]}"} \
              ${DISPLAY_ARGS[@]+"${DISPLAY_ARGS[@]}"}) || rc=$?
            if [ "$rc" -eq 0 ]; then
              SNAP_BACKEND="agent"
            else
              case "$SNAP_JSON" in
                *agent-not-running*) AGENT_FALLBACK_REASON="legacy: multicc-agent not running" ;;
                *screen-recording-not-granted*) AGENT_FALLBACK_REASON="legacy: multicc-agent lacks Screen Recording grant" ;;
                *) [ -z "$SNAP_JSON" ] || printf '%s\n' "$SNAP_JSON"; exit "$rc" ;;
              esac
            fi
            ;;
          *)
            [ -z "$SNAP_JSON" ] || printf '%s\n' "$SNAP_JSON"
            exit "$rc"
            ;;
        esac
      fi
    fi

    if [ "$SNAP_BACKEND" = "agent" ]; then
      set_display_origin "$SNAP_JSON"
      if json_get_int "$SNAP_JSON" logicalWidth || json_get_int "$SNAP_JSON" width; then
        LW="$REPLY"
      fi
      if json_get_int "$SNAP_JSON" logicalHeight || json_get_int "$SNAP_JSON" height; then
        LH="$REPLY"
      fi
      if json_has_true "$SNAP_JSON" scaled; then
        if json_get_int "$SNAP_JSON" pixelWidth; then PW="$REPLY"; fi
        if json_get_int "$SNAP_JSON" pixelHeight; then PH="$REPLY"; fi
        [ -n "$LW" ] || LW="${PW:-${CROP_W:-0}}"
        [ -n "$LH" ] || LH="${PH:-${CROP_H:-0}}"
      else
        # Older Build 14 agent returned native Retina pixels; resize/convert via sips.
        if json_get_int "$SNAP_JSON" pixelWidth; then PW="$REPLY"; fi
        if json_get_int "$SNAP_JSON" pixelHeight; then PH="$REPLY"; fi
        if [ -z "$PW" ] || [ -z "$PH" ]; then
          PW=$(sips -g pixelWidth "$CAPTURE_OUT" | awk '/pixelWidth/{print $2}')
          PH=$(sips -g pixelHeight "$CAPTURE_OUT" | awk '/pixelHeight/{print $2}')
        fi
        JSON_CROP_W=""; JSON_CROP_H=""
        if json_get_int "$SNAP_JSON" cropWidth; then JSON_CROP_W="$REPLY"; fi
        if json_get_int "$SNAP_JSON" cropHeight; then JSON_CROP_H="$REPLY"; fi
        if [ -n "$JSON_CROP_W" ]; then
          # Build 14 already cropped at sourceRect; only downscale to logical crop size (never double-crop).
          TW="$JSON_CROP_W"
          TH="${JSON_CROP_H:-$(( PH * TW / PW ))}"
          [ -n "$LW" ] || LW="$TW"
          [ -n "$LH" ] || LH="$TH"
          NEED_SIPS_CROP=0
        else
          [ -n "$LW" ] || LW="$PW"
          [ -n "$LH" ] || LH=$(( PH * LW / PW ))
          TW="$LW"
          TH="$LH"
          NEED_SIPS_CROP=0
          [ -z "$CROP_W" ] || NEED_SIPS_CROP=1
        fi
        if [ "$NEED_SIPS_CROP" = 1 ]; then
          [ "$TW" = "$PW" ] && [ "$TH" = "$PH" ] || sips -z "$TH" "$TW" "$CAPTURE_OUT" --out "$CAPTURE_OUT" >/dev/null
          sips "$CAPTURE_OUT" --cropToHeightWidth "$CROP_H" "$CROP_W" --cropOffset "$CROP_Y" "$CROP_X" --out "$CAPTURE_OUT" >/dev/null
          PW="$CROP_W"; PH="$CROP_H"; TW="$CROP_W"; TH="$CROP_H"
        fi
        SIPS_ARGS=()
        if [ "$WANT_JPEG" = 1 ]; then
          SIPS_Q="${QUALITY:-78}"
          case "$SIPS_Q" in
            0.*) SIPS_Q=$(awk -v q="$SIPS_Q" 'BEGIN{printf "%d", q*100}') ;;
          esac
          SIPS_ARGS+=(-s format jpeg -s formatOptions "$SIPS_Q")
        fi
        if [ "$TW" != "$PW" ] || [ "$TH" != "$PH" ]; then
          SIPS_ARGS+=(-z "$TH" "$TW")
        fi
        if [ ${#SIPS_ARGS[@]} -gt 0 ] || [ "$CAPTURE_OUT" != "$OUT" ]; then
          sips ${SIPS_ARGS[@]+"${SIPS_ARGS[@]}"} "$CAPTURE_OUT" --out "$OUT" >/dev/null
        fi
      fi
    else
      refuse_legacy_if_agent_only "$cmd" "${AGENT_FALLBACK_REASON:-$(backend_snap)}"
      SNAP_BACKEND="legacy"
      case "$OUT" in
        *.png|*.PNG) [ "$WANT_JPEG" = 1 ] && { TMP_SNAP_PNG="${OUT}.mcu_tmp_$$.png"; CAPTURE_OUT="$TMP_SNAP_PNG"; } ;;
        *) TMP_SNAP_PNG="${OUT}.mcu_tmp_$$.png"; CAPTURE_OUT="$TMP_SNAP_PNG" ;;
      esac
      need screencapture; screencapture -x "$CAPTURE_OUT"
      LW=$(osascript -e 'tell application "Finder" to get item 3 of (get bounds of window of desktop)' 2>/dev/null || true)
      PW=$(sips -g pixelWidth "$CAPTURE_OUT" | awk '/pixelWidth/{print $2}')
      PH=$(sips -g pixelHeight "$CAPTURE_OUT" | awk '/pixelHeight/{print $2}')
      [ -n "$LW" ] || LW="$PW"
      LH=$(( PH * LW / PW ))
      [ "$LW" = "$PW" ] || sips -z "$LH" "$LW" "$CAPTURE_OUT" --out "$CAPTURE_OUT" >/dev/null
      if [ -n "$CROP_W" ]; then
        sips "$CAPTURE_OUT" --cropToHeightWidth "$CROP_H" "$CROP_W" --cropOffset "$CROP_Y" "$CROP_X" --out "$CAPTURE_OUT" >/dev/null
      fi
      if [ "$WANT_JPEG" = 1 ]; then
        SIPS_Q="${QUALITY:-78}"
        case "$SIPS_Q" in
          0.*) SIPS_Q=$(awk -v q="$SIPS_Q" 'BEGIN{printf "%d", q*100}') ;;
        esac
        sips -s format jpeg -s formatOptions "$SIPS_Q" "$CAPTURE_OUT" --out "$OUT" >/dev/null
      elif [ "$CAPTURE_OUT" != "$OUT" ]; then
        cp "$CAPTURE_OUT" "$OUT"
      fi
    fi
    echo "snap[$SNAP_BACKEND]: ${LW}x${LH}${DISP_ORIGIN}${CROP_W:+ -> crop ${CROP_W}x${CROP_H} at ${CROP_X},${CROP_Y}} -> $OUT"
    ;;

  click|dclick|rclick|move)
    X="${1:?X}"; Y="${2:?Y}"
    if ! try_agent_input "$cmd" "$X" "$Y"; then
      refuse_legacy_if_agent_only "$cmd" "${AGENT_FALLBACK_REASON:-$(backend)}"
      need cliclick
      case "$cmd" in click) cliclick "c:$X,$Y" ;; dclick) cliclick "dc:$X,$Y" ;; rclick) cliclick "rc:$X,$Y" ;; move) cliclick "m:$X,$Y" ;; esac
    fi
    ;;

  scroll)
    X="${1:?X}"; Y="${2:?Y}"; N="${3:?N}"
    if ! try_agent_input scroll "$X" "$Y" "$N"; then
      refuse_legacy_if_agent_only "$cmd" "${AGENT_FALLBACK_REASON:-$(backend)}"
      if S=$(scroll_bin); then "$S" "$X" "$Y" "$N"
      else echo "mcu: no scroll tool; run scripts/init.sh (legacy) or install multicc-agent" >&2; exit 1
      fi
    fi
    ;;

  type)
    TEXT="$*"; [ -n "$TEXT" ] || { echo "mcu: text required" >&2; exit 1; }
    if ! try_agent_input type "$TEXT"; then
      refuse_legacy_if_agent_only "$cmd" "${AGENT_FALLBACK_REASON:-$(backend)}"
      # Clipboard + Cmd-V: plain keystroke garbles non-ASCII.
      need cliclick; printf '%s' "$TEXT" | pbcopy; cliclick kd:cmd t:v ku:cmd
    fi
    ;;

  ""|help|-h|--help) sed -n '2,/^[^#]/ { /^#/p; }' "$0" ;;
  *) echo "mcu: unknown command $cmd" >&2; exit 2 ;;
esac
