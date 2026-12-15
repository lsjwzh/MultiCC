use crate::actions::PAGE_COMMANDS;
use crate::client;
use crate::error::{MbError, MbResult};
use crate::iso_commands;
use crate::isolation;
use crate::lifecycle::{self, StartArgs};
use crate::markdown;
use crate::paths as P;
use crate::policy;
use crate::recipe;
use crate::registry;
use crate::version::version_line;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::io::Read;

pub const LIFECYCLE_COMMANDS: &[&str] = &[
    "doctor", "profiles", "envs", "route", "sites", "tag", "start", "login", "attach", "status",
    "stop", "ping",
];

const BOOLEAN_FLAGS: &[&str] = &[
    "json",
    "create",
    "force",
    "all",
    "headed",
    "headless",
    "mockKeychain",
    "keepChrome",
    "newTab",
    "newWindow",
    "blank",
    "double",
    "right",
    "clear",
    "submit",
    "interactive",
    "full",
    "load",
    "idle",
    "hard",
    "help",
    "version",
    "verbose",
    "continueOnError",
    "strict",
    "totp",
];

const VALUE_FLAGS: &[&str] = &[
    "profile",
    "browser",
    "startupTimeout",
    "cdpUrl",
    "out",
    "ref",
    "text",
    "selector",
    "ms",
    "maxChars",
    "timeout",
    "px",
    "direction",
    "tab",
    "quietMs",
    "domain",
    "label",
    "steps",
    "file",
    "delayMs",
    "input",
    "maxBytes",
    "description",
    "urlPattern",
    "urlContains",
    "urlRegex",
    "titleContains",
    "textContains",
    "textAbsent",
    "role",
    "name",
    "js",
];

pub const USAGE: &str = "\
usage: mbrowser <command> [args] [-p NAME] [--json] [--tab TARGET]

Page commands:
  open URL [--new-tab|--new-window]
  snapshot [--interactive] [--max-chars N]
  click REF | --xy X Y [--double] [--right]
  type REF TEXT [--clear] [--submit]
  fill-secret REF SECRET_NAME [--clear] [--totp]
  press KEY
  select REF VALUE
  hover REF
  scroll [up|down|left|right] [PX] [--ref REF]
  upload REF FILE...
  screenshot [OUT] [--full] [--ref REF]
  text [--ref REF] [--max-chars N]
  eval JS
  wait [--text T] [--selector CSS] [--load] [--idle] [--ms N] [--timeout S]
  assert [--url-contains S] [--url-regex RE] [--title-contains S] [--text-contains S] [--text-absent S] [--role R] [--name N] [--js EXPR]
  tools
  call-tool NAME [--input JSON]
  batch (--steps JSON | --file PATH | -) [--continue-on-error] [--delay-ms N]
  back | forward | reload
  tabs | tab TARGET | close [TARGET]
  dialog accept|dismiss [TEXT]

Automation & fast-read commands:
  fetch-md URL [--timeout MS] [--max-bytes N]
  recipe save NAME (--steps JSON | --file PATH | -) [--description TEXT] [--url-pattern GLOB]
  recipe list | show NAME | delete NAME
  recipe run NAME [--var K=V ...] [--strict] [--continue-on-error] [--delay-ms N]

Lifecycle commands:
  doctor
  profiles
  envs [DOMAIN|URL]
  route URL|DOMAIN
  sites [DOMAIN|URL]
  tag NAME --domain DOMAIN [--label TEXT]
  start [NAME] [--create] [--blank] [--headed|--headless] [--force] [--browser PATH]
  login [NAME] [URL]
  ping
  attach NAME --cdp-url http://127.0.0.1:PORT
  status [NAME|--all]
  stop [NAME|--all] [--keep-chrome]";

pub fn camel(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut upper = false;
    for ch in name.chars() {
        if ch == '-' {
            upper = true;
        } else if upper {
            out.push(ch.to_ascii_uppercase());
            upper = false;
        } else {
            out.push(ch);
        }
    }
    out
}

#[derive(Debug, Clone)]
pub struct ParsedArgs {
    pub positional: Vec<String>,
    pub flags: HashMap<String, Value>,
}

