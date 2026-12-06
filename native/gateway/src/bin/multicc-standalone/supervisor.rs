use super::{read_optional, Args, Layout, Result};
use multicc_core::{
    dotenv,
    network_policy::resolve_network_policy,
    restart_process::ProcessObserver,
};
use serde_json::{json, Map, Value};
use std::{
    fs::{self, File, OpenOptions},
    io,
    net::{Ipv4Addr, Ipv6Addr, TcpListener},
    path::Path,
    process::{ExitStatus, Stdio},
    time::Duration,
};
use tokio::{
    process::Command,
    time::{self, Instant},
};

const TICK: Duration = Duration::from_millis(200);
const START_TIMEOUT: Duration = Duration::from_secs(120);
const STOP_TIMEOUT: Duration = Duration::from_secs(15);

const PID_FILE: &str = "standalone-launcher.pid";
const RUNTIME_FILE: &str = "desktop-runtime.json";
const STOP_FILE: &str = "standalone-launcher.stop";

fn alive(pid: u32) -> bool {
    ProcessObserver::open(pid)
        .and_then(|p| p.exited())
        .is_ok_and(|exited| !exited)
}

fn lock(home: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(home.join("standalone.lock"))
}

fn pid_file(home: &Path) -> Option<u32> {
    fs::read_to_string(home.join(PID_FILE))
        .ok()?
        .trim()
        .parse()
        .ok()
}

fn runtime_file(home: &Path) -> Value {
    fs::read(home.join(RUNTIME_FILE))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn write_state(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let staging = path.with_extension(format!("tmp-{}", std::process::id()));
    fs::write(&staging, bytes)?;
    let result = fs::rename(&staging, path);
    if result.is_err() {
        let _ = fs::remove_file(staging);
    }
    result
}

struct Owner<'a> {
    home: &'a Path,
    _lock: File,
}

impl Drop for Owner<'_> {
    fn drop(&mut self) {
        for name in [PID_FILE, RUNTIME_FILE, STOP_FILE] {
            let _ = fs::remove_file(self.home.join(name));
        }
    }
}

async fn claim(home: &Path) -> Result<Owner<'_>> {
    fs::create_dir_all(home)?;
    let lock = lock(home)?;
    lock.try_lock()
        .map_err(|error| format!("data directory already has a launcher: {error}"))?;
    // An abrupt supervisor exit closes the pipe, but the previous child can
    // still be draining while the OS has already released the owner's lock.
    let stale = runtime_file(home);
    if let Some(pid) = pid_value(&stale["pid"]) {
        let until = Instant::now() + STOP_TIMEOUT;
        while alive(pid) && Instant::now() < until {
            time::sleep(TICK).await;
        }
        if alive(pid) {
            return Err(format!("previous backend {pid} is still alive").into());
        }
    }
    if let Some(pid) = pid_file(home).filter(|pid| alive(*pid)) {
        return Err(format!("previous launcher {pid} is still alive").into());
    }
    let owner = Owner { home, _lock: lock };
    for name in [RUNTIME_FILE, STOP_FILE] {
        let _ = fs::remove_file(home.join(name));
    }
    write_state(
        &home.join(PID_FILE),
        std::process::id().to_string().as_bytes(),
    )?;
    Ok(owner)
}

fn pid_value(value: &Value) -> Option<u32> {
    u32::try_from(value.as_u64()?).ok().filter(|pid| *pid > 1)
}

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_millis(600))
        .build()
        .expect("local HTTP client")
}

async fn ready(http: &reqwest::Client, origin: &str, pid: u32) -> bool {
    http.get(format!("{origin}/readyz"))
        .send()
        .await
        .is_ok_and(|res| {
            res.status().is_success()
                && res
                    .headers()
                    .get("x-multicc-gateway-pid")
                    .and_then(|val| val.to_str().ok())
                    .and_then(|val| val.parse().ok())
                    == Some(pid)
        })
}

