---
name: multicc-computer-use
description: "通过截图、鼠标和键盘操作 macOS 原生应用（MultiCC 版 computer use）。优先走 MultiCC Agent（一个 App 持有辅助功能+屏幕录制授权，任何 CLI/任何 provider/-p 模式都能用），未安装时退回 screencapture+cliclick。仅在任务无法通过 API、专用 Skill、CDP 浏览器或文件工具完成，需要真实桌面交互时使用；不擅自扩大屏幕访问范围。"

compatibility:
  os: "macOS 11 (Big Sur) 及以上，Apple 芯片与 Intel 均可；新系统自动启用更好的实现（见「系统支持」）"
  preferred:
    - "MultiCC Agent：MultiCC 安装/更新后启动时自动安装或更新（无需手动步骤）；用户只需在系统设置给「MultiCC Agent」开辅助功能 + 屏幕与系统录音（输入监控不是必需权限）"
  fallback:
    - "cliclick: brew install cliclick，并给调用链授权（见 computer-use-permissions）"
---

# MultiCC Computer Use（macOS）

> 源自第三方 oil-oil/computer-use-skill（MIT，见 LICENSE），MultiCC 改为优先走自家的 MultiCC Agent。
> 旧名 `computer-use` 已退役，MultiCC 启动时会自动清理它的旧安装。

**系统支持（分层实现）**：macOS 11 是下限，新系统自动用更好的实现，旧系统退回兼容实现，同一个 agent 程序在运行时自己判断。
- `$MCU status` 里的 `platform` 字段说明本机情况：`os`、`captureBackends`（截屏实现，按优先级；macOS 14+ 为 `screencapturekit` 进程内截屏，失败自动退回 `screencapture`，回复里 `backend`/`fellBackFrom` 说明实际用了哪个）、`settingsApp` 与 `screenRecordingPane`。
- **引导用户去开权限时，照 `platform.settingsApp` + 对应面板名说**，不要写死：macOS 13+ 是「系统设置 → 隐私与安全性」，macOS 11/12 是「系统偏好设置 → 安全性与隐私 → 隐私」（先点左下角锁解锁）；屏幕录制面板在 13+ 叫「屏幕与系统录音」、11/12 叫「屏幕录制」。
- 元素操作、点击、键盘、Esc 急停在 11–15 上用的是同一套公共接口，没有分层。
- agent 由安装脚本在本机编译（需 Xcode 命令行工具）；老系统的编译器会自动略过只有新系统才有的那部分代码。

**先确认是否真的需要本技能：**
- 网页/浏览器 → 用 CDP 浏览器技能（9222 自动化 Chrome、browser-act），更稳更省 token
- 读写文件、调 API、跑脚本 → 直接用内置工具
- 只有目标是**无 API 的本地 GUI App**（微信、飞书、Figma、模拟器等）才往下走

---

## 统一入口：scripts/mcu.sh

```bash
MCU=<skill_dir>/scripts/mcu.sh
$MCU backend     # agent = 走 MultiCC Agent；legacy: <原因> = 退回 cliclick 链（只有坐标操作）
```

### 首选：一等 Router MCP 工具 & 按元素操作（agent，移植自 Peekaboo）

如果当前会话已挂载 `multicc_router` MCP，**只读查屏 / 查窗口 / 截屏优先直接调 MCP 工具**，连 shell 都不用起：
- `desktop_inspect(action="status" | "displays" | "windows", app?, on_screen_only?)` — 走 `MultiCC Agent` 查在线显示器、应用窗口标题与位置（彻底替代 `osascript`）。
- `desktop_snap(path?, display_id?, display_index?, rect?)` — 走 `MultiCC Agent` 截屏（缺省自动落盘 `~/.multicc/assist/<session>/snap_<ts>.png`）。

命令行交互则统一走 `$MCU`：

```bash
$MCU displays               # 列出全部在线显示器（displayId / index / 逻辑与像素尺寸）
$MCU windows "Google Chrome" # 列出指定 App 的所有窗口标题、可见性与坐标（--on-screen 只看当前桌面可见）
$MCU see 飞书                # 列出该 App 前台窗口的可操作元素（App 名 / bundle id / pid:N；缺省=当前前台 App）
# snapshot ps1_… app=飞书 pid=123 window="…"
# elem_4 button "发送" @812,640 64x32
# elem_7 textfield "搜索" value="" @120,80 300x28
$MCU click-el elem_4      # 优先 AXPress：不移动鼠标、不抢前台；不支持时才真点坐标
$MCU set elem_7 关键词     # 直接写入输入框的值（读回确认）
$MCU type-el elem_7 你好   # 先聚焦再逐字输入（需要触发输入法/联想时用它）
$MCU click-text 发送       # 按文字匹配最近一次 see 里的元素
$MCU press cmd+shift+g    # 组合键；press return 3 = 连按 3 次
```