impl ParsedArgs {
    pub fn flag_bool(&self, key: &str) -> bool {
        self.flags
            .get(key)
            .and_then(Value::as_bool)
            .unwrap_or(false)
    }

    pub fn flag_str(&self, key: &str) -> Option<&str> {
        self.flags.get(key).and_then(Value::as_str)
    }

    pub fn flag_f64(&self, key: &str) -> Option<f64> {
        self.flag_str(key).and_then(|s| s.parse::<f64>().ok())
    }

    pub fn flag_str_list(&self, key: &str) -> Vec<String> {
        self.flags
            .get(key)
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    }
}

pub fn parse_args(argv: &[String]) -> MbResult<ParsedArgs> {
    let mut positional: Vec<String> = Vec::new();
    let mut flags: HashMap<String, Value> = HashMap::new();
    let mut i = 0usize;
    while i < argv.len() {
        let arg = &argv[i];
        if arg == "--" {
            positional.extend(argv[i + 1..].iter().cloned());
            break;
        }
        if let Some(rest) = arg.strip_prefix("--") {
            let (name, inline) = match rest.split_once('=') {
                Some((n, v)) => (n, Some(v)),
                None => (rest, None),
            };
            let key = camel(name);
            if key == "xy" {
                let (x_str, y_str) = if let Some(val) = inline {
                    let parts: Vec<&str> = val
                        .split(|c: char| c == ',' || c.is_whitespace())
                        .filter(|s| !s.is_empty())
                        .collect();
                    if parts.len() != 2 {
                        return Err(MbError::usage("--xy needs two numbers: --xy X Y"));
                    }
                    (parts[0].to_string(), parts[1].to_string())
                } else {
                    let Some(first) = argv.get(i + 1) else {
                        return Err(MbError::usage("--xy needs two numbers: --xy X Y"));
                    };
                    let parts: Vec<&str> = first
                        .split(|c: char| c == ',' || c.is_whitespace())
                        .filter(|s| !s.is_empty())
                        .collect();
                    if parts.len() == 2 {
                        i += 1;
                        (parts[0].to_string(), parts[1].to_string())
                    } else {
                        let Some(second) = argv.get(i + 2) else {
                            return Err(MbError::usage("--xy needs two numbers: --xy X Y"));
                        };
                        i += 2;
                        (first.clone(), second.clone())
                    }
                };
                let x: f64 = x_str
                    .parse()
                    .ok()
                    .filter(|n: &f64| n.is_finite())
                    .ok_or_else(|| MbError::usage("--xy needs two numbers: --xy X Y"))?;
                let y: f64 = y_str
                    .parse()
                    .ok()
                    .filter(|n: &f64| n.is_finite())
                    .ok_or_else(|| MbError::usage("--xy needs two numbers: --xy X Y"))?;
                flags.insert("xy".to_string(), json!([x, y]));
                i += 1;
                continue;
            }
            if key == "var" {
                let val = if let Some(v) = inline {
                    if v.is_empty() {
                        return Err(MbError::usage("flag --var needs a KEY=VALUE value"));
                    }
                    v.to_string()
                } else {
                    let Some(next) = argv.get(i + 1) else {
                        return Err(MbError::usage("flag --var needs a KEY=VALUE value"));
                    };
                    if next.starts_with('-') && next.len() > 1 {
                        return Err(MbError::usage("flag --var needs a KEY=VALUE value"));
                    }
                    i += 1;
                    next.clone()
                };
                let entry = flags
                    .entry("var".to_string())
                    .or_insert_with(|| Value::Array(Vec::new()));
                if let Some(arr) = entry.as_array_mut() {
                    arr.push(Value::String(val));
                }
                i += 1;
                continue;
            }
            if BOOLEAN_FLAGS.contains(&key.as_str()) {
                if inline.is_some() {
                    return Err(MbError::usage(format!("--{name} does not take a value")));
                }
                flags.insert(key, Value::Bool(true));
                i += 1;
                continue;
            }
            if VALUE_FLAGS.contains(&key.as_str()) {
                let val = if let Some(v) = inline {
                    if v.is_empty() {
                        return Err(MbError::usage(format!("flag --{name} needs a value")));
                    }
                    v.to_string()
                } else {
                    let Some(next) = argv.get(i + 1) else {
                        return Err(MbError::usage(format!("flag --{name} needs a value")));
                    };
                    if next.starts_with('-') && next.len() > 1 {
                        return Err(MbError::usage(format!("flag --{name} needs a value")));
                    }
                    i += 1;
                    next.clone()
                };
                flags.insert(key, Value::String(val));
                i += 1;
                continue;
            }
            return Err(MbError::usage(format!("unknown flag --{name}")));
        }
        if arg.starts_with('-') && arg.len() > 1 {
            let short = &arg[1..2];
            match short {
                "p" => {
                    let Some(next) = argv.get(i + 1) else {
                        return Err(MbError::usage("flag -p/--profile needs a profile name"));
                    };
                    if next.starts_with('-') && next.len() > 1 {
                        return Err(MbError::usage("flag -p/--profile needs a profile name"));
                    }
                    flags.insert("profile".to_string(), Value::String(next.clone()));
                    i += 2;
                    continue;
                }
                "h" => {
                    flags.insert("help".to_string(), Value::Bool(true));
                    i += 1;
                    continue;
                }
                _ => return Err(MbError::usage(format!("unknown flag {arg}"))),
            }
        }
        positional.push(arg.clone());
        i += 1;
    }
    Ok(ParsedArgs { positional, flags })
}

