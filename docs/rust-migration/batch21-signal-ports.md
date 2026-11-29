# 第21批：触发器、活性监视器和事件通知宿主迁入 Rust

基线 `e0812edcfff698f40c5ea3007b10d04f3d192f01`。本批退役以下10个生产 Node 文件，共2743行；基线原件与 SHA-256 位于 `tests/helpers/frozen-runtime-batch21/manifest.json`，仅用于测试。

| 退役文件 | Rust 所有者（native/addon/src/signal_ports/） |
| --- | --- |
| src/routes/push-host.js | push_host.rs |
| src/triggers/index.js | triggers.rs、trigger_policy.rs、trigger_resources.rs |
| src/classify/task-attribution.js | attribution.rs、attribution_retrieval.rs、attribution_prompt.rs |
| src/classify/aux-run-log.js | aux_log.rs |
| src/liveness/runtime.js | liveness.rs |
| src/chat/process-watchdog.js | processing.rs、watchdog.rs |
| src/chat/stalled-turn-recovery.js | stalled.rs、watchdog.rs |
| src/chat/provider-log-watchdog.js | provider.rs、provider_text.rs、provider_tail.rs |
| src/routes/events-host.js | events_host.rs |
| src/annotation-live.js | annotation.rs |

事件/推送目录已在第20批退役，此批覆盖其可达上游与宿主端口。Rust 负责触发器校验、后台资源生命周期、延迟触发和持久化顺序；默认静默观察、死进程两次确认、恢复问题等待以及当前回合日志关联仍为独立策略。任务归属提示词的静态正文逐字保留，候选检索、目录建议边界和历史解析兼容均转入 Rust。

提供方日志尾部读取在 Rust 工作线程执行，返回后复核会话、回合与 runner 身份，迟到结果不得修改新回合。原有同步注入读取接口用于确定性测试。未以静默或缺少网络信号作为默认取消活跃回合的依据。

Node 例外限于 `src/native/binding.js` 提供的 Node/Electron SDK、文件系统、计时器、EventEmitter、宿主回调和进程句柄。N-API 保留 Promise 顺序、Map与对象身份、JS正则和UTF-16语义；业务决策不留在桥接层。现有小文件日志追加/轮转及配置读取沿用同步契约，未增加目录扫描。后续替换相应SDK、进程和运行时句柄并通过等价验证后可撤掉端口；本批不声称性能提升。

`npm run test:runtime-batch21` 包含冻结基线差分和既有行为测试，覆盖回滚、持久化先后、迟到回调、提示词字节、检索分数阈值、目录白名单、UUID之外的业务数据、探针选择和日志脱敏。差分使用固定时钟、注入句柄和隔离临时目录，不访问生产服务或用户数据。生产、测试和HTTP差分引用均改走 `signalPorts`，原生缓存探针要求新的接口，旧JS删除进入索引以供打包门禁核对。

宿主回调同步抛错时，Rust 必须先取出并清除挂起的 JavaScript 异常，再访问 N-API 构造日志字段；路径事件先保留会话标识。冻结基线差分覆盖根目录、watch、路径转换、cron、同步/异步关闭、stop、后台/延迟/回合结束触发的失败，以及日志目录创建失败；逐项核对原错误、脱敏、事件类别与资源释放。

候选实现必须在同一暂存树完成19项门禁：构建、产物刷新、首次与最终产物来源校验、Node、打包、Rust、隔离冒烟、行数、运行写入清单、测试分级、npm打包、可达盘点，以及事件、推送、插件、保险箱、任务壳、任务路由六组HTTP差分。此文不代表门禁通过或已发布；结果以归档和发布回执为准。
