//! CLI for the bundled artifact skill. Files are owned by the local artifact
//! root, and registry metadata goes through the existing HTTP owner.
use multicc_core::{artifact_cleanup::files, artifact_reference::is_artifact_id};
use serde_json::json;
use std::{
    env, fs,
    io::{self, IsTerminal, Read, Write},
    path::{Component, Path, PathBuf},
    time::{Duration, UNIX_EPOCH},
};

const USAGE: &str = "multicc-artifact — 发布临时网页 / 临时文件

用法:
  artifact page [--name index.html] [--from FILE] [--id ID] [--title TITLE] [--quiet]
  artifact file [--name NAME] [--from FILE] [--id ID] [--title TITLE] [--download] [--quiet]
  artifact list
  artifact rm <id>

省略 --from 时从 stdin 读取。--related ID1,ID2 记录关联产物。
--quiet 只输出 /artifacts/ 开头的相对链接。
";

const HTML_START: &str = r#"<!DOCTYPE html>
<html lang="zh"><head>
<meta charset="UTF-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
"#;

const HTML_STYLE: &str = r#"<style>
  body{font-family:system-ui,-apple-system,"Segoe UI",Roboto,"PingFang SC","Microsoft YaHei",sans-serif;
    line-height:1.65;max-width:860px;margin:0 auto;padding:24px;color:#1f2328;background:#fff}
  @media(prefers-color-scheme:dark){body{background:#0d1117;color:#c9d1d9}a{color:#58a6ff}}
  img{max-width:100%}table{border-collapse:collapse}th,td{border:1px solid #d0d7de;padding:6px 10px}
  code,pre{background:#f6f8fa;border-radius:6px}pre{padding:12px;overflow:auto}code{padding:2px 5px}
</style></head>
<body>
"#;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Page,
    File,
}

impl Kind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Page => "page",
            Self::File => "file",
        }
    }
}

#[derive(Default)]
struct Flags<'a> {
    name: Option<&'a str>,
    from: Option<&'a str>,
    id: Option<&'a str>,
    title: Option<&'a str>,
    related: Option<&'a str>,
    quiet: bool,
    help: bool,
}

impl<'a> Flags<'a> {
    fn parse(args: &'a [String]) -> Result<Self, String> {
        let mut flags = Self::default();
        let mut args = args.iter().map(String::as_str);
        while let Some(arg) = args.next() {
            let slot = match arg {
                "--name" => &mut flags.name,
                "--from" => &mut flags.from,
                "--id" => &mut flags.id,
                "--title" => &mut flags.title,
                "--related" => &mut flags.related,
                "--quiet" => {
                    flags.quiet = true;
                    continue;
                }
                "-h" | "--help" => {
                    flags.help = true;
                    continue;
                }
                // The formatted file link already carries ?download=1.
                "--download" | "--dl" => continue,
                _ => return Err(format!("未知参数 {arg}")),
            };
            *slot = Some(args.next().ok_or_else(|| format!("{arg} 缺少参数值"))?);
        }
        Ok(flags)
    }
}

fn env_value(key: &str) -> Option<std::ffi::OsString> {
    env::var_os(key).filter(|value| !value.is_empty())
}

fn absolute_path(cwd: &Path, raw: impl AsRef<Path>) -> Result<PathBuf, String> {
    let absolute = std::path::absolute(cwd.join(raw)).map_err(|error| error.to_string())?;
    let mut resolved = PathBuf::new();
    for component in absolute.components() {
        if component == Component::ParentDir {
            resolved.pop();
        } else {
            resolved.push(component.as_os_str());
        }
    }
    Ok(resolved)
}

fn artifact_root(cwd: &Path) -> Result<PathBuf, String> {
    if let Some(root) = env_value("MULTICC_ARTIFACTS_DIR") {
        return absolute_path(cwd, root);
    }
    if let Some(root) = env_value("MULTICC_DATA_DIR") {
        return Ok(absolute_path(cwd, root)?.join("artifacts"));
    }
    let home = env::home_dir().ok_or("无法确定本机用户目录")?;
    absolute_path(cwd, home.join(".multicc").join("artifacts"))
}

fn basename(value: &str) -> &str {
    let separator = |c| c == '/' || cfg!(windows) && c == '\\';
    let value = if cfg!(windows)
        && value
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphabetic)
        && value.as_bytes().get(1) == Some(&b':')
    {
        &value[2..]
    } else {
        value
    };
    value
        .trim_end_matches(separator)
        .rsplit(separator)
        .next()
        .unwrap_or_default()
}