pub fn command_args(command: &str, rest: &[String]) -> Value {
    let on = |idx: usize| rest.get(idx).cloned();
    match command {
        "open" => json!({ "url": on(0), "newTab": false }),
        "click" => json!({ "ref": on(0) }),
        "type" => {
            let text = if rest.len() > 1 {
                rest[1..].join(" ")
            } else {
                String::new()
            };
            json!({ "ref": on(0), "text": text })
        }
        "press" => json!({ "key": on(0) }),
        "select" => {
            json!({ "ref": on(0), "value": rest.get(1..).map(|s| s.join(" ")).unwrap_or_default() })
        }
        "hover" => json!({ "ref": on(0) }),
        "scroll" => {
            if let Some(first) = on(0) {
                if matches!(first.as_str(), "up" | "down" | "left" | "right") {
                    json!({ "direction": first, "px": on(1) })
                } else {
                    json!({ "direction": "down", "px": first })
                }
            } else {
                json!({ "direction": "down", "px": Value::Null })
            }
        }
        "upload" => {
            let files: Vec<String> = rest.get(1..).map(|s| s.to_vec()).unwrap_or_default();
            json!({ "ref": on(0), "files": files })
        }
        "screenshot" => json!({ "out": on(0) }),
        "eval" => json!({ "js": rest.join(" ") }),
        "tab" | "close" => json!({ "target": on(0) }),
        "fill-secret" => json!({ "ref": on(0), "secret": on(1) }),
        "call-tool" => json!({ "name": on(0) }),
        "tools" | "assert" | "batch" => json!({}),
        "dialog" => {
            let decision = if on(0).as_deref() == Some("dismiss") {
                "dismiss"
            } else {
                "accept"
            };
            let text = rest.get(1..).map(|s| s.join(" ")).filter(|s| !s.is_empty());
            let mut m = Map::new();
            m.insert("decision".into(), json!(decision));
            if let Some(t) = text {
                m.insert("text".into(), json!(t));
            }
            Value::Object(m)
        }
        _ => json!({}),
    }
}

