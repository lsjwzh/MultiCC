# Desktop agent 协议（跨平台契约）

「🖥 屏幕」的能力不来自 MultiCC 服务端，而来自**跑在用户图形会话里的那个 desktop agent**。
macOS 的实现是 `scripts/macos-agent/MultiCCAgent.swift`（Swift，`MultiCC Agent.app`），
Linux X11 的实现是 `scripts/linux-agent/`（C 原生适配）；Windows 的实现是
`native/desktop-agent/`（Rust）。`native/remote/` 通过 Unix socket 或本机命名管道接入。
Windows 首版已具备构建与验证入口；真实桌面验收仍须按下文执行，不等同于已经验证上线。

这份文档是**给下一个平台实现看的契约**：照它实现，服务端、Web 前端、Flutter App、
标注→动作链路、坐标换算一个字都不用改——它们只认下面这些 op 和 reason，不认平台名。

配套阅读：`docs/remote-screen-process.md`（`multicc-gateway` ⇄ `multicc-remote` 进程契约）、
`native/remote/`（画像与能力矩阵、唤屏、RFB/H.264 串流桥；业务都在这里）、
`native/gateway/src/remote_child.rs` 与 `native/gateway/src/ws_remote_screen.rs`（Rust 前门：只管惰性启动、看护和鉴权后转发）。

---

## 1. 为什么是「每平台一个 agent」，不是「服务端直调系统 API」

点击与截图只能到达**已登录用户自己的图形会话**，且系统把权限授予**特定程序**。
把这件事散在服务端（散成一堆 `osascript` / P/Invoke / XTest 调用）有三个后果：
权限要按「每次调用它的进程」重复授一次；越权面变成整个 MultiCC server；平台差异长进路由里。

所以边界是：**agent 是唯一碰系统 API 的进程，服务端只跟它说固定的一小段 JSON。**

## 2. 传输

| 平台 | 传输 | 地址 | 对端校验 |
|---|---|---|---|
| macOS | unix socket | `~/.multicc/agent/agent.sock`（`MULTICC_AGENT_SOCK` 可覆盖） | `getpeereid`，必须同 uid |
| Linux X11 | unix socket | `$XDG_RUNTIME_DIR/multicc-agent/agent.sock` | `SO_PEERCRED`，必须同 uid |
| Windows | 命名管道 | `\\.\pipe\multicc-agent` | 管道 ACL 只给当前用户 |

- 目录 `0700`，socket `0600`（Windows：管道 ACL 等价）。
- **不监听 TCP。** 跨机器不是这一层的职责——服务端已经有 tunnel / relay，远程访问鉴权在
  HTTP/WS 层（`ACCESS_TOKEN` / ws-ticket），agent 永远只听本机。
- 帧率与并发：agent 必须能处理**同时多个连接**（前端轮询、唤屏状态探测、标注重拍会并发）。

## 3. 报文格式

一行 JSON 进，一行 JSON 出，`\n` 结尾。**没有握手、没有版本协商**（版本靠 op 的存在性探测）。

请求：

```json
{ "op": "click", "session": "remote-screen", "x": 640, "y": 360, "allowSystem": true }
```

响应，成功：

```json
{ "ok": true }
```

失败：**永远用 `ok: false` + `reason` 表达，不要用协议的传输层错误**（断连等于「agent 没了」，
前端会退化成 `agent-unreachable`，用户看到的是「Agent 未运行」这种误导性文案）。

```json
{ "ok": false, "reason": "screen-locked" }
```

`reason` 的取值集合是**契约的一部分**，服务端直接拿它查文案（见 `native/remote/src/describe.rs`
的 `REASONS` 与 `public/chat-remote-screen.js` 的 `ERR_KEYS`）：

| reason | 含义 | 前端文案 |
|---|---|---|
| `screen-locked` | 屏幕已锁定，需要用户先解锁 | 屏幕已锁定 |
| `user-stopped` | 本机用户按了 Esc 急停 | 本机按了 Esc 急停，点「解除急停」后才能继续操作 |
| `busy` | 另一个会话持有操作租约 | 另一个会话正在操作电脑 |
| `protected-app` | 目标是受保护 App（密码框 / 系统设置） | 需本人操作 |
| `accessibility-not-granted` | 缺输入注入授权（macOS：辅助功能） | — |
| `screen-recording-not-granted` | 缺屏幕捕获授权（macOS：屏幕录制） | — |
| `agent-unreachable` | 由**服务端**在连不上时产生，agent 不用回 | MultiCC Agent 未运行 |
| `platform-unsupported` | 由**服务端**在 `supported:false` 时产生 | 这台机器上的桌面 Agent 还不支持远程屏幕 |
| `no-display` | agent 连不上图形会话（Linux：X server；或 Esc 观察线程没连上） | 桌面 Agent 连不上这台机器的图形界面 |
| `wayland-session` | Linux 是 Wayland 会话（XWayland 连得上但会假成功，见 §7 Wayland） | 远程屏幕只支持 X11，请换 Xorg 会话 |
| `interrupted` | 多步注入半路被停（租约被 `release` 收回 / 请求方断开）；Esc 打断回的是 `user-stopped` | 操作被中途停下，可能已执行了一部分 |
| `clipboard-unavailable` | 老 Agent 不认识剪贴板 op（`unknown op: …`），由服务端收敛 | 桌面 Agent 版本较旧，更新后可用剪贴板同步 |

半路被停的响应带 `outcome: "partial"`、`dispatched: "dispatched" \| "none"`、`retrySafe`
（只有一步都没发出去才为 true）——发出去一部分的输入**不能**被上层自动重试，否则前半段
会再打一遍。macOS 与 Linux 形状一致。失败响应里 `reason` 与 `error` 同值（老服务端只看
`error`）。

新增 reason 必须同时改这三处（服务端 `REASONS`、Web `ERR_KEYS`、本文档），否则用户看到裸 code。

## 4. op 契约

坐标一律是**主屏逻辑点**（logical points），不是物理像素、不是 RFB 像素。
服务端保证发过来的就是这个域；agent 自己负责换算成系统 API 需要的单位。

### 4.1 「🖥 屏幕」必须实现的 op

| op | 参数 | 语义 |
|---|---|---|
| `snap` | `path`, `crop?`/`rect?`, `scale?`, `format?`/`jpeg?`, `quality?`, `displayId?`/`displayIndex?` | 把主屏（或指定显示器/裁剪区域）截到 `path`。默认 PNG、**原生物理像素**（`scale:"native"`）；显式传 `scale:"logical"` 时在源头直接缩到逻辑分辨率 |
| `status` | — | 返回 `{ ok, screenLocked, accessibility, screenRecording, control: { leaseHolder, halted } }` |
| `click` | `x, y, button?('right'\|'middle'), count?(1-3), mods?` | 在逻辑点上点击；`middle` 走 otherMouse |
| `move` | `x, y, mods?` | 移动指针 |
| `scroll` | `x, y, amount`（-50..50）, `amountX?`（-50..50，正 = 向左）, `mods?` | 在 `(x,y)` 处滚动；`amountX` 走 wheel2 |
| `drag` | `x, y, x2, y2, ms`（80..3000）, `mods?` | 从 a 拖到 b |
| `type` | `text`（≤4000 字符） | 向当前焦点输入文本 |
| `press` | `keys`（如 `cmd+c` / `ctrl+c`，≤40 字符）, `mods?` | 按组合键。**键名是契约词表，跟 macOS 一致**：`delete` = 退格（Web 的 ⌫ 发的就是它），向前删除是 `forwarddelete`；`mods` 合并进 chord |
| `pointer` | `viewer`, `mask`(0\|1), `x`, `y`, `mods?` | 兼容通道的有状态指针采样（仅左键；`viewer` 标识一个手势序列）。三条通道共用按下/拖动/松开与空闲释放语义，见 §6.3 |
| `lease` | `seconds?`（5..120，缺省 120） | 只占住/续期操作租约，不注入任何输入；`anonymous` / `remote-screen` 不能用，`release` 交还 |
| `release` | — | 释放操作租约，并松开 `remote-screen` 仍按住的按钮与修饰键 |
| `resume` | — | 解除 Esc 急停 |
| `unlock` | — | 提交已保存的密码解锁（**只能由服务端唤屏路由触发**，见 §5） |
| `clipboard-read` | — | 读取系统剪贴板文本：`{ ok, text, length, truncated? }`，最多 200000 个 UTF-16 码元。**只允许 `session: "remote-screen"`** |
| `clipboard-write` | `text`（≤200000 字符） | 覆盖系统剪贴板文本：`{ ok, length }`。同样只允许 `session: "remote-screen"` |

