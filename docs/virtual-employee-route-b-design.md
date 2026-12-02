# MultiCC 虚拟员工体系设计方案（路线 B：任务主干共生模式）

日期：2026-12-01
状态：用户已拍板定稿，进入 Phase 1 实施
前置原则：遵循 [AGENTS.md](../AGENTS.md) —— 新增后端逻辑与路由全部使用 Rust（`native/core` + `native/gateway`），不在 Node Express 新增业务或路由。

---

## 1. 核心定位与不可违背的边界

1. **保留现有 Air 任务主干 95% 不变**：`Task`（`tsk_*`）继续是全站唯一的一等交付物与执行隔离单元；侧栏目录切换、`＋ 新任务`、控制台任务流、`最近任务`、页头 `#task-pins` 收藏栏、目录 `Chat/Terminal` 与 Git Worktree 生命周期全部保持原样。
2. **绝不退回固定角色会话**：已废弃的 `410 role_sessions_retired`（`src/routes/session-create.js:58-61`）永不恢复。
3. **虚拟员工的本质是「可复用、可成长的专职执行人装备包」**：
   - 任何任务都可不指派员工（`assigneeEmployeeId = null`），即现有的普通自由任务，体验零变化；
   - 只有需要**长期经验沉淀（第 7 层个人记忆）+ 固定岗位 SOP + 专属技能/密钥白名单 + 独占设备互斥锁 + 周期排班**的岗位，才创建虚拟员工并挂载到任务上；
   - 全站只有一套标准 Air 任务卡与一套 `#chat-layer` 对话窗；员工详情页只是「员工档案/记忆管理 + 全站 `assigneeEmployeeId == empId` 的标准任务投影视图」。

---

## 2. 查漏补缺：代码级核验出的 12 项关键盲点与裁决

下表记录了对当前代码库（Rust `native/` + 存量 `src/` + Web `public/` + Flutter `app/`）逐层核对后发现的真实阻塞点与对应设计裁决：

