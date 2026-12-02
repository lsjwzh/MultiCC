use std::{env, io, path::Path};

pub fn run() {
    let Some(spool) = env::var_os("MULTICC_TURN_HOOK_SPOOL") else {
        return;
    };
    let Ok(session) = env::var("MULTICC_TURN_HOOK_SESSION") else {
        return;
    };
    let epoch = env::var("MULTICC_TURN_HOOK_EPOCH").unwrap_or_default();
    let cli = env::var("MULTICC_TURN_HOOK_CLI").unwrap_or_default();
    multicc_core::turn_hook::run(
        io::stdin().lock(),
        Path::new(&spool),
        &session,
        &epoch,
        &cli,
        parent_pid(),
    );
}

#[cfg(unix)]
fn parent_pid() -> u32 {
    unsafe { libc::getppid() as u32 }
}

#[cfg(windows)]
fn parent_pid() -> u32 {
    use windows_sys::Win32::{
        Foundation::{CloseHandle, INVALID_HANDLE_VALUE},
        System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
            TH32CS_SNAPPROCESS,
        },
    };
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return 0;
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut present = Process32FirstW(snapshot, &mut entry);
        let mut parent = 0;
        while present != 0 {
            if entry.th32ProcessID == std::process::id() {
                parent = entry.th32ParentProcessID;
                break;
            }
            present = Process32NextW(snapshot, &mut entry);
        }
        CloseHandle(snapshot);
        parent
    }
}

#[cfg(not(any(unix, windows)))]
fn parent_pid() -> u32 {
    0
}
