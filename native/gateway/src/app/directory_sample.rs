//! Files written by the sample-workspace endpoint.
use std::{io, path::Path};
use tokio::{fs, io::AsyncWriteExt};

pub(super) const NAME: &str = "MultiCC 入门示例";

pub(super) async fn ensure(root: &Path) -> io::Result<Vec<&'static str>> {
    fs::create_dir_all(root).await?;
    let mut created = Vec::new();
    for &(name, content) in SAMPLE_FILES {
        let path = root.join(name);
        let mut file = match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .await
        {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        };
        if let Err(error) = file.write_all(content.as_bytes()).await {
            let _ = fs::remove_file(&path).await;
            return Err(error);
        }
        created.push(name);
    }
    Ok(created)
}

const SAMPLE_FILES: &[(&str, &str)] = &[
    (
        "README.md",
        r##"# MultiCC 入门示例

这是一个可随时从 MultiCC 移除的安全练习项目，不是正在运行的 MultiCC 源码。

## 推荐的第一条任务

请先查看这个工作区，再由产品、开发和测试角色分工，让欢迎页更适合第一次访问的用户。

## 文件

- `index.html`：欢迎页结构
- `styles.css`：页面样式
- `TASKS.md`：待改进事项
"##,
    ),
    (
        "index.html",
        r##"<!doctype html>
<html lang="zh-CN">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <title>欢迎来到示例工作区</title>
  <link rel="stylesheet" href="styles.css">
</head>
<body>
  <main class="welcome">
    <p class="eyebrow">MULTICC PLAYGROUND</p>
    <h1>把一个想法交给你的 Agent 团队</h1>
    <p>这是一个很小的欢迎页。请让团队分析它，并完成一次安全、可检查的改进。</p>
    <button type="button">开始探索</button>
  </main>
</body>
</html>
"##,
    ),
    (
        "styles.css",
        r##":root { color-scheme: dark; font-family: Inter, system-ui, sans-serif; }
body { margin: 0; min-height: 100vh; display: grid; place-items: center; background: #0d1117; color: #f0f6fc; }
.welcome { width: min(680px, calc(100% - 48px)); }
.eyebrow { color: #3ad6c5; font: 700 12px ui-monospace, monospace; letter-spacing: .14em; }
h1 { margin: 12px 0; font-size: clamp(36px, 8vw, 68px); line-height: 1; }
p { color: #9da7b3; line-height: 1.7; }
button { margin-top: 16px; padding: 12px 18px; border: 0; border-radius: 10px; background: #3ad6c5; color: #07110f; font-weight: 700; }
"##,
    ),
    (
        "TASKS.md",
        r##"# 待改进事项

- 第一次访问的人还不知道点击按钮后会发生什么。
- 页面缺少清晰的完成标准和下一步说明。
- 需要检查键盘操作、颜色对比度和移动端布局。
"##,
    ),
];