| # | 核验模块与代码位置 | 发现的隐患 / 盲点 | 设计裁决 |
|---|---|---|---|
| **1** | **角色快照与原生会话重置**<br>`native/addon/src/task_shell_ports/roles.rs:42-70,288`<br>`native/core/src/task_store/rules.rs:23-49` | `record.taskRoleEpoch !== snapshot.id` 会强制关闭常驻进程并**清空 `cliSessionId` 与全部 `cliStates[*]`**，丢失原生线程；角色附件上限为 **8 条 / 40,000 UTF-16**。 | 员工 `rolePrompt` 在建任务时按**值副本**写入 `task-role:binding`；**修改员工档案默认只对新建任务生效，不热同步重置存量活跃任务**。仅在任务详情提供显式「同步最新员工档案」手动操作（二次提示会重置原生上下文）；校验员工人设与用户追加角色合计不超 8 条 / 40,000 字。 |
| **2** | **衍生任务继承遗漏**<br>`src/task-shell/task-actions.js:170-185`<br>`src/task-shell/runtime.js:608-614`<br>`src/task-shell/separation.js:315-328` | `separation` 调了 `roles.inherit()`，但 `fork` 与 `settleAttribution` 当前**既丢 `task-role:binding` 也不传 `assigneeEmployeeId`**；`independent-continue.js:236` 会校验 `roleSnapshotId`。 | 明文统一 4 条衍生路径契约：<br>• `independent-continue`：保持原 `assigneeEmployeeId`；<br>• `fork` / `separation` / `settleAttribution`：默认继承 `assigneeEmployeeId` + 调 `roles.inherit()`（`fork` 允许界面取消勾选改为自由任务）；<br>• 手动 `turn-attr` 改归属：不修改目标任务执行人。 |
| **3** | **跨 CLI 技能硬隔离边界**<br>`native/core/src/codex_attempt_home.rs:712`<br>`native/core/src/agy_accounts.rs:1135`<br>`native/core/src/claude_lane.rs:700` | `opencode`/`kimi` 无独立技能目录；`claude` 切 `CLAUDE_CONFIG_DIR` 易破坏登录态与历史路径；且任何 CLI 均可通过 Bash 读取 `~/.agents/skills`。仅 `codex` 与 `agy` 具备干净的目录级软链过滤切口。 | **`allowedSkills` 定性为「上下文降噪与路由白名单」，而非安全权限沙箱**：<br>• Phase 1 全 CLI 通过托管上下文提示词声明可用/禁用技能范围；<br>• Phase 2 为 `codex`（`codex_attempt_home`）与 `agy`（员工技能视图软链）补目录级子集软链过滤。 |
| **4** | **密钥全量注入与 `envDigest` 复用冲突**<br>`native/addon/src/secrets_vault.rs:432-482`<br>`native/addon/src/router_tool_runtime/tools.rs:192-217`<br>`native/addon/src/secret_tools/mod.rs:50-76` | `applyEnvOverlay` 当前将保险箱几乎全部密钥注入子进程 env，且常驻流靠 `envDigest` 判定复用；`list_secrets` / `run_with_secrets` MCP 未做白名单拦截。 | 员工 `secretPolicy` 支持 `inherit_all`（默认，零影响）与 `allowlist(names[])`。开启 `allowlist` 必须三处联动：① `applyEnvOverlay` 按白名单过滤；② **`envDigest` 按过滤后有效 env 集合计算哈希**（防不同白名单误复用常驻进程）；③ `list_secrets` 与 `secret_tools` 同步鉴权。 |
| **5** | **外部设备互斥锁与 `waiting_user` 死锁**<br>`src/workspace/admission.js:248-301`<br>`native/addon/src/orchestration_runtime/delivery/selection.rs:93-137`<br>`execution.rs:540-551` | 仓库尚无跨任务的 Chrome 9222 / 隔离浏览器 / 云手机互斥锁；`deliveryGroup` 是单值无法同时锁多把设备；若任务停在 `waiting_user` 无限持锁会锁死整台设备。 | 设备锁落在 **`admission` 层 + Rust `TaskStore` 持久租约表**（`selection.rs` 仅做只读预检）：<br>• 多资源按名称**字典序原子加锁**防死锁；<br>• 冲突抛 `backpressure: true`，自动走现有 `outbox.defer(1000ms)` 无损退避；<br>• 轮次结束即释放；支持 `holdOnWaiting`（验证码保护现场），但**强制带 TTL（默认 30 分钟）自动回收 + 界面一键手动释放 + 崩溃 `recover` 清理**。 |
| **6** | **第 7 层员工记忆安全扫描与续轮失效**<br>`native/addon/src/memory_distill.rs:53-169`<br>`native/core/src/curated_memory/mod.rs:19-66`<br>`src/task-shell/context-plan.js:50,99-120` | `task_memory_recorder` **未调用 `curated_memory::scan` 且未脱敏密钥**，直接复用会污染全局员工记忆；`context-plan.js` 续轮过滤 `scope_default`，任务中途换绑员工不会加载新员工默认索引。 | • 监听 `events.rs:1075` 统一派生的 `task.achieved` 事件，异步入队专用 `employee_memory_distill`，**强制经 `curated_memory::scan` + `exact_secret` 脱敏 + `segment_key` 幂等去重**；<br>• 任务改派/解绑员工时递增 `taskRoleEpoch`（纳入 `reset`），借既有机制自动 `withdraw` 旧员工记忆并加载新员工索引。 |
| **7** | **定时任务双路径分裂 & Commander 空列表早退**<br>`native/gateway/src/app/cron_list.rs:338-458`<br>`native/core/src/events.rs:516-519`<br>`native/addon/src/dispatch_targeting.rs:296-298` | Gateway `cron_list.rs` 直接写 SQLite + `sessions.json`，绕过 JS `createStandalone`；`events.rs` 的 `newSession` 仅白名单 `{dirId, cli, title}`；`dispatch_targeting.rs:296` 在候选会话为空时直接返回空串，导致新目录 Commander 看不到员工花名册。 | • 定时任务加 `employeeId` 同步改 Gateway `cron_list.rs` + `TaskStore::reserve_schedule_task` + Addon `recurring/binding.rs`；<br>• 事件规则三层白名单放行 `assigneeEmployeeId`（员工已删显式报错）；<br>• `dispatch_targeting.rs:296` 改为仅当「候选会话与员工花名册皆空」才早退，并扩 `new_task.assignee_employee_id`。 |
| **8** | **独立任务 `file-change` 触发器阻断**<br>`native/addon/src/signal_ports/trigger_resources.rs:22-62` | `ignored` 正则误拦 `.multicc-worktrees` 全路径，且 worktree 物化/唤醒时未调 `reconcileSession`。 | `post-turn` 天然可用；员工若需文件监控，Phase 1 不依赖 `record.triggers[].file-change`，留待独立缺陷修复（改相对路径匹配 + 唤醒回调补 `reconcileSession`）或走目录级事件规则。 |
| **9** | **卡片清洗丢字段 & 缓存签名审计报错**<br>`native/core/src/task_domain/normalize.rs:352-366`<br>`native/core/src/task_domain/air.rs:203-224`<br>`native/gateway/src/app/air_routes.rs:461` | `normalize.rs` 白名单漏加会静默丢弃 `assigneeEmployeeId`；员工改名未入 `globalSignature` 会触发 `air_card_cache_mismatch`；`/api/air/page` 网关白名单会丢弃未知 query 参数；新建任务幂等指纹漏含执行人会撞 `idempotency_conflict`。 | 建完整 7 处卡片链路清单；员工表全局版本 `employeesEpoch` 并入 `globalSignature`；`/api/air/page` 白名单与 `Snapshot::page` 同步加 `assignee`；Web/Flutter/后端幂等指纹均纳入 `assigneeEmployeeId`。 |
| **10** | **多机访问与历史员工删除降级**<br>`public/machine-scope.js:18-43`<br>`native/addon/src/orchestration_routes/peer/admission.rs:58-74` | 多电脑靠代理直连目标机，远端机可能无本机员工表；跨机 `new_task` 仅透传 `cli/model/provider/effort`；物理删员工会破坏历史任务展示。 | • 员工实行**软归档（`archivedAt`）**，历史任务永远可解引用；<br>• 任务上冗余轻量 **`assigneeSnapshot: { name, avatar }`**，远端机/旧版机缺员工表时仍可正常渲染微章；<br>• 跨机 `new_task` 传 `assigneeEmployeeId` 时由目标机校验存在性，不存在明确报错不静默错绑。 |
| **11** | **用量统计 `role` 语义冲突**<br>`native/addon/src/role_token_tracker.rs:419-457`<br>`native/gateway/src/app/token_usage_by_role.rs:48-74` | `token_by_role.json` 的 `role` 键指 `main/sub/aux` 执行槽位，非角色/员工，且不存 `sessionId/taskId` 无法事后回算。 | **绝不篡改既有 `token_by_role`**；旁路新增 `employee_token_usage`（键 `day → employeeId → providerId/model`）与 `/api/token-usage/by-employee`，在每次 usage 落盘瞬间捕获当前 `assigneeEmployeeId` 快照。 |
| **12** | **五大硬性 CI 门禁红线**<br>`scripts/check-source-line-budget.js`<br>`tests/test-node-surface-ledger.js`<br>`tests/test-air-manage-shell.js:45-56` | `public/air.js` 当前 **2999 行（余量 0）**、`air_tasks_view.dart` 余量仅 142 行；**Node Express 禁增任何路由/中间件**；`test-air-manage-shell.js` 精确断言 17 项视图；`i18n-catalog.js` 有精确字节棘轮。 | • 后端存储用独立 **`employees.sqlite`** 登记至 `native/addon/src/app_paths.rs` `STATE_FILES`，全部 API 写进 Rust `native/gateway/src/app/employees.rs`（避开 Node 禁增门禁与 `task_store` schema 耦合）；<br>• 前端拆新文件 `public/air-employees.js` / `public/air-employee-picker.js` 与 Flutter 独立 Screen，**绝不撑爆 `air.js`**；<br>• 同步更新 `i18n` 棘轮、`test-air-manage-shell.js` 与 `tests/test-tiers.json`。 |

