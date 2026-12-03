'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const test = require('node:test');
const { buildPlan, parseArgs, RELEASE_CORE_LANES } = require('../scripts/run-test-tier');

const root = path.join(__dirname, '..');
const pkg = JSON.parse(fs.readFileSync(path.join(root, 'package.json'), 'utf8'));

function read(relative) {
  return fs.readFileSync(path.join(root, relative), 'utf8');
}

// The installer is served from the release tag it installs, so the tag in the
// documented URL is the version a user gets: no flags, nothing to keep in sync
// by hand on the command line.
function installVersions(relative) {
  const source = read(relative);
  return [...source.matchAll(/raw\.githubusercontent\.com\/lsjwzh\/MultiCC\/v(\d+\.\d+\.\d+)\/install\.sh/g)]
    .map(match => ({ url: match[1] }));
}

function windowsInstallVersions(relative) {
  const source = read(relative);
  return [...source.matchAll(/raw\.githubusercontent\.com\/lsjwzh\/MultiCC\/v(\d+\.\d+\.\d+)\/install\.ps1/g)]
    .map(match => ({ url: match[1] }));
}

test('public stable install commands use package.json as their version source', () => {
  for (const relative of ['README.md', 'README.zh.md', 'docs/installation.md']) {
    const commands = installVersions(relative);
    assert.ok(commands.length > 0, `${relative} must publish a stable install command`);
    for (const command of commands) {
      assert.equal(command.url, pkg.version, `${relative} install tag drifted`);
    }
    const windowsCommands = windowsInstallVersions(relative);
    assert.ok(windowsCommands.length > 0, `${relative} must publish a stable Windows install command`);
    for (const command of windowsCommands) {
      assert.equal(command.url, pkg.version, `${relative} Windows install tag drifted`);
    }
  }

  const installer = read('install.sh');
  const declared = installer.match(/^INSTALLER_VERSION="([^"]+)"/m);
  assert.ok(declared, 'install.sh must declare INSTALLER_VERSION');
  assert.equal(declared[1], pkg.version, 'installer version drifted from package.json');

  const windowsInstaller = read('install.ps1');
  const windowsDeclared = windowsInstaller.match(/^\$InstallerVersion\s*=\s*'([^']+)'/m);
  assert.ok(windowsDeclared, 'install.ps1 must declare InstallerVersion');
  assert.equal(windowsDeclared[1], pkg.version, 'Windows installer version drifted from package.json');
});

test('tag releases use the manifest core tier instead of the legacy full suite', () => {
  const coreGate = pkg.scripts && pkg.scripts['test:release:core'];
  const installGate = pkg.scripts && pkg.scripts['test:install'];
  const releaseGate = pkg.scripts && pkg.scripts['test:release'];
  assert.match(String(coreGate || ''), /npm run test:tiers:check/);
  assert.match(String(coreGate || ''), /cargo build .*--bin restart-supervisor --bin multicc-gateway/);
  assert.match(String(coreGate || ''), /node scripts\/run-test-tier\.js core/);
  assert.equal(installGate, 'npm run test:release:clean-install');
  assert.equal(releaseGate, 'npm run test:release:core && npm run test:install');
  assert.doesNotMatch(String(coreGate || ''), /(?:^|&&)\s*npm test(?:\s|$)/,
    'the release gate must not fall back to the unclassified full suite');

  const manifest = JSON.parse(read('tests/test-tiers.json'));
  for (const path of [
    'tests/test-codex-official-relay.js',
    'tests/test-claude-passthrough-hop.js',
  ]) {
    const entry = manifest.tests.find(candidate => candidate.path === path);
    assert.equal(entry?.tier, 'core', `${path} must stay in the release core tier`);
  }

  const coreWorkflow = read('.github/workflows/core-tests.yml');
  assert.match(coreWorkflow, /npm run test:release:core/);
  for (const workflow of ['.github/workflows/release.yml', '.github/workflows/desktop-release.yml']) {
    assert.match(read(workflow), /core-tests:\s+uses: \.\/\.github\/workflows\/core-tests\.yml/,
      `${workflow} must call the canonical core gate`);
  }
});