语义：剪贴板是**一次性、用户点按触发**的搬运，不允许轮询或监听。密码 / 验证码
这类内容不该被静默带走。老 Agent 不认识这两个 op，会回 `unknown op: …`；服务端把它
收敛成 `clipboard-unavailable`（`native/remote/src/routes.rs`），前端提示更新 Agent，
而不是把裸字符串丢给用户。

`mods` 只接受 `"shift"` / `"ctrl"` / `"alt"` / `"cmd"`：去重、固定按这个顺序、
未知项丢掉、非数组当空。对 `click` / `move` / `scroll` / `drag` 是「夹住这一次操作」
的真实按下+松开（像 chord）；对 `pointer` 是按下时按下、松开时松开（见 §6.3）；
对 `press` 直接并进 chord 的 flags。服务端白名单见 `native/remote/`。

#### `snap` 的可选字段

`crop`（或 `rect`）/ `scale` / `format`（或 `jpeg`）/ `quality` / `displayId` / `displayIndex` / `exclusive` 均为向后兼容的可选增量字段：老服务端只发 `path` 时默认输出**原生物理像素 PNG**（`scale: "native"`, `format: "png"`），保证「🖥 屏幕」远控抓帧坐标换算零行为变化；而 `router-mcp` `desktop_snap` 与 `mcu.sh snap` 则显式传 `scale: "logical"`（按需配 `format: "jpeg"`），由 Agent 在捕获源头（如 macOS `ScreenCaptureKit`）一步完成裁剪、逻辑分辨率缩放与编码，省去外部二次 `sips` 进程与约 75% 的 Retina 视觉像素开销。

| 字段 | 语义 |
|---|---|
| `crop: {x, y, width, height}` / `rect: [x, y, width, height]` | 只截这个矩形（显示器内逻辑点）。**顺序是先在捕获源头裁切，再缩放/编码**，不要先整屏编码再裁 |
| `scale: "native" \| "logical"` | `"native"`（缺省）保留物理像素；`"logical"` 在源头直接缩放到 1:1 逻辑点尺寸（图像像素坐标可直接作为 `click` 逻辑坐标） |
| `format: "png" \| "jpeg"`（或 `jpeg: true`） | 输出图像格式；也可由 `path` 的 `.jpg`/`.jpeg` 后缀指定，缺省 `"png"` |
| `quality` | JPEG 质量，支持 `0.0..1.0` 浮点或 `1..100` 整数（远控通道缺省 `60`，桌面快照工具缺省 `0.78` / `78`） |
| `displayId` / `displayIndex` | 指定目标在线显示器（或离屏虚拟显示器，`displayId` 与 1-based `displayIndex` 二选一） |
| `exclusive: true` | 拒绝覆盖已存在文件，防止并发会话写串 |

响应扩展字段：
- 远控兼容字段：`{ ok, path, width, height, crop \| null, ms }`，其中 `width`/`height`（以及 macOS 的 `logicalWidth`/`logicalHeight`）为**整屏逻辑尺寸**（裁剪前），实际裁剪框通过 `crop` 或 `cropX`/`cropY`/`cropWidth`/`cropHeight` 返回，多屏原点通过 `displayId`/`displayOriginX`/`displayOriginY` 返回。
- 源头缩放与编码元数据：`pixelWidth`、`pixelHeight`（实际落盘图像的像素宽高）、`scaled: true \| false`（是否已由 Agent 按 `scale: "logical"` 完成源头逻辑分辨率缩放）、`format`（`"png"` \| `"jpeg"`）。调用方看到 `"scaled": true` 时即可跳过任何本地 `sips` 读取或二次缩放。

为什么把这个能力做成 op 的可选字段，而不是总让服务端/脚本在外部去裁：Linux 没有「一定在」的命令行图像工具，macOS 虽有 `sips` 但每次整屏落盘再起多次 `sips` 读取/缩放/裁剪会额外多出数百毫秒进程与磁盘开销。Agent 手里直接握着 `ScreenCaptureKit` / 帧缓冲，源头一步裁切 + 逻辑缩放 + JPEG 编码最快也最省内存。`native/remote/` 的远控画像仍按平台能力选择抓帧路径，桌面 MCP 工具（`desktop_snap`）与 `mcu.sh` 则检测 `scaled` 字段无缝兼容新旧 Agent。

### 4.2 可选（`features` 里声明）

| op | 对应 feature | 语义 |
|---|---|---|
| `see` | `elementTree` | 返回可操作元素树（macOS 用 AX；Windows 对应 UIA；Linux 对应 AT-SPI2），供 `router-mcp` `desktop_inspect(action="see")` 与 `mcu.sh see` 调用 |
| `set` / `type-el` / `click-el` / `dclick-el` / `rclick-el` / `click-text` | `elementTree`, `multiActionSnapshot` | 按元素 id 或文本匹配操作。支持**同界面多步快照复用与实时漂移校验**（见下） |
| `activate` | `activate` | 原生聚焦或按需拉起目标应用（`app`: 应用名/中英别名/bundleId/`pid:N`，可选 `launch: bool`、`timeoutMs`），轮询确认前台就绪并返回 `{ ok, app, bundleId, pid, launched, frontmost, elapsedMs }`，彻底替代裸调 `osascript` + 固定 `sleep` |
| `wait-stable` | `waitStable` | 自适应 UI 稳定等待（可选 `app`、`timeoutMs` 缺省 `1200`、`settleMs` 缺省 `120`、`pollMs`）：对前台应用/窗口与 AX 元素树指纹做高频采样，连续 `settleMs` 无变化（或界面本就静默）即提前返回 `{ ok, changed, settled, elapsedMs }`；等待期间照常响应 Esc 急停与物理鼠标接管 |
| `batch` | `batch` | 单次往返顺序执行多步动作（每步前复核租约、`halted`、外部策略与物理鼠标让权）。步骤 `op` 支持：`activate`、`see`、`move`、`click`、`click-el`（及 `dclick-el`/`rclick-el`/`click-text`）、`scroll`、`drag`、`type`、`type-el`、`press`、`set`、`type-secret`、`set-secret`、`wait`、`wait-stable`、`overlay`、`snap`、`verify` |
| `overlay` | `overlay` | 非激活、点击穿透的屏幕高亮框/十字脉冲与意图标签（macOS AppKit `NSWindow`） |
| `type-secret` / `set-secret` | `zeroContextSecrets`（或 `secrets`）, `totp` | 从本地 `secrets.json`（拒符号链接）直写目标输入框，支持 `totp: true` 或 `otpauth://totp/...` 自动生成 RFC 6238 动态码，种子/明文/验证码均不经 LLM 且零回显 |
| `verify` | `verify` | 确定性环境态验收 Gate（`frontApp`、`windowTitleContains`、`elementQuery`、`fileExists`），支持可选 `timeoutMs`（`0..30000`，CLI `--timeout-ms MS`）与 `pollMs`（`25..1000`，缺省 `100`）有界轮询直到全部断言满足或超时 |
| `virtual-display-create` / `list` / `destroy` | `virtualDisplay` | macOS 运行时反射 `CGVirtualDisplay` 离屏虚拟屏管理；`snap` 支持 `displayId` / `displayIndex` 定向截屏（ADR/Go-No-Go 见 `docs/design/background-desktop-isolation-adr.md`） |
| `displays` | `displays` | 枚举全部在线显示器（`displayId`、1-based `index`、`main`、`builtIn`、逻辑/像素尺寸与坐标），供 `router-mcp` `desktop_inspect` 与 `mcu.sh displays` 调用 |
| `windows` | `windows` | 枚举桌面窗口（支持 `app` 模糊过滤、`onScreenOnly`、`limit`，返回 `windowId`/`pid`/`app`/`title`/`layer`/`onScreen`/`bounds`），替代会话里裸调 `osascript` |
| `ping` | — | 存活探测 |
| `request-permissions` | — | 弹系统授权引导（macOS 专属语义） |
| `approve-cdp-dialog` | — | 经 MultiCC Agent 的 AX 权限查找并点击目标浏览器（默认 `Google Chrome`）的「允许远程调试」授权框，供 `multicc-cdpd` 委托调用，避免 `multicc-gateway` 触发额外 TCC 权限（macOS 专属语义） |