fn resolve_bind_host_from<I>(process_env: I, config: &str) -> String
where
    I: IntoIterator<Item = (String, String)>,
{
    let mut env = Map::new();
    for (key, value) in process_env {
        env.insert(key, Value::String(value));
    }
    for (key, value) in config.lines().filter_map(dotenv::parse_line) {
        let absent_or_empty = env
            .get(key)
            .and_then(Value::as_str)
            .is_none_or(str::is_empty);
        if absent_or_empty {
            env.insert(key.to_owned(), Value::String(value.to_owned()));
        }
    }
    resolve_network_policy(&env)
        .map(|policy| policy.host)
        .unwrap_or_else(|_| "127.0.0.1".to_owned())
}

fn resolved_bind_host(layout: &Layout) -> String {
    let config = read_optional(&layout.config()).unwrap_or_default();
    resolve_bind_host_from(std::env::vars(), &config)
}

fn connect_origin(bind_host: &str, port: u16) -> String {
    let trimmed = bind_host.trim();
    if trimmed.is_empty()
        || trimmed == "0.0.0.0"
        || trimmed == "127.0.0.1"
        || trimmed.eq_ignore_ascii_case("localhost")
    {
        format!("http://127.0.0.1:{port}")
    } else if trimmed == "::" || trimmed == "::1" {
        format!("http://[::1]:{port}")
    } else if trimmed.contains(':') {
        format!("http://[{}]:{port}", trimmed.trim_matches(['[', ']']))
    } else {
        format!("http://{trimmed}:{port}")
    }
}

fn port_available(bind_host: &str, port: u16) -> bool {
    let trimmed = bind_host.trim();
    if trimmed == "0.0.0.0" {
        // On macOS/BSD SO_REUSEADDR lets 0.0.0.0 bind even while another process
        // holds 127.0.0.1:<port>; probe loopback too so local clients are never shadowed.
        TcpListener::bind((Ipv4Addr::LOCALHOST, port)).is_ok()
            && TcpListener::bind((Ipv4Addr::UNSPECIFIED, port)).is_ok()
    } else if trimmed == "::" {
        TcpListener::bind((Ipv6Addr::LOCALHOST, port)).is_ok()
            && TcpListener::bind((Ipv6Addr::UNSPECIFIED, port)).is_ok()
    } else {
        TcpListener::bind((trimmed, port)).is_ok()
    }
}

fn listener_port(layout: &Layout, requested: Option<u16>, bind_host: &str) -> Result<u16> {
    let config = read_optional(&layout.config())?;
    let read = |key| {
        config
            .lines()
            .filter_map(dotenv::parse_line)
            .find_map(|(k, v)| (k == key).then_some(v))
    };
    let configured = read("PORT")
        .and_then(|v| v.parse::<u16>().ok())
        .filter(|p| *p > 0);
    let pinned = read("PORT_PINNED")
        .is_some_and(|v| matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on"));
    let exact = requested.or(configured.filter(|_| pinned));
    let first = exact
        .or(configured)
        .or_else(|| std::env::var("PORT").ok()?.parse().ok().filter(|p| *p > 0))
        .unwrap_or(3000);
    let last = if exact.is_some() {
        first
    } else {
        first.saturating_add(99)
    };
    (first..=last)
        .find(|port| port_available(bind_host, *port))
        .ok_or_else(|| format!("no available MultiCC port in {first}–{last}").into())
}

pub fn open_browser(origin: &str) -> Result<()> {
    let mut command = if cfg!(windows) {
        let mut command = std::process::Command::new("rundll32.exe");
        command.arg("url.dll,FileProtocolHandler");
        command
    } else {
        std::process::Command::new(if cfg!(target_os = "macos") {
            "open"
        } else {
            "xdg-open"
        })
    };
    command
        .arg(origin)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    Ok(())
}

/// Windows hands every inheritable handle of this process to a new child
/// (`Command` leaves `bInheritHandles` on). The detached `__supervise` would
/// therefore keep the caller's stdout pipe open, and a shell that redirected
/// our output (`multicc.cmd start | Out-Null`, `> install.log`) then waits for
/// the pipe to close for as long as the service runs. The standard handles are
/// the ones this process was given on purpose; drop their inherit flag before
/// anything detached is spawned. This process keeps using them.
#[cfg(windows)]
fn std_handles_stop_inheriting() {
    #[link(name = "kernel32")]
    extern "system" {
        #[link_name = "GetStdHandle"]
        fn multicc_std_handle(kind: u32) -> *mut std::ffi::c_void;
        #[link_name = "SetHandleInformation"]
        fn multicc_set_handle_information(
            handle: *mut std::ffi::c_void,
            mask: u32,
            flags: u32,
        ) -> i32;
    }
    const HANDLE_FLAG_INHERIT: u32 = 0x1;
    const INVALID_HANDLE_VALUE: *mut std::ffi::c_void = usize::MAX as *mut std::ffi::c_void;
    // STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE.
    for kind in [-10i32, -11, -12] {
        let handle = unsafe { multicc_std_handle(kind as u32) };
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            continue;
        }
        // Console pseudo handles and handles that are already private fail
        // harmlessly; nothing here changes who owns the handle.
        let _ = unsafe { multicc_set_handle_information(handle, HANDLE_FLAG_INHERIT, 0) };
    }
}

