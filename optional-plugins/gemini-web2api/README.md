# Gemini Web2API（MultiCC 插件）

监督本机 gemini-web2api 服务的 MultiCC 常驻插件：启停、探活、状态汇总和告警。

Web2API 本体是容器里的 Linux 二进制（无本机原生构建），所以本插件不重写它，而是按原 compose 的既有规格接管 Docker 容器——同名容器、同数据卷、同一份 `.env`，已有容器在跑就直接认领，不会建第二套数据。

## 与 keeper 的分工

| 插件 | 管什么 |
|---|---|
| `gemini-session-keeper` | 专用 Chrome、Google 登录态轮转，把新鲜 Cookie 直推 Web2API |
| `gemini-web2api`（本插件） | Web2API 容器的启停与健康，只读核对 keeper 账号是否同步到、健康吗、绑没绑隔离出口，不碰 Cookie 本身 |

依赖是运行时检查，不是清单声明：网关 `requires` 白名单里没有「依赖另一个插件」的字段（写了会被判未知需求拦下安装），所以本插件通过网关在本机环回调用 `GET /api/plugins` 和对方的 `/run` 命令确认 peer 在不在、登录态如何。缺失时降级为告警（`keeper-missing`），不崩溃重试刷屏。

浏览器隔离（`chrome-proxy-launcher`，内置插件）是可选出口：

1. 在本插件设置里填隔离身份 id（留空 = 直连，与现状一致）；
2. 点「绑定到隔离出口」：插件向隔离插件申请该身份的 `egress`（未启动浏览器时也会拉起 relay/core），拿到宿主机代理端口；
3. 容器里要用 `host.docker.internal` 才能摸到宿主机端口（Docker Desktop 前提），插件自动改写后写进 Web2API 代理池（条目名 `multicc-isolation-<身份id>`），再把 keeper 账号的 `proxy_id` 绑过去。

解绑会把账号改回自动选择，并删除本插件创建的代理条目（别人手建的代理不动）。

## 请求转发（客户端经插件进入）

插件进程内置一个只绑 `127.0.0.1` 的 HTTP 转发器（默认端口 `18083`），把请求流式透传到 Web2API 容器（`127.0.0.1:8083`）：鉴权头原样透传（本插件不做鉴权改写，Web2API 自己的 API_KEY 照常生效），响应 chunked / SSE 逐块下发。keeper 同步 Cookie 与插件探活仍直连 `8083`，不走转发。

| 入口 | 地址 | 说明 |
|---|---|---|
| 插件直连端口 | `http://127.0.0.1:18083` | 本机客户端直用 |
| MultiCC 服务路由 | `http://127.0.0.1:3000/services/gemini-web2api/` | 路由名为 `private`：非本机客户端需 MultiCC 登录态，本机环回请求直通 |

开关与配置：面板「启用转发 / 停用转发」按钮（命令 `forward-enable` / `forward-disable`，状态看 `forward-status`），或在设置里改 `forwardEnabled`（默认关）、`forwardPort`（默认 `18083`，不能与 Web2API 端口相同）、`forwardRoute`（默认 `gemini-web2api`）。改路由名或转发端口时旧路由会被同步注销。

路由归属：启用期间路由名 `gemini-web2api` 归本插件所有（指向转发端口）；停用、端口未监听或插件退出时，插件只注销确实指向转发端口的那条路由，同名但指向别处的用户路由不会被删。前提：网关地址 `baseUrl` 须为本机环回地址（默认 `http://127.0.0.1:3000`），插件以本机进程身份直连网关管理路由；配成非环回地址时路由写入会被网关拒（401），体检的 `forwardRoute` 项会报出来。

从直连切到转发的步骤：①面板点「启用转发」并确认体检 `forwardProxy` / `forwardRoute` 全绿；②把客户端（如 Codex 车道线路）的 base_url 从 `http://127.0.0.1:8083/v1` 改到网关路由 `http://127.0.0.1:3000/services/gemini-web2api/v1`（或直连转发端口 `http://127.0.0.1:18083/v1`）；③真实发一条请求确认（流式回复正常返回）。回滚：把 base_url 改回 `8083`，再在面板停用转发即可；转发只是通道，容器与数据未变。

## 运行方式

| 方式 | 命令 | 说明 |
|---|---|---|
| 常驻 | `gemini-web2api-plugin serve` | MultiCC 拉起：标准输入输出逐行 JSON（见 MultiCC 仓库 `plugins/README.md`「常驻插件与通知渠道」）。另有 `system/warning` 等价物：容器/服务不可用（持续 60 秒）、keeper 登录态异常或隔离身份不存在（持续 3 分钟）时发 `alert` 事件，恢复后发 `resolved`。 |
| 前台 | `gemini-web2api-plugin run` | 不接 MultiCC 直接跑监督循环，Ctrl-C 退出；调试和测试用。 |
| 按次 | `gemini-web2api-plugin <command>` | 从 stdin 读一个 JSON，stdout 回一行 JSON。只能做纯检查（status 读文件、doctor、isolation-status、logs），启停/绑定类命令会返回错误。 |