fn merge_page_flags(base: Value, parsed: &ParsedArgs) -> Value {
    let mut obj = base.as_object().cloned().unwrap_or_default();
    for key in [
        "newTab",
        "newWindow",
        "double",
        "right",
        "clear",
        "submit",
        "interactive",
        "full",
        "hard",
        "totp",
    ] {
        obj.insert(key.to_string(), Value::Bool(parsed.flag_bool(key)));
    }
    if let Some(arr) = parsed.flags.get("xy").and_then(Value::as_array) {
        if arr.len() == 2 {
            obj.insert("x".into(), arr[0].clone());
            obj.insert("y".into(), arr[1].clone());
        }
    }
    for key in ["ref", "out", "selector"] {
        if let Some(v) = parsed.flag_str(key).filter(|s| !s.is_empty()) {
            obj.insert(key.to_string(), json!(v));
        }
    }
    if let Some(v) = parsed.flag_str("text") {
        obj.insert("text".into(), json!(v));
    }
    if parsed.flag_bool("load") {
        obj.insert("load".into(), json!(true));
    }
    if parsed.flag_bool("idle") {
        obj.insert("idle".into(), json!(true));
    }
    for key in [
        "ms",
        "maxChars",
        "timeout",
        "px",
        "direction",
        "quietMs",
        "delayMs",
    ] {
        if let Some(v) = parsed.flags.get(key) {
            obj.insert(key.to_string(), v.clone());
        }
    }
    for key in [
        "input",
        "urlContains",
        "urlRegex",
        "titleContains",
        "textContains",
        "textAbsent",
        "role",
        "name",
        "js",
    ] {
        if let Some(v) = parsed.flag_str(key).filter(|s| !s.is_empty()) {
            obj.insert(key.to_string(), json!(v));
        }
    }
    if parsed.flag_bool("continueOnError") {
        obj.insert("continueOnError".into(), json!(true));
    }
    if parsed.flag_bool("strict") {
        obj.insert("strict".into(), json!(true));
    }
    Value::Object(obj)
}

fn profile_name_from(parsed: &ParsedArgs, pos_idx: usize, required: bool) -> MbResult<String> {
    let from_flag = parsed.flag_str("profile");
    let from_pos = parsed.positional.get(pos_idx).map(String::as_str);
    if required && from_flag.is_none() && from_pos.is_none() {
        return Err(MbError::usage(
            "this command needs a profile name (NAME or -p NAME)",
        ));
    }
    let name = from_flag
        .or(from_pos)
        .map(str::to_string)
        .unwrap_or_else(P::default_profile);
    if isolation::is_iso_ref(&name) {
        return Ok(name);
    }
    P::require_name(&name)?;
    Ok(name)
}

fn assert_profile_exists(name: &str) -> MbResult<()> {
    if !isolation::is_iso_ref(name) && !lifecycle::profile_exists(name) {
        return Err(MbError::new(
            "not_created",
            format!(
                "profile {name} does not exist; create it with `mbrowser start {name} --create`"
            ),
        ));
    }
    Ok(())
}

fn print_result(result: &Value, as_json: bool) {
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(result).unwrap_or_else(|_| "{}".to_string())
        );
        return;
    }
    if let Some(text) = result.get("text").and_then(Value::as_str) {
        println!("{text}");
    } else {
        println!(
            "{}",
            serde_json::to_string_pretty(result).unwrap_or_else(|_| "{}".to_string())
        );
    }
}

pub async fn run_cli(argv: &[String]) -> i32 {
    let parsed = match parse_args(argv) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("mbrowser: {}: {}", e.code, e.message);
            return e.exit_code();
        }
    };

    if parsed.flag_bool("version") {
        println!("{}", version_line());
        return 0;
    }
    if parsed.flag_bool("help") {
        println!("{USAGE}");
        return 0;
    }
    let Some(cmd) = parsed.positional.first().map(String::as_str) else {
        println!("{USAGE}");
        return 2;
    };
    if cmd == "help" {
        println!("{USAGE}");
        return 0;
    }

    let as_json = parsed.flag_bool("json");
    let res = dispatch_command(cmd, &parsed).await;
    match res {
        Ok(val) => {
            print_result(&val, as_json);
            if val.get("ok") == Some(&Value::Bool(false))
                || val.get("passed") == Some(&Value::Bool(false))
            {
                return 1;
            }
            0
        }
        Err(e) => {
            if e.code == "unknown_command" {
                eprintln!("mbrowser: usage: unknown command \"{cmd}\"\n\n{USAGE}");
                return 2;
            }
            eprintln!("mbrowser: {}: {}", e.code, e.message);
            e.exit_code()
        }
    }
}