test('core runner covers every selected path and expands declared variants', () => {
  assert.deepEqual(parseArgs(['core', '--lane', 'isolated', '--dry-run']), {
    tier: 'core', lane: 'isolated', dryRun: true,
  });
  assert.throws(() => parseArgs(['flow']), /only accepts the core tier/);
  assert.throws(() => parseArgs(['core', '--lane']), /requires a value/);

  const manifest = JSON.parse(read('tests/test-tiers.json'));
  const core = manifest.tests.filter(entry => entry.tier === 'core');
  const plan = buildPlan(manifest, { node: 'node', flutter: 'flutter', root });
  // Re-audited: bb5601a2 registered tests/test-dom-helpers-escape.js as core
  // without moving these numbers off 297 (one deterministic Node unit test, no
  // external side effects — safe for the release core tier), this tranche's
  // registration of tests/test-auto-route-notes.js adds one more of the same
  // kind, and the format consolidation registers tests/test-format-guard.js —
  // likewise a static Node unit test that reads public/ and the Flutter source
  // and writes nothing. 297 + 3 = 300. 62119be9 then added
  // tests/test-proxy-stall-watch.js (pure in-memory unit test, registered as
  // core on rebase): 301. Re-audited again: this tranche registers
  // tests/test-session-runtime-busy.js, which asserts a truth table over plain
  // objects plus source-text invariants and touches no clock, port, FS or
  // process — safe for the release core tier. 301 + 1 = 302. The zcode resident
  // work then registered tests/test-zcode-resident.js without moving them, which
  // left this assertion red on main: 302 + 1 = 303. That one is a genuine core
  // invariant (the resident lane and its background hold), and it is hermetic —
  // it spawns only its own fixture app-server into a temp directory, binds no
  // port, and is green in 6s over repeated runs — so it stays in the release
  // tier; the lane it is filed under is the owner's call, not this assertion's.
  // Re-audited: this tranche registers tests/test-terminal-proxy-route.js as core
  // — the terminal route capability and its proxy-guard admission (the regression
  // behind 「终端里 409 provider route attempt is no longer active」). It is a pure
  // in-memory unit test: fake session Map, injected encoder/mint, no clock, port,
  // FS or process — safe for the release core tier. 303 + 1 = 304.
  // Re-audited: this tranche registers app/test/terminal_service_test.dart as core —
  // the terminal attach snapshot must replace the screen rather than append to it,
  // which is what keeps a reconnect or a return from background from doubling the
  // scrollback. It is a plain test() over the transport with a fake WebSocketChannel
  // and a stubbed ticket HTTP client: no network, simulator, clock, port, FS or
  // process — safe for the release core tier. 304 + 1 = 305.
  // Re-audited for the v2.1.3 release. tests/test-global-lane-tier-alias.js had
  // been registered as core by an earlier tranche without moving these numbers,
  // which left this assertion red on main: 305 + 1 = 306. It is a genuine core
  // invariant (a tier alias must resolve inside the lane that owns the wire
  // model, not globally) and it is hermetic — plain objects and source text, no
  // clock, port, FS or process — so it stays in the release tier. This tranche
  // then registers three more, all of them the human-assist annotation contract:
  // tests/test-chat-annotate.js (the byte-exact block the web lightbox emits and
  // the App must reproduce, checked against public/chat-annotate.js and the
  // agent-side contract in native/core/src/host_prompts.rs), tests/test-assist-snapshots.js
  // (the 7-day screenshot retention sweep: per-file window, emptied session dirs
  // dropped, symlinks left alone, unbounded roots refused, data-dir isolation),
  // and app/test/image_annotate_format_test.dart (the same contract on the Dart
  // side, a plain test() with no widget tree). None of the three touches the
  // network, a simulator, a clock, a port, a live service or another process.
  // 306 + 3 = 309.
  // 2026-09-27 运行期防锁 + 自动解锁：tests/test-keep-awake.js（caffeinate
  // assertion 服务的纯 runtime 测试，注入 spawn，不碰真进程）与
  // tests/test-macos-unlock-password.js（钥匙串存取，注入 security，不碰真
  // 钥匙串）都是 hermetic 单测，注册为 core。309 + 2 = 311。
  // 2026-09-27 dead-subsystem 拆除：task-run 台账/生产主机/转发器那 14 个 core
  // 测试随 src/task-run 一起删除，另有 tests/test-task-board-{merge,cancel-run}.js
  // 与 6 个 app/test/*.dart（task board UI 退役）也退出 core。311 - 20 = 291。
  // 2026-09-28 行缓存守卫：tests/test-task-shell-row-cache.js 注册为 core
  // deterministic 时没同步这几个数字，main 因此一直红在 292 !== 291。它是
  // hermetic 的——只在临时目录里开一个 task-shell sqlite store 验证行缓存的
  // 复用与失效，不碰端口、网络、真库、时钟或别的进程——留在 core 是安全的。
  // 291 + 1 = 292。
  // 2026-09-28 自动解锁授权链路（本次）：再注册 tests/test-macos-unlock-probe.js。
  // 它注入 execFile，只解析 agent 的 stdout JSON，不 spawn 真进程也不碰真钥匙串，
  // 同样是 hermetic 单测。292 + 1 = 293。
  // 2026-09-28 合盖熄屏守卫收进 server 进程（本次）：再注册
  // tests/test-lid-display-guard.js —— 决策表 + 两档轮询 + 注入 execFile 的行为测试，
  // 不 spawn、不碰真屏幕。293 + 1 = 294，deterministic 250 + 3 = 253，
  // commands 277 + 3 = 280。
  // 2026-09-28 主机设置收敛成两条（本次）：运行期防锁（caffeinate）整套退役 ——
  // 它在两开关模型里是多余的（SleepDisabled 覆盖空闲睡眠、自动解锁覆盖锁屏），而且
  // 开着反而跟省电目标对着干（-d 会让屏幕永不熄）。tests/test-keep-awake.js 随之退出
  // core；两个免密助手测试（test-privileged-helper.js / -route.js）本就在 flow 档，
  // 沿 powerd 那条路一起删掉，core 之外的数字不动。294 - 1 = 293，
  // deterministic 253 - 1 = 252，commands 280 - 1 = 279。
  // 2026-09-29 provider 批量迁移（45db1c13，随休眠快照落盘）：注册
  // tests/test-provider-reassign.js 为 core 时没同步这几个数字，main 因此红在
  // 294 !== 293。它是 hermetic 的——内存 harness + 临时目录，不碰端口、网络、
  // 真进程——留在 core 是安全的。293 + 1 = 294，deterministic 252 + 1 = 253，
  // commands 279 + 1 = 280。
  // 2026-09-30 模型价格表（src/pricing/price-table.js）：注册
  // tests/test-price-table.js 为 core deterministic。它钉的是路由的输入契约——
  // 同一个 id 被多个 provider 贩卖时哪个价格作答（providerHint > 一方 provider >
  // 中位价）、只有有价条目才算命中、以及刷新遇到垃圾载荷/断线/超时时必须保留旧表
  // 而不是把一份好价格换成错误页。完全 hermetic：fetch 注入、缓存目录全是 mkdtemp
  // 临时目录、不碰真 ~/.multicc、不碰网络、不绑端口、不起进程（唯一真实计时器是
  // 25ms 的 abort 超时断言）。294 + 1 = 295，deterministic 253 + 1 = 254，
  // commands 280 + 1 = 281。
  // 2026-09-30 价格分档的池（src/chat/auto-provider-pricing.js）：注册
  // tests/test-auto-provider-pricing.js 为 core deterministic。它钉的是价格表的
  // 消费契约——查不到的 id、抛错的表、负价一律落到「未知价」而不是掀翻一轮；自动选模
  // 的线路按价格铺开而不是砍成最便宜的六个；四档封顶且未知价永远排在最贵那档。完全
  // hermetic：纯函数 + 注入的价表 stub，不碰网络、不碰 ~/.multicc、不绑端口、不起进程。
  // 295 + 1 = 296，deterministic 254 + 1 = 255，commands 281 + 1 = 282。
  // 2026-10-01 共享语音输入组件（public/voice-composer.js）：注册
  // tests/test-voice-composer.js 为 core deterministic。它钉的是 Chat 页与 Air
  // 快速任务输入框共用同一套听写实现的契约——直接驱动模块两条路径（流式/legacy）、
  // 经由 Chat composer 证明 onCommit 真的是 send()、以及 air.html/air.js 的静态接线。
  // 完全 hermetic：vm + 注入的假 DOM 对象，不碰网络、端口、真进程或时钟。
  // 296 + 1 = 297，deterministic 255 + 1 = 256，commands 282 + 1 = 283。
  // 2026-10-04 v2.3.0 发版复核：v2.2.3 之后有 7 个测试登记为 core 却没同步这几个
  // 数字，逐个审过都留在发布 tier：
  //   - tests/test-bark-devices.js：Bark 设备存储 + 投递。存储走 mkdtemp + assertTestDir；
  //     投递打的是进程内 127.0.0.1:0 假服务器——与另外 14 个 core deterministic 测试同一
  //     模式，不碰外网、不碰真 ~/.multicc。
  //   - tests/test-fcm-push.js：FCM 设备表与 transport，凭据缺失只停 FCM。fetch 注入、
  //     临时目录，不碰 Google 端点。
  //   - tests/test-native-session-guard.js：zcode/kimi/codebuddy/qoder/dsh 原生会话超限
  //     归档（只挪不删）。全部在 mkdtemp 假 home 下，不 spawn。
  //   - app/test/{fcm_service,notification_foreground,remote_screen_rfb,remote_screen_service}_test.dart：
  //     plain test()，HTTP 走 MockClient、通知走 mock MethodChannel、RFB 编解码纯字节；
  //     没有 widget 树、模拟器、真 socket。
  // 297 + 7 = 304，deterministic 256 + 3 = 259，flutter 17 + 4 = 21，
  // commands 283 + 3 = 286（Flutter 仍是一条批量命令）。
  // 2026-10-04 v2.3.2 发版复核：+2 core deterministic，两个都是纯单测、
  // hermetic（vm/注入 stub，不碰网络端口进程）：
  //   - tests/test-turn-timeline.js：每轮模型时间线（request/thinking/streaming
  //     非 tool 执行段），直接驱动 src/chat/turn-timeline 的观察函数；
  //   - tests/test-notify-prefs.js：统一「通知与播报」偏好档位（off/away/always）
  //     与两个声音控制器（air-task-notify / chat-notifications）的契约，
  //     fake window + 录音式构造器，legacy 布尔键只迁移一次。
  // 304 + 2 = 306，deterministic 259 + 2 = 261，commands 286 + 2 = 288
  // （manifest 各自登记 owner，runner 为两个文件各生成一条执行命令）。
  // 2026-10-05 v2.4.0 发版复核：三处增量，逐个审过都留在发布 tier：
  //   - tests/test-command-code.js：v2.3.2 复核时漏登——它已在 manifest 里注册为
  //     core deterministic 却没同步这几个数字，main 因此一直红在 307 !== 306。
  //     它是 hermetic 单测：mkdtemp 假 home 下验证 command-code 的 providers.json
  //     配置幂等与权限位，不碰网络、端口、真进程（http 字样全是字符串字面量）。
  //   - tests/test-asr-model-installer.js（本次，deterministic）：本地 ASR 权重
  //     下载器的状态机（missing/downloading/ready/failed/unsupported/disabled）、
  //     锁与空闲超时、首启自动下载门。fetch/时钟/文件系统全注入 stub，不碰网络、
  //     端口、真 ~/.multicc。
  //   - tests/test-service-routes.js（isolated）：service 路由的端到端契约——
  //     真实 auth 边界、流式 HTTP、持久化与 WebSocket 代理；打的是 127.0.0.1:0
  //     进程内假上游 + mkdtemp 临时目录，不碰外网。
  // 306 + 3 = 309，deterministic 261 + 2 = 263，isolated 24 + 1 = 25，
  // commands 288 + 3 = 291。
  // 2026-10-06 v2.4.1 发版复核：+1 core deterministic。
  //   - tests/test-ios-ota.js：iOS OTA 分发通道（src/ios-ota.js）的契约——本地
  //     IPA + sidecar 发现、按请求 scheme/host 渲染 manifest（一次投放 loopback/
  //     局域网/Tailscale Funnel 同装）、itms-services 抓取器免登走通。打的是
  //     127.0.0.1:0 进程内服务 + mkdtemp 临时目录，不碰外网——留在发布 tier。
  // 309 + 1 = 310，deterministic 263 + 1 = 264，commands 291 + 1 = 292。
  // 2026-10-11 v2.4.3 发版复核：+1 core deterministic。
  //   - tests/test-json-compression.js：/api/* JSON gzip（src/http/json-compression.js）
  //     的契约——按 Accept-Encoding 压缩一次性整包 JSON、流式/SSE/已编码放行。进程内
  //     http 服务 + 注入压缩流，不碰外网，注册为 core。
  //   - tests/test-model-history-converter.js 补进 core：web_search_call 的 queries
  //     回填（严格第三方 Responses 上游的确定性 422 修复），纯转换函数测试。
  //   - tests/test-file-transfer-routes.js 挂 owner npm:test:core（tier 仍 flow），
  //     不改 core.length。
  // 310 + 1 = 311，deterministic 264 + 1 = 265，commands 292 + 1 = 293。
  // 2026-10-12 v2.5.0 发版复核：+1 core deterministic。
  //   - tests/test-codex-background-progress.js：Codex 原生后台任务进度
  //     （src/cli-adapters/codex-background-events.cjs + src/chat/native-background-tasks.js）
  //     与 codex-exp 适配器 collabAgentToolCall 展示的契约——子任务衍生/两路并行/
  //     嵌套追踪、心跳静默与超时回收、Agent 工具卡片与中文状态。完全 hermetic：
  //     注入 timer/now/emit，fixture 驱动，不碰网络、端口、真进程。
  // 会话医生（tests/test-doctor.js）：312 + 1 = 313，deterministic 266 + 1 = 267，commands 294 + 1 = 295。
  // 2026-10-14 v2.5.2 发版复核：+2 core（1 deterministic + 1 non-UI flutter）。
  //   - tests/test-event-system.js（deterministic）：事件触发器引擎（src/events/ 的
  //     catalog/hub/engine/rules/actions + src/triggers）的契约——事件匹配与已知模式、
  //     任务状态派生事件、规则校验、私网地址判定与签名。完全 hermetic：EventEmitter +
  //     注入 randomUUID/now/dirIdOf，不碰网络、端口、真进程。
  //   - app/test/event_trigger_service_test.dart（flutter，非 UI）：触发器 wire contract
  //     （GET /api/event-triggers、POST/PUT/DELETE 规则路由、draft body、校验）。plain
  //     test()，MockClient + mock SharedPreferences，无 widget 树/模拟器/真 socket。
  // 313 + 2 = 315，deterministic 267 + 1 = 268，flutter 21 + 1 = 22，commands 295 + 1 = 296。
  // 补齐此前登记的 cli-key-accounts（临时目录与假密钥、无真实登录），以及本次
  // claude-oauth-proxy-recovery（本地模拟上游、假凭据）。两者验证核心鉴权不变量，
  // 均无需真实服务或账号；315 + 2 = 317，deterministic 270，commands 298。
  // 2026-10-18 v2.6.2 发版复核：+1 core deterministic。
  //   - tests/test-commandcode-grok-models-route.js：Command Code / Grok 实时模型目录
  //     （src/routes/commandcode-models.js、src/routes/grok-models.js）的契约——按真实
  //     `--list-models` 抓取固化 vendor 分组、忽略周边非模型文本、丢弃 headless-only
  //     段、未鉴权 Grok 列表可服务但不进缓存、兜底列表不缓存。完全 hermetic：
  //     fixture 文本 + mkdtemp 里的假 CLI 脚本，不碰网络/端口/真账号。
  // 317 + 1 = 318，deterministic 271，commands 299。
  // 2026-10-18 v2.6.3 发版复核：+10 core（4 个新登记的保险箱/热词用例 +
  // 以往漏登记、本次补齐 lane 的 4 个 + 2 个 flutter）。四个保险箱用例把
  // 「spawn 时固定的环境」钉死：条目变化只在回合边界换进程，后台任务在跑时顺延
  // 而不是拒绝回合。三个走 injection 的（deterministic、不 spawn 不起服务）、
  // claude-sdk 那个真起子进程+假上游（isolated）；secret-tools 只用 127.0.0.1:0
  // 的进程内服务与 .example.com 字符串。318 + 10 = 328，deterministic 279，
  // isolated 26，flutter 23，commands 308。
  // 补齐已在 HEAD 的逐卡缓存契约，以及本次首页摘要/游标契约：两个 deterministic core。
  // 2026-10-20 v2.7.0 发版复核：+1 core flutter。
  //   - app/test/air_sync_service_test.dart：Air 增量同步机制（真实 HttpServer + WS、
  //     分页/重连/epoch 切换），属于主链路回归，留在 core。
  //   - 同批 app/test/air_indexed_home_test.dart 是 widget 展示测试，按规则归 flow，
  //     不计入 core。
  // 330 + 1 = 331，flutter 23 + 1 = 24。
  // 2026-10-21 v2.8.0 发版复核：+6 core（331 → 337）。
  //   - tests/test-quota-guard.js、tests/test-quota-guard-routes.js（deterministic）：
  //     额度保护闸门的判定与路由契约，纯函数 + 进程内路由，不碰真账号。
  //   - tests/test-chat-stream-resume-startup-death.js（deterministic）：启动期死亡后的
  //     流恢复，属于主链路回归。
  //   - tests/test-claude-refresh-park.js（isolated）：刷新阶梯的退避/停泊与健康文件，
  //     mkdtemp 里的假 CLI 脚本，不碰网络与真账号，但会起子进程所以记 isolated。
  //   - tests/test-official-egress-per-account.js（deterministic）：官方条目的出口 IP
  //     白名单必须钉在正在编辑的那条配置上，属于安全边界。
  //   - app/test/remote_touch_controller_test.dart（flutter）：触摸手势→RFB 指针的坐标
  //     与状态机契约，纯 Dart 不碰 Widget，按非 UI Flutter 计入 core。
  // 337，deterministic 285，isolated 27，flutter 25。
  // v2.8.3 复核新增 7 项：错误持久化、任务清理、HTTP/WS/额度/语音代理
  // 6 项 Node 机制测试使用 stub、临时库或进程内假服务器；Air 删除超时为
  // MockClient + fakeAsync 的非 Widget 测试。均无真实凭据或外部服务依赖。
  // Rust 接入复核：本次增加原生/Node 差分测试（临时合成文件、隔离子进程，
  // 不访问真账号）；同时纳入主线 912d254b 已登记的 relay-model-catalog，
  // 其请求全部使用注入的 fetch stub。344 + 2 = 346，均为 deterministic。
  // v2.8.4 复核新增 3 项：Codex 代理追踪使用内存请求/响应替身；
  // Rust SQLite 使用内存库、临时文件和隔离子进程验证行为兼容；
  // 源码 Rust 启动使用临时仓库、假编译器和独立假服务，不碰宿主服务。
  // 无真实凭据或外部服务依赖，保持 core：349 项，326 条执行命令。
  // v2.9.0 review: four deterministic suites cover Claude egress, Codex
  // account models/OAuth and Rust CPR with injected services or loopback
  // fixtures. Two isolated native suites use temporary credentials and fake
  // CLIs for expired refresh/model discovery. No real accounts are required.
  // Remote frame decoding and pointer queues add two non-Widget Flutter
  // suites; the gesture Widget suite stays in flow. 357 entries, 332 commands.
  // App build 174 review: three deterministic Rust/Air read-model suites
  // compare synthetic snapshots and temporary SQLite fixtures with the Node
  // oracle. No real accounts, user data, devices or external services are used.
  // Remote-screen Widget, wire and live-device suites remain outside core.
  // 360 entries, 335 commands; the non-UI Flutter core remains 28 files.
  // v2.10.0 review: passive Claude quota headers use synthetic response data,
  // injected services and a temporary cache. No account, browser or live API
  // is required. Keep this mechanism regression in deterministic core.
  // 364 entries, 336 commands; non-UI Flutter core is 31 files. The remote
  // screen P2P, LAN resolver and rate controller suites joined core: they drive
  // pure Dart state machines through injected callbacks, MockClient and an
  // injected clock, with no widget tree, simulator or real socket. Flutter is
  // still one batched command, so the command count is unchanged.
  // v2.11 provider trend review: the quota-history adapter suite uses temporary
  // SQLite files and skips explicitly when the native kernel is absent; no
  // account, browser or live API is involved. 365 entries, 337 commands.
  // Provider router review: native-host and virtual-provider suites use
  // temporary stores, loopback fixtures, injected fetch and example.invalid
  // endpoints (virtual-provider also pins MULTICC_DATA_DIR to a temp root).
  // No account, keychain, browser or live API is involved. 367 entries, 339 commands.
  // Re-audited: tests/test-secret-audit.js is a new security boundary suite
  // (vault management, panel reads, tool invocation and missing entries must all
  // leave durable audit records; a failed audit blocks use). It runs on a temp
  // MULTICC_DATA_DIR, spawns nothing and needs no account or live API, so it
  // stays in the deterministic release core tier. 367 + 1 = 368 entries and
  // 339 + 1 = 340 commands, since a new manifest path is a new runner command.
  // 368 entries, 340 commands.
  // Re-audited for the resident task-board migration: tests/test-task-domain-native.js
  // (native task rules, repository quarantine/conflict recovery, panic boundary
  // in a child process) and tests/test-task-board-store.js (resident board
  // handle vs. stateless parity, proxy dirty tracking, transactions) only use
  // temporary directories and the local native kernel; no account, browser or
  // live API. Both are deterministic. tests/test-machines.js (registered on main
  // without a re-audit) uses a temp root and loopback HTTP/WebSocket servers on
  // 127.0.0.1:0 only, so it stays in the isolated lane.
  // Re-audited for the task store v2 schema: tests/test-task-store-v2.js (v1→v2
  // migration with backup, context-record compaction and the 20-turn detail
  // window, no-op writes, batched card access) only uses temporary directories
  // and the local native kernel; deterministic.
  // Re-audited for the task store upgrade gate: tests/test-task-store-migration-gate.js
  // (progress math, retry policy, and a child process holding a 127.0.0.1:0
  // port with a fake native module) uses temp directories and loopback only;
  // deterministic.
  // 368 + 3 + 1 + 1 = 373 entries, deterministic 311 + 1 = 312, 344 + 1 = 345 commands.
  // Windows CLI discovery uses injected filesystem, registry, and process adapters only.
  // Register its seven deterministic regressions in core: 374 entries, 313 deterministic, 346 commands.
  // Re-audited for the send-key preference: tests/test-send-key.js (registered
  // without a re-audit) selects the Enter / Cmd+Enter mode through injected
  // storage and event stubs — plain objects, no clock, port, FS or process —
  // safe for the deterministic release core tier.
  // Re-audited for the Qoder version probe: tests/test-qoder-cli-version-selection.js
  // (registered on main without a re-audit) selects the newest Qoder install by
  // probing `--version` through an injected spawn adapter — plain objects, no
  // clock, port, FS or process — safe for the deterministic release core tier.
  // 374 + 2 = 376 entries, 313 + 2 = 315 deterministic, 346 + 2 = 348 commands.
  // Re-audited for the relay live model catalog: tests/test-provider-models-route.js
  // (registered on main without a re-audit) covers GET /api/providers/:id/models with
  // an injected fetch — the provider store supplies the base URL and credential, the
  // browser never does; unreachable gateways fall back to the static list. Plain
  // objects, no clock, port, FS or process — safe for the deterministic release tier.
  // Re-audited for the chat background activity line: tests/test-chat-bg-activity.js
  // drives the status-line module with fake timers, a stubbed poller and injected
  // format helpers — no clock, port, FS or process of its own — safe for the
  // deterministic release tier.
  // 376 + 2 = 378 entries, 315 + 2 = 317 deterministic, 348 + 2 = 350 commands.
  // Re-audited for the resident Claude API error incident:
  // tests/test-claude-api-error-message.js (already run by npm:test:core) drives
  // the turn engine, background hold and Claude adapter with plain objects and
  // no-op callbacks — no clock, port, FS or process — safe for the deterministic
  // release tier.
  // 378 + 1 = 379 entries, 317 + 1 = 318 deterministic, 350 + 1 = 351 commands.
  // Re-audited for stale CLI session-home cleanup: the janitor tests create an
  // isolated temporary root and verify that only stale, whitelisted directories
  // are removed. This is a filesystem safety boundary in the host lifecycle.
  // 379 + 1 = 380 entries, 30 + 1 = 31 isolated, 351 + 1 = 352 commands.
  // Re-audited for the Rust front door and the lossless JS/Rust bridge:
  // tests/test-gateway-child.js pins the peer-identity boundary behind
  // multicc-gateway (PROXY v1 parsing, request-locality on the real peer, the
  // lifeline and the inherited-environment guard). It binds random loopback
  // ports and spawns one child for the EADDRINUSE exit, so it is isolated.
  // tests/test-js-semantics-boundary.js, tests/test-native-js-bridge.js and
  // tests/test-task-run-context.js call the native kernels with in-memory
  // values only — no clock, port, FS or process — so they are deterministic.
  // 380 + 4 = 384 entries, 318 + 3 = 321 deterministic, 31 + 1 = 32 isolated,
  // 352 + 4 = 356 commands.
  // Quota settings now exercise the real Rust gateway and its Node child.
  // Keep the core set, moving that suite to isolated: 320 deterministic, 33 isolated.
  // tests/test-redaction-native.js compares the Rust text redaction with the
  // frozen Node rules on in-memory strings only, so it is deterministic.
  // tests/test-api-error-policy-native.js compares the Rust API error policy
  // with the frozen Node module on in-memory values, fixtures and seeded
  // generators (no clock, port, FS or process), so it is deterministic too.
  // tests/test-provider-semantic-scrub-native.js compares the Rust semantic
  // scrub and route walk with the frozen Node reference on in-memory events,
  // fixtures and seeded generators (no clock, port, FS or process) as well:
  // 387 entries, 323 deterministic, 359 commands.
  // Removing the JavaScript Claude transport registers
  // tests/test-claude-lane-differential.js: it drives the frozen SDK and the
  // native lane against the same temp-directory fake CLI (one child process
  // each, no port or network), so it is isolated. 387 + 1 = 388 entries,
  // 33 + 1 = 34 isolated, 359 + 1 = 360 commands.
  // Authentication migration adds tests/test-auth-security-native.js. It
  // compares the frozen Node contract, drives ephemeral loopback HTTP servers
  // and a bounded GC child, and verifies capability consumption and expiry.
  // Core/isolated: 389 entries, 35 isolated, 361 commands.
  // Native auth HTTP differential and shared-ticket/restart isolation: one more isolated entry.
  // Workspace transport now runs real HTTP/HTTPS and stream cancellation fixtures.
  // Add the dedicated transport suite as core/isolated; the existing sharing suite
  // retains its reviewed other tier and now also uses the isolated lane.
  // Source administration routes now verify real gateway/oracle HTTP, native
  // owner revocation, failed persistence and restart using isolated fixtures.
  // Move the existing route suite into core/isolated: 392 entries, 38 isolated.
  // Re-audited for the native session-record owner: tests/test-session-records-differential.js
  // compares the frozen Node lifecycle with the native owner over seeded in-memory
  // sequences with an injected timer queue (no real clock, port, FS or process),
  // and tests/test-session-records-durable.js uses only temporary directories plus
  // the local native kernel for disk-format, rotation and recovery fixtures. Both
  // are deterministic core entries run by npm:test:state.
  // 392 + 2 = 394 entries, 323 + 2 = 325 deterministic, 364 + 2 = 366 commands.
  // Re-audited for the native directory registry: tests/test-directory-records-differential.js
  // runs a seeded 1200-step differential against the frozen Node repository and
  // journal over temporary directories, and tests/test-directory-records-durable.js
  // covers envelope/rotation/crash-replay fixtures in temp roots. Both are
  // deterministic core entries run by npm:test:state and touch no port or
  // external process.
  // 394 + 2 = 396 entries, 325 + 2 = 327 deterministic, 366 + 2 = 368 commands.
  // Re-audited for the native workspace subscription owner:
  // tests/test-workspace-ws-native.js drives the native owner against frozen
  // raw-frame, heartbeat and backpressure oracles in memory (no port, real
  // clock, filesystem or child process), so it is deterministic core under
  // npm:test:core. tests/test-workspace-ws-isolated.js starts the real gateway
  // and server.js on a temporary data root and connects real WebSocket clients
  // over loopback and LAN, so it is isolated core under
  // npm:test:integration:isolated.
  // 396 + 2 = 398 entries, 327 + 1 = 328 deterministic, 38 + 1 = 39 isolated,
  // 368 + 2 = 370 commands (367 Node entries).
  // Re-audited for the native chat-session runtime owner:
  // tests/test-chat-runtime-native.js compares the native turn-runtime owner to
  // the frozen legacy store over a seeded 1200-step differential plus route
  // proof, clock-reentrancy and host-identity fixtures in memory, so it is
  // deterministic core under npm:test:core. tests/test-chat-turn-isolated.js
  // starts the real gateway and server.js on a temporary data root with a fake
  // Claude CLI and drives connect/stream/reconnect/cancel/delete over loopback
  // WebSockets, so it is isolated core under npm:test:integration:isolated.
  // Re-audited for the native Claude chat-event reducer:
  // tests/test-chat-events-differential.js compares the native reducer with the
  // frozen legacy implementation over seeded randomized, fuzz, adversarial and
  // real-capture traces in memory (no port, filesystem or child process), so it
  // is deterministic core under npm:test:core.
  // tests/test-chat-events-isolated.js starts the real gateway and server.js on
  // a temporary data root with a fake Claude CLI and drives stream/result,
  // tool_result, background task, API-error, interrupt and replay over loopback
  // WebSockets, so it is isolated core under npm:test:integration:isolated.
  // 400 + 2 = 402 entries, 329 + 1 = 330 deterministic, 40 + 1 = 41 isolated,
  // 372 + 2 = 374 commands (371 Node entries).
  // Re-audited for the native adapter-neutral chat-event reducer:
  // tests/test-chat-adapter-events-differential.js compares the native reducer
  // with the frozen legacy implementation over seeded fixture, randomized,
  // perturbed, adversarial and host-port traces in memory (no port, filesystem
  // or child process), so it is deterministic core under npm:test:core.
  // tests/test-chat-adapter-events-isolated.js starts the real gateway and
  // server.js on a temporary data root with fake codex/opencode CLIs and drives
  // assistant text, tool result, tool card and idle over loopback WebSockets,
  // so it is isolated core under npm:test:integration:isolated.
  // Re-audited for the native turn-finalization planner:
  // tests/test-chat-finalize-differential.js compares the native planner with
  // the frozen legacy implementation over seeded randomized, table,
  // classification/handoff and clock traces in memory (no port, filesystem or
  // child process), so it is deterministic core under npm:test:core.
  // tests/test-chat-finalize-isolated.js starts the real gateway and server.js
  // on a temporary data root with a fake Claude CLI and drives clean
  // completion, crash, no-result, queued follow-up and cancel over loopback
  // WebSockets, so it is isolated core under npm:test:integration:isolated.
  // Re-audited for the terminal-config regression:
  // tests/test-session-model-terminal-config.js writes a temporary HOME with a
  // ccswitch-style ~/.claude/settings.json and ~/.codex/config.toml, then
  // builds the adapters and the settings override against fake provider
  // summaries in-process (no real home, port, child CLI or service), so it is
  // deterministic core under npm:test:core.
  // 404 + 2 = 406 entries, 331 + 1 = 332 deterministic, 42 + 1 = 43 isolated,
  // 376 + 2 = 378 commands (375 Node entries); this tranche adds one more of
  // each: 407 entries, 333 deterministic, 379 commands (376 Node entries).
  // Re-audited for the native transcript governor:
  // tests/test-transcript-prune-differential.js compares the Rust transcript
  // pruning/measurement kernel with the frozen Node implementation over seeded
  // randomized and hand-built transcripts in a temporary HOME (no port, real
  // service, live account or user data), so it is deterministic core under
  // npm:test:core. 407 + 1 = 408 entries, 333 + 1 = 334 deterministic,
  // 379 + 1 = 380 commands (377 Node entries).
  // Re-audited for the Rust native-session guards (codex rollout + vendor
  // native stores): tests/test-codex-rollout-guard.js and
  // tests/test-native-session-guard.js were already core deterministic but had
  // no package entrypoint, and tests/test-native-session-guards-differential.js
  // compares the Rust kernel with the frozen Node guards over isolated mkdtemp
  // trees (no port, real service, live account or user data), so all three are
  // deterministic core under npm:test:core.
  // The two existing guard tests were already core entries but had no
  // entrypoint, so this tranche adds one entry (the differential suite) and
  // three Node commands: 408 + 1 = 409 entries, 334 + 1 = 335 deterministic,
  // 380 + 1 = 381 commands (378 Node entries).
  // Re-audited for the Rust background-task owner:
  // tests/test-background-tasks-differential.js compares the native owner with
  // the frozen legacy runtime (helpers only, no real tail child) over hand-built
  // and seeded randomized interleavings with a fake clock and temporary output
  // files only (no port, real service, live account or user data), so it is
  // deterministic core under npm:test:core.
  // Re-audited for the Rust background-hold owner and held-turn injection:
  // tests/test-background-hold-differential.js compares the native hold with the
  // frozen legacy hold under a fake clock (timers only, no port, real service,
  // live account or user data) and tests/test-held-turn-injection.js exercises
  // the delivery wiring over a temporary database and stubbed ports (no real
  // CLI), so both are deterministic core under npm:test:core.
  // 410 + 2 = 412 entries, 336 + 2 = 338 deterministic, 382 + 2 = 384 commands
  // (381 Node entries).
  // Re-audited for the RustTurnProgress owner: tests/test-turn-progress-differential.js
  // compares the native heartbeat, timing, timeline and delivery-probe kernels with
  // the frozen legacy modules over seeded interleavings, a fake clock and fake
  // timers in memory (no port, real service, live account or user data), so it is
  // deterministic core under npm:test:core.
  // 412 + 1 = 413 entries, 338 + 1 = 339 deterministic, 384 + 1 = 385 commands
  // (382 Node entries).
  // 历史服务迁移复核：test-chat-history-differential.js 使用内存仓库、固定时钟
  // 与冻结旧实现比较失败、重入及随机操作；不访问端口、真实账号或用户数据。
  // 因此登记核心确定性层：414 entries、340 deterministic、386 commands。
  // 文件仓库差分只使用内存文件系统与固定种子，不访问真实服务或用户数据。
  // 新增核心确定性入口：415 entries、341 deterministic、387 commands。
  // 无人值守监督器 v2：test-unattended-supervisor/routes/fifo-order 三个文件用假 aux、
  // 内存调度器与固定时钟，不访问端口、真实账号或模型，登记核心确定性层：
  // 418 entries、344 deterministic、390 commands。
  // 历史宿主运行时迁移：test-chat-history-runtime-differential.js 用假端口、真实
  // 临时数据根与固定种子随机序列比较旧运行时与 RustChatHistoryRuntime，不访问
  // 端口、真实账号或用户数据，登记核心确定性层：419 entries、345 deterministic、
  // 391 commands（388 Node entries）。
  // The egress-fetch suite binds only loopback proxy/listener sockets and uses
  // fake provider bindings; it never dials the public network or reads account
  // state. Re-audited as deterministic core: 420 entries, 346 deterministic,
  // 392 commands (389 Node entries).
  // The Rust front door reads numeric query values through the shared qs
  // model, so tests/test-qs-query-fixture.js mounts the installed Express in
  // the test process and compares its req.query answers with the committed
  // fixture the Rust unit test reads (no port opened outside loopback, no real
  // service, account or user data). Re-audited as deterministic core:
  // 421 entries, 347 deterministic, 393 commands (390 Node entries).
  // The Rust front-door fixture suite runs each frozen-oracle/proxy-corpus
  // generator in verify mode, isolated HOME/TMPDIR, loopback proxies only and a
  // macOS sandbox that denies non-loopback egress; it opens no real service and
  // reads no account state. Re-audited as deterministic core:
  // 422 entries, 348 deterministic, 394 commands (391 Node entries).
  // The Auto Provider migration fixtures (pricing, selection key, routing,
  // runtime) are built from frozen Node oracles under an injected clock, a
  // recording Jev fake and a rejecting fetch trap; the differential test runs
  // each section in an isolated child with loopback-pinned proxies and opens no
  // service. Re-audited as deterministic core:
  // 423 entries, 349 deterministic, 395 commands (392 Node entries).
  // The agent-resources host-port contract (the Rust front door's callback
  // surface after the six public routes moved into native/gateway) is a plain
  // in-memory harness: fake Express app, fake runtime object, no port, clock,
  // filesystem or process. Re-audited as deterministic core:
  // 424 entries, 350 deterministic, 396 commands (393 Node entries).
  // The secrets-vault host-port contract (the Rust front door's callback
  // surface after the five /api/secrets* routes moved into native/gateway) is
  // the same kind of plain in-memory harness: fake Express app, a stub vault
  // recording calls, no port, clock, filesystem or process. Re-audited as
  // deterministic core:
  // 425 entries, 351 deterministic, 397 commands (394 Node entries).
  // The token-usage role host-port contract (the Rust front door's callback
  // surface after GET /api/token-usage/by-role moved into native/gateway) is the
  // same kind of plain in-memory harness: fake Express app, a stub tracker
  // recording calls, no port, clock, filesystem or process. Re-audited as
  // deterministic core:
  // 426 entries, 352 deterministic, 398 commands (395 Node entries).
  // Native code-revision differential coverage uses temporary Git fixtures and
  // a frozen Node oracle; it reads no user checkout and contacts no service.
  // Re-audited: 427 entries, 353 deterministic, 399 commands (396 Node entries).
  // The writer-ownership tranche registers three more deterministic Node
  // entries: tests/test-chat-history-tail-append.js (tail-append ledger over a
  // temp repo + FIFO runtime, no port or account), tests/test-delivery-finalize-native.js
  // (Rust delivery-finalize transaction against a temp task-shell store, still
  // differential-only) and tests/test-writer-launcher.js (the fail-closed
  // multicc-writer binary spawning temp-dir fixture children, no port, service
  // or account). All three are hermetic: 427 + 3 = 430 entries, 353 + 3 = 356
  // deterministic, 399 + 3 = 402 commands (399 Node entries).
  // Retiring the Node routing-test handler removes its unit suite; the frozen
  // behaviour now lives in the Rust front-door differential (provider-misc.js,
  // outside the release tier): 430 - 1 = 429 entries, 356 - 1 = 355
  // deterministic, 402 - 1 = 401 commands (398 Node entries).
  // 回执隔离回归只使用临时数据库，无外部服务；新增一个确定性核心用例文件。
  // 超长历史会话的 OOM 回归（tests/test-chat-history-oversize-session.js）在临时
  // 目录里合成 transcript，再用受限堆的子进程整份读一遍，断言读取放大倍数与
  // 「服务一页不改落盘文件」；无端口、无账号、无外部服务，子进程属临时夹具，
  // 与 tests/test-writer-launcher.js 同类。复审为确定性核心：
  // 430 + 1 = 431 entries, 356 + 1 = 357 deterministic, 402 + 1 = 403 commands
  // (400 Node entries)。
  // The migration adds 15 deterministic native command, scheduler, and SQLite
  // regression suites with temporary fixtures, plus one isolated quota wiring
  // suite using a temporary database. They require no external accounts.
  // Re-audited: 447 entries, 372 deterministic, 44 isolated, 419 commands.
  // 2026-11-14 补登记复核：+1 core deterministic。main 上的
  // tests/test-opencode-native-provider-roundtrip.js 随它的修复一起入库、已进
  // npm:test:core，但漏了 tiers 登记（门禁在 main 上就是红的）。它钉的是
  // validProviderId 对 opencode 原生线（opencode-native:<id>）的结构式接受：
  // 以前新建任务重放上一个运行态时一律 400 invalid provider。完全
  // hermetic：mkdtemp 临时目录、无网络、无端口、无时钟/随机依赖，按先例
  // tests/test-opencode-go-default-provider.js 注册为 core deterministic。
  // 同批 app/test/session_auto_commit_test.dart 补登为 other/flutter，不进 core。
  // 447 + 1 = 448 entries, 372 + 1 = 373 deterministic, 419 + 1 = 420 commands.
  // 2026-11-15 events & triggers 簇（15 条公开路由）迁到 Rust 前门：
  // tests/test-events-host.js 钉宿主端口的 op 映射、回环闸门与 500 信封，
  // 完全 hermetic（纯内存假依赖、无端口、无时钟/随机依赖），按先例
  // tests/test-agent-resources-host.js 登记为 core deterministic。
  // 448 + 1 = 449 entries, 373 + 1 = 374 deterministic, 420 + 1 = 421 commands。
  // 2026-11-15 任务面 16 条公开路由迁到 Rust 前门：tests/test-task-routes-host.js
  // 钉宿主端口的 op 映射、回环闸门、错误信封与依赖校验，完全 hermetic（纯内存
  // 假依赖、无端口、无时钟/随机依赖），并按 events-host 先例挂进
  // npm:test:core 的 `node --test` 批次（批次按测试文件切命令）。
  // 449 + 1 = 450 entries, 374 + 1 = 375 deterministic, 421 + 1 = 422 commands。
  // 2026-11-15 分享与电脑簇 21 条公开路由迁到 Rust 前门：
  // tests/test-share-machines-host.js 钉宿主端口的 op 映射、回环闸门、错误信封、
  // 三个退休模块的捕获挂载与依赖校验；机器域用假 addon，分享/工作区用内存假依赖，
  // 完全 hermetic（无端口、无时钟/随机依赖、只写一个 mkdtemp 假 addon 文件），
  // 按先例 tests/test-task-routes-host.js 登记为 core deterministic。
  // 450 + 1 = 451 entries, 375 + 1 = 376 deterministic, 422 + 1 = 423 commands。
  // 2026-11-15 宿主与系统操作簇 40 条公开路由迁到 Rust 前门：
  // tests/test-host-ops-host.js 钉宿主端口的 op 表（40 条一一对应且都已注册）、
  // 回环闸门、未知 op、错误信封、重启/更新只调用注入的替身一次、host-write 读前门的
  // `local` 事实。完全 hermetic（假 express、纯内存假依赖，不起端口、不执行任何
  // 系统调用或重启），按先例 tests/test-share-machines-host.js 登记为 core deterministic。
  // 451 + 1 = 452 entries, 376 + 1 = 377 deterministic, 423 + 1 = 424 commands。
  // 2026-11-15 编排与无人值守簇 23 条公开路由迁到 Rust 前门（排除集 7 条留在 Node）：
  // tests/test-orchestration-host.js 钉宿主端口的 op 表（23 条一一对应且都已注册、
  // 排除集 7 条既不在 op 表也不在捕获应用上）、回环闸门、未知 op、错误信封与
  // v1 waits 信封 id 的传递。完全 hermetic（内存世界替身、不起端口、配置文件只写
  // mkdtemp 目录），按先例 tests/test-host-ops-host.js 登记为 core deterministic。
  // 452 + 1 = 453 entries, 377 + 1 = 378 deterministic, 424 + 1 = 425 commands。
  // 2026-11-16 provider 状态所有权迁移：tests/test-provider-defaults-native-owner.js
  // 钉 Rust ProviderDefaultsStore 的加载/快照/原子落盘与两种写失败时序（普通默认值
  // 保留内存更新，子任务默认值落盘失败不发布），以及与冻结旧实现的内部操作重放。
  // 完全 hermetic（mkdtemp 临时根、无端口、无时钟/随机依赖），按先例
  // tests/test-provider-references.js 挂进 npm:test:provider-router 的同一批次，
  // 登记为 core deterministic。上一轮新增该测试时漏登记，CI 一直没跑到，本轮补齐。
  // 453 + 1 = 454 entries, 378 + 1 = 379 deterministic, 425 + 1 = 426 commands。
  // 2026-11-17 provider 写入决策下沉到 Rust（createProvider / updateProvider /
  // deleteProvider 与 settingsConfig 组装）：新增两个差分测试，都以冻结的旧实现为
  // oracle、同一份语料同时喂两侧并逐字节比较，完全 hermetic（内存里的记录清单与替身
  // 官方目录，固定 uuid/时间/端口，不起端口、不碰文件系统、不读真实 provider 库）。
  //   - tests/test-provider-settings-config.js：settingsConfig 簇（135,084 次比较）
  //   - tests/test-provider-writes-differential.js：create/update/delete（1,862 次对拍，
  //     含副作用调用序列比对）
  // 两者按先例 tests/test-agent-resources-host.js 登记为 core deterministic，同时追加进
  // npm:test:rust 的入口列表。发布计划按条目各生成一条命令（并非按 package.json 脚本合并），
  // 所以 commands 随条目同增 2。
  // 454 + 2 = 456 entries, 379 + 2 = 381 deterministic, 426 + 2 = 428 commands。
  // 2026-11-16 Node 后端剩余面台账：tests/test-node-surface-ledger.js 把
  // docs/rust-migration/node-surface-ledger.json 与 docs/backend-runtime-inventory.md 的运行时捕获
  // 逐簇、逐层对账（路由按源文件归簇、中间件按「名字@挂载#序号」归组），并注入 6 种漂移与一种位置
  // 整体平移来证明检查不是空转。完全 hermetic（只读入库文档与脚本，纯内存比较，无网络、无端口、
  // 无子进程、无时钟/随机依赖），按先例 tests/test-request-locality.js 登记为 core deterministic，
  // 挂进 npm:test:governance。同批的 tests/test-provider-id-validation-differential.js 需要原生模块，
  // 登记为 flow isolated（npm:test:rust），不进 core 集，所以这里只 +1。
  // 456 + 1 = 457 entries, 381 + 1 = 382 deterministic, 428 + 1 = 429 commands。
  // 2026-11-18 调度恢复所有权收尾复核：+3 core deterministic，三个都是本任务前几批
  // 随代码入库却漏同步这几个数字的登记，门禁因此在 main 上红在 462 !== 459。逐个审过
  // 都留在发布 tier（都已挂进 npm:test:core 的 `node --test` 批次）：
  //   - tests/test-production-question-owner.js：server.js 必须用生产问题宿主 +
  //     Rust 调度器的组合装配（源码断言），以及宿主在真实 addon 下的取证顺序；
  //   - tests/test-recovery-state-differential.js：recoveryState 投影与冻结的迁前
  //     实现逐字段对拍（旧实现按原 import base 加载，不走当前 Rust 路径）；
  //   - tests/test-scheduler-recovery-rust.js（本批补登记）：Rust 恢复所有者在同一
  //     版本化 SQLite 事务内读取、校验并提交分类状态与活动任务 id，含版本冲突整体回滚。
  // 三者只在 mkdtemp 临时目录里开 SQLite 文件、按需起本仓内的原生所有者可执行文件
  // （与先例 tests/test-orchestration-canonical-native.js 同一模式），不绑端口、不碰
  // 真实数据根、无网络、无时钟/随机依赖，是 hermetic 的。
  // 459 + 3 = 462 entries, 382 + 3 = 385 deterministic, 431 + 3 = 434 commands。
  // 2026-11-19 WS host stage: tests/test-ws-host-differential.js drives the
  // frozen legacy send-queue oracle and the RustWsHost through the same op
  // stream (9 directed cases + a seeded fuzz) and compares the transport,
  // effect and callback streams byte for byte. Fully hermetic (fake sockets,
  // injected clock/scheduler, no ports or network), registered core
  // deterministic under npm:test:security.
  // 462 + 1 = 463 entries, 385 + 1 = 386 deterministic, 434 + 1 = 435 commands。
  // 2026-11-19 /ws/machines cutover: tests/test-ws-machines-differential.js
  // drives the frozen Node bridge (tests/helpers/legacy-ws-machines.js) and
  // the Rust front door against one fake peer through the same raw socket and
  // compares the client-visible bytes (handshake status line, every frame's
  // opcode and payload digest, close code and reason). It spawns the gateway
  // binary and a Node fixture on ephemeral loopback ports, so it follows the
  // precedent tests/test-gateway-auth-native.js and is registered core
  // ISOLATED (not deterministic) under npm:test:security: no real data root,
  // no network beyond loopback, no clock or randomness dependency.
  // 463 + 1 = 464 entries, 386 deterministic unchanged, 46 + 1 = 47 isolated,
  // 435 + 1 = 436 commands。
  // 2026-11-19 native /ws/chat replay buffer + client registry (RustWsHost owns
  // both through src/ws/ws-host.js). Two tests, both reviewed:
  //  - tests/test-chat-replay-hub.js drives the real native host with fake
  //    sockets (no ports, no network, no real data root) -> core deterministic
  //    under npm:test:security;
  //  - tests/test-chat-replay-wiring-capture.js re-runs the real gateway +
  //    Node server + fake CLI capture on an isolated root and compares it with
  //    the frozen golden -> core ISOLATED under npm:test:integration:isolated.
  // 464 + 2 = 466 entries, 386 + 1 = 387 deterministic, 47 + 1 = 48 isolated,
  // 436 + 2 = 438 commands。
  // 2026-11-20 client-visible /ws/chat contract (upgrade status, frame order and
  // key sets, exact small frames, close code/reason) frozen from the Node-terminated
  // implementation: tests/test-chat-ws-conformance.js re-runs the real gateway +
  // Node server + fake CLI capture on an isolated root and compares it with
  // docs/rust-migration/differential/chat-ws-conformance-golden.json -> core
  // ISOLATED under npm:test:integration:isolated; no real data root, loopback only.
  // 466 + 1 = 467 entries, 387 deterministic unchanged, 48 + 1 = 49 isolated,
  // 438 + 1 = 439 commands。
  // 2026-11-20 the Node end of the /ws/chat bridge (src/ws/gateway-chat-bridge.js):
  // tests/test-gateway-chat-bridge.js checks its codec against the byte corpus the
  // Rust module generates and drives the virtual socket against a scripted front
  // door on loopback ports it opens itself -> core deterministic under
  // npm:test:security.
  // 467 + 1 = 468 entries, 387 + 1 = 388 deterministic, 49 isolated unchanged,
  // 439 + 1 = 440 commands。
  // 2026-11-20 the /ws/chat admission decision (multicc_core::ws_admission):
  // tests/test-ws-admission-differential.js drives the real connection router
  // through the frozen admission corpus with in-process fakes, no port and no
  // network -> core deterministic under npm:test:security.
  // 468 + 1 = 469 entries, 388 + 1 = 389 deterministic, 49 isolated unchanged,
  // 440 + 1 = 441 commands。
  // 2026-11-20 connect-time /ws/chat frames now owned by Rust (the chat_history
  // byte budget, the task_state seed gate and payload, the ordered connect
  // plan). Two tests, both hermetic (no port, no network, no real data root;
  // the task-short-code registry that would mint into a persisted file is
  // stubbed), both core deterministic under npm:test:security:
  //  - tests/test-chat-connect-frames-wiring.js drives the JS faces production
  //    calls, through the real addon, against the frozen corpora and the frozen
  //    Node oracles;
  //  - tests/test-ws-envelope-pin.js pins ws-envelope-golden.json to the live
  //    createWsEnvelope, closing the loop the Rust kernel test left open.
  // 469 + 2 = 471 entries, 389 + 2 = 391 deterministic, 49 isolated unchanged,
  // 441 + 2 = 443 commands。
  // Restart supervisor and real-server checks use isolated processes and the
  // debug binaries built by test:release:core before the manifest runner.
  // Settings byte/permission differential adds one deterministic entry; remote
  // host action key mappings add one non-UI Flutter core entry (no device IO).
  // Message-composer native/frozen differential adds one deterministic Node
  // entry: live-value/exception/UTF-16 checks, fixture-only state, no port or
  // network. Keep it in core and account for its one additional runner command.
  // 473 -> 474 entries, 392 -> 393 deterministic, 444 -> 445 commands.
  // Session-state native API adds one deterministic Node entry and one command.
  // Chat-history file repository and session creation differential each add one deterministic entry and command.
  // Session runtime-busy differential adds one deterministic entry and command.
  // Session pending-configuration differential adds one deterministic entry and command.
  // Session login-terminal differential adds one deterministic entry and command.
  // Session delivery differential adds one deterministic entry and command.
  // Hibernation-reclaimer differential adds one deterministic entry and command.
  // Session persistence and the two ACP differentials add deterministic entries and commands.
  // The agy account boundary test joins the provider-router lane as one
  // deterministic core entry; its lane command already existed.
  // All prior manifest entries, variants and commands are preserved.
  // 任务板分类差分在临时目录比较冻结实现，不依赖在线 Aux，每次发布多运行一项。
  assert.ok(core.some(entry => entry.path === 'tests/test-task-board-runtime-differential.js'));
  // The native display attribution differential pins backend task identity, callback
  // failures and all three response paths using only temporary board and shell stores.
  assert.ok(core.some(entry => entry.path === 'tests/test-task-display-attribution.js'));
  // Sanitized large-context prefix & memory-retrieval regression is purely hermetic
  // (fixture-only, no port, no network, no real data root) and joins deterministic core:
  // 488 -> 489 entries, 407 -> 408 deterministic, 459 -> 460 commands.
  assert.ok(core.some(entry => entry.path === 'tests/test-large-context-prefix.js'));
  assert.ok(core.some(entry => entry.path === 'tests/test-captured-route-differential.js' && entry.lane === 'deterministic'));
  assert.ok(core.some(entry => entry.path === 'tests/test-session-meta-routes.js' && entry.lane === 'deterministic'));
  assert.ok(core.some(entry => entry.path === 'tests/test-unattended-native-differential.js' && entry.lane === 'deterministic'));
  assert.ok(core.some(entry => entry.path === 'tests/test-shared-host-exports.js' && entry.lane === 'deterministic'));
  // Re-audited for v2.26.0: four hermetic core tests joined the manifest:
  // test-agy-resident.js (isolated fake-agy-stream fixture),
  // test-runtime-batch18-differential.js, test-state-store-host.js, and
  // test-voice-runtime-differential.js (all deterministic, fixture-only).
  assert.ok(core.some(entry => entry.path === 'tests/test-agy-resident.js' && entry.lane === 'isolated'));
  assert.ok(core.some(entry => entry.path === 'tests/test-runtime-batch18-differential.js' && entry.lane === 'deterministic'));
  assert.ok(core.some(entry => entry.path === 'tests/test-state-store-host.js' && entry.lane === 'deterministic'));
  assert.ok(core.some(entry => entry.path === 'tests/test-voice-runtime-differential.js' && entry.lane === 'deterministic'));
  // Batch 19 adds one deterministic core entry: task-shell port differential
  // coverage uses in-memory SQLite, injected effects and fixed clocks, with
  // no subprocesses, listeners or external network. The frozen sources are
  // read-only; existing entries and variants are unchanged.
  assert.ok(core.some(entry => entry.path === 'tests/test-runtime-batch19-differential.js' && entry.lane === 'deterministic'));
  // B20 differential uses only isolated temporary files, injected transports and fixed clocks.
  assert.ok(core.some(entry => entry.path === 'tests/test-runtime-batch20-differential.js' && entry.lane === 'deterministic'));
  // B21 adds one hermetic signal-owner parity suite with injected handles and clocks.
  assert.ok(core.some(entry => entry.path === 'tests/test-runtime-batch21-differential.js' && entry.lane === 'deterministic'));
  // Re-audited for v2.26.2 (batch 27): three hermetic deterministic differential suites
  // comparing frozen batch-27 session bundle, lifecycle, and profile routes with Rust bindings
  // using only in-memory fakes and temporary directories (no network, ports, or real sessions).
  assert.ok(core.some(entry => entry.path === 'tests/test-session-bundle-native-differential.js' && entry.lane === 'deterministic'));
  assert.ok(core.some(entry => entry.path === 'tests/test-session-lifecycle-native-differential.js' && entry.lane === 'deterministic'));
  assert.ok(core.some(entry => entry.path === 'tests/test-session-profile-native-differential.js' && entry.lane === 'deterministic'));
  // Batch 28 compares gateway dispatch with the frozen host using in-memory sessions and ports.
  assert.ok(core.some(entry => entry.path === 'tests/test-gateway-host-differential.js' && entry.lane === 'deterministic'));
  // The native task-shell host and frozen implementation run with injected in-memory ports.
  assert.ok(core.some(entry => entry.path === 'tests/test-task-shell-host-native.js' && entry.lane === 'deterministic'));
  // Re-audited for v2.26.5 (batch 32): three hermetic deterministic differential suites
  // comparing frozen batch-32 message corpus, providers host routes, and search index
  // with Rust bindings using only in-memory fakes, SQLite, and temporary directories.
  assert.ok(core.some(entry => entry.path === 'tests/test-message-corpus-differential.js' && entry.lane === 'deterministic'));
  assert.ok(core.some(entry => entry.path === 'tests/test-providers-host-differential.js' && entry.lane === 'deterministic'));
  assert.ok(core.some(entry => entry.path === 'tests/test-search-index-differential.js' && entry.lane === 'deterministic'));
  assert.ok(manifest.tests.some(entry => entry.path === 'app/test/remote_ime_controller_test.dart'
    && entry.tier === 'flow' && entry.lane === 'flutter'));
  // Re-audited for v2.26.6 (batch 35): five hermetic deterministic differential
  // suites comparing frozen batch-35 chat streams, platform hosts, price table,
  // quota sources, and task-shell runtime with Rust bindings using only injected
  // in-memory ports, fixture URLs, and temporary directories (no network, no
  // real credentials, no live service).
  for (const path of [
    'tests/test-batch35-chat-differential.js',
    'tests/test-batch35-platform-differential.js',
    'tests/test-price-table-native-differential.js',
    'tests/test-quota-sources-native-differential.js',
    'tests/test-runtime-batch35-tasks-differential.js',
  ]) {
    assert.ok(core.some(entry => entry.path === path && entry.lane === 'deterministic'), `${path} must stay core`);
  }
  // Batch 36 adds three deterministic differential suites over ten frozen port
  // modules: fake SDK handles/streams/timers and manifest reads only. The
  // scenarios neither bind sockets nor contact live providers or processes.
  for (const path of [
    'tests/test-runtime-bridge-cpr.js',
    'tests/test-runtime-bridge-ports.js',
    'tests/test-runtime-bridge-streams.js',
  ]) {
    assert.ok(core.some(entry => entry.path === path && entry.lane === 'deterministic'), `${path} must stay core`);
  }
  // 2026-12-02 chat history LRU byte cap + task shell migrateTaskSessions memo
  // (tests/test-chat-history-cache-lru.js, tests/test-task-shell-migrate-memo.js):
  // fake SDK handles and temp dirs only, join existing architecture/task-shells
  // commands. The three employee suites bring the combined total to 521 entries,
  // 439 deterministic entries, and 492 commands.
  // 2026-12-03 chat history SQLite offset-index byte accounting
  // (tests/test-chat-history-index-bytes.js): temp SQLite files only, joins the
  // existing architecture command. 522 entries, 440 deterministic, 493 commands.
  assert.equal(core.length, 522, 'the reviewed core set changed; re-audit the release tier');
  assert.equal(plan.entries.length, 522);
  // The employee picker, chat memory and route contract are hermetic core regressions.
  for (const path of ['tests/test-employees-route-b.js', 'tests/test-air-employee-picker.js', 'tests/test-chat-employee-memory.js']) {
    assert.ok(core.some(entry => entry.path === path && entry.lane === 'deterministic'), `${path} must stay core`);
  }
  assert.deepEqual(
    [...new Set(plan.entries.map(entry => entry.lane))].sort(),
    [...RELEASE_CORE_LANES].sort(),
  );
  assert.equal(core.filter(entry => entry.lane === 'deterministic').length, 440);
  assert.equal(core.filter(entry => entry.lane === 'isolated').length, 50);
  assert.equal(core.filter(entry => entry.lane === 'flutter').length, 32,
    'the reviewed non-UI Flutter core set changed; re-audit it before release');

  const expectedPaths = core.flatMap(entry => Array.from(
    { length: entry.variants?.length || 1 }, () => entry.path,
  )).sort();
  const plannedPaths = plan.commands.flatMap(command => command.paths).sort();
  assert.deepEqual(plannedPaths, expectedPaths, 'the runner must neither skip nor add manifest paths');
  assert.equal(plan.commands.length, 493,
    '489 Node entries, two extra variant executions, and one batched Flutter command are expected');

  const presentationSuites = new Map([
    ['tests/test-chat-history-ordering.js', 'other'],
    ['tests/test-chat-history-view.js', 'other'],
    ['tests/test-chat-recovery-service.js', 'flow'],
    ['tests/test-task-board-groups.js', 'other'],
  ]);
  for (const [testPath, tier] of presentationSuites) {
    const entry = manifest.tests.find(candidate => candidate.path === testPath);
    assert.equal(entry?.tier, tier, `${testPath} is UI/presentation coverage and must not block a release`);
  }

  const dispatchVariants = plan.commands
    .filter(command => command.paths.includes('tests/test-dispatch-loop-isolated.js'))
    .map(command => command.args.slice(1));
  assert.deepEqual(dispatchVariants, [[], ['--new-task']]);
  const taskFirstVariants = plan.commands
    .filter(command => command.paths.includes('tests/test-task-first-isolated.js'))
    .map(command => command.args.slice(1));
  assert.deepEqual(taskFirstVariants, [[], ['--no-token']]);
});


