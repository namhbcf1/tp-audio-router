//! Win32 RAII import: hide the console window when launched from the GUI.
#![allow(non_snake_case)]
use std::ffi::c_void;
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;

#[link(name = "kernel32")]
extern "system" {
    fn GetConsoleWindow() -> *mut c_void;
    fn ShowWindow(hWnd: *mut c_void, nCmdShow: i32) -> i32;
    fn CreateToolhelp32Snapshot(dwFlags: u32, th32ProcessID: u32) -> *mut c_void;
    fn Process32FirstW(hSnapshot: *mut c_void, lppe: *mut ProcessEntry32W) -> i32;
    fn Process32NextW(hSnapshot: *mut c_void, lppe: *mut ProcessEntry32W) -> i32;
    fn OpenProcess(dwDesiredAccess: u32, bInheritHandle: i32, dwProcessId: u32) -> *mut c_void;
    fn GetExitCodeProcess(hProcess: *mut c_void, lpExitCode: *mut u32) -> i32;
    fn TerminateProcess(hProcess: *mut c_void, uExitCode: u32) -> i32;
    fn WaitForSingleObject(hHandle: *mut c_void, dwMilliseconds: u32) -> u32;
    fn CloseHandle(hObject: *mut c_void) -> i32;
}

#[repr(C)]
struct ProcessEntry32W {
    dw_size: u32,
    cnt_usage: u32,
    th32_process_id: u32,
    th32_default_heap_id: usize,
    th32_module_id: u32,
    cnt_threads: u32,
    th32_parent_process_id: u32,
    pc_pri_class_base: i32,
    dw_flags: u32,
    sz_exe_file: [u16; 260],
}

/// Hide the console window that Windows creates for a `windows` subsystem-less binary.
/// Safe to call multiple times; a no-op when no console exists.
pub fn hide_console() {
    unsafe {
        let hwnd = GetConsoleWindow();
        if !hwnd.is_null() {
            const SW_HIDE: i32 = 0;
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
    }
}

/// Returns whether the given pid is alive (best-effort via OpenProcess).
pub fn pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    unsafe {
        let h = OpenProcess(0x1000, 0, pid); // PROCESS_QUERY_LIMITED_INFORMATION
        if h.is_null() {
            return false;
        }
        let mut code = 0u32;
        let ok = GetExitCodeProcess(h, &mut code);
        CloseHandle(h);
        ok != 0 && code == 259 // STILL_ACTIVE
    }
}

fn process_snapshot() -> Vec<(u32, String)> {
    const TH32CS_SNAPPROCESS: u32 = 0x0000_0002;
    const INVALID_HANDLE_VALUE: *mut c_void = usize::MAX as *mut c_void;
    let mut out = Vec::new();
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot.is_null() || snapshot == INVALID_HANDLE_VALUE {
            return out;
        }
        let mut entry: ProcessEntry32W = std::mem::zeroed();
        entry.dw_size = std::mem::size_of::<ProcessEntry32W>() as u32;
        let mut ok = Process32FirstW(snapshot, &mut entry) != 0;
        while ok {
            let len = entry
                .sz_exe_file
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(entry.sz_exe_file.len());
            let name = OsString::from_wide(&entry.sz_exe_file[..len]);
            let pid = entry.th32_process_id;
            if pid != 0 {
                out.push((pid, name.to_string_lossy().into_owned()));
            }
            ok = Process32NextW(snapshot, &mut entry) != 0;
        }
        CloseHandle(snapshot);
    }
    out
}

/// PIDs of other `tp-audio-router.exe` processes (including older versions that
/// predate the single-instance lock).
pub fn other_instance_pids() -> Vec<u32> {
    let me = std::process::id();
    process_snapshot()
        .into_iter()
        .filter(|(pid, name)| *pid != me && name.eq_ignore_ascii_case("tp-audio-router.exe"))
        .map(|(pid, _)| pid)
        .collect()
}

/// Ends any other `tp-audio-router.exe` instance. Called only after this process
/// has decided it is the instance that should own the PCM ports and `router.json`.
pub fn stop_other_instances() -> usize {
    const PROCESS_TERMINATE: u32 = 0x0001;
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const SYNCHRONIZE: u32 = 0x0010_0000;
    let mut stopped = 0usize;
    for pid in other_instance_pids() {
        unsafe {
            let handle = OpenProcess(
                PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE,
                0,
                pid,
            );
            if !handle.is_null() {
                if TerminateProcess(handle, 0) != 0 {
                    let _ = WaitForSingleObject(handle, 3000);
                    stopped += 1;
                }
                CloseHandle(handle);
            }
        }
    }
    stopped
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn process_snapshot_includes_this_test_process() {
        let me = std::process::id();
        let own_name = std::env::current_exe()
            .ok()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .unwrap_or_default();
        let snapshot = process_snapshot();
        assert!(snapshot.iter().any(|(pid, name)| {
            *pid == me && name.eq_ignore_ascii_case(&own_name)
        }));
        assert!(!other_instance_pids().contains(&me));
    }
}
