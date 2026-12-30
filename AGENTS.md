# 项目级开发原则

## 提交与发布说明

- 提交信息和发布说明的语言由用户和项目自行决定，产品及持续集成不强制校验语言；个人需要的约束可自行使用本地 Git hook 等机制。
- 发布说明继续从当前版本的 `CHANGELOG.md` 条目生成；历史 Git 记录不重写。
- 与用户的聊天、进度、报错解释和交付说明使用中文。

## Rust 格式检查

- 改动 Rust 源码或 Rust 测试时，在提交前运行 `cargo fmt --all --manifest-path native/Cargo.toml --check`，与 GitHub Actions 的 Rust kernels 门禁使用同一命令。
- 将同一命令纳入发版预检，检查本次发布候选中的全部 Rust 改动。检查失败时，在专用 worktree 执行 `cargo fmt --all --manifest-path native/Cargo.toml`，审阅差异后重跑格式检查及 `git diff --check`。

## 提交身份

- 本机提交身份由 Git 根据用户自己的设置决定，不在项目或产品中固定个人姓名或邮箱，也不额外校验作者与提交者是否相同。
- 自动提交、合并、初始提交、快照和备份遵循 Git 原生的配置、命令参数和环境变量优先级。Agent 手动提交也遵守用户自己的 Git 设置。
- 已获取的远端默认分支历史保留原有身份，不重写历史。GitHub 推送认证与 Git 提交身份分别管理。

## 内置技能随包发布

- 仓库 `skills/<name>/` 是内置技能的唯一来源：它会随 npm 包、desktop/standalone 打包一起发布，服务启动时由 `installBundledSkills` 覆盖安装到 `~/.agents/skills/`。
- 改动任一 `skills/<name>/` 的内容，必须在同一次提交里把该目录的 `.skill-version`（整数）递增。版本号不变时已安装机器不会更新，改动只留在仓库里；仅改本机 `~/.agents/skills/` 不算交付。
- 新技能目录必须同时带数字型 `.skill-version`，否则永远不会被分发（`tests/test-skill-sync.js` 会红）。

## 后端默认使用 Rust

自 2026-10-22 起，后续新增后端功能以及现有后端代码改进，默认必须使用 Rust；除非有明确的特殊场景，否则不允许继续用 Node.js 实现后端逻辑。最终方向是由 Rust 接管后端，Node.js 仅作为迁移期的兼容层。

- 新增或改进的业务逻辑、数据库读写、任务读模型、缓存、索引和计算逻辑，应在 Rust 中实现。不得仅因现有模块使用 JavaScript、开发方便或熟悉 Node.js 而扩大 Node.js 后端实现。
- Node.js 例外限于确有必要的场景，例如 Node/Electron 专属接口或 SDK 的适配、迁移期间必须保留的调用桥接，以及立即迁移会扩大风险的紧急缺陷修复。例外实现应保持最小范围，不得借桥接层承载新的业务核心。
- 使用例外时，必须在变更说明中写明具体原因、保留的 Node.js 范围及后续迁移条件；不因例外自动增加用户审批流程。
- Rust 通过现有原生模块接口或明确的进程协议接入；耗时计算和文件扫描应异步执行，避免阻塞 Node.js 主线程。
- 此原则不要求立即重写所有存量后端，也不授权直接切换尚未验证的生产逻辑。迁移须验证行为兼容和数据正确性；涉及性能收益时，应与同等优化的 Node.js 基线比较。
- 本原则约束后端产品逻辑；前端 JavaScript、Flutter 客户端及必要的测试、构建工具不因此被要求改用 Rust。测试和构建脚本不得成为绕过原则放置后端业务逻辑的入口。

## macOS MultiCC Agent 签名与远程控制权限（强制）

