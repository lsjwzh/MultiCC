# MultiCC Skydive 实时 CUA 设计

## 目标

Skydive 为 macOS Agent 提供一条低延迟、可取消、可被真人抢占的视觉通道。屏幕数据优先复用 H.264 采集产生的 `CVPixelBuffer`，没有直播采集时再启动独立的低帧率 `SCStream`。视觉监听租约结束后，独立采集自动停止，避免空闲 GPU 消耗。

## 组件

```text
H264Screen ── zero-copy CVPixelBuffer ──┐
                                        ├─ ScreenTapHub ── agent.sock
dedicated SCStream ── 1/4 s frames ─────┘       │
                                                ├─ 8-frame ring buffer
                                                ├─ 32×32 luminance dirty grid
                                                ├─ JPEG crop encoder
                                                └─ Vision OCR
```

`ScreenTapHub` 位于 `MultiCCAgentVision.swift`。H.264 回调只传递已有像素缓冲区和主屏逻辑尺寸，不复制图像。每个缓存项包含 `CVPixelBuffer`、主机时钟微秒时间戳、单调帧序号、逻辑尺寸和脏区比例。

## 采集模式

`tap-acquire` 续期一个 session 的监听租约。H.264 已运行时返回 `shared-live`。其他情况启动主屏独立 `SCStream`，配置 `minimumFrameInterval = 1/4`，使用逻辑尺寸，并排除意图浮层窗口，返回 `dedicated-lowfps`。租约过期或全部释放后，独立流调用 `stopCapture()`。

`frame-tap` 选择目标时间戳最近的缓存帧。缺少目标时间戳时选择最新帧。没有缓存时使用一次即时 `SCScreenshotManager` 捕获，确保冷态首帧可用。响应前根据主屏逻辑坐标裁剪，再以 `maxDimension` 和 `quality` 编码 JPEG。每个 session 记录最近帧序号，当脏区比例低于 `minDirtyRatio` 时返回 `unchanged`。

## OCR

OCR 对缓存帧或即时捕获帧执行 `VNRecognizeTextRequest`，固定使用以下配置。

- `recognitionLevel = .accurate`
- `usesLanguageCorrection = false`
- `recognitionLanguages = ["zh-Hans", "zh-Hant", "en-US"]`

Vision 的归一化坐标以左下角为原点。Agent 将其转换为主屏逻辑坐标的左上角原点。查询字符串先进行大小写和空白归一化，再按完全匹配、前缀匹配、子串匹配和置信度排序。

## 控制协议

### 视觉操作

```json
{"op":"tap-acquire","session":"skydive_id","ttlMs":30000,"maxFps":2}
{"op":"tap-release","session":"skydive_id"}
{"op":"frame-tap","session":"skydive_id","targetPtsUs":184920095400,"minDirtyRatio":0.005,"maxDimension":1280,"quality":0.72,"rect":[0,0,800,600]}
{"op":"ocr","session":"skydive_id","targetPtsUs":184920095400,"rect":[0,0,800,600],"query":"文件传输助手","limit":60}
```

`frame-tap` 成功响应包含 `frameSeq`、`ptsUs`、`logicalSize`、`cropRect`、`imageSize`、`dirtyRatio` 和 `jpegBase64`。`ocr` 成功响应包含 `elapsedMs`、`logicalSize`、`cropRect` 和 OCR 项目数组。每个项目提供 `id`、`text`、`confidence`、左上角全局 `frame` 和 `center`。

### 计划取消

`cancel-plan` 将 `cancelledGenUpTo` 原子推进到请求的 `planGenId`。`batch` 和每个支持变更的操作携带同一个 `planGenId`。每个步骤开始前以及 `wait` 和 `wait-stable` 的 25 毫秒检查点读取取消水位，命中后返回 `stoppedReason = "voice-barge-in"`。该状态不会设置全局永久停止标志，后续更高代计划可以直接执行。

### 真人抢占

远程屏幕发生真实按键、点击或滚轮时调用 `Control.preemptByRemoteUser()`。如果 AI session 持有租约，控制器立即把租约切换到 `remote-screen`，让当前批处理返回 `stoppedReason = "remote-user-takeover"`，随后放行当前远控输入。纯 hover `mask == 0` 不触发抢占。

### 浮层

`overlay-hide` 立即使意图浮层窗口出列。浮层窗口号暴露给视觉采集过滤器，避免 AI 的提示图形污染截图和 OCR。

## 状态与权限

Agent `status.features` 宣布 `ocr`、`frameTap`、`cancelPlan`、`remotePreempt` 和 `overlayHide`。视觉操作仍受 macOS Screen Recording 授权约束。输入抢占仍受 Accessibility、屏幕锁定、保护应用和现有输入租约策略约束。

## 自测与发布

`--selftest-skydive` 在内存中合成带中英文的 CoreGraphics 图像，验证准确级别 OCR 配置和 Vision 请求执行，并验证取消计划、真人抢占和环形缓存的时间戳匹配。发布前执行以下检查。

```sh
sh scripts/macos-agent/build.sh /private/tmp/mca-skydive-check arm64 x86_64
/private/tmp/mca-skydive-check --selftest-build15
/private/tmp/mca-skydive-check --selftest-skydive
cargo test --manifest-path native/Cargo.toml -p multicc-core
cargo fmt --all --manifest-path native/Cargo.toml --check
node scripts/check-source-line-budget.js
```
