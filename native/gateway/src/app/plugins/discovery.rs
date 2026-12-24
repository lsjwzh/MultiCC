use crate::app::App;
use multicc_core::{egress_plugin, js::serde::truthy};
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
};

pub(crate) fn user_base(app: &App) -> PathBuf {
    if app.data_root == app.package_root {
        app.home_dir.join(".multicc")
    } else {
        app.data_root.clone()
    }
}

pub(crate) fn roots(app: &App) -> [(PathBuf, &'static str); 2] {
    [
        (app.package_root.join("plugins"), "builtin"),
        (user_base(app).join("plugins"), "user"),
    ]
}

pub(crate) fn platform() -> String {
    egress_plugin::node_platform_arch_for(std::env::consts::OS, std::env::consts::ARCH)
}

pub(crate) fn valid_id(id: &str) -> bool {
    id.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

pub(crate) fn install_id(id: &str) -> bool {
    valid_id(id) && !id.bytes().any(|b| b.is_ascii_uppercase())
}

pub(crate) fn items(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or_default()
}

pub(crate) fn fallback(v: &Value, default: Value) -> Value {
    if truthy(v) {
        v.clone()
    } else {
        default
    }
}

pub(crate) fn limited(v: &Value, n: usize) -> String {
    String::from_utf16_lossy(
        &v.as_str()
            .unwrap_or("")
            .encode_utf16()
            .take(n)
            .collect::<Vec<_>>(),
    )
}

fn channel(v: &Value) -> Value {
    let label = limited(&v["label"], 40);
    if label.is_empty() {
        return Value::Null;
    }
    let platforms: Vec<_> = items(&v["platforms"])
        .iter()
        .filter(|p| p.is_string())
        .collect();
    json!({"label":label,"labelEn":fallback(&json!(limited(&v["labelEn"],40)),Value::Null),
           "platforms":(!platforms.is_empty()).then_some(platforms)})
}

pub(crate) const MISSING_BINARY: &str = "插件二进制缺失：需要为当前平台构建（见插件 README）";

pub(crate) struct Plugin {
    pub id: String,
    pub dir: PathBuf,
    pub manifest: Value,
    pub binary: Option<PathBuf>,
    pub source: &'static str,
}

impl Plugin {
    pub fn dto(&self) -> Value {
        let m = &self.manifest;
        json!({
            "id": self.id, "source": self.source,
            "requires": m["requires"].as_object(), "dependencies": m["dependencies"], "category": m["category"].as_str(),
            "provides": items(&m["provides"]).iter().filter_map(Value::as_str).collect::<Vec<_>>(),
            "name": fallback(&m["name"], json!(self.id)), "nameEn": fallback(&m["nameEn"], Value::Null),
            "version": fallback(&m["version"], json!("0.0.0")),
            "description": fallback(&m["description"], json!("")),
            "descriptionEn": fallback(&m["descriptionEn"], Value::Null),
            "icon": fallback(&m["icon"], json!("🧩")), "commands": m["commands"],
            "ui": fallback(&m["ui"], Value::Null), "resident": m["engine"]["resident"] == true,
            "channel": channel(&m["channel"]),
            "engine": {"type":"command","available":self.binary.is_some(),
                       "reason":self.binary.is_none().then_some(MISSING_BINARY)}
        })
    }
}

pub(crate) fn inspect(root: &Path, id: &str, source: &'static str) -> Option<Plugin> {
    if !valid_id(id) {
        return None;
    }
    let dir = root.join(id);
    if !fs::symlink_metadata(&dir).ok()?.is_dir() {
        return None;
    }
    let manifest_path = dir.join("plugin.json");
    if !fs::symlink_metadata(&manifest_path).ok()?.is_file() {
        return None;
    }
    let manifest: Value = serde_json::from_slice(&fs::read(manifest_path).ok()?).ok()?;
    let engine = manifest["engine"].as_object()?;
    let binary = engine.get("binary")?.as_str().filter(|s| !s.is_empty())?;
    if manifest["id"] != id
        || items(&manifest["commands"]).is_empty()
        || manifest["engine"]["type"] != "command"
    {
        return None;
    }
    let binary = egress_plugin::command_binary(&dir, engine, binary, &platform(), cfg!(windows));
    Some(Plugin {
        id: id.to_owned(),
        dir,
        manifest,
        binary,
        source,
    })
}

pub(crate) fn find(roots: &[(PathBuf, &'static str)], id: &str) -> Option<Plugin> {
    roots
        .iter()
        .find_map(|(root, source)| inspect(root, id, source))
}

pub(crate) fn scan(roots: &[(PathBuf, &'static str)]) -> (Vec<Plugin>, Vec<String>) {
    let (mut plugins, mut conflicts) = (Vec::new(), Vec::new());
    let mut seen = HashSet::new();
    for (root, source) in roots {
        let mut names: Vec<_> = fs::read_dir(root)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| entry.file_name().into_string().ok())
            .collect();
        names.sort();
        for id in names {
            if let Some(plugin) = inspect(root, &id, source) {
                if seen.insert(id.clone()) {
                    plugins.push(plugin);
                } else {
                    conflicts.push(id);
                }
            }
        }
    }
    (plugins, conflicts)
}