test('desktop Rust paths are initialized after runner allocation', () => {
  const workflow = read('.github/workflows/desktop-release.yml');
  for (const job of ['build', 'standalone']) {
    const start = workflow.indexOf('  ' + job + ':\n');
    assert.ok(start >= 0);
    const remainder = workflow.slice(start);
    const nextJob = remainder.slice(1).search(/^  [a-zA-Z][\w-]*:\s*$/m);
    const block = nextJob < 0 ? remainder : remainder.slice(0, nextJob + 1);
    const steps = block.indexOf('    steps:');
    assert.ok(steps >= 0);
    assert.doesNotMatch(block.slice(0, steps), /\$\{\{\s*runner\./,
      'runner context is unavailable in job-level env; GitHub rejects the whole workflow');
    assert.match(block.slice(steps), /MULTICC_RUST_PREBUILT_DIR=\$RUNNER_TEMP\/multicc-rust-prebuilt/);
    assert.match(block.slice(steps), /CARGO_TARGET_DIR=\$RUNNER_TEMP\/multicc-rust-target/);
  }
});

test('release publishing extracts notes from the tagged changelog without a language gate', () => {
  const workflow = read('.github/workflows/desktop-release.yml');
  assert.doesNotMatch(workflow, /--generate-notes/);
  assert.match(workflow, /--bin release-notes -- "\$GITHUB_REF_NAME" CHANGELOG\.md/);
  assert.match(workflow, /gh release create[^\n]+--notes-file "\$RUNNER_TEMP\/release-notes\.md"/);
  assert.match(workflow, /gh release edit[^\n]+--notes-file "\$RUNNER_TEMP\/release-notes\.md"/);
  assert.match(read('.github/workflows/core-tests.yml'), /--bin release-notes --/);
  assert.doesNotMatch(read('.github/workflows/ci.yml'), /publication-policy|ci-commits/);
});

test('CI and release workflows guard against runaway hangs and duplicate Cargo rebuilds', () => {
  const rustKernels = read('.github/workflows/rust-kernels.yml');
  assert.match(rustKernels, /parity:\s+timeout-minutes:\s+\d+/);
  assert.match(rustKernels, /node-free-runtime:\s+runs-on:\s+ubuntu-latest\s+timeout-minutes:\s+\d+/);
  assert.match(rustKernels, /测试 Rust 前门\s+timeout-minutes:\s+\d+/);
  assert.match(rustKernels, /构建并强制执行原生差分测试\s+timeout-minutes:\s+\d+/);
  assert.match(rustKernels, /Swatinem\/rust-cache@v2/);
  assert.match(rustKernels, /CARGO_TARGET_DIR:\s+\$\{\{\s*github\.workspace\s*\}\}\/native\/target/);
  assert.doesNotMatch(rustKernels, /CARGO_TARGET_DIR:\s+\$\{\{\s*runner\.temp\s*\}\}\/multicc-rust-target/,
    'rust-kernels parity must share native/target instead of compiling twice in runner.temp');

  const coreTests = read('.github/workflows/core-tests.yml');
  assert.match(coreTests, /Swatinem\/rust-cache@v2/);
  assert.match(coreTests, /CARGO_TARGET_DIR:\s+\$\{\{\s*github\.workspace\s*\}\}\/native\/target/);

  const ci = read('.github/workflows/ci.yml');
  assert.match(ci, /Swatinem\/rust-cache@v2/);

  const desktop = read('.github/workflows/desktop-release.yml');
  assert.match(desktop, /artifact_id:\s+macos-arm64/);
  assert.match(desktop, /artifact_id:\s+macos-x64/);
  assert.match(desktop, /Swatinem\/rust-cache@v2/);
  assert.match(desktop, /build:[\s\S]*?timeout-minutes:\s+\d+/);
  assert.match(desktop, /service:[\s\S]*?timeout-minutes:\s+\d+/);
  assert.match(desktop, /standalone:[\s\S]*?timeout-minutes:\s+\d+/);
  assert.match(desktop, /release:[\s\S]*?timeout-minutes:\s+\d+/);

  const release = read('.github/workflows/release.yml');
  assert.match(release, /publish-apk:[\s\S]*?actions:\s+read/);
  assert.match(release, /gh run list --workflow desktop-release\.yml/);
});