---

## 3. 核心数据模型与接口契约（全 Rust 实现）

### 3.1 独立权威库：`employees.sqlite`（`MULTICC_DATA_DIR/employees.sqlite`）

路径在 `native/addon/src/app_paths.rs` 的 `STATE_FILES` 登记为 `employeesDb`。核心表结构如下：

```sql
CREATE TABLE employees (
  id                TEXT PRIMARY KEY,          -- "emp_<ulid/16hex>"
  name              TEXT NOT NULL,             -- <= 40 UTF-16
  avatar            TEXT NOT NULL DEFAULT '👤',-- emoji 或图标标识
  title             TEXT NOT NULL DEFAULT '',  -- 岗位头衔，<= 80 UTF-16
  department        TEXT NOT NULL DEFAULT '',  -- 部门分组（可选）
  role_prompt       TEXT NOT NULL DEFAULT '',  -- 岗位人设与 SOP，<= 32000 UTF-16（为任务附加角色留余量）
  default_dir_id    TEXT,                      -- 默认归属目录（可选）
  runtime_json      TEXT NOT NULL DEFAULT '{}',-- 默认 RunConfig：{ cli, provider, providerSelection, model, effort, subagent, unattendedDefault }
  skills_policy     TEXT NOT NULL DEFAULT 'all',     -- 'all' | 'allowlist'
  allowed_skills    TEXT NOT NULL DEFAULT '[]',      -- JSON string[]
  secrets_policy    TEXT NOT NULL DEFAULT 'inherit', -- 'inherit' | 'allowlist'
  allowed_secrets   TEXT NOT NULL DEFAULT '[]',      -- JSON string[]
  resource_locks    TEXT NOT NULL DEFAULT '[]',      -- JSON [{ key, holdOnWaiting, ttlMinutes }]
  version           INTEGER NOT NULL DEFAULT 1,      -- 乐观锁版本号
  created_at        INTEGER NOT NULL,
  updated_at        INTEGER NOT NULL,
  archived_at       INTEGER                          -- 非空即软归档，保留历史任务解析能力
);

CREATE TABLE employees_meta (
  key   TEXT PRIMARY KEY,  -- 'epoch'（任意写操作自增，供 Air 卡片 globalSignature 失效判定）
  value TEXT NOT NULL
);
```

