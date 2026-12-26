#!/bin/bash
# 快速测试循环 —— 不做 codegen/链接的验证 + 只跑受影响的测试
#
# 用法:
#   ./scripts/test-fast.sh                      # 全 workspace: cargo check --tests(秒级)
#   ./scripts/test-fast.sh <crate>              # 单包 check --tests,如 multicc-core
#   ./scripts/test-fast.sh <crate> <过滤词>     # nextest 只编译并运行命中的测试
#                                               # 如 ./scripts/test-fast.sh multicc-core recover
#
# 设计:
#   - cargo check --tests 做类型/借用检查但不走 LLVM codegen 和链接,
#     能覆盖日常改动的 ~95% 错误,比真编测试快 10-50 倍
#   - 全部命令包 nice -n 19:CPU 空闲时全速,前台(Chrome/会议等)一忙立即让路,
#     代替旧的 jobs=1 单核限速
set -euo pipefail
cd "$(dirname "$0")/.."

CARGO="${CARGO:-cargo}"
NICE=(nice -n 19)

PKG=()
if [ "${1:-}" != "" ] && [ "$1" != "-" ]; then PKG=(-p "$1"); shift; fi

if [ "$#" -eq 0 ]; then
  # 无过滤词:只做编译级验证,秒级返回
  exec "${NICE[@]}" "$CARGO" check --tests --manifest-path native/Cargo.toml "${PKG[@]}"
fi

# 有过滤词:用 nextest 编译并运行命中的测试(测试二进制间并行,包内保持串行)
exec "${NICE[@]}" cargo nextest run --manifest-path native/Cargo.toml \
  "${PKG[@]}" "$@"
