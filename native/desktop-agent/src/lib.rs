//! Shared request validation and control ownership. OS calls live in the Windows adapter.
pub mod policy;
pub mod secrets;
pub mod workspace;

use serde_json::{json, Value};
use std::path::Path;
use std::time::{Duration, Instant};

pub const MAX_LINE: usize = 64 * 1024;
pub const IDLE: Duration = Duration::from_secs(120);
// Clients refresh a held gesture every 3 seconds; do not release between heartbeats.
pub const POINTER_IDLE: Duration = Duration::from_secs(10);
pub const MOUSE_TAKEOVER_THRESHOLD_PX: f64 = 24.0;

pub fn failure(reason: &str) -> Value {
    json!({"ok":false,"error":reason,"reason":reason})
}

pub fn takeover_failure() -> Value {
    json!({
        "ok": false,
        "error": "user-takeover",
        "reason": "user-takeover",
        "message": "Physical mouse moved by user; yielded control. Call resume when user confirms."
    })
}

pub fn policy_failure(message: &str) -> Value {
    json!({
        "ok": false,
        "error": "policy-blocked",
        "reason": "policy-blocked",
        "message": message
    })
}

pub fn partial(reason: &str, sent: usize) -> Value {
    let mut r = failure(reason);
    r["outcome"] = json!("partial");
    r["dispatched"] = json!(if sent == 0 { "none" } else { "dispatched" });
    r["retrySafe"] = json!(sent == 0);
    r["sent"] = json!(sent);
    r
}

pub fn session(req: &Value) -> Result<&str, &'static str> {
    req["session"]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 128 && !s.contains('\0'))
        .ok_or("session-required")
}

pub fn number(
    req: &Value,
    key: &str,
    default: Option<f64>,
    min: f64,
    max: f64,
) -> Result<f64, &'static str> {
    let n = if req.get(key).is_none() {
        default
    } else {
        req[key].as_f64()
    };
    n.filter(|n| n.is_finite() && *n >= min && *n <= max)
        .ok_or("bad-arguments")
}

pub fn modifiers(req: &Value) -> Vec<&'static str> {
    ["shift", "ctrl", "alt", "cmd"]
        .into_iter()
        .filter(|name| {
            req["mods"]
                .as_array()
                .is_some_and(|a| a.iter().any(|v| v.as_str() == Some(name)))
        })
        .collect()
}

#[derive(Debug, PartialEq)]
pub enum Input {
    Move(i32, i32),
    Click(i32, i32, u8, usize),
    Scroll(i32, i32, i32, i32),
    Drag(i32, i32, i32, i32, u64),
    Pointer(i32, i32, bool, String),
    Type(String),
    Press(Vec<u16>),
}

impl Input {
    pub fn is_pointer(&self) -> bool {
        matches!(
            self,
            Input::Move(_, _)
                | Input::Click(_, _, _, _)
                | Input::Scroll(_, _, _, _)
                | Input::Drag(_, _, _, _, _)
        )
    }

    pub fn end_point(&self) -> Option<(i32, i32)> {
        match *self {
            Input::Move(x, y) | Input::Click(x, y, _, _) | Input::Scroll(x, y, _, _) => {
                Some((x, y))
            }
            Input::Drag(_, _, x2, y2, _) => Some((x2, y2)),
            _ => None,
        }
    }
}

pub fn key(name: &str) -> Option<u16> {
    Some(match name.to_ascii_lowercase().as_str() {
        "shift" => 0x10,
        "ctrl" | "control" => 0x11,
        "alt" | "option" => 0x12,
        "cmd" | "win" | "super" | "meta" => 0x5b,
        "delete" | "backspace" => 8,
        "forwarddelete" => 0x2e,
        "tab" => 9,
        "return" | "enter" => 13,
        "escape" | "esc" => 27,
        "space" => 32,
        "left" => 0x25,
        "up" => 0x26,
        "right" => 0x27,
        "down" => 0x28,
        "home" => 0x24,
        "end" => 0x23,
        "pageup" | "page_up" => 0x21,
        "pagedown" | "page_down" => 0x22,
        "insert" => 0x2d,
        n if n.len() == 1 && n.as_bytes()[0].is_ascii_alphanumeric() => {
            n.as_bytes()[0].to_ascii_uppercase() as u16
        }
        n if n.starts_with('f') => {
            let f: u16 = n[1..].parse().ok()?;
            if !(1..=24).contains(&f) {
                return None;
            }
            0x6f + f
        }
        _ => return None,
    })
}