### 3.2 任务扩展字段（兼容所有存量 1000+ 任务）

- **`task-shells.sqlite` (`kind='task'`) 与 `task_board.json`**：
  - `assigneeEmployeeId: Option<String>`（缺省/空 = 普通自由任务）
  - `assigneeSnapshot: Option<{ name: String, avatar: String, title: String }>`（创建/改派时落盘，用于多机无表或归档兜底）
- **Air 卡片 DTO（`native/core/src/task_domain/cards.rs`）**：
  - 透出 `assigneeEmployeeId` 与 `assignee: { id, name, avatar, archived }`（优先读实时员工表，找不到则退回 `assigneeSnapshot`）。
  - `globalSignature` 拼接 `employees_meta.epoch`，员工改名/换头像时自动刷新所有卡片底稿且不触发 `air_card_cache_mismatch`。

### 3.3 第 7 层记忆作用域：`employee`

- **物理路径**：`<MEMORY_STORE_ROOT>/_employees/<employeeId>/MEMORY.md`（及同目录 `*.md` 补充笔记，与 `_machine/` 同级，天然跨项目目录生效）。
- **配额与检索优先级**：
  - 受管写入上限：`65536` bytes（64 KiB），非托管静态快照上限：`2500` chars；
  - `native/core/src/memory_retrieval.rs` 优先级阶梯：
    `pinned_rule (900) > task (400) > employee (280) > shared / machine / cli (100)`；
  - `is_scope_default_indexed`：将 `employee` 纳入冷启动默认索引（仅限 `MEMORY.md` 索引文件），保证指派员工的任务首轮即自带岗位铁律与核心经验。
- **写入与蒸馏规则**：
  - `POST /api/sessions/:id/memory/action` 白名单新增 `"employee"`（校验当前任务/会话存在 `assigneeEmployeeId`，或管理页直接调 `POST /api/employees/:id/memory/action`），跨全目录广播缓存失效；
  - 结单自动蒸馏监听 `task.achieved`，经 `auxQueue` 提取最多 2 条可跨任务复用的方法论/避坑规矩，强制通过 `curated_memory::scan` + `exact_secret` 脱敏后，按设置写入 `MEMORY.md`（或写入待确认队列由用户在任务气泡/员工页一键采纳）。

