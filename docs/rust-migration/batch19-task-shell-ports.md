# 第 19 批：任务壳编排与代码观察迁入 Rust

基线 `8ca4c88905c52d6c67a7535ee9724711b5d2404e`。本批整份退役 10 个生产 Node 文件，原件共 968 行；源码冻结及 SHA-256 位于 `tests/helpers/frozen-runtime-batch19/manifest.json`。第 17、18 批已发布，不重复计算。本地主线原有两笔设计文档提交及原始历史保留，已整合远端主线 `28165b44c0bbde247dff2630be640158db46c979`。同时保留本地主线 `cffb3113ac31a39c1e6c934c5da507d32499d0cb` 的 detached 回执与 MCP 调用更新；并发主线新增的 CLI 适配与跨机器回执修复计入下方盘点。

| 退役文件 | Rust 所有者 |
| --- | --- |
| `src/workspace/separation-transfer.js` | `native/addon/src/task_shell_ports/transfer.rs` |
| `src/task-shell/artifacts.js` | `native/addon/src/task_shell_ports/artifacts.rs` |
| `src/task-shell/task-first.js` | `native/addon/src/task_shell_ports/first.rs` |
| `src/task-shell/chat-history.js` | `native/addon/src/task_shell_ports/history.rs` |
| `src/task-routing/code-revision.js` | `native/addon/src/task_shell_ports/code_revision.rs` 与 `native/core/src/code_revision/path_observation.rs` |
| `src/task-shell/history-context.js` | `native/addon/src/task_shell_ports/history_context.rs` |
| `src/task-shell/role-bindings.js` | `native/addon/src/task_shell_ports/roles.rs` |
| `src/task-shell/workspace.js` | `native/addon/src/task_shell_ports/workspace.rs` |
| `src/task-shell/store.js` | `native/addon/src/task_shell_ports/store.rs` |
| `src/task-shell/task-index.js` | `native/addon/src/task_shell_ports/index.rs` |

Rust 负责历史归属、快照预算、分页和任务分段索引、产物归属及缓存、角色切换、旧会话领养、工作区迁移和分离、仓储镜像及事务顺序。保留返回值对象身份、同步/Promise 契约、持久化完成后的计数以及失败回滚。迁移每 32 条领养让步一次，索引按 4ms 时间片让步。角色切换在关闭原生会话前后均检查后台写入者。

代码观察的 Git 指令继续通过注入的仓库执行器，保持操作可观察；路径/标记/子模块检查和文件哈希在线程池执行。观察结束再次检查 HEAD 与工作区状态。Windows 路径去除 canonicalize 的扩展前缀，保持 Node 的盘符/UNC 表示和仓库 ID；跨平台字符串用例随整批 Rust 回归执行，不代表已在 Windows 实机验收。Node 仅在 `src/native/binding.js` 提供现有所有者、路径语义、文件存在检查以及尚未迁移的 CLI 状态清理端口。会话持久化和 CLI 所有者迁入 Rust 后撤掉相应接口。这里没有新增 Express 路由，也不操作运行服务。

`npm run test:runtime-batch19` 为整批入口；新差分测试对照冻结原件，现有角色、工作区、分离、任务迁移和版本观察断言保留。原生缓存加载探针要求 `taskShellPortsApi` 和 `taskShellCodePath`，阻止打包时误用旧 addon。运行写入锚点已登记。

验收须同时通过整批构建、回归、HTTP 差分、治理和打包检查。运行结果以同一暂存树的完整门禁归档为准；迁移盘点不能替代通过或发布证明。

入口 AST 盘点（`node --expose-internals scripts/inventory-node-backend.js --reachable-tsv`）：

| 范围 | 迁前文件 / 行 | 候选文件 / 行 |
| --- | --- | --- |
| src | 206 / 63760 | 197 / 62870 |
| src+server | 207 / 66657 | 198 / 65765 |
| all | 208 / 66778 | 199 / 65886 |