pub fn detach(command: &mut Command) {
    #[cfg(windows)]
    std_handles_stop_inheriting();
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    command.process_group(0);
    #[cfg(windows)]
    command.creation_flags(0x0800_0200); // CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP
}

async fn signal() -> io::Result<()> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut term = signal(SignalKind::terminate())?;
        let mut hangup = signal(SignalKind::hangup())?;
        tokio::select! {
            result = tokio::signal::ctrl_c() => result?,
            _ = term.recv() => (),
            _ = hangup.recv() => (),
        }
    }
    #[cfg(windows)]
    tokio::signal::ctrl_c().await?;
    Ok(())
}

fn exit_code(status: ExitStatus) -> u8 {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            return u8::try_from(128 + signal).unwrap_or(1);
        }
    }
    status
        .code()
        .and_then(|code| u8::try_from(code).ok())
        .unwrap_or(1)
}

fn restart_port(data: &Path) -> Option<u16> {
    let marker = fs::read_to_string(data.join(".restart-port")).ok()?;
    let generation = fs::read_to_string(data.join(".restart-generation")).ok()?;
    let (tag, port) = marker.trim().split_once(':')?;
    (tag == generation.trim())
        .then(|| port.parse::<u16>().ok().filter(|p| *p > 0))
        .flatten()
}

fn log_file(logs: &Path) -> io::Result<File> {
    fs::create_dir_all(logs)?;
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(logs.join("server.log"))
}

