//! Standalone CLI binary wrapper for `multicc-aux-agent`.
#[tokio::main]
async fn main() {
    let code = multicc_aux_agent::cli::run_from_env().await;
    if code != 0 {
        std::process::exit(code);
    }
}
