#!/usr/bin/env node
'use strict';

const fs = require('fs');
const path = require('path');
const { execFileSync } = require('child_process');

const DEFAULT_MAX_LINES = 3000;
const ABSOLUTE_EXCEPTION_MAX_LINES = 5000;
const DEFAULT_MAX_BYTES = 240000;
const SOURCE_EXTENSIONS = new Set([
  '.js', '.mjs', '.cjs', '.ts', '.tsx', '.dart', '.java', '.kt',
  '.swift', '.py', '.sh', '.html', '.css',
]);

// Temporary migration debt is deliberately explicit and ratcheted. The
// ceiling must be reduced in the same commit whenever a split makes the file
// smaller. These entries are not permanent exceptions to the 3k target.
//
// server.js returned to the default 3k limit in the typed continuation/wait
// migration. Keep this map for explicit, reviewed debt only; ordinary feature
// work must satisfy the default budget.
const MIGRATION_DEBT = Object.freeze({
  // app/lib/providers/chat_provider.dart 又退休了（第二次）。上一次是 2963 行；
  // 2026-10-01 语音听写原始转写透传（67022e75，sendMessage 增加 voiceRaw 参数，
  // +6 行其中 5 行是 dartdoc）把它从 2999 抬过 3000 又没回来登记，v2.2.3 tag 的
  // CI 因此红过一次，遂按实测高水位登记到 3004/121606。2026-10-08 Claude 用量
  // 拉取队列那一轮：refreshClaudeUsage 的「24h 内不重问」闸门随服务端改成「读缓存
  // 不抓取」而整块删掉（plain 调用只是读服务端按账号的缓存，抓取只发生在用户的
  // ⟳ 与任务边界），实测降到 2999/121559（<= 3000），于是这条登记按闸的要求退休
  // —— 别再把它加回来。该拆的仍是那笔 ~200 行的 vendor-quota 集群。
  // 2026-10-05 补登记：turn-engine.js 从 0f276ebc（2026-09-22，session
  // multicc-claude-chat-06）起就在 3000 以上，一直没登记 —— 40 多个提交里它都在
  // 3012~3021 之间，这道闸因此在 main 上一直是红的（flow 级，不挡发布，所以没人被
  // 拦住）。本次 SDK 控制通道那一轮把 error_during_execution 的 startup_failure_reason
  // 接进来时顺手压掉 9 行（3021 → 3012），按实测高水位登记到这一格。
  // 2026-10-11 将消息前置准备移到后台队列后降至 2990 行，已移除该例外。
  // server.js 曾在 typed continuation/wait 迁移后回到默认 3k 以内（见上方注释）；
  // 2026-10-09 实测又越线到 3013/154980。v2.4.1 之后的增量来自官方账号/额度与
  // 主机电源那一族（revoked 别名 park、claude usage 队列接线、host-battery 路由）。
  // 按棘轮规则登记实测高水位；下一次动 server.js 该拆的仍是账号/额度路由那一族，
  // 落回 <= 3000 就删条目。2026-10-10 接 /api JSON gzip（src/http/json-compression.js）时
  // 同行挂载、压注释抵偿字节，实测 3012/154975，按棘轮下调。
  // 2026-10-11 统一消息准备入口后，字节上限继续降至 154948。
  // 会话医生（src/doctor/host.js）同行挂载，压缩迁移注释抵偿，实测 3009/154893。
  // 2026-10-14 事件层（src/events/host.js）同行挂载并压缩 setTaskState 注释，实测 3005/154883；事件信封接 loadChatHistory 并压缩 bridge 注释后 3004/154820；触发器「新建会话」接 createChatTask 并压缩心跳注释后 3002/154715。
  // 供应商余量同步接线后清除旧说明，server.js 已回到默认预算，移除迁移例外。
  // 消息准备移到入队后的统一入口，turn-engine.js 已降回 3000 行以内。
// app/lib/screens/main_shell.dart was registered here (ceiling 3167/122298) after
  // it crossed 3000 in 039c6e43 (跨目录控制台). 2026-09-27 删掉整块任务板 UI（老首页、
  // 目录详情浮层、任务板标签页与其级联的渲染类）后降到 699 行，已回到默认 3k 目标
  // 以内，于是这条登记按闸的要求退休 —— 别再把它加回来。
  // public/air.js 曾在 0f276ebc（session multicc-claude-chat-06，2026-09-22T09:20）越过
  // 3000（3000 -> 3044）且没回来登记，这道闸因此在 main 上红过一阵 —— 那之后每一格增量
  // 都按实测高水位登记一回，一路抬到 3108/170451；登记的注释末尾一直写着「下一次动目录页
  // 或定时中心，该拆的仍是 renderSchedules / renderDirectoryOverview」。
  // 2026-09-29 定时任务「脚本任务」这一轮兑现了前半句：renderSchedules 那一族（列表 +
  // 唯一那张表单 + 运行/暂停/重绑/删除四个动作，共 206 行）整块搬进
  // public/air-schedule-center.js，air.js 只留一次 bind()，落到 2903/160035 —— 回到默认
  // 3k 目标以内，于是这条登记按闸的要求退休，别再把它加回来。该拆的还剩页内那份目录
  // 渲染（renderDirectoryOverview）。
  // turn-engine.js returned below 3000 while fixing native UUID preparation.
  // public/manage.js crossed 3000 in b4427cf before the budget gate caught it;
  // paid back down to 2632 by splitting the aux-history UI (modal/panel/ws,
  // plus handleAuxHealth and the synchronous auxConnect init) into
  // public/manage-aux-history.js — no manage.js debt entry remains.
  // Crossed 3000 in the chat-view unification M2 (three new task-mode script
  // tags + the task-mode stylesheet link) after sitting at 2999 for ages. Paid
  // back down to 3000 in M4 when the detail-modal retirement freed enough
  // lines — no chat.html debt entry remains.
  // app/lib/providers/chat_provider.dart sat at exactly 3000/3000 lines for a
  // long time, so any addition at all turned this gate red. The limit-bar
  // structural review (限流条匹配逻辑全链路复查) is what crossed it: the app's
  // provider-quota slots were brought to parity with the web module's
  // (keep-last-known-good on a failed balance query, late ark/kimi responses
  // dropped instead of repainting the previous account, both vendor slots reset
  // on a provider switch) and the in-flight guards were keyed on the provider
  // identity instead of a bare boolean — a bare flag suppressed the *new*
  // provider's query when a switch landed mid-flight, which left the bar blank
  // after the switch had already wiped it. That is ~48 lines, mostly the
  // comments recording those invariants. The next split here should be the
  // vendor-quota cluster (the ark/kimi/qoder fetchers, their in-flight/backoff
  // state and their *QuotaView getters) into its own collaborator — that is one
  // cohesive ~200-line unit, and dropping back to <= 3000 retires this entry.
  // The Jev routing note moved the admission-progress helpers out to
  // app/lib/providers/admission_notes.dart, ratcheting this down to 3032.
  // 通知文案归一（tests/test-notification-copy.js）把 notify 分支里那张
  // 字母→outcome 的 switch 换成了对 session_status_helpers 的一行调用，
  // 于是同提交把天花板压到实测高水位 3017/121688。
  // 2026-09-24 Codex 车道改名：重连抑制的判定要同时认旧名与新名（"Codex" /
  // "Codex Exp" / "Codex Exec"），那 3 行注释解释了为什么不能只认一种拼法，
  // 按实测高水位抬到 3020/121909。
  // 2026-09-25 数字口径统一（shared/format.js ↔ utils/format.dart）：本文件的
  // `_fmtDuration` 换成对 format.dart 的调用，短了 8 行，按棘轮规则把天花板
  // 压回实测高水位 3012/121741（缩小同样是违约，不能只往下不改这里）。
  // 2026-09-26 车道扶正：连接提示里的线路名改从 cli_display 的 cliDisplayName 取
  // （旧写法把「Claude Exp」这种内部名当产品名发给用户），行数不变、字节 +14，
  // 按实测登记到 3012/121755。这一格仍是那笔 ~200 行的 vendor-quota 集群该还的债。
  // 2026-09-27 FIFO 暂存消息可改正文：queueAction 增加 text 透传（编辑用）。
  // 一行签名 + 一行转发，按实测高水位抬到 3014/121791。
  // 2026-09-29 服务端 auto-commit 重构删掉了每轮勾选框的全部状态
  // （_turnAutoCommit/_turnAutoCommitTouched/_autoCommittedTurns 等 ~50 行），
  // 实测降回 2963（<= 3000），这条登记按闸的要求退休 —— 别再把它加回来。
  // 该拆的仍是那笔 ~200 行的 vendor-quota 集群。
  // 2026-11-23 退休后又越线（第三次）：agy 多账号额度条新增 agyQuotaView getter、
  // _agyQuota/_agyLoading/_agyInFlight/_agyDisposed/_agyErrorAt 状态与四处
  // refreshAgyQuota 接线（d47d18b8），实测 3032 行 / 122979 字节，按棘轮重新登记。
  // agy 这一格现在也归那笔 vendor-quota 集群，拆出去落回 <= 3000 就删掉这条。
  // 2026-12-02 第四次越线：AGY 额度取数带上会话 accountId（6c56a4ba3，修跨账号误取），
  // 实测 3094 行 / 125089 字节，按棘轮重新登记；拆分条件不变（vendor-quota 集群）。
  // 2026-12-08 聊天重连/FIFO 补画气泡修复把文件抬到 3167，第五次越线。这次没有再抬
  // 天花板，而是把整个 staged-send 顶层集群（_isRecoverableCodexReconnectErrorText、
  // StagedUserSend/StagedResolution/StagedVerdict、resolveStagedQueueEvent、
  // userBubbleInsertIndex、applyActionSchedule、StagedSendTracker，共 284 行）搬进
  // part 'chat_provider_staged_send.dart'（与 chat_provider_history/quota_sync 同一
  // 库，符号与私有访问不变），实测降到 2883 行 —— 这条登记按闸的要求退休，别再把它
  // 加回来。该拆的仍是那笔 ~200 行的 vendor-quota 集群（ark/kimi/qoder/agy 取数器、
  // in-flight/backoff 状态与各 *QuotaView getter）。
  // public/chat.js 越过 3000：2026-09-27 产出链接优化（fixupLocalFileLinks +
  // stripServerOrigin：agent 输出的本地文件链接改走 /api/download，不再 404）和
  // FIFO 暂存消息双击改正文（createEditHandler + configure 的 onEdit）各加了十几行。
  // 高水位按实测登记 3022/153645；下一次动 chat.js 该拆的是它那 3000 行渲染/事件
  // 编排，而不是继续抬天花板。
  // 2026-09-28 前后它自己降回 2993（<= 3000），这条登记按闸的要求退休 —— 别再把它
  // 加回来。该拆的仍是渲染/事件编排。
  // 2026-11-01 远程输入重构：RFB/H.264 的键、指针、拖动、悬停、HTTP 指针，加上新增的
  // 按住修饰键逻辑，拆到了 MultiCCAgentRemoteInput.swift；实测 2860 行（<= 3000），
  // 这条登记按闸的要求退休 —— 别再把它加回来。
  // server.js 在「移除迁移例外」之后又被官方账号/额度与主机电源那一族抬过 3k，
  // 2026-10-22 起按棘轮登记，高水位 3036。2026-11-07 任务状态存储合一：内联的
  // getTaskState/setTaskState 删掉，改为构造 src/routes/task-state-store.js 并转调，
  // 实测 2979（<= 3000），这条登记按闸的要求退休 —— 别再把它加回来。下一次动
  // server.js 该拆的仍是账号/额度路由那一族。
  // public/run-config.js 停在 2997 行，opencode「刷新模型」按钮（模型标题行 +
  // 强制刷新回调，见 routes/opencode-models.js 的 ?refresh=1）把它抬过 3k，实测
  // 3032/153881。登记实测高水位；下一次动它该拆的是模型字段那一族 —— 模型下拉 +
  // 搜索框 + 自定义输入 + 状态行 + 刷新按钮整块搬进独立模块，run-config 只留挂载，
  // 落回 <= 3000 就删掉这条。
  // 2026-11-03 把「刷新模型」从 opencode 推广到全部动态目录 CLI（花名册在
  // chat-ai-config 的 REFRESHABLE_MODEL_CLIS；点击按 cli 分发、回填 Codex 账号
  // 目录），实测 3044/155465，按棘轮上调。下一次动它该拆的仍是模型字段那一族。
  // 2026-11-03 借道线路实时模型：选中自定义 provider 时后台拉 /models 再重建，
  // 实测 3066/156696，按棘轮上调；模型字段那一族的拆分条件不变。
  // 2026-11-03 OpenCode Go 线路 id 迁移：「刷新模型」后按 chat-ai-config 的
  // 别名规则对齐线路与模型前缀，并重画线路下拉，实测 3092/158373，按棘轮上调。
  // 2026-11-03 多电脑：新任务选了远程电脑时 open() 可注入走机器代理的请求函数，
  // 让 /api/providers 目录落在目标电脑；行数不变（3092），字节 158655，按棘轮上调。
  // 2026-11-04 预设改跨端：打开面板 merge 服务端、保存/删除后 PUT 完整表（含
  // 迟到响应的 seq 防护），实测 3117/159815，按棘轮上调；模型字段那一族的
  // 拆分条件不变。
  // 2026-11-04 自动线路池接入全部厂商原生线路（Command Code / WorkBuddy /
  // Qoder / Gemini / Pi / DSH / Grok），池选择器与车道判定随之扩展，实测
  // 3223/164653，按棘轮上调；模型字段那一族的拆分条件不变。
  // 2026-11-06 胶囊预设名根修：保存时记录预设出处（presetId），并给旧预设
  // （无 cli）与「池子是预设删过一条」的老数据补比对，实测 3289/167590，
  // 按棘轮上调；模型字段那一族的拆分条件不变。
  // 2026-11-09 Auto Provider attempt budget is the pool size: the panel no
  // longer offers 2/3/4 and the wire value is always the enabled line count.
  // Compressing that comment left 3289 lines / 167457 bytes, so the byte
  // ceiling ratchets down (the line count is unchanged at the high-water).
  // 2026-11-09 The picker needs the session's computed default model (and the
  // lane it belongs to) so the highlighted choice is the one the host will
  // spawn; the modelState payload grew by 5 lines. Measured 3294/167790, so
  // both ceilings ratchet up. The model-field extraction target is unchanged.
  // 2026-11-09 添加线路改为显式加载和分组更新：3293 行 / 168109 字节。
  // 复用托管/原生目录组合减少重复分支；保留 3k 拆分目标。
  // 2026-11-09 Stable model/pool controls and request ownership moved to run-config-controls.js.
  // Measured 3178 lines / 162291 bytes; remaining model status/refresh orchestration stays here.
  // 2026-11-10 The retired `claude-exp` lane id folded into `claude`, so the
  // lane comments shrank; measured 3178 lines / 162224 bytes.
  // 2026-11-10 Fold picker aliases and remove unreachable purpose warnings;
  // measured 3171 lines / 161873 bytes.
  // 2026-11-10 线路可用性归入已有模型目录模块；实测 3171 行 / 161847 字节。
  // 2026-11-12 预设里的悬空供应商：保存拒绝、下拉标记、套用提示列出全部失效
  // 线路，共用一个 missingProviderLines 纯函数，另加打开面板时的目录预热；
  // 实测 3323 行 / 168986 字节，按棘轮上调；模型字段那一族的拆分条件不变。
  // 同日套用预设改为跳过失效线路、只套用有效线路（全失效才拦），实测 3322 行 /
  // 169362 字节：行数回落一行、字节因跳过逻辑多 376，按实测重登记。
  // Reconcile the existing main-branch blob without editing the frontend;
  // these exact limits preserve the ratchet for subsequent changes.
  // 2026-11-19 The sub-agent global row split into two family rows (Claude
  // Code / Codex) and the lane switch now announces inherited-route changes;
  // measured 3377 lines / 172087 bytes, ratchet up. The model-field
  // extraction target is unchanged.
  // 2026-11-21 Move subagent sync summaries to run-config-controls.js.
  // Merge with the latest main further reduced this to 3332 lines / 169269 bytes.
  // 2026-11-23 Move account selector (Command Code / OpenCode / Antigravity) to
  // run-config-controls.js; measured 3090 lines / 155175 bytes, ratchet down.
  // 2026-12-02 v2.26.7 gate: the account-aware intelligence catalog (live tier
  // options per account, rejected-thinking retry) landed on main through
  // public/run-config.js; measured 3184 lines / 161986 bytes, ratchet up.
  // 2026-12-02 main 9178ded62: smart routing added the evaluator, recheck
  // interval and rule status. Register the existing blob at 3245 / 165351.
  // The JEV connection panel now lives in run-config-controls.js.
  // 2026-12-04 Smart routing UI controls & model catalog sync extracted to
  // run-config-controls.js; public/run-config.js returned under 3000 lines,
  // retiring its migration debt entry.
  // 2026-11-10「后台工作属于本回合」：投递进持有中的回合需要三处接线
  // （构造 heldTurnInjection、tryInjectHeldTurn、heldTurnInjectable/heldForBackground
  // 端口），server.js 因此从 2999 抬到 3013/159953，按棘轮登记实测高水位。
  // 同一天删掉 `claude -p` 聊天车道：会话创建的退役 id 归一化收进同一行、
  // 可用性循环压成一行旧 schema 注释也压缩，实测降到 3008/159885。
  // 2026-11-10 Batch 2: the RustTurnProgress owner keeps the four turn-progress
  // readers (heartbeat, timing, timeline, probes) behind one construction; the
  // engine deps are wired here, measured 3023 lines / 160674 bytes.
  // 2026-11-10 held-turn redesign: claude availability reads the bundled engine
  // binary (M1) and the native load-time identity normalisation owns one boot
  // save (M4), measured 3037 lines / 161434 bytes.
  // 2026-11-10 unattended mode replaces Goal mode: the supervisor is composed in
  // src/unattended/runtime.js, so server.js only adds one require plus the
  // late-bound ports; measured 3040 lines / 162307 bytes (the line count is
  // unchanged; the scheduler read-only `hasQueuedDeliveries` port name is longer
  // than the removed FIFO-evidence projection, so the byte ceiling ratchets up).
  // Same day, wall-clock deadlines replace the round budget: the unattended host
  // owns one timer per active session, so server.js also registers its shutdown
  // hook on the last line; measured 3040 lines / 162369 bytes.
  // 2026-11-10 历史宿主运行时归 Rust：运行时不再使用 saveBestEffort /
  // trackPendingMemoryDistill，server.js 的注入表少两行，实测高水位降到
  // 3038 行 / 162261 字节，按棘轮下调。
  // Provider 出口选择：Claude/Codex 两条协议代理共用一个出口解析器（+4 行），
  // 实测 3042/162591；本批改接异步历史确认并压缩兼容门面后降到 3040/162535。
  // 2026-11-10 无人值守轮次结束统一入口：server.js 多接 getTaskState/
  // getSchedulerStatus/listSessionIds 三个事实端口，并在启动收尾补一次
  // reconcileStartup（重启遗留的已结算轮次只回放一次），实测高水位
  // 3045/163172，按棘轮登记。协调审查后启动回放按会话隔离并汇总失败数
  // （+8 行日志与端口读取），实测 3053/163405；第二轮把监督器的注入接到
  // session delivery（deliverInjection）并接上排队撤回端口（+4 行），
  // 实测 3057/163703。
  // 2026-11-11 删除同步历史追加入口后，server.js
  // 少 3 行，实测 3054/163495，按棘轮下调。
  // 2026-11-11 历史变更串行化：转写入口的 annotateChatTurn 改成 async/await
  // （排队后的决定必须 await 才拿得到），行数不变、字节 +33，实测 3054/163528。
  // 同批次上下文轮换与删除：会话销毁改走 chatHistoryRuntime.removeSession，
  // 任务板裁剪/删除、包导入与 fork 全改成 await 队列写，profile 不再需要
  // getChatHistoryService，实测 3057/164007，按棘轮登记实测高水位。
  // 删除拒绝不丢写入（延迟取消）：createSessionRecord 成功与 __aux__ 初始化都要
  // 通知 Rust 清墓碑（registerSession），server.js 多一个包装函数和一行启动
  // 注册，实测 3068/164926，按棘轮登记实测高水位。
  // 结构化删除结论接进任务删除：canDeleteHistory 改为 Rust deletionVerdict，
  // 实测 3068/164925（名字短一字节），棘轮双向跟到实测值。
  // 2026-11-11 GET /api/providers/limit-history 迁到 Rust 前门：server.js 删掉
  // 该路由的 require 与挂载两行，实测回落到 3066/164657，按棘轮下调。
  // 2026-11-11 无人值守故障退避：server.js 注入惰性 getRetryNotBefore 端口
  // （从 Auto 候选/限流缓存读最早的解禁时刻），实测 3073/165078，按棘轮登记。
  // 同日 GET /api/claude/models 迁到 Rust 前门：挂载那一行改成说明注释（行数不变），
  // rebase 后 split(/\n/).length 量到 3073 行 / 165036 字节，按实测双向贴住。
  // 2026-11-11 GET/HEAD/OPTIONS /api/token-usage/global 迁到 Rust 前门：server.js
  // 删掉 src/token-global 的 require 与该路由读取端口的接线两行，实测
  // 3071/164919，按棘轮双向调到实测值。
  // 2026-11-11 模型目录八条路由迁到 Rust 前门：server.js 的五个 mount* 接线换成
  // 宿主端口挂载，实测 3066/164092，按棘轮双向调到实测值。
  // 2026-11-11 agent-resources 六条路由迁到 Rust 前门：六次 mountRoutes 接线换成
  // 一个宿主端口挂载（多一行 require 拆分），实测 3067/164212。
  // 2026-11-11 secrets-vault 五条路由迁到 Rust 前门：secretsVault.mount(app) 换成
  // 宿主端口挂载（多一行 require），实测 3068/164328，按棘轮双向调到实测值。
  // 2026-11-11 token-usage/by-role 迁到 Rust 前门：tokenUsageRuntime.mountRoutes(app)
  // 换成宿主端口挂载并多一行 require，实测 3069/164521，按棘轮双向调到实测值。
  // 2026-11-11 /api/files 与 /api/upload 迁到 Rust 前门：mountFileTransferRoutes
  // 换成宿主端口挂载并删掉聊天上传接线，实测 3067/164505，按棘轮双向调到实测值。
  // 2026-11-11 终端轮次账本三条路由迁到 Rust 前门：turnLedgerRuntime.mountRoutes
  // 换成宿主端口挂载并多一行 require，实测 3068/164719，按棘轮双向调到实测值。
  // System and scan routes moved to the front door: 3065/164601.
  // 2026-11-12 provider 的 16 条路由迁到 Rust 前门：server.js 删掉
  // mountCatalogRoutes 那一行、说明并进模型目录注释，实测回落到
  // 3064/164534，按棘轮双向调到实测值。
  // 2026-11-12 测速、routing-test 与 GET /api/v1/providers 迁到 Rust 前门：
  // 删掉三条接线与仅测速使用的依赖，实测回落到 3053/164164，按棘轮双向调到
  // 实测值。该拆的仍是账号/额度路由那一族；落回 <= 3000 就删掉这条。
  // 额度存储接线后按实测继续收紧到 3042/163616。
  // 2026-11-14 只读历史读口从 loadChatHistory 换成零拷贝 viewChatHistory：
  // 删掉 gateway-host 未使用的端口（-1 行），三处 mount 各加一行、share 同一行
  // 内追加，codex usage 宿主换口并加两行注释，实测 3046/163862，按棘轮双向
  // 调到实测值。
  // 2026-11-15 events & triggers 簇 15 条公开路由迁到 Rust 前门：三个路由模块
  // 的 mount 换成 events 宿主端口那一段（七行说明 + 九行 handler 依赖），
  // server.js 实测 3056/163271，按棘轮双向调到实测值。该拆的仍是账号/额度
  // 路由那一族。
  // 2026-11-15 docs/memory/memo/notes 簇 16 条公开路由迁到 Rust 前门：四个
  // 路由模块的 mount 换成 docs-memory 宿主端口那一段（三行说明 + 六行依赖），
  // server.js 实测 3055/163406，按棘轮双向调到实测值。该拆的仍是账号/额度
  // 路由那一族。
  // 2026-11-15 directory + ui-layout 簇 13 条公开路由迁到 Rust 前门：目录 REST 的
  // mount 换成 directory 宿主端口一行（说明块同长），默认工作区改走
  // host.registerDefaultDirectory，server.js 行数不变，实测 3055/163434，按棘轮
  // 双向调到实测值。该拆的仍是账号/额度路由那一族。
  // 2026-11-15 任务面 16 条公开路由迁到 Rust 前门：任务板 routePorts 的九个
  // mount 与 search/task-graph/task-goal/attribution 的接线换成 task-routes
  // 宿主端口那一段（三行说明 + 六行依赖），少的 mount 被新的依赖表吃掉，
  // server.js 实测 3062/163894，按棘轮双向调到实测值。该拆的仍是账号/额度
  // 路由那一族。
  // 2026-11-15 推送簇 18 条公开路由迁到 Rust 前门：四个推送路由模块的 mount
  // 换成 push 宿主端口那一段（两行说明 + 三行依赖），server.js 实测
  // 3065/164136，按棘轮双向调到实测值。该拆的仍是账号/额度路由那一族。
  // 2026-11-15 会话管理簇 18 条公开路由（memory/bundle/lifecycle/create/meta/
  // profile）迁到 Rust 前门：六个路由模块仍注册，但只挂在 session-routes 宿主
  // 端口的捕获应用上，公开面只剩 host.mountRoute 一行；两个 zip 二进制传输
  // （bundle.zip/import-zip）留在 Node。server.js 实测 3080/165177，按棘轮
  // 双向调到实测值。该拆的仍是账号/额度路由那一族。
  // 2026-11-15 自动 OPTIONS 多模块并集那一轮复测：上一条登记没算上收尾的
  // `sessionBundleRuntime.mountBinaryRoutes(app)` 与两行注释，实测已是
  // 3083/165384，按棘轮双向调到实测值。该拆的仍是账号/额度路由那一族。
  // 2026-11-15 账号与登录簇 34 条公开路由（claude/codex 账号、zcode、kimi、
  // CLI key 账号、claude/codex OAuth、commandcode）迁到 Rust 前门：八个路由
  // 模块仍注册，但只挂在 account-routes 宿主端口的捕获应用上，公开面只剩
  // host.mountRoute 一行加两条阻塞式 login 转发（各一行）；多出来的行是
  // 宿主端口的依赖表。server.js 实测 3087/165857，按棘轮双向调到实测值。
  // 2026-11-15 分享与电脑簇 21 条公开路由（machines 十条、share 九条、
  // workspaces 两条）迁到 Rust 前门：machines.mount 换成只留 raw/SSE 代理的
  // mountProxy，share/workspaces 两个模块改为挂在 share-machines 宿主端口的
  // 捕获应用上；公开面只剩 host.mountRoute 一行加宿主端口依赖表（share 的
  // 分页/页面写入器、workspaces 的记录与懒取运行时）。server.js 实测
  // 3096/166304，按棘轮双向调到实测值。该拆的仍是账号/额度路由那一族。
  // 2026-11-15 宿主与系统操作簇 40 条公开路由迁到 Rust 前门：十个路由模块的
  // mount 换成 host-ops 宿主端口那一段（两行说明 + 七行依赖），重启/自更新/
  // host-write 的依赖对象改成具名常量，server.js 实测 3105/166686，按棘轮
  // 双向调到实测值。该拆的仍是账号/额度路由那一族。
  // 2026-11-15 编排与无人值守簇 23 条公开路由（aux/goal 十条、aux-runs 两条、
  // unattended 两条、orchestration 九条）迁到 Rust 前门：四个路由模块改为挂在
  // orchestration 宿主端口的捕获应用上，orchestration 保留的七条（wait 注入器
  // 与 detached 集）仍挂真实 app；公开面新增 createOrchestrationHost 一行与
  // mountHostRoutes/mountRoutes/mountRoute 三行，server.js 实测 3111/167256，
  // 按棘轮双向调到实测值。该拆的仍是账号/额度路由那一族。
  // 2026-11-15 发布资产 / iOS OTA / 聊天历史那 10 条公开路由迁进 Rust 前门
  // （native/gateway/src/app/release_history_routes.rs）：server.js 这边删掉
  // chatHistoryRuntime.mountRoutes 与 mountSystemRoutes 两处旧挂载，换成
  // release-history 宿主端口的顶部 require + 同行挂载。按本条既定做法先压注释
  // 抵偿，行数已压回 3111（ceiling 不动），字节按实测高水位登记 167411。
  // 2026-11-16 服务核心四条路由（/healthz /readyz /metrics、/api/repo-operations/:id）
  // 迁进 Rust 前门（native/gateway/src/app/server_core.rs）：删掉 createHealthHandlers
  // 与两条内联 app.get，换成 server-core 宿主端口挂载。实测降到 3100 行 / 166791 字节，
  // 行数与字节双降，按棘轮下调。
  // 2026-11-18 两笔未登记的接线挪进门面：gateway 重拉 Node 的 addon 刷新
  // （6bdb0d95，+5 行未登记）收进 src/gateway-child.js 的 applySourceAddonEnv；
  // 首页持久化告警（f2246422，+8 行未登记）收进 src/workspace/air-storage-notice.js，
  // server.js 只剩 require 与两行挂载。实测 3092 行 / 166542 字节，按棘轮下调。
  // 2026-11-19 静态资源簇清零：mountApkDownload 与 staticAssetsRuntime.mountRoutes
  // 两处挂载删除（public/ 静态、版本化 HTML、/multicc.apk 全进前门 static_web_root /
  // release_history_routes，见 docs/gateway.md §61）。实测 3087 行 / 166235 字节，
  // 行数与字节双降，按棘轮下调。
  // 2026-11-19 artifacts 双根退休：artifacts.mount(app) 删除（/artifacts 两棵根
  // 全进前门 artifacts.rs，见 docs/gateway.md §62），只剩 require 与启动清理。
  // 实测 3086 行 / 166200 字节，行数与字节双降，按棘轮下调。
  // 会话问答整块搬迁后，接线实测 3082 行 / 166127 字节。
  // 2026-11-21 远控 Node 层删除：require、remoteScreenRfb 与 remoteScreen.mount(app)
  // 三处一并移除（路由由 Rust 前门独占），实测 3081 行 / 166013 字节（行数按
  // split('\n') 计，比 wc -l 多一行尾换行），双降后按棘轮下调。
  // 2026-11-22 会话仓储/创建/登录终端/投递四个 Node 模块退役为 Rust 端口后字节
  // 高水位抬到 165773；2026-11-23 把两段说明各压回一行抵偿，实测 3076 行 /
  // 165636 字节，行数与字节双降，按棘轮下调。
  // 会话分享页归前门后删除 HTML 宿主接线。
  // 2026-11-26 网络策略接入 Rust facade，合并重复 runtime 导入后双降。
  // 会话 ID 分配归入 Rust 后，server.js 已回到默认 3000 行预算。
  'public/run-config.js': Object.freeze({
    ceiling: 3017,
    byteCeiling: 155465,
    target: 3000,
    reason: 'agy account route helper additions pushed public/run-config.js past 3000; split model/account section back under 3000',
  }),
  'tests/test-chat-event-controller.js': Object.freeze({
    ceiling: 3206,
    byteCeiling: 152212,
    target: 3000,
    reason: 'turn-lifecycle regression tests pushed tests/test-chat-event-controller.js past 3000; split new lifecycle tests into a separate test file',
  }),
});