- **多步快照复用与实时漂移校验（`multiActionSnapshot`）**：旧版快照为一次性消费（任意一次 `set` / `click-el` 后立即失效，导致连续填表每步都要重新 `see`）。开启 `multiActionSnapshot: true` 后，同一次 `batch` / `desktop_act`（或同一窗口内连续元素操作）可复用最新 `see` 快照：Agent 在每步执行前实时复核目标窗口仍然存活且未发生尺寸缩放（纯窗口平移自动按新原点补偿坐标），并核对目标 `AXUIElement` 的角色与几何漂移仍在安全阈值内；一旦上一步点击触发了页面跳转、弹窗切换、窗口缩放或元素消失，立即拒绝该步并返回 `reason: "stale"`（`outcome: "refused", dispatched: "none"`），要求调用方重新 `see`。
- **`status.features` 能力布尔位汇总（macOS Build 15+）**：
  - 基础与窗口/多屏：`displays`、`windows`、`snapDisplayIndex`、`snapExclusive`、`snapLogical`、`snapJpeg`、`virtualDisplay`
  - 极速闭环与编排：`activate`、`waitStable`、`multiActionSnapshot`、`batch`、`verify`
  - 安全与人机共驾：`overlay`、`zeroContextSecrets`、`totp`、`mouseTakeoverYield`
  - 调用方（如 `router-mcp` `desktop_act` / `desktop_snap`）通过 `status.features` 动态探测 `activate && waitStable && multiActionSnapshot` 是否就绪：就绪时直接下发单次原生 `batch` 闭环，遇到旧版 Agent 时无缝退回服务端侧分步快照刷新、`ui_fingerprint` 稳定轮询与 `sips` 后处理。
- **物理鼠标接管让权（`user-takeover`）**：无需输入监控权限，Agent 记录上次注入指针坐标，后续步进检测到真实指针偏离 >24pt（macOS）/ >24px（Windows）即自动停手并返回 `user-takeover`（`status.control.haltReason = "user-takeover"`），待用户确认后 `resume`。
- **外部策略文件（`desktop-policy.json`）**：可选配置于 `MULTICC_DESKTOP_POLICY_PATH` 或 `~/.multicc/desktop-policy.json`，支持 `allowedApps`、`blockedApps`、`blockedOps`、`yieldOnMouseMove`、`autoOverlay`，命中返回 `policy-blocked`。
- **Windows Agent Workspace / MXC**：Windows 端 `status` 新增 `workspace` 字段（`sessionId`、`desktopName`、`isolatedDesktop`、`mxcManaged`、`principal`），CLI 支持 `--print-mxc-policy` 导出 MXC 声明式隔离策略清单（详见 `docs/design/background-desktop-isolation-adr.md`）。
- **`multicc-cdpd` 扩展桥与多通道探测**：新增 `op:"discover"` / `multicc-cdpd discover`（扫描 Chrome/Beta/Canary/Chromium/Edge `DevToolsActivePort` 并输出 Chrome 136+ 诊断），以及同端口本机 `/bridge/<token>` WebSocket 路由，接受 `extensions/multicc-cdp-bridge` MV3 扩展反向连接并注册为 `activePort=extension`（`activePort=auto` 在无原生端口时自动回退到扩展桥；完整兼容矩阵见 `docs/design/cdp-connectivity-matrix.md`）。

> 注：`see` / `click-el` / `set` / `activate` / `wait-stable` 由 `router-mcp`（`desktop_inspect` / `desktop_act`）与 `multicc-computer-use` 技能调用，
> 不参与「🖥 屏幕」远控流。新平台可以先不做，对应 `features` 布尔位置 `false` 即可。

### 4.3 CLI 镜像（第二接口，非本契约核心）

macOS agent 同时是 CLI：`multicc-agent click 10 20`、`multicc-agent status`，
被 `skills/multicc-computer-use/scripts/mcu.sh` 直接调用。新平台为保持技能可用应提供同名
CLI，但**服务端只走 socket**。CLI 的成功输出是一行 JSON（同 §3 的响应）。

新平台还应提供一个原样透传模式（Linux 是 `multicc-agent --raw '<json>'`，缺省从 stdin
读一行）。它不是给用户用的，而是让一致性脚本能发**正常客户端永远不会发**的请求 ——
畸形 JSON、未知 op、缺字段、越权 —— 否则那些分支就只能靠读代码相信它们是对的。
CLI 与 socket 走的是同一个 socket、同一段解析，所以 CLI 上的断言对服务端等价。

### 4.4 CDP 网关——独立进程 `multicc-cdpd`，三平台同一份实现

Chrome 144+ 对**运行时开启调试的浏览器**（chrome://inspect 里打开；Chrome 136 起这是
默认 profile 唯一能开调试的方式）改成**每条 WebSocket 连接审批一次**，点「允许」只覆盖
那一条连接（Chrome DevTools 团队：*the prompt appears once per WebSocket connection by
design*）。「一个动作一个进程、一个进程一条连接」的脚本因此每个动作弹一次窗。用
`--remote-debugging-port` + 独立 `--user-data-dir` 启动的 Chrome 不受影响，从不弹窗。

网关常驻、每个 Chrome 只保留**一条**上游连接，本地调用方复用它。这段逻辑和平台无关，
所以**不放在桌面 Agent 里**（Agent 依赖 AppKit / ScreenCaptureKit / X11 / Win32），
而是独立的 Rust 进程 `native/cdpd`（crate `multicc-cdpd`）。

#### 落盘位置

| 平台 | IPC | 默认地址 |
|---|---|---|
| macOS / Linux | unix socket（0600） | `~/.multicc/cdpd/cdp.sock` |
| Windows | 命名管道（拒绝远程客户端） | `\\.\pipe\multicc-cdpd-<用户名>` |