pub fn parse_input(req: &Value, width: i32, height: i32) -> Result<Input, &'static str> {
    let xy = |a, b| -> Result<(i32, i32), &'static str> {
        Ok((
            number(req, a, None, 0., (width - 1) as f64)?.round() as i32,
            number(req, b, None, 0., (height - 1) as f64)?.round() as i32,
        ))
    };
    Ok(match req["op"].as_str().unwrap_or("") {
        "move" => {
            let (x, y) = xy("x", "y")?;
            Input::Move(x, y)
        }
        "click" => {
            let (x, y) = xy("x", "y")?;
            let button = match req["button"].as_str().unwrap_or("left") {
                "left" => 1,
                "middle" => 2,
                "right" => 3,
                _ => return Err("bad-arguments"),
            };
            Input::Click(
                x,
                y,
                button,
                number(req, "count", Some(1.), 1., 3.)? as usize,
            )
        }
        "scroll" => {
            let (x, y) = xy("x", "y")?;
            Input::Scroll(
                x,
                y,
                number(req, "amount", Some(0.), -50., 50.)? as i32,
                number(req, "amountX", Some(0.), -50., 50.)? as i32,
            )
        }
        "drag" => {
            let (x, y) = xy("x", "y")?;
            let (x2, y2) = xy("x2", "y2")?;
            Input::Drag(
                x,
                y,
                x2,
                y2,
                number(req, "ms", Some(300.), 80., 3000.)? as u64,
            )
        }
        "pointer" => {
            let (x, y) = xy("x", "y")?;
            let mask = req["mask"]
                .as_u64()
                .filter(|m| *m <= 1)
                .ok_or("bad-arguments")?;
            let viewer = req["viewer"]
                .as_str()
                .filter(|s| !s.is_empty() && s.len() <= 128)
                .ok_or("bad-arguments")?;
            Input::Pointer(x, y, mask == 1, viewer.into())
        }
        "type" => {
            let s = req["text"]
                .as_str()
                .filter(|s| s.chars().count() <= 4000 && !s.contains('\0'))
                .ok_or("bad-arguments")?;
            Input::Type(s.into())
        }
        "press" => {
            let s = req["keys"]
                .as_str()
                .filter(|s| !s.is_empty() && s.len() <= 40)
                .ok_or("bad-arguments")?;
            let mut keys = Vec::new();
            for name in modifiers(req).into_iter().chain(s.split('+')) {
                let k = key(name).ok_or("bad-arguments")?;
                if !keys.contains(&k) {
                    keys.push(k);
                }
            }
            Input::Press(keys)
        }
        _ => return Err("unknown-op"),
    })
}

#[derive(Debug, Clone)]
pub struct BatchSpec {
    pub steps: Vec<Value>,
    pub stop_on_error: bool,
    pub yield_on_mouse_move: bool,
}

pub fn parse_batch_request(req: &Value) -> Result<BatchSpec, &'static str> {
    let steps = req
        .get("steps")
        .and_then(Value::as_array)
        .filter(|arr| !arr.is_empty() && arr.len() <= 200)
        .ok_or("bad-arguments")?;
    for step in steps {
        let Some(obj) = step.as_object() else {
            return Err("bad-arguments");
        };
        let op = obj.get("op").and_then(Value::as_str).unwrap_or("");
        if op.is_empty() || op == "batch" {
            return Err("bad-arguments");
        }
    }
    Ok(BatchSpec {
        steps: steps.clone(),
        stop_on_error: req
            .get("stopOnError")
            .and_then(Value::as_bool)
            .unwrap_or(true),
        yield_on_mouse_move: req
            .get("yieldOnMouseMove")
            .and_then(Value::as_bool)
            .unwrap_or(true),
    })
}

