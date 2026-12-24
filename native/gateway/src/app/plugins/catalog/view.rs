use super::*;
use crate::app::plugins::discovery::fallback;
use multicc_core::plugin_routes::package;
use std::{collections::HashMap, process::Command};

fn string_field(value: &Value) -> Value {
    json!(value.as_str().map(str::trim).filter(|s| !s.is_empty()))
}

fn probe(program: &str, args: &[&str]) -> Option<String> {
    let result = Command::new(program).args(args).output().ok()?;
    result.status.success().then_some(())?;
    let text = String::from_utf8(result.stdout).ok()?;
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

fn configured_path(name: &str, default: impl FnOnce() -> PathBuf) -> PathBuf {
    std::env::var_os(name)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(default)
}

fn agent_build(app: &App) -> Option<u64> {
    use multicc_core::macos_agent_build;

    let agent = configured_path("MULTICC_AGENT_APP", || {
        PathBuf::from("/Applications/MultiCC Agent.app")
    });
    let link = configured_path("MULTICC_AGENT_LINK", || {
        app.home_dir.join(".multicc/bin/multicc-agent")
    });
    let linked = fs::canonicalize(link)
        .ok()
        .filter(|p| p.ends_with("Contents/MacOS/MultiCCAgent"));
    let installed = if let Some(binary) = &linked {
        binary.ancestors().nth(3)?
    } else if agent.join("Contents/MacOS/MultiCCAgent").is_file() {
        &agent
    } else {
        return None;
    };
    let stamp =
        fs::read_to_string(installed.join("Contents/Resources/source.sha256")).unwrap_or_default();
    let sources = app.package_root.join("scripts/macos-agent");
    if !stamp.trim().is_empty()
        && macos_agent_build::shipped_hash(&sources).ok().as_deref() == Some(stamp.trim())
    {
        return Some(macos_agent_build::shipped_build(&sources) as u64);
    }
    let record = configured_path("MULTICC_AGENT_DIR", || app.home_dir.join(".multicc/agent"))
        .join("install.json");
    let record = bounded_read(&record, 64 * 1024)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .unwrap_or_default();
    let recorded = record["app"].as_str().map(PathBuf::from);
    let matched = recorded
        .is_some_and(|path| fs::canonicalize(&path).unwrap_or(path).as_path() == installed)
        && record["sourceSha256"] == stamp.trim();
    let build = record["build"]
        .as_u64()
        .filter(|b| *b <= 9_007_199_254_740_991);
    Some(if matched { build.unwrap_or(0) } else { 0 })
}

fn host(app: &App, target: &str) -> Value {
    let (platform, arch) = target.split_once('-').unwrap_or((target, ""));
    let release = crate::app::system::read_install_metadata(app)
        .map(|(version, _)| version)
        .unwrap_or_else(|| "0.0.0".to_owned());
    let os_version = match platform {
        "darwin" => probe("/usr/bin/sw_vers", &["-productVersion"]),
        "linux" => fs::read_to_string("/proc/sys/kernel/osrelease")
            .ok()
            .map(|s| s.trim().to_owned()),
        "win32" => probe("cmd.exe", &["/D", "/C", "ver"]).and_then(|value| {
            value
                .split_whitespace()
                .last()
                .map(|v| v.trim_end_matches(']').to_owned())
        }),
        _ => None,
    };
    json!({"os":platform,"arch":arch,"osVersion":os_version,"multicc":release,
           "agentBuild":(platform == "darwin").then(|| agent_build(app)).flatten()})
}

fn listed_app(app: &Value, host: &Value) -> Option<Value> {
    if host["os"] != "darwin" {
        return None;
    }
    let id = app["id"].as_str().filter(|s| {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b))
    })?;
    let candidates = items(&app["macosPaths"])
        .iter()
        .filter_map(Value::as_str)
        .filter(|path| {
            path.starts_with("/Applications/")
                && path.ends_with(".app")
                && Path::new(path)
                    .components()
                    .all(|c| !matches!(c, std::path::Component::ParentDir))
        })
        .map(str::to_owned);
    let query = format!("kMDItemCFBundleIdentifier == '{id}'");
    let searched = probe("/usr/bin/mdfind", &[&query]).unwrap_or_default();
    for path in candidates.chain(searched.lines().map(str::to_owned)) {
        let plist = Path::new(&path).join("Contents/Info.plist");
        let Some(plist) = plist.to_str().filter(|p| Path::new(p).is_file()) else {
            continue;
        };
        if probe(
            "/usr/bin/plutil",
            &["-extract", "CFBundleIdentifier", "raw", "-o", "-", plist],
        )
        .as_deref()
            != Some(id)
        {
            continue;
        }
        return Some(
            json!({"version":probe("/usr/bin/plutil", &["-extract", "CFBundleShortVersionString", "raw", "-o", "-", plist])}),
        );
    }
    None
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or("")
}

fn at_least(got: &Value, want: &Value) -> bool {
    catalog::compare(text(got), text(want)) >= 0.
}

