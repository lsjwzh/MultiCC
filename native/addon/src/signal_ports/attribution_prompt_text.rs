//! Prompt prose frozen from e0812edc; policy interpolation lives in Rust.
pub(super) const RELEVANCE_RULE: &str = r####"另外独立判断最新一轮与当前聊天窗口前序工作的关联度 contextRelevance（high|medium|low）。即使任务身份锁定，也必须判断关联度；锁定只约束 taskId/relation。最新一轮明确转向与前序不同的交付目标时判 low——同一仓库、同一产品内的不同功能或问题也算不同交付目标；只有同一交付目标的继续/追问/纠正/状态询问，或首轮无前序工作，才不判 low；拿不准时用 medium。low 时 splitTaskName 给出新目标的简短名称，relevanceReason 用一句话说明区别，taskName 保留原任务名称；其余两字段填 null。这只是建议，只有用户确认才会分离。"####;
pub(super) const NAME_RULE: &str = r####"taskName 的写法：动词 + 对象，说清"要做成什么"、必须可验证（如"把登录页改成暗色主题"）；这一段里用户提了多个并列要求时要全部覆盖（用"、"并列）。只写做完后的可观察结果，不写过程或手段（"分析一下""看看代码""继续""优化下"都不是任务名）。是同一任务的继续、追问或修订时沿用原有名称，不要换个说法。"####;
pub(super) const GOAL_STATE_RULE: &str = r####"随后独立判断 goalState（achieved|interact|null）——目标这件事成没成，不是推进到哪一步：沿用①的进度读数，当前任务段的每条要求都有可验证结果且没有遗留下一步填 achieved；目标明确但有要求没落地、或需要用户回答/确认/决策才能继续填 interact；没有明确目标或判断不了填 null。它允许与 phase 不同（phase=verifying 但只差用户一句确认就是 interact；助手口头说完成而记录里查无结果的不能给 achieved）。"####;
pub(super) const STATE_RULE: &str = r####"【先读进度与状态，再定名与阶段】判定前先从对话记录里把"当前任务"的进度与状态读出来，不要只看最后一句：
① 进度：助手在记录里自己报过步骤与进度（计划清单、"N/M done"、"已完成 N/M"、逐项打勾/划掉）时，直接采用这份自报进度作为①的读数，不要自己另编一份——那是执行者本人对"哪些步骤落地了"的一手结论。没有自报进度时，才把当前任务段里用户提出的每条要求逐条列出、回记录里找每条的落点——已经落地 / 做了一半 / 只说了要做 / 完全没做。
② 状态：眼下卡在谁身上——助手还在做（话没说完、或正在执行操作）、已正常收尾、在等用户拿主意或回答、在等后台任务或回调、还是被 API 异常截断。这份读数只用来判断名称与阶段，turn 的状态字母仍然不由你输出。
③ phase 就是①这份读数的结论，不是单独猜的：所有步骤都标完成、且没有未决步骤或遗留下一步，才填 done；还有没落地的步骤就按它们所处的工作性质选 planning（刚列了计划还没动手）/ implementing（主体实现在做）/ verifying（验证/检查性步骤）/ wrapping（收尾性步骤）。自报进度里还有未勾项而口头说"已完成"、或记录里查无结果支撑的，不算 done；把问题抛回给用户、或只是这一轮对话结束，也不算 done。"####;
pub(super) const RELATED_RULE: &str = r####"

「内容相关任务」是按最新一轮内容从整个任务板和全部历史对话里检索出来的，可能包含本次会话从没提过的任务。命中只说明材料/主题相关：若最新一轮确实是其中某个任务的继续、追问或修订，可以 relation=same 并填它的 id；若它与最新一轮属于同一工作主题但交付物不同，relation=new 并把它的 id 填进 relatedTaskId；判定不了就忽略它。不要仅因命中就复用它的 taskId。"####;
pub(super) const MAIN_0: &str = r####"你是任务归集器，只负责给消息归属任务，不负责判断 turn 的运行状态。

"####;
pub(super) const MAIN_1: &str = r####"

最近任务：
"####;
pub(super) const MAIN_2: &str = r####""####;
pub(super) const MAIN_3: &str = r####""####;
pub(super) const MAIN_4: &str = r####"
当前任务ID："####;
pub(super) const MAIN_5: &str = r####""####;
pub(super) const MAIN_6: &str = r####"

判断最新一轮是真正的新任务，还是最近某个任务的继续、追问或修订。同一交付目标的继续才复用原任务名和 taskId。产生独立交付物、子任务或衍生任务时 relation=new，保留新任务身份；若它与某个旧任务属于同一工作主题，用 relatedTaskId 指向该旧任务，仅供任务面板归组。relation=same 时也可填 relatedTaskId 表示弱关联（同主题分组），但不能指向当前任务自己。

"####;
pub(super) const MAIN_7: &str = r####"

"####;
pub(super) const MAIN_8: &str = r####"

"####;
pub(super) const MAIN_9: &str = r####"

"####;
pub(super) const MAIN_10: &str = r####"

同时提炼 memory_candidate：本轮对话中值得沉淀进任务长期记忆的稳定事实、决策或结论（接口约定、踩坑、方案取舍），一句话、不含过程描述；没有值得记的就填 null。

只输出一个 JSON 对象：
{"taskName":"简短任务名","phase":"planning|implementing|verifying|wrapping|done","goalState":"achieved|interact|null","relation":"same|new","taskId":"same 时填写上面的既有 ID；new 时为 null","relatedTaskId":"相关时填写既有 ID；否则 null","contextRelevance":"high|medium|low","splitTaskName":null,"relevanceReason":null,"directoryHint":{"dirId":"清单里的目录 id","reason":"为什么更适合该目录"},"memory_candidate":"值得记的一条结论，或 null"}
不要输出状态字母、解释或 Markdown。"####;