### 3.4 Rust Gateway HTTP API（`native/gateway/src/app/employees.rs`）

全量走 Rust Gateway 原生路由（遵循既有鉴权与 `api_contract` 错误码规范，不经 Node Express）：

- `GET    /api/employees?includeArchived=0|1` — 返回员工列表（含各自活跃任务数、绑定的定时任务数、个人记忆条目数与 `employeesEpoch`）
- `POST   /api/employees` — 创建员工（校验字段上限、合法锁名与 `role_prompt` 长度）
- `GET    /api/employees/:id` — 单员工详情（含 `MEMORY.md` 摘要、当前占用设备锁状态）
- `PATCH  /api/employees/:id` — 更新档案（带 `expectedVersion` CAS 校验，递增 `employeesEpoch`）
- `POST   /api/employees/:id/archive` / `restore` — 软归档与恢复
- `POST   /api/employees/:id/memory/action` — 直接在员工管理页增删改个人长期记忆（强制 `curated_memory::scan`）
- `POST   /api/employees/:id/locks/release` — 手动强行释放卡死或 `waiting_user` 保持中的设备租约锁
- `GET    /api/token-usage/by-employee?days=7|30` — 按员工维度查询 Token 用量与回合数统计
- **既有接口扩展**：
  - `POST /api/air/tasks`、`POST /api/air/tasks/:id/assign`：接受可选 `assigneeEmployeeId`（改派时递增 `taskRoleEpoch` 并提示用户）；
  - `GET /api/air/page`：白名单新增 `assignee`（支持 `all` | `free` | `emp_<id>`）；
  - `POST/PATCH /api/cron`、`event_rules`、`multicc_router` `new_task`：均增加可选 `assigneeEmployeeId` / `assignee_employee_id`。

---

## 4. 交互与双端（Web + Flutter）最小改动清单

> 交互视觉与体验已由可交互原型定稿，参见 `/artifacts/6cd2927b7403497f/index.html`。

1. **侧栏与导航**：
   - Web：`public/air.html` 在 `控制台` 与 `定时任务` 之间加一行 `data-air-view="employees"`；`public/air-admin.js` 在 `legacyPanels` 与 `nativePanels` 登记 `employees → MultiCCAirEmployees`（仿 `plugins` 不塞进设置中心分组）；`public/air.js` 仅在 `adminHeadings` 补 1 行页头映射（同步精简注释保证不越 3000 行红线）；`native/core/src/static_assets_routes.rs` `ALLOWED_VIEWS` 追加 `"employees"`。
   - Flutter：`air_mobile_shell.dart` 维持底部固定 3 栏不拥挤，将「虚拟员工」挂入侧栏抽屉（`air_sidebar.dart`）、`air_destinations.dart` 与工作台入口，独立新建 `app/lib/screens/air_employees_screen.dart`（不堆入 2857 行的 `air_tasks_view.dart`）。
2. **快捷任务框与指派胶囊**：
   - Web 新建独立模块 `public/air-employee-picker.js`，在 `#quick-task-form` 的 `[＋角色]` 旁提供可选「指派员工」选择器（默认「不指派 · 普通自由任务」）；选中员工时自动填充其默认 CLI/模型与目录，下方展示一行轻量「已挂载装备提示条」（专属 Skills 数、设备锁、个人记忆数）。
   - Flutter 在 `AirQuickComposer` 增加可选 `assigneeEmployeeId`，透传至 `AirService.createTask` 与幂等指纹。
3. **控制台筛选与任务行微章**：
   - 控制台 `controls` 栏追加「按执行人筛选」下拉框（全部 / 仅无主普通任务 / 某员工），复用 `/api/air/page?assignee=...`。
   - Web `taskRow` / 侧栏最近任务 / Flutter `AirTaskTile`：有 `assignee` 时显示紧凑头像+名字微章；普通任务保持原样不加视觉噪音。