同目录还有 `cdpd.lock`（单实例 flock，进程死了内核自动释放）、`cdpd.log`（只记元数据，
**不记帧内容**——里面有 cookie；1MB 轮转）、`endpoint.json`（WebSocket 入口，0600）。
`MULTICC_CDP_DIR` 改目录，`MULTICC_CDP_SOCK` 单独改 socket / 管道名。刻意不跟随
`XDG_RUNTIME_DIR`：launchd/systemd 拉起的服务端和终端里的脚本环境不同，地址却必须相同。
路径规则实现在 `native/cdpd/src/paths.rs`，`multicc-cdpd paths` 可直接查看当前生效路径。

#### 核心不变量：调用方断开 ≡ 它自己的 WebSocket 断开

直连时 Chrome 在 WS 关闭时自动 detach 该连接的所有 session、销毁 `disposeOnDetach` 的
browser context、丢掉 `setDiscoverTargets` / `setAutoAttach` 等浏览器级状态。共用一条
WS 时这些都不会自动发生。所以每个 **lane**（一个逻辑调用方）先经
`Target.attachToBrowserTarget` 拿一个自己的浏览器级会话，lane 里的一切都挂在它下面；
lane 结束时 detach 这一个会话，Chrome 级联清理。浏览器级状态与事件也因此按 lane 隔离。

| 规则 | 原因 |
|---|---|
| 响应按全局 id 精确回给发起方；无主响应**丢弃，不广播** | 广播出去的 id 可能撞上别人的待决 id |
| 事件按 sessionId 归属只送给对应 lane | 别的会话的 Network 事件不是你的 |
| lane 只能用自己的 sessionId | 防止借别人的 session 操作别人的页面 |
| **target 租约**：`createTarget` 的创建者、显式 `attachToTarget` 的 lane 独占该 tab；别人 attach / `closeTarget` 立刻得到 `cdp-target-busy` | 两个会话同时驱动一个 tab 会互相覆盖导航与输入。不排队：一条卡住的命令不该拖死所有会话，换个新 tab 永远可行。`setAutoAttach` 的自动 attach 是旁观，不占租约 |
| browser context 归创建者，别人 `disposeBrowserContext` 得到 `cdp-target-busy` | 同上 |
| `Browser.close` / `Browser.crash` 默认拦截（`allowBrowserClose` 放开） | 共享的是用户的日常 Chrome；Puppeteer 里 `close()`/`disconnect()` 写混很常见 |
| 调用方都走了**也不关上游**，上游断了**也不主动重连** | 前者是「只审批一次」的来源；后者会在用户什么都没做时弹窗 |

Chrome 不支持 `attachToBrowserTarget` 时 lane 退回 `shared` 模式（原样转发、失去隔离），
`ready` 里的 `mode` 会如实说明。

#### 行协议（unix socket / 命名管道）

```json
→ { "op": "cdp", "wsUrl": "ws://127.0.0.1:58142/devtools/browser/…", "lane": "job-7", "laneTtlMs": 600000 }
← { "ok": true, "phase": "accepted", "protocol": 3, "version": "0.4.1", "wsUrl": "…" }
← { "ok": true, "phase": "ready", "wsUrl": "…", "lane": "job-7", "mode": "isolated" }   // 用户点了允许
→ { "id": 1, "method": "Target.createTarget", "params": { "url": "about:blank" } }
← { "id": 1, "result": { "targetId": "…" } }                                            // id 已还原
← { "ok": false, "error": "cdp-upstream-closed", "detail": "…" }                        // 随后连接关闭
```

- `wsUrl` 也可以换成 `"activePort": "<DevToolsActivePort 文件|profile 目录|default>"`，
  `default` = 用户日常 Chrome。每次现读，Chrome 重启后换了的 browser id 自然跟上。
- 隔离插件可给 `wsUrl: "pipe:///absolute/private/control.sock"`（Unix）：网关校验 socket 类型、当前用户属主和 `0600` 权限，经本地行协议传输完整 CDP，继续使用同一套路由和租约。`ping` 的 `capabilities` 包含 `browser-control-pipe-v1` 时才可用。插件启动时发 `{ "op": "register", "wsUrl": "pipe:///…" }`，收到 `{ "ok": true, "registered": true }` 表示网关已接手建连；`status.upstreams[].state` 为 `ready` 才表示已连通。注册不创建调用方 lane。监督进程重新连接后清理旧浏览器根会话，实例重开换地址；旧只读接口保持原有权限范围。
- **两段式握手**：`accepted` 表示网关接手了——此后调用方**不得**回退直连（网关可能正在
  等用户点允许，此刻直连就是第二个弹窗）；`ready` 表示上游已授权、lane 会话已建好。
  等待审批期间到来的调用方共享同一次建连（single-flight），用户只看到一个弹窗。
- 命名 lane 跨连接存活（默认 TTL 10 分钟，上限 24 小时），一次性 CLI 和「每动作一个
  进程」的脚本靠它保住 tab；匿名 lane 与连接同寿。`op:"release"` 提前结束。
- 只连本机 Chrome（`MULTICC_CDP_ALLOW_REMOTE=1` 放开）；调用方单帧 64MB、上游单条
  消息 512MB（tungstenite 默认 16MB，一张整页截图就会打断已授权的连接）。
- 积压超过 4096 帧的慢调用方被断开，不拖住同一 Chrome 上的其他人。

错误码（`ok:false` 的 `error`）：

| code | 含义 | 调用方该做什么 |
|---|---|---|
| `chrome_unavailable` | Chrome 没在听 / 地址不对（没有弹窗） | 可随时重试 |
| `chrome_rejected` | Chrome 拒绝了握手（通常是用户点了拒绝） | 告诉用户；进入冷却 |
| `chrome_approval_timeout` | 默认 180s 内没人点允许（`MULTICC_CDP_APPROVAL_TIMEOUT_SECS`） | 同上 |
| `chrome_cooldown` | 上次被拒/超时后的冷却期（30s 起按次数加倍，上限 10 分钟），带 `retryAfterMs` | 别循环重试——那正是「刚拒绝又弹出来」；用户说「我去点」时带 `force` |
| `bad-request` | 参数错、非本机 Chrome、lane 名不合法 | 修请求；这是唯一允许回退直连的拒绝 |
| `cdp-upstream-closed` / `cdp-lane-released` | 已就绪后上游断开 / lane 被释放 | 重新 attach |
| `cdp-target-busy`（CDP error） | 租约冲突 | 自己开新 tab |

其他 op（一问一答）：`ping`、`status`（每个上游的 lane / 会话 / 租约）、`endpoint`、
`release`、`shutdown`（有已授权上游时要 `force`，否则用户得重新审批）。

#### WebSocket 入口（现成工具零改动接入）

Puppeteer `browserWSEndpoint`、Playwright `connectOverCDP`、chrome-devtools-mcp
`--wsEndpoint`、Python `websocket.create_connection` 都说原生 CDP over WebSocket：

```sh
URL=$(multicc-cdpd endpoint --active-port default --lane my-script)   # 顺便按需拉起网关
# → ws://127.0.0.1:<port>/cdp/<token>?activePort=default&lane=my-script
```

只绑 127.0.0.1；路径带随机 token（只在 0600 的 `endpoint.json` 和本地 socket 里拿得到）；
**带 `Origin` 头的握手一律 403**（网页能连 ws://127.0.0.1，Origin 是区分它们的信号）。
`MULTICC_CDP_WS=0` 关闭，`MULTICC_CDP_WS_PORT` 固定端口。

#### CLI（三平台同一个）