fn load_recipe_payload_from_cli(
    parsed: &ParsedArgs,
    stdin_pos_idx: usize,
) -> MbResult<(Vec<Value>, Option<String>, Option<String>)> {
    let raw = if let Some(inline) = parsed.flag_str("steps") {
        inline.to_string()
    } else if let Some(file_path) = parsed.flag_str("file") {
        std::fs::read_to_string(file_path).map_err(|e| {
            MbError::new("io", format!("failed to read steps file {file_path}: {e}"))
        })?
    } else if parsed.positional.get(stdin_pos_idx).map(String::as_str) == Some("-") {
        let mut buf = String::new();
        std::io::stdin()
            .read_to_string(&mut buf)
            .map_err(|e| MbError::new("io", format!("failed to read steps from stdin: {e}")))?;
        buf
    } else {
        return Err(MbError::usage(
            "expected --steps '<json>', --file <path>, or - (read JSON array or recipe object from stdin)",
        ));
    };

    let parsed_val: Value = serde_json::from_str(&raw)
        .map_err(|e| MbError::usage(format!("invalid steps JSON: {e}")))?;
    if let Some(arr) = parsed_val.as_array() {
        return Ok((arr.clone(), None, None));
    }
    if let Some(obj) = parsed_val.as_object() {
        let steps = obj
            .get("steps")
            .and_then(Value::as_array)
            .cloned()
            .ok_or_else(|| {
                MbError::usage("recipe JSON object must contain a `steps` array of step objects")
            })?;
        let description = obj
            .get("description")
            .and_then(Value::as_str)
            .map(str::to_string);
        let url_pattern = obj
            .get("urlPattern")
            .and_then(Value::as_str)
            .map(str::to_string);
        return Ok((steps, description, url_pattern));
    }
    Err(MbError::usage(
        "steps JSON must be an array of step objects or a recipe object with `steps`",
    ))
}

fn load_steps_from_cli(parsed: &ParsedArgs, stdin_pos_idx: usize) -> MbResult<Vec<Value>> {
    let (steps, _, _) = load_recipe_payload_from_cli(parsed, stdin_pos_idx)?;
    Ok(steps)
}

async fn call_page_daemon(
    cmd: &str,
    page_args: Value,
    parsed: &ParsedArgs,
    auto_route_url: Option<&str>,
) -> MbResult<Value> {
    let explicit_profile = parsed.flag_str("profile").is_some()
        || std::env::var("MBROWSER_PROFILE")
            .ok()
            .filter(|s| !s.is_empty())
            .is_some();

    let (target_profile, route_note) = if explicit_profile {
        let p = profile_name_from(parsed, 999, false)?;
        (p, None)
    } else if let Some(url) = auto_route_url {
        let outcome = iso_commands::auto_route(url).await?;
        if let Some(w) = outcome.warning {
            eprintln!("mbrowser: {w}");
        }
        (
            outcome.profile.unwrap_or_else(P::default_profile),
            outcome.note,
        )
    } else {
        (
            iso_commands::sticky_profile().unwrap_or_else(P::default_profile),
            None,
        )
    };

    assert_profile_exists(&target_profile)?;

    let mut result = if isolation::is_iso_ref(&target_profile) {
        iso_commands::run_page_command(
            &target_profile,
            cmd,
            page_args.clone(),
            parsed.flag_str("tab"),
            parsed.flag_str("domain"),
        )
        .await?
    } else {
        let res = client::call(
            &target_profile,
            cmd,
            page_args.clone(),
            parsed.flag_str("tab"),
            None,
            None,
            None,
        )
        .await?;
        if cmd == "open" {
            if let Some(u) = page_args.get("url").and_then(Value::as_str) {
                let dom = registry::domain_from_url(u);
                registry::record_use(dom.as_deref(), &target_profile);
            }
        }
        res
    };

    if let Some(note) = route_note {
        if let Some(obj) = result.as_object_mut() {
            if let Some(t) = obj.get("text").and_then(Value::as_str) {
                obj.insert("text".into(), json!(format!("{note}\n{t}")));
            }
        }
    }
    Ok(result)
}