- 本地编译、服务重启、自动更新和正式发版都必须保护已安装的 `/Applications/MultiCC Agent.app` 的辅助功能与屏幕录制授权。源码哈希、Build 号或图标变化不能单独作为覆盖安装的依据。
- 本地开发优先复用兼容且验签通过的官方预签名 Agent。确需编译时使用稳定的本地开发签名身份（如 Apple Development），不得将正式发布私钥复制到开发环境。Ad-hoc 临时签名仅用于显式选择的隔离测试，不得自动降级使用。
- 复用官方预签名 Agent 的具体流程：从 GitHub Release 下载与当前 `package.json` 版本匹配的 macOS Standalone 包，并用 `SHA256SUMS.txt` 校验压缩包；将包内 `scripts/macos-agent/prebuilt/MultiCC Agent.app` 解到仓库外临时目录；确认 `codesign --verify --strict` 满足 `identifier "com.multicc.agent"` 且 `OU = "ZLU7927WFP"`、Bundle ID 为 `com.multicc.agent`、`Contents/Resources/source.sha256` 与本机 `scripts/macos-agent/agent-build.json` 的 `sourceSha256` 一致；验证通过后以 `MULTICC_AGENT_PREBUILT=<prebuilt 目录> sh scripts/install-agent.sh install` 安装，完成后清理临时文件。验证失败或版本/源码不匹配时不得覆盖已安装 Agent；从 Ad-hoc 切换为正式签名后，须提醒用户在系统设置中移除旧条目并重新授权一次。
- 自动替换前必须验证候选包完整性及签名身份连续性。若旧版为 Ad-hoc 且代码哈希将变化、签名身份将切换（含 Ad-hoc 转正式签名），或无法确认授权可延续，必须保留原应用和运行中的服务，提示风险并由用户手动升级。不得先停服再检查。
- 官方 macOS Desktop 和 Standalone 发布包必须内置完整的 Developer ID 预签名 Agent，校验发布者、Bundle ID、源码摘要和签名完整性。缺包或验签失败必须中止，禁止在用户机器上回退到本地编译或重新签名。
- 升级前后通过 Agent 状态接口核对辅助功能与屏幕录制权限。权限丢失或无法验证时立即告警，说明远程控制和解锁受影响及恢复步骤。修改安装、启动或发布逻辑时，回归验证同身份升级、无证书、临时签名迁移及验签失败场景。

## macOS 后台重启与部署脚本

- 严禁使用 `launchctl submit` 提交任何一次性重启、升级、部署或自检脚本。macOS 的 `launchctl submit` 默认将作业作为常驻 `KeepAlive` 守护进程拉起，脚本退出后会被 `launchd` 每隔约 10 秒无限重新执行，导致 `com.multicc.server` 陷入重启死循环。
- 需要脱离当前会话后台执行一次性重启（例如 `./multicc restart`）时，优先使用 Python `subprocess.Popen(..., start_new_session=True, stdin=DEVNULL, stdout=log, stderr=STDOUT, close_fds=True)` 或 `nohup ... </dev/null >log 2>&1 &`。
- 若确需通过 `launchd` 脱离进程树，必须显式写入包含 `<key>KeepAlive</key><false/>` 和 `<key>RunAtLoad</key><true/>` 的临时 plist 并用 `launchctl bootstrap` 加载，同时在脚本的 `finally` 中调用 `launchctl bootout` 清理该临时任务及 plist。

## Claude Agent SDK 升级与向后兼容

- 每次升级 `@anthropic-ai/claude-agent-sdk` 及 Rust `claude_lane` 协议基线（`SDK_VERSION` / `SUPPORTED_CLI_VERSION`）时，必须保证至少向后兼容到距升级日期 **3 个月前** 的 Claude Code CLI 版本，不得只按最新单一版本硬切。
- 升级前需对比目标版本与至少 3 个月前历史版本的 `sdk.mjs` / `sdk.d.ts`（CLI flag、环境变量、控制请求及 `control_response` 信封差异），同步维护 `native/core/src/claude_lane.rs` 中的 `MIN_SUPPORTED_CLI_VERSION` 与 `PeerProtocol` 运行时版本/能力协商降级（在 `initialize` 应答与 `system/init` 兜底中识别对端版本和 `capabilities`，对新字段与新控制请求做门控）。
- 同步更新 `docs/claude-lane-protocol.md` 的兼容性复测记录，并补充覆盖 3 个月旧版 CLI 的 Rust 单元测试与 `claude_process` 集成测试。

## 前端 Demo 与页面预览发布

- 需要向用户提供前端/交互 Demo、报表、图表或临时 HTML 预览页时，优先使用 `multicc-artifact` 技能（`artifact page` / `artifact file`）发布到 MultiCC，并在回复中提供其输出的相对路径链接（`/artifacts/<id>/...`）。
- 禁止输出模型平台自带的原生预览卡片或内部占位符链接（如 `googleusercontent.com/immersive_entry_chip/...`），MultiCC 客户端无法解析此类卡片。
- 若需演示接通真实后端的动态页面，请启动本地预览服务并按 `multicc-service-publish` 与文档登记规则处理。
