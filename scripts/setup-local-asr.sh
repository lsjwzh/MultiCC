#!/usr/bin/env bash
# Download local offline ASR models used by MultiCC (silero VAD + baseline/optional models).
# Safe to re-run; skips files that already exist.
# Models live outside the repo in ~/.multicc/asr-models by default.
#
# Usage:
#   bash scripts/setup-local-asr.sh                           # default baseline (sense-voice-funasr-nano)
#   bash scripts/setup-local-asr.sh sense-voice-funasr-nano   # SenseVoice FunASR Nano int8 (~253 MB)
#   bash scripts/setup-local-asr.sh funasr-nano               # FunASR Nano int8 (~963 MB)
#   bash scripts/setup-local-asr.sh fire-red-asr2             # FireRedASR2 ZH/EN int8 (~1.15 GB)
#   bash scripts/setup-local-asr.sh all                       # download all 3 models
set -euo pipefail

MODEL_DIR="${ASR_LOCAL_MODEL_DIR:-$HOME/.multicc/asr-models}"
GH_BASE="https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models"

SV_NAME="sherpa-onnx-sense-voice-funasr-nano-int8-2025-12-17"
FUNASR_NAME="sherpa-onnx-funasr-nano-int8-2025-12-30"
FIRERED_NAME="sherpa-onnx-fire-red-asr2-zh_en-int8-2026-02-26"

mkdir -p "$MODEL_DIR"
cd "$MODEL_DIR"

fetch() {
  local out="$1" url="$2"
  echo "Downloading $out ..."
  curl -fL --connect-timeout 20 --retry 2 -o "$out" "$url" \
    || curl -fL --connect-timeout 20 --retry 2 -o "$out" "https://gh-proxy.com/$url"
}

if [ ! -f silero_vad.onnx ]; then
  fetch silero_vad.onnx "$GH_BASE/silero_vad.onnx"
else
  echo "silero_vad.onnx already present"
fi

download_tarball() {
  local name="$1" sentinel="$2"
  if [ ! -f "$name/$sentinel" ]; then
    fetch "$name.tar.bz2" "$GH_BASE/$name.tar.bz2"
    tar xjf "$name.tar.bz2"
    rm -f "$name.tar.bz2"
  else
    echo "$name already present"
  fi
}

TARGETS=("${@:-sense-voice-funasr-nano}")
for target in "${TARGETS[@]}"; do
  case "$target" in
    sense-voice-funasr-nano|default)
      download_tarball "$SV_NAME" "model.int8.onnx"
      ;;
    funasr-nano)
      download_tarball "$FUNASR_NAME" "llm.int8.onnx"
      ;;
    fire-red-asr2)
      download_tarball "$FIRERED_NAME" "encoder.int8.onnx"
      ;;
    all)
      download_tarball "$SV_NAME" "model.int8.onnx"
      download_tarball "$FUNASR_NAME" "llm.int8.onnx"
      download_tarball "$FIRERED_NAME" "encoder.int8.onnx"
      ;;
    *)
      echo "Unknown model: $target (expected: sense-voice-funasr-nano | funasr-nano | fire-red-asr2 | all)" >&2
      exit 1
      ;;
  esac
done

echo "Done. Models in $MODEL_DIR"
echo "Restart the multicc server (or switch models in Settings → Voice → Local model)."
