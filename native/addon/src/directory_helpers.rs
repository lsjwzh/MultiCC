use crate::host_api::*;
use napi_derive::napi;
use std::path::Path;

const DEV_GUIDE:&str=concat!(
    "macOS 缺少命令行开发者工具（Command Line Tools），系统里的 git 只是个占位程序，所以任何 git 操作都会失败。\n",
    "在终端执行这一句即可（会弹窗，点“安装”等它装完，约几百 MB）：\n",
    "    xcode-select --install\n",
    "装完后用 git --version 验证：能打印版本号就好了，然后回 MultiCC 重新添加这个目录（不用重启服务）。\n",
    "如果你已经装了 Xcode，那只是没选中它：sudo xcode-select --switch /Applications/Xcode.app\n",
    "不想装命令行工具也行：MultiCC 要的只是一个能用的 git。点「免 CLT 安装 Git」，或在终端执行",
    "（约 65 MB，不弹窗、不要 sudo，装到 ~/.multicc/git，MultiCC 自动使用）：\n",
    "    curl -fsSL https://raw.githubusercontent.com/lsjwzh/MultiCC/main/install-git.sh | sh"
);
fn targets<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let opts = default_object(a[0])?;
    let exec = with_default(opts.get(c"execPath")?, p.get(c"process")?.get(c"execPath")?)?;
    let env = with_default(opts.get(c"env")?, p.get(c"process")?.get(c"env")?)?;
    let path = fold_string(exec)?;
    let app = path
        .rsplit_once(".app/Contents/")
        .map(|(parent, _)| format!("{parent}.app"));
    fields(
        p,
        &[
            ("execPath", exec),
            (
                "appBundle",
                match app {
                    Some(a) => text(p, &a)?,
                    None => null(p)?,
                },
            ),
            (
                "desktop",
                flag(p, env.get(c"MULTICC_DESKTOP")?.is_string("1")?)?,
            ),
            (
                "service",
                flag(p, env.get(c"MULTICC_SERVICE")?.is_string("1")?)?,
            ),
            (
                "translocated",
                flag(p, path.contains("/AppTranslocation/"))?,
            ),
        ],
    )
}
fn guidance<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let target = if a[0].undefined()? {
        targets(p, &mut [undef(p)?])?
    } else {
        a[0]
    };
    let mut lines=vec![
        "MultiCC 访问或写入该目录时被拒绝：可能是 macOS 隐私保护，也可能是目录或父目录的文件权限、属主或 ACL 限制。".to_string(),
        "如果目录位于「桌面 / 文档 / 下载 / iCloud 云盘 / 外接磁盘」，请检查 macOS 隐私授权：".into()];
    if target.get(c"translocated")?.truthy()? {
        lines.push(concat!("另外：MultiCC 现在运行在 macOS 的随机只读副本里（AppTranslocation，通常是从「下载」里直接双击运行的后果），",
            "这种状态下任何授权都记不住。先把整个目录移出下载目录，并执行：","xattr -dr com.apple.quarantine \"<安装目录>\"，然后重新启动。").into());
    }
    lines.push("要授权的对象取决于你现在的启动方式：".into());
    lines.push(if target.get(c"service")?.truthy()? {
        format!(
            "· 开机自启（launchd）不会弹窗，只能手动添加这一个二进制：{}",
            fold_string(target.get(c"execPath")?)?
        )
    } else if target.get(c"appBundle")?.truthy()? {
        format!(
            "· 双击 MultiCC.app 启动：给这个 App 授权 —— {}",
            fold_string(target.get(c"appBundle")?)?
        )
    } else if target.get(c"desktop")?.truthy()? {
        format!(
            "· 桌面版：给 MultiCC.app 授权（当前进程 {}）",
            fold_string(target.get(c"execPath")?)?
        )
    } else {
        format!(
            "· 从终端启动：给你的终端 App（Terminal / iTerm）授权，或直接添加这个二进制：{}",
            fold_string(target.get(c"execPath")?)?
        )
    });
    lines.extend([
       concat!("打开「系统设置 → 隐私与安全性 → 完全磁盘访问权限」，点 + 后按 Cmd+Shift+G 粘贴上面的路径；",
          "也可以在终端执行：open \"x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles\"").into(),
       concat!("如果升级前已经授权：macOS 还会校验程序的签名身份和启动来源，路径或版本号相同不代表授权一定适用。",
          "若列表中的旧条目已开启却仍被拒绝，请移除对应的旧条目，再按上面的当前路径重新添加；","终端启动、双击 App 和开机自启的授权对象可能不同。").into(),
       concat!("授权后请完全退出并重新启动 MultiCC，让后台服务重新使用更新后的授权。","最省事的替代方案：把工作目录放在不受保护的位置，例如 ~/working。").into(),
    ]);
    text(p, &lines.join("\n"))
}
fn denied(reason: &str) -> bool {
    let lower = reason.to_ascii_lowercase();
    reason.starts_with("permission-denied: ")
        || [
            "operation not permitted",
            "eperm",
            "unable to get current working directory",
        ]
        .iter()
        .any(|s| lower.contains(s))
}
fn permanent(v: L<'_>) -> Result<bool> {
    if !v.truthy()? {
        return Ok(false);
    }
    let s = fold_string(v)?;
    Ok(s == "home-or-above"
        || s.starts_with("unsuitable: ")
        || s.starts_with("permission-denied: "))
}
fn fix<'a>(p: L<'a>, r: L<'a>) -> Result<L<'a>> {
    if !r.truthy()? {
        return null(p);
    }
    let reason = fold_string(r)?;
    let name = if call(p.get(c"git")?, c"isDeveloperToolsMissingGitError", &[r])?.truthy()? {
        "install-developer-tools"
    } else if denied(&reason) {
        "open-disk-access"
    } else if reason.contains("spawn git ENOENT") {
        "fix-git-missing"
    } else if reason.contains("请设置 user.name 和 user.email")
        || reason.contains("Git 提交身份配置无效")
    {
        "fix-git-identity"
    } else if reason.contains("无法读取 Git 提交身份配置") {
        "fix-git-missing"
    } else {
        return null(p);
    };
    text(p, name)
}
fn friendly<'a>(p: L<'a>, r: L<'a>) -> Result<L<'a>> {
    if !r.truthy()? {
        return text(p, "目录初始化失败");
    }
    let reason = fold_string(r)?;
    if let Some(clean) = reason.strip_prefix("unsuitable: ") {
        return text(p, clean);
    }
    if reason == "home-or-above" {
        return text(p, "不允许选择 $HOME 或更高层目录");
    }
    if reason == "path-missing" {
        return text(p, "目录不存在");
    }
    let message = if call(p.get(c"git")?, c"isDeveloperToolsMissingGitError", &[r])?.truthy()? {
        format!("{DEV_GUIDE}\n原始错误: {reason}")
    } else if denied(&reason) {
        format!(
            "{}\n原始错误: {reason}",
            fold_string(guidance(p, &mut [undef(p)?])?)?
        )
    } else {
        format!("无法将目录初始化为 git 仓库: {reason}")
    };
    text(p, &message)
}
fn unsuitable<'a>(p: L<'a>, reason: L<'a>) -> Result<L<'a>> {
    let msg = match reason.string()?.map(|s| s.to_string_lossy()).as_deref() {
        Some("too-many-files") => {
            "该目录文件过多（超过 50000 个），不适合作为 session 目录，请选择具体的项目目录"
        }
        Some("too-large") => {
            "该目录体积过大（超过 2GB），不适合作为 session 目录，请选择具体的项目目录"
        }
        Some("scan-timeout") => {
            "该目录过大（扫描超时），不适合作为 session 目录，请选择具体的项目目录"
        }
        _ => return fields(p, &[("ok", flag(p, true)?)]),
    };
    fields(p, &[("ok", flag(p, false)?), ("reason", text(p, msg)?)])
}
fn scan<'a>(s: L<'a>, records: L<'a>) -> Result<L<'a>> {
    let p = s.get(c"ports")?;
    let task = call(
        p.get(c"native")?,
        c"scanDirectorySuitability",
        &[
            s.get(c"dir")?,
            p.get(c"git")?.get(c"WORKTREE_SUBDIR")?,
            records,
        ],
    )?;
    then(task, p, |p, a| unsuitable(p, a[0]))
}
fn via<'a>(s: L<'a>) -> Result<L<'a>> {
    let git = s.get(c"ports")?.get(c"git")?;
    let check = async_result(s, || call(git, c"gitIsRepo", &[s.get(c"dir")?]))?;
    then(check, s, |s, a| {
        if !a[0].truthy()? {
            return null(s);
        }
        let args = s.from_value(&V::Array(
            ["ls-files", "-o", "-m", "-z", "--exclude-standard"]
                .into_iter()
                .map(V::from)
                .collect(),
        ))?;
        let listing = async_result(s, || {
            call(
                s.get(c"ports")?.get(c"git")?,
                c"gitRun",
                &[s.get(c"dir")?, args],
            )
        })?;
        call(
            listing,
            c"then",
            &[
                function(s, "scanGitFiles", 1, 1, |s, a| scan(s, a[0]))?,
                function(s, "listFailed", 0, 0, |s, _| null(s))?,
            ],
        )
    })
}
fn write_denied<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let opts = default_object(a[1])?;
    let probe = call(
        p.get(c"path")?,
        c"join",
        &[
            a[0],
            text(p, &format!(".multicc-probe-{}", std::process::id()))?,
        ],
    )?;
    let mkdir = opts.get(c"mkdirSync")?;
    if mkdir.undefined()? {
        if let Err(e) = std::fs::create_dir(Path::new(&fold_string(probe)?)) {
            return flag(p, e.kind() == std::io::ErrorKind::PermissionDenied);
        }
    } else if mkdir.call_plain(&[probe]).is_err() {
        let e = p.exception_value()?.unwrap_or(undef(p)?);
        let code = e.optional(c"code")?;
        return flag(p, code.is_string("EPERM")? || code.is_string("EACCES")?);
    }
    let remove = opts.get(c"rmdirSync")?;
    if remove.undefined()? {
        let _ = std::fs::remove_dir(Path::new(&fold_string(probe)?));
    } else {
        p.catch(|| remove.call_plain(&[probe]))?;
    }
    flag(p, false)
}
#[napi]
pub fn directory_helpers_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let api = defaulted_methods(
        p,
        &[
            ("findDirByPath", 2, 2, |p, a| {
                let real = p.get(c"safety")?.get(c"realPathOf")?;
                let target = real.call_plain(&[a[0]])?;
                let mut found = null(p)?;
                call(p.get(c"state")?.get(c"directories")?, c"values", &[])?.for_each_while(
                    |dir| {
                        if a[1].truthy()? && dir.get(c"id")?.equals(a[1])? {
                            return Ok(true);
                        }
                        if real.call_plain(&[dir.get(c"path")?])?.equals(target)? {
                            found = dir;
                            return Ok(false);
                        }
                        Ok(true)
                    },
                )?;
                Ok(found)
            }),
            ("dirUnsuitableReason", 1, 1, |p, a| unsuitable(p, a[0])),
            ("dirSuitabilityViaGit", 1, 1, |p, a| {
                via(fields(p, &[("ports", p), ("dir", a[0])])?)
            }),
            ("dirSuitability", 1, 1, |p, a| {
                let s = fields(p, &[("ports", p), ("dir", a[0])])?;
                then(via(s)?, s, |s, a| {
                    if a[0].truthy()? {
                        Ok(a[0])
                    } else {
                        scan(s, null(s)?)
                    }
                })
            }),
            ("directoryWriteDenied", 1, 2, write_denied),
            ("macPermissionTargets", 0, 1, targets),
            ("macPermissionGuidance", 0, 1, guidance),
            ("developerToolsGuidance", 0, 0, |p, _| text(p, DEV_GUIDE)),
            ("dirReasonFix", 1, 1, |p, a| fix(p, a[0])),
            ("friendlyDirReason", 1, 1, |p, a| friendly(p, a[0])),
            ("isPermanentDirReason", 1, 1, |p, a| {
                flag(p, permanent(a[0])?)
            }),
            ("describeDirFailure", 1, 1, |p, a| {
                fields(
                    p,
                    &[
                        ("detail", friendly(p, a[0])?),
                        ("fix", fix(p, a[0])?),
                        ("permanent", flag(p, permanent(a[0])?)?),
                    ],
                )
            }),
        ],
    )?;
    for key in [c"isHomeOrAbove", c"realPathOf"] {
        api.set(key, p.get(c"safety")?.get(key)?)?;
    }
    Ok(api.raw())
}