async fn dispatch_recipe_command(parsed: &ParsedArgs) -> MbResult<Value> {
    let sub = parsed
        .positional
        .get(1)
        .map(String::as_str)
        .ok_or_else(|| {
            MbError::usage("recipe needs a subcommand: save | list | show | delete | run")
        })?;
    let dir = recipe::recipes_dir();
    match sub {
        "save" => {
            let name = parsed
                .positional
                .get(2)
                .map(String::as_str)
                .ok_or_else(|| MbError::usage("recipe save needs a NAME"))?;
            let (steps, file_desc, file_url_pattern) = load_recipe_payload_from_cli(parsed, 3)?;
            let description = parsed
                .flag_str("description")
                .map(str::to_string)
                .or(file_desc);
            let url_pattern = parsed
                .flag_str("urlPattern")
                .map(str::to_string)
                .or(file_url_pattern);
            recipe::save_recipe_in(&dir, name, steps, description, url_pattern)
        }
        "list" => recipe::list_recipes_in(&dir),
        "show" => {
            let name = parsed
                .positional
                .get(2)
                .map(String::as_str)
                .ok_or_else(|| MbError::usage("recipe show needs a NAME"))?;
            let rec = recipe::load_recipe_in(&dir, name)?;
            Ok(json!({ "ok": true, "recipe": rec }))
        }
        "delete" => {
            let name = parsed
                .positional
                .get(2)
                .map(String::as_str)
                .ok_or_else(|| MbError::usage("recipe delete needs a NAME"))?;
            recipe::delete_recipe_in(&dir, name)
        }
        "run" => {
            let name = parsed
                .positional
                .get(2)
                .map(String::as_str)
                .ok_or_else(|| MbError::usage("recipe run needs a NAME"))?;
            let rec = recipe::load_recipe_in(&dir, name)?;
            let vars = recipe::parse_var_assignments(&parsed.flag_str_list("var"))?;
            let strict = parsed.flag_bool("strict");
            let mut substituted_steps = Vec::with_capacity(rec.steps.len());
            for step in &rec.steps {
                substituted_steps.push(recipe::substitute_vars(step, &vars, strict)?);
            }
            let mut daemon_args = json!({
                "name": rec.name,
                "steps": substituted_steps,
                "continueOnError": parsed.flag_bool("continueOnError"),
                "strict": strict,
            });
            if let Some(d) = parsed.flags.get("delayMs") {
                daemon_args["delayMs"] = d.clone();
            }
            call_page_daemon("recipe-run", daemon_args, parsed, None).await
        }
        other => Err(MbError::usage(format!(
            "unknown recipe subcommand `{other}` (expected save | list | show | delete | run)"
        ))),
    }
}

