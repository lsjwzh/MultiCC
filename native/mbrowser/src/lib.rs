pub mod actions;
pub mod cdp;
pub mod chrome;
pub mod cli;
pub mod client;
pub mod daemon;
pub mod error;
pub mod gateway;
pub mod iso_commands;
pub mod isolation;
pub mod keys;
pub mod lifecycle;
pub mod main_chrome;
pub mod markdown;
pub mod page_session;
pub mod paths;
pub mod policy;
pub mod recipe;
pub mod registry;
pub mod secrets;
pub mod seed;
pub mod snapshot;
pub mod version;
pub mod webmcp;

#[cfg(test)]
mod tests;

pub const CLI_COMMAND: &str = "mbrowser";
pub const DAEMON_COMMAND: &str = "mbrowser-daemon";

pub async fn run_cli(args: &[String]) -> i32 {
    cli::run_cli(args).await
}

pub async fn run_daemon(args: &[String]) -> i32 {
    let Some(profile) = args.first().map(String::as_str) else {
        eprintln!("mbrowser-daemon: missing profile name");
        return 2;
    };
    daemon::run_daemon(profile).await
}
