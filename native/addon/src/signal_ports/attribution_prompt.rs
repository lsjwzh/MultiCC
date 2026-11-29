//! Prompt assembly uses the same ordered, bounded candidates as the baseline.
use super::{attribution::directories, attribution_prompt_text as txt, util::*};
pub(super) fn system<'a>(p: L<'a>, d: L<'a>) -> Result<L<'a>> {
    let recent = with_default(d.get(c"recentTasks")?, array(p)?)?;
    let related_tasks = with_default(d.get(c"relatedTasks")?, array(p)?)?;
    let current_id = with_default(d.get(c"currentTaskId")?, null(p)?)?;
    let provisional = with_default(d.get(c"provisionalTaskId")?, null(p)?)?;
    let locked = with_default(d.get(c"identityLocked")?, flag(p, false)?)?;
    let known = if recent.get(c"length")?.truthy()? {
        join(task_rows(p, recent, false)?, "\n")?
    } else {
        text(p, "- 无")?
    };
    let related = if related_tasks.get(c"length")?.truthy()? {
        cat(p, &[text(p, "\n\n内容相关任务（按最新一轮内容从整个任务板和全部历史对话里检索出来的历史任务；括号里是命中的原文片段，只说明内容相关，不证明是同一个任务）：\n")?, join(task_rows(p, related_tasks, true)?, "\n")?])?
    } else {
        text(p, "")?
    };
    let identity = if locked.truthy()? {
        cat(
            p,
            &[
                text(p, "任务身份已由明确任务卡或 #CODE 锁定为 ")?,
                current_id,
                text(
                    p,
                    "；输出 relation=same、该 taskId、relatedTaskId=null，只精炼名称与阶段。",
                )?,
            ],
        )?
    } else if provisional.truthy()? {
        cat(p, &[provisional, text(p, " 是本轮候选 ID：若目标不同输出 relation=new/taskId=null（候选 ID 会升格）；若新任务由某个旧任务衍生或与其属于同一工作主题，把该旧 ID 填入 relatedTaskId；若完全无关则 relatedTaskId=null。若是同一任务续作，relation=same 必须选择最近任务（或内容相关任务）中另一个既有 canonical taskId，relatedTaskId=null。")?])?
    } else {
        text(p, "")?
    };
    let identity_line = if identity.truthy()? {
        cat(p, &[text(p, "\n")?, identity])?
    } else {
        text(p, "")?
    };
    let rows = directories(p, with_default(d.get(c"directories")?, array(p)?)?)?;
    let current_dir = trim(with_default(d.get(c"currentDirId")?, null(p)?)?)?;
    let directory_rule = if length(rows)? > 0 {
        let entries = array(p)?;
        for i in 0..length(rows)? {
            let dir = rows.element(i)?;
            push(
                entries,
                cat(
                    p,
                    &[
                        text(p, "- ")?,
                        dir.get(c"id")?,
                        text(p, ": ")?,
                        or(dir.get(c"name")?, text(p, "（未命名）")?)?,
                        if dir.get(c"tail")?.truthy()? {
                            cat(p, &[text(p, "（")?, dir.get(c"tail")?, text(p, "）")?])?
                        } else {
                            text(p, "")?
                        },
                        text(
                            p,
                            if dir.get(c"id")?.equals(current_dir)? {
                                "（当前）"
                            } else {
                                ""
                            },
                        )?,
                    ],
                )?,
            )?;
        }
        cat(p, &[text(p, "\n\n已注册目录（id: 名称（路径末段））：\n")?, join(entries, "\n")?,
            text(p, "\n\n判断目录：只有本轮明确属于另一个已注册目录（例如代码/交付物属于另一个项目仓库）时，才填 directoryHint={\"dirId\":\"清单里的某个 id\",\"reason\":\"一句话说明为什么更适合该目录\"}；拿不准必须填 null。不得指向当前目录")?,
            if current_dir.truthy()? { cat(p, &[text(p, "（")?, current_dir, text(p, "）")?])? } else { text(p, "")? },
            text(p, "，dirId 必须来自上面的清单。只有")?,
            text(p, if with_default(d.get(c"firstTurn")?, flag(p, false)?)?.truthy()? { "relation=new 或本轮是首轮工作" } else { "relation=new" })?,
            text(p, "时才产出；同一任务续作一律填 null。这只是给用户的迁移建议，不会自动移动任务。")?])?
    } else {
        text(
            p,
            "判断目录：本轮没有可用的目录清单，directoryHint 一律填 null。",
        )?
    };
    let related_rule = if related_tasks.get(c"length")?.truthy()? {
        text(p, txt::RELATED_RULE)?
    } else {
        text(p, "")?
    };
    cat(
        p,
        &[
            text(p, txt::MAIN_0)?,
            text(p, txt::STATE_RULE)?,
            text(p, txt::MAIN_1)?,
            known,
            text(p, txt::MAIN_2)?,
            related,
            text(p, txt::MAIN_3)?,
            related_rule,
            text(p, txt::MAIN_4)?,
            or(current_id, text(p, "无")?)?,
            text(p, txt::MAIN_5)?,
            identity_line,
            text(p, txt::MAIN_6)?,
            text(p, txt::NAME_RULE)?,
            text(p, txt::MAIN_7)?,
            text(p, txt::GOAL_STATE_RULE)?,
            text(p, txt::MAIN_8)?,
            text(p, txt::RELEVANCE_RULE)?,
            text(p, txt::MAIN_9)?,
            directory_rule,
            text(p, txt::MAIN_10)?,
        ],
    )
}
fn task_rows<'a>(p: L<'a>, tasks: L<'a>, evidence: bool) -> Result<L<'a>> {
    let out = array(p)?;
    for i in 0..length(tasks)? {
        if !own(tasks, num(p, i as f64)?)? {
            push(out, text(p, "")?)?;
            continue;
        }
        let task = tasks.element(i)?;
        push(
            out,
            cat(
                p,
                &[
                    text(p, "- ")?,
                    task.get(c"taskId")?,
                    text(p, ": ")?,
                    or(task.get(c"taskName")?, text(p, "（名称待提取）")?)?,
                    if evidence && task.get(c"snippet")?.truthy()? {
                        cat(p, &[text(p, "（")?, task.get(c"snippet")?, text(p, "）")?])?
                    } else {
                        text(p, "")?
                    },
                ],
            )?,
        )?;
    }
    Ok(out)
}