规则（照做，否则会被 agent 拒绝）：
- **一次 see 只能驱动一次操作**：任何点击/输入后，界面可能已变，下一步前必须重新 `see`（元素编号只对当次有效，10 分钟过期；窗口被移动会自动修正，被缩放则判过期）。
- 截图用来看，元素编号用来点；只有 see 不到的地方（画布、游戏、图片里的按钮）才退回 `snap` + `click X Y`。
- 输出里 `truncated=` 表示元素太多被截断，用 `see --json` 看全量或先把目标区域操作到更简单的界面。

### 回复怎么读
每个操作回 JSON：
- `"outcome":"refused","dispatched":"none"`：**什么都没发出去**。看 `reason`：
  - `stale` / `not-found` → 重新 see；`timeout` / `busy`（别的会话正在用电脑）→ 稍后重试
  - `user-stopped` → **用户按了 Esc 叫停**：立即停手、向用户说明做到哪一步并询问；只有用户明确说继续，才运行 `$MCU resume`
  - `screen-locked` → 屏幕锁着，输入会打进登录密码框：**先跑 `$MCU unlock` 自动解锁，再重试一次**；若 unlock 回 `no-password`（钥匙串里没存锁屏密码）→ 告诉用户在 Air 全局设置 › macOS 电源卡里打开「允许自动解锁」，填一次登录密码（只存本机钥匙串，存好之后不再问）
  - unlock 回 `password-needs-authorization`（钥匙串里有密码，但 macOS 还没被允许让 Agent 读它）→ **不要重试**（`retrySafe:false`），锁屏上那个授权框点不到：告诉用户在 Air 全局设置 › macOS 电源卡的「允许自动解锁」里按一次「确认授权」并按弹框里的「始终允许」（屏幕解锁时才有意义）。`password-unreadable` 是读取本身失败，可以重试一次；仍不行就报告用户
  - `protected-app`（系统设置 / 密码弹窗 / 钥匙串）→ 这类必须用户亲手操作，告诉用户
  - `terminal`（往终端/VS Code 打字 = 执行 shell）→ 用你自己的 shell 工具；确需操作须征得用户同意
  - `system-surface`（控制中心/通知中心/Spotlight 等）→ 确有必要才加 allowSystem（`agent call` JSON）
- `"outcome":"dispatched_unverified"` / `"confirmed_change"`：已送达。**不要盲目重试**，先 see 或 snap 看结果。
- `"outcome":"indeterminate"`：可能已执行也可能没有，先看屏幕再决定。

### 安全机制（agent 自带）
- **停止本机操作**：用户想停时，在聊天点输入框旁的 ■ 停止按钮即可（等价于以前的 Esc 急停，不需要任何额外权限）。**Esc 急停是可选加分项**：只有在用户已经给 Agent 授权过输入监控（老版本留下的）时才生效；agent 不再请求也不提醒这个权限。操作中或刚操作完 20 秒内按 Esc，agent 立即停止并拒绝后续输入，直到 resume。`status` 里 `escMonitor:false` 表示 Esc 没装上——不要引导用户去开输入监控。
- **一次一个会话**：同一时间只有一个 MultiCC 会话能操作键鼠（最后操作后保持 2 分钟，`$MCU release` 可提前释放）。
- 锁屏下普通操作一律拒绝，但 `$MCU unlock` 是唯一特例（用钥匙串密码自动解锁，走原生验证）；系统设置、密码弹窗、钥匙串仍拒绝；终端里打字需要用户同意。

### 坐标操作（agent / legacy 都可用）

