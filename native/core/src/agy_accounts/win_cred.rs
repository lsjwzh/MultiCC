//! Windows 侧 Antigravity (`agy`) 多账号凭据隔离与无感切换。
//!
//! Windows 上 `agy` 经 `zalando/go-keyring` 将 OAuth 令牌写入 Win32 Credential Manager
//! 的单一通用凭据槽（`TargetName = "gemini:antigravity"`），该槽按当前登录用户会话
//! 全局唯一，不随 `USERPROFILE` 隔离。
//!
//! 为解决“登录第二个账号覆盖第一个账号”的问题，本模块在每个账号的 `.gemini` 目录下
//! 用 Windows DPAPI（`CryptProtectData` / `CryptUnprotectData`，绑定当前登录用户）
//! 保存加密凭据快照 `.win-cred.dpapi`，并在账号目录根记录当前槽位归属 `win-cred-owner.json`：
//! - 登录成功时立即将当前槽位快照保存到该账号；
//! - 切换/启动另一个账号前，先把当前槽位回存给旧 owner（保留期间刷新后的 refresh_token），
//!   再把目标账号的快照还原到 `gemini:antigravity`（目标无快照时清空槽位，避免新账号误继承）。
//!
//! 路径与归属状态机跨平台编译以便单元测试覆盖；Win32 API 调用仅在 `cfg(target_os = "windows")`
//! 下编译，零第三方 crate 依赖。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use serde_json::{json, Value};

use crate::provider_store;
use crate::state_file;

const SNAPSHOT_FILE: &str = ".win-cred.dpapi";
const OWNER_FILE: &str = "win-cred-owner.json";
const LOCAL_OWNER: &str = "local";

#[cfg(target_os = "windows")]
const WIN_CRED_TARGET: &str = "gemini:antigravity";

#[cfg(target_os = "windows")]
fn swap_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

#[cfg(not(target_os = "windows"))]
#[allow(dead_code)]
fn swap_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

/// 账号目录内保存 DPAPI 加密凭据快照的位置。
pub fn snapshot_path(account_dir: &Path) -> PathBuf {
    account_dir.join(".gemini").join(SNAPSHOT_FILE)
}

/// 本机默认账号快照位置（放在 agy 账号根目录内，避免污染真实 `~/.gemini`）。
pub fn local_snapshot_path(account_root: &Path) -> PathBuf {
    account_root.join("local.win-cred.dpapi")
}

/// 记录当前 Windows Credential Manager 槽位归属哪个账号（`<16hex>` 或 `"local"`）。
pub fn owner_file(account_root: &Path) -> PathBuf {
    account_root.join(OWNER_FILE)
}

pub fn read_owner(account_root: &Path) -> String {
    provider_store::read(&owner_file(account_root))
        .ok()
        .flatten()
        .and_then(|v| v.get("owner").and_then(Value::as_str).map(str::to_owned))
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| LOCAL_OWNER.to_owned())
}

pub fn write_owner(account_root: &Path, owner: &str) -> Result<(), String> {
    let path = owner_file(account_root);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|err| err.to_string())?;
    }
    state_file::write_json_atomic(&path, &json!({ "owner": owner }))
        .map_err(|err| err.to_string())
}

/// 账号是否存在已保存的 Windows DPAPI 凭据快照（非空文件）。
pub fn has_snapshot(account_dir: &Path) -> bool {
    let path = snapshot_path(account_dir);
    fs::metadata(&path).is_ok_and(|meta| meta.is_file() && meta.len() > 0)
}

#[cfg(target_os = "windows")]
fn snapshot_path_for_owner(account_root: &Path, owner: &str) -> PathBuf {
    if owner == LOCAL_OWNER {
        local_snapshot_path(account_root)
    } else {
        snapshot_path(&account_root.join(format!("{owner}.home")))
    }
}