async fn supervise(layout: &Layout, args: &Args, http: &reqwest::Client) -> Result<u8> {
    let _owner = claim(&layout.user_data).await?;
    let data = layout.user_data.join("data");
    let logs = layout.logs();
    fs::create_dir_all(data.join("memories"))?;
    let initial_bind_host = resolved_bind_host(layout);
    let mut port = listener_port(layout, args.port, &initial_bind_host)?;
    let mut signal = std::pin::pin!(signal());
    let mut tick = time::interval(TICK);
    let mut crashes = 0;
    let mut opened = false;
    let launcher_pid = std::process::id();
    let pid_str = launcher_pid.to_string();
    let stop_file = layout.user_data.join(STOP_FILE);
    let stopping = || fs::read_to_string(&stop_file).is_ok_and(|value| value == pid_str);
    loop {
        if stopping() {
            return Ok(0);
        }
        let bind_host = resolved_bind_host(layout);
        let log = log_file(&logs)?;
        let binary = layout.gateway();
        let mut command = Command::new(&binary);
        command
            .args(["serve", "--cwd"])
            .arg(layout.server())
            .args(["--no-node", "--stdin-lifeline"])
            .env("PORT", port.to_string())
            .env("MULTICC_RESTART_EXACT_PORT", "1")
            .env("MULTICC_DATA_DIR", &data)
            .env("MULTICC_MEMORY_ROOT", data.join("memories"))
            .env("MULTICC_ENV_FILE", layout.config())
            .env("MULTICC_STANDALONE_HOME", &layout.user_data)
            .env(
                "MULTICC_RUST_PREBUILT_DIR",
                layout.server().join("native/prebuilt"),
            )
            .env("MULTICC_DESKTOP", "1")
            .env_remove("MULTICC_RUST_ADDON")
            .env_remove("MULTICC_DESKTOP_SHELL")
            .env_remove("ELECTRON_RUN_AS_NODE")
            .env_remove("MULTICC_STANDALONE_DETACHED")
            .stdin(Stdio::piped())
            .stdout(log.try_clone()?)
            .stderr(log)
            .kill_on_drop(true);
        // Terminal Ctrl-C belongs to the supervisor. The child receives EOF,
        // including when the operating system destroys an unresponsive parent.
        #[cfg(unix)]
        command.process_group(0);
        #[cfg(windows)]
        command.creation_flags(0x0800_0200);
        let mut child = command
            .spawn()
            .map_err(|e| format!("{}: {e}", binary.display()))?;
        let pid = child.id().ok_or("gateway exited without a process id")?;
        let mut lifeline = child.stdin.take();
        let origin = connect_origin(&bind_host, port);
        let state =
            json!({"pid": pid, "launcherPid": launcher_pid, "port": port, "origin": origin});
        write_state(
            &layout.user_data.join(RUNTIME_FILE),
            &serde_json::to_vec(&state)?,
        )?;
        let mut listening = false;
        let started = Instant::now();
        let status = loop {
            tokio::select! {
                result = &mut signal => { result?; break None; }
                status = child.wait() => break Some(status?),
                _ = tick.tick() => {
                    if stopping() { break None; }
                    if !listening && ready(http, &origin, pid).await {
                        listening = true;
                        println!("MultiCC is running at {origin}");
                        if !opened && !args.no_open && !args.foreground {
                            if let Err(error) = open_browser(&origin) { eprintln!("[multicc] {error}"); }
                            opened = true;
                        }
                    }
                    if !listening && started.elapsed() >= START_TIMEOUT {
                        drop(lifeline.take());
                        drain(&mut child).await?;
                        return Err(format!("gateway readiness timed out; see {}", layout.logs().display()).into());
                    }
                }
            }
        };
        drop(lifeline.take());
        let Some(status) = status else {
            return drain(&mut child).await;
        };
        let code = exit_code(status);
        if !listening {
            return Ok(if code == 0 { 1 } else { code });
        }
        if status.success() {
            // A managed restart with a new port publishes its generation
            // before the old gateway exits.
            if let Some(next) = restart_port(&data) {
                port = next;
            }
        } else {
            if started.elapsed() >= Duration::from_secs(60) {
                crashes = 0;
            }
            crashes += 1;
            if crashes >= 3 {
                return Ok(code);
            }
        }
        time::sleep(TICK).await;
    }
}

async fn drain(child: &mut tokio::process::Child) -> Result<u8> {
    match time::timeout(STOP_TIMEOUT, child.wait()).await {
        Ok(status) => Ok(exit_code(status?)),
        Err(_) => {
            child.kill().await?;
            Err("gateway did not exit after its stdin closed".into())
        }
    }
}

fn origin_url(info: &Value) -> Option<String> {
    let raw = info["origin"].as_str()?;
    let url = reqwest::Url::parse(raw).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let host = url.host_str()?;
    let port = url.port_or_known_default()?;
    Some(format!("{}://{host}:{port}", url.scheme()))
}

