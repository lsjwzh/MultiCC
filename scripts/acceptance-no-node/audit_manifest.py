"""Production behavior required of the 28-item gate and its evidence layout."""

from scope import HOST_ROLES, ITEMS

# These entries describe the target behavior. Cases record the actual
# commands, inputs and outcome at runtime, including unavailable prerequisites.
CONTRACTS = {
    "01": (
        "目录与会话 HTTP 写入、multicc-gateway orchestration-owner",
        "隔离 Git 项目、共享 JSON/SQLite 所有者、跨文件待恢复事务",
        "写后读、冲突批次回滚、重启读回、事务日志重放并清除",
    ),
    "02": (
        "POST /api/directories、目录就绪与工作树生命周期路由",
        "系统 Git、隔离仓库和由验收创建的受管分支",
        "登记和重复拒绝，Git 就绪、工作树创建及回收，核对 API 和磁盘",
    ),
    "03": (
        "POST /api/directories/:id/sessions、/api/sessions/:id、/api/v1/sessions/:id",
        "隔离 Git 项目、目录就绪、任务级联和终端删除接线",
        "新建与配置、拒绝非法变更、共享列表、重启读回、删除后重启仍不可读",
    ),
    "04": (
        "/api/task-board/tasks、/api/task-board/search、/api/task-graph、/api/air",
        "隔离项目、任务绑定、员工档案与改派接线",
        "修订冲突拒绝，规划与归属写后查，重启后搜索和 Air 视图对应同一任务",
    ),
    "05": (
        "/ws/chat、会话分享入口",
        "隔离会话、可产生有界大量输出的本地 CLI、快慢两个订阅者",
        "消息与回合 ID 重放、实时广播和会话隔离、慢订阅者触发背压而健康订阅仍继续",
    ),
    "06": (
        "生产聊天与终端入口启动 CLI、app-server 或 exec 协议",
        "每种受支持协议的本地进程夹具和隔离模型端点",
        "初始化、输入输出、线程恢复、取消和进程收理，第三方 CLI 依赖单列",
    ),
    "07": (
        "/ws/chat 上的回合准入、取消与恢复",
        "能触发错误、重试、挂起与恢复的本地 provider",
        "实际回合状态转移、错误关联、重试、取消收尾和后台 hold 后恢复",
    ),
    "08": (
        "/api/sessions/:id/history、/api/sessions/:id/turn-ledger、/api/token-usage/*",
        "真实回合及其用量输出、可重现的归档轮转触发条件",
        "分页和流事件重放、轮转连续性、重复扣除及模型和代理用量归属",
    ),
    "09": (
        "/api/sessions/:id/scheduled-messages、生产编排及完成回执入口",
        "隔离执行者、可停启的队列持久化和可辨识的任务回执",
        "提交、幂等、排队消费、取消，以及重启后恢复完成状态和回执",
    ),
    "10": (
        "/ws/chat 用户问题、/api/sessions/:id/wait、/api/wait/:id/resolve、run-detached",
        "回环回调、会提出问题的本地 CLI、可控退出的后台命令",
        "问题和答案重放、错误令牌拒绝、重复回调、后台完成投递及消费确认",
    ),
    "11": (
        "生产 MCP 路由的 dispatch_master、dispatch_slave、route_task 和取消",
        "两个隔离会话、可验证调用能力和不外发的本地 CLI",
        "真实派工和目标收件、取消后不执行、幂等、目标隔离及同一回执回流",
    ),
    "12": (
        "/api/cron、/api/cron/:id/run、/api/aux/enqueue、/api/aux/cancel",
        "系统 shell、隔离目录、回环模型服务",
        "定时和手动触发、输出及退出码、日程删除、Aux 消费、取消及重启重放",
    ),
    "13": (
        "/api/agy/accounts、/api/codex/accounts 及生产 OAuth 和续期路径",
        "OpenSSL/curl、隔离账号、回环 TLS/续期夹具、无 Node daemon 的续期调度",
        "身份隔离、回调拒绝、换票和落盘、失败保留、重启后自动续期及删除",
    ),
    "14": (
        "/api/providers、供应商 relay、额度配置及刷新入口",
        "局部供应商配置、带鉴权的回环模型和额度服务",
        "配置读写和重启、实际选路及转发、获取和刷新额度、失败或无权限拒绝",
    ),
    "15": (
        "/api/auth/ws-ticket、/ws/chat、/api/secrets、会话分享入口",
        "合成令牌和凭据、可验证的会话分享范围",
        "无凭据拒绝、一次性票据、保险箱写后读与重启、分享访问及撤销",
    ),
    "16": (
        "/api/machines、自身和授权入口、原生机器通道",
        "两个回环 Rust 实例、合成配对和传输凭据",
        "机器身份持久化、配对、跨机请求往返、范围隔离及撤销后拒绝",
    ),
    "17": (
        "插件目录与安装入口、/api/channels、驻留进程控制",
        "同一候选的插件目录和本地可执行插件、有效及损坏安装包",
        "下载校验、拒绝损坏数据、安装与回滚、真实进程启停和重启",
    ),
    "18": (
        "生产频道配置及微信、飞书、Telegram、Discord、Slack 的原生通道",
        "全回环协议模拟、合成身份及安全的双向事件夹具",
        "收发与回执、重复事件去重、断线重连和失败状态",
    ),
    "19": (
        "/api/docs-registry 及 start、log、stop，/api/directories/:id/memo、"
        "/api/directories/:id/events、/api/sessions/:id/notes、memory 及 memory/action，/api/memory/file",
        "隔离数据与记忆根、跨工作区会话及由登记入口启动的回环 HTTP 服务",
        "文档归一化 URL 去重和重启读回，服务 up/down、进程组、真实日志及探测时间持久化，"
        "备忘与笔记事件、显式 taskId 的跨项目隔离、记忆文件原字节读回，"
        "拒绝远端未授权、越界别名和员工记忆写入",
    ),
    "20": (
        "/api/upload、/api/download、/artifacts、/api/service-routes 与服务进程入口",
        "隔离上传/产物目录、可启停的回环服务进程",
        "上传下载和区间字节一致、产物登记并读取、服务启停和重启后发布状态",
    ),
    "21": (
        "/api/files、/api/system/ops-run、扫描、PTY 及 agent 资源入口",
        "隔离目录、文件和本地命令，终端控制夹具",
        "文件实体和大小、扫描结果、越权拒绝、PTY 回显及资源、取消后进程退出",
    ),
    "22": (
        "/api/voice/stt、生产语音会话、ASR 和 ACP 进程入口",
        "短 PCM 音频及本地 ASR/ACP 夹具",
        "音频到文本、会话连接和复用、终止与子进程清理",
    ),
    "23": (
        "/api/events/test、/api/events/recent、事件订阅、/api/push/subscribe",
        "隔离连接及回环推送交付端点",
        "实际订阅广播和断线补发、通知已读、推送订阅指纹及重启持久化",
    ),
    "24": (
        "/api/git/log、/api/sessions/:id/{merge-status,merge,sync}、/api/update、/api/update/status、/api/apk-info",
        "隔离 Git 仓及工作树、回环发布源、--package 指向同候选独立包的实际解压目录",
        "真实提交、合并祖先、冲突回滚与备份引用、校验及包布局失败后保留原安装、重启读回、APK Range",
    ),
    "25": (
        "/api/host/battery、/api/settings/power 及子路由、/api/system/env-doctor 及查询和取消",
        "隔离 pmset、凭据及 Agent 命令夹具，回环 Aux 供应商",
        "电源偏好校验和持久化、守护触发与重新启用、本机权限拒绝、"
        "诊断运行中复用、完成、取消与失败；网关停机和宿主进程审计在第 28 项",
    ),
    "26": (
        "正式 Electron 包内可执行文件、真实 BrowserWindow、/api/restart",
        "GUI、--desktop、与 --gateway 哈希相同的包内 Rust、桌面重启接线",
        "可见窗口与 IPC、认证拒绝与接受、Rust 子进程、重启前后业务读回和退出清理",
    ),
    "27": (
        "发行包 ./multicc start -f / status --json / stop、包内 Rust 网关",
        "--package 与 --archive、同一候选网关、系统 shell",
        "归档完整性和宿主库存、正式入口启动、真实读写、停启后仍可读及退出清理",
    ),
    "28": (
        "multicc-gateway serve --no-node、生产服务管理与日志入口",
        "候选 Rust 程序、隔离 PATH、实际请求和审计文件",
        "原生进程重启和隔离状态往返、拒绝响应、候选与命令/退出/原始证据可追溯",
    ),
}


