---
name: multicc-artifact
description: multicc 自带「临时产物」技能。把一段 HTML 网页或任意文件发布成一个临时链接，用户在 multicc 聊天里点一下就能打开（网页直接渲染、文件可预览或下载），无需登录、手机经隧道也能开。当你想给用户一个「可视化网页 / 报表 / 图表 / 预览页」，或产出 csv/json/pdf/zip 等文件并给下载链接，或用户说「做个网页给我看」「生成个临时页面/文件」「给我个能打开的链接」时使用。仅用于临时、可丢弃的产物；正式文件请直接写进项目目录。
---

# multicc-artifact

本技能随 MultiCC 分发，已安装的副本通常位于 `~/.agents/skills/multicc-artifact/`。它让你把内容发布成一个**临时链接**交给用户。

运行环境由 multicc 注入：
- `MULTICC_BASE_URL` — multicc 本机 API 地址（默认 `http://127.0.0.1:3000`）
- `MULTICC_ARTIFACTS_DIR` — 服务端解析后的产物目录。省略时使用 `MULTICC_DATA_DIR/artifacts`，两者都省略时使用 `~/.multicc/artifacts`
- `MULTICC_SESSION_ID` — 登记时关联当前会话

原理：内容写到 `MULTICC_DATA_DIR/artifacts/<随机id>/<文件名>`，multicc 服务端在 `/artifacts/<id>/<文件名>` 提供访问。迁移期间服务端仍只读兼容旧的 `~/.multicc/artifacts`。随机 id 本身就是访问凭证（像分享链接），所以链接**免登录**、本机和隧道外网都能打开。产物会在 7 天后自动清理——只用于临时、可丢弃的东西。

（用户在「服务与文档」面板里可以把某条产物标成 🔒 **永久保留**，那样它不再被自动清理、也不会被登记表淘汰；📌 **置顶**只是排序。这是用户的决定，不要把「永久保留」当成发布时的常规选项，默认仍然是临时产物。）

发布前请读取并遵循 [文档与服务登记规则](references/registration-rule.md)。该文件是登记规则的唯一正文来源，也用于 multicc 新项目的共享记忆种子和已有项目的启动补齐；其中包含文档交付动作、服务登记字段及验证方法。

## 工具

技能目录下的 `bin/artifact` 调用 Rust 网关的 `artifact` 子命令。Windows 可用 `bin\artifact.cmd`，也可在 PowerShell 直接运行 `& $env:MULTICC_GATEWAY_BIN artifact file --from .\data.csv`。

已安装的技能可通过 `MULTICC_GATEWAY_BIN` 指定现有网关的完整路径，或从 `PATH` 查找 `multicc-gateway`。随独立包运行时，技能入口会查找包内的 `bin/multicc-gateway`（Windows 为 `bin/multicc-gateway.exe`）。从源码目录运行时，它会查找 `native/target` 下已构建的 `release` 或 `debug` 版本，也支持 `CARGO_TARGET_DIR`。

```bash
# 发布一个网页（HTML）。内容从 stdin 或 --from 文件读取。
echo '<h1>销售周报</h1><p>本周 GMV…</p>' | artifact page --title 周报
artifact page --from /tmp/report.html          # 已是完整 HTML 文件

# 发布一个文件（下载/预览）。--download 让点击直接下载。
artifact file --from /tmp/data.csv --name data.csv --download
cat result.json | artifact file --name result.json

# 管理
artifact list          # 列出现有临时产物
artifact rm <id>       # 删除某个
```

要点：
- `page`：发布 .html，浏览器直接渲染。若传入的是 HTML 片段（没有 `<html>`），脚本会自动套一个带 UTF-8、移动端适配、浅/深色样式的外壳；传入完整 HTML 则原样发布。
- `file`：发布任意文件，浏览器内联预览；加 `--download` 则点链接直接下载。图片类（png/jpg/svg…）也可以选择用图片内联（见下）。
- 多文件网页：命令会打印**素材目录**路径，把 `style.css`、`app.js`、图片等放进同一目录，HTML 里用相对路径（如 `./style.css`）引用即可一起被访问。复用同一目录用 `--id <id>`。
- `--quiet` 只打印产物相对链接。发布后会尝试通过现有文档登记接口记录产物。登记失败时仍生成文件和链接，按登记规则补录。

## 把链接交给用户

命令会打印一条可直接粘贴的 Markdown，**用相对 URL**（如 `/artifacts/<id>/index.html`）。把它放进你给用户的回复里即可：

- 网页 → `[👉 打开网页](/artifacts/<id>/index.html)`
- 文件 → `[⬇️ 下载 data.csv](/artifacts/<id>/data.csv?download=1)`

务必用打印出来的**相对路径**（以 `/artifacts/` 开头），不要用 `http://127.0.0.1:3000/...` 的绝对地址——那样用户在手机/外网点不开。

## 什么时候用哪种方式

- 要给用户**看**一个页面（图表、看板、富文本报表、HTML 预览）→ `artifact page`。
- 要给用户一个**文件**（导出 csv/json、生成 pdf/zip）→ `artifact file`。
- 只是给用户**看一张本地图片**（截图、生成的图）→ 不必用本技能，直接在回复里写 `![说明](图片绝对路径)`，multicc 前端会自动内联显示。
- 是项目里要长期保留的正式文件 → 直接写进项目目录，不要用本技能（产物会被自动清理）。

## 关联中间产物

永久保留会递归保护网页、CSS、JS 等文本中引用的 `/artifacts/<id>/…` 及相对路径所指的产物，同目录素材也一并保留。对于视频源片、原始数据等没有链接出现在最终文件里的中间产物，发布时用 `--related <id1>,<id2>` 显式登记关联（只填写相关产物，不把整个任务的输出无差别关联）。例如 `artifact file --from /tmp/final.mp4 --related source_id,audio_id`。此参数只记录关系，不会自行开启永久保留。