fn safe_name(value: &str, fallback: &str) -> String {
    let value = basename(value);
    if value.is_empty() {
        return fallback.to_owned();
    }
    // The previous filename filter replaced one UTF-16 code unit at a time.
    value
        .encode_utf16()
        .map(|unit| {
            let ascii = u8::try_from(unit).ok();
            match ascii {
                Some(byte) if byte.is_ascii_alphanumeric() || b"._-".contains(&byte) => {
                    char::from(byte)
                }
                _ => '_',
            }
        })
        .collect()
}

fn has_extension(name: &str, candidates: &[&str]) -> bool {
    name.rsplit_once('.').is_some_and(|(_, extension)| {
        candidates
            .iter()
            .any(|candidate| extension.eq_ignore_ascii_case(candidate))
    })
}

fn read_source(from: Option<&str>) -> Result<Box<dyn Read>, String> {
    if let Some(path) = from.filter(|path| !path.is_empty()) {
        let source = fs::File::open(path)
            .map_err(|error| format!("读取 --from 文件 {path} 失败 ({error})"))?;
        return Ok(Box::new(source));
    }
    if io::stdin().is_terminal() {
        return Err("缺少内容，用 --from <文件> 或通过 stdin 管道传入".into());
    }
    Ok(Box::new(io::stdin()))
}

fn write_page(mut source: impl Read, mut destination: impl Write, title: &str) -> io::Result<()> {
    let mut bytes = Vec::new();
    source.read_to_end(&mut bytes)?;
    let content = String::from_utf8_lossy(&bytes);
    let document = regex::Regex::new(r"(?i)<html[\s>]|<!doctype").expect("static HTML regex");
    if document.is_match(&content) {
        return destination.write_all(content.as_bytes());
    }
    let title = title.replace(['<', '>', '&'], "");
    write!(
        destination,
        "{HTML_START}<title>{title}</title>\n{HTML_STYLE}{content}\n</body>\n</html>"
    )
}

fn register(
    base: &str,
    cwd: &Path,
    kind: Kind,
    url: &str,
    title: &str,
    related: Option<Vec<&str>>,
) {
    let Ok(registry) = reqwest::Url::parse(base).and_then(|base| base.join("/api/docs-registry"))
    else {
        return;
    };
    if !matches!(registry.scheme(), "http" | "https")
        || !registry.username().is_empty()
        || registry.password().is_some()
    {
        return;
    }
    let units: Vec<_> = title.encode_utf16().take(200).collect();
    let title = String::from_utf16_lossy(&units);
    let mut record = json!({
        "kind": kind.as_str(),
        "title": if title.is_empty() { url } else { &title },
        "url": url,
        "sessionId": env::var("MULTICC_SESSION_ID").unwrap_or_default(),
        "cwd": cwd.to_string_lossy(),
        "source": "agent",
    });
    if let Some(related) = related {
        record["relatedArtifactIds"] = json!(related);
    }
    if let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        runtime.block_on(async {
            let Ok(client) = reqwest::Client::builder()
                .no_proxy()
                .tls_built_in_native_certs(registry.scheme() == "https")
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(3))
                .build()
            else {
                return;
            };
            let _ = client
                .post(registry)
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(record.to_string())
                .send()
                .await;
        });
    }
}

