# Gemini Web2API（MultiCC 插件）

在本机原生运行 gemini-web2api 的 MultiCC 常驻插件：插件拉起包内附带的原生二进制处理全部业务请求，并负责启停、探活、状态汇总和告警。

服务本体是 [lsjwzh/gemini-web2api-go](https://github.com/lsjwzh/gemini-web2api-go)（fork 自 [zexadev/gemini-web2api-go](https://github.com/zexadev/gemini-web2api-go)）的原生二进制（MIT 许可证，版本与校验值见 `bundled-binaries.json`，由 `scripts/build.sh` 从 Release 拉取并校验后放入 `bin/<os>-<arch>/`，与插件二进制并排）。插件进程作为父进程拉起它、监督存活、把它的输出落到 `server.log`；业务请求（`/v1/*`、`/admin/api/*`）全部由它在本机处理，本插件不做模型处理。

数据落在插件数据目录的 `gemini.db`（与二进制同进程本地打开，不再经过 Docker 卷）。

## 与 keeper 的分工

| 插件 | 管什么 |
|---|---|
| `gemini-session-keeper` | 专用 Chrome、Google 登录态轮转，把新鲜 Cookie 直推 Web2API |
| `gemini-web2api`（本插件） | 本地原生 Web2API 进程的启停与健康，只读核对 keeper 账号是否同步到、健康吗、绑没绑隔离出口，不碰 Cookie 本身 |

`gemini-session-keeper` 是本插件的必需插件依赖，已写入 `plugin.json` 和插件目录的每个 release。安装器会递归解析依赖、先安装 keeper，再安装本插件，并在卸载时阻止删除仍被本插件依赖的 keeper。运行时仍会通过网关在本机环回调用 `GET /api/plugins` 和对方的 `/run` 命令确认 peer 在不在、登录态如何。缺失时降级为告警（`keeper-missing`），不崩溃重试刷屏。

浏览器隔离（`chrome-proxy-launcher`，内置插件）是可选出口：

1. 在本插件设置里填隔离身份 id（留空 = 直连，与现状一致）；
2. 点「绑定到隔离出口」：插件向隔离插件申请该身份的 `egress`（未启动浏览器时也会拉起 relay/core），拿到宿主机代理端口；
3. 服务进程跑在本机，直接使用该端口，插件原样写进 Web2API 代理池（条目名 `multicc-isolation-<身份id>`），再把 keeper 账号的 `proxy_id` 绑过去。

解绑会把账号改回自动选择，并删除本插件创建的代理条目（别人手建的代理不动）。

## 请求转发（客户端经插件进入）

插件进程内置一个只绑 `127.0.0.1` 的 HTTP 转发器（默认端口 `18083`），把请求流式透传到本地服务进程（`127.0.0.1:8083`）：鉴权头原样透传（本插件不做鉴权改写，Web2API 自己的 API_KEY 照常生效），响应 chunked / SSE 逐块下发。keeper 同步 Cookie 与插件探活仍直连 `8083`，不走转发。

| 入口 | 地址 | 说明 |
|---|---|---|
| 插件直连端口 | `http://127.0.0.1:18083` | 本机客户端直用 |
| MultiCC 服务路由 | `http://127.0.0.1:3000/services/gemini-web2api/` | 访问级别为 `private`：非本机客户端需 MultiCC 登录态，本机环回请求直通 |

开关与配置：面板「启用转发 / 停用转发」按钮（命令 `forward-enable` / `forward-disable`，状态看 `forward-status`），或在设置里改 `forwardEnabled`（默认关）、`forwardPort`（默认 `18083`，不能与 Web2API 端口相同）、`forwardRoute`（默认 `gemini-web2api`）。改路由名或转发端口时旧路由会被同步注销。

路由归属：启用期间路由名 `gemini-web2api` 归本插件所有（指向转发端口）；停用、端口未监听或插件退出时，插件只注销确实指向转发端口的那条路由，同名但指向别处的用户路由不会被删。前提：网关地址 `baseUrl` 须为本机环回地址（默认 `http://127.0.0.1:3000`），插件以本机进程身份直连网关管理路由；配成非环回地址时路由写入会被网关拒（401），体检的 `forwardRoute` 项会报出来。

从直连切到转发的步骤：①面板点「启用转发」并确认体检 `forwardProxy` / `forwardRoute` 全绿；②把客户端（如 Codex 车道线路）的 base_url 从 `http://127.0.0.1:8083/v1` 改到网关路由 `http://127.0.0.1:3000/services/gemini-web2api/v1`（或直连转发端口 `http://127.0.0.1:18083/v1`）；③真实发一条请求确认（流式回复正常返回）。回滚：把 base_url 改回 `8083`，再在面板停用转发即可；转发只是通道，服务进程与数据未变。

## 余量和 Token

面板打开、保存设置或点击「刷新余量」时，插件通过本机 `GET /admin/api/quota` 读取 Gemini 用量页的 5 小时和每周余量、重置时间，以及账号可用的额外积分。常驻进程把成功结果缓存在内存中 30 秒，失败后等 5 秒再试。状态轮询不会触发余量查询。

`quota` 命令使用现有的 `ADMIN_TOKEN`，只连接本机环回地址且不跟随重定向。多账号时要求 `keeperLabel` 唯一匹配，只有一个启用账号时使用该账号。命令仅返回 `buckets`、`fetchedAt`（毫秒）和可选的 `multiTurn`。窗口中的 `used_percent` 表示已用百分比，`resets_at` 是 Unix 秒数。未提供窗口或查询失败时，面板显示不可用的原因。

Web2API 根据完整输入和输出估算 Token。上游没有上报缓存命中量，不能从运行期设置中的多轮会话开关（`multi_turn`）推断缓存命中量。

## 借道分享给其他设备

这条线路可以使用 MultiCC 自带的 Provider 借道分享，不需要把插件的 `8083` 或 `18083` 端口直接暴露出去：

1. 在 Provider 管理中找到「Gemini 4 Ultra · 本机 Web2API」，点击「分享给其他设备」。
2. 选择「反代分享」，并选择接收方能够访问的根地址。局域网使用 MultiCC 的局域网地址，公网使用已配置并探活正常的 HTTPS 穿透地址，不能选择 `127.0.0.1`。
3. 生成 `mcrelay1.…` 分享码，把它交给接收方在 MultiCC 的「从分享码导入」中导入。

接收方得到的是一条独立的 Codex 线路，请求会进入 `/codex-proxy/<分享记录>`，再经过本机网关、插件转发和本机原生 Web2API。上游 API Key、Google Cookie 和其他 Provider 不会写入分享码。每条分享都有独立凭据，可以在 Provider 共享记录中单独撤销。

分享码本身就是访问凭据，只发给信任的接收方。没有局域网或公网可达地址时，只能在本机使用，不能靠复制 `127.0.0.1` 地址分享出去。

## 运行方式

| 方式 | 命令 | 说明 |
|---|---|---|
| 常驻 | `gemini-web2api-plugin serve` | MultiCC 拉起：标准输入输出逐行 JSON（见 MultiCC 仓库 `plugins/README.md`「常驻插件与通知渠道」）。另有 `system/warning` 等价物：服务进程不可用（持续 60 秒）、keeper 登录态异常或隔离身份不存在（持续 3 分钟）时发 `alert` 事件，恢复后发 `resolved`。 |
| 前台 | `gemini-web2api-plugin run` | 不接 MultiCC 直接跑监督循环，Ctrl-C 退出；调试和测试用。 |
| 按次 | `gemini-web2api-plugin <command>` | 从 stdin 读一个 JSON，stdout 回一行 JSON。只能做纯检查（status 读文件、quota、doctor、isolation-status、logs），启停/绑定类命令会返回错误。 |

## 面板命令

`status`、`quota`、`config-get`、`config-set`、`start`、`stop`、`restart`、`doctor`、`logs`、`isolation-status`、`isolation-bind`、`isolation-unbind`、`forward-status`、`forward-enable`、`forward-disable`。面板页在 `ui/index.html`，同源 `fetch('/api/plugins/gemini-web2api/run')`。

启停与绑定命令由常驻进程在监督循环里执行，毫秒级返回（「已下达」），面板随后轮询 `status` 看结果。转发开关（`forward-enable` / `forward-disable`）与改转发设置（`config-set`）会同步等转发端口绑上（最长约 2 秒）并写网关路由，网关不可达时可能慢一些；失败时监督循环每轮对账兜底。

## 数据目录

MultiCC 经 `MULTICC_PLUGIN_DATA_DIR` 给出，默认 `~/.multicc/plugins-data/gemini-web2api/`：

| 文件 | 说明 |
|---|---|
| `config.json` | 面板设置（0600）。**不含任何密钥**：ADMIN_TOKEN / API_KEY 每次调用前从 `.env` 现读。 |
| `gemini.db` | 服务进程的数据（账号、Cookie、设置、代理池）。从 Docker 版迁移时把旧卷里的库拷到这里；全新装则服务进程首启自动建库。 |
| `server.log` | 服务进程的标准输出/错误（追加）。 |
| `status.json` | 最近一轮监督快照（不含 token / Cookie / 未脱敏代理 URL）。 |
| `supervisor.log` | 插件日志（滚动保留一份 `supervisor.log.1`）。 |
| `serve.lock` | 单实例锁：MultiCC 平滑重启时新进程等旧进程退出（最多 15 秒），等不到以退出码 75 交给 MultiCC 退避重启。 |

默认配置：服务监听 `127.0.0.1:8083`、`.env` 路径 `~/gemini-web2api/.env`、keeper 插件 `gemini-session-keeper`、keeper 账号标签 `gemini-keeper`、隔离插件 `chrome-proxy-launcher`、巡检间隔 15 秒。转发默认关闭（`forwardEnabled=false`，面板可开），转发端口 `18083`、路由名 `gemini-web2api`。`serverBinary` 留空即用包内二进制。

注意：服务进程是本插件的子进程，插件退出（含 MultiCC 重启、停用插件）会一并停掉它，新常驻进程拉起后自动重新拉起。要保持停机，在面板点「停止服务」（监督循环会保持停机不再拉起，直到点「启动服务」）。

## 构建、测试、本机安装

普通构建会下载并校验清单中的预编译 Web2API。开发本地 Web2API-Go 修复版时，设置
`GEMINI_WEB2API_GO_SRC` 指向 Go 源码目录，构建脚本会把该源码编译后放进同一个插件包：

```sh
GEMINI_WEB2API_GO_SRC=/path/to/gemini-web2api-go scripts/build.sh
```

未设置该变量时仍使用 `bundled-binaries.json` 中的 Release 和 SHA256 校验。


```sh
cargo test            # 纯逻辑单测（配置、服务进程参数、URL 脱敏、命令分发）
scripts/build.sh      # 产物到 bin/darwin-arm64/：插件二进制 + 上游原生服务二进制（sha256 校验）
scripts/install-local.sh
```

## 从 Docker 版切换（手动执行一次）

1. 构建并安装插件：`scripts/build.sh && scripts/install-local.sh`（或之后从插件列表安装）。装上后 MultiCC 会在数秒内发现并拉起常驻进程。
2. 迁移数据：停掉旧容器后，把 Docker 卷 `gemini-web2api-data` 里的 `gemini.db`（连同 `-wal`、`-shm`）拷到插件数据目录 `~/.multicc/plugins-data/gemini-web2api/`，再在面板点「启动服务」。不迁移的话服务进程会建一个空库，keeper 下次同步会重新写入登录态，但历史账号/代理设置会丢。
3. 在 MultiCC 插件面板打开本插件确认：常驻运行、服务进程运行中、探活通过、keeper 已登录；再点一次「运行体检」看全绿。
4. `~/gemini-web2api/.env` 先留着不动——插件默认就从这份文件读 ADMIN_TOKEN / API_KEY，没有第二份密钥要迁。
5. （可选）配隔离出口：设置里填隔离身份 id → 保存 → 「绑定到隔离出口」→「查看出口」确认绑定状态。
6. （可选）把客户端改走插件转发（网关路由或转发直连端口），见上「请求转发」一节。

回滚：停用/卸载本插件后，把插件数据目录的 `gemini.db` 拷回 Docker 卷，在 `~/gemini-web2api` 执行 `docker compose up -d --pull never` 即恢复原托管方式。

## 发布到插件列表

源码放在 MultiCC 仓库的 `optional-plugins/` 下（不在 `plugins/`，所以不随主包内置、也不进标准的插件二进制构建）。发布走插件列表仓库 `lsjwzh/multicc-plugins`：

1. `cargo test`、`scripts/build.sh`（需要多架构时 `scripts/build.sh --all`）。
2. 在列表仓库运行 `node scripts/release.js <本目录> --publish` 打包上传，再按列表仓库 README 跑 `sign.js` 和 `validate.js --signature --assets`。

前提：目标机器需有 Google Chrome 登录态来源（keeper 插件）。不再需要 Docker。