/// 切换到目标账号对应的 Windows Credential Manager 凭据槽位。
/// `target_owner` 为 16 位账号 id，或 `None` 表示切回本机默认登录（`"local"`）。
#[cfg(target_os = "windows")]
pub fn activate_slot(account_root: &Path, target_owner: Option<&str>) -> Result<(), String> {
    let _guard = swap_lock().lock().unwrap_or_else(|e| e.into_inner());
    let target = target_owner
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(LOCAL_OWNER);
    let current = read_owner(account_root);
    if current == target {
        return Ok(());
    }
    // 1. 回存当前槽位给旧 owner（保留刷新后的 refresh_token）。
    if let Ok(Some(blob)) = win32::read_credential(WIN_CRED_TARGET) {
        let prev_path = snapshot_path_for_owner(account_root, &current);
        if let Some(parent) = prev_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(protected) = win32::dpapi_protect(&blob) {
            let _ = fs::write(&prev_path, protected);
        }
    }
    // 2. 还原目标账号快照；若目标尚无快照则清空槽位，避免误继承前一个账号。
    let next_path = snapshot_path_for_owner(account_root, target);
    if let Ok(protected) = fs::read(&next_path) {
        if !protected.is_empty() {
            let plain = win32::dpapi_unprotect(&protected)?;
            win32::write_credential(WIN_CRED_TARGET, &plain)?;
        } else {
            let _ = win32::delete_credential(WIN_CRED_TARGET);
        }
    } else {
        let _ = win32::delete_credential(WIN_CRED_TARGET);
    }
    write_owner(account_root, target)
}

/// 非 Windows 平台无操作。
#[cfg(not(target_os = "windows"))]
pub fn activate_slot(_account_root: &Path, _target_owner: Option<&str>) -> Result<(), String> {
    Ok(())
}

/// 在账号登录完成后，立刻把当前 Windows Credential Manager 槽位加密备份到该账号目录，
/// 并标记该账号为当前槽位 owner。
#[cfg(target_os = "windows")]
pub fn capture_current_slot(account_root: &Path, owner: &str) -> Result<bool, String> {
    let _guard = swap_lock().lock().unwrap_or_else(|e| e.into_inner());
    let Some(blob) = win32::read_credential(WIN_CRED_TARGET)? else {
        return Ok(false);
    };
    let protected = win32::dpapi_protect(&blob)?;
    let path = snapshot_path_for_owner(account_root, owner);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|err| err.to_string())?;
    }
    fs::write(&path, protected).map_err(|err| err.to_string())?;
    write_owner(account_root, owner)?;
    Ok(true)
}

#[cfg(not(target_os = "windows"))]
pub fn capture_current_slot(_account_root: &Path, _owner: &str) -> Result<bool, String> {
    Ok(false)
}

/// 检查当前 Windows Credential Manager 槽位是否存在 `gemini:antigravity`（只查存在性，不返回密文）。
#[cfg(target_os = "windows")]
pub fn active_slot_present() -> bool {
    win32::read_credential(WIN_CRED_TARGET)
        .ok()
        .flatten()
        .is_some_and(|blob| !blob.is_empty())
}

#[cfg(not(target_os = "windows"))]
pub fn active_slot_present() -> bool {
    false
}

/// 准备干净的登录槽：先回存旧 owner 的凭据，再清空槽位，避免新账号的登录流程误读到旧账号令牌。
#[cfg(target_os = "windows")]
pub fn prepare_clean_login_slot(account_root: &Path, target_id: &str) -> Result<(), String> {
    let _guard = swap_lock().lock().unwrap_or_else(|e| e.into_inner());
    let current = read_owner(account_root);
    if current != target_id {
        if let Ok(Some(blob)) = win32::read_credential(WIN_CRED_TARGET) {
            let prev_path = snapshot_path_for_owner(account_root, &current);
            if let Some(parent) = prev_path.parent() {
                let _ = fs::create_dir_all(parent);
            }
            if let Ok(protected) = win32::dpapi_protect(&blob) {
                let _ = fs::write(&prev_path, protected);
            }
        }
    }
    let _ = fs::remove_file(snapshot_path_for_owner(account_root, target_id));
    let _ = win32::delete_credential(WIN_CRED_TARGET);
    write_owner(account_root, target_id)
}