| 命令 | 作用 |
|------|------|
| `$MCU [--agent-only] snap /tmp/s.png [--display ID \| --display-index N]` | 截主屏或指定显示器，**已缩到逻辑分辨率**；主屏图上坐标可直接点击，**副屏点击坐标 = `(displayOriginX + x, displayOriginY + y)`**（见输出的 `display_origin=OX,OY` 或 `desktop_snap` 返回字段）；加 `--agent-only` 时严禁回退原生 `screencapture`/`osascript` |
| `$MCU [--agent-only] snap /tmp/s.png W H x y` | 截图后裁剪（省 token）；主屏点击坐标 = 图内坐标 + `(x, y)`，副屏再叠加上 `displayOrigin` |
| `$MCU [--agent-only] snap-hires /absolute/detail.png W H X Y` | 在源头截取逻辑选区，保留原生像素；图内坐标需按下方公式换算（副屏叠加 `displayOrigin`） |
| `$MCU click X Y` / `dclick` / `rclick` / `move` | 鼠标操作（逻辑坐标） |
| `$MCU scroll X Y N` | 滚动，N<0 向下、N>0 向上；聊天类 App 必须用它，别用键盘 |
| `$MCU type 文本` | 输入到当前焦点，中文直接可用 |

### 局部清晰化（AI 看不清小字 / 小按钮时）

先用全屏 `snap` 或 `see` 确定选区，再从源头重新获取：

```bash
$MCU snap-hires /absolute/assist/detail.png 400 240 100 80
# logical origin=100,80 size=400x240; pixels=800x480（Retina 示例）
```

`W H X Y` 均为主屏逻辑点；Agent 的 ScreenCaptureKit sourceRect / legacy 的 screencapture -R 会在原图缩小或有损压缩之前截取。保留原生像素，绝不从全屏 JPEG 或聊天缩略图放大推算细节。

图上像素 `(px,py)` 映射为 `X + px×W/PW, Y + py×H/PH`；归一化标注 `(u,v)` 映射为 `X + u×W, Y + v×H`。PW/PH 取命令打印的实际像素尺寸。不要把 Retina 图像像素直接当点击坐标。截图求助保存在 `~/.multicc/assist/$MULTICC_SESSION_ID/`，记录起点和逻辑范围；执行前重拍确认界面没有变化。

需要人动手时，按 `../multicc-human-assist/SKILL.md` 使用屏幕入口的「⛶」框选清晰化；它会重新从源图裁剪并实时更新，坐标映射由产品处理。

**backend 不是 agent 时**：
- `not installed`：MultiCC 每次启动会自动安装/更新 agent（发行包自带预编译程序；源码运行时需要 Xcode 命令行工具）。原因看 MultiCC 日志里的 `[multicc-agent]` 行；用户卸载过（`install-agent.sh uninstall`）则不会自动装回，需在 MultiCC 目录手动跑 `scripts/install-agent.sh install`。
- `lacks ... grant`：让用户在 Mac 上打开「设置 → 电脑与电源 → 屏幕录制与远程控制」，按提示给 **MultiCC Agent** 开启辅助功能和屏幕录制。若系统列表中找不到 Agent，点「+」添加引导里显示的 App，授权后回到引导点击「重启 Agent 并重新检测」。
- 报 `not installed` / `not running`，但 `~/Applications/MultiCC Agent.app` 明明在：多半是二进制丢了执行位（老版安装脚本复制预编译程序的现场），每一次调用都会失败。**别手工 chmod**，让用户重启一次 MultiCC —— 启动时会自己重跑安装脚本修好（`[multicc-agent] install (not-executable)`）；不方便重启就在 MultiCC 目录跑 `scripts/install-agent.sh install`。修完 `$MCU status` 应当能回话。
- 当下仍可用 legacy：先跑 `bash <skill_dir>/scripts/init.sh`（检查依赖、打印进程名），授权问题用 **computer-use-permissions** 技能。legacy 没有 see/元素操作，也没有上面的安全机制。

> 多显示器只保证主屏坐标。

## 感知-行动循环

```
1. $MCU see <App>（首选）或 $MCU snap 截图 → Read（优先裁剪）
2. 选目标：元素编号（`$MCU see`）> 截图坐标；Agent 可用时禁止裸调 `osascript` / `System Events`
3. 执行一次操作，读回复的 outcome
4. sleep 0.3~1.5s 等渲染 → 再 see / snap 确认
5. 重复直到完成
```

---

## 进阶能力（批处理 / 人机共驾 / 零上下文填密 / 虚拟屏 / 验收 Gate）

