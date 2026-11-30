use napi_derive::napi;

#[napi(object)]
pub struct TerminalLaunchFailure {
    pub message: String,
    pub dependency: Option<String>,
}

#[napi]
pub fn ws_terminal_launch_failure(
    cli: String,
    missing: bool,
    path: String,
    detail: String,
) -> TerminalLaunchFailure {
    let binary = match cli.as_str() {
        "qoder" => "qoderclicn",
        "commandcode" => "command-code",
        other => other,
    };
    let (dependency, hint) = if missing && path == "tmux" {
        (Some("tmux"), "登录终端依赖 tmux，但后台服务找不到它。请在 MultiCC 目录运行 ./multicc install-terminal，完成后刷新本页。\r\n".to_owned())
    } else if missing && path.rsplit(['/', '\\']).next() == Some(binary) {
        (Some(binary), format!("Make sure \"{binary}\" is installed and available in PATH.\r\nYou can also set the {}_CMD environment variable.\r\n", binary.to_uppercase()))
    } else {
        (None, "Terminal setup failed. Check the error above for the failing dependency or working directory.\r\n".to_owned())
    };
    TerminalLaunchFailure {
        message: format!("Failed to launch {cli}: {detail}\r\n{hint}"),
        dependency: dependency.map(str::to_owned),
    }
}
