pub const VERSION: &str = env!("MBROWSER_CODE_VERSION");

pub fn version_line() -> String {
    format!("mbrowser {VERSION} (rust)")
}