```sh
multicc-cdpd cdp '{"method":"Browser.getVersion"}' --active-port default [--lane N]   # 一次性调用
multicc-cdpd endpoint --ws ws://127.0.0.1:9222/devtools/browser/… [--lane N] [--ttl S]
multicc-cdpd status | ping | paths
multicc-cdpd release --lane N --active-port default
multicc-cdpd shutdown [--force]
```

`cdp` / `endpoint` 发现网关没在跑会自己拉起。**技能和脚本请用上面的 CLI 或 WebSocket
入口，不要自己连 Chrome**——自己开的那条连接就是会弹窗的那条。

#### 生命周期与服务端接入

- 不是服务端的子进程（服务端重启不该让用户再点一次允许）。首次调用 `multicc-cdpd cdp` /
  `multicc-cdpd endpoint` 时会按需 detached 拉起常驻守护进程；网关**无上游且无连接满 1 小时会自己退出**
  （`MULTICC_CDP_IDLE_EXIT_SECS`，0 = 不退出）——有上游时永不退出。
- 「在跑」的判据是 ping 得通，不是 socket 文件存在（被 SIGKILL 后文件会留下；
  2026-10-28 重启后网关没起来就是这个）。并发拉起由单实例锁兜底，多出来的自己退出。
- 守护进程 cwd 是自己的目录（不钉住会被删的 worktree），环境只带 HOME/PATH 等必需项和
  `MULTICC_CDP_*`（不把服务端的 API key 带进常驻进程）。
- 版本：`--version` 打印 `multicc-cdpd <协议> <crate 版本>`。协议不同 → 强制换掉（会多
  弹一次窗，日志里说明）；同协议、crate 版本更新 → 空闲时才换，有已授权上游就保留旧的。
- 二进制查找：`MULTICC_CDP_BIN` → prebuilt 目录（`native/prebuilt/<platform>-<arch>/`），
  由 `scripts/build-rust-kernels.js` 构建投放，源码模式下 `scripts/ensure-source-rust.js` 补编。

## 5. 护栏——不是可选项

下面这些在 macOS 实现里是既有行为，新平台必须**同样**实现，否则「服务端只发白名单 op」
这层信任就落空了：

1. **单一操作租约**：同一时刻只允许一个 `session` 操作电脑；`click` 等要带
   `allowSystem: true` 才放行系统级注入；没有租约时回 `busy`。`release` 交还。
2. **Esc 急停（可选）**：若本机用户已经给 Agent 授权了输入监控（老版本留下的合适授权），
   按 Esc 立刻停掉一切注入，此后所有输入 op 回 `user-stopped`，直到 `resume`。这是「机器
   前的人」对「远程的人」的否决权。**新版本不再请求也不提醒输入监控权限**——停止本机操作
   的默认方式是聊天里的 ■ 停止按钮（取消当前轮次），Esc 只是已有授权下的加分项。
3. **锁屏拒绝**：`screenLocked` 为真时，输入 op 回 `screen-locked`。**不要让锁屏后的注入
   悄悄落到登录窗口上。**
4. **受保护 App**：密码框、系统设置/安全中心一类目标回 `protected-app`，拒绝自动操作。
5. **`unlock` 不是普通输入 op**：服务端 `buildInput` 的白名单里根本没有它
   （`native/remote/src/annotation.rs` 的输入白名单），只有唤屏路由能发，且要用户显式开了
   「自动解锁」并已保存密码。新平台即使不能解锁，也必须**接受这个 op 并回 `ok:false` +
   合适的 reason**，而不是断连。
6. **不执行命令、不任意读写路径**：op 集合是封闭的。`snap` 的 `path` 必须落在调用方给的
   目录内（服务端的 `assistDir`）。
7. **输入不得卡住**：任何「按下」都必须在断开、Esc 急停、锁屏、租约冲突、辅助功能授权
   丢失、`release` 和空闲看门狗时被松开，修饰键同样。三条输入通道共用 §6.3 的释放规则，
   不能只在某一条上做。

## 6. 串流（可选 feature：`stream`）

第二个 socket 跑**最小 RFB 3.8 服务**，浏览器用原版 noVNC 直连：

- 地址：macOS 为 `<agentDir>/rfb.sock`（`MULTICC_AGENT_RFB_SOCK` 可覆盖）。
- 安全类型 `None`：对端已由 MultiCC 服务端鉴权（同源 WS + ticket），agent 侧再校验同 uid。
  因为不开 TCP 端口，这层不做额外认证是**有意的**。
- 编码只发 `Raw`。帧来自一个持续捕获流，按 `RFB_DIV`（当前 2）渲染成 BGRA；
  逐帧做行差分，只发脏行、并把列范围收窄到 32px 块；只在收到
  `FramebufferUpdateRequest` 时发（天然背压，没有请求就没有字节）。
- 指针坐标按 `RFB_DIV` 从 RFB 像素映射回逻辑点。
- **输入事件（PointerEvent / KeyEvent）必须走和 §4 同一套 `handle()`**，让租约、Esc 急停、
  锁屏拒绝、受保护 App、终端输入同意全部照旧生效——串流不是绕过护栏的后门。
- socket 不存在（平台没有捕获能力 / agent 版本旧）时，服务端 `attachRfb` 会以
  `1011 rfb-unavailable` 关掉 WS，前端自动退回 JPEG 轮询。**这是正常降级，不是错误。**

### 6.1 H.264 串流（可选，优先于 RFB）

第三个 socket 推硬件编码的 H.264，`multicc-remote` 按帧转发到 `/ws/remote-screen?mode=h264`
（`multicc-gateway` 做鉴权后的字节搬运，见 `docs/remote-screen-process.md`），
浏览器用 WebCodecs 解码（`public/chat-remote-screen-h264.js`）。同一套帧格式以后也走
WebRTC DataChannel（P2P）；打洞失败时就走这条 WS——中继只用现有外网通道。

- 地址：macOS 为 `<agentDir>/h264.sock`（`MULTICC_AGENT_H264_SOCK` 可覆盖），同 uid 校验。
- Agent → 服务端，每帧 `[type u8][len u32 BE][payload]`：`1` config（JSON
  `{codec,width,height}`，宽高 = 主屏逻辑点）、`2` 关键帧、`3` 普通帧；后两种 payload 是
  `[µs 时间戳 u64 BE][Annex B]`，关键帧内联 SPS/PPS。只在画面变化时出帧；静止后对最后一帧
  补编两次（让文字变清晰）；收到关键帧请求时立即把最后一帧编成关键帧。
- 服务端 → Agent 只有三种定长消息：`0x4B`（要关键帧）、RFB KeyEvent（`4`+7 字节）、
  RFB PointerEvent（`5`+5 字节，坐标是逻辑点）。输入同样走 `handle()` 全部护栏。
  不按键的悬停（掩码 0）对 RFB 与 H.264 都生效（见 §6.3）：画面里画的是远端真实光标，
  浏览器限频约 30 次/秒发来，Agent 只移动光标（不做逐 App 检查，但 Esc 急停 / 锁屏 /
  其它会话租约照样拦，输入通道忙就丢这一次）。
- 丢帧而不断流：Agent 每个连接排队超过 4 帧、服务端 WS 积压超过水位，都只丢普通帧并等
  下一个关键帧。出不了首帧（无 socket / 无录屏授权）时服务端以 `1011` 关 WS，前端回退 noVNC。