4. **任务对话页 `#chat-layer` 的轻度增强**：
   - 仅当任务存在 `assigneeEmployeeId` 时，页头显示员工徽章（点击可跳转该员工档案），助手气泡提供「💡 记入员工记忆」按钮（调 `POST /api/sessions/:id/memory/action` 写 `scope: "employee"`），详情抽屉展示已生效的员工记忆与「同步最新员工档案」入口。

---

## 5. 分阶段实施路线与门禁验收计划

### Phase 1：最小闭环（立住“员工档案 + 指派 + 第 7 层记忆 + Air 筛选”）
- **Rust 后端**：`native/core/src/employee_store/`（SQLite 权威仓储与单元测试）+ `native/gateway/src/app/employees.rs` CRUD + `app_paths.rs` 登记；
- **任务与读模型**：打通 `normalize.rs`、`tasks.rs`、`cards.rs`、`snapshot.rs`、`air.rs`（`employeesEpoch` 签名）、`air_routes.rs` + `query.rs`（`assignee` 过滤）与 4 条衍生继承路径；
- **第 7 层记忆**：打通 `folders.rs` / `retrieval.rs` / `memory_retrieval.rs` / `session_memory_routes.rs` 的 `employee` 作用域（含 `curated_memory::scan` 强制校验与 `taskRoleEpoch` 切换撤回）；
- **前端与 App**：上线 `public/air-employees.js`、`public/air-employee-picker.js`、控制台执行人筛选、任务微章、`#chat-layer` 一键记入员工记忆；同步对齐 Flutter `AirTask`、`AirTaskTile` 与 `AirEmployeesScreen`；
- **门禁**：`cargo test` + `cargo clippy -D warnings` + `npm run test:architecture` + `npm run test:i18n` + `tests/test-node-surface-ledger.js` + `tests/test-air-manage-shell.js` + 新增 `tests/test-air-employees-cdp.js` + `flutter analyze && flutter test`。

### Phase 2：装备生效（技能/密钥白名单 + 设备租约锁 + 结单自动蒸馏）
- **技能白名单**：托管上下文全 CLI 软声明 + `codex_attempt_home.rs` / `agy_accounts.rs` 目录子集软链过滤；
- **密钥白名单**：`applyEnvOverlay` + `envDigest` 哈希联动 + `list_secrets` / `secret_tools` 鉴权；
- **设备互斥锁**：`admission` 持久租约表 + 字典序原子加锁 + `backpressure → outbox.defer` + `waiting_user` TTL 自动释放与手动解锁接口；
- **结单蒸馏**：消费 `task.achieved` 异步入队 `employee_memory_distill`（带安全扫描、脱敏与去重）。

### Phase 3：自动化与组织协同（Cron / Event Rules / Commander / 用量账本）
- **定时与事件**：同步补齐 Gateway `cron_list.rs` + `TaskStore::reserve_schedule_task` + Addon `recurring/binding.rs` + `events.rs` `newSession.assigneeEmployeeId`；
- **Commander 派单**：修复 `dispatch_targeting.rs:296` 空会话早退，注入员工花名册并放行 `new_task.assignee_employee_id`；
- **员工成本账本**：旁路新增 `employee_token_usage` 与 `/api/token-usage/by-employee`，在员工卡片展示近 7/30 天花费。

---

## 6. 已拍板决策（2026-12-01 用户确认）

1. **结单自动蒸馏入库策略 → 方案 A**：`task.achieved` 提炼出的跨任务经验先写入员工「待采纳建议（`employee_memory_suggestions`，状态 `pending`）」，人工一键确认后经 `curated_memory::scan` + 脱敏正式落盘 `memories/_employees/<empId>/MEMORY.md`。
2. **新建任务胶囊处理 → 方案 A**：员工选择器与原有「＋角色」胶囊并列保留；选了员工后自动把员工 SOP 作为首条锁定角色快照，用户仍可额外叠挂临时自定义角色（合计受 8 条 / 40,000 UTF-16 约束）。
3. **首期范围 → 合并提前**：在 Phase 1 中一并实现 **技能白名单过滤**（全 CLI 托管提示词声明 + `codex_attempt_home`/`agy_accounts` 目录级子集软链）与 **外部设备租约互斥锁**（`admission` 持久租约 + 字典序加锁 + `waiting_user` TTL 回收与手动释放）。
