<p align="center">
  <img src="public/icon.svg" width="120" height="120" alt="MultiCC Logo" />
</p>

<h1 align="center">MultiCC</h1>

<p align="center">
  <strong>你自己的 Super Agent，从目标推进到交付。</strong>
</p>

<p align="center">
  <em>把编程智能体、任务上下文、记忆和工具组织起来的开源、自托管工作台。<br/>
  协调执行、收集结果、持续推进；需要人介入时，再从电脑或手机接手。</em>
</p>

<p align="center">
  <a href="#super-agent-如何完成工作">Super Agent 工作流</a> &bull;
  <a href="#下载-multicc"><strong>下载安装</strong></a> &bull;
  <a href="README.md">English README</a>
</p>

---

## Super Agent 如何完成工作

**把你已经在用的编程智能体，组织成能够协作交付的工作系统。** MultiCC 将 Claude Code、Codex 等支持的引擎与任务历史、分层记忆、工具、后台执行和可检查的产物连接起来。你在自己的电脑或服务器上运行它，从桌面或手机跟进。

```mermaid
flowchart LR
    G[你的目标] --> T[任务上下文与记忆]
    T --> A[智能体与工具执行]
    A --> D[派发独立工作]
    D --> R[收集结果]
    A --> R
    A --> H[需要时向人求助]
    H --> A
    R --> O[检查文件、报告与代码]
```

| 从目标出发 | 推进到可检查的结果 |
|---|---|
| **规划与派发** | 让 Commander 协调，或直接开始一项任务；将独立工作派给其他智能体，再收集结果。 |
| **带上相关上下文** | 任务历史、分层记忆和按需检索，将此前的决定及来源带入当前工作。 |
| **调用工具执行** | 配置浏览器、桌面、命令行和外部服务集成，在实际环境里操作。 |
| **等待后继续** | 后台命令、异步派发、回调和轮询等待将结果带回；定时任务与内部事件触发器支持重复工作。 |
| **检查交付** | 查看报告、文件、预览与代码差异；独立工作区隔离并行修改，再检查和集成。 |

**可以从这个目标开始：**“调查这个仓库的上手问题，结合我们之前的决定提出修复方案，需要时派发独立审查，最后给我修改与相关验证结果。”

在聊天消息中输入 `@` 可以选择虚拟员工，例如 `@程序员 咨询代码问题`。会话会识别员工并通过双向派发创建其独立任务，收到结果后再向你反馈。员工名称后请使用空格或标点；同名员工需先修改名称以区分。

规划和执行由所选智能体承担，MultiCC 提供协调与连续性。独立任务工作区可并行；同一会话壳里的任务共用工作区、串行执行。主机与 MultiCC 服务需要持续运行，模型和外部服务费用取决于所用配置。

**→ [Super Agent 工作流、实现依据与当前边界](docs/super-agent.md)**

## 多电脑管理

在 **控制台 → 多电脑** 连接自己管理的电脑，即可在网页或 App 中切换各台电脑的任务目录和电脑设置。远程页面持续显示操作目标；草稿、任务缓存、账号和保险箱按电脑隔离，每条连接都能单独撤销授权。

两台电脑都需安装 v2.16.0 或更新版本，手机需安装新版 App，并使用入口电脑能够访问的目标地址。升级后请手动重启各台电脑的服务。详见[多电脑连接、授权与使用限制](docs/multi-computer-management.md)。

## 下载 MultiCC

**不想使用命令行？下载桌面版，安装后打开应用即可启动 MultiCC。** 桌面版包含服务端和界面，无需另装 Node.js。

### 桌面版