def manifest(checkout, entry_argv, deadlines, requested):
    if CONTRACTS.keys() != ITEMS.keys():
        raise ValueError("production acceptance manifest and item requirements disagree")
    result = []
    for item, (scope, required) in ITEMS.items():
        entrypoints, prerequisites, assertions = CONTRACTS[item]
        base = f"<output>/{item}"
        arguments = ["--gateway", "<candidate gateway>", "--candidate", "<candidate SHA>",
                     "--item", item, "--output", "<new output>"]
        if item == "26":
            arguments += ["--desktop", "<candidate desktop executable>"]
        if item == "27":
            arguments += ["--package", "<extracted release>", "--archive", "<release archive>"]
        result.append({
            "item": item,
            "scope": scope,
            "source": f"scripts/acceptance-no-node/cases/{item}.py",
            "requiredCases": list(required),
            "productionEntrypoints": entrypoints,
            "prerequisites": prerequisites,
            "assertions": assertions,
            "operatorCwd": str(checkout),
            "argvTemplate": [*entry_argv, *arguments, "--deadline", str(deadlines[item])],
            "workerCwd": base,
            "evidence": {
                "result": f"{base}/result.json",
                "worker": f"{base}/worker.log",
                "events": f"{base}/events.jsonl",
                "processLogs": f"{base}/*.log",
                "rawHttp": f"{base}/http/",
            },
        })
    return {
        "recordType": "acceptance-plan",
        "requested": list(requested),
        "hostRoles": HOST_ROLES,
        "supportingChecks": {
            "unitAndNodeDifferential": "独立证据，不计入生产通过数",
            "compatibilitySmoke": "scripts/smoke-no-node-gateway.sh 的 503 预期只用于兼容期检查",
            "fixtureBoundary": "账号/渠道/模型通过回环夹具模拟供应商，受测进程仍走正式 Rust 产品入口",
        },
        "items": result,
    }