async fn running(layout: &Layout, http: &reqwest::Client) -> Value {
    let info = runtime_file(&layout.user_data);
    let pid = pid_value(&info["pid"]);
    let owner = pid_file(&layout.user_data).filter(|pid| alive(*pid));
    let mut healthy = false;
    let mut url = None;
    if let Some((pid, origin)) = pid.zip(origin_url(&info)).filter(|(pid, _)| alive(*pid)) {
        healthy = ready(http, &origin, pid).await;
        url = Some(origin);
    }
    json!({"running": healthy, "starting": !healthy && (owner.is_some() || url.is_some()),
        "migrating": false, "pid": pid.filter(|_| url.is_some()), "launcherPid": owner,
        "url": url, "dataDir": layout.user_data, "configFile": layout.config(), "bundleRoot": layout.bundle,
        "version": layout.text("version"), "platform": layout.text("platform"), "arch": layout.text("arch")})
}

pub async fn report(layout: &Layout, args: &Args) -> Result<u8> {
    let state = running(layout, &client()).await;
    if args.command == "status" {
        if args.json {
            println!("{state}");
        } else if let Some(url) = state["url"].as_str() {
            let phase = if state["running"] == true {
                "running"
            } else {
                "starting"
            };
            println!("MultiCC {} {phase} at {url}", layout.text("version"));
        } else {
            println!("MultiCC {} is not running", layout.text("version"));
        }
        return Ok(0);
    }
    if let Some(url) = state["url"].as_str().filter(|_| state["running"] == true) {
        if args.command == "open" {
            open_browser(url)?;
        } else {
            println!("{url}");
        }
        return Ok(0);
    }
    Err("MultiCC is not running".into())
}

pub fn print_pids(layout: &Layout) {
    if let Some(pid) = pid_file(&layout.user_data).filter(|pid| alive(*pid)) {
        println!("{pid}");
    }
    if let Some(pid) = pid_value(&runtime_file(&layout.user_data)["pid"]).filter(|pid| alive(*pid))
    {
        println!("{pid}");
    }
}

pub async fn stop(layout: &Layout) -> Result<()> {
    let home = &layout.user_data;
    if !home.is_dir() {
        return Ok(());
    }
    let guard = lock(home)?;
    if guard.try_lock().is_ok() {
        return Ok(());
    }
    // Stop by marker on every platform. A stale or recycled PID is never
    // signalled, even on Windows where the only force signal kills the parent.
    let until = Instant::now() + STOP_TIMEOUT + Duration::from_secs(3);
    while Instant::now() < until {
        if let Some(pid) = pid_file(home) {
            write_state(&home.join(STOP_FILE), pid.to_string().as_bytes())?;
        }
        if guard.try_lock().is_ok() {
            return Ok(());
        }
        time::sleep(TICK).await;
    }
    Err("launcher did not stop".into())
}