#[cfg(not(target_os = "windows"))]
pub fn prepare_clean_login_slot(_account_root: &Path, _target_id: &str) -> Result<(), String> {
    Ok(())
}

/// 删除账号时，若它正好是当前槽位 owner，切回 `"local"`（清空并还原宿主快照）。
#[cfg(target_os = "windows")]
pub fn release_deleted_owner(account_root: &Path, deleted_id: &str) {
    let _guard = swap_lock().lock().unwrap_or_else(|e| e.into_inner());
    if read_owner(account_root) != deleted_id {
        return;
    }
    let _ = win32::delete_credential(WIN_CRED_TARGET);
    let local_path = local_snapshot_path(account_root);
    if let Ok(protected) = fs::read(&local_path) {
        if let Ok(plain) = win32::dpapi_unprotect(&protected) {
            let _ = win32::write_credential(WIN_CRED_TARGET, &plain);
        }
    }
    let _ = write_owner(account_root, LOCAL_OWNER);
}

#[cfg(not(target_os = "windows"))]
pub fn release_deleted_owner(_account_root: &Path, _deleted_id: &str) {}

#[cfg(target_os = "windows")]
mod win32 {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr;

    const CRED_TYPE_GENERIC: u32 = 1;
    const CRED_PERSIST_LOCAL_MACHINE: u32 = 2;
    const ERROR_NOT_FOUND: u32 = 1168;
    const CRYPTPROTECT_UI_FORBIDDEN: u32 = 0x1;

    #[repr(C)]
    struct FileTime {
        low: u32,
        high: u32,
    }

    #[repr(C)]
    struct CredentialW {
        flags: u32,
        kind: u32,
        target_name: *mut u16,
        comment: *mut u16,
        last_written: FileTime,
        credential_blob_size: u32,
        credential_blob: *mut u8,
        persist: u32,
        attribute_count: u32,
        attributes: *mut core::ffi::c_void,
        target_alias: *mut u16,
        user_name: *mut u16,
    }

    #[repr(C)]
    struct DataBlob {
        cb_data: u32,
        pb_data: *mut u8,
    }

    #[link(name = "advapi32")]
    extern "system" {
        fn CredReadW(
            target_name: *const u16,
            kind: u32,
            flags: u32,
            credential: *mut *mut CredentialW,
        ) -> i32;
        fn CredWriteW(credential: *const CredentialW, flags: u32) -> i32;
        fn CredDeleteW(target_name: *const u16, kind: u32, flags: u32) -> i32;
        fn CredFree(buffer: *mut core::ffi::c_void);
    }

    #[link(name = "crypt32")]
    extern "system" {
        fn CryptProtectData(
            data_in: *const DataBlob,
            data_descr: *const u16,
            optional_entropy: *const DataBlob,
            reserved: *mut core::ffi::c_void,
            prompt_struct: *mut core::ffi::c_void,
            flags: u32,
            data_out: *mut DataBlob,
        ) -> i32;
        fn CryptUnprotectData(
            data_in: *const DataBlob,
            data_descr: *mut *mut u16,
            optional_entropy: *const DataBlob,
            reserved: *mut core::ffi::c_void,
            prompt_struct: *mut core::ffi::c_void,
            flags: u32,
            data_out: *mut DataBlob,
        ) -> i32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetLastError() -> u32;
        fn LocalFree(hmem: *mut core::ffi::c_void) -> *mut core::ffi::c_void;
    }

    fn to_wide(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(Some(0)).collect()
    }

    pub fn read_credential(target: &str) -> Result<Option<Vec<u8>>, String> {
        let wide = to_wide(target);
        let mut ptr_cred: *mut CredentialW = ptr::null_mut();
        let ok = unsafe { CredReadW(wide.as_ptr(), CRED_TYPE_GENERIC, 0, &mut ptr_cred) };
        if ok == 0 {
            let err = unsafe { GetLastError() };
            if err == ERROR_NOT_FOUND {
                return Ok(None);
            }
            return Err(format!("CredReadW failed (code {err})"));
        }
        let bytes = unsafe {
            let cred = &*ptr_cred;
            let slice = if cred.credential_blob.is_null() || cred.credential_blob_size == 0 {
                &[]
            } else {
                std::slice::from_raw_parts(cred.credential_blob, cred.credential_blob_size as usize)
            };
            let out = slice.to_vec();
            CredFree(ptr_cred as *mut core::ffi::c_void);
            out
        };
        Ok(Some(bytes))
    }

