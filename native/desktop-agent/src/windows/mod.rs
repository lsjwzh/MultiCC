//! Windows runs in the signed-in user's desktop, never as a session-0 service.
mod capture;
mod focus;
mod input;
mod ipc;

use multicc_desktop_agent::{
    evaluate_verify, failure, number, parse_batch_request, parse_input, partial, policy,
    policy_failure, secrets, session, takeover_failure, workspace, Control, Input, IDLE,
    POINTER_IDLE,
};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex, OnceLock,
};
use std::time::{Duration, Instant};
use windows_sys::Win32::{
    Foundation::*,
    System::{StationsAndDesktops::*, Threading::*},
    UI::{HiDpi::*, WindowsAndMessaging::*},
};

pub(super) struct State {
    control: Arc<Mutex<Control>>,
    input: Mutex<input::HeldInput>,
    watching: AtomicBool,
}

static STATE: OnceLock<Arc<State>> = OnceLock::new();

pub fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let pipe =
        std::env::var("MULTICC_AGENT_PIPE").unwrap_or_else(|_| r"\\.\pipe\multicc-agent".into());
    let runtime = tokio::runtime::Runtime::new()?;
    if args.first().map(String::as_str) != Some("serve") {
        let req = if args.first().map(String::as_str) == Some("--raw") {
            args.get(1).cloned().ok_or("--raw needs a JSON request")?
        } else {
            json!({"op":args.first().map(String::as_str).unwrap_or("status"),"session":"cli"})
                .to_string()
        };
        let reply = runtime.block_on(ipc::client(&pipe, &req))?;
        println!("{reply}");
        if serde_json::from_str::<Value>(&reply)?["ok"] == false {
            return Err("agent refused request".into());
        }
        return Ok(());
    }
    // All coordinates and screenshots use primary-monitor physical pixels, regardless of scaling.
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let state = Arc::new(State {
        control: Arc::new(Mutex::new(Control::default())),
        input: Mutex::new(input::HeldInput::default()),
        watching: AtomicBool::new(false),
    });
    STATE.set(state.clone()).map_err(|_| "already started")?;
    watch(state.clone());
    runtime.block_on(ipc::serve(&pipe, state))?;
    Ok(())
}

/// A locked desktop, UAC secure desktop or inaccessible input desktop is refused.
pub(super) fn desktop_ready() -> bool {
    unsafe {
        let mut session_id = 0;
        if windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId(
            GetCurrentProcessId(),
            &mut session_id,
        ) == 0
            || session_id == 0
        {
            return false;
        }
        let d = OpenInputDesktop(0, 0, DESKTOP_READOBJECTS);
        if d.is_null() {
            return false;
        }
        let mut name = [0u16; 256];
        let mut needed = 0;
        let ok =
            GetUserObjectInformationW(d, UOI_NAME, name.as_mut_ptr().cast(), 512, &mut needed) != 0;
        CloseDesktop(d);
        ok && String::from_utf16_lossy(&name[..name.iter().position(|v| *v == 0).unwrap_or(256)])
            .eq_ignore_ascii_case("default")
    }
}

pub(super) fn cursor_pos() -> Option<(i32, i32)> {
    unsafe {
        let mut pt = POINT { x: 0, y: 0 };
        if GetCursorPos(&mut pt) != 0 {
            Some((pt.x, pt.y))
        } else {
            None
        }
    }
}

pub(super) fn foreground_info() -> (Option<String>, Option<String>) {
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_null() {
            return (None, None);
        }
        let mut title_buf = [0u16; 512];
        let title_len = GetWindowTextW(hwnd, title_buf.as_mut_ptr(), title_buf.len() as i32);
        let title = if title_len > 0 {
            Some(String::from_utf16_lossy(&title_buf[..title_len as usize]))
        } else {
            None
        };

        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, &mut pid);
        let process = if pid != 0 {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if !handle.is_null() {
                let mut path_buf = [0u16; 512];
                let mut size = path_buf.len() as u32;
                let ok = QueryFullProcessImageNameW(handle, 0, path_buf.as_mut_ptr(), &mut size);
                CloseHandle(handle);
                if ok != 0 && size > 0 {
                    let full = String::from_utf16_lossy(&path_buf[..size as usize]);
                    Path::new(&full)
                        .file_name()
                        .and_then(|s| s.to_str())
                        .map(|s| s.to_string())
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        };
        (title, process)
    }
}