async fn dispatch_command(cmd: &str, parsed: &ParsedArgs) -> MbResult<Value> {
    if cmd == "fetch-md" {
        let url = parsed
            .positional
            .get(1)
            .map(String::as_str)
            .ok_or_else(|| MbError::usage("fetch-md needs a URL"))?;
        let timeout_ms = match parsed.flag_str("timeout") {
            Some(s) => s
                .parse::<u64>()
                .map_err(|_| MbError::usage(format!("invalid --timeout value `{s}`")))?,
            None => markdown::DEFAULT_TIMEOUT_MS,
        };
        let max_bytes = match parsed.flag_str("maxBytes") {
            Some(s) => s
                .parse::<usize>()
                .map_err(|_| MbError::usage(format!("invalid --max-bytes value `{s}`")))?,
            None => markdown::DEFAULT_MAX_BYTES,
        };
        let pol = policy::Policy::load()?;
        return markdown::fetch_markdown(url, timeout_ms, max_bytes, &pol).await;
    }

    if cmd == "recipe" {
        return dispatch_recipe_command(parsed).await;
    }

    if LIFECYCLE_COMMANDS.contains(&cmd) {
        return match cmd {
            "doctor" => lifecycle::doctor().await,
            "profiles" => lifecycle::profiles().await,
            "envs" => {
                iso_commands::envs_command(parsed.positional.get(1).map(String::as_str)).await
            }
            "route" => {
                let target = parsed
                    .positional
                    .get(1)
                    .map(String::as_str)
                    .ok_or_else(|| MbError::usage("route needs a URL or domain"))?;
                iso_commands::route_command(target).await
            }
            "sites" => registry::sites_command(parsed.positional.get(1).map(String::as_str)),
            "tag" => {
                let name = profile_name_from(parsed, 1, true)?;
                if isolation::is_iso_ref(&name) {
                    return Err(MbError::usage("tag is not used for isolation environments"));
                }
                assert_profile_exists(&name)?;
                let dom = parsed
                    .flag_str("domain")
                    .ok_or_else(|| MbError::usage("tag needs --domain DOMAIN"))?;
                registry::tag_site(&name, dom, parsed.flag_str("label"))
            }
            "start" => {
                let name = profile_name_from(parsed, 1, false)?;
                let url = if parsed.flag_str("profile").is_some() {
                    parsed.positional.get(1).map(String::as_str)
                } else {
                    parsed.positional.get(2).map(String::as_str)
                };
                lifecycle::start(
                    &name,
                    StartArgs {
                        create: parsed.flag_bool("create"),
                        blank: parsed.flag_bool("blank"),
                        headed: parsed.flag_bool("headed"),
                        headless: parsed.flag_bool("headless"),
                        force: parsed.flag_bool("force"),
                        mock_keychain: parsed.flag_bool("mockKeychain"),
                        browser: parsed.flag_str("browser").map(str::to_string),
                        startup_timeout: parsed.flag_f64("startupTimeout"),
                    },
                    url,
                )
                .await
            }
            "login" => {
                let name = profile_name_from(parsed, 1, false)?;
                let url = if parsed.flag_str("profile").is_some() {
                    parsed.positional.get(1).map(String::as_str)
                } else {
                    parsed.positional.get(2).map(String::as_str)
                };
                lifecycle::login(
                    &name,
                    StartArgs {
                        create: parsed.flag_bool("create"),
                        blank: parsed.flag_bool("blank"),
                        headed: true,
                        headless: false,
                        force: parsed.flag_bool("force"),
                        mock_keychain: parsed.flag_bool("mockKeychain"),
                        browser: parsed.flag_str("browser").map(str::to_string),
                        startup_timeout: parsed.flag_f64("startupTimeout"),
                    },
                    url,
                )
                .await
            }
            "attach" => {
                let name = profile_name_from(parsed, 1, true)?;
                lifecycle::attach(&name, parsed.flag_str("cdpUrl")).await
            }
            "status" => {
                let all = parsed.flag_bool("all");
                let name = if all {
                    P::default_profile()
                } else {
                    profile_name_from(parsed, 1, false)?
                };
                lifecycle::status(&name, all).await
            }
            "stop" => {
                let all = parsed.flag_bool("all");
                let name = if all {
                    P::default_profile()
                } else {
                    profile_name_from(parsed, 1, false)?
                };
                lifecycle::stop(&name, all, parsed.flag_bool("keepChrome")).await
            }
            "ping" => {
                let name = profile_name_from(parsed, 1, false)?;
                assert_profile_exists(&name)?;
                lifecycle::ping(&name).await
            }
            _ => unreachable!(),
        };
    }

    if !PAGE_COMMANDS.contains(&cmd) {
        return Err(MbError::new(
            "unknown_command",
            format!("unknown command {cmd}"),
        ));
    }

    if cmd == "batch" {
        let steps = load_steps_from_cli(parsed, 1)?;
        let mut page_args = json!({
            "steps": steps,
            "continueOnError": parsed.flag_bool("continueOnError"),
        });
        if let Some(d) = parsed.flags.get("delayMs") {
            page_args["delayMs"] = d.clone();
        }
        return call_page_daemon("batch", page_args, parsed, None).await;
    }

    let rest = if parsed.positional.len() > 1 {
        &parsed.positional[1..]
    } else {
        &[]
    };
    let page_args = merge_page_flags(command_args(cmd, rest), parsed);
    let route_url = if cmd == "open" {
        parsed.positional.get(1).map(String::as_str)
    } else {
        None
    };
    call_page_daemon(cmd, page_args, parsed, route_url).await
}