/// Evaluates deterministic StateAct finish-gate assertions (P2-6).
pub fn evaluate_verify(req: &Value, fg_title: Option<&str>, fg_process: Option<&str>) -> Value {
    let mut checks = Vec::new();
    let mut all_passed = true;

    let title_expect = req
        .get("foregroundTitleContains")
        .or_else(|| req.get("windowTitleContains"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if let Some(expected) = title_expect {
        let actual = fg_title.unwrap_or("");
        let passed = actual
            .to_ascii_lowercase()
            .contains(&expected.to_ascii_lowercase());
        if !passed {
            all_passed = false;
        }
        checks.push(json!({
            "check": "foregroundTitleContains",
            "expected": expected,
            "actualTitle": actual,
            "passed": passed
        }));
    }

    let proc_expect = req
        .get("foregroundProcess")
        .or_else(|| req.get("frontApp"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if let Some(expected) = proc_expect {
        let actual = fg_process.unwrap_or("");
        let exp_norm = expected
            .to_ascii_lowercase()
            .trim_end_matches(".exe")
            .to_string();
        let act_norm = actual
            .to_ascii_lowercase()
            .trim_end_matches(".exe")
            .to_string();
        let passed =
            !act_norm.is_empty() && (act_norm == exp_norm || actual.eq_ignore_ascii_case(expected));
        if !passed {
            all_passed = false;
        }
        checks.push(json!({
            "check": "foregroundProcess",
            "expected": expected,
            "actualProcess": actual,
            "passed": passed
        }));
    }

    let file_expect = req
        .get("fileExists")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if let Some(path) = file_expect {
        let passed = Path::new(path).exists();
        if !passed {
            all_passed = false;
        }
        checks.push(json!({
            "check": "fileExists",
            "path": path,
            "passed": passed
        }));
    }

    if checks.is_empty() {
        return failure("bad-arguments");
    }

    json!({
        "ok": true,
        "passed": all_passed,
        "checks": checks
    })
}

/// A generation makes release/resume irrevocable for an already-running request,
/// even when another request immediately reacquires the same session name.
#[derive(Default)]
pub struct Control {
    holder: Option<String>,
    until: Option<Instant>,
    pub halted: bool,
    pub halt_reason: Option<String>,
    generation: u64,
    last_injected_cursor: Option<(i32, i32)>,
    last_injected_at: Option<Instant>,
}

impl Control {
    pub fn halt_error(&self) -> &'static str {
        if self.halt_reason.as_deref() == Some("user-takeover") {
            "user-takeover"
        } else {
            "user-stopped"
        }
    }
    pub fn holder(&self, now: Instant) -> Option<&str> {
        self.holder
            .as_deref()
            .filter(|_| self.until.is_some_and(|end| now < end))
    }
    pub fn acquire(
        &mut self,
        owner: &str,
        now: Instant,
        duration: Duration,
    ) -> Result<u64, &'static str> {
        if self.halted {
            return Err(self.halt_error());
        }
        if self.holder(now).is_some_and(|s| s != owner) {
            return Err("busy");
        }
        if self.holder(now).is_none() {
            self.generation = self.generation.wrapping_add(1);
        }
        self.holder = Some(owner.into());
        self.until = Some(now + duration);
        Ok(self.generation)
    }
    pub fn check(
        &mut self,
        owner: &str,
        generation: u64,
        now: Instant,
    ) -> Result<(), &'static str> {
        if self.halted {
            return Err(self.halt_error());
        }
        if generation != self.generation || self.holder(now) != Some(owner) {
            return Err("interrupted");
        }
        self.until = Some(now + IDLE);
        Ok(())
    }
    pub fn record_injected_cursor(&mut self, x: i32, y: i32, now: Instant) {
        self.last_injected_cursor = Some((x, y));
        self.last_injected_at = Some(now);
    }
    pub fn check_mouse_takeover(
        &mut self,
        owner: &str,
        live: (i32, i32),
        now: Instant,
    ) -> Result<(), &'static str> {
        if owner == "remote-screen" {
            return Ok(());
        }
        if self.holder(now) != Some(owner) {
            return Ok(());
        }
        let (Some((px, py)), Some(at)) = (self.last_injected_cursor, self.last_injected_at) else {
            return Ok(());
        };
        if now.saturating_duration_since(at) > IDLE {
            return Ok(());
        }
        let dx = (live.0 - px) as f64;
        let dy = (live.1 - py) as f64;
        if (dx * dx + dy * dy).sqrt() > MOUSE_TAKEOVER_THRESHOLD_PX {
            self.halted = true;
            self.halt_reason = Some("user-takeover".into());
            self.invalidate();
            return Err("user-takeover");
        }
        Ok(())
    }
    pub fn release(&mut self, owner: &str) {
        if self.holder.as_deref() == Some(owner) {
            self.invalidate();
        }
    }
    fn invalidate(&mut self) {
        self.holder = None;
        self.until = None;
        self.last_injected_cursor = None;
        self.last_injected_at = None;
        self.generation = self.generation.wrapping_add(1);
    }
    pub fn stop(&mut self, now: Instant) {
        if self.holder(now).is_some() {
            self.halted = true;
            self.halt_reason = Some("user-stopped".into());
            self.invalidate();
        }
    }
    pub fn resume(&mut self) {
        self.halted = false;
        self.halt_reason = None;
        self.invalidate();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!(
            "multicc-desktop-agent-test-{}-{}",
            tag,
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn release_reacquire_never_revives_old_input() {
        let mut c = Control::default();
        let t = Instant::now();
        let g = c.acquire("a", t, IDLE).unwrap();
        c.release("a");
        c.acquire("a", t, IDLE).unwrap();
        assert_eq!(c.check("a", g, t), Err("interrupted"));
    }
    #[test]
    fn stop_requires_explicit_resume_and_keeps_old_work_cancelled() {
        let mut c = Control::default();
        let t = Instant::now();
        c.stop(t);
        assert!(!c.halted);
        let g = c.acquire("a", t, IDLE).unwrap();
        c.stop(t);
        assert_eq!(c.halt_reason.as_deref(), Some("user-stopped"));
        assert_eq!(c.check("a", g, t), Err("user-stopped"));
        assert_eq!(c.acquire("b", t, IDLE), Err("user-stopped"));
        c.resume();
        assert_eq!(c.halt_reason, None);
        c.acquire("a", t, IDLE).unwrap();
        assert_eq!(c.check("a", g, t), Err("interrupted"));
    }
    #[test]
    fn ownership_and_expiry() {
        let mut c = Control::default();
        let t = Instant::now();
        let g = c.acquire("a", t, IDLE).unwrap();
        c.release("b");
        assert_eq!(c.acquire("b", t, IDLE), Err("busy"));
        assert_eq!(c.check("a", g, t + IDLE), Err("interrupted"));
        assert!(c.acquire("b", t + IDLE, IDLE).is_ok());
    }
    #[test]
    fn mouse_takeover_halts_beyond_24px_and_requires_resume() {
        let mut c = Control::default();
        let t = Instant::now();
        c.acquire("sess-1", t, IDLE).unwrap();
        c.record_injected_cursor(100, 100, t);
        // Small jitter within 24px threshold is allowed.
        assert_eq!(c.check_mouse_takeover("sess-1", (115, 110), t), Ok(()));
        assert!(!c.halted);
        // Physical move > 24px triggers immediate takeover halt.
        assert_eq!(
            c.check_mouse_takeover("sess-1", (140, 100), t),
            Err("user-takeover")
        );
        assert!(c.halted);
        assert_eq!(c.halt_reason.as_deref(), Some("user-takeover"));
        assert_eq!(c.acquire("sess-1", t, IDLE), Err("user-takeover"));
        // Explicit resume clears halt and allows reacquiring.
        c.resume();
        assert!(!c.halted);
        assert_eq!(c.halt_reason, None);
        assert!(c.acquire("sess-1", t, IDLE).is_ok());
    }
    #[test]
    fn validates_input_before_any_injection() {
        for req in [
            json!({"op":"click","x":999,"y":5}),
            json!({"op":"type","text":"a\u{0}b"}),
            json!({"op":"press","keys":"ctrl+unknown"}),
            json!({"op":"pointer","x":0,"y":0,"mask":2,"viewer":"v"}),
            json!({"op":"scroll","x":0,"y":0,"amount":1e30}),
        ] {
            assert!(parse_input(&req, 800, 600).is_err(), "{req}");
        }
        assert_eq!(key("delete"), Some(8));
        assert_eq!(key("forwarddelete"), Some(46));
        assert_eq!(
            parse_input(
                &json!({"op":"press","keys":"ctrl+c","mods":["ctrl","shift","bad"]}),
                800,
                600
            ),
            Ok(Input::Press(vec![16, 17, 67]))
        );
        assert!(parse_input(&json!({"op":"type","text":"中文🙂"}), 800, 600).is_ok());
        assert_eq!(partial("interrupted", 1)["retrySafe"], false);
    }

    #[test]
    fn policy_engine_enforces_blocked_ops_blocked_apps_and_allowed_apps() {
        let dir = temp_dir("policy");
        let missing = dir.join("missing.json");
        let default_policy = policy::load_policy_from(&missing);
        assert!(default_policy.yield_on_mouse_move);
        assert!(policy::check_policy(&default_policy, "click", Some("notepad.exe")).is_ok());

        let policy_file = dir.join("desktop-policy.json");
        fs::write(
            &policy_file,
            r#"{
                "allowedApps": ["notepad", "chrome.exe"],
                "blockedApps": ["cmd.exe"],
                "blockedOps": ["drag"],
                "yieldOnMouseMove": false,
                "autoOverlay": true
            }"#,
        )
        .unwrap();
        let loaded = policy::load_policy_from(&policy_file);
        assert!(!loaded.yield_on_mouse_move);
        assert!(loaded.auto_overlay);
        assert!(policy::check_policy(&loaded, "drag", Some("notepad.exe")).is_err());
        assert!(policy::check_policy(&loaded, "click", Some("cmd.exe")).is_err());
        assert!(policy::check_policy(&loaded, "click", Some("firefox.exe")).is_err());
        assert!(policy::check_policy(&loaded, "click", Some("notepad.exe")).is_ok());
        assert!(policy::check_policy(&loaded, "click", Some("Chrome")).is_ok());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn secrets_loader_validates_names_reads_array_and_refuses_symlinks() {
        let dir = temp_dir("secrets");
        let vault = dir.join("secrets.json");
        fs::write(
            &vault,
            r#"[{"name":"API_KEY.prod-1","value":"super-secret-value"}]"#,
        )
        .unwrap();

        assert_eq!(
            secrets::load_secret_from(&vault, "API_KEY.prod-1"),
            Ok(secrets::SecretString::new("super-secret-value"))
        );
        assert_eq!(
            secrets::load_secret_from(&vault, "UNKNOWN"),
            Err("secret-not-found")
        );
        assert_eq!(
            secrets::load_secret_from(&vault, "../bad/name"),
            Err("bad-arguments")
        );
        assert!(!secrets::is_valid_secret_name(""));
        assert!(!secrets::is_valid_secret_name(&"a".repeat(65)));

        #[cfg(unix)]
        {
            let link = dir.join("secrets-link.json");
            std::os::unix::fs::symlink(&vault, &link).unwrap();
            assert_eq!(
                secrets::load_secret_from(&link, "API_KEY.prod-1"),
                Err("secret-symlink-refused")
            );
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn workspace_detection_and_mxc_manifest_generation() {
        let normal = workspace::detect_workspace_from_env(1, "Default".into(), |k| match k {
            "USERNAME" => Some("alice".into()),
            _ => None,
        });
        assert!(!normal.isolated_desktop);
        assert!(!normal.mxc_managed);
        assert_eq!(normal.principal, "alice");

        let mxc = workspace::detect_workspace_from_env(2, "AgentDesk".into(), |k| match k {
            "USERNAME" => Some("WDAGUtilityAccount".into()),
            "MULTICC_MXC_CONTAINER" => Some("1".into()),
            _ => None,
        });
        assert!(mxc.isolated_desktop);
        assert!(mxc.mxc_managed);
        assert_eq!(mxc.to_json()["desktopName"], "AgentDesk");

        let mut pol = policy::DesktopPolicy::default();
        pol.blocked_apps.push("powershell.exe".into());
        let manifest = workspace::mxc_policy_manifest(&pol);
        assert_eq!(manifest["engine"], "microsoft-execution-container");
        assert_eq!(manifest["isolation"]["requireDedicatedDesktop"], true);
        assert_eq!(manifest["applications"]["blocked"][0], "powershell.exe");
        assert_eq!(manifest["inputGuards"]["takeoverThresholdPx"], 24.0);
    }

    #[test]
    fn batch_parser_and_verify_evaluator() {
        assert!(parse_batch_request(&json!({"op":"batch","steps":[]})).is_err());
        assert!(parse_batch_request(&json!({"op":"batch","steps":[{"op":"batch"}]})).is_err());
        let spec = parse_batch_request(&json!({
            "op": "batch",
            "steps": [{"op":"click","x":10,"y":20},{"op":"wait","ms":50}],
            "stopOnError": false,
            "yieldOnMouseMove": true
        }))
        .unwrap();
        assert_eq!(spec.steps.len(), 2);
        assert!(!spec.stop_on_error);
        assert!(spec.yield_on_mouse_move);

        let dir = temp_dir("verify");
        let f = dir.join("done.txt");
        fs::write(&f, "ok").unwrap();

        let pass = evaluate_verify(
            &json!({
                "op": "verify",
                "foregroundTitleContains": "Invoice",
                "foregroundProcess": "chrome",
                "fileExists": f.to_string_lossy()
            }),
            Some("Q4 Invoice - Google Chrome"),
            Some("chrome.exe"),
        );
        assert_eq!(pass["ok"], true);
        assert_eq!(pass["passed"], true);
        assert_eq!(pass["checks"].as_array().unwrap().len(), 3);

        let fail = evaluate_verify(
            &json!({
                "op": "verify",
                "foregroundTitleContains": "MissingTitle",
                "foregroundProcess": "notepad"
            }),
            Some("Other Window"),
            Some("chrome.exe"),
        );
        assert_eq!(fail["ok"], true);
        assert_eq!(fail["passed"], false);

        assert_eq!(
            evaluate_verify(&json!({"op":"verify"}), None, None)["ok"],
            false
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
