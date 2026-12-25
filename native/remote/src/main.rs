//! multicc-remote：远控服务端进程（docs/remote-screen-process.md）。
//!
//! 生命周期由 Node 完全掌握：stdin 第一行是配置，**stdin 读到 EOF 就退出**
//! （1 秒内），所以 Node 退出或崩溃都不会留下孤儿进程。就绪行只打印一次，
//! 日志一律走 stderr —— stdout 是控制通道，混进别的字节 Node 就读不懂了。

use std::io::{self, BufRead, Read, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use multicc_remote::agent::{self, AgentClient, UnixAgentClient};
use multicc_remote::config;
use multicc_remote::host::{self, Host};
use multicc_remote::routes::{self, AppState};
use multicc_remote::stats;

fn main() {
    if std::env::args().any(|arg| arg == "--version") {
        // 构建脚本用这一行确认二进制能跑；`1` 是协议版本，不是 crate 版本。
        println!("{}", config::version_line());
        return;
    }
    let config = match read_config() {
        Some(config) => config,
        None => std::process::exit(2),
    };
    // stdin 之后保持打开：读到 EOF 说明 Node 没了，立刻退出。
    watch_stdin();
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("multicc-remote: runtime: {error}");
            std::process::exit(1);
        }
    };
    if let Err(error) = runtime.block_on(serve(config)) {
        eprintln!("multicc-remote: {error}");
        std::process::exit(1);
    }
}

fn read_config() -> Option<config::Config> {
    let mut line = String::new();
    match std::io::stdin().lock().read_line(&mut line) {
        Ok(0) => {
            eprintln!("multicc-remote: stdin closed before config");
            None
        }
        Ok(_) => match config::parse_config_line(line.trim_end()) {
            Ok(config) => Some(config),
            Err(error) => {
                eprintln!("multicc-remote: {}", error.message);
                None
            }
        },
        Err(error) => {
            eprintln!("multicc-remote: stdin: {error}");
            None
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum StdinLifelineExit {
    Eof,
    ReadError {
        kind: io::ErrorKind,
        raw_os_error: Option<i32>,
        message: String,
    },
}

#[cfg(unix)]
fn isolate_stdin_lifeline() -> io::Result<std::fs::File> {
    use std::os::unix::io::{AsRawFd, FromRawFd};
    let duplicated = unsafe { libc::fcntl(libc::STDIN_FILENO, libc::F_DUPFD_CLOEXEC, 3) };
    if duplicated < 0 {
        return Err(io::Error::last_os_error());
    }
    let file = unsafe { std::fs::File::from_raw_fd(duplicated) };
    clear_nonblocking(duplicated);
    if let Ok(devnull) = std::fs::File::open("/dev/null") {
        unsafe {
            let _ = libc::dup2(devnull.as_raw_fd(), libc::STDIN_FILENO);
        }
    }
    Ok(file)
}

#[cfg(unix)]
fn clear_nonblocking(fd: std::os::unix::io::RawFd) -> bool {
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        if flags < 0 || flags & libc::O_NONBLOCK == 0 {
            return false;
        }
        libc::fcntl(fd, libc::F_SETFL, flags & !libc::O_NONBLOCK) == 0
    }
}

#[cfg(unix)]
fn wait_for_fd_readable(fd: std::os::unix::io::RawFd) {
    let _ = clear_nonblocking(fd);
    let mut pfd = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    loop {
        let rc = unsafe { libc::poll(&mut pfd, 1, -1) };
        if rc < 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        return;
    }
}

fn wait_for_stdin_eof<R, F>(mut reader: R, mut on_would_block: F) -> StdinLifelineExit
where
    R: Read,
    F: FnMut(),
{
    let mut buffer = [0u8; 256];
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => return StdinLifelineExit::Eof,
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => on_would_block(),
            Err(error) => {
                return StdinLifelineExit::ReadError {
                    kind: error.kind(),
                    raw_os_error: error.raw_os_error(),
                    message: error.to_string(),
                };
            }
        }
    }
}

/// 第一行之后继续读：Node 关掉管道（或崩溃）时这里的 read 返回 0。
/// Unix 下把 fd 0 隔离到私有 CLOEXEC 描述符，避免子进程继承并修改 O_NONBLOCK。
fn watch_stdin() {
    #[cfg(unix)]
    let isolated = isolate_stdin_lifeline();
    std::thread::spawn(move || {
        #[cfg(unix)]
        let outcome = match isolated {
            Ok(file) => {
                use std::os::unix::io::AsRawFd;
                let fd = file.as_raw_fd();
                wait_for_stdin_eof(file, || wait_for_fd_readable(fd))
            }
            Err(_) => {
                let stdin = io::stdin();
                wait_for_stdin_eof(stdin.lock(), || {
                    std::thread::sleep(Duration::from_millis(50));
                })
            }
        };
        #[cfg(not(unix))]
        let outcome = {
            let stdin = io::stdin();
            wait_for_stdin_eof(stdin.lock(), || {
                std::thread::sleep(Duration::from_millis(50));
            })
        };
        if let StdinLifelineExit::ReadError {
            kind,
            raw_os_error,
            message,
        } = outcome
        {
            eprintln!(
                "multicc-remote: stdin lifeline read error: kind={kind:?}, os={raw_os_error:?}, detail={message}"
            );
        }
        std::process::exit(0);
    });
}

async fn serve(config: config::Config) -> std::io::Result<()> {
    // 平台画像由进程自己按编译目标与环境推导；Agent socket 也从画像来。
    let env = host::process_env();
    let profile = host::profile_for(&host::target_platform(), &host::home_dir(&env), &env);
    let agent: Arc<dyn AgentClient> = Arc::new(UnixAgentClient::new(
        profile.agent_sock.as_ref().map(PathBuf::from),
    ));
    let host = Arc::new(Host::new(
        profile,
        host::default_exec(),
        Some(agent::host_call(agent.clone())),
    ));
    let secret = config::random_secret();
    let state = AppState::new(config.dir, host, agent, secret.clone());
    if let Some(path) = stats::stats_file_from_env() {
        tokio::spawn(stats::run_writer(state.stats.clone(), path));
    }
    // 只监听回环，端口由系统分配：Node 从就绪行读端口。
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
    let port = listener.local_addr()?.port();
    println!("{}", config::ready_line(port, &secret));
    std::io::stdout().flush().ok();
    axum::serve(listener, routes::router(state)).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    struct ScriptedReader(VecDeque<io::Result<usize>>);

    impl Read for ScriptedReader {
        fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
            self.0.pop_front().expect("read past final step")
        }
    }

    #[test]
    fn remote_stdin_lifeline_ignores_transient_errors_until_eof() {
        let reader = ScriptedReader(VecDeque::from([
            Ok(1),
            Err(io::Error::new(io::ErrorKind::Interrupted, "signal")),
            Err(io::Error::new(io::ErrorKind::WouldBlock, "non-blocking")),
            Ok(0),
        ]));
        let mut waits = 0usize;
        let outcome = wait_for_stdin_eof(reader, || waits += 1);
        assert_eq!(outcome, StdinLifelineExit::Eof);
        assert_eq!(waits, 1);
    }

    #[test]
    fn remote_stdin_lifeline_reports_terminal_read_error() {
        let reader = ScriptedReader(VecDeque::from([Err(io::Error::new(
            io::ErrorKind::BrokenPipe,
            "closed",
        ))]));
        let outcome = wait_for_stdin_eof(reader, || {});
        assert!(matches!(
            outcome,
            StdinLifelineExit::ReadError {
                kind: io::ErrorKind::BrokenPipe,
                ..
            }
        ));
    }
}
