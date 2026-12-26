use serde_json::Value;
use std::{
    env, fs, io,
    path::{Path, PathBuf},
    process::ExitCode,
};

mod commands;
mod supervisor;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Default)]
struct Args {
    command: String,
    rest: Vec<String>,
    data: Option<PathBuf>,
    port: Option<u16>,
    foreground: bool,
    no_open: bool,
    json: bool,
    check: bool,
    follow: bool,
    lines: Option<usize>,
    from: Option<PathBuf>,
    root: Option<PathBuf>,
    staged: Option<PathBuf>,
    version: Option<String>,
    wait_pid: Option<u32>,
    restart: bool,
}

impl Args {
    fn parse() -> Result<Self> {
        let mut args = Self::default();
        let mut input = env::args().skip(1);
        while let Some(arg) = input.next() {
            let mut value = || input.next().ok_or_else(|| format!("{arg} needs a value"));
            match arg.as_str() {
                "-h" | "--help" => {
                    args.command = "help".into();
                    break;
                }
                "--version" if args.command.is_empty() => args.command = "version".into(),
                "--port" => {
                    args.port = Some(
                        value()?
                            .parse::<u16>()
                            .ok()
                            .filter(|n| *n > 0)
                            .ok_or("invalid port, expected 1–65535")?,
                    )
                }
                "--data" => args.data = Some(value()?.into()),
                "--from" => args.from = Some(value()?.into()),
                "--root" => args.root = Some(value()?.into()),
                "--staged" => args.staged = Some(value()?.into()),
                "--version" => args.version = Some(value()?),
                "--wait-pid" => args.wait_pid = Some(value()?.parse()?),
                "--lines" => args.lines = Some(value()?.parse()?),
                "--restart" => args.restart = true,
                "-f" | "--foreground" => args.foreground = true,
                "--no-open" => args.no_open = true,
                "--json" => args.json = true,
                "--check" => args.check = true,
                "--follow" => args.follow = true,
                "--" => {
                    args.rest.extend(input);
                    break;
                }
                _ if arg.starts_with('-') && args.command != "config" => {
                    return Err(format!("unknown option: {arg}").into())
                }
                _ if args.command.is_empty() => args.command = arg,
                _ => args.rest.push(arg),
            }
        }
        if args.command == "log" && args.foreground {
            args.follow = true;
        }
        Ok(args)
    }
}

struct Layout {
    exe: PathBuf,
    resources: PathBuf,
    bundle: PathBuf,
    home: PathBuf,
    user_data: PathBuf,
    manifest: Value,
}

