//! Windows 用户级单实例锁、本地套接字和 Codex 进程生命周期。
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    fs::{File, OpenOptions},
    io,
    os::windows::{
        fs::OpenOptionsExt,
        io::{AsRawSocket, FromRawHandle, OwnedHandle},
    },
    path::Path,
};
use uds_windows::UnixListener;
use windows_sys::Win32::{
    Foundation::{FILETIME, INVALID_HANDLE_VALUE},
    Networking::WinSock::{WSAGetLastError, WSAPoll, POLLIN, WSAPOLLFD},
    System::{
        Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
            TH32CS_SNAPPROCESS,
        },
        Threading::{GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
    },
};

pub fn lock(root: &Path) -> io::Result<File> {
    OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(0)
        .open(root.join(".daemon.lock"))
}

pub fn poll(listener: &UnixListener, ms: i32) -> io::Result<bool> {
    let mut fd = WSAPOLLFD {
        fd: listener.as_raw_socket() as _,
        events: POLLIN,
        revents: 0,
    };
    // 即使空闲也定期核对已打开的 HID 句柄，以便拔插后恢复灯效。
    let ms = if ms < 0 { 3000 } else { ms.min(3000) };
    if unsafe { WSAPoll(&mut fd, 1, ms) } < 0 {
        return Err(io::Error::from_raw_os_error(unsafe { WSAGetLastError() }));
    }
    Ok(fd.revents & POLLIN != 0)
}

pub fn start_time(pid: u32) -> Option<String> {
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return None;
    }
    let _handle = unsafe { OwnedHandle::from_raw_handle(handle) };
    let [mut start, mut exit, mut kernel, mut user] = [FILETIME::default(); 4];
    if unsafe { GetProcessTimes(handle, &mut start, &mut exit, &mut kernel, &mut user) } == 0
        || exit.dwHighDateTime != 0
        || exit.dwLowDateTime != 0
    {
        return None;
    }
    Some(((u64::from(start.dwHighDateTime) << 32) | u64::from(start.dwLowDateTime)).to_string())
}

pub fn owner() -> Value {
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return Value::Null;
    }
    let _snapshot = unsafe { OwnedHandle::from_raw_handle(snapshot) };
    let mut entry = PROCESSENTRY32W {
        dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut processes = HashMap::new();
    let mut ok = unsafe { Process32FirstW(snapshot, &mut entry) };
    while ok != 0 {
        let name = entry
            .szExeFile
            .split(|&c| c == 0)
            .next()
            .unwrap_or_default();
        let codex = String::from_utf16_lossy(name).eq_ignore_ascii_case("codex.exe");
        processes.insert(entry.th32ProcessID, (entry.th32ParentProcessID, codex));
        ok = unsafe { Process32NextW(snapshot, &mut entry) };
    }
    let mut pid = std::process::id();
    for _ in 0..24 {
        let Some(&(parent, codex)) = processes.get(&pid) else {
            break;
        };
        if codex {
            if let Some(start) = start_time(pid) {
                return json!([pid, start]);
            }
            break;
        }
        pid = parent;
    }
    Value::Null
}