fn publish(cwd: &Path, root: &Path, kind: Kind, flags: Flags<'_>) -> Result<(), String> {
    let related = flags.related.map(|related| {
        related
            .split(',')
            .map(multicc_core::js::string::js_trim)
            .filter(|id| !id.is_empty())
            .collect::<Vec<_>>()
    });
    if related.iter().flatten().any(|id| !is_artifact_id(id)) {
        return Err("--related 必须是逗号分隔的产物 ID".into());
    }
    let provided_id = safe_name(flags.id.unwrap_or_default(), "");
    let reuse = !provided_id.is_empty();
    let id = if reuse {
        provided_id
    } else {
        files::publication_id().map_err(|error| error.to_string())?
    };
    let filename = flags.name.filter(|name| !name.is_empty());
    let mut name = match kind {
        Kind::Page => safe_name(filename.unwrap_or_default(), "index.html"),
        Kind::File => {
            let filename = filename.or(flags.from.filter(|path| !path.is_empty()));
            safe_name(
                filename.ok_or("file 模式需要 --name 或 --from 以推断文件名")?,
                "artifact.bin",
            )
        }
    };
    if kind == Kind::Page && !has_extension(&name, &["html", "htm"]) {
        name.push_str(".html");
    }
    let title = flags.title.filter(|title| !title.is_empty());
    let mut source = read_source(flags.from)?;
    files::write_publication(root, &id, &name, reuse, |destination| match kind {
        Kind::Page => write_page(source, destination, title.unwrap_or("临时网页")),
        Kind::File => io::copy(&mut source, destination).map(|_| ()),
    })
    .map_err(|error| format!("写入产物失败 ({error})"))?;

    let url = format!("/artifacts/{id}/{name}");
    let base = env::var("MULTICC_BASE_URL")
        .ok()
        .filter(|base| !base.is_empty())
        .unwrap_or_else(|| "http://127.0.0.1:3000".into());
    let base = base.trim_end_matches('/');
    register(base, cwd, kind, &url, title.unwrap_or(&name), related);
    if flags.quiet {
        println!("{url}");
        return Ok(());
    }
    let dir = root.join(&id);
    let destination = dir.join(&name);
    let link = match kind {
        Kind::Page => format!("[👉 打开网页]({url})"),
        Kind::File
            if has_extension(
                &name,
                &[
                    "png", "jpg", "jpeg", "gif", "svg", "webp", "avif", "bmp", "ico",
                ],
            ) =>
        {
            let path = destination.to_string_lossy();
            let path = if path.contains([' ', '(', ')']) {
                format!("<{path}>")
            } else {
                path.into_owned()
            };
            format!("![{name}]({path})  ·  [⬇️ 下载]({url}?download=1)")
        }
        Kind::File => format!("[⬇️ 下载 {name}]({url}?download=1)"),
    };
    let kind_name = if kind == Kind::Page {
        "网页"
    } else {
        "文件"
    };
    println!("✅ 已发布临时{kind_name}\n相对URL（贴进聊天用这个）: {url}\n完整URL: {base}{url}\n本地路径: {}\n素材目录: {}    ← 再放 css/js/图片到这里，HTML 里用相对路径引用即可\n\n可直接粘贴到聊天回复里:\n{link}", destination.display(), dir.display());
    Ok(())
}

fn list(root: &Path) -> Result<(), String> {
    let rows = match files::list(root) {
        Ok(rows) => rows,
        Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(error) => return Err(format!("读取产物目录失败 ({error})")),
    };
    if rows.is_empty() {
        println!("（暂无临时产物）");
    }
    for row in rows {
        let modified = row.modified.and_then(|time| {
            let millis = match time.duration_since(UNIX_EPOCH) {
                Ok(duration) => duration.as_secs_f64() * 1000.0,
                Err(error) => -error.duration().as_secs_f64() * 1000.0,
            };
            multicc_core::js::date_to_iso_string(millis)
        });
        let stamp = modified
            .as_deref()
            .and_then(|time| time.get(..16))
            .unwrap_or_default()
            .replace('T', " ");
        println!("{}  [{}]  {}", row.id, stamp, row.files.join(", "));
    }
    Ok(())
}

fn command(args: &[String]) -> Result<(), String> {
    let (verb, flags) = match args.split_first() {
        Some((verb, flags)) if !matches!(verb.as_str(), "help" | "--help" | "-h") => {
            (verb.as_str(), flags)
        }
        _ => {
            print!("{USAGE}");
            return Ok(());
        }
    };
    let cwd = env::current_dir().map_err(|error| error.to_string())?;
    let root = artifact_root(&cwd)?;
    match verb {
        "page" | "file" => {
            let flags = Flags::parse(flags)?;
            if flags.help {
                print!("{USAGE}");
                return Ok(());
            }
            let kind = if verb == "page" {
                Kind::Page
            } else {
                Kind::File
            };
            publish(&cwd, &root, kind, flags)
        }
        "list" => list(&root),
        "rm" => {
            let id = flags
                .first()
                .filter(|id| !id.is_empty())
                .ok_or("用法为 artifact rm <id>")?;
            files::remove(&root, basename(id)).map_err(|error| match error.kind() {
                io::ErrorKind::NotFound => format!("未找到 {id}"),
                _ => format!("删除 {id} 失败 ({error})"),
            })?;
            println!("已删除 {id}");
            Ok(())
        }
        _ => Err(format!("未知命令 {verb}，见 artifact --help")),
    }
}

pub fn run(args: &[String]) -> i32 {
    match command(args) {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("artifact: {error}");
            1
        }
    }
}
