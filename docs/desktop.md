# Desktop app (macOS / Windows / Linux)

> MultiCC 桌面包壳：安装后双击图标即可使用，不需要理解或手动执行 Node、CLI、服务端、端口、浏览器等启动细节。窗口复用现有 Web UI，后端由主进程托管在本机 loopback。

## 用户指南

### 安装

从 GitHub [Releases](https://github.com/lsjwzh/MultiCC/releases) 下载对应平台的安装包（每个安装包旁有同名 `.sha256` 校验文件，Release 里另有汇总的 `SHA256SUMS.txt`）：

| 平台 | 文件 | 说明 |
|------|------|------|
| macOS (Apple Silicon / Intel) | `multicc-desktop-<版本>-macos-arm64.dmg` / `-x64.dmg` | 拖入「应用程序」；首次打开若提示 Gatekeeper，右键→打开 |
| Windows | `multicc-desktop-<版本>-windows-x64.exe` | NSIS 安装器，按用户安装，无需管理员 |
| Linux | `multicc-desktop-<版本>-linux-x64.AppImage` / `.deb` | AppImage 加执行权限后直接运行；deb 用系统包管理器安装 |

> 老机器装不了这里列出的包时（Electron 44 需要 **macOS 13+**，Homebrew 也不再给 Intel 供 bottle），
> 可以选择 **[独立版](standalone.md)**，通过一行命令安装或解压使用，
> 支持 **macOS 11+**（含 Mac Pro 2013 这类 Intel 老机器），不用装任何东西。
> 桌面版与独立版使用同一套 Rust 后端。

版本号与 MultiCC 服务端一致（如 `2.0.0`）。安装包**不包含**手机 APK——Android 客户端请从同一 Release 页获取 `multicc.apk`。

### 桌面版就是独立版加一层壳

桌面版通过 `scripts/desktop-stage-standalone.js` 将独立版的原生启动器、`app-server/` 和 `bundle-manifest.json` 放入 Electron 的 `extraResources`。Windows 桌面版由 Electron 主进程管理 `multicc-gateway.exe`，独立版由 `multicc-standalone.exe` 管理同一套网关程序。两者的用户数据目录各自独立。

在 Windows 上，双击 **MultiCC** 打开桌面窗口。再次打开时会恢复已有窗口。安装了独立版的用户还可以通过 **MultiCC Standalone** 在默认浏览器里使用独立版。

### 首次启动会发生什么

1. 窗口先显示启动页（「正在启动本地服务…」）。
2. 主进程按监听配置选择端口并启动本地网关。收到 `/readyz` 返回的 200 响应后，还会核对网关进程号。
3. 就绪后窗口自动加载 Web UI。整个过程通常几秒钟。

首启动会在用户数据目录完成初始化（见下表），无需任何命令行操作。

### 常见启动失败与处理

启动页会切换为错误页，给出可读原因与操作按钮（重试启动 / 打开日志 / 打开数据目录 / 退出）：

| 原因 | 含义 | 处理 |
|------|------|------|
| 端口不可用 | 指定的端口被占用或被系统保留 | 释放端口，或修改固定端口后重试。只在未指定固定端口时自动寻找空闲端口 |
| 端口配置无效 | 端口超出范围或含非数字字符 | 检查 `multicc.env` 里的 `PORT` 和环境变量 `MULTICC_DESKTOP_PORT`，端口应为 1 到 65535 的整数 |
| 上次的服务还未退出 | 后台仍在退出或尚未确认进程身份 | 稍等片刻后重试，避免按旧进程号强制结束程序 |
| 崩溃循环 | 服务端短时间内反复退出 | 点「打开日志」查看 `server-*.log` |
| 未能就绪 | 服务端启动超时，自动重试已停止 | 点「重试启动」。持续失败时请查看最新的 `server-*.log` |
| 启动器错误 | 无法创建子进程（安装损坏、依赖缺失） | 重新安装；确认杀毒软件未拦截 |

macOS 上另有一类失败不在这张表里，因为它不是「启动失败」而是「加了目录之后 git 报 Operation not permitted」：受保护位置（桌面/文档/下载/iCloud/外接磁盘）需要按进程授权，而桌面版的授权对象是 `MultiCC.app`（开机自启时是包内 `runtime/bin/node`）。原因、授权对象与替代方案见 [macOS 磁盘权限](standalone.md#macos-磁盘权限tcc为什么给权限常常给不上)——桌面版与独立版共用同一棵 `Resources/` 树，这个问题也一样。

### 数据、配置与日志的位置

桌面版把所有可写状态收进各平台的标准用户数据目录（Electron `userData`）：

| 内容 | 位置（相对 userData） | 说明 |
|------|----------------------|------|
| 服务端全部状态 | `data/` | 会话、providers、聊天历史、SQLite 等（即 `MULTICC_DATA_DIR`） |
| 记忆库 | `data/memories/` | 即 `MULTICC_MEMORY_ROOT` |
| 环境变量文件 | `multicc.env` | 即 `MULTICC_ENV_FILE`，与 CLI 版 `.env` 同格式 |
| 运行日志 | `logs/server-<时间>.log` | 每次后端启动一个文件 |
| 运行时信息 | `desktop-runtime.json` | 供孤儿进程回收用，正常退出即消失 |

userData 的物理路径：macOS `~/Library/Application Support/MultiCC`；Windows `%APPDATA%\MultiCC`；Linux `~/.config/MultiCC`。错误页的「打开数据目录」按钮会打开其下的 `data` 子目录。

### 桌面版与 CLI 版的差异

- **更新**：桌面版在应用内自更新。侧栏底部的版本行照常检查新版本，确认后由桌面主进程（`desktop/lib/desktop-updater.js`）完成「检查 → 下载（带进度条与步骤清单）→ 校验 SHA-256 → 安装 → 重启」：安装脚本在应用退出后替换程序本体并重新拉起（macOS 挂载 dmg 后用 `ditto` 覆盖 `.app`；Windows 的 NSIS 安装器等待桌面进程退出后再替换文件并重新打开应用；Linux 覆盖 AppImage 文件）。数据保留在 userData，不受影响。无法自更新的构建（开发态、Linux `.deb` 安装）自动退回「打开发布页」下载覆盖安装。服务端的 `/api/update` 对桌面版仍固定返回 409 `DESKTOP_UPDATE_UNSUPPORTED`：桌面版的程序就是 `.app` 本体，`install.sh` 那套「替换安装目录」在这里没有对应物，真正执行更新的是桌面 shell 经 preload IPC 暴露的 `multiccDesktop.update`，其进度事件与更新状态接口同形状，前端共用同一套进度面板。`/api/update/status` 仍报 `kind: "desktop"`（独立安装包是 `standalone`，git 检出是 `git`）。
- **重启**：桌面版的「重启」不再拉起外部管理脚本，而是优雅退出、由主进程自动重新拉起服务端（同一数据目录与端口），进行中的输出会先落盘。
- **网络**。桌面版和独立版均按网关配置选择监听地址。需要限制为本机访问时，将 `HOST` 设为 `127.0.0.1`。
- 与 CLI 版可并存，但两者数据目录不同，互不共享会话。

## 安全模型

- 后端优先采用 `HOST` 或 `MULTICC_HOST`。未指定地址和远程访问设置时，长度至少为 6 的访问令牌会启用局域网监听。Windows 防火墙可能提示网络访问权限。
- 窗口开启 `contextIsolation`、禁用 Node 集成、启用沙箱；导航只允许本应用页面与本地服务端 origin，其余链接交给系统浏览器；所有权限请求默认拒绝；无任何远程内容执行。
- 再次打开应用会聚焦已有窗口。上次异常退出时，桌面版先核对本机地址和网关进程号，再请求残留服务退出。超过等待时间后，只有重新确认进程身份才会清理进程树。

## 开发者指南

### 目录结构

```
desktop/
  main.js              主进程：单实例、supervisor 编排、安全窗口、错误页
  preload.js           contextBridge（retry/openLogs/openDataFolder/quit）
  lib/                 纯 Node 模块（不依赖 electron，可直接单测）
    port-chooser.js    端口探测/顺序找空闲端口
    health-probe.js    /readyz 轮询和进程号核验
    window-layout.js   本地页面路径与窗口可用范围
    desktop-env.js     目录布局 + 子进程环境组装
    backend-supervisor.js  前门进程生命周期：就绪门控/崩溃退避/优雅排空/树清理（服务端经 Rust 前门启动，见 docs/gateway.md §8）
    orphan-reclaim.js  孤儿服务端回收
    release-artifacts.js   产物命名校验 + sha256 sidecar/清单
  assets/              splash.html / error.html（打包进 asar）
  build/icon.png       应用图标（≥512）
  build/multicc-update.nsh  Windows 静默升级时等待桌面进程退出
```

桌面壳与独立包共用以下构建脚本。

```
scripts/
  desktop-stage-standalone.js  调用独立包的 stageResources()，投放 desktop/.staging/resources
  standalone-native-resources.js  组装原生后端和网页资源
  standalone-bundle.js         独立包构建：同一棵 Resources 树 + .app/包装脚本 + 归档
  desktop-release-assets.js    CI 里生成 .sha256 / SHA256SUMS / 签名状态文件
.github/workflows/desktop-release.yml   三平台构建 + 上传到同一 Release
```

### 本地开发与调试

```bash
npm run desktop:dev     # 安装 desktop 依赖并以开发模式启动（数据在 .desktop-dev-data/）
npm run desktop:stage   # 只做服务端 staging（不安装依赖），快速检查打包清单
npm run test:desktop    # 桌面壳全部单元/静态测试（node:test）
```

开发模式数据全部落在 checkout 下的 `.desktop-dev-data/`（或 `$MULTICC_DESKTOP_DATA`），不碰 CLI 安装的状态。调试主进程：`desktop/` 下 `npx electron . --remote-debugging-port=9222`，或直接读 `.desktop-dev-data/logs/`。

服务端配合点（需重启 MultiCC 服务才生效的新路由/环境变量）：`MULTICC_DESKTOP=1` 时的 `/api/restart`（supervisor 托管语义）、`/api/desktop-shutdown`（优雅排空退出）、`MULTICC_ENV_FILE`（`.env` 位置可重定向）、`/api/update` 的桌面 409 门。

### CI 与发布

推 `v*.*.*` tag 后，`desktop-release.yml` 并行运行核心测试、全新安装测试、Rust kernels、五个目标平台的构建，以及 Android 签名构建。每个目标只编译一次 Rust 服务二进制，使用本次编译的文件组装 service、standalone 和适用平台的 Electron 安装包。

两项测试门禁、Rust kernels 和五个平台构建全部通过后，发布任务才创建或更新 GitHub Release。发布说明由核心任务从该 tag 的 `CHANGELOG.md` 提取。APK 上传任务直接依赖桌面发布和 Android 签名构建。测试失败时，并行构建继续，制品保留在 Actions 中供诊断。生产输入更改后，须用修复后的提交构建并通过完整门禁。`workflow_dispatch` 可通过 `target` 按单个平台验证桌面与服务打包（避免无关验证占用 macOS runner），也可在单平台调试时选择 `skip_gates`，产物保留在 Actions 中；正式 `v*.*.*` tag 始终强制运行全部门禁与全 5 个平台。

准备正式发版时，把含版本更新（改动 `package.json` 或 `CHANGELOG.md`）的候选提交推到默认分支，会自动触发 `rust-kernels.yml` 预检（也可随时用 `gh workflow run rust-kernels.yml --ref main` 手动触发）。确认运行对应候选的完整 SHA，等待三平台 `parity`、并行分片的 `gateway-tests` 和无 Node 运行时全部通过。推 tag 后，发布工作流会读取同仓库默认分支上该 SHA 的最新绿灯 Rust 预检（支持默认分支 `push` 或 `workflow_dispatch`）。若该次尝试全部作业均通过，运行摘要会链接原预检。预检缺失、未通过、仅重跑部分作业或查询失败时，本次完整运行 Rust 门禁。核心测试、全新安装、正式签名与打包仍随 tag 执行。另外，由于 GitHub Actions 的缓存按分支/标签隔离，新 tag 只能读取 `main` 分支上的缓存而读不到上一个 tag 的缓存；当 `native/Cargo.lock` 或 `desktop/package-lock.json` 更新后，可在 `main` 上执行一次 `gh workflow run desktop-release.yml --ref main -f target=all -f skip_gates=true` 预热五平台发布缓存，供后续所有新 tag 复用。

如需把公开上线留到指定时间，在推 tag 前用 `gh variable set MULTICC_PREPARE_RELEASE_TAG --body vX.Y.Z` 指定这一个版本。门禁、签名、打包和上传照常执行，所有产物保存在 Release 草稿中。等运行通过后，使用运行摘要给出的命令公开草稿，正式上线时即可复用已上传的全部文件。分别记录从推 tag 到草稿就绪的时间，以及从公开草稿到 Release 可下载的时间。其他 tag 维持原有发布流程。

Release 包含三个平台的 5 个桌面安装包、五个目标的 standalone 和 service 归档、对应的 `.sha256`、`SHA256SUMS.txt`、各平台的签名状态，以及 Android APK 和两个校验文件。standalone 和 service 归档以平台与架构区分，Windows 使用 ZIP，其余使用 tar.gz。

### 签名密钥配置

| Secret | 作用 | 缺失时行为 |
|--------|------|-----------|
| `MAC_CSC_LINK` | macOS 开发者证书（base64 .p12） | 正式 tag 发布失败；手动验证构建可不签名 |
| `MAC_CSC_KEY_PASSWORD` | 上述 p12 的密码 | 无法导入证书时构建失败 |
| `APPLE_ID` / `APPLE_APP_SPECIFIC_PASSWORD` / `APPLE_TEAM_ID` | 公证（notarize）三件套，需与证书同时配置 | 不公证 |

证书与公证三件套齐备时 CI 自动使用 `Developer ID Application` 签名并公证。签名状态永远如实写进 `SIGNING-STATUS-<platform>.txt`（`signed+notarized` / `signed` / `unsigned`），不伪装已签名；产物与日志中不落任何密钥内容。Windows/Linux 目前均为 unsigned，状态文件同样明示。

macOS Agent 是独立持有辅助功能、屏幕录制和钥匙串授权的 App：桌面外壳签名不能代替 Agent 的签名。正式发行时在构建机使用同一 Developer ID 构造并签署完整 `MultiCC Agent.app`，将其随桌面版和 standalone 分发。安装器验证签名、开发者团队 `ZLU7927WFP`、应用标识 `com.multicc.agent` 和源码摘要后原样安装，不要求用户的 Mac 持有签名私钥。安装前如果旧 Agent 使用临时签名或不同团队签名，首次切换身份仍可能需要在系统设置和钥匙串里重新授权；之后同团队同标识的更新应保留授权，实际行为仍需在目标 macOS 上验证。源码开发安装没有预签名 App 时继续使用本机证书，且不会静默换掉已安装的真实签名身份。

> 包内嵌套的 `Resources/runtime/bin/node` 是一个独立的可执行文件，也在签名范围内：公证会拒绝任何未签名或签名不完整的嵌套二进制。首次配置 `MAC_*` 出包时请用
> `codesign -dv --verbose=4 <app>/Contents/Resources/runtime/bin/node` 核对它确实被签上（electron-builder 的签名步骤会遍历整个 bundle，但这条依赖值得实测一次）。