- Flutter App（iOS/Android）同样连 `?mode=h264`，但解码在本机原生做：iOS 走 VideoToolbox
  （SPS/PPS → `CMVideoFormatDescriptionCreateFromH264ParameterSets`，Annex B 转 AVCC），
  Android 走 MediaCodec（`csd-0`/`csd-1` + Annex B 直送）。两端都解成 BGRA、统一降到
  ≤1280 宽再交给页面，和 RFB 的 framebuffer 共用同一套绘制与输入代码（见
  `app/lib/services/remote_screen_h264.dart`、`platform_h264_decoder.dart` 与
  `app/ios/Runner/H264Decoder.swift`、`app/android/.../H264Bridge.kt`）。积压超过 2 帧
  同样丢普通帧并回 `'K'`；H.264 建不起来或中途断流时先退 RFB（同路径不带 `mode`），再退
  JPEG 轮询——所以 App 对旧服务端/未开录屏授权的机器仍然可用。

### 6.2 P2P 直连（服务端可选，与 Agent 无关）

`/ws/remote-screen?mode=h264` 同时是 WebRTC 的信令通道（`native/remote/src/p2p.rs`）：
服务端发 `{t:'rtc-hello', iceServers}`，浏览器建 DataChannel 并 `rtc-offer`，双方 trickle
`rtc-ice`；通道打开后服务端先发 `{t:'rtc-active', on:true}` 再把帧改走直连（并要一个关键帧），
直连断开发 `on:false` 退回这条 WS。浏览器在直连期间丢弃 WS 上残余的帧，输入也改走直连。

- DataChannel 上传的是与 `h264.sock` 相同的字节流，按 16KB 分片，浏览器流式拼回。
- 只用 STUN 探测公网地址，**从不使用 TURN/第三方中继**；打不通就一直走这条 WS——中继只用
  现有外网通道。`MULTICC_REMOTE_STUN`：逗号分隔的 `stun:`/`stuns:` 地址，默认小米 + Google
  STUN；设为空串 = 只在局域网直连。`MULTICC_REMOTE_P2P=0` 完全关闭直连。
- 由 `native/remote/src/p2p.rs`（纯 Rust WebRTC DataChannel）实现；建连失败或关闭时自动只走 WS 中继，不报错。
- 浏览器直连失败按 5s / 15s / 60s 退避重试；画面全程由中继兜底，不黑屏。

### 6.3 指针掩码与按住修饰键（RFB / H.264 / HTTP `pointer` 共用）

三条输入通道最后都进同一个入口（macOS：`MultiCCAgentRemoteInput.swift`），语义必须一致
（服务端不解释掩码，只搬字节）：

- 掩码位：`0x01` 左、`0x02` 中、`0x04` 右、`0x08` 滚轮上、`0x10` 滚轮下、`0x20` 滚轮左、
  `0x40` 滚轮右；掩码 0 的无键移动是悬停。
- **按下即时生效**：左/中/右的上升沿立刻发真实 mouseDown，走和普通 `click` 相同的策略
  闸门（Esc 急停 / 锁屏 / 租约 / 辅助功能 / 受保护 App）。被拒绝时这次按下作废，之后的
  移动与松开都不再发任何事件。Agent 侧不再有 8pt 容差——触摸端的 slop 由客户端自己判。
- 按住期间移动发 `left/right/otherMouseDragged`（≤ ~80 Hz；输入通道忙就丢这一帧，
  松开点一定送达）。**下降沿**在释放点发对应的 mouseUp。
- 点击计数在**按下时**算：同一按钮、距上次按下不超过 `NSEvent.doubleClickInterval`
  （钳到 0.3…0.6 s）且距离 ≤ 6 pt → 计数 +1，最多 3，写进 down 和 up 的
  `mouseEventClickState`。
- **心跳**：掩码与坐标都和上一帧相同 → 只刷新空闲看门狗，不发任何事件。客户端在按住
  按钮期间每 3 s 发一次；10 s 没有指针流量才自动松开（真正的断线/卡死保险）。
- 滚轮位是脉冲（先 `mask|bit` 再回到 `mask`），每个上升沿滚 3 行；`0x20` 向左
  （wheel2 +3），`0x40` 向右（wheel2 −3）。
- **修饰键是真的按住**：修饰键 keysym 的 KeyEvent 发真实 flagsChanged（左/右各自的虚拟
  键码，累计 flags），并按客户端记住。按住期间该客户端的所有事件（鼠标按下/拖动/松开、
  滚轮、悬停、组合键）都带这些 flags。`Shift_L/R`、`Control_L/R`、`Meta/Super_L/R`（⌘）、
  `Alt_L/R`、`ISO_Level3_Shift`、`Mode_switch`（⌥）都认，左右分开记。
- **全部释放**（给所有仍按住的按钮/修饰键补 up）：连接断开、Esc 急停、锁屏、租约被别的
  会话拿走、辅助功能授权丢失、`release` op、按住按钮 10 s 无指针流量、以及按住修饰键时
  30 s 没有任何输入。
- 所有注入事件都带 `EVENT_MARK`，本机 Esc 监听与「真人在操作」检测会忽略它们。

## 7. 各平台实现要点

### macOS（已实现）

ScreenCaptureKit / CGWindowList 截图，CGEvent 注入，AX 元素树，`caffeinate` 唤屏，
`sips` 做图像处理，`osascript` 取桌面逻辑 bounds。授权在系统设置里一次性发给这个 `.app`。

### Windows（Rust 首版：`native/desktop-agent/`）

- 截图：GDI `BitBlt` 捕获主屏，不依赖 GPU/DXGI；先裁原始像素再编码 PNG/JPEG。
  截图使用临时文件加原子替换，支持标注后的原路径重拍，拒绝设备路径、目录穿越和目标重解析点。
- DPI：Per-Monitor-V2；本平台的坐标域是主屏物理像素，截图尺寸与输入坐标一致。
- 输入：`SendInput`，支持点击、拖动、双轴滚动、组合键、UTF-16 文本与 HTTP `pointer`。
  指针由 `viewer` 独占，心跳不重复注入，10 秒无心跳释放。仅释放 Agent 自己按下的键。
- 护栏：输入串行，等待上限 3 秒；租约代次保证 `release` / `resume` 后旧请求不会复活。
  物理 Esc 由低级键盘钩子观察，忽略合成事件；钩子未就绪拒绝输入。多步输入遇急停、
  锁屏、控制权撤销或请求断开即停止，并报告 `partial` / `retrySafe`。
- 密码框：Win32 密码样式与 UI Automation `IsPassword` 两层检查；查询失败拒绝打字。
  不自动提升权限，UIPI 拒绝如实报错。Session 0、UAC 安全桌面、锁屏不接受操作。
- 命名管道不允许远程客户端；受保护 DACL 只授予当前登录用户。Agent 不监听 TCP。
- `features`：查看、控制、快照、标注可用；串流、唤醒、自动解锁、元素树未实现。
  `unlock` 回 `unlock-unsupported`。快捷键修饰键为 Ctrl。
- 安装：`powershell -NoProfile -File scripts/windows-agent/install.ps1 install`。
  优先使用发行包中的 exe，否则本机 Cargo/MSVC 构建；也可用 `-Binary` 指定可信二进制。
  安装在当前用户目录，Startup 快捷方式随图形登录启动，`status` / `uninstall` 管理它。
  不安装系统服务，也不需要管理员权限。MultiCC 服务端须由用户手动重启后加载新代码。

验证入口：

```powershell
cargo test --locked --manifest-path native/Cargo.toml -p multicc-desktop-agent
cargo build --locked --release --manifest-path native/Cargo.toml -p multicc-desktop-agent
powershell -NoProfile -File scripts/windows-agent/verify.ps1 -Binary native/target/release/multicc-desktop-agent.exe
powershell -NoProfile -File scripts/windows-agent/install-smoke.ps1 -Binary native/target/release/multicc-desktop-agent.exe
# 在可操作的已登录 Windows 桌面上验证截图、输入、密码框与租约：
powershell -NoProfile -File scripts/windows-agent/verify.ps1 -Binary native/target/release/multicc-desktop-agent.exe -Desktop
```