pub async fn start(layout: &Layout, args: &Args) -> Result<u8> {
    if args.command == "restart" {
        stop(layout).await?;
    }
    let http = client();
    if args.command == "__supervise" {
        return supervise(layout, args, &http).await;
    }
    let existing = running(layout, &http).await;
    if existing["running"] == true {
        let origin = existing["url"].as_str().unwrap_or_default();
        if args
            .port
            .is_some_and(|port| !origin.ends_with(&format!(":{port}")))
        {
            return Err(format!(
                "MultiCC is already running at {origin}; restart to change its port"
            )
            .into());
        }
        if !args.no_open && !args.foreground {
            open_browser(origin)?;
        }
        println!("MultiCC is already running at {origin}");
        return Ok(0);
    }
    if args.foreground || args.command == "__app" {
        return supervise(layout, args, &http).await;
    }
    let mut command = Command::new(&layout.exe);
    command
        .arg("__supervise")
        .arg("--data")
        .arg(&layout.user_data);
    if args.no_open {
        command.arg("--no-open");
    }
    if let Some(port) = args.port {
        command.arg("--port").arg(port.to_string());
    }
    detach(&mut command);
    fs::create_dir_all(layout.logs())?;
    let log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(layout.logs().join("standalone.log"))?;
    command.stdout(log.try_clone()?).stderr(log);
    let mut child = command.spawn()?;
    let started = Instant::now();
    while started.elapsed() < START_TIMEOUT {
        let state = running(layout, &http).await;
        if state["launcherPid"].as_u64() == child.id().map(u64::from) && state["running"] == true {
            println!(
                "MultiCC is running at {}",
                state["url"].as_str().unwrap_or_default()
            );
            return Ok(0);
        }
        if let Some(status) = child.try_wait()? {
            let code = exit_code(status);
            eprintln!(
                "[multicc] launcher exited ({code}); see {}",
                layout.logs().display()
            );
            return Ok(if code == 0 { 1 } else { code });
        }
        time::sleep(TICK).await;
    }
    // Let the child close its pipe and reap the gateway before returning.
    stop(layout).await?;
    Err(format!("startup timed out; see {}", layout.logs().display()).into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bind_host_follows_network_policy_rules() {
        assert_eq!(resolve_bind_host_from(Vec::new(), ""), "127.0.0.1");
        assert_eq!(
            resolve_bind_host_from(Vec::new(), "ACCESS_TOKEN=secret123\n"),
            "0.0.0.0"
        );
        assert_eq!(
            resolve_bind_host_from(
                Vec::new(),
                "ACCESS_TOKEN=secret123\nMULTICC_ALLOW_REMOTE=0\n"
            ),
            "127.0.0.1"
        );
        assert_eq!(
            resolve_bind_host_from(
                Vec::new(),
                "HOST=192.168.3.127\nMULTICC_ALLOW_REMOTE=1\nACCESS_TOKEN=secret123\n"
            ),
            "192.168.3.127"
        );
        assert_eq!(
            resolve_bind_host_from(
                vec![("HOST".into(), "127.0.0.1".into())],
                "ACCESS_TOKEN=secret123\n"
            ),
            "127.0.0.1"
        );
    }

    #[test]
    fn connect_origin_and_origin_url_handle_wildcard_and_specific_hosts() {
        assert_eq!(connect_origin("0.0.0.0", 3000), "http://127.0.0.1:3000");
        assert_eq!(connect_origin("127.0.0.1", 3000), "http://127.0.0.1:3000");
        assert_eq!(connect_origin("localhost", 3000), "http://127.0.0.1:3000");
        assert_eq!(connect_origin("::", 3000), "http://[::1]:3000");
        assert_eq!(connect_origin("::1", 3000), "http://[::1]:3000");
        assert_eq!(
            connect_origin("192.168.3.127", 3000),
            "http://192.168.3.127:3000"
        );
        assert_eq!(
            origin_url(&json!({"origin": "http://127.0.0.1:3000"})).as_deref(),
            Some("http://127.0.0.1:3000")
        );
        assert_eq!(
            origin_url(&json!({"origin": "http://192.168.3.127:3000"})).as_deref(),
            Some("http://192.168.3.127:3000")
        );
        assert_eq!(
            origin_url(&json!({"origin": "http://[::1]:3000"})).as_deref(),
            Some("http://[::1]:3000")
        );
        assert_eq!(
            origin_url(&json!({"origin": "http://127.0.0.1:80"})).as_deref(),
            Some("http://127.0.0.1:80")
        );
        assert_eq!(origin_url(&json!({"origin": "ftp://127.0.0.1:21"})), None);
    }

    #[test]
    fn wildcard_port_probe_detects_loopback_listener() {
        let blocker = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = blocker.local_addr().unwrap().port();
        assert!(!port_available("0.0.0.0", port));
        drop(blocker);
    }
}