fn env_path(name: &str) -> Option<PathBuf> {
    env::var_os(name)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

fn manifest(resources: &Path) -> Value {
    fs::read(resources.join("bundle-manifest.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn bundle_resources(bundle: &Path) -> PathBuf {
    if cfg!(target_os = "macos") {
        bundle.join("MultiCC.app/Contents/Resources")
    } else {
        bundle.join("Resources")
    }
}

impl Layout {
    fn resolve(args: &Args) -> Result<Self> {
        let exe = env::current_exe()?;
        let resources = ["MULTICC_STANDALONE_RESOURCES", "MULTICC_PORTABLE_RESOURCES"]
            .into_iter()
            .find_map(env_path)
            .unwrap_or_else(|| {
                exe.parent()
                    .expect("installed executable has a parent")
                    .to_owned()
            });
        let resources = std::path::absolute(resources)?;
        let bundle = env_path("MULTICC_STANDALONE_ROOT").unwrap_or_else(|| {
            let depth = if cfg!(target_os = "macos") { 3 } else { 1 };
            resources
                .ancestors()
                .nth(depth)
                .unwrap_or(&resources)
                .to_owned()
        });
        let home = env_path(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
            .ok_or("cannot resolve the user home directory")?;
        let base = if cfg!(target_os = "macos") {
            home.join("Library/Application Support")
        } else if cfg!(windows) {
            env_path("APPDATA").unwrap_or_else(|| home.join("AppData/Roaming"))
        } else {
            env_path("XDG_CONFIG_HOME").unwrap_or_else(|| home.join(".config"))
        };
        let current = base.join("MultiCCStandalone");
        let legacy = base.join("MultiCCPortable");
        let user_data = args
            .data
            .clone()
            .or_else(|| env_path("MULTICC_STANDALONE_HOME"))
            .or_else(|| env_path("MULTICC_PORTABLE_HOME"))
            .unwrap_or_else(|| {
                if legacy.exists() && !current.exists() {
                    legacy
                } else {
                    current
                }
            });
        let user_data = std::path::absolute(user_data)?;
        if cfg!(target_os = "macos") && resources.to_string_lossy().contains("/AppTranslocation/") {
            eprintln!("MultiCC 正从 macOS 的临时隔离目录运行。请将安装包移出下载目录，再对可信的解压目录执行 xattr -dr com.apple.quarantine。");
        }
        Ok(Self {
            exe,
            bundle,
            home,
            user_data,
            manifest: manifest(&resources),
            resources,
        })
    }

    fn config(&self) -> PathBuf {
        self.user_data.join("multicc.env")
    }
    fn server(&self) -> PathBuf {
        self.resources.join("app-server")
    }
    fn logs(&self) -> PathBuf {
        self.user_data.join("logs")
    }
    fn text(&self, key: &str) -> &str {
        self.manifest[key].as_str().unwrap_or_default()
    }
    fn gateway(&self) -> PathBuf {
        self.server()
            .join("native/prebuilt")
            .join(format!("{}-{}", self.text("platform"), self.text("arch")))
            .join(format!("multicc-gateway{}", env::consts::EXE_SUFFIX))
    }
}

fn read_optional(path: &Path) -> io::Result<String> {
    match fs::read_to_string(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        result => result,
    }
}

fn help(layout: &Layout) {
    println!("MultiCC {} — standalone\n\nusage: multicc <command> [options]\n\n  start        Start in the background (-f keeps it in the foreground)\n  stop         Stop the server\n  restart      Stop and start the server\n  status       Show process and data paths (--json for machines)\n  log          Show logs (--lines <n>, --follow)\n  agent        Run MultiCC 内置 AI 执行器 (built-in coding agent)\n  doctor       Run MultiCC built-in AI diagnostic agent\n  url          Print the local URL\n  open         Open the interface\n  update       Install the latest standalone release (--check to compare)\n  config       get <KEY> | set <KEY> <VALUE> | unset <KEY> | list | path\n  service      install | uninstall | status\n  version      Print the installed version\n  help         Show this message\n\nOptions: --port <n>  --data <dir>  --no-open", layout.text("version"));
}

async fn run(args: Args) -> Result<u8> {
    let layout = Layout::resolve(&args)?;
    match args.command.as_str() {
        "" | "help" => help(&layout),
        "version" => println!("{}", layout.text("version")),
        "start" | "restart" | "__supervise" | "__app" => {
            return supervisor::start(&layout, &args).await
        }
        "stop" => supervisor::stop(&layout).await?,
        "__pids" => supervisor::print_pids(&layout),
        "status" | "url" | "open" => return supervisor::report(&layout, &args).await,
        "config" => return commands::config(&layout, &args),
        "log" => return commands::log(&layout, &args),
        "service" => return commands::service(&layout, &args),
        "__carry-plugins" => commands::carry_plugins(&layout, &args)?,
        "update" | "__swap" => return commands::update(&layout, &args).await,
        command => return Err(format!("unknown command: {command}").into()),
    }
    Ok(0)
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let mut worker_args = env::args_os().skip(1);
    let first = worker_args.next();
    if first.as_deref() == Some(std::ffi::OsStr::new("__update-http")) {
        let Some(file) = worker_args.next() else {
            return ExitCode::from(2);
        };
        return ExitCode::from(multicc_gateway::standalone_update::run(Path::new(&file)).await);
    }
    if let Some(sub) = first
        .as_deref()
        .and_then(|s| s.to_str())
        .filter(|s| matches!(*s, "agent" | "builtin" | "doctor" | "diagnose"))
    {
        let layout = match Layout::resolve(&Args::default()) {
            Ok(l) => l,
            Err(error) => {
                eprintln!("[multicc] {error}");
                return ExitCode::from(2);
            }
        };
        let rest: Vec<_> = worker_args.collect();
        let mut cmd = std::process::Command::new(layout.gateway());
        cmd.arg(sub).args(rest);
        if env::var_os("MULTICC_DATA_DIR").is_none() {
            cmd.env("MULTICC_DATA_DIR", layout.user_data.join("data"));
        }
        return match cmd.status() {
            Ok(status) => ExitCode::from(status.code().unwrap_or(1) as u8),
            Err(error) => {
                eprintln!("[multicc] failed to run {sub}: {error}");
                ExitCode::FAILURE
            }
        };
    }
    let args = match Args::parse() {
        Ok(args) => args,
        Err(error) => {
            eprintln!("[multicc] {error}");
            return ExitCode::from(2);
        }
    };
    match run(args).await {
        Ok(code) => ExitCode::from(code),
        Err(error) => {
            eprintln!("[multicc] {error}");
            ExitCode::FAILURE
        }
    }
}
