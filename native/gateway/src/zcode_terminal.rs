//! Interactive ZCode terminal launcher (`multicc-gateway zcode-terminal`).
//! Replaces `src/cli-adapters/zcode-terminal.cjs`.

use multicc_core::zcode_app_server::{is_zcode_script_path, zcode_builtin_provider_config};
use std::ffi::OsString;
use std::path::PathBuf;
use std::process::{Command, Stdio};

fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .filter(|s| !s.is_empty())
        .or_else(|| std::env::var_os("USERPROFILE").filter(|s| !s.is_empty()))
        .map(PathBuf::from)
        .unwrap_or_default()
}

fn vendor_config_path() -> PathBuf {
    if let Some(settings) = std::env::var_os("ZCODE_SETTINGS").filter(|s| !s.is_empty()) {
        return PathBuf::from(settings);
    }
    let base = std::env::var_os("ZCODE_DATA_BASE_DIR")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(home_dir);
    base.join(".zcode").join("cli").join("config.json")
}

/// The installed ZCode JavaScript engine is a vendor executable. Native
/// installations can provide a directly executable engine with the same CLI.
pub(crate) fn engine_command(engine: &str) -> (OsString, Vec<OsString>) {
    if is_zcode_script_path(engine) {
        let runtime = std::env::var_os("MULTICC_NODE_BIN")
            .filter(|value| !value.to_string_lossy().trim().is_empty())
            .unwrap_or_else(|| "node".into());
        (runtime, vec![engine.into()])
    } else {
        (engine.into(), Vec::new())
    }
}

pub fn run(args: &[String]) -> i32 {
    let mut engine = "zcode".to_string();
    let mut model: Option<String> = None;
    let mut resume: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--engine" if i + 1 < args.len() => {
                i += 1;
                engine = args[i].clone();
            }
            "--model" if i + 1 < args.len() => {
                i += 1;
                model = Some(args[i].clone());
            }
            "--resume" if i + 1 < args.len() => {
                i += 1;
                resume = Some(args[i].clone());
            }
            _ => {}
        }
        i += 1;
    }

    if let Some(ref wanted) = model {
        let source = vendor_config_path();
        if let Ok(raw) = std::fs::read_to_string(&source) {
            if let Ok(serde_json::Value::Object(config)) = serde_json::from_str(&raw) {
                if let Some(actual) = config
                    .get("model")
                    .and_then(serde_json::Value::as_str)
                    .filter(|s| !s.is_empty() && *s != wanted.as_str())
                {
                    eprintln!(
                        "ZCode 0.15.2 不支持 model 覆盖（--settings 未实现）：会话模型是 {wanted}，但 {} 里是 {actual}。请把该文件的 model 改成 {wanted}，或把会话模型切回 {actual}。",
                        source.display()
                    );
                    return 1;
                }
            }
        }
    }

    let (command, mut child_args) = engine_command(&engine);
    child_args.push("tui".into());
    if let Some(ref sid) = resume {
        child_args.push("--resume".into());
        child_args.push(sid.as_str().into());
    }

    let mut cmd = Command::new(&command);
    cmd.args(&child_args)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());

    let has_builtin =
        std::env::var_os("ZCODE_BUILTIN_PROVIDER_CONFIG_FILE").is_some_and(|v| !v.is_empty());
    if !has_builtin {
        if let Some(cfg) = zcode_builtin_provider_config(&engine) {
            cmd.env("ZCODE_BUILTIN_PROVIDER_CONFIG_FILE", cfg);
        }
    }

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(err) => {
            eprintln!("ZCode 启动失败：{err}");
            return 1;
        }
    };

    #[cfg(unix)]
    let _guard = {
        use std::sync::atomic::{AtomicI32, Ordering};
        static CHILD_PID: AtomicI32 = AtomicI32::new(0);
        CHILD_PID.store(child.id() as i32, Ordering::SeqCst);
        extern "C" fn forward_sig(sig: libc::c_int) {
            let pid = CHILD_PID.load(Ordering::SeqCst);
            if pid > 0 {
                unsafe {
                    libc::kill(pid, sig);
                }
            }
        }
        unsafe {
            libc::signal(libc::SIGINT, forward_sig as *const () as usize);
            libc::signal(libc::SIGTERM, forward_sig as *const () as usize);
        }
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                CHILD_PID.store(0, Ordering::SeqCst);
            }
        }
        Reset
    };

    match child.wait() {
        Ok(status) => {
            #[cfg(unix)]
            {
                use std::os::unix::process::ExitStatusExt;
                if let Some(sig) = status.signal() {
                    unsafe {
                        libc::signal(sig, libc::SIG_DFL);
                        libc::kill(libc::getpid(), sig);
                    }
                    return 128 + sig;
                }
            }
            status.code().unwrap_or(1)
        }
        Err(err) => {
            eprintln!("ZCode 启动失败：{err}");
            1
        }
    }
}