// Reviewed third-party/generated assets are not first-party maintainability
// units. Keep this whitelist exact; directories must never be broadly ignored.
const REVIEWED_EXEMPTIONS = Object.freeze({
  'public/qrcode.min.js': Object.freeze({
    maxLines: ABSOLUTE_EXCEPTION_MAX_LINES,
    maxBytes: DEFAULT_MAX_BYTES,
    reason: 'vendored minified QR encoder',
  }),
  // 终端页（public/index.html）原先四支 xterm 资源全走 cdn.jsdelivr.net，断网/被墙时
  // 整页打不开，现在按用户要求全部收进 public/vendor/。xterm.js 是 npm 包里唯一一份
  // 浏览器构建，上游没有 min 版：2 行 283404 字节，超的不是手写量而是体积，故按
  // qrcode.min.js 的先例登记成「已复核的第三方资产」。升级 xterm 时同步更新这里的
  // 字节数和 public/vendor/xterm/README.md 里记的 SHA-256。
  'public/vendor/xterm/xterm.js': Object.freeze({
    maxLines: ABSOLUTE_EXCEPTION_MAX_LINES,
    maxBytes: 283404,
    reason: 'vendored third-party UMD build of xterm 5.3.0 (upstream ships no minified file)',
  }),
  // 「🖥 屏幕」流畅模式跑原版 noVNC（RFB over /ws/remote-screen），按 xterm 的先例
  // 从官方 npm tarball 原样收进 public/vendor/。整包 58 个文件里只有 rfb.js 超过
  // 3000 行（3412 行 / 122306 字节，其余都在默认预算内）；指纹与来源记录在
  // public/vendor/novnc/README.md。
  'public/vendor/novnc/core/rfb.js': Object.freeze({
    maxLines: ABSOLUTE_EXCEPTION_MAX_LINES,
    maxBytes: 122306,
    reason: 'vendored third-party ESM build of noVNC 1.7.0 (file-level MPL-2.0, unmodified)',
  }),
  // 生成物，不是手写代码：scripts/generate-i18n.js 把 app/assets/i18n/{zh,en}.json
  // 原样拼成这一份双语词典，键数就是产品的文案条数。Air 补齐英文之后它从 2634 行
  // 长到 4988 行，对话帧（chat.html 的 title/aria-label 与运行期文案）补齐后又到 5156
  // 行，引导卡「未检测到任何 CLI」与 Assistant 空模型目录提示补 8 条键后再到 5174 行，
  // 侧栏 CLI 待更新浮层（airCliUpdate* 17 条键 × 中英）补到 5208 行
  // —— 涨的是数据量，不是复杂度，改它也没有意义（谁都不该手改生成物）。
  // 天花板压在当前高水位上，再涨必须回来改这里。真要瘦身只有一条路：按语言拆成
  // 两个文件（各约 150KB，各自都能落在默认 3000 行以内），那是独立的一次改动。
  // （上一轮把它记成 5172，比生成器实际写出的少 2 行——countLines 数的是 split('\n')
  // 的元素个数，行尾那个换行也算一格，所以对齐数字要用测试自己的量法，别用 wc -l。）
  // 目录首页的 Chat / Terminal 切换补 10 条键（airModeChat/Terminal、
  // airTerminals* 、airNewTerminal*），双语各 10 行 = +20 行；数字按测试自己的
  // countLines 量法对齐。App 页内加载补 3 条键（中英共 6 行）。
  // 0f276ebc（session multicc-claude-chat-06，2026-09-22T09:20）又补 9 条键 × 中英
  // = +18 行，正好越过上一轮压住的 5234/318056 高水位（0e3e10aa 时还严丝合缝地
  // 等于天花板）；同一个提交也是 public/air.js 与 src/chat/turn-engine.js 越线的
  // 那次，一并按当前高水位重新登记。
  // 保险箱入口「属于环境变量，不埋在某一组功能里」这次补 4 条键（中英各 4 行 =
  // +8 行）：secretsVaultEntry / secretsVaultShortHint（侧栏卡片副行与 Air 设置卡
  // 说明共用一句）/ secretsVaultCountHint / airAdminPanelSecrets。按测试自己的
  // countLines 量法（split(/\n/).length）对齐到当前高水位。
  // 原生保险箱面板再补 2 条键 × 中英 = +4 行（secretsSaved / secretsDeleted：保存
  // 与删除各要一句带条目名的回执，否则只能复用没有 {name} 的通用文案）。
  // 「旧 manage 页剩下十格全搬成 Air 原生面板」这一轮又补 296 条键 × 中英 = +592 行
  // （记忆/任务图谱、语音、Goal、全局、推送、桥接、Agent 资源、技能同步、临时上传
  // 各一格的正文文案；桥接那格的二维码/登录流程与图谱两个画布的图例先前是旧模块里
  // 的中文字面量，也一并进了词典）。按测试自己的 countLines 量法对齐到当前高水位。
  // 定时任务执行记录补 5 条键（airScheduleRuns / RunsEmpty / RunsManual /
  // RunsScheduled / RunsHint，中英各 5 行 = +10 行），再抬到 6232/381217。
  // Worktree 生命周期补 12 条键（airWorktree*：拆解、占用、策略、回收与四条回收
  // 回执，中英各 12 行 = +24 行），抬到 6256/382946。
  // 面板搬成原生之后，被复用的旧模块（manage-bridges / task-graph / memory-* ）原先
  // 藏在 iframe 里的中文一下子进了 Air 的扫描面：Air 的 i18n 关卡只认 DOM 文本，旧页
  // 里的字面量以前扫不到、现在扫得到，于是这四个模块也一并入典（键名前缀沿用它们各自
  // 的面板名）。中文值逐字保留，中文渲染与既有断言不受影响。
  // Aux 并发池补 4 条键（airAdminPool / PoolValue / SerialLane / SerialLaneValue，
  // 中英各 4 行 = +8 行），抬到 6264/383378；同时把任务板回填的确认文案去掉「串行」
  // 字样（aux 已经是并发池），纯值文本改写不动行数。
  // 缺 macOS 命令行工具时的「一键安装」补 6 条键（airTaskSettingsInstallDevTools
  // 及其 5 条结果文案，中英各 6 行 = +12 行），抬到 6276/384713。
  // macOS 磁盘权限的「一键打开设置」补 5 条键（airTaskSettingsOpenDiskAccess 及其
  // 4 条结果／路径文案，中英各 5 行 = +10 行），抬到 6286/385832。
  // 关盖运行的免密助手补 10 条键（airGlobalHelper* ：按钮两态、已装／未装、等待、
  // 两条结果、两条失败、一段说明，中英各 10 行 = +20 行），抬到 6306/387580。
  // 合并 main 时两侧各自抬过这一格（本分支 6306，main 因 airWorktreeRecordTotal
  // 一条键抬到 6266，两者从不同基线出发）。冲突解法定式是「以重新生成后的真实数字
  // 为准」，不是取某一侧：下面这组是两侧键全在的 i18n 重新生成后量出来的。
  // 工作区面板原生化再补 51 条键（airAdminPanelWorkspaces* + airWorkspaces*：四张卡的
  // 标题与 eyebrow、概览三行、两个清扫按钮与四条结果、目录行五个计数、孤儿对账七条、
  // 审计三条，中英各 51 行 = +102 行），抬到 6410/393445。旧页那一格的中文本来藏在
  // iframe 里扫不到，搬成原生后每一句都要入典，所以这一笔比寻常一格大。
  // Provider「高级」那四块（官方多账号 / 借道 / ZCode / Kimi 原生连接）从旧页的 iframe
  // 搬成原生后再补 55 条键、删 4 条（renderLegacy 的「在独立页打开」+ 迁移提示 + 那个
  // iframe 的标题）；官方多账号那个模块从旧页搬过来后自己写 DOM 的 60 条文案也归 i18n
    // 管了，净 +111 键，中英各 111 行 = +222 行，抬到 6632/409893。删 Provider 的那句
  // 确认词补上「只删本地副本、不动 CC-Switch」这条边界（旧页删掉之后这是唯一的删除
  // 入口，那条边界不能跟着旧页一起消失）：键数不变、只是变长，字节抬到 410097。
  // CLI 更新浮层给未安装的行加「安装」（4 键）+ 目录拖拽排序 / 目录卡侧拉（3 键），
  // 中英各 7 行 = +14 行，抬到 6646/410852。
  // 插入队列增加“尚未启动”提示，中英各一行。
  // Agent 资源页技能按来源分层（内置/CLI 自带/插件/我的/项目，5 键），中英各 5 行
  // = +10 行，抬到 6658/411500。
  // Auto Provider 候选池预设（套用/保存/删除/最近使用等 9 键），中英各 9 行 = +18 行，
  // 抬到 6676/412600。
  // 技能分层每组加一句来源说明（5 键 Hint），中英各 5 行 = +10 行，抬到 6686/413300。
  // 主/辅 token 徽标 tooltip 注明「含缓存」（改写 2 键，行数不变），字节抬到 413500。
  // Auto Provider 的难度路由（Jev 逐条评估）补 7 条键（中英各 7 行 = +14 行）：路由
  // 开关后缀 / 说明 / 至少两个候选 / 至少两个不同档位 / 档位上限 / 档位 aria / 档位
  // title。只在词典源（app/assets/i18n/*.json）里按键名字母序插入，catalog 同步手补
  // ——没有重跑生成器，免得把 main 上已存在的陈旧漂移（usage* 那几条）带进来。
  // 抬到 6696/414195。
  // 补第 8 条键 autoEditorRoutingKeyMissing（路由已勾但保险箱缺 vercel-api-key 的提示），
  // 中英各 1 行 = +2 行，抬到 6698/414487（这次是重跑生成器后的真实行数，用
  // split(/\n/).length 量的，比 wc -l 多 1）。
  // 难度路由改成「一看就会」的向导（方式单选 / ① 连接 Jev：粘 key、测试、判断不了时
  // / ② 负责列 + 效果预览 / 各类失败的白话解释），净增 44 键（新 47、删 3 条旧提示），
  // 中英各 44 行 = +88 行，重跑生成器后抬到 6786/420551。
  // 按原型重做成紧凑卡片（按顺序|按难度 分段、Jev 状态卡、↑↓✕ 行、添加线路、
  // 更多设置折叠），净增 22 键（新 32、删 10），中英各 +22 行 → 6826/422294。
  // 聊天窗口里的 Jev 判定小字（正在判断 → 判定为某档 · 选用某线路，以及判断不了
  // 时的白话原因），新增 21 键，中英各 +21 行 → 6868/424618。
  // Jev 网关可选（Vercel / OpenRouter / TypeSafe / 自定义）——每家的建 key 步骤和
  // key 前缀各写各的、自定义那栏的地址/模型/格式说明、以及 5 条地址校验白话，
  // 新 21 键、删 2 条旧的 Vercel 专属文案，净增 19 键，中英各 +19 行 → 6906/427403。
  // 搜索范围开关新增 3 键（airSearchScopeFull / airSearchScopeBoard /
  // airSearchScopeLabel），中英各 +3 行；⌘K 提示那行只改文案不加行。两条改动在
  // rebase 时合流（这是同一段登记，两边各改各的注释），按合流后重跑生成器的真实
  // 行数抬到 6912/427748。
  // 任务行的 Worktree 徽标补齐 dirty / ahead / dirty+ahead 三种状态文案；此前
  // air-admin.js 已引用这些 key，但词典缺项会把裸 key 直接渲染出来。中英各 3 行，
  // 按生成器真实高水位抬到 6918/428225。
  // 新 CLI gemini / grok（两条 providerless 车道）各要一句「默认（跟随 X 配置）」，
  // 中英各 2 行 = +4 行，重跑生成器后抬到 6922/428499。
  // 推送/通知文案归一（tests/test-notification-copy.js）：新增 B 的
  // notificationWaitingBackgroundTitle 中英各 1 行，同时删掉 18 个没人引用的
  // 同义 key（waitingInteraction / waitingBackground / apiError / tbRun* /
  // tbClass* / queue*），本笔净减 34 行。天花板按本树重跑生成器后的实测值登记
  // （6899 是 wc -l，这里的量法是 split('\n').length，多一格行尾换行）。
  // 2026-09-24 Codex 车道改名：新增 cliLaneDeprecatedNote（选择器里那句「兜底
  // 线路，计划淘汰」）中英各 1 行 = +2，按本树重跑生成器后的实测值抬到 6902。
  // 格式化归一（public/shared/format.js + app/lib/utils/format.dart）：相对时间
  // 多一档「紧凑秒」——配额条那一条挤着三个窗口段，说 `57s 前` 而不是 `57 秒前`。
  // 新增 secondsAgoCompact 中英各 1 行 = +2，重跑生成器后按
  // split(/\n/).length 量到 6904 行 / 428203 字节（生成器输出与提交版本逐字一致，
  // 没有带进别的漂移）。
  // 2026-09-25 MultiCC 自更新弹窗改成分步进度：七个步骤名 + 「跳过」+ 进度行
  // 共 9 个键，中英各 9 行 = +18，重跑生成器实测 6922 行 / 429053 字节。
  // 同日独立包也能从左下角更新：下载/校验/解压三个步骤名 + 独立包说明共 4 键，
  // 中英各 4 行 = +8，实测 6930 行 / 429730 字节。
  // 新建终端改成先问用哪个 CLI，随后又改成复用 chat 那套配置对话框（自建的选择层
  // 撤掉，只留 airNewTerminalHint 文案 + airTerminalCreateFailed 两条）；那一层还要
  // 按用途换抬头，补 airTaskSettingsHeading/Intro/FootTerminal 三键（中英各 3 行
  // = +6）。按本树重跑生成器实测 6938 行 / 430433 字节。
  // 2026-09-26 会话交接包上界面（public/chat-handoff.js 的导出/导入弹窗 + 分享
  // 卡片里那两个入口按钮）：handoff* 共 27 键，中英各 27 行 = +54，重跑生成器实测
  // 7018 行 / 437112 字节。
  // 同日目录里的终端行加状态点、提示行、「多久没动」与重命名 / 复制 id：airTerminal*
  // 共 13 键，中英各 13 行 = +26，重跑生成器实测 7044 行 / 438951 字节。
  // 同期 CLI 更新面板改按家族列行：内置引擎（Claude Agent SDK）挂在家族行下面说明
  // 「随 MultiCC 一起升级」，新增 airCliUpdateBundled 中英各 1 行 = +2。两支合流后
  // 按本树重跑生成器实测 7046 行 / 439114 字节（438951 + 163 = 两侧各自增量之和）。
  // 同日 App 截图标注（image_annotate_screen.dart）：annot* 共 26 键，中英各 26
  // 行 = +52，合流后重跑生成器实测 7098 行 / 441958 字节。
  // 同日删除 Provider 的引用弹窗与强制删除（airProviderRef* / airProviderInUse* /
  // airProviderForce*）共 19 键，中英各 19 行 = +38，合流后重跑生成器实测 7136 行 / 445045 字节。
  // 2026-09-26 又加键：rebase 三键 + 目录概览五卡（airStatRunning/Waiting/Error、
  // airDirStatClickFilter、airStatusRunning、airAdminActiveDetail）等，重跑生成器实测
  // 7154 行 / 445972 字节。
  // 2026-09-26 产物按目录分类 + 永久保留：docsScope*/docsNoDir/artifactKeepForever*
  // /docsregPermanent*/airDirArtifacts* 共 12 键，中英各 12 行 = +24，重跑生成器实测
  // 7178 行 / 447138 字节。
  // 2026-09-26 再 +1 键（airDirArtifactsStaleServer：「服务端没按目录过滤」那句话，
  // 中英各 1 行 = +2），重跑生成器实测 7180 行 / 447499 字节。
  // 2026-09-26 目录「完成」卡改口径：airStageDone 退场、airStatSucceeded 进场、提示行
  // airDirStatDoneHint 改名 airDirStatSucceededHint（键数不变 = 行数不变，只有键名变长
  // 撑了字节），重跑生成器实测 7180 行 / 447520 字节。
  // 2026-09-26 更新窗口改走 install.sh + 重启后轮询 version 确认：airOpsReloadAnyway
  // /airOpsUpdateConfirming/airOpsUpdateConfirmingBody/airOpsUpdateConfirmTimeout
  // 共 4 键，中英各 4 行 = +8，合流后重跑生成器实测按下方登记值为准。
  // 2026-09-27 运行期防锁 + 自动解锁 13 键（airGlobalKeepAwake* / airGlobalUnlock*），
  // 中英各 13 行 = +26，重跑生成器实测 7216 行 / 450572 字节。
  // 2026-09-27 frpc 改「跳官网下载、不再代装」：删 3 键（airTunnelInstallFrpc /
  // airTunnelDownloading / airTunnelFrpcInstalled）、增 2 键（airTunnelDownloadFrpc /
  // airTunnelRecheckClient），中英各 -1 行；改写的 3 条文案更长，重跑生成器实测
  // 7214 行 / 450751 字节（行数回落，字节涨 179）。
  // 2026-09-27 目录首页加「本目录定时任务」入口：airDirSchedulesOpen / airDirSchedulesTitle
  // / airDirSchedulesEmpty / airDirSchedulesOpenCenter 共 4 键（卡片上的动作与状态
  // 全部复用 airSchedule* 那一批已有键），中英各 4 行 = +8，当时按实测登记成
  // 7256 行 / 453069 字节。同日 rebase 到 main：task-run 子系统整体退场，这一批键
  // 跟着被删（-98 行），合流后重跑生成器实测 7158 行 / 447092 字节 —— 缩小也得回来
  // 改这一格，不然以后回涨 98 行都没人管。
  // 2026-09-27 本分支又带我的 i18n 键（本地文件链接、FIFO 编辑）合流：重跑生成器
  // 实测 7176 行 / 448047 字节，按棘轮登记到这一格。
  // 2026-09-28 自动解锁的钥匙串授权：Air 全局设置加「确认授权」按钮与四条状态文案
  // （airGlobalUnlockAuthorized / airGlobalUnlockAuthorize / airGlobalUnlockWaitAuthorize
  // / airGlobalUnlockNotStored / airGlobalUnlockProbeUnknown 共 5 键），中英各 5 行 = +10，
  // 重跑生成器实测 7176→7192 行（脚本按 split("\n") 计数，比 wc -l 多 1）/ 449575 字节，按棘轮登记到这一格。
  // 2026-09-28 电源设置收成两条开关：删掉免密助手那一行（airGlobalHelper* 10 键）与
  // 运行期防锁那一行（airGlobalKeepAwake* 5 键），以及被开关取代的 airGlobalUnlockTitle /
  // airGlobalUnlockClear；补 airGlobalUnlockToggle / airGlobalUnlockNeedPassword 两键，
  // 并改写关盖运行与自动解锁的说明文字。中英各净 -15 键，重跑生成器实测 7162 行 /
  // 447825 字节，按棘轮登记到这一格（缩小也得回来改，不然以后回涨 30 行都没人管）。
  // 2026-09-28 同一批收尾：钥匙串状态读不出来时不许把开关画成「关」，补 1 键
  // airGlobalUnlockUnreadable（中英各 1 行 = +2），另把 airGlobalUnlockFailed 从
  // 「保存失败」改成中性的「设置失败」（关掉开关走的是 DELETE，说成「保存」是错的；
  // 键数不变），并删掉从没被引用过的 airGlobalUnlockReadFailed（-2 行；它那条路现在
  // 由 airGlobalUnlockUnreadable 说话，服务端给的 error 本来就是 'read-failed' 这种码，
  // 塞进「读取失败：{message}」只会把机器码印给用户看）。重跑生成器实测
  // 7162 行 / 447955 字节（行数回落到收编前，字节多 130）。
  // 2026-09-28 抽屉二级联动：补 airSettingsAllPanels / airSettingsPanelCount 两键
  // （中英各 2 行 = +4）。重跑生成器实测 7180 行 / 448479 字节，按棘轮登记到这一格。
  // 2026-09-28 目录 Git 状态那颗「● N 个未提交文件」可点开后补 1 键 airGitDirtyHint
  // （中英各 1 行 = +2）；与上面抽屉那两键合流后，按本树重跑生成器的真实值登记。
  // 定时任务「脚本任务」类型补 12 键（airScheduleKind / KindAgent / KindScript /
  // ScriptIntro / Command / CommandPlaceholder / CommandHint / CreateScript /
  // ScriptPanelNote / ScriptExit / ScriptRan / ScriptRunFailed，中英各 12 行 = +24 行）。
  // 只改文案（airScheduleCommandHint 指到 examples/cron-scripts/）不增行，只长字节：
  // 按最后一版重跑生成器的真实值登记 7206/450584。
  // 2026-09-29 任务容量提示与确认清理增加 6 个双语键；生成后 7218/452143。
  // 2026-09-29 自动解锁的 Agent 故障指路补 3 键（airGlobalUnlockAgentBroken /
  // AgentMissing / AgentOutdated，中英各 3 行 = +6）；生成后 7224/453091。
  // 新那句话比旧的长，字节仍多了 26，按最后一版重跑生成器的真实值登记 7206/450664。
  // 2026-09-29 三件事一起进场：按 Provider 批量迁移会话（airProviderReassign* 31 键）、
  // 右下角提醒牌堆补齐 air-notify-deck.js 早就在用却没登记的 6 键（deck*/float*）、
  // 目录页合卡与分页（airCodeAndWorktrees / airTaskPage* 5 键）；与上面出口 IP /
  // 控制台成页那几批合流后，按本树重跑生成器的真实值登记 7290/456602。
  // 2026-09-29 「执行成功」拆出三个子状态的展示文案补 2 键（statusGoalAchieved /
  // statusGoalInteract，中英各 2 行 = +4 行），重跑生成器实测 7294/456770，
  // 按棘轮登记到这一格。
  // 2026-09-30 英文模式下聊天页/Air 外壳残留中文：把原先硬编码的界面文案接回 t()，
  // 补 52 键（暂存队列动作与手柄、连接状态、心跳阶段与工具种类、本轮结束语、
  // 排队/冻结提示、CLI 交接、标注界面、同步指令，中英各 52 行 = +104 行）。
  // 2026-09-30 同一轮补完额度条的 i18n：服务端渲染的额度条（src/quota/quota-bar-view.js）
  // 改为随条下发结构化片段，客户端英文模式用目录重建文案，新增 160 个额度条键
  // （中英各 160 行 = +320 行）；其中 3 个键（opencode 5h/周/月的窗口名）是测试
  // 逐条走真实输入时才暴露的——它们由数组字面量给出、藏在 part(...) 调用之外，
  // 静态抽取漏掉了。合计 215 键（中英各 215 行），重跑生成器实测 7714/489418，
  // 按棘轮登记到这一格。
  // 2026-09-30 多语言收尾这一轮合回 main 之后的实测高水位。这一格是两侧各自抬高过、
  // 再从不同基线碰头的，所以解法只有一条：按重新生成后的真实数字登记。账目是
  // main 3853 键（7714 行）+ 本分支独有的 1265 键 = 5134 键，随后删掉随旧控制台一起
  // 退场的 878 键（manage.html/manage.js 的 mng*、meta.html 的 meta*、任务板 UI 的 tb*
  // —— 那三个文件在 main 上已经整块删除，键不可能还有调用点），落回 4256 键、
  // 8520 行 / 536314 字节。另有 13 条 airGlobalPermissions* 是 main 上漏登记的键
  // （air-global.js 调了、词典里没有，那道闸在 main 上本来是红的），这一轮一并补上。
  // 涨的依然是数据量：天花板压在当前高水位上，再涨必须回来改这里。
  'public/i18n-catalog.js': Object.freeze({
    // 合并前 main 的值：7714 / 489418。合并后按重新生成的真实数字抬到这一格。
    // Includes the shared Bark phone setup, management copy and the official "select to sign in" label.
    // +7 键（annotRecapturing/annotRecaptureSent/annotLive*）：标注器的实时透传开关与原地重拍。
    // +30 键（rs*）：聊天页「🖥 屏幕」远程协助浮层。
    // +3 键（rsLiveMode/rsFallback/rsRfbCtrlHint）：同一浮层的 RFB 流畅模式。
    // +9 键（rsPerm*/rsErrAx/rsErrSr）：屏幕浮层的权限门引导（web+App 共用）。
    // +1 键（rsZoomReset）并改写 2 条提示值：屏幕浮层的双指捏合缩放（手机精确定位）。
    // +2 键净增（换掉旧「跟随本机 CLI」3 键，加 airOfficialAcctCliCopy*/CliLoginHint* 5 键）：官方账号面板的
    // 「拷贝自本机 CLI」标记与「本机 CLI 已登录、请在这里再登录一次」提醒。
    // +2 键（rsBoxZoomTitle/rsBoxSelHint）：屏幕浮层的框选局部放大（web+App 共用）。
    // +19 键（airNotify*）：品牌行「通知与播报」面板 —— 语音三档/任务提醒/系统推送/推送通道。
    // +27 键（airVoiceLocal* + airVoiceAsrShortLocal）：语音设置面板的「本地模型」组
    // —— 七种状态徽标与说明、下载/重试/取消三态按钮、进度/速度/剩余时间三行、
    // 四条结果回执。中英各 27 行 = +54 行，重跑生成器实测 8760/553754。
    // 2026-10-05 纠偏：553754 是改写 airVoiceLocalFailedDesc 之前的实测；
    // 改写后的失败提示文案更长（+142 字节），24e6e044 实际提交的是 8760/553896，
    // 与 HEAD 的 zh/en.json 重新生成结果逐字节一致。按真实高水位改登记 553896。
    // +4 bilingual keys: Agent restart, failure, exact app path and stale-grant recovery.
    // -5 双语键：输入监控与 Esc 急停从必需权限里移除（停止本机操作改用聊天■停止按钮），
    // 重跑生成器实测 8835/561962，dictionary 上限保持高水位即可。
    // +1 双语键：直接重启按钮的本机操作提示。
    // +21 双语键：iOS 设备 UDID 采集、登记引导与复制结果。
    // +3 双语键：聊天状态条「需要交互」→ 悬停/长按确认改为达成目标。
    // 权限总提示补全三项用途；重新生成时同步源词典已有的 2 个 tryDemo 键。
    // +1 双语键（rsErrPlatform）：桌面 agent 的能力画像（native/remote/src/host.rs）落地后，
    // macOS 之外的机器上🖥不再显示，深链接进来要说清「这台机器还不支持」。中英各 1 行
    // = +2 行，重跑生成器实测 8846/563130，按真实高水位抬一格。
    // +7 双语键（airProviderAdvanced*Choice*）：Provider 的低频连接能力改为三个
    // “我要做什么”入口；同时吸收 main 新增的 3 个双语任务设置键。生成器实测
    // 8864/563939，仍只是词典数据增长。
    // 2026-10-09 v2.4.2 发版对账：8864 那格登记之后 main 又落了三轮键——
    // 官方账号「重新登录」与终端/账号路由标签（airProviderRelogin、
    // airProviderTerminalRoute/AccountRoute/TerminalTag/AccountTag、
    // providerTerminal*/providerAccount*、airOfficialAcctCodexLoginDone，11 键）、
    // 按密钥/按账号添加 Provider 的三个入口（airProviderAddByKey/AddAccount 及
    // Desc，4 键）、任务设置的文件夹浏览（airTaskSettingsBrowseFolders 等 6 键）、
    // 队列重试回执（queueRetrying）与桌面 agent 平台提示（rsErrPlatform）。
    // 净 +29 键 −5 键（Esc/输入监控退役），生成器实测 8892/565523，按真实高水位抬一格。
    // Air navigation: localized project/settings labels and the three-step guide.
    // +20 键（doctor*）：会话医生按钮、异常处一键诊断与诊断进度/报告文案，生成器实测 8990/570883。
    // +7 键（doctorIssue*）：医生无法解决时「提交到 GitHub issue」的按钮与预览确认，实测 9004/572451。
    // +5 键（airCliUpdatePinned/Unpin*）：*_CMD 钉住派生路径时的升级前提示与「改用新版」，实测 9014/573401。
    // +5 双语键（hookOnce*）：钩子改为可选「一次性/常驻」——一次性钩子首次成功执行后
    // 自动关闭并在列表里留下「已触发」记录，实测 9442/599565。
    // +62 键（hook*）：钩子/触发器 UI（会话页头 🪝、触发器任务 tab、共用规则表单），实测 9138/579516。
    // +10 键（hookInject*/hookNew*/hookTarget*/hookSessionSearch）：触发器注入目标可选「指定会话 / 新建会话」并可搜索，实测 9158/580724。
    // +10 键（tokenRate*）：聊天页输入框下方的实时 token 速度胶囊（chat-token-rate.js），实测 9178/581887。
    // +15 键：后台子任务类型、父任务与运行标识，生成物实测 9208/583208。
    // +7 keys: task grouping, document search and artifact retention controls.
    // +8 键（hookChain*/hookErrChainEmpty）：链式钩子「然后依次执行」后续步骤，实测 9244/585263。
    // +5 键（airTodo*）：任务列表「待办」筛选与手动标记待办，实测 9254/585697。
    // +4 键（livenessRequesting 等）：进展条按回合阶段显示请求中/思考中/工具执行中，实测 9262/586055。
    // +3 键（rsStreamHd/rsStreamRfb/rsStreamTitle）：🖥 屏幕「高清 / 流畅」切换按钮，与上一格合并后实测 9268/586408。
    // +2 键（chatSessionGone*）：App 聊天页「任务已删除」提示条。
    // +7 键（airGitCommit*/airGitCollapse/airGitExpand）：目录 Git 面板一键提交与收缩，实测 9286/587404。
    // +15 键（voiceGuide*/airVoiceSetup*）：麦克风「语音还没准备好」引导卡与语音设置顶部提示，
    //   同时把上一格 airGit* 补进源 json（此前只在生成物里，重新生成会丢），实测 9316/590989。
    // +6 键（airTodoSectionTitle/Ignore/Unignore/IgnoredFilter/IgnoredDone/UnignoredDone）：首页「待办」
    //   区块与手动忽略开关，实测 9332/591747。
    // +1 双语键（aiConfigDefaultFollowPi）：Pi 原生模型默认配置文案。
    // +2 双语键（docsCollapseAll/docsExpandAll）：服务与文档的分组头可收起/展开 + 全部收起/展开。
    // +17 双语键（airQuotaGuard*）：Provider 页的「官方账号额度保护」卡片。
    //   两条改动合并后重跑生成器，实测 9420/597286，按真实高水位抬一格。
    // +1 双语键（airErrWorkspaceUnverifiable）：任务删除无法验证时的可读原因。
    // +4 双语键（airOpsDesktopUpdate* 3 条 + airOpsOpenReleases）：桌面版不再假装能在应用内
    //   自更新 —— 服务端报 kind=desktop / DESKTOP_UPDATE_UNSUPPORTED，侧栏底部改为引导下载
    //   新的桌面安装包。中英各 4 行 = +8 行，重跑生成器实测 9430/598640。
    // +1 双语键（airLoadMore）：控制台任务清单不再截条数，滚到底接页的「加载更多」。
    //   中英各 1 行 = +2 行，重跑生成器实测 9432/598707。
    // 外网访问提示与订阅日期展示：新增 18 个双语键。
    // +5 双语键（airDirDelete*）：目录页「删除工作区」入口与两步确认文案，实测
    //   9488/603741，按真实高水位抬一格。
    // main 上另有 +8 双语键（airOfficialAcctPaste*，粘贴回调登录）未登记、已到 9504 行；
    // 随后 Claude 账号登录改为 Magpie 式登录面板：+15 双语键（airOfficialAcctSignin*），
    // 删 5 个随旧「自动打开授权页」与行内粘贴框退场的键，实测 9524/607173。
    // +11 双语键（airPlugins*）：插件面板（air-plugins.js）与侧栏「资料」更名
    // 「资料与插件」（airMaterials 改值，行数不变），实测 9546/608607。
    // +9 双语键（airProviderEgressBinding*）：官方账号线路的「专用出口」选择器
    // （插件身份清单、未安装提示、已删除身份占位）。中英各 9 行 = +18 行；
    // 另 +1 双语键（airProviderEgressBindingTag）给线路卡打标 = +2 行，
    // 重跑生成器实测 9566/611135。
    // +6 双语键（airOfficialAcctCodexSigninTitle/Step1/Step2、CodexLoginDoneEmail、
    // CodexLoginFailed、LoginUnavailable）：Codex 账号登录不再委托交互式
    // `codex login` 终端，改为和 Claude 一样的面板 —— 授权链接 + 粘贴回调，
    // 中英各 6 行 = +12 行，重跑生成器实测 9578/613035。
    // 内置引擎那行同时报出引擎自带的 Claude Code 版本（airCliUpdateBundledWithCli）：
    // claude 的升级基线就是这一版，两个数字放在一起才读得懂为什么有时提示、有时不。
    // 上一版的 airCliUpdateBundledBehind（跟 npm 上游比 SDK）随之删除 —— 键数不变，
    // 中英各 1 行；值更长，重跑生成器实测 9612/615336。
    // +6 双语键（airProviderPresetRefresh*/Source*）：Provider 模板可从 GitHub
    // 更新，中英各 6 行 = +12 行；与上一批合并后重跑生成器实测 9592/614156。
    // +10 双语键（airGlobalCpr*）：全局配置中的 CPR 版本选择与待重启状态。
    // 与主线词典合并后重新生成，实测 9612 行、615336 字节。
    // +1 键（rsFrameAge）：App「🖥 屏幕」状态栏「最近一帧 N 秒前」—— 画面冻住时不再显示过时的帧率。
    // +4 双语键（rsErrNoDisplay/rsErrWayland/rsErrInterrupted/rsErrAgentInstall）：Linux 桌面 agent
    //   的三个新 reason（连不上 X / Wayland 会话 / 注入半路被停）与「未运行时怎么装」的提示，
    //   中英各 4 行 = +8 行，重跑生成器实测 9622/616360。
    // +10 双语键（taskSeparationErr*）：签出独立会话被拒时的可读错误文案（code_* 快照拒绝、
    //   容量/已处理/通用兜底），中英各 10 行 = +20 行，重跑生成器实测 9642/619539。
    // +11 双语键（airGlobalRemoteBackend*）：「🖥 屏幕」后端选择卡（默认 Rust、Node 回退、
    //   不可用原因、待重启状态），中英各 11 行 = +22 行；另补 3748c159 已加进
    //   app/assets/i18n 但当时没重新生成的 rsViaLan / rsNetStats / rsNetStatsNoRtt，
    //   中英各 3 行 = +6 行，重跑生成器实测 9670/621458。
    // +21 双语键（airOpsTerminal* 19 键 + airTaskSettingsFixGit* 2 键）：目录初始化
    //   失败时的「环境修复终端」面板（air-ops-terminal.js）与目录弹窗里两条
    //   修复按钮（安装 Git / 设置提交身份），中英各 21 行 = +42 行，
    //   重跑生成器实测 9712/624249（行数按检查器的换行口径计）。
    // +17 双语键：修复终端改为后台作业（停止/接续/耗时/省略提示）、服务账号与免密 sudo
    //   探测、身份无效态、「重试添加项目」与通用「打开修复终端」入口，中英各 17 行
    //   = +34 行，重跑生成器实测 9746/626732。
    // +21 双语键：添加目录失败的「🩺 AI 诊断」——修复终端里的诊断区（进度/停止/
    //   原因/建议命令的填入与复制/需 root 提示/依据/未配 AI 助手的引导）与弹窗按钮，
    //   中英各 21 行 = +42 行，重跑生成器实测 9788/629361。
    // main 随后未登记涨到 9795；+4 双语键（airTaskSettingsInstallPortableGit*）：
    //   缺命令行工具时「免 CLT 安装 Git」按钮（install-git.sh 后台任务）的标签/进度/
    //   完成/失败，中英各 4 行，重跑生成器实测 9804/631565。
    // +1 双语键（airProviderRelayCopyImport）：已导入借道线路的「复制原始导入信息」
    //   按钮，中英各 1 行 = +2 行，重跑生成器实测 9806/631690。
    // +1 双语键（messageUnconfirmedWait）：App 上一条任务投递仍在等服务端确认时的
    //   提示（不再谎报「连接已断开」），中英各 1 行 = +2 行，实测 9808/632824。
    // +5 双语键（runConfigModelRefresh*）：opencode 模型表的「刷新模型」按钮与
    //   刷新中/成功（含条数）/失败三条回执，生成器实测 9817/633464。
    // +16 双语键（airProviderTrend*）：Provider 卡片余量走势（迷你曲线/详情弹层/
    //   预计用完时间/采样说明），中英各 16 行；与主线词典合并后重跑生成器实测 9852/635387。
    // +11 双语键（airGlobalAgent*）：设置页「共用 Agent」提示（谁装的、构建号冲突时
    //   「用本份替换」、仍用旧规则的桌面版），中英各 11 行 = +22 行（上一轮漏登记）；
    // +41 双语键（airPlugins*）：插件面板接插件列表 —— 状态标签、要求说明、不满足的
    //   原因、分组与刷新，中英各 41 行 = +82 行；重跑生成器实测 9956。
    // +1 双语键（airPluginsCatalogUnavailable）：服务端还没重启到带插件列表的版本时
    //   退回旧清单的说明，中英各 1 行（同批加过又撤掉的 airPluginsMisplaced 不计：
    //   独立包升级会把手装插件带到新版本，不再提示挪目录），重跑生成器实测 9958/644139。
    // +7 双语键（airOpsStepInstallApp/Relaunch + airOpsDesktopInAppIntro/RunningBody/
    //   DoneBody/Restarting/FailedBody）：桌面版改为在应用内下载安装新版本并显示进度与
    //   步骤，中英各 7 行 = +14 行，重跑生成器实测 9972/645682。
    // +11 双语键（airPluginsInstall/Update/Rollback/Uninstall/Working/LocalOnly/
    //   ActionFailed/UninstallConfirm + airPluginsErr*）：插件面板的一键安装、更新、卸载、
    //   退回与失败原因，删掉「一键安装将在后续版本提供」一条，中英各净增 11 行 = +22 行，
    //   重跑生成器实测 9994/647070。
    // +39 双语键（hookActChannel/hookChannel*/hookErrChannel + pc*）：通知渠道插件接入推送设置的
    //   「插件渠道」一栏、钩子的「发到渠道」动作与 Air 顶部的渠道横幅（docs/notification-channel-
    //   plugin-design.md 10.3/10.4），中英各 39 行 = +78 行，重跑生成器实测 10072/651860。
    // +3 双语键（rsWheelTitle/rsWheelUp/rsWheelDown）：屏幕浮层画面旁的「滚轮条」（web+App 共用），
    //   中英各 3 行 = +6 行，重跑生成器实测 10078/652199。
    // +8 双语键（rsZoomOneX/rsZoomRegion/rsModShift/rsModCmd/rsModAlt/rsModCtrl + App 的
    //   rsMore/rsMoreClose）：远程输入重构的粘滞修饰键芯片、缩放角标文案，中英各 8 行
    //   = +16 行，重跑生成器实测 10094/652690；同时改写 rsControlHint/rsRfbCtrlHint
    //   （双击不再复位，改指右下角「1×」；长按=右键），中英各 1 行，实测 10094/652752。
    // +31 双语键：多电脑入口、连接与撤销授权、目标电脑及保存提示；仅增加生成词典数据。
    // +41 双语键（App 的多电脑设置面：地址校验、连接进度、撤销确认、设置分类与工具
    //   菜单，以及网页添加电脑表单复用的 airMachinesInsecureHint 明文传输提示），
    //   中英各 41 行 = +82 行，重跑生成器实测 10240/661845（行数按 countLines 量法，
    //   比 wc -l 多 1）。
    // +6 双语键（usageContextDetailExpired/OmittedCount/OmitReason*）：聊天页「本轮引用来源」改按
    //   需拉明细后，明细过期提示与按原因的省略计数，中英各 6 行 = +12 行，重跑生成器实测
    //   10252/662731。
    // +2 双语键（airOpsDataMigrating/airOpsDataMigratingBody）：网页一键更新时新版本首次启动在升级
    //   任务数据，更新弹窗显示升级百分比而不是「服务重启中」，中英各 2 行 = +4 行，实测 10256/663218。
    // +7 双语键：Windows 安装 Git 后的重开指引和环境重新检测；仅增加生成词典数据。
    // 同一批文案改写（重新检测即可，不再要求重启）后实测 10270/665596，按高水位抬 byte 上限。
    // +5 双语键（airSendKeyDescOff/DescOn/Title + airQuickTaskPlaceholderModEnterMac/Ctrl）：
    //   输入框「发送快捷键」设置（Enter 发送 vs ⌘/Ctrl + Enter 发送）。中英各 5 行 = +10 行，
    //   重新生成实测 10280/666917，按高水位抬一格。
    // +3 双语键（bgActivityRunning/RunningCount/Latest）：聊天页呼吸灯下方的后台任务
    //   活动行（chat-bg-activity.js）——任务在跑、时长走字与最近输出。中英各 3 行 = +6 行，
    //   重新生成实测 10286/667216，按高水位抬一格。
    // +1 双语键（tokenRateBg）：速率角标在后台任务仍在跑时显示「AI 请求已停 · 后台任务
    //   执行中」而不升级为黄色（chat-token-rate.js 经 bg-activity 的 runningCount 判断）。
    //   重新生成实测 10288/667388，按高水位抬一格。
    // +4 双语键（airQuickMachine/airQuickMachineSelf/Title/RemoteTitle）：新任务
    //   输入框的电脑胶囊（配置多电脑时才显示）。重跑生成器实测 10294/667824，
    //   按真实高水位抬一格。
    // main 随后未登记涨到 10300：+3 双语键（tokenRateBg/tokenRateAlive——速率角标在
    //   后台任务或服务端心跳仍在时显示「执行中」；quotaEstimatedNote——额度条「~」推测值
    //   的悬浮说明），中英各 3 行 = +6 行；tokenRateWaiting/Paused 只改写文案不增行。
    //   v2.15.3 发版时按提交的真实文件 10300/668483 抬一格（生成器源仍是旧文案，重跑会
    //   丢键，故不重新生成）。
    // -21 双语键（airGlobalCpr* 10 键 + airGlobalRemoteBackend* 11 键）：CPR 与「🖥 屏幕」
    //   的后端切换卡随 Node 回退一起退场（Rust 是唯一后端），中英共 -42 行；按同一
    //   countLines 口径实测 10254/665421，棘轮双向回落到这一格。
    // +6 双语键（autoEditorPreferQuota* 2 键 + autoEditorMorePreferQuota/NoPreferQuota 2 键
    //   + 补登 main 上漏掉的 autoEditorPresetUpdate/Updated 2 键）：Auto 选线「优先用
    //   额度最多的线路」开关与摘要文案。中英各 6 行 = +12 行，countLines 口径实测
    //   10266/666788，按真实高水位抬一格。
    // 语义改版不增键只改写 autoEditorPreferQuota* 三键文案（额度不足=剩余<20% 才换线），
    // 行数不变、字节加长，countLines 口径实测 10266/666980，按真实高水位抬字节一格。
    // 同步 main 的队列编辑校验文案：queueEntryTextTooLong/queueEntryTextRequired
    // 中英各两条，共增加 4 行；按既有 countLines 口径复核为 10270/667329。
    // 无人值守接替 Goal 模式：新增 46 个双语键（聊天接管面板、新建任务的无人值守
    // 字段、目标预检面板），同时把只在旧生成物里、源词典已经没有的 40 个 airGoal*
    // 旧键清掉；重跑 generate-i18n.js 实测 10288/667560，按真实高水位抬一格。
    // 无人值守 v2 网页锁定/轨迹：+10 双语键（unattendedBadge、锁定占位、
    // banner 进行中/继续、暂停并接管、判定中、pausedBy 三种原因、待答卡提示），
    // 中英各 10 行 = +20 行；countLines 口径实测 10308/668786，抬一格。
    // 无人值守时长预算（最长值守时间取代轮次上限）：中英各 +20 行（时长控件、
    // 剩余时间格式、预检建议卡、暂停/到点原因、Air 时长单位），并删掉 4 条轮次键；
    // countLines 口径实测 10358/671712，抬一格。
    // 线路出口选择：+3 双语键（airProviderEgressSelectLabel/SelectBody/OpenPlugin），
    // 实测 10364/672445，抬一格。
    // 无人值守故障恢复退避：+3 双语键（unattendedRetryCapacity/Fault/Soon），中英各 3 行
    // = +6 行；countLines 口径实测 10370/672985，抬一格。
    // 无人值守「结束并清除」：+2 双语键（unattendedClear/ClearHint），中英各 2 行
    // = +4 行；countLines 口径实测 10374/673236，抬一格。
    // 预设悬空供应商：+4 双语键（runConfigPresetLinesGone/LinesUnavailable/
    // MissingBadge/MissingHint），中英各 4 行 = +8 行；countLines 口径实测
    // 10382/674121，抬一格。
    // 预设套用跳过失效线路：+1 双语键（runConfigPresetAppliedSkipped）并改写
    // MissingHint，中英各 1 行 = +2 行；countLines 口径实测 10384/674398，抬一格。
    // +1 双语键（deckClearAll）：右下角提醒牌堆散开后的「全部消除」，消息特别多时
    // 一次清空整摞。源词典已补；生成物按当前真实文件登记（生成器源仍缺 20 个
    // unattended 键，重跑会丢键，故不重新生成），实测 10386/674467，抬一格。
    // 供应商面板「同步到本地终端」：+6 双语键（SyncToTerminal/SyncToTerminalAccountHint/
    // SyncToTerminalConfirm/SyncToTerminalDone/SyncToTerminalFailed/LocalCliActive），
    // 中英各 6 行 = +12 行；同样只往生成物里补键、不重跑生成器，实测 10398/675592。
    // +2 键 x2 语言（quotaRelayBalanceTitle / quotaRelayTokenBalanceTitle）：第三方中转余额条标题，实测 10402/676071。
    // Existing catalog additions plus the unattended FIFO composer hint:
    // generated bilingual data measured at 10412 lines / 676631 bytes.
    // Backfilled the 25 drifted keys/locale that only existed in the generated
    // catalog (unattended/air-unattended/doctor-panel) into app/assets/i18n
    // dictionaries, then regenerated — source and artifact are single-direction
    // again, so rerunning the generator no longer drops keys. Measured
    // 10452 lines / 679072 bytes, plus livenessAwaitingRetry x2 locales.
    // +11 bilingual keys (cronView*/cronCal*): the cron panel's calendar view
    // (public/air-cron-calendar.js). Regenerated: 10474 lines / 679943 bytes.
    // Three bilingual virtual-provider labels; bound matches the generated catalog.
    // +8 bilingual keys (cliSubagentRouteDropped/Replaced/Applied,
    // airUnattendedGoalRequired, runConfigGlobalFamilyNone/Route/Missing,
    // runConfigClearFamilyDone): the two sub-agent family rows and the lane
    // switch route-change notice. Regenerated: 10520 lines / 684175 bytes.
    // +17 bilingual keys (airOfficialAcctAgy*): the 反重力 (agy) multi-account
    // section in the Provider panel — local-login row, create/import/sign-in
    // buttons and their status/receipt copy. 中英各 17 行 = +34 行；countLines
    // 口径实测 10660/691833，按真实高水位抬一格。
    // +18 bilingual keys (airOfficialAcctAgyAddRemote / Remote*): 远端 VPS 反重力账号
    // 添加表单、状态徽标与连通性测试文案。中英各 18 行 = +36 行；重跑生成器实测 10696/694748。
    // +5 bilingual keys (airOfficialAcctAgyMutagen*): 托管版 Mutagen 一键安装与状态文案。
    // 中英各 5 行 = +10 行；重跑生成器实测 10706/695502。
    // +10 bilingual keys (airOfficialAcctAgyRemoteIsolateToggle / AddSibling / Signin*):
    // 远端 VPS 多账号自动隔离 HOME + 类 Claude/Codex 网页授权登录面板文案。
    // 中英各 10 行 = +20 行；重跑生成器实测 10726/697939。
    // +8 bilingual keys (quotaVendorAgy/quotaAgy*/quotaLoadingTitleAgy): align
    // the Antigravity (agy) quota bar & tooltip copy with all other quota bars.
    // 中英各 8 行 = +16 行；countLines 口径实测 10742/699121，按真实高水位抬一格。
    // +1 bilingual key (airProviderProtocolAgy): Antigravity (agy) tab alongside
    // Anthropic Messages / OpenAI Responses in Provider panel. 中英各 1 行 = +2 行；
    // countLines 口径实测 10744/699221。
    // +4 bilingual keys (airOfficialAcctAgyRelay*): 反重力借道分享码文案。
    // 中英各 4 行 = +8 行；重跑生成器实测 10780/701985。
    // +7 bilingual keys (airProviderCliRelay*) + 1 key (airProviderSyncToTerminalCliRelayHint):
    // Claude/Codex 借道线路的「远程 CLI（Remote CLI）」模式开关、徽标、提示与终端同步禁用意图说明。
    // 中英各 8 行 = +16 行；重跑生成器实测 10796/703320。
    // +29 bilingual keys (airTunnelSsh*): SSH（22 端口）一键映射面板与状态提示文案。
    // 中英各 29 行 = +58 行；重跑生成器 countLines 口径实测 10854/706873。
    // +2 双语键：桌面侧边栏的自动隐藏与固定操作。
    // 方案 A 重构 SSH（22 端口）出口面板：命令行/网页引导标签、智能粘贴与通用探活提示（净增 11 组双语键），
    // 重跑生成器 countLines 口径实测 10880/709646。
    // b4aa339b 新增 8 个 airProviderResetCards 双语键，生成词典增加 16 行、983 字节。
    // SSH 22 端口配置第 1 步引导（开启本机远程登录 + 完全磁盘访问权限提示与一键打开系统设置）：
    // 新增 13 组双语键（+26 行），重跑生成器 countLines 口径实测 10922/713464。
    // 反重力（agy）CLI 未安装横幅、新建/登录前引导弹窗与一键安装状态文案：
    // 新增 13 组双语键（+26 行），重跑生成器 countLines 口径实测 10948/716240。
    // 反重力工具步骤外显（toolStepsProgress）：新增 1 组双语键（+2 行），countLines 口径实测 10950/716354。
    // +5 bilingual Spaces labels, 14 missing English screen labels and 2 shared vault labels.
    // 任务详情消息列表、翻页和展开按钮的三组双语文案。
    // Air 手动归档入口、确认和结果共三个双语键。
    // 首启与设置中的 macOS 远程控制授权共七个双语键。
    // 反重力（agy）登录与分享入口精简及同步源词典既有 attachEditor 键（净增 39 组双语键），
    // 重跑 scripts/generate-i18n.js 实测 11082/724029。
    // 虚拟员工体系（路线 B）与技能、密钥和设备锁说明，叠加第 43 批合入后的双语词条，
    // 以及已有任务关联/切换虚拟员工的 4 组双语键（airEmpAssignBtn/Note/Save/ViewProfile），
    // 以 scripts/generate-i18n.js 重跑实测值为准。
    // 2026-12-05 no-node 里程碑合入后的高水位（原生聊天、cron 结果与 Air 上限文案）：
    // 按本树实测 11304/736154 登记到这一格。
    // +5 双语键（runConfigOfficialGlobalSmart / runConfigPresetOfficial*）：官方预设「全局智能」文案，
    // 重跑 scripts/generate-i18n.js 实测 11314/737006。
    // +8 双语键（airCliUpdateCompat*/AheadStatus/Align*/Confirm*Version）：纯 Rust 复刻
    // Claude Agent SDK 协议基线提示与版本对齐操作，重跑 scripts/generate-i18n.js 实测 11330/738701。
    // +1 双语键及本机设置指引，生成物实测 11332/738867。
    // +2 双语键用于电源卡本机地址提示，生成物实测 11336/739296。
    // +1 双语键（airErrMoveDirty）与跨目录迁移未提交改动提示文案，生成物实测 11336/739609。
    // Provider 删除弹窗补齐保存的 CLI、虚拟成员、默认子代理及手动解绑提示。
    // +7 双语键（attachClickToPreview / attachPreview*）：输入框与消息列表附件预览弹窗文案，
    // 重跑 scripts/generate-i18n.js 实测 11366/741933。
    // +1 双语键（writerStopUnverifiedNotice）：上一轮写锁未释放提示文案，重跑实测 11368/742208。
    // +1 双语键（runConfigPresetOfficialAppliedSaved）：套用官方预设「全局智能」时提示
    // 它带着本机保存过的自定义规则/排除线路，重跑实测 11370/742634
    // （countLines 量法是 split(/\n/).length，比 wc -l 多一格行尾换行）。
    // +35 双语键（App 智能切换区：偏好/判断来源/重评间隔/自定义规则/排除线路），
    // 重跑实测 11440/747959。
    // +4 双语键（airTierNudge*）：智能胶囊旁的一次性升/降档按钮，重跑实测 11448/748432。
    // +19 双语键（autoRouteDetail*）：Web 聊天页智能路由判定详情按钮与弹窗，重跑实测 11486/750551。
    // +9 双语键，供本机登录的禁用、启用和选线提示使用。
    // +6 双语键用于添加项目时的目录权限提示和远程协助。
    // +4 双语键（插件目录相关），重跑实测 11520/753826。
    // +2 双语键（airProviderDefaultsSmartBadge / airProviderDefaultsSmartHint）：新任务默认线路改用智能选择只读提示，实测 11524/754327。
    // +16 双语键（线路设置重构：阶段标题、统一添加弹窗分层、卡片「更多」菜单），实测 11552/756160。
    // +11 双语键（全局智能可点击设置弹窗：airGlobalSmart*），实测 11574/757776。
    // +3 双语键（airProviderQuotaGuardSummary / Tag / OffTag）并回填源词典缺失的 2 个 airPlugins* 键，实测 11584/758546。
    // +16 双语键（多 CLI 本机终端切换条与本机代理模式：airLocalCli*），实测 11616/761045。
    // +4 双语键（任务/目录卡片未合入标记：airWorktreeBadge* / airDirPendingWorktree），实测 11624/761417。
    // +33 双语键（模型线路小白友好重构：三场景 Tab、小白/专家视图开关、人话分类筛选、卡片折叠规格、终端同步白话说明与全局智能进阶折页），实测 11690/766208。
    // +11 双语键（智能切换常用选线规则预置提示词：优先用包月订阅、先用中转/快到期额度、写代码优先主力模型、简单问题省着用、优先余量充裕账号），实测 11712/768681。
    // +10 双语键（本地离线 ASR 多模型选择与切换：SenseVoice FunASR Nano 默认基准 + FunASR Nano / FireRedASR2 可选模型），实测 11732/770530。
    // +90 双语键（多平台 Git 推送向导、错误分类引导、远端绑定/一键建仓、远端同步与 Git 远程认证管理面板），实测 11912/784603。
    // -12 双语键（移除已掏空的「全局配置」二级页专属键，解锁密码与 Agent 状态内联进「电脑与电源」），实测 11888/783386。
    maxLines: 11888,
    maxBytes: 783386,
    reason: 'generated bilingual dictionary (scripts/generate-i18n.js) — data, not hand-written source',
  }),
  // 第一方文件，不是 vendored/生成物：macOS Agent 原生桥（desktop-agent / cdp-bridge
  // 功能）正由并发会话高速开发，行数越过默认 3000 行预算。2026-12-15 发版时经用户明确
  // 授权「不用管行数限制」放行 v2.27.15，登记为已复核豁免，天花板压在 5000 行绝对上限。
  // 这是临时签核：功能稳定后应由作者把原生桥按职责拆分回 3000 行以内，再删除本条豁免。
  'scripts/macos-agent/MultiCCAgent.swift': Object.freeze({
    maxLines: ABSOLUTE_EXCEPTION_MAX_LINES,
    maxBytes: DEFAULT_MAX_BYTES,
    reason: 'first-party macOS Agent native bridge under active desktop-agent development — user-authorized temporary exemption (2026-12-15), split pending',
  }),
});

