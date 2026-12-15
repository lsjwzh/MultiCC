#[cfg(windows)]
mod windows;

fn main() {
    if std::env::args().any(|a| a == "--version") {
        println!("multicc-desktop-agent {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    if std::env::args().any(|a| a == "--print-mxc-policy") {
        let policy = multicc_desktop_agent::policy::load_policy();
        let manifest = multicc_desktop_agent::workspace::mxc_policy_manifest(&policy);
        println!(
            "{}",
            serde_json::to_string_pretty(&manifest).expect("serialize mxc policy")
        );
        return;
    }
    #[cfg(windows)]
    if let Err(e) = windows::run() {
        eprintln!("multicc-desktop-agent: {e}");
        std::process::exit(1);
    }
    #[cfg(not(windows))]
    {
        eprintln!("Use scripts/linux-agent/install.sh on Linux; this binary requires Windows.");
        std::process::exit(2);
    }
}
