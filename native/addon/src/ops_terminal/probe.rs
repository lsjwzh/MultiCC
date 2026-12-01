//! Sequential environment probes: preserve command ordering and short circuits.
use super::*;
const COMMANDS: &[(&str,&str)] = &[
    ("dnf","dnf install -y git"),("yum","yum install -y git"),
    ("apt","apt-get update && apt-get install -y git"),("apk","apk add git"),
    ("pacman","pacman -S --noconfirm git"),("zypper","zypper --non-interactive install git"),
    ("brew","brew install git"),
    ("winget","winget install --id Git.Git -e --source winget --accept-source-agreements --accept-package-agreements --silent --disable-interactivity"),
    ("choco","choco install -y git"),("scoop","scoop install git"),
];
pub(super) fn commands(p: L<'_>) -> Result<L<'_>> {
    let out = fields(p, &[])?;
    for (k, v) in COMMANDS {
        out.define_key(text(p, k)?, text(p, v)?)?;
    }
    call(p.global()?.get(c"Object")?, c"freeze", &[out])
}
fn win(s: L<'_>) -> Result<bool> {
    d(s)?.get(c"platform")?.is_string("win32")
}
fn mac(s: L<'_>) -> Result<bool> {
    d(s)?.get(c"platform")?.is_string("darwin")
}
fn exec<'a>(s: L<'a>, command: &str) -> Result<L<'a>> {
    d(s)?.get(c"exec")?.call_plain(&[text(s, command)?])
}
fn success(r: L<'_>) -> Result<bool> {
    r.get(c"code")?.equals(num(r, 0.0)?)
}
fn first(r: L<'_>) -> Result<L<'_>> {
    if !success(r)? {
        return text(r, "");
    }
    let stdout = r.get(c"stdout")?;
    let line = call(
        call(
            string(if stdout.truthy()? {
                stdout
            } else {
                text(r, "")?
            })?,
            c"trim",
            &[],
        )?,
        c"split",
        &[text(r, "\n")?],
    )?
    .get(c"0")?;
    call(line, c"trim", &[])
}
fn nullable(v: L<'_>) -> Result<L<'_>> {
    if v.truthy()? {
        Ok(v)
    } else {
        null(v)
    }
}
pub(super) fn begin(deps: L<'_>) -> Result<L<'_>> {
    let s = fields(
        deps,
        &[
            ("deps", deps),
            (
                "git",
                fields(
                    deps,
                    &[("available", flag(deps, false)?), ("version", null(deps)?)],
                )?,
            ),
            (
                "identity",
                fields(
                    deps,
                    &[
                        ("name", null(deps)?),
                        ("email", null(deps)?),
                        ("valid", flag(deps, false)?),
                    ],
                )?,
            ),
            ("account", null(deps)?),
            ("gitPath", null(deps)?),
        ],
    )?;
    if win(s)? {
        let path = deps.get(c"findGit")?.call_plain(&[text(s, "git")?])?;
        s.set(c"gitPath", path)?;
        if path.truthy()? {
            version(s)
        } else {
            account(s)
        }
    } else {
        then(exec(s, "command -v git")?, s, |s, a| {
            let path = first(a[0])?;
            if !path.truthy()? {
                return account(s);
            }
            if mac(s)? && path.is_string("/usr/bin/git")? {
                return then(exec(s, "xcode-select -p")?, s, |s, a| {
                    if success(a[0])? {
                        version(s)
                    } else {
                        account(s)
                    }
                });
            }
            version(s)
        })
    }
}
fn git_exec<'a>(s: L<'a>, args: &[&str], shell: &str) -> Result<L<'a>> {
    let path = s.get(c"gitPath")?;
    if path.truthy()? {
        let list = array(s)?;
        for arg in args {
            call(list, c"push", &[text(s, arg)?])?;
        }
        d(s)?.get(c"runGit")?.call_plain(&[path, list])
    } else {
        exec(s, shell)
    }
}
fn version(s: L<'_>) -> Result<L<'_>> {
    then(git_exec(s, &["--version"], "git --version")?, s, |s, a| {
        let r = a[0];
        let matched = if success(r)? {
            let out = r.get(c"stdout")?;
            let re = s
                .global()?
                .get(c"RegExp")?
                .construct(&[text(s, r"git version (\S+)")?])?;
            call(
                re,
                c"exec",
                &[if out.truthy()? { out } else { text(s, "")? }],
            )?
        } else {
            null(s)?
        };
        if !matched.truthy()? {
            return account(s);
        }
        s.set(
            c"git",
            fields(
                s,
                &[
                    ("available", flag(s, true)?),
                    ("version", matched.get(c"1")?),
                ],
            )?,
        )?;
        then(
            git_exec(
                s,
                &["config", "--get", "user.name"],
                "git config --get user.name",
            )?,
            s,
            |s, a| {
                s.get(c"identity")?.set(c"name", nullable(first(a[0])?)?)?;
                then(
                    git_exec(
                        s,
                        &["config", "--get", "user.email"],
                        "git config --get user.email",
                    )?,
                    s,
                    |s, a| {
                        let identity = s.get(c"identity")?;
                        identity.set(c"email", nullable(first(a[0])?)?)?;
                        identity.set(
                            c"valid",
                            flag(
                                s,
                                identity.get(c"name")?.truthy()?
                                    && identity.get(c"email")?.truthy()?,
                            )?,
                        )?;
                        account(s)
                    },
                )
            },
        )
    })
}
fn account(s: L<'_>) -> Result<L<'_>> {
    if win(s)? {
        return package(s);
    }
    then(exec(s, "id -un")?, s, |s, a| {
        s.set(
            c"account",
            fields(
                s,
                &[
                    ("user", nullable(first(a[0])?)?),
                    ("uid", null(s)?),
                    ("sudo", flag(s, false)?),
                ],
            )?,
        )?;
        then(exec(s, "id -u")?, s, |s, a| {
            let uid = first(a[0])?;
            let re = s
                .global()?
                .get(c"RegExp")?
                .construct(&[text(s, r"^\d+$")?])?;
            let uid = if call(re, c"test", &[uid])?.truthy()? {
                num(s, number(uid)?)?
            } else {
                null(s)?
            };
            s.get(c"account")?.set(c"uid", uid)?;
            if d(s)?.get(c"platform")?.is_string("linux")? && !uid.equals(num(s, 0.0)?)? {
                then(exec(s, "sudo -n true")?, s, |s, a| {
                    s.get(c"account")?.set(c"sudo", flag(s, success(a[0])?)?)?;
                    package(s)
                })
            } else {
                package(s)
            }
        })
    })
}
fn windows_package(s: L<'_>) -> Result<L<'_>> {
    let i = number(s.get(c"pmIndex")?)? as usize;
    if i == 3 {
        return advice(s, None);
    }
    then(
        exec(s, &format!("where {}", ["winget", "choco", "scoop"][i]))?,
        s,
        |s, a| {
            let i = number(s.get(c"pmIndex")?)? as usize;
            if success(a[0])? {
                advice(s, Some(["winget", "choco", "scoop"][i]))
            } else {
                s.set(c"pmIndex", num(s, (i + 1) as f64)?)?;
                windows_package(s)
            }
        },
    )
}
fn package(s: L<'_>) -> Result<L<'_>> {
    if win(s)? {
        s.set(c"pmIndex", num(s, 0.0)?)?;
        return windows_package(s);
    }
    if mac(s)? {
        return then(exec(s, "command -v brew")?, s, |s, a| {
            advice(s, if success(a[0])? { Some("brew") } else { None })
        });
    }
    then(exec(s,"for c in dnf yum apt-get apk pacman zypper brew; do command -v \"$c\" >/dev/null 2>&1 && { echo \"$c\"; break; }; done")?,s,|s,a| {
        let found=fold_string(first(a[0])?)?;
        let found=if found=="apt-get" {"apt"} else {&found};
        advice(s,COMMANDS.iter().find(|(name,_)| *name==found).map(|(name,_)| *name))
    })
}
fn advice<'a>(s: L<'a>, pm: Option<&str>) -> Result<L<'a>> {
    let mut command = None;
    let mut runnable = false;
    if let Some(pm) = pm {
        let original = COMMANDS.iter().find(|(n, _)| *n == pm).unwrap().1;
        let account = s.get(c"account")?;
        let root = ["dnf", "yum", "apt", "apk", "pacman", "zypper"].contains(&pm);
        runnable = !root || !account.truthy()? || account.get(c"uid")?.equals(num(s, 0.0)?)?;
        command = Some(if !runnable && account.get(c"sudo")?.truthy()? {
            runnable = true;
            original
                .split(" && ")
                .map(|part| format!("sudo -n {part}"))
                .collect::<Vec<_>>()
                .join(" && ")
        } else {
            original.to_owned()
        });
    }
    let identity = s.get(c"identity")?;
    let mut fix = Vec::new();
    if !identity.get(c"name")?.truthy()? {
        fix.push("git config --global user.name \"multicc\"");
    }
    if !identity.get(c"email")?.truthy()? {
        fix.push("git config --global user.email \"multicc@local\"");
    }
    fields(
        s,
        &[
            ("git", s.get(c"git")?),
            ("identity", identity),
            ("account", s.get(c"account")?),
            (
                "packageManager",
                match pm {
                    Some(v) => text(s, v)?,
                    None => null(s)?,
                },
            ),
            (
                "suggestions",
                fields(
                    s,
                    &[
                        (
                            "gitInstall",
                            match command {
                                Some(v) => text(s, &v)?,
                                None => null(s)?,
                            },
                        ),
                        ("gitInstallRunnable", flag(s, runnable)?),
                        (
                            "identity",
                            if fix.is_empty() {
                                null(s)?
                            } else {
                                text(s, &fix.join(" && "))?
                            },
                        ),
                    ],
                )?,
            ),
        ],
    )
}
