//! Read-only Windows Registry queries for live MSIX / AppX package roots and
//! fresh `PATH` values (zero subprocesses, zero admin rights, full UTF-16).

use std::ffi::OsString;
use std::path::Path;

use multicc_core::windows_tools::AppxPackage;

/// Expand Windows `%VAR%` references against a case-insensitive lookup.
pub fn expand_windows_env_vars<F>(raw: &str, mut lookup: F) -> String
where
    F: FnMut(&str) -> Option<String>,
{
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after_start = &rest[start + 1..];
        let Some(end) = after_start.find('%') else {
            out.push_str(&rest[start..]);
            return out;
        };
        let name = &after_start[..end];
        if name.is_empty() {
            out.push_str("%%");
        } else if let Some(value) = lookup(name) {
            out.push_str(&value);
        } else {
            out.push('%');
            out.push_str(name);
            out.push('%');
        }
        rest = &after_start[end + 1..];
    }
    out.push_str(rest);
    out
}

/// Merge semicolon-separated Windows `PATH` segments while preserving order
/// and deduplicating case-insensitively.
pub fn merge_windows_path_entries(values: &[&str]) -> String {
    let mut seen: Vec<String> = Vec::new();
    for value in values {
        for raw in value.split(';') {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            if !seen
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(trimmed))
            {
                seen.push(trimmed.to_string());
            }
        }
    }
    seen.join(";")
}

/// Extract the package root directory from an `AppxManifest.xml` file path.
pub fn manifest_parent_dir(path: &str) -> Option<String> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.ends_with("\\appxmanifest.xml") || lower.ends_with("/appxmanifest.xml") {
        let idx = trimmed.len() - "appxmanifest.xml".len() - 1;
        let dir = &trimmed[..idx];
        return (!dir.is_empty()).then(|| dir.to_string());
    }
    Path::new(trimmed)
        .parent()
        .map(|parent| parent.to_string_lossy().into_owned())
        .filter(|dir| !dir.is_empty())
}

