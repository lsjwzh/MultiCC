# Mobile E2E Performance & Gesture Test Flow (Genymotion / Android)

零外部依赖（仅用 macOS 自带 Python 3 + Swift AVFoundation + Genymotion/Android `adb`）的移动端实际端到端测试台，聚焦远控核心体验指标：**鼠标跟手、真实有效帧率、弱网自适应、多指手势与防卡键**。

## 目录结构

- `arena/arena.html` + `arena/server.py`：Mac 侧测试靶场（左上角 24-bit 高容错视觉时间码色块 + 鼠标/滚轮/选区事件采集 + 4 种画面压力模式 `cursor-grid` / `static` / `scroll-60` / `high-entropy`）。
- `net/profiles.py`：统一弱网档位（`lan-clean`、`4g-normal`、`weak-congested`、`severe-congested`、`udp-blocked`、`blackout`）。
- `net/shaper_proxy.py`：宿主机双向 TCP/WS 弱网整形代理（令牌桶独立限速上下行 + 延迟/抖动 + 瞬断黑洞 + 500ms 流量遥测）。
- `net/emulator_net.py`：模拟器侧 `tc netem`（延迟/抖动/丢包/出口限速）与 `iptables`（封 UDP / 断网），退出自动无条件还原。
- `device/adb.py`：ADB 自动发现、设备与触控节点探测、宿主机-设备毫秒时钟对齐、优雅停录 `screenrecord`、`gfxinfo`、`logcat`、`adb reverse`。
- `device/touch_injector.py`：基于 `adb exec-in` 常驻管道的零编译多指触控注入器（支持 MT Protocol A & B，60Hz/120Hz 注入画圆、直线、480ms 长按拖选、双指捏合、双指平行滚动）。
- `metrics/decode_video.swift`：基于 macOS `AVFoundation` 硬件解码 MP4，自动定位 `[品红][青色]` 锚点读取 24-bit 视觉时间码，计算**真实画面更新 FPS** 与冻帧分布。
- `metrics/analyze.py`：汇总触控日志、宿主事件、弱网遥测、视频解码与 `gfxinfo`，生成 `summary.json` 基线和自包含 SVG 图表 `report.html`。
- `scenarios/`：标准测试剧本（`perf-weaknet.json`、`gestures-e2e.json`）。
- `run.py`：总控 Runner。所有运行期临时产物（编译缓存、MP4、JSONL、报告）统一写入 `/tmp/multicc-mobile-e2e/`，不污染 Git 工作区。

## 快速使用

```bash
# 1. 运行本机单元测试（含可选 Genymotion 实机冒烟）
python3 scripts/mobile-e2e/test_suite.py
python3 scripts/mobile-e2e/test_suite.py --with-device

# 2. 编译带无人值守测试钩子的 x86_64 profile APK（仅编译期启用，不影响正式包）
cd app && flutter build apk --profile --target-platform android-x64 --no-pub \
  --dart-define=E2E_SERVER_URL=http://127.0.0.1:18080 \
  --dart-define=E2E_AUTO_REMOTE=true \
  --dart-define=E2E_TELEMETRY=true \
  --dart-define=E2E_MOUSE_MODE=true

# 3. 无人值守闭环基准（校验/安装 APK + 自动拉起远控 + 宿主机代理/tc 双弱网 + 条码核验）
python3 scripts/mobile-e2e/run.py \
  --scenario perf-weaknet \
  --serial 127.0.0.1:6555 \
  --apk app/build/app/outputs/flutter-apk/app-profile.apk \
  --net-mode both \
  --open-arena \
  --launch-app

# 4. 与历史基线或对照组并排比较（如切换 --net-mode emulator-tc 与 --target-pkg）
python3 scripts/mobile-e2e/run.py \
  --scenario perf-weaknet \
  --target-pkg <other.package.name> \
  --net-mode emulator-tc \
  --compare /tmp/multicc-mobile-e2e/<baseline-run>/summary.json
```