fn sensitive_focus() -> bool {
    unsafe {
        let mut info: GUITHREADINFO = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<GUITHREADINFO>() as u32;
        if GetGUIThreadInfo(0, &mut info) == 0 || info.hwndFocus.is_null() {
            return true;
        }
        let mut class = [0u16; 256];
        let n = GetClassNameW(info.hwndFocus, class.as_mut_ptr(), 256);
        let name = String::from_utf16_lossy(&class[..n.max(0) as usize]).to_ascii_lowercase();
        (name.contains("edit") && GetWindowLongW(info.hwndFocus, GWL_STYLE) & ES_PASSWORD != 0)
            || name.contains("credential")
            || name.contains("password")
    }
}

/// Blocks OS credential / UAC prompts even during explicit `type-secret`.
pub(super) fn credential_prompt_focus() -> bool {
    unsafe {
        let mut info: GUITHREADINFO = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<GUITHREADINFO>() as u32;
        if GetGUIThreadInfo(0, &mut info) == 0 || info.hwndFocus.is_null() {
            return false;
        }
        let mut class = [0u16; 256];
        let n = GetClassNameW(info.hwndFocus, class.as_mut_ptr(), 256);
        let name = String::from_utf16_lossy(&class[..n.max(0) as usize]).to_ascii_lowercase();
        name.contains("credential")
    }
}

unsafe extern "system" fn keyboard(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    if code >= 0 && (w == WM_KEYDOWN as usize || w == WM_SYSKEYDOWN as usize) {
        let event = &*(l as *const KBDLLHOOKSTRUCT);
        // Injected Escape must not silence the physical Esc emergency stop.
        if event.vkCode == 27 && event.flags & LLKHF_INJECTED == 0 {
            if let Some(state) = STATE.get() {
                state.control.lock().unwrap().stop(Instant::now());
            }
        }
    }
    CallNextHookEx(std::ptr::null_mut(), code, w, l)
}

fn watch(state: Arc<State>) {
    let keys = state.clone();
    std::thread::spawn(move || unsafe {
        let hook = SetWindowsHookExW(
            WH_KEYBOARD_LL,
            Some(keyboard),
            windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(std::ptr::null()),
            0,
        );
        if hook.is_null() {
            return;
        }
        keys.watching.store(true, Ordering::Release);
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        keys.watching.store(false, Ordering::Release);
        UnhookWindowsHookEx(hook);
    });
    // A lost pointer-up, expired lease, local Esc or lock releases only our own held input.
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_millis(20));
        if let Ok(mut input) = state.input.try_lock() {
            if let Some(pointer) = input.pointer.as_ref() {
                let now = Instant::now();
                let c = state.control.lock().unwrap();
                if c.halted
                    || c.holder(now) != Some(pointer.owner.as_str())
                    || now.duration_since(pointer.at) > POINTER_IDLE
                    || !desktop_ready()
                {
                    drop(c);
                    input.release();
                }
            }
        }
    });
}

