"""Required behavior for the product acceptance gate.

Add or update cases/NN.py in the candidate worktree. Its run(ctx) function
exercises the built Rust product against local, synthetic dependencies.
Use each required identifier as a case name or use
`with ctx.case("description", covers=("identifier",)):`.
Use ctx.require() for assertions and ctx.block() for an unavailable
dependency or a scenario that still needs a product contract. Use
ctx.fixture() for loopback HTTP, ctx.http() and wire.WebSocket for requests,
and ctx.restart() for a new process against the same isolated state.
Existing unit tests and differential fixtures can inform assertions.
They do not report acceptance outcomes through this interface.
"""

ITEMS = {
    "01": ("持久化所有权", ("state-write-read", "sqlite-replay-restart", "journal-recovery")),
    "02": ("目录与工作区", ("directory-ensure", "worktree-create-remove")),
    "03": ("会话生命周期", ("session-create-configure", "session-recover-delete")),
    "04": ("任务板与 Air", ("task-plan-owner-search", "air-snapshot")),
    "05": ("WebSocket 聊天", ("chat-connect-resume", "chat-backpressure-broadcast", "chat-slow-subscriber")),
    "06": ("模型进程与 CLI", (
        "cli-launch-protocol", "cli-lifecycle", "codex-exec-protocol",
        "codex-app-server-protocol", "native-cli-relay",
    )),
    "07": ("回合运行时", ("turn-admission-retry", "turn-cancel-hold")),
    "08": ("历史与用量", (
        "history-replay-rotation", "usage-attribution", "history-cross-execution-refresh",
        "terminal-turn-ledger", "terminal-codex-trust",
    )),
    "09": ("持久编排", ("operation-queue-complete", "operation-receipt-restart")),
    "10": ("用户等待与后台结果", ("user-question-answer", "external-detached-restart")),
    "11": ("MCP 派工", ("mcp-dispatch-receipt", "mcp-cancel-idempotency")),
    "12": ("定时任务与辅助执行", ("cron-fire-cancel", "aux-consume")),
    "13": ("账号与凭据", ("oauth-login-isolation", "credential-refresh-restart")),
    "14": ("供应商与额度", ("provider-write-route", "provider-relay-quota")),
    "15": ("鉴权保险箱与分享", ("auth-ticket-reject", "vault-write-restart", "share-scope-revoke")),
    "16": ("跨机器通信", ("machine-pair-transport", "machine-scope-revoke")),
    "17": ("插件常驻生命周期", ("plugin-install-verify", "plugin-start-stop")),
    "18": ("即时通信协议", ("channel-inbound-outbound", "channel-reconnect")),
    "19": ("文档笔记与记忆", ("docs-notes-search", "docs-service-lifecycle", "memory-restart")),
    "20": ("产物服务与文件", ("artifact-transfer", "service-start-download-stop")),
    "21": ("主机文件与资源", ("file-read-scan-deny", "terminal-resource")),
    "22": ("语音网关", ("voice-asr-roundtrip", "voice-session-lifecycle")),
    "23": ("事件与通知", ("event-subscribe-broadcast", "push-state-read")),
    "24": ("Git 与更新", ("git-transaction", "update-release-history")),
    "25": ("电源守护与诊断", ("power-preferences-guard", "host-doctor")),
    "26": ("Electron 桌面", ("desktop-visible-rust-backend",)),
    "27": ("独立发行包", (
        "distribution-inventory", "distribution-launch-restart", "distribution-background-stop",
        "distribution-supervisor-stdin-eof", "distribution-explicit-port-conflict",
    )),
    "28": ("验收与宿主依赖", ("host-restart-audit", "acceptance-evidence")),
}

# Commands available to the isolated product through PATH. An integration case
# can add an executable fixture inside its own directory via Context.expose().
HOST_TOOLS = (
    "bash", "git", "git-lfs", "sh", "env", "cat", "cut", "dirname", "head",
    "id", "mkdir", "mktemp", "pwd", "rm", "sed", "sleep", "tail", "tr", "uname",
)

# Extra roles observed separately from the gateway's PATH. Shell fixtures
# only call these OS tools or binaries created in their own item directory.
HOST_ROLES = {
    "acceptance client": ("Python 3.9+", "ps", "Git"),
    "macOS isolation": ("/usr/bin/sandbox-exec",),
    "Linux isolation": ("bubblewrap", "isolated network and process namespaces"),
    "gateway/process fixtures": ("/bin/sh", "/usr/bin/curl", "/usr/bin/sed"),
    "desktop only": ("packaged Electron and its own runtime", "macOS GUI presentation"),
    "optional external tools": ("third-party CLI/model/real channel absent in acceptance; local fixtures"),
}
