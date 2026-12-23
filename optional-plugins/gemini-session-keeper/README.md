# Gemini 会话保活（MultiCC 插件）

后台托管一个专用 Chrome 资料目录，让它自己保持 Google/Gemini 登录态；每隔几秒读一次浏览器「此刻」的 Cookie，推给本机 gemini-web2api 的 `POST /admin/api/cookies/sync`。

这是 `~/gemini-web2api/session-keeper/` 那套 Node 版保活器（launchd 常驻）的 Rust 迁移。逻辑没有变：

- 新版 Chrome 的 Google 登录是「设备绑定会话」，Cookie 搬进 Web2API 后自己续不了；但浏览器会一直轮转 `__Secure-1PSIDTS`。保活器要做的就是把浏览器此刻的值推上去。
- 只连两处：本机 Web2API（直连，不走系统代理环境变量）和专用 Chrome 的调试管道（`--remote-debugging-pipe`，不开放任何端口）。
- 登录并同步成功后把窗口最小化；登录态没了就把窗口还原、把登录页切到前面。
- 票据太久没轮转就刷新会话页，让它重新走一遍轮转。

日志和 `status.json` 里不写 Cookie 值，也不写管理 token。

## 运行方式

| 方式 | 命令 | 说明 |
|---|---|---|
| 常驻 | `gemini-session-keeper serve` | MultiCC 拉起：标准输入输出逐行 JSON，协议见 MultiCC 仓库 `plugins/README.md`「常驻插件与通知渠道」。另有 `system/warning` 等价物：登录态失效、同步持续失败、浏览器起不来时发 `alert` 事件，由 MultiCC 的推送渠道送达，恢复后发 `resolved`。 |
| 前台 | `gemini-session-keeper run` | 不接 MultiCC 直接跑保活循环，Ctrl-C 退出；调试和测试用。 |
| 按次 | `gemini-session-keeper <command>` | 从 stdin 读一个 JSON，stdout 回一行 JSON。只能读写数据目录里的文件，动浏览器的命令会返回错误（需要常驻进程）。 |

## 面板命令

`status`、`config-get`、`config-set`、`sync-now`、`open-login`、`minimize`、`reload`、`restart`、`pause`、`resume`、`logs`。面板页在 `ui/index.html`，同源 `fetch('/api/plugins/gemini-session-keeper/run')`。

动作命令（立即同步、打开登录窗、最小化、刷新会话页、重启浏览器）由常驻进程在两轮轮询之间执行，所以每个命令都是毫秒级返回。

## 数据目录

MultiCC 经 `MULTICC_PLUGIN_DATA_DIR` 给出，默认 `~/.multicc/plugins-data/gemini-session-keeper/`：

| 文件 | 说明 |
|---|---|
| `config.json` | 面板设置（0600）。含可选的内嵌管理 token；留空则每次推送前从 `.env` 读 `ADMIN_TOKEN`。 |
| `status.json` | 最近一轮状态（不含 Cookie 值和 token）。 |
| `keeper.log` | 日志（滚动保留一份 `keeper.log.1`）。 |
| `chrome-profile/` | 专用 Chrome 资料目录，登录态在这里，不要外传、不要删。 |
| `serve.lock` | 单实例锁：MultiCC 平滑重启时新进程等旧进程退出（最多 15 秒），等不到以退出码 75 交给 MultiCC 退避重启。 |

默认配置：Web2API `http://127.0.0.1:8083`、`.env` 路径 `~/gemini-web2api/.env`、同步标签 `gemini-keeper`、资料目录 `<数据目录>/chrome-profile`。

## 构建、测试、本机安装

```sh
cargo test            # 纯逻辑单测 + 常驻协议/行为
cargo test --test e2e # 无头 Chrome 端到端（需本机装有 Google Chrome；没有就跳过）
scripts/build.sh      # 产物到 bin/darwin-arm64/
scripts/install-local.sh
```

端到端测试对应 Node 版 `keeper.test.mjs`：假 Web2API + 无头 Chrome，验证登录后推送、票据轮转推送、未盯 Cookie 变化不推送、登出停推、日志与状态文件不含秘密、stdin 结束关浏览器退出。

## 从 Node 版切换（手动执行一次）

插件版和 Node 版不能同时用同一个资料目录（会互相抢 `SingletonLock`）。切换顺序：

1. 停掉 Node 版：`launchctl bootout gui/$(id -u)/com.zhuanz.gemini-session-keeper`
2. 构建并安装插件：`scripts/build.sh && scripts/install-local.sh`（或从插件列表安装）
3. 迁移登录态（二选一，操作时确保两个 Chrome 都已退出）：
   - 把 `~/gemini-web2api/session-keeper/chrome-profile/` 拷到 `~/.multicc/plugins-data/gemini-session-keeper/chrome-profile/`；或
   - 在插件面板里把「Chrome 资料目录」改成旧路径，先直接复用，之后再说。
4. 在 MultiCC 插件面板打开本插件确认：常驻运行、已登录、最近同步成功。
5. 确认插件版稳定后，再处理旧的 launchd 服务（`~/Library/LaunchAgents/com.zhuanz.gemini-session-keeper.plist`）和 `~/gemini-web2api/session-keeper/` 目录。

## 发布到插件列表

源码放在 MultiCC 仓库的 `optional-plugins/` 下（不在 `plugins/`，所以不随主包内置、也不进标准的插件二进制构建）。发布走插件列表仓库 `lsjwzh/multicc-plugins`：

1. `cargo test`、`scripts/build.sh`（需要多架构时 `scripts/build.sh --all`）。
2. 在列表仓库运行 `node scripts/release.js <本目录> --publish` 打包上传，再按列表仓库 README 跑 `sign.js` 和 `validate.js --signature --assets`。

## 和 MultiCC 的约定

- 清单：`engine: { type: "command", binary: "bin/gemini-session-keeper", binaryPlatformDir: "bin", resident: true }`，分类 `browser`，`requires.pluginApi: 2`，只支持 darwin arm64，需要 Google Chrome。
- 常驻进程拿到 `MULTICC_PLUGIN_DATA_DIR`、`MULTICC_PLUGIN_ID`、`MULTICC_BASE_URL`、`MULTICC_PLUGIN_PROTOCOL`。
- 告警 key：`gemini-login-expired`（登录态失效持续 3 分钟）、`gemini-sync-failing`（同步持续失败 3 分钟）、`gemini-chrome-down`（浏览器起不来）。长时间推送失败/掉线才报，短暂抖动不打扰。
