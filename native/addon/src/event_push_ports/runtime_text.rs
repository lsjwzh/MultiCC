//! Classifier copy and privacy filtering, preserving UTF-16 slicing at the API.
use super::util::*;
pub(super) const ANSI: &str =
    r"\x1b(?:\[[0-9;?]*[a-zA-Z~]|\][^\x07]*(?:\x07|\x1b\\)|[()][AB012]|.)";
pub(super) fn strip(v: L<'_>) -> Result<L<'_>> {
    replace(
        replace(string(or(v, text(v, "")?)?)?, ANSI, "g", "")?,
        r"[\x00-\x08\x0b\x0c\x0e-\x1f]",
        "g",
        "",
    )
}
pub(super) fn redact(v: L<'_>) -> Result<L<'_>> {
    let mut v = strip(v)?;
    for (pattern, flags, replacement) in [
        (r"(\bBearer\s+)[^\s,;]+", "ig", "$1[REDACTED]"),
        (
            r"([?&](?:token|access_token|api_key)=)[^&#\s]+",
            "ig",
            "$1[REDACTED]",
        ),
        (
            r###"((?:[A-Z0-9_]*(?:TOKEN|SECRET|PASSWORD|PASSWD|API_KEY)|authorization)\s*(?:[:=]|\bis\b)\s*)["']?[^\s,"';]+"###,
            "ig",
            "$1[REDACTED]",
        ),
        (
            r"\b(?:sk|gh[pousr])[-_][A-Za-z0-9_-]{8,}\b",
            "g",
            "[REDACTED]",
        ),
        (r"/Users/[^/\s]+", "g", "~"),
        (r"/home/[^/\s]+", "g", "~"),
    ] {
        v = replace(v, pattern, flags, replacement)?;
    }
    Ok(v)
}
pub(super) fn prompt(p: L<'_>) -> Result<L<'_>> {
    cat(
        p,
        &[
            text(
                p,
                r###"你是一个意图分析器。下面是一个命令行 AI 编码助手(Claude Code / Codex)终端会话的最近输出。请严格输出三行：
先读进度与状态：从下面的终端输出里把"当前任务"的进度与状态读出来，不要只看最后一行——① 进度：用户提的要求逐条对照，哪些已经落地、哪些做了一半、哪些只说了要做；② 状态：眼下卡在谁身上（还在做 / 已正常收尾 / 等用户拿主意 / 等后台任务或回调 / 被故障截断）。第2行就是这份读数的结论。
第1行：当前任务目标 —— 动词+对象，说清"要做成什么"，必须可验证（如"把登录页改成暗色主题"）；用户提了多个要求时要全部覆盖。只写做完后的可观察结果，不写过程/手段。如果没有任务则输出「—」。
第2行：当前阶段，必须是以下五个词之一：规划中 / 实现中 / 验证中 / 收尾中 / 已完成
       把第1行的要求逐条对照输出内容：还有一条没落地（没做、做了一半、只说了要做、结果没验证过）就不能判「已完成」。只是回到提示符、只是收尾、只是把问题抛回给用户，都不算「已完成」。「已完成」= 目标达成，是唯一表示"这件事做完了"的阶段。
第3行：仅一个字母，表示当前状态——
  D = 本轮执行成功（终端回到空闲提示符、汇报结果后正常收尾；只描述本轮结果，不代表任务板任务已完成）
  C = AI 应继续（任务还没做完，但可以直接接着跑，不需要用户操作；没有反问/等待迹象）
  W = 正在等待用户回复、确认或选择（如 y/n、Allow/Deny、编号选项、问题待答）
  B = 正在等待后台任务/子进程/外部数据返回后才能继续（如 Monitor 监控进度、nohup 后台跑、等部署/API）
  E = API 异常中断（输出末尾出现 "###,
            )?,
            call(
                root(p)?.get(c"apiErrorPolicy")?,
                c"apiErrorSignaturesQuoted",
                &[],
            )?,
            text(
                p,
                r###" 等错误信息，说明 AI 并非正常完成而是被故障截断）

判断时看整体走向：终端回到提示符、汇报结果后没有反问 → D（执行成功）；任务没做完但能接着跑 → C；有明确反问/让用户选 → W。

只输出这三行。不要加序号、解释、引号、空行。

终端输出（尾部）："###,
            )?,
        ],
    )
}