fn requirements(req: &Value, host: &Value, apps: &mut HashMap<String, Option<Value>>) -> Value {
    if req.is_null() {
        return Value::Null;
    }
    let Some(req) = req.as_object() else {
        return json!({"code":"unknownRequirement","requirement":"requires"});
    };
    if let Some(key) = req.keys().find(|k| {
        !matches!(
            k.as_str(),
            "multicc" | "pluginApi" | "agentBuild" | "platforms" | "apps" | "permissions"
        )
    }) {
        return json!({"code":"unknownRequirement","requirement":key});
    }
    let req = |name: &str| req.get(name).unwrap_or(&Value::Null);
    if !req("platforms").is_null() {
        let list = items(req("platforms"));
        let Some(platform) = list.iter().find(|p| p["os"] == host["os"]) else {
            return json!({"code":"os","current":host["os"],"supported":list.iter().map(|p| &p["os"]).collect::<Vec<_>>()});
        };
        if !platform["arch"].is_null() {
            let arches = match &platform["arch"] {
                Value::String(_) => vec![&platform["arch"]],
                list => items(list).iter().filter(|a| a.is_string()).collect(),
            };
            if !arches.contains(&&host["arch"]) {
                return json!({"code":"arch","current":host["arch"],"supported":arches});
            }
        }
        if !platform["minOS"].is_null() && !at_least(&host["osVersion"], &platform["minOS"]) {
            return json!({"code":"minOS","os":host["os"],"required":platform["minOS"],"current":host["osVersion"]});
        }
    }
    if !req("multicc").is_null()
        && !catalog::satisfies(text(&host["multicc"]), text(req("multicc")))
    {
        return json!({"code":"multicc","required":req("multicc"),"current":host["multicc"]});
    }
    if !req("pluginApi").is_null()
        && req("pluginApi")
            .as_u64()
            .is_none_or(|version| version == 0 || version > API_VERSION)
    {
        return json!({"code":"pluginApi","required":req("pluginApi"),"current":API_VERSION});
    }
    if !req("agentBuild").is_null() {
        if host["agentBuild"].is_null() {
            return json!({"code":"agentMissing","required":req("agentBuild")});
        }
        if !catalog::satisfies(&host["agentBuild"].to_string(), text(req("agentBuild"))) {
            return json!({"code":"agentBuild","required":req("agentBuild"),"current":host["agentBuild"]});
        }
    }
    if !req("apps").is_null() && !req("apps").is_array() {
        return json!({"code":"unknownRequirement","requirement":"apps"});
    }
    for app in items(req("apps")) {
        let id = text(&app["id"]);
        let name = fallback(&string_field(&app["name"]), json!(id));
        let name_en = string_field(&app["nameEn"]);
        let found = apps
            .entry(id.to_owned())
            .or_insert_with(|| listed_app(app, host));
        let Some(found) = found else {
            return json!({"code":"appMissing","app":id,"name":name,"nameEn":name_en,"required":app["minVersion"]});
        };
        if !app["minVersion"].is_null() && !at_least(&found["version"], &app["minVersion"]) {
            return json!({"code":"appVersion","app":id,"name":name,"nameEn":name_en,"required":app["minVersion"],"current":found["version"]});
        }
    }
    Value::Null
}

fn listed(e: &Value, local: &Value) -> Value {
    json!({
        "id":e["id"],"name":fallback(&string_field(&e["name"]), e["id"].clone()),
        "nameEn":string_field(&e["nameEn"]),"icon":fallback(&string_field(&e["icon"]), json!("🧩")),
        "category":string_field(&e["category"]),"provides":items(&e["provides"]).iter().filter(|v| v.is_string()).collect::<Vec<_>>(),
        "distribution":e["distribution"],"summary":fallback(&string_field(&e["summary"]), json!("")),
        "summaryEn":string_field(&e["summaryEn"]),"homepage":e["homepage"].as_str().filter(|s| s.starts_with("https://")),
        "listed":true,"local":local,"state":null,"reason":null,"installedVersion":local["version"],
        "candidate":null,"latest":null,"requires":null,"dependencies":null,"notes":null,"notesEn":null
    })
}

fn unlisted(local: Value, available: bool, reason: Value) -> Value {
    json!({
        "id":local["id"],"name":local["name"],"nameEn":local["nameEn"],"icon":local["icon"],
        "category":local["category"],"provides":local["provides"],"distribution":null,
        "summary":local["description"],"summaryEn":local["descriptionEn"],"homepage":null,
        "listed":available.then_some(false),"local":local,"state":if reason.is_null() {"installed"} else {"incompatible"},
        "reason":reason,"installedVersion":local["version"],"candidate":null,"latest":null,
        "requires":local["requires"],"dependencies":local["dependencies"],"notes":null,"notesEn":null
    })
}