function countLines(text) {
  if (text.length === 0) return 0;
  return text.split(/\n/).length;
}

function isSourceFile(file) {
  return SOURCE_EXTENSIONS.has(path.extname(file));
}

function evaluateLineBudgets(entries, {
  defaultMax = DEFAULT_MAX_LINES,
  migrationDebt = MIGRATION_DEBT,
  exemptions = REVIEWED_EXEMPTIONS,
} = {}) {
  const violations = [];
  const debts = [];
  const observed = new Map(entries.map(entry => [entry.file, entry.lines]));

  for (const entry of entries) {
    const exemption = exemptions[entry.file];
    const bytes = Number.isInteger(entry.bytes) ? entry.bytes : 0;
    if (exemption) {
      if (entry.lines > exemption.maxLines || bytes > exemption.maxBytes) {
        violations.push({
          ...entry,
          bytes,
          limit: exemption.maxLines,
          byteLimit: exemption.maxBytes,
          kind: 'reviewed_exception_over_limit',
        });
      }
      continue;
    }
    const debt = migrationDebt[entry.file];
    if (debt) {
      const byteCeiling = Number.isInteger(debt.byteCeiling)
        ? debt.byteCeiling
        : bytes;
      if (entry.lines > debt.ceiling || bytes > byteCeiling) {
        violations.push({
          ...entry,
          bytes,
          limit: debt.ceiling,
          byteLimit: byteCeiling,
          kind: 'migration_debt_regressed',
        });
      } else if (entry.lines <= debt.target && bytes <= defaultMax * 80) {
        violations.push({
          ...entry,
          bytes,
          limit: debt.target,
          kind: 'migration_debt_should_be_removed',
        });
      } else if (entry.lines < debt.ceiling || bytes < byteCeiling) {
        violations.push({
          ...entry,
          bytes,
          limit: entry.lines,
          byteLimit: bytes,
          kind: 'migration_debt_ceiling_not_ratcheted',
        });
      } else {
        debts.push({ ...entry, bytes, ...debt });
      }
      continue;
    }
    if (entry.lines > defaultMax || bytes > DEFAULT_MAX_BYTES) {
      violations.push({
        ...entry,
        bytes,
        limit: defaultMax,
        byteLimit: DEFAULT_MAX_BYTES,
        kind: entry.lines > ABSOLUTE_EXCEPTION_MAX_LINES || bytes > DEFAULT_MAX_BYTES
          ? 'unapproved_over_5000'
          : 'unapproved_over_3000',
      });
    }
  }

  for (const file of Object.keys(migrationDebt)) {
    if (!observed.has(file)) {
      violations.push({ file, lines: 0, limit: 0, kind: 'stale_migration_debt' });
    }
  }
  for (const file of Object.keys(exemptions)) {
    if (!observed.has(file)) {
      violations.push({ file, lines: 0, limit: 0, kind: 'stale_exemption' });
    }
  }

  return { violations, debts };
}