/// Discover installed OpenAI ChatGPT / Codex MSIX packages for the current
/// user via the Windows AppModel registry (no-op on non-Windows targets).
pub fn openai_appx_packages() -> Vec<AppxPackage> {
    #[cfg(windows)]
    {
        imp::openai_appx_packages()
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

/// Read the latest machine + user `PATH` from the Windows Registry and expand
/// `%VAR%` references against the current process environment (returns `None`
/// on non-Windows targets or when unreadable).
pub fn fresh_registry_path() -> Option<OsString> {
    #[cfg(windows)]
    {
        imp::fresh_registry_path()
    }
    #[cfg(not(windows))]
    {
        None
    }
}

#[cfg(windows)]
mod imp {
    use std::ffi::OsString;
    use std::ptr;

    use multicc_core::windows_tools::{is_openai_desktop_package, AppxPackage};
    use windows_sys::Win32::Foundation::{ERROR_MORE_DATA, ERROR_NO_MORE_ITEMS, ERROR_SUCCESS};
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegEnumKeyExW, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER,
        HKEY_LOCAL_MACHINE, KEY_READ, REG_EXPAND_SZ, REG_SZ, REG_VALUE_TYPE,
    };

    use super::{expand_windows_env_vars, manifest_parent_dir, merge_windows_path_entries};

    const APPMODEL_PACKAGES_KEY: &str = r"Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppModel\Repository\Packages";
    const APPX_ALL_USER_APPLICATIONS_KEY: &str =
        r"SOFTWARE\Microsoft\Windows\CurrentVersion\Appx\AppxAllUserStore\Applications";
    const SYSTEM_ENV_KEY: &str = r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment";
    const USER_ENV_KEY: &str = r"Environment";
    const MAX_VALUE_BYTES: u32 = 1024 * 1024;

    struct RegKey(HKEY);

    impl Drop for RegKey {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    RegCloseKey(self.0);
                }
            }
        }
    }

    fn to_wide(value: &str) -> Vec<u16> {
        value.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn open_key(root: HKEY, subkey: &str) -> Option<RegKey> {
        let wide = to_wide(subkey);
        let mut handle: HKEY = ptr::null_mut();
        let status = unsafe { RegOpenKeyExW(root, wide.as_ptr(), 0, KEY_READ, &mut handle) };
        if status == ERROR_SUCCESS && !handle.is_null() {
            Some(RegKey(handle))
        } else {
            None
        }
    }

    fn read_string_value(key: &RegKey, name: &str) -> Option<String> {
        let wide_name = to_wide(name);
        let mut value_type: REG_VALUE_TYPE = 0;
        let mut byte_len: u32 = 0;
        let status = unsafe {
            RegQueryValueExW(
                key.0,
                wide_name.as_ptr(),
                ptr::null(),
                &mut value_type,
                ptr::null_mut(),
                &mut byte_len,
            )
        };
        if status != ERROR_SUCCESS
            || byte_len == 0
            || byte_len > MAX_VALUE_BYTES
            || (value_type != REG_SZ && value_type != REG_EXPAND_SZ)
        {
            return None;
        }
        let mut words = vec![0u16; (byte_len as usize).div_ceil(2)];
        let mut read_bytes = (words.len() * 2) as u32;
        let status = unsafe {
            RegQueryValueExW(
                key.0,
                wide_name.as_ptr(),
                ptr::null(),
                &mut value_type,
                words.as_mut_ptr().cast::<u8>(),
                &mut read_bytes,
            )
        };
        if status != ERROR_SUCCESS {
            return None;
        }
        let mut unit_len = (read_bytes as usize / 2).min(words.len());
        while unit_len > 0 && words[unit_len - 1] == 0 {
            unit_len -= 1;
        }
        let text = String::from_utf16_lossy(&words[..unit_len]);
        let trimmed = text.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_string())
    }

    fn enum_subkeys(key: &RegKey) -> Vec<String> {
        let mut names = Vec::new();
        let mut index: u32 = 0;
        let mut cap: usize = 512;
        loop {
            let mut buf = vec![0u16; cap];
            let mut len = buf.len() as u32;
            let status = unsafe {
                RegEnumKeyExW(
                    key.0,
                    index,
                    buf.as_mut_ptr(),
                    &mut len,
                    ptr::null(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                )
            };
            if status == ERROR_NO_MORE_ITEMS {
                break;
            }
            if status == ERROR_MORE_DATA && cap < 8192 {
                cap *= 2;
                continue;
            }
            if status == ERROR_SUCCESS {
                let name = String::from_utf16_lossy(&buf[..(len as usize).min(buf.len())]);
                if !name.is_empty() {
                    names.push(name);
                }
            }
            index = index.saturating_add(1);
            if index >= 100_000 {
                break;
            }
        }
        names
    }

    pub fn openai_appx_packages() -> Vec<AppxPackage> {
        let mut found = Vec::new();
        if let Some(root) = open_key(HKEY_CURRENT_USER, APPMODEL_PACKAGES_KEY) {
            for name in enum_subkeys(&root) {
                if !is_openai_desktop_package(&name) {
                    continue;
                }
                let Some(pkg_key) = open_key(root.0, &name) else {
                    continue;
                };
                if let Some(install_location) = read_string_value(&pkg_key, "PackageRootFolder") {
                    found.push(AppxPackage {
                        name,
                        install_location,
                    });
                }
            }
        }
        if !found.is_empty() {
            return found;
        }
        if let Some(root) = open_key(HKEY_LOCAL_MACHINE, APPX_ALL_USER_APPLICATIONS_KEY) {
            for name in enum_subkeys(&root) {
                if !is_openai_desktop_package(&name) {
                    continue;
                }
                let Some(pkg_key) = open_key(root.0, &name) else {
                    continue;
                };
                if let Some(manifest) = read_string_value(&pkg_key, "Path") {
                    if let Some(install_location) = manifest_parent_dir(&manifest) {
                        found.push(AppxPackage {
                            name,
                            install_location,
                        });
                    }
                }
            }
        }
        found
    }

    fn lookup_process_env(name: &str) -> Option<String> {
        std::env::var(name).ok().or_else(|| {
            std::env::vars()
                .find(|(k, _)| k.eq_ignore_ascii_case(name))
                .map(|(_, v)| v)
        })
    }

    pub fn fresh_registry_path() -> Option<OsString> {
        let mut segments = Vec::new();
        for (root, subkey) in [
            (HKEY_LOCAL_MACHINE, SYSTEM_ENV_KEY),
            (HKEY_CURRENT_USER, USER_ENV_KEY),
        ] {
            if let Some(key) = open_key(root, subkey) {
                if let Some(raw) = read_string_value(&key, "Path") {
                    segments.push(expand_windows_env_vars(&raw, lookup_process_env));
                }
            }
        }
        if segments.is_empty() {
            return None;
        }
        let refs: Vec<&str> = segments.iter().map(String::as_str).collect();
        let merged = merge_windows_path_entries(&refs);
        (!merged.is_empty()).then(|| OsString::from(merged))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expands_windows_percent_vars_and_preserves_unknown_tokens() {
        let expanded = expand_windows_env_vars(
            r"%USERPROFILE%\.local\bin;%AppData%\npm;%MISSING%\bin;C:\Tools",
            |key| match key.to_ascii_lowercase().as_str() {
                "userprofile" => Some(r"C:\Users\alice".into()),
                "appdata" => Some(r"C:\Users\alice\AppData\Roaming".into()),
                _ => None,
            },
        );
        assert_eq!(
            expanded,
            r"C:\Users\alice\.local\bin;C:\Users\alice\AppData\Roaming\npm;%MISSING%\bin;C:\Tools"
        );
    }

    #[test]
    fn merges_windows_path_entries_case_insensitively() {
        let merged = merge_windows_path_entries(&[
            r"C:\Windows\System32; C:\Program Files\nodejs ;",
            r"c:\windows\system32;C:\Users\alice\AppData\Roaming\npm",
        ]);
        assert_eq!(
            merged,
            r"C:\Windows\System32;C:\Program Files\nodejs;C:\Users\alice\AppData\Roaming\npm"
        );
    }

    #[test]
    fn extracts_package_root_from_appx_manifest_path() {
        assert_eq!(
            manifest_parent_dir(
                r"C:\Program Files\WindowsApps\OpenAI.Codex_26.530.0.0_x64__2p2nqsd0c76g0\AppxManifest.xml"
            ),
            Some(r"C:\Program Files\WindowsApps\OpenAI.Codex_26.530.0.0_x64__2p2nqsd0c76g0".into())
        );
    }
}