pub(super) fn payload(
    app: &App,
    local: bool,
    snapshot: Option<&Snapshot>,
    sources: &Sources,
    error: Value,
) -> CatalogView {
    let (plugins, conflicts) = discovery::scan(&discovery::roots(app));
    let target = discovery::platform();
    let host = host(app, &target);
    let mut installed: HashMap<_, _> = plugins
        .into_iter()
        .map(|p| (p.id.clone(), p.dto()))
        .collect();
    let mut rows = Vec::new();
    let mut candidates = HashMap::new();
    let mut apps = HashMap::new();
    if let Some(snapshot) = snapshot {
        for entry in items(&snapshot.index["plugins"]) {
            let id = text(&entry["id"]);
            let local = installed.remove(id).unwrap_or_default();
            let mut row = listed(entry, &local);
            if entry["distribution"] == "builtin" {
                let req = fallback(&local["requires"], entry["requires"].clone());
                let mut reason = requirements(&req, &host, &mut apps);
                row["requires"] = req;
                let state = if local.is_null() {
                    if reason.is_null() {
                        reason = if catalog::compare(
                            text(&host["multicc"]),
                            text(&entry["builtinSince"]),
                        ) < 0.
                        {
                            json!({"code":"builtinInNewer","required":entry["builtinSince"],"current":host["multicc"]})
                        } else {
                            json!({"code":"builtinMissing"})
                        };
                    }
                    "unsupported"
                } else if reason.is_null() {
                    "builtin"
                } else {
                    "incompatible"
                };
                row["state"] = json!(state);
                row["reason"] = reason;
            } else {
                let releases = items(&entry["releases"]);
                let latest = &releases[0];
                let own = releases
                    .iter()
                    .find(|r| r["version"] == local["version"])
                    .unwrap_or(&Value::Null);
                let usable = releases.iter().find_map(|r| {
                    let candidate = asset(
                        text(&r["version"]),
                        &r["assets"][&target],
                        snapshot.local,
                        sources,
                    )?;
                    requirements(&r["requires"], &host, &mut apps)
                        .is_null()
                        .then_some((r, candidate))
                });
                let shown = usable.as_ref().map_or(latest, |(r, _)| *r);
                row["latest"] = latest["version"].clone();
                row["requires"] = shown["requires"].clone();
                row["dependencies"] = shown["dependencies"].clone();
                row["notes"] = string_field(&shown["notes"]);
                row["notesEn"] = string_field(&shown["notesEn"]);
                let why = requirements(
                    &fallback(&local["requires"], own["requires"].clone()),
                    &host,
                    &mut apps,
                );
                if let Some((release, candidate)) = usable.as_ref() {
                    if let Some(dependencies) = parse_dependencies(&release["dependencies"]) {
                        candidates.insert(
                            id.to_owned(),
                            Candidate {
                                asset: candidate.clone(),
                                dependencies,
                            },
                        );
                    }
                }
                let state = if !local.is_null() && !why.is_null() {
                    row["reason"] = why;
                    "incompatible"
                } else if let Some((_, candidate)) = usable.filter(|(_, a)| {
                    local.is_null() || catalog::compare(&a.version, text(&local["version"])) > 0.
                }) {
                    row["candidate"] = json!(candidate.version);
                    if local.is_null() {
                        "installable"
                    } else {
                        "update"
                    }
                } else if !local.is_null() {
                    "installed"
                } else {
                    let why = requirements(&latest["requires"], &host, &mut apps);
                    row["reason"] = fallback(&why, json!({"code":"noAsset","platform":target}));
                    "unsupported"
                };
                row["state"] = json!(state);
            }
            rows.push(row);
        }
    }
    for local in installed.into_values() {
        let reason = requirements(&local["requires"], &host, &mut apps);
        rows.push(unlisted(local, snapshot.is_some(), reason));
    }
    let order = |row: &Value| {
        catalog::ORDER
            .iter()
            .position(|state| row["state"] == *state)
    };
    let prior = discovery::user_base(app).join("plugins/.previous");
    rows.sort_by(|a, b| {
        order(a)
            .cmp(&order(b))
            .then_with(|| text(&a["id"]).cmp(text(&b["id"])))
    });
    for row in &mut rows {
        let removable = row["local"]["source"] == "user" && install_id(text(&row["id"]));
        let version = removable
            .then(|| package::version(&prior.join(text(&row["id"]))))
            .flatten();
        row["removable"] = json!(removable);
        row["rollbackVersion"] = json!(version);
    }
    let metadata = json!({
        "available":snapshot.is_some(),"configured":true,
        "updatedAt":snapshot.map(|s| &s.index["updatedAt"]),
        "fetchedAt":snapshot.map(|s| &s.fetched_at),
        "source":snapshot.map(|s| &s.source),
        "error":error
    });
    CatalogView {
        payload: json!({"pluginApi":API_VERSION,"host":host,"catalog":metadata,"conflicts":conflicts,
                        "manage":{"available":true,"allowed":local},"plugins":rows}),
        candidates,
    }
}