impl State {
    fn check_takeover(&self, owner: &str, enabled: bool) -> Result<(), &'static str> {
        if !enabled {
            return Ok(());
        }
        if let Some(live) = cursor_pos() {
            self.control
                .lock()
                .unwrap()
                .check_mouse_takeover(owner, live, Instant::now())?;
        }
        Ok(())
    }

    fn dispatch_type_secret(&self, req: &Value, owner: &str, cancel: &Arc<AtomicBool>) -> Value {
        let (_, fg_proc) = foreground_info();
        let pol = policy::load_policy();
        if let Err(msg) = policy::check_policy(&pol, "type-secret", fg_proc.as_deref()) {
            return policy_failure(&msg);
        }
        let Some(secret_name) = req["secretName"].as_str() else {
            return failure("bad-arguments");
        };
        let force_totp = req.get("totp").and_then(Value::as_bool).unwrap_or(false);
        let raw_secret = match secrets::load_secret(secret_name) {
            Ok(v) => v,
            Err(e) => return failure(e),
        };
        let (secret_val, is_totp) =
            match secrets::prepare_secret_for_injection(&raw_secret, force_totp, None) {
                Ok(pair) => pair,
                Err(e) => return failure(e),
            };
        if secret_val.char_len() > 4000 || secret_val.expose().contains('\0') {
            return failure("bad-arguments");
        }
        let started = Instant::now();
        let mut held = loop {
            if cancel.load(Ordering::Acquire) {
                return partial("interrupted", 0);
            }
            if let Ok(lock) = self.input.try_lock() {
                break lock;
            }
            if started.elapsed() > Duration::from_secs(3) {
                return failure("busy");
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        if !desktop_ready() {
            return failure("screen-locked");
        }
        if credential_prompt_focus() {
            return failure("protected-app");
        }
        let generation = match self
            .control
            .lock()
            .unwrap()
            .acquire(owner, Instant::now(), IDLE)
        {
            Ok(g) => g,
            Err("user-takeover") => return takeover_failure(),
            Err(e) => return failure(e),
        };
        let check = || {
            if cancel.load(Ordering::Acquire) {
                return Err("interrupted");
            }
            if !self.watching.load(Ordering::Acquire) {
                return Err("no-display");
            }
            if !desktop_ready() {
                return Err("screen-locked");
            }
            self.control
                .lock()
                .unwrap()
                .check(owner, generation, Instant::now())
        };
        let mut sent = 0;
        let secret_len = secret_val.char_len();
        match held.type_secret(secret_val.expose(), &check, &mut sent) {
            // Never echo or log the secret value, seed, URI, or generated OTP code.
            Ok(()) => secrets::secret_injection_response(secret_name, is_totp, secret_len),
            Err(e) => {
                held.release();
                partial(e, sent)
            }
        }
    }

    fn dispatch_batch(&self, req: &Value, owner: &str, cancel: &Arc<AtomicBool>) -> Value {
        let (_, fg_proc) = foreground_info();
        let pol = policy::load_policy();
        if let Err(msg) = policy::check_policy(&pol, "batch", fg_proc.as_deref()) {
            return policy_failure(&msg);
        }
        let spec = match parse_batch_request(req) {
            Ok(s) => s,
            Err(e) => return failure(e),
        };
        // Acquire / validate lease once at batch entry.
        if let Err(e) = self
            .control
            .lock()
            .unwrap()
            .acquire(owner, Instant::now(), IDLE)
        {
            return if e == "user-takeover" {
                takeover_failure()
            } else {
                failure(e)
            };
        }

        let mut results = Vec::with_capacity(spec.steps.len());
        let mut completed = 0usize;
        let mut stopped_reason: Option<String> = None;

        for raw_step in &spec.steps {
            if cancel.load(Ordering::Acquire) {
                stopped_reason = Some("interrupted".into());
                break;
            }
            if !desktop_ready() {
                stopped_reason = Some("screen-locked".into());
                break;
            }
            {
                let c = self.control.lock().unwrap();
                if c.halted {
                    stopped_reason = Some(c.halt_error().into());
                    break;
                }
            }
            if let Err("user-takeover") = self.check_takeover(owner, spec.yield_on_mouse_move) {
                results.push(takeover_failure());
                stopped_reason = Some("user-takeover".into());
                break;
            }

            let step_op = raw_step["op"].as_str().unwrap_or("");
            if step_op == "wait" {
                let ms = match number(raw_step, "ms", Some(100.), 0., 30_000.) {
                    Ok(v) => v as u64,
                    Err(e) => {
                        results.push(failure(e));
                        if spec.stop_on_error {
                            stopped_reason = Some(e.into());
                            break;
                        }
                        continue;
                    }
                };
                let deadline = Instant::now() + Duration::from_millis(ms);
                let mut aborted: Option<&'static str> = None;
                while Instant::now() < deadline {
                    if cancel.load(Ordering::Acquire) {
                        aborted = Some("interrupted");
                        break;
                    }
                    {
                        let c = self.control.lock().unwrap();
                        if c.halted {
                            aborted = Some(c.halt_error());
                            break;
                        }
                    }
                    if let Err("user-takeover") =
                        self.check_takeover(owner, spec.yield_on_mouse_move)
                    {
                        results.push(takeover_failure());
                        aborted = Some("user-takeover");
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(25));
                }
                if let Some(reason) = aborted {
                    stopped_reason = Some(reason.into());
                    break;
                }
                results.push(json!({"ok": true, "op": "wait", "ms": ms}));
                completed += 1;
                continue;
            }

            let mut step_req = raw_step.clone();
            if let Some(obj) = step_req.as_object_mut() {
                obj.insert("session".into(), json!(owner));
                if !obj.contains_key("allowSystem") && req.get("allowSystem").is_some() {
                    obj.insert("allowSystem".into(), req["allowSystem"].clone());
                }
                if !obj.contains_key("yieldOnMouseMove") {
                    obj.insert(
                        "yieldOnMouseMove".into(),
                        json!(spec.yield_on_mouse_move),
                    );
                }
            }
            let res = self.dispatch(step_req, cancel.clone());
            let ok = res["ok"] == true;
            results.push(res.clone());
            if ok {
                completed += 1;
            } else if spec.stop_on_error {
                let reason = res["reason"]
                    .as_str()
                    .or_else(|| res["error"].as_str())
                    .unwrap_or("step-failed")
                    .to_string();
                stopped_reason = Some(reason);
                break;
            }
        }

        let all_ok = stopped_reason.is_none() && completed == spec.steps.len();
        let mut reply = json!({
            "ok": all_ok,
            "completed": completed,
            "total": spec.steps.len(),
            "results": results
        });
        if let Some(reason) = stopped_reason {
            reply["stoppedReason"] = json!(reason);
            if reason == "user-takeover" {
                reply["error"] = json!("user-takeover");
                reply["message"] = json!(
                    "Physical mouse moved by user; yielded control. Call resume when user confirms."
                );
            }
        }
        reply
    }

    pub(super) fn dispatch(&self, req: Value, cancel: Arc<AtomicBool>) -> Value {
        let op = req["op"].as_str().unwrap_or("");
        if op == "ping" {
            return json!({"ok":true,"pong":true,"version":env!("CARGO_PKG_VERSION")});
        }
        if op == "status" {
            let c = self.control.lock().unwrap();
            let (w, h) = capture::size();
            let ws = workspace::current_workspace();
            return json!({
                "ok": true,
                "backend": "win32-gdi",
                "screenLocked": !desktop_ready(),
                "accessibility": self.watching.load(Ordering::Acquire),
                "screenRecording": desktop_ready(),
                "screen": {"width": w, "height": h},
                "workspace": ws.to_json(),
                "features": {
                    "batch": true,
                    "verify": true,
                    "zeroContextSecrets": true,
                    "totp": true,
                    "mouseTakeoverYield": true,
                    "mxcPolicy": true
                },
                "control": {
                    "halted": c.halted,
                    "haltReason": c.halt_reason,
                    "leaseHolder": c.holder(Instant::now()),
                    "escWatch": self.watching.load(Ordering::Acquire)
                }
            });
        }
        if op == "verify" {
            let (fg_title, fg_proc) = foreground_info();
            return evaluate_verify(&req, fg_title.as_deref(), fg_proc.as_deref());
        }
        if op == "snap" {
            return capture::snap(&req);
        }
        if op == "unlock" {
            return failure("unlock-unsupported");
        }
        if op == "resume" {
            self.control.lock().unwrap().resume();
            if let Ok(mut input) = self.input.try_lock() {
                input.release();
            }
            return json!({"ok":true});
        }
        if op.is_empty() {
            return failure("op-required");
        }
        if ![
            "release",
            "lease",
            "move",
            "click",
            "scroll",
            "drag",
            "pointer",
            "type",
            "type-secret",
            "press",
            "batch",
        ]
        .contains(&op)
        {
            return failure("unknown-op");
        }
        let owner = match session(&req) {
            Ok(s) => s,
            Err(e) => return failure(e),
        };
        if op == "release" {
            self.control.lock().unwrap().release(owner);
            if let Ok(mut input) = self.input.try_lock() {
                if input.pointer.as_ref().is_some_and(|p| p.owner == owner) {
                    input.release();
                }
            }
            return json!({"ok":true});
        }
        if !self.watching.load(Ordering::Acquire) {
            return failure("no-display");
        }
        if !desktop_ready() {
            return failure("screen-locked");
        }
        if op == "lease" {
            if ["anonymous", "remote-screen"].contains(&owner) {
                return failure("not-allowed");
            }
            let secs = match number(&req, "seconds", Some(120.), 5., 120.) {
                Ok(n) => n,
                Err(e) => return failure(e),
            };
            return match self.control.lock().unwrap().acquire(
                owner,
                Instant::now(),
                Duration::from_secs_f64(secs),
            ) {
                Ok(_) => json!({"ok":true}),
                Err("user-takeover") => takeover_failure(),
                Err(e) => failure(e),
            };
        }
        if op == "batch" {
            return self.dispatch_batch(&req, owner, &cancel);
        }
        if req["allowSystem"] != true {
            return failure("not-allowed");
        }
        if op == "type-secret" {
            return self.dispatch_type_secret(&req, owner, &cancel);
        }

        let (_, fg_proc) = foreground_info();
        let pol = policy::load_policy();
        if let Err(msg) = policy::check_policy(&pol, op, fg_proc.as_deref()) {
            return policy_failure(&msg);
        }

        let (w, h) = capture::size();
        let action = match parse_input(&req, w, h) {
            Ok(a) => a,
            Err(e) => return failure(e),
        };
        let started = Instant::now();
        let mut held = loop {
            if cancel.load(Ordering::Acquire) {
                return partial("interrupted", 0);
            }
            if let Ok(lock) = self.input.try_lock() {
                break lock;
            }
            if started.elapsed() > Duration::from_secs(3) {
                return failure("busy");
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        if !desktop_ready() {
            return failure("screen-locked");
        }
        if held.conflicts(&action, owner) {
            return failure("busy");
        }
        let yield_enabled = req
            .get("yieldOnMouseMove")
            .and_then(Value::as_bool)
            .unwrap_or(pol.yield_on_mouse_move);
        if action.is_pointer() {
            if let Err("user-takeover") = self.check_takeover(owner, yield_enabled) {
                return takeover_failure();
            }
        }
        if matches!(&action, Input::Type(_) | Input::Press(_)) && sensitive_focus() {
            return failure("protected-app");
        }
        let focus = if matches!(&action, Input::Type(_) | Input::Press(_)) {
            match focus::FocusGuard::new() {
                Ok(f) => Some(f),
                Err(e) => return failure(e),
            }
        } else {
            None
        };
        let generation = match self
            .control
            .lock()
            .unwrap()
            .acquire(owner, Instant::now(), IDLE)
        {
            Ok(g) => g,
            Err("user-takeover") => return takeover_failure(),
            Err(e) => return failure(e),
        };
        let end_point = action.end_point();
        let check = || {
            if cancel.load(Ordering::Acquire) {
                return Err("interrupted");
            }
            if !self.watching.load(Ordering::Acquire) {
                return Err("no-display");
            }
            if !desktop_ready() {
                return Err("screen-locked");
            }
            if let Some(focus) = &focus {
                focus.check()?;
            }
            self.control
                .lock()
                .unwrap()
                .check(owner, generation, Instant::now())
        };
        let mut sent = 0;
        match held.perform(action, &req, owner, &check, &mut sent) {
            Ok(()) => {
                if let Some((ex, ey)) = end_point {
                    let pos = cursor_pos().unwrap_or((ex, ey));
                    self.control
                        .lock()
                        .unwrap()
                        .record_injected_cursor(pos.0, pos.1, Instant::now());
                }
                json!({"ok":true,"op":op})
            }
            Err(e) => {
                held.release();
                partial(e, sent)
            }
        }
    }
}
