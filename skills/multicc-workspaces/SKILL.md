---
name: multicc-workspaces
description: MultiCC 工作区约定：worktree 会被休眠回收，被 .gitignore 忽略的文件不可长期存放；共享文件放主仓根目录按用途命名并跨任务读取。
---

# MultiCC 工作区与共享文件约定

每个 chat 会话在自己的 git worktree（`<主仓>/.multicc-worktrees/task-<id>`）里工作。系统会对闲置会话做休眠回收以控制磁盘与 worktree 数量：

- 回收前，未提交的已跟踪改动会自动快照提交到该会话的分支（分支保留，可随时解冻恢复）；
- 但**未跟踪且被 .gitignore 忽略的文件**（典型如 `.env`）git 无法跟踪，回收时会被直接删除，只留审计清单（路径/大小/条数），**不可恢复**。

## 共享文件约定

需要长期存在或跨任务共享的文件：

1. 放在**主仓库根目录**（main checkout，即 `.multicc-worktrees` 的上一级）；
2. 按用途起好名字：`config/dev.env`、`config/prod.env`、`data/<用途>.json` 等；
3. 任何任务会话里直接用主仓绝对路径读取，不复制进 worktree。

worktree 里确需临时环境文件时，用 `ln -s` 指向主仓文件，或启动脚本临时 `cp`，用毕即删。

## 长期后台服务约定

- 临时开发预览可以先在 worktree 里启动服务，并按规则登记进 `/api/docs-registry`（MultiCC 休眠器会自动跳过仍有活跃登记服务或启用服务路由的 worktree，防止目录被抽空导致 404）。
- 但对于**长期运行或经 `/services/<名称>/` 对外发布的服务**，一旦代码合入主仓，**必须从主仓根目录启动并把主仓路径登记为 `cwd`**，避免长期占用临时 worktree。若注册/更新 `service` 时 `cwd` 仍在 `.multicc-worktrees/` 下，`/api/docs-registry` 会返回 `warning` 提示。

详见 [references/shared-files-rule.md](references/shared-files-rule.md)。