Windows CI 配置为执行真实命名管道测试（含 ACL），分别用 PowerShell 5 与 7 运行安装冒烟，
并生成 exe；桌面检查是独立入口。安装冒烟使用临时安装目录、自启目录和独立管道，验证
安装、实际自启命令、重装替换进程、ACL 与卸载，不改当前用户的正式安装。
自启快捷方式固定使用系统自带的 Windows PowerShell，避免 PowerShell 7 的 `$PSHOME`
不含 `powershell.exe`，或 PowerShell 7 升级后路径失效。
`-Desktop` 的输入靶子运行在独立 STA 进程，核对实际鼠标事件、修饰键释放、中文/emoji
文本、Ctrl+A 与密码框拒绝输入；靶子坐标采用 Per-Monitor-V2，避免缩放下误点。
最终人工验收仍包括：浏览器/App 控制普通应用、中文与 emoji、缩放坐标、长文本中按实体 Esc、
锁屏/UAC 拒绝、页面断开后释放按键。仅有交叉编译通过不能替代这些结果。

### Linux X11（已实现：`scripts/linux-agent/`）

C，零第三方依赖（只用系统库 `X11 Xext Xtst Xss z jpeg m`），五个源文件：`agent.c`（op 与
护栏）、`x11.c`（截图/注入/锁屏判定/Esc 观察）、`json.c`、`image.c`（PNG+JPEG 编码）、
`agent.h`。编译、验证、一致性测试各一条命令：

```sh
scripts/linux-agent/build.sh              # 编 agent 与测试靶子
sh scripts/linux-agent/verify.sh          # Docker 中跑探针、一致性测试和安装冒烟
sh scripts/linux-agent/verify.sh --native # Linux 上直接用 Xvfb，绕过 Docker 依赖
DISPLAY=:0 scripts/linux-agent/conformance.sh   # 在真桌面上跑同一套
```

设计要点（每条都是踩过或差点踩到的坑，改之前先读）：

- **截图判据是像素，不是返回值**。容器/无头环境里 MIT-SHM 会「调用成功但整帧全黑」，
  只判 `Status` 会把黑屏当成功。`conformance.sh` 里那条「截图里真的有这个颜色」就是为此
  存在的：已知颜色画在已知位置，解码 PNG 去找它。
- **逻辑点 == 像素**。GNOME/KDE 在 X11 下的缩放是切 XRandR 模式，不是把更大的帧缩下来，
  所以 `logicalSize()` 直接返回物理尺寸，任何换算系数都会让坐标整体偏移。
- **中文输入靠临时改键映射**（`xdotool` 同款）。XTEST 只能发键码，发不出字符。还原动作
  **推到整串输完之后**：按一次还原一次的话，接收方收到 KeyPress 去反查 keysym 时映射
  已经变回去了——症状是「字打进去了但对方认不出」，最难查的一类。用轮换的一小撮空闲键码，
  避免给所有客户端反复刷 MappingNotify。
- **双轴滚轮**：`amount > 0` 向上（button 4），负值向下（button 5）；
  `amountX > 0` 向左（button 6），负值向右（button 7），每轴上限 50。
- **修饰键**：`mods` 字符串数组支持 Shift/Ctrl/Alt/Super，点击/移动/拖动/滚动结束后释放；
  `press` 合并到组合键。旧版不支持 `pointer` 时，Web 使用现有 click/drag 兼容通道。
- **锁屏判定是尽力而为且偏保守**：焦点窗口的 `WM_CLASS` 命中已知锁屏程序，或 XScreenSaver
  报 `state=On` 且 `kind != ScreenSaverBlanked`（单纯熄屏不算锁）。判错的代价不对称：
  把「锁着」误判成「没锁」会把注入打到锁屏窗口上（绝不能发生），反过来只是多点一次不动。
  判据写进 `status.lockCheck` 便于现场排查。
- **敏感窗口只挡打字，不挡点击**（`type`/`press` 回 `protected-app`，`click` 照旧）。
  两件事混在一起会让「点一下控制中心」收到「屏幕已锁」这种把人带偏的错。
- **Esc 观察用 `XQueryKeymap` 轮询**，且间隔分两档：**有人持租约时 8ms，空闲时 150ms**。
  快档是为了不漏掉一次很轻的点按——人按 Esc 可以只按住 30~50ms，固定慢采样有实打实的
  概率整段跳过，而这是这套护栏里唯一不该有概率性失效的一条（漏掉的后果是「用户想停，
  我们没停」）；慢档是因为 agent 是长驻进程，空闲时每秒上百次定时唤醒没道理，而没人持
  租约时本来也没有东西可停。
  不用 XRecord：要额外扩展、要单独一条控制连接、没有干净的超时退出。不用 `XGrabKey`：
  会把 Esc 从用户正在用的程序手里抢走（`owner_events` 也救不了——被动抓取激活期间事件是
  报到抓取窗口的）。
  **两档切换必须即时**：空闲档一觉 150ms 比人按住 Esc 的 120ms 还长，睡姿不对就整次漏判，
  所以睡眠放在条件变量上，开始注入或拿到租约都要立刻叫醒观察线程。
  **注入期间照常采样，只排除「我们自己刚发的那个 Escape」**：早期写法是注入窗口内一律
  把「上次采样」置为按下，代价是紧接着的一次真按下不成边沿——现场表现为「点一下之后
  第一次按 Esc 停不下来」，且时灵时不灵。两个方向都有断言守着（`conformance.sh` 第 6 节）。
- **`unlock` 一律回 `{ ok:false, reason:'unlock-unsupported' }`**（契约 §5 第 5 条）：
  锁屏是另一个会话的窗口，够不到也不该够到。`features.unlock = false`。
- **没有 stream**：RFB 未做，前端自动回退 JPEG 轮询。`features.stream = false`。
- **没有 elementTree**：X11 没有可访问性树 API，要 AT-SPI2 得另起一个总线会话，v1 不背。
- **每个连接线程一条 X 连接，线程收尾必须关**。X server 的客户端名额全桌面共用（约 256），
  漏关时第 255 次请求后不只是 agent 回 `no-display`，**用户桌面上任何新程序都打不开**。
  `conformance.sh` 第 8 节连发 300 次请求再断言「别的程序仍能连上 X」。
- **协议错误不退出**：Xlib 默认的错误处理器会 `exit()`，而「焦点窗口在我们 `XQueryTree`
  的那一刻被关掉」（BadWindow）是日常竞态。`x11_init()` 装一个只记录、不退出的处理器。
  I/O 错误（X server 没了）仍然退出 —— 会话都没了，agent 跟着走，下次登录由自启拉起。
- **Esc 要打断进行中的注入，而不只是挡住下一次**：逐字 `type`、逐步 `drag`、逐格 `scroll`、
  多击 `click`、逐键 `press` 每一步之前都问一次「该停了吗」（急停 / 租约被收回 / 请求方
  断开），停下时由**注入线程自己**松开它按住的键与鼠标键、还原临时键位。请求方断开也算：
  服务端超时后断开 socket，之后还在打的字没人等，用户再发一遍就是重复输入（所以服务端给
  `type` 的超时按字数放大）。
- **输入串行**：同一时刻只有一个线程注入，后来的最多排 3 秒，等不到回 `busy`。不串的话两段
  `type` 会逐字交错，交错进来的若是 `ctrl+w` 就是误关标签页。不无限排队：排在后面的请求，
  发起方多半已经超时走了。