```bash
# 单次往返执行多步动作（内置物理鼠标移动检测，用户一动鼠标自动让权返回 user-takeover）
$MCU batch '[{"op":"click","x":420,"y":300,"overlay":true},{"op":"wait","ms":200},{"op":"type","text":"hello"}]'
$MCU batch --file /tmp/steps.json

# 屏幕轻量透明叠加层（不抢焦点、点击穿透，高亮目标框并显示意图提示）
$MCU overlay 400 260 120 40 "点击发送" 900

# 零上下文从 MultiCC 保险箱直接输入密钥或 RFC 6238 TOTP 动态验证码（值/种子/验证码均不进入 LLM 上下文、不回显）
$MCU type-secret MY_APP_PASSWORD [--totp]
$MCU set-secret elem_7 MY_APP_PASSWORD [--totp]

# 确定性环境态验收 Gate（退出码 0 仅当全部检查通过）
$MCU verify --front-app Feishu --title "工作台" --element "发送" --file /tmp/export.csv

# 离屏虚拟显示器（macOS，动态加载 CGVirtualDisplay；配合 snap 的 displayId 定向截屏；详见 docs/design/background-desktop-isolation-adr.md）
$MCU vdisplay-create 1440 900 "MultiCC Virtual"
$MCU vdisplay-list
$MCU vdisplay-destroy [DISPLAY_ID]
```

- **物理鼠标让权（`user-takeover`）**：Agent 持租约连续执行期间若检测到用户真实移动鼠标超过 24pt，会立即停手并置位 `user-takeover`（无需输入监控权限）；收到 `user-takeover` 时与 `user-stopped` 同等对待，停手询问用户确认后再 `$MCU resume`。
- **外部策略文件（`~/.multicc/desktop-policy.json` 或 `MULTICC_DESKTOP_POLICY_PATH`）**：支持 `allowedApps`、`blockedApps`、`blockedOps`、`yieldOnMouseMove`、`autoOverlay`，在 Agent 侧于 LLM 外部强制执行，命中的操作返回 `policy-blocked`。

---

## 按键（legacy）

agent 下用 `$MCU press cmd+shift+g` / `$MCU press return`，下面是没有 agent 时的 cliclick 写法。

```bash
cliclick kp:return   kp:esc   kp:tab   kp:delete   kp:arrow-down   kp:page-down
```

> ⚠️ `kp:` 只收特殊键名；普通字母必须用 `t:`（`kp:g`、`kp:cmd-w` 都会报 Invalid key）。
> 组合键要拆成修饰键按下/抬起：⌘⇧G = `cliclick kd:cmd kd:shift t:G ku:shift ku:cmd`；
> ⌘V = `cliclick kd:cmd t:v ku:cmd`。中文/路径输入走剪贴板 + ⌘V 最稳。

---

## 激活应用（仅 legacy，Agent 可用时勿裸调 `osascript`）

```bash
osascript -e 'tell application "Feishu" to activate'
sleep 0.8
```

进程名必须用系统名，初始化时已打印进程列表。常见易错对：
- 飞书 → `Feishu`（不是 `Lark`）
- 微信 → `WeChat`

> ⚠️ 不要用 `set frontmost to true`——会报错 -10006。
> `activate` 已足够，如需置前可加 `set bounds of front window to {…}`。

---

## 点击 UI 元素（仅 legacy，Agent 下优先 `$MCU see` + `click-el`）

比截图估坐标更可靠的方式：通过 Accessibility 元素名直接点击。

```bash
# 按名称点击按钮
osascript -e 'tell application "System Events" to tell process "App" to click button "OK" of window 1'

# 先查有哪些可点元素
osascript -e 'tell application "System Events" to tell process "App" to get every UI element of window 1'
```

---

## 等待窗口就绪（仅 legacy，Agent 下用 `$MCU see` 轮询）

```bash
osascript << 'EOF'
tell application "App" to activate
tell application "System Events"
    tell process "App"
        set w to 0
        repeat until (count of windows) > 0 or w > 10
            delay 0.3
            set w to w + 0.3
        end repeat
    end tell
end tell
EOF
```

> 授权失效排查：`$MCU status` 显示 accessibility/screenRecording 为 false，而系统设置里开关是开的——说明 agent 被重签过（ad-hoc 签名时每次重编都会这样）。**关再开没用**，要在列表里选中 MultiCC Agent 点 − 删掉再 + 加回（或 `tccutil reset Accessibility com.multicc.agent` 后重开）。本机用 Developer ID 签名后重编不再失效。