## 面板命令

`status`、`config-get`、`config-set`、`start`、`stop`、`restart`、`doctor`、`logs`、`isolation-status`、`isolation-bind`、`isolation-unbind`、`forward-status`、`forward-enable`、`forward-disable`。面板页在 `ui/index.html`，同源 `fetch('/api/plugins/gemini-web2api/run')`。

启停与绑定命令由常驻进程在监督循环里执行，毫秒级返回（「已下达」），面板随后轮询 `status` 看结果。转发开关（`forward-enable` / `forward-disable`）与改转发设置（`config-set`）会同步等转发端口绑上（最长约 2 秒）并写网关路由，网关不可达时可能慢一些；失败时监督循环每轮对账兜底。

## 数据目录

MultiCC 经 `MULTICC_PLUGIN_DATA_DIR` 给出，默认 `~/.multicc/plugins-data/gemini-web2api/`：

| 文件 | 说明 |
|---|---|
| `config.json` | 面板设置（0600）。**不含任何密钥**：ADMIN_TOKEN / API_KEY 每次调用前从 `.env` 现读。 |
| `status.json` | 最近一轮监督快照（不含 token / Cookie / 未脱敏代理 URL）。 |
| `supervisor.log` | 日志（滚动保留一份 `supervisor.log.1`）。 |
| `serve.lock` | 单实例锁：MultiCC 平滑重启时新进程等旧进程退出（最多 15 秒），等不到以退出码 75 交给 MultiCC 退避重启。 |

默认配置：容器 `gemini-web2api`（认领既有 compose 容器）、镜像为 compose 钉死的 digest、卷 `gemini-web2api-data` 只读挂到 `/data`、宿主机绑定 `127.0.0.1:8083`、`.env` 路径 `~/gemini-web2api/.env`、keeper 插件 `gemini-session-keeper`、keeper 账号标签 `gemini-keeper`、隔离插件 `chrome-proxy-launcher`、巡检间隔 15 秒。转发默认关闭（`forwardEnabled=false`，面板可开），转发端口 `18083`、路由名 `gemini-web2api`。

注意：本插件退出（含 MultiCC 重启、停用插件）不连带停容器——容器归 Docker，插件只是监督者。要真正停服务，在面板点「停止服务」（监督循环会保持停机不再拉起，直到点「启动服务」）。

## 构建、测试、本机安装

```sh
cargo test            # 纯逻辑单测（配置、docker 参数、URL 脱敏、命令分发）
scripts/build.sh      # 产物到 bin/darwin-arm64/
scripts/install-local.sh
```

## 从 compose 切换（手动执行一次）

1. 构建并安装插件：`scripts/build.sh && scripts/install-local.sh`（或之后从插件列表安装）。装上后 MultiCC 会在数秒内发现并拉起常驻进程。
2. 在 MultiCC 插件面板打开本插件确认：常驻运行、容器运行中、探活通过、keeper 已登录；再点一次「运行体检」看全绿。
3. `~/gemini-web2api/compose.yaml` 和同目录的 `.env` 先留着不动——插件默认就认领同一容器、卷和 `.env`，没有第二套数据要迁。确认稳定运行一段时间后再决定是否归档 compose 文件，归档前确保没有第二个监督者在管同一容器。
4. （可选）配隔离出口：设置里填隔离身份 id → 保存 → 「绑定到隔离出口」→「查看出口」确认绑定状态。
5. （可选）把客户端改走插件转发（网关路由或转发直连端口），见上「请求转发」一节。

回滚：停用/卸载本插件后，在 `~/gemini-web2api` 执行 `docker compose up -d --pull never` 即恢复原托管方式（容器被插件认领期间规格没变，回滚无数据迁移）。

注意一个前提：绑定隔离出口时容器内用 `host.docker.internal` 访问宿主机代理端口，这在 Docker Desktop 下成立；换成非 Desktop 的 Docker 运行时该地址可能不通，「查看出口」和体检只能证明端口已分配、绑定已写入，容器内是否真通要看 Web2API 的账号健康与请求日志。

## 发布到插件列表

源码放在 MultiCC 仓库的 `optional-plugins/` 下（不在 `plugins/`，所以不随主包内置、也不进标准的插件二进制构建）。发布走插件列表仓库 `lsjwzh/multicc-plugins`：

1. `cargo test`、`scripts/build.sh`（需要多架构时 `scripts/build.sh --all`）。
2. 在列表仓库运行 `node scripts/release.js <本目录> --publish` 打包上传，再按列表仓库 README 跑 `sign.js` 和 `validate.js --signature --assets`。

前提：目标机器需装 Docker（清单 `requires.apps` 已声明 `com.docker.docker`）与 Google Chrome 登录态来源（keeper 插件）。