- **Esc 观察线程不在 = 拒绝一切输入**（`no-display`）。agent 可能比 X 先起来，所以观察线程
  连不上会每秒重试，`status.control.escWatch` 报它在不在。
- **安装与自启**：`sh scripts/linux-agent/install.sh install`（编译 → `~/.multicc/agent/` →
  XDG autostart → 立即拉起；`uninstall` / `status` 同理）。用 XDG autostart 而不是
  systemd 用户单元，是因为后者只有在桌面环境主动 import 时才有 `DISPLAY`/`XAUTHORITY`。
  与 macOS 不同，**服务端不会自动安装**（要本机编译）；连不上 agent 时前端会把这条命令
  （画像里的 `installHint`）给用户。`install-smoke.sh` 在容器里验「装好了却用不了」那类半安装。
- **安全边界比 macOS 少一层**：X11 没有权限模型——任何能连上 display 的客户端都能看能点。
  所以剩下的全部边界是：`0700` 目录 + `0600` socket + `SO_PEERCRED` 同 uid + 封闭的 op 集合
  + `snap` 路径必须是绝对路径、不含 `..`、是 `.png/.jpg/.jpeg` 且已存在时是普通文件（不跟符号链接）。**这一点必须在用户文档里明说**，它和 macOS
  「一次性授权」不是一回事。

### Wayland（不做，这是产品差异不是实现细节）

macOS 那套做法**不可能**。没有全局截图、没有全局注入，唯一正路是 portal：
  - 截图 `org.freedesktop.portal.ScreenCast` → PipeWire 流；
  - 输入 `org.freedesktop.portal.RemoteDesktop`（底层 libei/EIS，GNOME 45+/KDE 6 可用）；
  - 两者都**带用户同意弹窗**（可记住授权）。因此「无感 agent」的模型不成立，
    这是产品体验差异，不是实现细节，必须提前说清楚。
  - 逃生口只有 `ydotool`（uinput，需 root/udev 规则）与 `wtype`（仅 wlroots）。
  - 附带影响：portal 给的是**视频流**而非静止帧，JPEG 轮询那条路要改成「从 PipeWire 拉一帧
    再编码」，这反而更贴 RFB 那条链路。
- 修饰键是 **Ctrl**。
- **XWayland 是假成功陷阱**：Wayland 会话里确实存在一个 X server，`DISPLAY=:0` 连得上、
  `XOpenDisplay` 成功 —— 但它只是一个兼容层，看不到原生 Wayland 窗口（截图出来是空的或
  只有 XWayland 应用），注入也只对 XWayland 应用有效。所以**不能只看连接成功**：agent
  连上之后先认 XWayland（X server 报 `XWAYLAND` 扩展，或环境里 `XDG_SESSION_TYPE=wayland` /
  `WAYLAND_DISPLAY`），认出来就把所有 op 回 `wayland-session`，前端提示换 Xorg 会话。
  扩展名那条是主判据：从自启拉起时环境变量不一定在。

> Linux 画像的 `supported` 是 **true**，Wayland 会话里也照报 true：此时 agent 在 `status`
> 与每个 op 上明说 `wayland-session`（附命中的是哪条判据），比笼统的「整个平台不支持」好
> 排查得多，也不会假成功。

## 8. 服务端如何判断「这台机器能做什么」

`native/remote/src/host.rs` 的画像表是唯一出处（`multicc-gateway` 直接转发），`GET /api/remote-screen/capabilities`
把它原样吐给前端。`supported: false` 时三条路由（frame/input/snapshot）与唤屏路由都干净地回
`503 / 409 platform-unsupported`，**不会去连一个不存在的 socket**；前端据此不显示 🖥。

判断「能不能做某件事」要按 **feature 名**判，不要按平台名判——平台名会把「Linux 支持远程屏幕」
错读成「Linux 支持唤屏」。唤屏路由的 `supported` 用的是 `features.wake`（Linux 为 false）：
判成 `profile.supported` 的话，前端会显示一个「唤起屏幕」按钮，点下去永远报
`auto-unlock-disabled`，而从按钮文字上完全看不出原因。

新增一个平台 = 在那个文件里补一份画像 + 写一个说这套协议的 agent。**路由不用改。**
平台专有的壳外调用（`sips` / `osascript` / `caffeinate`）在 Linux 上一律抛
`wrong-platform-helper` 而不是去 exec 一个不存在的命令——静默 ENOENT 比明说难查得多。

能力矩阵（`features`）与 op 的对应关系：`view` → `snap`；`control` → `click/move/scroll/drag/type/press`；
`snapshot` + `annotate` → 服务端自己完成（截图 + 标注→动作）；`stream` → §6；`wake` → `caffeinate` 等价物；
`unlock` → `unlock`；`elementTree` → §4.2。


### 本次实现边界与验证记录（2026-11-05）

新增 Windows 后端、控制状态与输入校验均使用 Rust；回退层当时同步的平台画像已随
2026-11-06 的 Node 回退整块删除一并移除。Linux 保留已有 C/Xlib 边界，仅修协议字段和 XTest
调用的兼容错误；本轮直接重写其线程、连接和输入护栏会扩大未验证迁移范围。后续迁移条件是
Rust 原生绑定通过同一套 X11 一致性测试和实际桌面回归，再替换 C 请求层。

本轮确认的执行结果：

| 验证 | 环境 | 结果 |
|---|---|---|
| Rust Agent 核心与远控全部测试 | macOS，`cargo test --locked --manifest-path native/Cargo.toml -p multicc-desktop-agent -p multicc-remote` | 87 通过 |
| 原生构建/打包与桌面壳回归（历史记录；Node 回退层已于 2026-11-06 删除） | macOS，`node --test tests/test-rust-kernels.js tests/test-desktop-shell.js` | 当时含回退测试共 85 通过，1 项因缺少 Electron 工具链跳过 |
| Windows MSVC 目标全部测试代码的严格 Clippy | macOS 交叉检查，重建目标标准库，`-D warnings` | 通过；未链接或执行 Windows exe |
| Windows 安装/验证/靶子脚本 | PowerShell 7.6.9 实际解析器 | 4 份脚本语法通过；未执行 Win32 行为 |
| Linux 严格编译、JSON 与截图/输入原语 | Ubuntu 26.04 arm64 独立 Lima 虚拟机、Xvfb | 两种分辨率均通过 |
| Linux 一致性与安装冒烟 | 同上，1280×800 和 1920×1080 | 每轮 124 项一致性、12 项安装冒烟通过，零失败 |

Docker 引擎仍有磁盘 I/O 错误，本轮改用独立虚拟机运行同一验证脚本的原生入口。
在准备好 X11 开发依赖、Xvfb、xauth 与 procps 的 Linux 机器上可直接复现：

```sh
sh scripts/linux-agent/verify.sh --native
SCREEN=1920x1080x24 sh scripts/linux-agent/verify.sh --native
```

Xvfb 验证包含真实窗口像素、中文输入、Esc 中断长输入、断线后停止输入、输入串行、
300 次请求后的 X 连接存活、窗口销毁竞态、修饰键释放、水平滚动与安装/重装/自启/卸载。
此处的 Esc 由另一 X11 客户端产生，不代表硬件键盘验收；真实 GNOME/KDE 桌面的锁屏、
合成器与缩放仍需现场回归。Windows 命名管道 ACL、PowerShell 安装卸载、真实桌面输入及
实体 Esc 尚未执行，CI 已配置但本轮未触发。必须完成这些验收后才能宣称两端已验证可用。