function trackedSourceEntries({ rootDir = path.resolve(__dirname, '..') } = {}) {
  const output = execFileSync('git', [
    'ls-files', '-z', '--cached', '--others', '--exclude-standard',
  ], {
    cwd: rootDir,
    encoding: 'utf8',
  });
  return output.split('\0').filter(Boolean).filter(isSourceFile)
    // `git ls-files --cached` still reports a tracked file deleted in the
    // worktree until that deletion is staged. Governance must evaluate the
    // candidate tree, not crash midway through an intentional cleanup.
    .filter(file => fs.existsSync(path.join(rootDir, file)))
    .map(file => ({
    file,
    ...(() => {
      const content = fs.readFileSync(path.join(rootDir, file), 'utf8');
      return { lines: countLines(content), bytes: Buffer.byteLength(content) };
    })(),
    }));
}

function main() {
  const result = evaluateLineBudgets(trackedSourceEntries());
  if (result.violations.length > 0) {
    for (const item of result.violations) {
      console.error(`[line-budget] ${item.kind}: ${item.file} has ${item.lines} lines (limit ${item.limit})`);
    }
    process.exitCode = 1;
    return;
  }
  const debtText = result.debts
    .sort((a, b) => b.lines - a.lines)
    .map(item => `${item.file}=${item.lines}->${item.target}`)
    .join(', ');
  console.log(`Source line budget OK; migration debt: ${debtText || 'none'}`);
}

if (require.main === module) main();

module.exports = {
  DEFAULT_MAX_LINES,
  ABSOLUTE_EXCEPTION_MAX_LINES,
  DEFAULT_MAX_BYTES,
  MIGRATION_DEBT,
  REVIEWED_EXEMPTIONS,
  countLines,
  isSourceFile,
  evaluateLineBudgets,
  trackedSourceEntries,
};
