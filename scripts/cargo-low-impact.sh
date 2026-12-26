#!/bin/sh
# Low-impact single-core Cargo wrapper so local builds never starve the host.
set -eu

export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-1}"
export RAYON_NUM_THREADS="${RAYON_NUM_THREADS:-1}"
export NUM_JOBS="${NUM_JOBS:-1}"
export MAKEFLAGS="${MAKEFLAGS:--j1}"
export CMAKE_BUILD_PARALLEL_LEVEL="${CMAKE_BUILD_PARALLEL_LEVEL:-1}"
export RUST_TEST_THREADS="${RUST_TEST_THREADS:-1}"

run_cargo() {
  if [ "${MULTICC_CARGO_FOREGROUND:-0}" = "1" ] || [ "${CI:-}" = "true" ]; then
    cargo "$@"
    return
  fi

  case "$(uname -s 2>/dev/null || echo unknown)" in
    Darwin)
      if [ "${MULTICC_CARGO_BACKGROUND:-0}" = "1" ] && [ -x /usr/sbin/taskpolicy ]; then
        /usr/sbin/taskpolicy -b nice -n 15 cargo "$@"
      elif [ "${MULTICC_CARGO_UTILITY:-0}" = "1" ] && [ -x /usr/sbin/taskpolicy ]; then
        /usr/sbin/taskpolicy -c utility nice -n 15 cargo "$@"
      else
        nice -n 15 cargo "$@"
      fi
      ;;
    Linux)
      if command -v ionice >/dev/null 2>&1; then
        nice -n 15 ionice -c 3 cargo "$@"
      else
        nice -n 15 cargo "$@"
      fi
      ;;
    *)
      cargo "$@"
      ;;
  esac
}

run_cargo "$@"
status=$?

if [ "$status" -eq 0 ] && [ "${MULTICC_CARGO_AUTO_GC:-0}" = "1" ]; then
  script_dir="$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)"
  if [ -f "$script_dir/cargo-gc.js" ] && command -v node >/dev/null 2>&1; then
    node "$script_dir/cargo-gc.js" --quiet --max-mb "${MULTICC_CARGO_GC_MAX_MB:-4096}" || true
  fi
fi

exit "$status"