| 系统 | 适用设备 | 安装包 |
|---|---|---|
| macOS 13+ | Apple 芯片（M1／M2／M3／M4 等） | [下载 DMG](https://github.com/lsjwzh/MultiCC/releases/download/v2.27.31/multicc-desktop-2.27.31-macos-arm64.dmg) |
| macOS 13+ | Intel 芯片 | [下载 DMG](https://github.com/lsjwzh/MultiCC/releases/download/v2.27.31/multicc-desktop-2.27.31-macos-x64.dmg) |
| Windows | 64 位 Intel／AMD | [下载安装程序](https://github.com/lsjwzh/MultiCC/releases/download/v2.27.31/multicc-desktop-2.27.31-windows-x64.exe) |
| Linux | 64 位 Intel／AMD，通用发行版 | [下载 AppImage](https://github.com/lsjwzh/MultiCC/releases/download/v2.27.31/multicc-desktop-2.27.31-linux-x64.AppImage) |
| Linux | 64 位 Intel／AMD，Debian／Ubuntu | [下载 DEB](https://github.com/lsjwzh/MultiCC/releases/download/v2.27.31/multicc-desktop-2.27.31-linux-x64.deb) |

### 手机 App

手机 App 连接你自己的 MultiCC 服务端。请先安装桌面版或部署 Rust 服务。[生产服务部署](docs/gateway.md)

| 系统 | 下载入口 |
|---|---|
| Android | [下载官方签名 APK](https://github.com/lsjwzh/MultiCC/releases/download/v2.27.31/multicc.apk) |
| iPhone／iPad | [前往 App Store](https://apps.apple.com/app/id6807642727)（商店版本以 Apple 审核进度为准） |

<details>
<summary>兼容桌面管理的独立包下载（含 macOS 11–12）</summary>

独立版自带 Node.js，可通过[一行命令安装](#快速上手)，也可手动下载：

| 系统 | 架构 | 独立包 |
|---|---|---|
| macOS 11+ | Apple 芯片 | [下载](https://github.com/lsjwzh/MultiCC/releases/download/v2.27.31/multicc-standalone-2.27.31-darwin-arm64.tar.gz) |
| macOS 11+ | Intel | [下载](https://github.com/lsjwzh/MultiCC/releases/download/v2.27.31/multicc-standalone-2.27.31-darwin-x64.tar.gz) |
| Linux | x64 | [下载](https://github.com/lsjwzh/MultiCC/releases/download/v2.27.31/multicc-standalone-2.27.31-linux-x64.tar.gz) |
| Linux | ARM64 | [下载](https://github.com/lsjwzh/MultiCC/releases/download/v2.27.31/multicc-standalone-2.27.31-linux-arm64.tar.gz) |
| Windows | x64 | [下载](https://github.com/lsjwzh/MultiCC/releases/download/v2.27.31/multicc-standalone-2.27.31-win32-x64.zip) |

</details>

当前桌面版与独立版：**v2.27.31**。校验文件、历史版本和签名说明见 [Releases](https://github.com/lsjwzh/MultiCC/releases)；[下载 SHA-256 清单](https://github.com/lsjwzh/MultiCC/releases/download/v2.27.31/SHA256SUMS.txt)。[桌面版安装说明](docs/desktop.md)。

> 这是一份**中文导引**，不是英文 README 的逐句翻译。完整的技术细节都在 [`docs/`](docs/) 下的分主题文档里（中英混合，逐步补全）。

## 按你的任务选择用法

| 你需要做的事 | MultiCC 提供的支持 |
|---|---|
| 协调一个较大的目标 | Commander 与跨会话派发，将任务历史、记忆和结果保留在工作流程中 |
| 同时推进多项代码修改 | 独立任务工作区、可检查的差异和带语法检查的合并流程；冲突仍需解决 |
| 换个智能体接着做 | 同一任务与工作区中的引擎切换，通过可见摘要交接 |
| 等构建或外部结果 | 后台命令、定时任务、条件等待和结果回流 |
| 离开电脑后继续跟进 | 网页或手机 App 访问同一任务，在支持的主机上远程接手 |

支持的引擎包括 **Claude Code、Codex、OpenCode、ZCode、Kimi Code、Qoder、WorkBuddy、DSH、Gemini CLI、Command Code、Grok、pi 和 Antigravity（`agy`）**。模型与线路、子代理路由、记忆、语音和 IM 桥接服务于这些工作流程，详见[完整功能目录](docs/features.md)。

<a id="核心卖点多-cli-同上下文切换"></a>

## 换个引擎，接着同一任务做

你已经和 Claude Code 聊了三个小时做重构。这时你想让 Codex 给个第二意见，或者 Anthropic 额度用完了，又或者接下来那段机械活儿用 GLM 更便宜。

通常这意味着：开新终端、开新会话、把来龙去脉再讲一遍。

在 MultiCC 里这是一次点击。**对话是你的**，CLI 只是当前驱动它的引擎。

<details>
<summary>交接范围、切回原会话与引擎安装</summary>

### 切过去时，什么会带走

MultiCC **不会**把一家厂商的对话记录翻译成另一家的格式——那种做法的信息损失无法审计。它的做法是：在 CLI 支持的情况下保留**各自的原生会话**，会话之间的连续性由一份**有界的、纯可见文本的 checkpoint** 提供。

| ✅ 会带走 | ❌ 不会带走 |
|---|---|
| 最近 16 条消息 / 12000 字符以内的可见对话 | 源 CLI 的隐藏内部状态 |
| 任务状态：目标、阶段、最新摘要 | 另一家厂商的 system prompt、缓存推理 |
| Git 快照：HEAD、分支、工作区改动 | 源 CLI 从未打印出来的任何东西 |
| 你的工作目录和 git worktree（不变） | |

接收方 CLI 会在 prompt 里被明确告知：**不要声称自己能访问源 CLI 的隐藏状态**。

### 切回来时，会接着原来的会话

每个 CLI 都记着自己的原生会话 id、模型、思考强度、provider、子 agent 路由。Claude → Codex → Claude 切回来，回到的是**那个已经存在的 Claude 会话**，并补上一份涵盖这期间发生了什么的新 checkpoint —— 而不是一张白纸。想要白纸就传 `fresh: true`。

清空对话会同时作废所有引擎的原生会话，所以切换永远不会把你刚删掉的上下文又捞回来。

### 缺哪个 CLI，切换弹窗里一键装

切换弹窗显示已安装的引擎和已保存的会话，并在支持时提供安装入口。ZCode 的 CLI 内置在其桌面版里。各引擎的登录、模型和线路能力不同，以选中引擎后显示的选项为准。

**→ 完整说明：[Multi-CLI switching](docs/cli-switching.md)**

</details>

> 多 CLI 切换只适用于**聊天（chat）会话**。终端会话创建时用的哪个 CLI 就固定是哪个。

---

## Air 控制台

以下截图于 2026-10-31 使用 v2.13.1 当前源码更新，展示真实 Web 界面与隔离的示例数据，不代表真实任务执行或账号活动。手机图是响应式网页，不是 Flutter App 截图。[素材与重拍说明](docs/images/README.md)。

`/air` 是 MultiCC 的主界面——`/` 和旧的 `/manage` 现在都重定向到这里。**任务，而不是角色，才是干活的单位**：你描述要做成的事，每个任务保留自己的身份、执行上下文和历史。同一会话壳里的任务共用工作区，独立任务工作区提供隔离。

![Air 控制台：目录与任务一览](docs/images/air-tasks.png)

- **目录首页** —— 所有登记过的仓库、它们的任务和会话一屏可见
- **新任务输入框** —— 描述目标，选 CLI / 线路 / 模型（会记住你上次的选择），任务即建即跑
- **全文历史搜索** —— 搜任务标题、摘要或完整聊天记录，结果按相关性排序并高亮
- **工作区切换** —— 用工作区选择器或 ⌘K / Ctrl+K 切换，拖动目录保存顺序
- **代码与 Worktree** —— 同一张卡查看 Git 状态与工作区生命周期；任务清单支持筛选、排序与分页
- **交付状态** —— 直接看到未提交文件和等待合并的提交
- **内置设置** —— 模型线路、官方账号、跨设备共享、工作区回收、AI Assistant 与电脑设置，不用离开 Air
- **定时任务** —— cron 式循环工作，绑定固定的 Air 任务
- **屏幕控制** —— 点击桌面网页侧栏底部「设置」旁的显示器图标，或从手机网页、App 顶栏打开当前电脑的屏幕。无需先建任务，默认只看，需要操作时再开启控制。
- **任务置顶** —— 最多置顶五个任务到顶部标签栏（移动端与 App 里在侧栏顶部）
- **输入目标** —— 在全量历史索引里用 ◎ 查看并切换下一条消息落到哪个任务；进行中的轮次会持久排队不丢
- **归属控制** —— 就地接受或驳回 AI Assistant 的任务归属建议、手动重归整轮，或把它拆成一条持久的独立续接

**→ 首启引导、任务图谱、记忆图谱、控制台各页：[Features](docs/features.md)**

---

## 接手一步，再让智能体继续

任务可能走到只有你能完成的一步：确认登录、判断画面，或亲手完成一次桌面操作。MultiCC 让任务对话和受控电脑的屏幕出现在同一个工作台，电脑和手机都能访问。

1. **交给智能体一项任务。** 任务保留自己的对话上下文；独立任务工作区隔离代码修改，同一会话壳里的任务共用工作区。
2. **收到具体的求助。** 智能体说明卡在哪里，并可提供远程操作链接或待标注截图。
3. **接手需要你做的那一步。** 从聊天打开电脑屏幕，点击或输入；完成后关闭远程操作，在任务里回复。
4. **继续做到有结果。** 智能体检查新状态，接着完成任务；你检查产物，代码任务还应检查差异和相关测试。

远程桌面需要受控电脑安装桌面 Agent 并获得系统授权。macOS 使用 MultiCC Agent；Linux 需要 X11 及对应 Agent；当前不支持 Windows 桌面控制和 Wayland。电脑与 MultiCC 服务须保持运行，手机通过已鉴权的局域网地址或隧道连接。**远程操作完成后，还需在聊天里回复，智能体才继续。**

**→ [快速上手](#快速上手) · [人机协助流程](skills/multicc-human-assist/SKILL.md) · [主机组件与授权](skills/multicc-computer-use/SKILL.md)**

## 还有什么

| | |
|---|---|
| 🧵 **独立工作并行** | 独立任务工作区隔离代码修改；同一会话壳里的任务共用工作区、串行执行。检查差异后经带语法校验的流程合并，交叉修改仍可能冲突。 |
| 📋 **任务板绑定会话** | 每个任务拥有独立的隐藏聊天会话，实时台账、稳定短码 `#CODE`、取消/清理/归档释放全套生命周期；任务聊天视图与普通会话同一套渲染器。 |
| 🕸️ **任务图谱与记忆图谱** | Air 控制台原生视图：任务父子 / 分组 / 合并关系的关联网络，以及跨任务的记忆网络。 |
| 🤖 **AI Assistant (aux)** | 意图分类、任务归属、自动推进的核心服务，控制台里有独立的设置页和运行记录（轻量 flash 级模型即可）。 |
| 🪜 **任务归属阶梯** | 每条来信按递进的证据链匹配到对应任务，每个判定都写入可审计、可覆写的持久日志。 |
| ♻️ **Auto Provider 与 Jev** | 支持顺序故障切换，或按请求难度选择不同线路与模型档位；在首字节或工具副作用前判定，评估失败按设定回退。 |
| 🔍 **智能路由可审计** | 自动路由的消息带「详情」面板（概览、请求、响应、原始 JSON），可看到每次路由决策的依据；还可用 ↑/↓ 对下一次重新评估做一次性档位微调。 |
| 👨‍✈️ **Agent Commander** | 每个新目录自动播种一个「舰队指挥官」会话，协调专职兄弟会话，附带常用角色预设。 |
| ⏰ **持久定时消息** | 单次定时消息跨服务重启保留；重启时已过期的消息会继续发送。循环任务在定时任务页配置。 |
| 💤 **空闲任务 worktree 休眠** | 长时间空闲的任务绑定会话自动休眠，释放系统资源。 |
| 💸 **子代理独立线路** | 在运行配置中为支持的 Claude/Codex 子代理选择独立线路与模型，保存预设，也可同步为同类任务的默认值；实际费用取决于选用的服务商。 |
| 📱 **会话比客户端活得久** | 主机和服务持续运行时，关掉浏览器后仍能用手机接着聊；Mac 合盖运行需先完成本机设置，并持续联网。 |
| 🔀 **多账号与专用出口** | 管理 Claude/Codex 官方账号；支持的 Claude 模型转发可为各账号绑定不同代理身份。 |
| ☁️ **VPS 私人中转** | 在自己的 VPS 部署 MultiCC，再通过可撤销的 Provider 范围分享码给其他设备使用线路，不把上游凭据发给接收方。 |
| 🔋 **进程内电量守护** | 可选：靠电池且低于阈值时让主机休眠，配合「合盖继续运行」设置，休眠后锁定直到接电或手动重新布防。 |
| 🗣️ **语音，包括全双工** | 可以口述 prompt，也可以像打电话一样和 agent 实时语音对话（支持插话打断）。本地 ASR 用 sherpa-onnx SenseVoice，不走云端。 |
| 🔊 **语音播报任务完成** | 全双工语音模式下会播报已完成任务的身份，全程免手操作。 |
| 🔔 **它会来找你** | Web Push、Bark、Webhook，以及微信、飞书、Telegram、Discord、Slack 五个 IM 桥接。 |
| 🔗 **分享：快照 / Fleet / 中继令牌** | 会话快照链接（密码保护，直开聊天页）；跨实例 Fleet 分享（只读快照 + 可交互导入）；在控制台生成 relay token 安全外借访问或 provider 配置。 |
| 🌐 **隧道三件套** | Tailscale Funnel、花生壳、SakuraFrp 三种公网隧道，控制台里开关与监控。 |
| 🌐 **多端一个后端** | 桌面应用（macOS / Windows / Linux，Electron）、网页聊天、PWA、原生 Flutter App（Android / iOS）。 |

![Air 控制台里的 CLI 与 Provider 设置](docs/images/air-provider.png)

![Air 控制台的 AI Assistant 页](docs/images/aux-console.png)

---

## 快速上手

### 1. 安装

部署生产服务可构建根目录 Dockerfile，或在有 Rust、C/C++ 工具链和 libclang 的检出目录运行以下命令。先在服务环境设置 `ACCESS_TOKEN` 和持久化的 `MULTICC_DATA_DIR`。

```sh
make stage DESTDIR="$PWD/multicc-service"
HOST=127.0.0.1 ./multicc-service/bin/multicc-gateway serve --cwd "$PWD/multicc-service"
```

下面的版本化安装脚本用于带桌面管理功能的独立包。[生产部署与作业恢复](docs/gateway.md)

```bash
# macOS / Linux
curl -sSL https://raw.githubusercontent.com/lsjwzh/MultiCC/v2.27.31/install.sh | bash
```

```powershell
# Windows PowerShell
irm https://raw.githubusercontent.com/lsjwzh/MultiCC/v2.27.31/install.ps1 | iex
```

一行命令，没有任何参数：URL 里的 tag **就是**版本。脚本下载该版本的**独立包**——服务端 + 固定版本的 Node 运行时 + 全部生产依赖，一个压缩包；校验 SHA-256、解压到稳定的 `~/MultiCC`（Windows 为 `%USERPROFILE%\MultiCC`）、移除 macOS 下载隔离标记、生成 `ACCESS_TOKEN`、启动服务并自动打开浏览器，同时可选注册为登录自启（macOS `launchd` / Linux systemd user / Windows Startup）。命令结束时界面已经可用；全程不编译任何东西，**目标机器不需要 Node、npm、Homebrew、Visual Studio 或 Xcode**。MultiCC 运行时需要可用的 `git`（每个会话都有独立 worktree）；安装器会检查并在缺失时给出对应平台的最短修复方法。

<details>
<summary>安装参数，以及从源码运行</summary>

```bash
# 装到别处（默认 ~/MultiCC），并跳过开机自启的询问
curl -sSL .../install.sh | bash -s -- --dir /opt/multicc --no-service

# 总是装最新 release，而不是 URL 里那个 tag
curl -sSL .../install.sh | bash -s -- --version latest

# 用已经下载好的包安装
curl -sSL .../install.sh | bash -s -- --from ./multicc-standalone-2.27.22-darwin-arm64.tar.gz

# 服务器/自动化环境：装好但不启动，或启动但不打开浏览器
curl -sSL .../install.sh | bash -s -- --no-start
curl -sSL .../install.sh | bash -s -- --no-open

# 机器上还有一份独立包之前的旧安装、而且不在这次要装的目录里
# （最早的安装器把 MultiCC 装在它当时被运行的目录）
curl -sSL .../install.sh | bash -s -- --adopt-data "$HOME/MultiCC"
```

Windows 对应参数为 `-InstallDir`、`-Version`、`-From`、`-AccessToken`、
`-Port`、`-Yes`、`-NoData`、`-AdoptData`、`-NoService`、`-NoStart`、`-NoOpen`。
需要传参数时先下载
`install.ps1` 再执行；日常安装仍然只需上面的无参数一行命令。

独立包之前的旧安装如果就在要装的目录上，会被**原地升级**：停下来、整棵目录留作备份、设置和数据搬进新数据目录。如果它在别处，则只报告、原样不动——没人回答时不会从一个你没指定的目录里拷任何东西——用 `--adopt-data <path>` 可以把它的会话、聊天历史和 memories 拷进来，原件保持不动。

从源码检出运行 Rust 网关时，先安装 Rust、C/C++ 工具链和 libclang，在部署环境中配置 `ACCESS_TOKEN` 和可写的 `MULTICC_DATA_DIR`。

```bash
git clone https://github.com/lsjwzh/MultiCC.git
cd MultiCC
cargo build --locked --release --manifest-path native/Cargo.toml --target-dir native/target
native/target/release/multicc-gateway serve --cwd .
```

构建后可直接执行 `native/target/release/multicc-gateway serve --cwd . --no-node`。当前纯 Rust 入口的接口覆盖率和缺失项见[迁移验收记录](docs/rust-migration/production-entry-2026-11-24.md)。

</details>

**前置要求**：可用的 `git`、`tmux`（仅终端模式需要）、以及至少一个已登录的编程 CLI 在 `PATH` 上。Node.js **不需要**——包里自带。

<details>
<summary><strong>不想碰终端？直接装桌面版</strong>（macOS / Windows / Linux）</summary>

MultiCC 同时是一个普通的桌面应用——双击图标，后端和界面就在本机自动起来。
不需要 Node、不需要命令行、不需要记住端口。

1. 在上方 **[桌面版下载列表](#桌面版)** 选择对应系统与芯片的安装包：
   `multicc-desktop-<版本>-macos-arm64/x64.dmg`、`-windows-x64.exe`、或
   `-linux-x64.AppImage` / `.deb`（每个包旁有 `.sha256` 校验文件，`SHA256SUMS.txt` 汇总全部）。
2. 打开应用：先显示启动页，后端在本机回环端口就绪后自动进入主界面。
3. 数据、配置、日志都在各平台标准的用户数据目录里，更新就是下载新的安装包覆盖。

老 Mac 装不了桌面版时（Electron 壳要求 macOS 13+，Homebrew 也早已停止给 Intel 供应
bottle），用上面那行安装命令即可——桌面版和安装脚本发的**是同一棵独立包**，只是一个多了
窗口。它支持 macOS 11+（含 Intel 的 Mac Pro 2013 等），文件名
`multicc-standalone-<版本>-darwin-x64.tar.gz`。

稳定版已提供桌面安装包；开发者也可以用 `npm run desktop:dev` 从源码运行。

**→ 安装、首次启动、启动失败处理、数据与日志位置、安全模型、签名状态：[桌面版文档](docs/desktop.md)**
**→ 老机器 / 没有 Node 的机器：[独立版文档](docs/standalone.md)**

</details>

Android APK 只在发布 `vX.Y.Z` tag 时由 GitHub release workflow 构建一次，
使用项目统一的发布密钥签名，并上传到该精确版本的 GitHub Release。
`/manage` 的 **APK 区域**（现位于 Air 控制台的主机设置里）优先使用非空的本地 `public/multicc.apk`；本地没有时，
只提供与当前服务端 package 版本完全一致的 Release `multicc.apk`，不会回退到
`latest`。安装和 `./multicc update` 都不会构建 APK。从 v1.6.1 开始，每个稳定
release 都会附带签名 APK，远程兜底立即生效。同一个 Release 里还有
`install.sh` 下载的**独立包**、建立在它之上的桌面安装包，以及它们的校验文件
（`SHA256SUMS.txt` 覆盖全部）。

### 2. 启动

```bash
cd ~/MultiCC        # 安装脚本的默认目录（--dir 可以改）
./multicc start     # 从源码检出运行也是同一个命令
```

打开 **<http://localhost:3000>** —— 直接落在 **Air 控制台**（`/air`）。

> 安装器会生成 `ACCESS_TOKEN`；只要没有手工指定 `HOST` / `MULTICC_ALLOW_REMOTE`，MultiCC 就会自动监听 IPv4 局域网，同一 Wi-Fi 下可直接打开安装完成页给出的 LAN 地址并用该密码登录。它不会配置路由器端口映射或公网入口；公网访问请使用控制台内置的隧道（Tailscale Funnel / 花生壳 / SakuraFrp）。想保持仅本机访问时，设置 `HOST=127.0.0.1` 或 `MULTICC_ALLOW_REMOTE=0`。

### 3. 跑一个真实任务

1. 打开 `/air` 的**控制台**。首启引导分三步：配置模型与 AI Assistant、添加项目、开始任务。先准备 Provider 或 CLI 登录，再配置 **AI Assistant**；轻量 flash 级模型即可。
2. **添加工作区**，指向你的 Git 仓库；也可以从引导创建示例项目，先试一条只读任务。

   ![Air 首启配置卡](docs/images/air-first-run.png)
3. 点**新建任务**或展开底部输入框，描述目标：*「总结这个项目是干什么的，并列出三个风险最高的文件；先不要修改任何文件。」* **运行配置**里可选 CLI、线路、模型、思考强度及支持的子代理路由，并记住最近的选择。

   ![运行配置：引擎、线路、模型与子代理选项](docs/images/air-new-task.png)
4. 任务绑定一个聊天会话开始干活。打开它看实时记录；回答完从聊天头部打开**运行配置**换一个 CLI，再追问：*「你现在是另一个模型了——你同意刚才那个判断吗？」*

第二个 CLI 会收到有上限的近期可见对话、任务与 Git 状态摘要，仍在同一个分支和 worktree 上。切回去，第一个 CLI 会接着它自己的会话继续。

然后在手机上打开这台服务器可访问、已鉴权的地址，或使用 [Flutter App](docs/installation.md#build-the-flutter-app)，进入同一任务查看进展或回答问题。手机上的 `localhost` 指手机自身，应使用受控电脑的局域网地址或配置好的隧道。

体验桌面接手时，先安装并授权[主机 Agent](skills/multicc-computer-use/SKILL.md)，从聊天打开「屏幕」，确认能看到并操作目标桌面。智能体求助后，完成指定操作、关闭远程控制，再在任务中回复继续。此流程需要主机保持唤醒。

![手机宽度的 Air 界面](docs/images/air-mobile.png)

### 4. 后续更新

```bash
./multicc update           # 装最新 release，数据不受影响
./multicc update --check   # 只对比版本
```

独立版可在网页中升级，也可以运行上面的终端命令。两者都从官方仓库的 `main` 下载安装脚本，按选定的发布版本校验并安装对应平台的独立包。安装后继续使用当前用户的数据目录。

<details>
<summary>从源码检出运行（git 语义）</summary>

在源码检出里，`./multicc update` 是 更新 Git 代码、按锁文件构建 Rust 并重启：dev 渠道下它会先把改动 stash 成 `multicc-auto-update`，快进 `main`，再 pop 回来。`--force` 是给这样处理不了的情况准备的——pop 回来时和刚拉下来的代码冲突、stable 渠道的 `git checkout <tag>` 因为本地改动而拒绝、或者你的分支上有本地提交、不带参数的 `update` 只会说一句「nothing to update」。加上它就一定落到远端那份代码：工作区的全部改动（**包括未跟踪文件**）先备份进一个带标签的 `multicc-force-update-<时间戳>` stash，然后强制切换（dev 渠道是 `git reset --hard origin/main`，stable 渠道是 `git checkout -f <tag>`）。**不会删任何东西，但也不会自动恢复** —— 更新后你拿到的是一个干净的检出，本地改动请自己用 `git stash list` / `git stash pop` 取回。唯一的例外：stable 渠道下 `--force` 仍然只在有更新的 release 时才动手，已经在最新 tag 上时它会停下，并打印出让你手动执行的 `git checkout -f`。

也可以在网页里点：**Air 控制台左侧栏底部的版本号** → 弹窗显示当前版本、最新版本和一个「强制更新」勾选框 → 确认后 MultiCC 就在后台跑同一个更新，日志实时显示在弹窗里，跑完自动重启服务、服务回来后自动刷新页面。更新失败时弹窗会保留完整输出，并提供「强制更新重试」。

</details>

**→ 安装参数、`./multicc` 服务管理命令、systemd 配置、App 编译：[Installation](docs/installation.md)**

---

## 配置速览

所有配置都在同一个 env 文件里。用包装的话，它是每用户数据目录里的 `multicc.env`——`./multicc config path` 打印路径，`./multicc config set PORT 3000` 直接改；从源码检出运行则是仓库根目录的 `.env`。两种情况下安装脚本都会帮你写好 `ACCESS_TOKEN` 和 `PORT`。你明确指定的端口（`--port`、`PORT=…` 或 `config set PORT`）会被固定：被占用时启动直接失败并提示，不会悄悄换到下一个端口。

```env
PORT=3000
ACCESS_TOKEN=<安装脚本生成>

# 安装器生成密码后，未指定网络策略时会自动开放 IPv4 局域网。
# 强制只允许本机访问（二选一即可）：
# HOST=127.0.0.1
# MULTICC_ALLOW_REMOTE=0
```

来自本机回环地址的请求会跳过 `ACCESS_TOKEN` 校验。MultiCC 只提供**明文 HTTP**，不自己做 TLS —— 公网访问请用控制台内置的隧道（Tailscale Funnel / 花生壳 / SakuraFrp）、ngrok 或你自己的反向代理。

Provider、子 agent 路由、语音、TTS/ASR、通知都在 Air 控制台里配；底层环境变量见 **[Configuration](docs/configuration.md)**。

---

## 架构速览

```
    ┌──────────────┐  ┌──────────────┐  ┌──────────────┐  ┌──────────────┐
    │  桌面浏览器   │  │  手机 PWA    │  │  Flutter App │  │  微信 / IM   │
    │  （终端）     │  │  （聊天）    │  │ Android/iOS  │  │    桥接      │
    └──────┬───────┘  └──────┬───────┘  └──────┬───────┘  └──────┬───────┘
           │                 │                 │                 │
           ▼                 ▼                 ▼                 ▼
    ┌───────────────────────────────────────────────────────────────────┐
    │           MultiCC 服务端（Express + ws，带鉴权的局域网 HTTP）        │
    │  ┌────────────────────┐  ┌───────────────┐  ┌──────────────────┐  │
    │  │ tmux 后端          │  │ CLI 生成器     │  │ cli-switch       │  │
    │  │ （终端模式）        │  │ （聊天模式）    │  │ + 交接 checkpoint │  │
    │  └─────────┬──────────┘  └───────┬───────┘  └────────┬─────────┘  │
    │            ▼                     ▼                   ▼            │
    │      claude / codex …    CLI 适配器             各 CLI 原生        │
    │                          （stream-json、exec）   会话状态          │
    └───────────────────────────────────────────────────────────────────┘
                                     │
                    每会话独立 git worktree：multicc/<会话id>
```

关键决策：厂商对话记录永不互相翻译；权威对话与线路记录保留为可检查的本地文件，编排状态和可重建检索索引使用 SQLite，经打包的 Rust 驱动访问（`node:sqlite` 仅作为显式回退选项）；每个会话独占一个分支和 worktree；网络绑定默认 fail-closed。桌面版只是多了一个客户端，没有第二套 UI——它内嵌同一个服务端，从本机回环端口提供同一个网页。

**技术栈：** Node.js · Express · ws · Rust SQLite（通过 napi-rs 打包）· sherpa-onnx（本地 ASR）· cli-provider-router · chokidar · tmux · Flutter · Electron（桌面壳）。没有前端构建步骤——Web 客户端是纯 JavaScript。

**→ [Architecture](docs/architecture.md)**

---

## API

MultiCC 暴露完整的 REST + WebSocket API——会话、git、provider、语音、通知、任务板、分享、隧道全覆盖。

```bash
# 把一个正在进行的聊天切到另一个 CLI
curl -X POST "http://localhost:3000/api/sessions/$SESSION_ID/switch-cli" \
  -H 'Content-Type: application/json' -d '{"cli":"codex"}'
```

**→ [API reference](docs/api-reference.md)**

---

## 生态对比

那些**驾驭**官方 CLI 的项目（拉起并管理真实的 `claude` / `codex` 二进制，而不是重造它们）大致分三类：远程访问包装、Web IDE、多 agent 编排器。

**MultiCC 把 Super Agent 工作流放进同一个自托管工作台：**

- **围绕目标协调**——Commander、任务派发与异步结果回流
- **上下文与记忆**——任务历史、分层记忆和带来源的按需检索
- **工具与交付**——已配置的浏览器／桌面工具、后台任务、文件、预览与代码审查
- **需要时人机接手**——远程桌面、截图标注，以及回复后继续执行
- 跨支持的编程 CLI 的原位切换，附带有界交接 checkpoint
- **任务板绑定聊天会话**——每个任务自带私有聊天记录、短码和生命周期控制
- **定时消息**与**中继令牌远程分享**
- 与 agent 的**语音对语音**实时对话，外加免手操作的任务播报
- 经典语音输入走**本地 ASR**（sherpa-onnx SenseVoice）
- 五平台 **IM 桥接**，支持完整派发 + 回复
- 按会话的 **provider 与子 agent 路由**，精准控成本
- **原生桌面与手机 App**、PWA、终端、网页聊天共用一个后端，每个稳定版都带签名 APK

**较弱的地方：** 没有托管/云端方案、没有内置代码编辑器、设计上单用户——没有团队 RBAC。

[Magpie](https://github.com/yetone/magpie) 等模型与账号管理工具，在供应商、路由和会话能力上与 MultiCC 有重叠。MultiCC 更侧重围绕任务组织执行、隔离代码修改和人的介入，应按需要完成的工作流程选择。

下列横评为历史资料，不能证明某项功能目前仍然独占。调查范围：cc-switch、Ruflo、CLIProxyAPI、oh-my-claudecode、AionUi、vibe-kanban、cc-connect、CloudCLI、Superset、Orca、cockpit-tools——十一个同类，加上 MultiCC 本身，构成 12 项目横评。

**→ 完整 12 项目横评与逐项对比表：[How MultiCC compares](docs/ecosystem-comparison.md)**

---

## 常见问题

**有桌面版吗？**
有。macOS（dmg）、Windows（exe）、Linux（AppImage / deb）安装包都在 Releases 页。双击即用，后端和界面全部在本机自动启动，无需 Node 和终端。详见 **[桌面版文档](docs/desktop.md)**。

**老 Mac（比如 Mac Pro 2013）装不上桌面版，Node 也升不上去怎么办？**
用**独立版**：一行命令安装（`install.sh` 下载 `multicc-standalone-<版本>-darwin-x64.tar.gz`，也可以自己下载解压），Node 22 运行时、服务端和全部生产依赖都打包在内，不需要 Node、Homebrew、Xcode，也不需要编译原生模块，支持 macOS 11+ 的 Intel 与 Apple Silicon 机器；桌面版其实就是同一棵树外面加了个 Electron 壳。详见 **[独立版文档](docs/standalone.md)**。

**MultiCC 提供 HTTPS 吗？**
不提供。局域网直连仍是明文 HTTP；麦克风、PWA 安装这类需要安全上下文的功能，请在本机用 `http://localhost`，或者走一个真正终止 TLS 的隧道。

**「此浏览器不支持录音」怎么办？**
`MediaRecorder` 需要安全上下文。本机用 `http://localhost:3000`，远程用 Tailscale Funnel / ngrok。直接用 `http://<局域网IP>:3000` 在任何现代浏览器里都拿不到麦克风权限。

**不用 Claude Code 行不行？**
行。安装并登录任意一个支持的 CLI 即可。

**切换 CLI 会立刻消耗 token 吗？**
不会。checkpoint 是排队等待的，随你的**下一条消息**一起送出。所以切完又反悔，一分钱不花。

**端口被占用了？**
独立包用 `./multicc config set PORT 3001`，源码检出则在 `.env` 里换 `PORT`。自动顺延到下一个空闲端口只在开发模式（`NODE_ENV=development` / `MULTICC_DEV=true`）下发生。

**怎么更新？`update` 停下了 / 明明落后却说没得更新怎么办？**
`cd MultiCC && ./multicc update`；它停下来（stash pop 冲突、stable 渠道 checkout 被拒），或者你本地有提交、它只回一句「nothing to update」时，加 `--force`（`-f` 亦可）：

```bash
cd MultiCC && ./multicc update --force
```

它不会删东西——本地改动（含未跟踪文件）先进一个叫 `multicc-force-update-<时间戳>` 的 stash；但也**不会自动恢复**，更新后你拿到干净检出，改动用 `git stash list` / `git stash pop` 自己取回。更新末尾会重启服务。详见 **[后续更新](#4-后续更新)**。

**→ 完整 FAQ（英文）：[docs/faq.md](docs/faq.md)**

---

## 代理、多账号与 VPS 私人中转

- **主机代理**：优先使用明确配置的代理环境变量；macOS 没有显式变量时读取系统代理。本机回环通信保持直连。
- **多账号与不同出口**：在**设置 → 模型线路**管理官方账号。Claude 官方模型转发可绑定「Chrome 隔离出口启动器」插件里的身份：先在插件中为身份设置代理，再到各账号的**编辑 → 专用出口**绑定。不同身份需要不同的上游出口，才会得到不同公网 IP；不能据此承诺登录、续期、额度查询等全部网络活动都已隔离，详见[插件能力边界](plugins/chrome-proxy-launcher/README.md)。
- **自己的 VPS 中转**：在 VPS 安装 MultiCC、配置线路后，点 Provider 卡片的**共享到其他设备**。本地 MultiCC 从**更多连接方式 → 连接或共享另一台设备**导入分享码。接收方只拿到可撤销的 Provider 范围凭据，不会拿到上游 API Key 或 OAuth 令牌。跨主机使用需准备已鉴权的 HTTPS 或私有网络入口，详见[远程线路共享](docs/configuration.md#remote-provider-relay)。

![Claude 账号的独立代理身份绑定](docs/images/air-account-proxy.png)

## Mac 关盖后继续运行

在支持的 Mac 上进入**设置 → 电脑与电源**，开启**关盖运行**。首次需在这台 Mac 上完成设置：把登录密码保存到本机钥匙串，授予 Agent 权限并确认读取授权；macOS 也可能要求一次管理员批准。关盖运行包含电脑工具需要桌面时的自动解锁。

Mac 与 MultiCC 服务须保持运行、联网，并有足够电量和散热；手机通过可达且已鉴权的地址进入同一任务。关闭浏览器不会结束任务，但关机、主机断网或电量守护触发休眠后，手机便无法继续访问。

![当前 Mac 电源、关盖运行与自动解锁设置](docs/images/air-power.png)

[观看 38 秒关盖运行场景视频](https://x.com/multicc_ai/status/2113283616532996247)。该片为 AI 人物镜头与界面动画的示意演示，不是连续实录，视频文案为英文。

## 文档索引

[Super Agent 工作流](docs/super-agent.md)：目标、派发、上下文、工具、结果与当前边界。

| 文档 | 内容 |
|---|---|
| **[Multi-CLI switching](docs/cli-switching.md)** | 核心卖点：checkpoint 格式、会话复用语义、API、一键安装 |
| [Installation](docs/installation.md) | 安装参数、升级、`./multicc` 命令、systemd、App 编译 |
| [桌面版 Desktop app](docs/desktop.md) | macOS / Windows / Linux 桌面安装包：首启、故障处理、数据与日志位置、安全模型、签名 |
| [独立版 Standalone package](docs/standalone.md) | 其他形态都在外面包一层的发行本体：结构、`multicc` 命令、升级、数据位置，以及它为什么能在 macOS 11+/Intel 上跑而不需要 Node |
| [Configuration](docs/configuration.md) | 全部环境变量、provider、语音、通知 |
| [Features](docs/features.md) | 完整功能参考 |
| [Architecture](docs/architecture.md) | 仓库结构、消息流、设计决策 |
| [API reference](docs/api-reference.md) | REST 端点 + WebSocket 协议 |
| [Ecosystem comparison](docs/ecosystem-comparison.md) | 12 个同类项目横评，以及 MultiCC **不擅长**什么 |
| [FAQ](docs/faq.md) | 排错与常见问题 |
| [Tech stack](docs/tech-stack.md) | 运行时依赖及其用途 |

完整的文档索引（50+ 篇，含设计契约、语音、provider 路由、治理评审、模块化历史）在 **[docs/README.md](docs/README.md)**。

界面支持中英文切换，非中文系统默认英文，通过侧栏的 EN/中 切换。

---

## 许可证

MIT。

---

<p align="center">
  <sub>为 Claude Code、Codex、OpenCode、ZCode、Kimi Code、Qoder、WorkBuddy、DSH、Gemini CLI、Command Code、Grok、pi 打造 · <a href="https://github.com/lsjwzh/MultiCC">github.com/lsjwzh/MultiCC</a></sub>
</p>