    pub fn write_credential(target: &str, blob: &[u8]) -> Result<(), String> {
        let mut wide_target = to_wide(target);
        let mut wide_user = to_wide("antigravity");
        let mut payload = blob.to_vec();
        let cred = CredentialW {
            flags: 0,
            kind: CRED_TYPE_GENERIC,
            target_name: wide_target.as_mut_ptr(),
            comment: ptr::null_mut(),
            last_written: FileTime { low: 0, high: 0 },
            credential_blob_size: payload.len() as u32,
            credential_blob: if payload.is_empty() {
                ptr::null_mut()
            } else {
                payload.as_mut_ptr()
            },
            persist: CRED_PERSIST_LOCAL_MACHINE,
            attribute_count: 0,
            attributes: ptr::null_mut(),
            target_alias: ptr::null_mut(),
            user_name: wide_user.as_mut_ptr(),
        };
        let ok = unsafe { CredWriteW(&cred, 0) };
        if ok == 0 {
            let err = unsafe { GetLastError() };
            return Err(format!("CredWriteW failed (code {err})"));
        }
        Ok(())
    }

    pub fn delete_credential(target: &str) -> Result<(), String> {
        let wide = to_wide(target);
        let ok = unsafe { CredDeleteW(wide.as_ptr(), CRED_TYPE_GENERIC, 0) };
        if ok == 0 {
            let err = unsafe { GetLastError() };
            if err != ERROR_NOT_FOUND {
                return Err(format!("CredDeleteW failed (code {err})"));
            }
        }
        Ok(())
    }

    pub fn dpapi_protect(plain: &[u8]) -> Result<Vec<u8>, String> {
        let mut input = plain.to_vec();
        let data_in = DataBlob {
            cb_data: input.len() as u32,
            pb_data: if input.is_empty() {
                ptr::null_mut()
            } else {
                input.as_mut_ptr()
            },
        };
        let mut data_out = DataBlob {
            cb_data: 0,
            pb_data: ptr::null_mut(),
        };
        let ok = unsafe {
            CryptProtectData(
                &data_in,
                ptr::null(),
                ptr::null(),
                ptr::null_mut(),
                ptr::null_mut(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut data_out,
            )
        };
        if ok == 0 {
            let err = unsafe { GetLastError() };
            return Err(format!("CryptProtectData failed (code {err})"));
        }
        let out = unsafe {
            let slice = std::slice::from_raw_parts(data_out.pb_data, data_out.cb_data as usize);
            let vec = slice.to_vec();
            LocalFree(data_out.pb_data as *mut core::ffi::c_void);
            vec
        };
        Ok(out)
    }

    pub fn dpapi_unprotect(protected: &[u8]) -> Result<Vec<u8>, String> {
        let mut input = protected.to_vec();
        let data_in = DataBlob {
            cb_data: input.len() as u32,
            pb_data: if input.is_empty() {
                ptr::null_mut()
            } else {
                input.as_mut_ptr()
            },
        };
        let mut data_out = DataBlob {
            cb_data: 0,
            pb_data: ptr::null_mut(),
        };
        let ok = unsafe {
            CryptUnprotectData(
                &data_in,
                ptr::null_mut(),
                ptr::null(),
                ptr::null_mut(),
                ptr::null_mut(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut data_out,
            )
        };
        if ok == 0 {
            let err = unsafe { GetLastError() };
            return Err(format!("CryptUnprotectData failed (code {err})"));
        }
        let out = unsafe {
            let slice = std::slice::from_raw_parts(data_out.pb_data, data_out.cb_data as usize);
            let vec = slice.to_vec();
            LocalFree(data_out.pb_data as *mut core::ffi::c_void);
            vec
        };
        Ok(out)
    }
}
