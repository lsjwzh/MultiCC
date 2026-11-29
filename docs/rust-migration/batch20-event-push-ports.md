# 第20批：事件规则与推送运行时迁入 Rust

基线 `89fddd9a6f2f0393e167c00a8e15ba19be62d2e7`。本批整份退役10个生产 Node 文件，共2192行。冻结原件及 SHA-256 位于 `tests/helpers/frozen-runtime-batch20/manifest.json`，只用于测试对照。

| 退役文件 | Rust 所有者（native/addon/src/event_push_ports/） |
| --- | --- |
| src/events/actions.js | actions.rs、actions_webhook.rs |
| src/events/engine.js | engine.rs、engine_rules.rs、engine_chains.rs、engine_run.rs |
| src/events/host.js | host.rs |
| src/events/hub.js | hub.rs |
| src/push/bark-devices.js | bark.rs、bark_transport.rs |
| src/push/business.js | business.rs、business_request.rs、business_receipts.rs |
| src/push/channel-subscriptions.js | channels.rs |
| src/push/fcm-devices.js | fcm.rs |
| src/push/runtime.js | runtime.rs、runtime_classify.rs、runtime_notify.rs、runtime_text.rs |
| src/push/service.js | service.rs、service_send.rs |

Rust 接管事件信封、去重、订阅者快照、规则CRUD、一次性规则关闭、链式动作等待与超时、webhook校验和重试、推送设备与渠道存储、业务通知幂等回执、终端分类代次隔离、通知冷却、文案选择及发送健康统计。

兼容层保留 `src/native/binding.js` 的 Node 专属 DNS/HTTP 流、SDK句柄与应用回调接口；这些接口用于保持 EventEmitter、web-push 进程单例、Promise和对象身份。规则、校验、状态变更和持久化顺序均在Rust。同步 JSON 读取/原子写入沿用原契约，未增加扫描任务，也未声称性能提升。后续原生传输替代对应 Node SDK和流接口并完成行为验收后，可撤掉这些端口。

加载 `eventPushPorts` 只创建工厂；`pushService` 在原启动位置懒创建，晚于 VAPID 配置。cfg/subscriptions/health Map保持身份，Bark/Webhook URL保持热更新。发送成功后回执落盘失败不会再次发送；FCM迟到失效响应只删除匹配旧token及binding的设备。插件渠道不接收cancel_shutdown，也不负责报告自身故障。

整批入口 `npm run test:runtime-batch20`；差分测试使用冻结原件、固定时钟、临时文件、注入传输与内存事件总线，不连接真实推送或运行服务。原有事件/推送测试继续保留，静态路由所有权断言改为检查Rust所有者。新测试登记为core/deterministic，发布清单相应增加1项。原生缓存探针要求 `eventPushPortsApi`，避免加载旧addon；运行写入锚点已登记。

Bark URL 修改调用实际 setter，保持路径、查询和片段规范化。FCM 差分在验证 UUID 格式、同次群发一致及不同次发送不同后，只规范化事件 ID，继续逐字段比较业务结果和替换设备的持久化状态。

本说明描述候选实现，不能代替验收或发布证据。完整门禁共19项：构建、产物刷新、首次来源核验、Node回归、打包、Rust回归、隔离冒烟、行数、写入、测试分级、npm打包、可达盘点、事件/推送/插件/保险箱/任务壳/任务路由六组HTTP差分，以及最终来源核验；全部必须在同一暂存树上完成。实际结果以完整门禁归档和发布回执为准。

| 入口AST可达范围 | 迁前文件/行 | 本批候选文件/行 |
| --- | --- | --- |
| src | 197/62870 | 187/60693 |
| src+server | 198/65765 | 188/63588 |
| all | 199/65886 | 189/63709 |
